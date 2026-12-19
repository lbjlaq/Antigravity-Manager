use crate::scan::{self, Row, Stamp};
use crate::types::RecordedTurn;
use crate::{ScanBudget, TokenCounts};
use cap_std::fs::Dir;
use chrono::{DateTime, Timelike};
use serde::de::{self, Deserializer, Visitor};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// 零拷贝/零大对象分配的 `thinking` 字节长度解析器（跳过数 KB 思维链字符串堆分配）
fn deserialize_str_len<'de, D>(deserializer: D) -> std::result::Result<usize, D::Error>
where
    D: Deserializer<'de>,
{
    struct StrLenVisitor;
    impl<'de> Visitor<'de> for StrLenVisitor {
        type Value = usize;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("optional string")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<usize, E> {
            Ok(v.len())
        }
        fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<usize, E> {
            Ok(v.len())
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<usize, E> {
            Ok(0)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<usize, E> {
            Ok(0)
        }
        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> std::result::Result<usize, D2::Error> {
            d.deserialize_any(self)
        }
        fn visit_seq<A: de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<usize, A::Error> {
            while seq.next_element::<de::IgnoredAny>()?.is_some() {}
            Ok(0)
        }
        fn visit_map<A: de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<usize, A::Error> {
            while map
                .next_entry::<de::IgnoredAny, de::IgnoredAny>()?
                .is_some()
            {}
            Ok(0)
        }
    }
    deserializer.deserialize_any(StrLenVisitor)
}

/// 仅当 `content` 包含模型切换标记时提取模型名，其余 99.9% 的长文本直接流式丢弃（0 String 分配）
fn deserialize_model_selection<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    fn extract_model(content: &str) -> Option<String> {
        let pos = content.find("Model Selection` from")?;
        let sub = &content[pos..];
        let to_pos = sub.find(" to ")?;
        let after = &sub[to_pos + 4..];
        let m_name = after.split('.').next().unwrap_or("").trim();
        if m_name.is_empty() {
            None
        } else {
            Some(m_name.to_string())
        }
    }

    struct ModelSelVisitor;
    impl<'de> Visitor<'de> for ModelSelVisitor {
        type Value = Option<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("optional string")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Option<String>, E> {
            Ok(extract_model(v))
        }
        fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Option<String>, E> {
            Ok(extract_model(&v))
        }
        fn visit_none<E: de::Error>(self) -> std::result::Result<Option<String>, E> {
            Ok(None)
        }
        fn visit_unit<E: de::Error>(self) -> std::result::Result<Option<String>, E> {
            Ok(None)
        }
        fn visit_some<D2: Deserializer<'de>>(
            self,
            d: D2,
        ) -> std::result::Result<Option<String>, D2::Error> {
            d.deserialize_any(self)
        }
        fn visit_seq<A: de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Option<String>, A::Error> {
            while seq.next_element::<de::IgnoredAny>()?.is_some() {}
            Ok(None)
        }
        fn visit_map<A: de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> std::result::Result<Option<String>, A::Error> {
            while map
                .next_entry::<de::IgnoredAny, de::IgnoredAny>()?
                .is_some()
            {}
            Ok(None)
        }
    }
    deserializer.deserialize_any(ModelSelVisitor)
}

#[derive(Deserialize)]
struct RawToolCall {
    #[serde(default)]
    name: Option<String>,
}

/// 精简强类型日志行：反序列化时直接忽略大字段，替代整行 `serde_json::Value` 构造
#[derive(Deserialize)]
struct RawTranscriptLine {
    #[serde(rename = "type", default)]
    step_type: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    step_index: u64,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, alias = "token_usage")]
    usage: Option<UsageTokens>,
    #[serde(default, alias = "prompt_tokens")]
    input_tokens: Option<u64>,
    #[serde(default, alias = "candidates_token_count")]
    output_tokens: Option<u64>,
    #[serde(default, alias = "cached_content_token_count")]
    cache_read_tokens: Option<u64>,
    #[serde(default)]
    tool_calls: Option<Vec<RawToolCall>>,
    #[serde(default, deserialize_with = "deserialize_str_len")]
    thinking: usize,
    #[serde(default, deserialize_with = "deserialize_model_selection")]
    content: Option<String>,
}

#[derive(Deserialize)]
struct UsageTokens {
    #[serde(default, alias = "prompt_tokens")]
    input_tokens: Option<u64>,
    #[serde(default, alias = "candidates_token_count")]
    output_tokens: Option<u64>,
    #[serde(default, alias = "cached_content_token_count")]
    cache_read_tokens: Option<u64>,
    #[serde(default, alias = "thoughts_token_count")]
    thinking_tokens: Option<u64>,
}

#[derive(Clone)]
pub struct CachedToolStep {
    pub step_ts_ms: i64,
    pub is_err: bool,
    pub tools: Vec<String>,
}

#[derive(Clone)]
pub struct CachedModelTurn {
    pub step_index: u64,
    pub created_at_ts: i64,
    pub hour: u8,
    pub time_str: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_tokens: u64,
    pub thinking_tokens: u64,
    pub duration_ms: u64,
    pub ttft_ms: u64,
    pub tps: f64,
}

#[derive(Clone)]
pub struct CachedTranscriptFile {
    mtime_ms: i64,
    file_len: u64,
    pub step_timestamps: Vec<i64>,
    pub tool_steps: Vec<CachedToolStep>,
    pub turns: Vec<CachedModelTurn>,
    read_failed: bool,
}

/// Parse only fields that can affect recorded usage. Record content and the
/// potentially large legacy tool vectors are ignored by serde.
#[derive(Default, Deserialize)]
#[serde(default)]
struct RecordedLine {
    #[serde(rename = "type")]
    step_type: Option<String>,
    source: Option<String>,
    created_at: Option<String>,
    model: Option<String>,
    #[serde(alias = "token_usage")]
    usage: Option<UsageTokens>,
    #[serde(alias = "prompt_tokens")]
    input_tokens: Option<u64>,
    #[serde(alias = "candidates_token_count")]
    output_tokens: Option<u64>,
    #[serde(alias = "cached_content_token_count")]
    cache_read_tokens: Option<u64>,
    #[serde(alias = "thoughts_token_count")]
    thinking_tokens: Option<u64>,
}

#[derive(Default)]
pub(super) struct RecordedTranscript {
    pub turns: Vec<RecordedTurn>,
    pub skipped_records: u64,
    pub read_failed: bool,
}

static TRANSCRIPT_CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<CachedTranscriptFile>>>> =
    OnceLock::new();

const MIN_MEASURED_DURATION_MS: i64 = 1_000;
const MAX_MEASURED_DURATION_MS: i64 = 600_000;

/// 流式解析 transcript.jsonl：使用向后匹配本轮工具 `GENERIC` step 的结束时间测算真实生成耗时与 tok/s
///
/// 说明：`transcript.jsonl` 的 `created_at` 为各 step 的开始创建时间（秒级），不记录原生 TTFT 或纯文本响应结束时间。
/// 当模型响应携带 `tool_calls` 时，Antigravity 会在每个工具调用流式输出完成后立即创建对应 `GENERIC` step，
/// 因此本轮最后一个 `GENERIC` step 的 `created_at` 减去当前 `PLANNER_RESPONSE` 的 `created_at` 即为该轮真实生成耗时；
/// 无工具调用或无法测算的轮次不再用硬编码经验公式伪造速度和 TTFT（保持 0 / 未测算）。
fn parse_transcript_reader<R: BufRead>(
    mut reader: R,
    mtime_ms: i64,
    file_len: u64,
) -> CachedTranscriptFile {
    let mut line_buf = Vec::with_capacity(4096);
    let mut read_failed = false;

    let mut current_model = "Gemini 3.8 Flash High".to_string();
    let mut prev_step_ts_ms: Option<i64> = None;
    // (turn_idx, expected_tool_count, matched_generic_count)
    let mut pending_turn: Option<(usize, usize, usize)> = None;
    let mut step_timestamps = Vec::new();
    let mut tool_steps = Vec::new();
    let mut turns: Vec<CachedModelTurn> = Vec::new();

    loop {
        match scan::read_row(&mut reader, &mut line_buf) {
            Ok(Row::End) => break,
            Ok(Row::Oversize) => continue,
            Err(_) => {
                read_failed = true;
                break;
            }
            Ok(Row::Data) => {}
        }
        if line_buf.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(raw) = serde_json::from_slice::<RawTranscriptLine>(&line_buf) else {
            continue;
        };
        let (input, cached, output) = match raw.usage {
            Some(usage) => (
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.output_tokens,
            ),
            None => (raw.input_tokens, raw.cache_read_tokens, raw.output_tokens),
        };
        let is_model = raw.source.as_deref() == Some("MODEL")
            || raw.step_type.as_deref() == Some("PLANNER_RESPONSE");

        if raw.step_type.as_deref() == Some("USER_INPUT") {
            if let Some(m_name) = raw.content {
                current_model = m_name;
            }
        }

        let parsed_dt = raw
            .created_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&chrono::Local));

        let explicit_ts_ms = parsed_dt.map(|dt| dt.timestamp_millis());
        let step_ts_ms = explicit_ts_ms.or(prev_step_ts_ms).unwrap_or(0);

        let is_model_generic =
            raw.step_type.as_deref() == Some("GENERIC") && raw.source.as_deref() == Some("MODEL");

        if let Some((turn_idx, expected_tools, matched_generics)) = pending_turn {
            if is_model_generic && matched_generics < expected_tools {
                let mut invalidated = false;
                if let Some(gen_ts_ms) = explicit_ts_ms {
                    if let Some(turn) = turns.get_mut(turn_idx) {
                        let diff = gen_ts_ms - turn.created_at_ts;
                        if (MIN_MEASURED_DURATION_MS..=MAX_MEASURED_DURATION_MS).contains(&diff) {
                            let dur = diff as u64;
                            turn.duration_ms = dur;
                            turn.tps = (turn.output_tokens as f64 * 1000.0) / dur as f64;
                        } else if diff > MAX_MEASURED_DURATION_MS {
                            turn.duration_ms = 0;
                            turn.tps = 0.0;
                            invalidated = true;
                        }
                    }
                }
                let next_matched = matched_generics + 1;
                pending_turn = if !invalidated && next_matched < expected_tools {
                    Some((turn_idx, expected_tools, next_matched))
                } else {
                    None
                };
            } else {
                pending_turn = None;
            }
        }

        let tool_call_count = raw.tool_calls.as_ref().map(|v| v.len()).unwrap_or(0);

        if step_ts_ms > 0 {
            step_timestamps.push(step_ts_ms);

            if let Some(tcalls) = raw.tool_calls {
                let tools: Vec<String> = tcalls
                    .into_iter()
                    .filter_map(|tc| tc.name)
                    .filter(|n| !n.is_empty())
                    .collect();
                if !tools.is_empty() {
                    tool_steps.push(CachedToolStep {
                        step_ts_ms,
                        is_err: raw.status.as_deref() == Some("ERROR"),
                        tools,
                    });
                }
            }
        }

        let input = input.unwrap_or_default();
        let cached = cached.unwrap_or_default();
        let output = output.unwrap_or_default();
        if is_model && step_ts_ms > 0 && (input > 0 || output > 0 || cached > 0) {
            let model_name = raw
                .model
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| current_model.clone());

            let (time_str, hour) = if let Some(local_dt) = parsed_dt {
                (
                    local_dt.format("%Y-%m-%d %H:%M:%S").to_string(),
                    local_dt.hour().min(23) as u8,
                )
            } else {
                (String::new(), 12)
            };

            let turn_idx = turns.len();
            turns.push(CachedModelTurn {
                step_index: raw.step_index,
                created_at_ts: step_ts_ms,
                hour,
                time_str,
                model: model_name,
                input_tokens: input,
                output_tokens: output,
                cache_tokens: cached,
                thinking_tokens: (raw.thinking / 4) as u64,
                duration_ms: 0,
                ttft_ms: 0,
                tps: 0.0,
            });

            if explicit_ts_ms.is_some() && tool_call_count > 0 && output > 0 {
                pending_turn = Some((turn_idx, tool_call_count, 0));
            }
        }

        if step_ts_ms > 0 {
            prev_step_ts_ms = Some(step_ts_ms);
        }
    }

    CachedTranscriptFile {
        mtime_ms,
        file_len,
        step_timestamps,
        tool_steps,
        turns,
        read_failed,
    }
}

/// 读取或增量缓存单个 transcript.jsonl（按 `(mtime_ms, file_len)` 命中，未改动文件 0 磁盘 IO / 0 解析）
pub fn load_or_parse_transcript_file(
    transcript_path: &Path,
    mtime_ms: i64,
    file_len: u64,
) -> Option<(Arc<CachedTranscriptFile>, bool)> {
    let cache = TRANSCRIPT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(entry) = guard.get(transcript_path) {
            if entry.mtime_ms == mtime_ms && entry.file_len == file_len {
                return Some((entry.clone(), false));
            }
        }
    }

    let file = File::open(transcript_path).ok()?;
    let reader = BufReader::with_capacity(64 * 1024, file);
    let parsed = parse_transcript_reader(reader, mtime_ms, file_len);

    let parsed = Arc::new(parsed);
    if !parsed.read_failed {
        if let Ok(mut guard) = cache.lock() {
            guard.insert(transcript_path.to_path_buf(), parsed.clone());
        }
    }
    Some((parsed, true))
}

pub(super) fn read_recorded(
    dir: &Dir,
    name: &OsStr,
    budget: &mut ScanBudget,
) -> io::Result<RecordedTranscript> {
    let handle = scan::open_file(dir, name)?;
    let before = Stamp::file(&handle.metadata()?)?;
    if Stamp::at(dir, name)? != Some(before) {
        return Err(scan::invalid());
    }
    let mut reader = BufReader::new(
        scan::Metered {
            file: handle.into_std(),
            left: &mut budget.bytes,
        }
        .take(before.len),
    );
    let mut result = RecordedTranscript::default();
    let mut line = Vec::new();
    loop {
        match scan::read_row(&mut reader, &mut line) {
            Ok(Row::End) => break,
            Ok(Row::Oversize) => {
                result.skipped_records += 1;
                continue;
            }
            Err(_) => {
                result.read_failed = true;
                break;
            }
            Ok(Row::Data) => {}
        }
        let Some(first) = line.iter().find(|b| !b.is_ascii_whitespace()) else {
            continue;
        };
        let Ok(raw) = serde_json::from_slice::<RecordedLine>(&line) else {
            result.skipped_records += 1;
            continue;
        };
        if *first != b'{' {
            result.skipped_records += 1;
            continue;
        }
        if raw.source.as_deref() != Some("MODEL")
            && raw.step_type.as_deref() != Some("PLANNER_RESPONSE")
        {
            continue;
        }
        let usage = raw.usage.unwrap_or(UsageTokens {
            input_tokens: raw.input_tokens,
            cache_read_tokens: raw.cache_read_tokens,
            output_tokens: raw.output_tokens,
            thinking_tokens: raw.thinking_tokens,
        });
        let tokens = TokenCounts::antigravity(
            usage.input_tokens,
            usage.cache_read_tokens,
            usage.output_tokens,
            usage.thinking_tokens,
        );
        if tokens == TokenCounts::default() {
            continue;
        }
        let time = raw
            .created_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok());
        if let Some(time) = time.filter(|_| result.turns.len() < budget.turns) {
            result.turns.push(RecordedTurn {
                timestamp_ms: time.timestamp_millis(),
                model: raw
                    .model
                    .and_then(|model| scan::bounded_label(&model).map(str::to_owned)),
                tokens,
            });
        } else {
            result.skipped_records += 1;
        }
    }
    if Stamp::at(dir, name)? != Some(before) {
        return Err(scan::invalid());
    }
    Ok(result)
}

pub fn retain_live_transcript_cache(live_paths: &HashSet<PathBuf>) {
    if let Some(cache) = TRANSCRIPT_CACHE.get() {
        if let Ok(mut guard) = cache.lock() {
            guard.retain(|p, _| live_paths.contains(p));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn raw_transcript_line_extracts_model_selection_and_thinking_len_without_value_dom() {
        let user_line = r#"{"type":"USER_INPUT","content":"The user changed setting `Model Selection` from None to Gemini 4 Neon (XHigh). Extra.","created_at":"2026-11-25T19:43:31+08:00"}"#;
        let parsed_user: RawTranscriptLine = serde_json::from_str(user_line).unwrap();
        assert_eq!(parsed_user.step_type.as_deref(), Some("USER_INPUT"));
        assert_eq!(
            parsed_user.content.as_deref(),
            Some("Gemini 4 Neon (XHigh)")
        );

        let normal_user_line =
            r#"{"type":"USER_INPUT","content":"hello world without model switch","thinking":null}"#;
        let parsed_normal: RawTranscriptLine = serde_json::from_str(normal_user_line).unwrap();
        assert_eq!(parsed_normal.content, None);
        assert_eq!(parsed_normal.thinking, 0);

        let model_line = r#"{"source":"MODEL","step_index":3,"input_tokens":100,"output_tokens":40,"cache_read_tokens":500,"thinking":"12345678","tool_calls":[{"name":"read_file"}],"status":"DONE"}"#;
        let parsed_model: RawTranscriptLine = serde_json::from_str(model_line).unwrap();
        assert_eq!(parsed_model.source.as_deref(), Some("MODEL"));
        assert_eq!(parsed_model.thinking, 8);
        assert_eq!(parsed_model.input_tokens, Some(100));
        assert_eq!(parsed_model.output_tokens, Some(40));
        assert_eq!(parsed_model.cache_read_tokens, Some(500));
        assert_eq!(parsed_model.tool_calls.as_ref().map(|v| v.len()), Some(1));
    }

    #[test]
    fn parse_transcript_measures_forward_duration_and_avoids_fabricated_metrics() {
        let jsonl = [
            // 前一步工具跑了 1 秒，不应被误算为本轮模型耗时
            r#"{"step_index":1,"source":"MODEL","type":"GENERIC","created_at":"2026-11-26T01:47:53Z"}"#,
            // 单工具轮次：01:47:54 -> 01:48:02 = 8s, 1040 / 8 = 130.0 tok/s
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-11-26T01:47:54Z","model":"gemini-4-argon-high","input_tokens":3814,"cache_read_tokens":135547,"output_tokens":1040,"tool_calls":[{"name":"read_file"}]}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-11-26T01:48:02Z"}"#,
            // 多工具流式轮次：01:48:10 -> 最后一个 GENERIC 01:48:30 = 20s, 2000 / 20 = 100.0 tok/s
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-11-26T01:48:10Z","model":"gemini-4-neon-xhigh","input_tokens":500,"cache_read_tokens":10000,"output_tokens":2000,"tool_calls":[{"name":"update_focus"},{"name":"write_file"}]}"#,
            r#"{"step_index":5,"source":"MODEL","type":"GENERIC","created_at":"2026-11-26T01:48:14Z"}"#,
            r#"{"step_index":6,"source":"MODEL","type":"GENERIC","created_at":"2026-11-26T01:48:30Z"}"#,
            // 无工具纯文本收尾轮次：紧跟异步 SYSTEM_MESSAGE（延迟 90s），应保持未测算 (0) 而非套假公式或误算为 90s
            r#"{"step_index":7,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-11-26T01:48:35Z","model":"gemini-4-neon-xhigh","input_tokens":100,"cache_read_tokens":10000,"output_tokens":300}"#,
            r#"{"step_index":8,"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":"2026-11-26T01:50:05Z"}"#,
        ]
        .join("\n");

        let parsed = parse_transcript_reader(Cursor::new(jsonl.as_bytes()), 1, 1);
        assert_eq!(parsed.turns.len(), 3);

        // Turn 1: single tool -> 8000ms, 130.0 tok/s, no fake TTFT
        assert_eq!(parsed.turns[0].duration_ms, 8_000);
        assert!((parsed.turns[0].tps - 130.0).abs() < 1e-6);
        assert_eq!(parsed.turns[0].ttft_ms, 0);

        // Turn 2: multi-tool streaming -> uses last GENERIC (20000ms), 100.0 tok/s
        assert_eq!(parsed.turns[1].duration_ms, 20_000);
        assert!((parsed.turns[1].tps - 100.0).abs() < 1e-6);
        assert_eq!(parsed.turns[1].ttft_ms, 0);

        // Turn 3: no tool calls -> unmeasured (0), no fabricated fallback
        assert_eq!(parsed.turns[2].duration_ms, 0);
        assert_eq!(parsed.turns[2].tps, 0.0);
        assert_eq!(parsed.turns[2].ttft_ms, 0);
    }
}
