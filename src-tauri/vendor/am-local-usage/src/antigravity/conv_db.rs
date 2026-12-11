pub use super::snapshot::effective_db_mtime_ms;
#[cfg(test)]
use super::snapshot::wal_path_for;
use super::snapshot::{self, Fingerprint, SnapshotError, Source};
use crate::types::RecordedTurn;
use crate::{scan, ScanBudget, TokenCounts};
use chrono::{DateTime, Local, Timelike};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const MIN_MEASURED_DURATION_MS: u64 = 100;
const MAX_MEASURED_DURATION_MS: u64 = 600_000;

/// 单个会话 `.db` 中解析出的工具调用记录
#[derive(Clone, Debug)]
pub struct DbToolStep {
    pub step_ts_ms: i64,
    pub is_err: bool,
    pub tools: Vec<String>,
}

/// 单个会话 `.db` 中解析出的纳秒级精确模型交互记录
#[derive(Clone, Debug)]
pub struct DbModelTurn {
    pub step_index: u64,
    pub created_at_ts: i64,
    pub hour: u8,
    pub time_str: String,
    pub requested_model: String,
    pub physical_model: String,
    pub is_downgraded: bool,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_tokens: u64,
    pub thinking_tokens: u64,
    pub ttft_ms: u64,
    pub streaming_duration_ms: u64,
    pub duration_ms: u64,
    pub tps: f64,
    pub context_used_tokens: u64,
    pub context_budget_tokens: u64,
}

/// 单个会话 `.db` 中解析出的原生 API 错误/限流事件（429 / 403 / 400 / 网络超时）
#[derive(Clone, Debug)]
pub struct DbApiError {
    pub step_ts_ms: i64,
    pub time_str: String,
    pub code: String,
    pub model: String,
    pub message: String,
}

#[derive(Clone)]
pub struct CachedConversationDb {
    pub step_timestamps: Vec<i64>,
    pub user_prompt_timestamps: Vec<i64>,
    pub checkpoint_timestamps: Vec<i64>,
    pub tool_exec_durations: Vec<(i64, u64)>,
    pub tool_steps: Vec<DbToolStep>,
    pub api_errors: Vec<DbApiError>,
    pub turns: Vec<DbModelTurn>,
}

type DbCache = Mutex<HashMap<PathBuf, (Fingerprint, Arc<CachedConversationDb>)>>;
static CONV_DB_CACHE: OnceLock<DbCache> = OnceLock::new();

#[derive(Default, Clone, Debug)]
struct ProtoUsage {
    model_id: u64,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    thinking_tokens: Option<u64>,
}

#[derive(Default, Clone, Debug)]
struct GenMetaRecord {
    model_id: u64,
    usage: ProtoUsage,
    ttft_ms: u64,
    streaming_ms: u64,
    physical_model: String,
    display_model: String,
    context_used_tokens: u64,
    context_budget_tokens: u64,
    error_message: Option<String>,
    last_step_index: Option<i64>,
}

#[derive(Default, Debug)]
struct StepMetaRecord {
    created_at_ms: i64,
    first_token_at_ms: i64,
    gen_completed_at_ms: i64,
    completed_at_ms: i64,
    tool_name: Option<String>,
    has_usage: bool,
    usage: ProtoUsage,
    has_gen_ref: bool,
    gen_meta_idx: u64,
}

#[derive(Clone, Copy)]
enum WireValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed64,
    Fixed32,
}

/// 读取标准 Protobuf base-128 varint
fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        if shift < 64 {
            val |= ((b & 0x7f) as u64) << shift;
        }
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
        if shift > 70 {
            return None;
        }
    }
    None
}

/// 零拷贝流式遍历 Protobuf wire 字段
fn for_each_proto_field<'a, F>(buf: &'a [u8], mut f: F)
where
    F: FnMut(u32, WireValue<'a>),
{
    let mut pos = 0usize;
    while pos < buf.len() {
        let Some(tag) = read_varint(buf, &mut pos) else {
            break;
        };
        let field_num = (tag >> 3) as u32;
        let wire_type = (tag & 0x07) as u8;
        if field_num == 0 {
            break;
        }
        match wire_type {
            0 => {
                let Some(v) = read_varint(buf, &mut pos) else {
                    break;
                };
                f(field_num, WireValue::Varint(v));
            }
            1 => {
                if pos + 8 > buf.len() {
                    break;
                }
                pos += 8;
                f(field_num, WireValue::Fixed64);
            }
            2 => {
                let Some(len) = read_varint(buf, &mut pos) else {
                    break;
                };
                let len = len as usize;
                if pos.checked_add(len).map_or(true, |end| end > buf.len()) {
                    break;
                }
                let slice = &buf[pos..pos + len];
                pos += len;
                f(field_num, WireValue::Bytes(slice));
            }
            5 => {
                if pos + 4 > buf.len() {
                    break;
                }
                pos += 4;
                f(field_num, WireValue::Fixed32);
            }
            _ => break,
        }
    }
}

/// 解析 `google.protobuf.Timestamp` 或 `google.protobuf.Duration` -> 毫秒
fn parse_proto_seconds_nanos_ms(buf: &[u8]) -> i64 {
    let mut secs = 0i64;
    let mut nanos = 0i64;
    for_each_proto_field(buf, |fn_num, val| {
        if let WireValue::Varint(v) = val {
            match fn_num {
                1 => secs = v as i64,
                2 => nanos = v as i64,
                _ => {}
            }
        }
    });
    if secs < 0 || nanos < 0 {
        return 0;
    }
    secs.saturating_mul(1_000).saturating_add(nanos / 1_000_000)
}

fn parse_proto_usage(buf: &[u8]) -> ProtoUsage {
    let mut u = ProtoUsage::default();
    for_each_proto_field(buf, |fn_num, val| {
        if let WireValue::Varint(v) = val {
            match fn_num {
                1 => u.model_id = v,
                2 => u.input_tokens = Some(v),
                3 => u.output_tokens = Some(v),
                5 => u.cache_read_tokens = Some(v),
                9 => u.thinking_tokens = Some(v),
                _ => {}
            }
        }
    });
    u
}

fn parse_gen_metadata_blob(buf: &[u8], legacy: bool) -> Option<GenMetaRecord> {
    let mut rec = GenMetaRecord::default();
    let mut found_inner = false;

    for_each_proto_field(buf, |fn_num, val| {
        if legacy && fn_num == 5 {
            if let WireValue::Bytes(ebuf) = val {
                if let Ok(text) = std::str::from_utf8(ebuf) {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        rec.error_message = Some(trimmed.chars().take(180).collect());
                    }
                }
            }
        }
        if fn_num == 1 {
            if let WireValue::Bytes(inner) = val {
                found_inner = true;
                for_each_proto_field(inner, |sfn, sval| match (sfn, sval) {
                    (3, WireValue::Varint(v)) => rec.model_id = v,
                    (4, WireValue::Bytes(ubuf)) => {
                        rec.usage = parse_proto_usage(ubuf);
                        if rec.model_id == 0 && rec.usage.model_id > 0 {
                            rec.model_id = rec.usage.model_id;
                        }
                    }
                    (9, WireValue::Bytes(ctx_outer)) if legacy => {
                        for_each_proto_field(ctx_outer, |cfn, cval| {
                            if cfn == 10 {
                                if let WireValue::Bytes(ctx_inner) = cval {
                                    for_each_proto_field(ctx_inner, |kfn, kval| {
                                        if let WireValue::Varint(v) = kval {
                                            match kfn {
                                                1 => rec.context_used_tokens = v,
                                                4 => rec.context_budget_tokens = v,
                                                _ => {}
                                            }
                                        }
                                    });
                                }
                            }
                        });
                    }
                    (11, WireValue::Bytes(dbuf)) if legacy => {
                        rec.ttft_ms = parse_proto_seconds_nanos_ms(dbuf).max(0) as u64;
                    }
                    (12, WireValue::Bytes(dbuf)) if legacy => {
                        rec.streaming_ms = parse_proto_seconds_nanos_ms(dbuf).max(0) as u64;
                    }
                    (19, WireValue::Bytes(s)) => {
                        if let Ok(text) = std::str::from_utf8(s) {
                            let trimmed = text.trim();
                            if !trimmed.is_empty()
                                && (legacy || scan::bounded_label(trimmed).is_some())
                            {
                                rec.physical_model = trimmed.to_string();
                            }
                        }
                    }
                    (20, WireValue::Bytes(kvbuf)) if legacy => {
                        let mut k = "";
                        let mut v = "";
                        for_each_proto_field(kvbuf, |kfn, kval| {
                            if let WireValue::Bytes(bs) = kval {
                                if let Ok(s) = std::str::from_utf8(bs) {
                                    match kfn {
                                        1 => k = s,
                                        2 => v = s,
                                        _ => {}
                                    }
                                }
                            }
                        });
                        if k == "last_step_index" {
                            if let Ok(si) = v.trim().parse::<i64>() {
                                rec.last_step_index = Some(si);
                            }
                        }
                    }
                    (21, WireValue::Bytes(s)) => {
                        if let Ok(text) = std::str::from_utf8(s) {
                            let trimmed = text.trim();
                            if !trimmed.is_empty()
                                && (legacy || scan::bounded_label(trimmed).is_some())
                            {
                                rec.display_model = trimmed.to_string();
                            }
                        }
                    }
                    _ => {}
                });
            }
        }
    });

    if found_inner || rec.error_message.is_some() {
        Some(rec)
    } else {
        None
    }
}

fn classify_api_error_code(msg: &str) -> String {
    let upper = msg.to_uppercase();
    if upper.contains("429")
        || upper.contains("RESOURCE_EXHAUSTED")
        || upper.contains("RESOURCEEXHAUSTED")
    {
        "429".to_string()
    } else if upper.contains("403")
        || upper.contains("PERMISSION_DENIED")
        || upper.contains("PERMISSIONDENIED")
    {
        "403".to_string()
    } else if upper.contains("400") || upper.contains("INVALIDARGUMENT") {
        "400".to_string()
    } else if upper.contains("404") || upper.contains("NOT_FOUND") {
        "404".to_string()
    } else if upper.contains("TIMEOUT") || upper.contains("DEADLINE") {
        "TIMEOUT".to_string()
    } else if upper.contains("CANCELED") || upper.contains("CANCELLED") {
        "CANCEL".to_string()
    } else {
        "ERR".to_string()
    }
}

fn parse_step_metadata_blob(buf: &[u8], legacy: bool) -> StepMetaRecord {
    let mut rec = StepMetaRecord::default();
    for_each_proto_field(buf, |fn_num, val| match (fn_num, val) {
        (1, WireValue::Bytes(tbuf)) => rec.created_at_ms = parse_proto_seconds_nanos_ms(tbuf),
        (4, WireValue::Bytes(tbuf)) if legacy => {
            for_each_proto_field(tbuf, |tfn, tval| {
                if tfn == 2 {
                    if let WireValue::Bytes(name_bytes) = tval {
                        if let Ok(name) = std::str::from_utf8(name_bytes) {
                            let trimmed = name.trim();
                            if !trimmed.is_empty()
                                && (legacy || scan::bounded_label(trimmed).is_some())
                            {
                                rec.tool_name = Some(trimmed.to_string());
                            }
                        }
                    }
                }
            });
        }
        (6, WireValue::Bytes(tbuf)) if legacy => {
            rec.first_token_at_ms = parse_proto_seconds_nanos_ms(tbuf)
        }
        (7, WireValue::Bytes(tbuf)) if legacy => {
            rec.gen_completed_at_ms = parse_proto_seconds_nanos_ms(tbuf)
        }
        (8, WireValue::Bytes(tbuf)) if legacy => {
            rec.completed_at_ms = parse_proto_seconds_nanos_ms(tbuf)
        }
        (9, WireValue::Bytes(ubuf)) => {
            rec.has_usage = true;
            rec.usage = parse_proto_usage(ubuf);
        }
        (20, WireValue::Bytes(rbuf)) => {
            rec.has_gen_ref = true;
            // Protobuf3 默认值为 0，wire 上省略 field 3 即代表 gen_metadata idx = 0
            rec.gen_meta_idx = 0;
            for_each_proto_field(rbuf, |rfn, rval| {
                if rfn == 3 {
                    if let WireValue::Varint(v) = rval {
                        rec.gen_meta_idx = v;
                    }
                }
            });
        }
        _ => {}
    });
    rec
}

fn detect_real_downgrade(requested: &str, physical: &str) -> bool {
    let req_lower = requested.to_lowercase();
    let phy_lower = physical.to_lowercase();
    if phy_lower.contains("conservative") {
        return true;
    }
    if req_lower.contains("claude") && !phy_lower.is_empty() && !phy_lower.contains("claude") {
        return true;
    }
    false
}

fn format_local_time_and_hour(ts_ms: i64) -> (String, u8) {
    if let Some(utc) = DateTime::from_timestamp_millis(ts_ms) {
        let local = utc.with_timezone(&Local);
        (
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            local.hour().min(23) as u8,
        )
    } else {
        (String::new(), 12)
    }
}

fn parse_conversation_connection(conn: &Connection) -> rusqlite::Result<CachedConversationDb> {
    let mut gm_map: HashMap<u64, GenMetaRecord> = HashMap::new();
    let mut model_id_map: HashMap<u64, (String, String)> = HashMap::new();

    // Preserve the legacy best-effort enrichment: old or malformed gen_metadata
    // must not prevent usable steps from appearing in the existing views.
    if let Ok(mut stmt) = conn.prepare("SELECT idx, data FROM gen_metadata") {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
        }) {
            for (idx, data) in rows.flatten() {
                if idx < 0 {
                    continue;
                }
                if let Some(rec) = parse_gen_metadata_blob(&data, true) {
                    if rec.model_id > 0
                        && (!rec.display_model.is_empty() || !rec.physical_model.is_empty())
                    {
                        model_id_map.insert(
                            rec.model_id,
                            (rec.display_model.clone(), rec.physical_model.clone()),
                        );
                    }
                    gm_map.insert(idx as u64, rec);
                }
            }
        }
    }

    let mut step_timestamps = Vec::new();
    let mut user_prompt_timestamps = Vec::new();
    let mut checkpoint_timestamps = Vec::new();
    let mut tool_exec_durations = Vec::new();
    let mut tool_steps = Vec::new();
    let mut turns = Vec::new();
    let mut step_ts_by_idx: HashMap<i64, i64> = HashMap::new();

    let mut stmt = conn.prepare(
        "SELECT idx, step_type, status, metadata, \
             (error_details IS NOT NULL AND length(error_details) > 0) \
             FROM steps ORDER BY idx ASC",
    )?;

    let rows = stmt.query_map([], |row| {
        let idx: i64 = row.get(0)?;
        let step_type: i64 = row.get(1)?;
        let status: i64 = row.get(2)?;
        let meta: Option<Vec<u8>> = row.get(3)?;
        let has_err: i64 = row.get(4)?;
        Ok((idx, step_type, status, meta, has_err != 0))
    })?;

    let mut prev_ts_ms = 0i64;
    for (idx, step_type, status, meta_opt, has_err) in rows.flatten() {
        let Some(meta_bytes) = meta_opt else {
            continue;
        };
        if meta_bytes.is_empty() {
            continue;
        }
        let sm = parse_step_metadata_blob(&meta_bytes, true);
        let step_ts_ms = if sm.created_at_ms > 0 {
            sm.created_at_ms
        } else {
            prev_ts_ms
        };
        if step_ts_ms > 0 {
            prev_ts_ms = step_ts_ms;
            step_timestamps.push(step_ts_ms);
            step_ts_by_idx.insert(idx, step_ts_ms);
            if step_type == 14 {
                user_prompt_timestamps.push(step_ts_ms);
            } else if step_type == 23 {
                checkpoint_timestamps.push(step_ts_ms);
            }
        }

        if let Some(tool_name) = sm.tool_name {
            if step_ts_ms > 0 {
                // 跳过定时器/用户交互等待类工具，并用 t7(真正开始执行) 到 t8(完成) 避免把流式参数生成时间重复计入工具耗时
                let is_wait_tool = matches!(
                    tool_name.as_str(),
                    "schedule" | "ask_question" | "notify_user"
                );
                if !is_wait_tool {
                    let tool_start_ms = if sm.gen_completed_at_ms > 0 {
                        sm.gen_completed_at_ms
                    } else if sm.first_token_at_ms > 0 {
                        sm.first_token_at_ms
                    } else {
                        sm.created_at_ms
                    };
                    if tool_start_ms > 0 && sm.completed_at_ms > tool_start_ms {
                        let exec_ms = (sm.completed_at_ms - tool_start_ms) as u64;
                        if exec_ms <= MAX_MEASURED_DURATION_MS {
                            tool_exec_durations.push((step_ts_ms, exec_ms));
                        }
                    }
                }
                tool_steps.push(DbToolStep {
                    step_ts_ms,
                    is_err: has_err || status == 7 || status == 4,
                    tools: vec![tool_name],
                });
            }
        }

        if !sm.has_usage {
            continue;
        }

        let is_checkpoint = step_type == 23;
        let gm_opt = if !is_checkpoint && sm.has_gen_ref {
            gm_map.get(&sm.gen_meta_idx)
        } else {
            None
        };

        let gen = gm_opt.map(|g| &g.usage);
        let legacy = |step: Option<u64>, generation: Option<u64>| {
            step.filter(|&n| n != 0).or(generation).unwrap_or_default()
        };
        let input_tokens = legacy(sm.usage.input_tokens, gen.and_then(|g| g.input_tokens));
        let output_tokens = legacy(sm.usage.output_tokens, gen.and_then(|g| g.output_tokens));
        let cache_tokens = legacy(
            sm.usage.cache_read_tokens,
            gen.and_then(|g| g.cache_read_tokens),
        );
        let thinking_tokens = legacy(
            sm.usage.thinking_tokens,
            gen.and_then(|g| g.thinking_tokens),
        );
        if step_ts_ms <= 0 || (input_tokens == 0 && output_tokens == 0 && cache_tokens == 0) {
            continue;
        }

        let (mut requested_model, mut physical_model) = if let Some(gm) = gm_opt {
            (gm.display_model.clone(), gm.physical_model.clone())
        } else if let Some((disp, phy)) = model_id_map.get(&sm.usage.model_id) {
            (disp.clone(), phy.clone())
        } else {
            (String::new(), String::new())
        };

        if requested_model.is_empty() && !physical_model.is_empty() {
            requested_model = physical_model.clone();
        }
        if requested_model.is_empty() {
            requested_model = "Unknown Model".to_string();
        }
        if physical_model.is_empty() {
            physical_model = super::map_physical_model(&requested_model);
        }

        let (ttft_ms, streaming_duration_ms, raw_total_ms) = if is_checkpoint {
            let wall = if sm.completed_at_ms > sm.created_at_ms && sm.created_at_ms > 0 {
                (sm.completed_at_ms - sm.created_at_ms) as u64
            } else {
                0
            };
            (0u64, 0u64, wall)
        } else if let Some(gm) = gm_opt {
            let ttft = gm.ttft_ms;
            let stream = gm.streaming_ms;
            let mut total = ttft.saturating_add(stream);
            if total == 0 && sm.gen_completed_at_ms > sm.created_at_ms && sm.created_at_ms > 0 {
                total = (sm.gen_completed_at_ms - sm.created_at_ms) as u64;
            }
            (ttft, stream, total)
        } else {
            let ttft = if sm.first_token_at_ms > sm.created_at_ms && sm.created_at_ms > 0 {
                (sm.first_token_at_ms - sm.created_at_ms) as u64
            } else {
                0
            };
            let end_ms = if sm.gen_completed_at_ms > sm.created_at_ms {
                sm.gen_completed_at_ms
            } else if sm.completed_at_ms > sm.created_at_ms {
                sm.completed_at_ms
            } else {
                0
            };
            let stream = if end_ms > sm.first_token_at_ms && sm.first_token_at_ms > 0 {
                (end_ms - sm.first_token_at_ms) as u64
            } else {
                0
            };
            let total = if end_ms > sm.created_at_ms && sm.created_at_ms > 0 {
                (end_ms - sm.created_at_ms) as u64
            } else {
                ttft.saturating_add(stream)
            };
            (ttft, stream, total)
        };

        let (duration_ms, tps) = if output_tokens > 0
            && (MIN_MEASURED_DURATION_MS..=MAX_MEASURED_DURATION_MS).contains(&raw_total_ms)
        {
            (
                raw_total_ms,
                (output_tokens as f64 * 1000.0) / raw_total_ms as f64,
            )
        } else {
            (0, 0.0)
        };

        let (context_used_tokens, context_budget_tokens) = gm_opt
            .map(|gm| (gm.context_used_tokens, gm.context_budget_tokens))
            .unwrap_or((0, 0));

        let (time_str, hour) = format_local_time_and_hour(step_ts_ms);
        let is_downgraded = detect_real_downgrade(&requested_model, &physical_model);

        turns.push(DbModelTurn {
            step_index: idx.max(0) as u64,
            created_at_ts: step_ts_ms,
            hour,
            time_str,
            requested_model,
            physical_model,
            is_downgraded,
            input_tokens,
            output_tokens,
            cache_tokens,
            thinking_tokens,
            ttft_ms: if duration_ms > 0 { ttft_ms } else { 0 },
            streaming_duration_ms: if duration_ms > 0 {
                streaming_duration_ms
            } else {
                0
            },
            duration_ms,
            tps,
            context_used_tokens,
            context_budget_tokens,
        });
    }

    let mut api_errors = Vec::new();
    for gm in gm_map.values() {
        if let Some(ref err_msg) = gm.error_message {
            let err_ts = gm
                .last_step_index
                .and_then(|si| step_ts_by_idx.get(&si).copied())
                .unwrap_or(prev_ts_ms);
            if err_ts > 0 {
                let (time_str, _) = format_local_time_and_hour(err_ts);
                let model = if !gm.display_model.is_empty() {
                    gm.display_model.clone()
                } else if !gm.physical_model.is_empty() {
                    gm.physical_model.clone()
                } else {
                    "Unknown Model".to_string()
                };
                api_errors.push(DbApiError {
                    step_ts_ms: err_ts,
                    time_str,
                    code: classify_api_error_code(err_msg),
                    model,
                    message: err_msg.clone(),
                });
            }
        }
    }
    api_errors.sort_by(|a, b| b.step_ts_ms.cmp(&a.step_ts_ms));

    Ok(CachedConversationDb {
        step_timestamps,
        user_prompt_timestamps,
        checkpoint_timestamps,
        tool_exec_durations,
        tool_steps,
        api_errors,
        turns,
    })
}

/// Legacy incremental cache. Metadata is always rechecked before reuse.
pub fn load_or_parse_conversation_db(path: &Path) -> Option<(Arc<CachedConversationDb>, bool)> {
    load_with_hook(path, || {}).ok()
}

fn load_with_hook(
    path: &Path,
    hook: impl FnMut(),
) -> Result<(Arc<CachedConversationDb>, bool), SnapshotError> {
    let source = Source::from_path(path)?;
    let before = source.fingerprint()?;
    let cache = CONV_DB_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let hit = cache.lock().ok().and_then(|guard| {
        let (stamp, data) = guard.get(path)?;
        (*stamp == before).then(|| data.clone())
    });
    if let Some(data) = hit {
        if source.fingerprint()? == before {
            return Ok((data, false));
        }
    }
    let (stamp, parsed) =
        snapshot::read(&source, &mut ScanBudget::default().bytes, hook, |conn| {
            parse_conversation_connection(conn)
        })?;
    let parsed = Arc::new(parsed);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(path.to_owned(), (stamp, parsed.clone()));
    }
    Ok((parsed, true))
}

#[derive(Default)]
pub(super) struct RecordedDb {
    pub recorded: Vec<RecordedTurn>,
    pub skipped_records: u64,
}

struct InvalidProto;

type ProtoResult<T> = Result<T, InvalidProto>;

fn recorded_varint(input: &mut &[u8]) -> ProtoResult<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = input.split_first().ok_or(InvalidProto)?;
        *input = rest;
        // A u64 has only one bit left in the tenth byte, and that byte must terminate.
        if shift == 63 && byte > 1 {
            return Err(InvalidProto);
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Ok(value);
        }
    }
    Err(InvalidProto)
}

fn recorded_fields<'a>(
    mut input: &'a [u8],
    mut visit: impl FnMut(u32, WireValue<'a>) -> ProtoResult<()>,
) -> ProtoResult<()> {
    fn take<'a>(input: &mut &'a [u8], count: usize) -> ProtoResult<&'a [u8]> {
        let (bytes, rest) = input.split_at_checked(count).ok_or(InvalidProto)?;
        *input = rest;
        Ok(bytes)
    }

    while !input.is_empty() {
        let tag = u32::try_from(recorded_varint(&mut input)?).map_err(|_| InvalidProto)?;
        let field = tag >> 3;
        if field == 0 {
            return Err(InvalidProto);
        }
        let value = match tag & 7 {
            0 => WireValue::Varint(recorded_varint(&mut input)?),
            1 => {
                take(&mut input, 8)?;
                WireValue::Fixed64
            }
            2 => {
                let len =
                    usize::try_from(recorded_varint(&mut input)?).map_err(|_| InvalidProto)?;
                WireValue::Bytes(take(&mut input, len)?)
            }
            5 => {
                take(&mut input, 4)?;
                WireValue::Fixed32
            }
            _ => return Err(InvalidProto),
        };
        visit(field, value)?;
    }
    Ok(())
}

impl<'a> WireValue<'a> {
    fn recorded_bytes(self) -> ProtoResult<&'a [u8]> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            _ => Err(InvalidProto),
        }
    }

    fn recorded_varint(self) -> ProtoResult<u64> {
        match self {
            Self::Varint(value) => Ok(value),
            _ => Err(InvalidProto),
        }
    }
}

fn recorded_timestamp(buf: &[u8]) -> ProtoResult<i64> {
    let (mut seconds, mut nanos) = (0, 0);
    recorded_fields(buf, |field, value| {
        match field {
            1 => seconds = value.recorded_varint()? as i64,
            2 => nanos = value.recorded_varint()?,
            _ => {}
        }
        Ok(())
    })?;
    if nanos > 999_999_999 {
        return Err(InvalidProto);
    }
    seconds
        .checked_mul(1_000)
        .and_then(|ms| ms.checked_add((nanos / 1_000_000) as i64))
        .ok_or(InvalidProto)
}

fn recorded_usage(buf: &[u8]) -> ProtoResult<ProtoUsage> {
    let mut usage = ProtoUsage::default();
    recorded_fields(buf, |field, value| {
        match field {
            2 => usage.input_tokens = Some(value.recorded_varint()?),
            3 => usage.output_tokens = Some(value.recorded_varint()?),
            5 => usage.cache_read_tokens = Some(value.recorded_varint()?),
            9 => usage.thinking_tokens = Some(value.recorded_varint()?),
            _ => {}
        }
        Ok(())
    })?;
    Ok(usage)
}

fn recorded_generation(buf: &[u8]) -> ProtoResult<(ProtoUsage, Option<String>)> {
    let mut usage = ProtoUsage::default();
    let (mut physical, mut display) = (None, None);
    let mut found = false;
    recorded_fields(buf, |field, value| {
        if field == 1 {
            found = true;
            recorded_fields(value.recorded_bytes()?, |field, value| {
                match field {
                    4 => usage = recorded_usage(value.recorded_bytes()?)?,
                    19 | 21 => {
                        let text = std::str::from_utf8(value.recorded_bytes()?)
                            .map_err(|_| InvalidProto)?;
                        if let Some(label) = scan::bounded_label(text.trim()) {
                            if field == 19 {
                                physical = Some(label);
                            } else {
                                display = Some(label);
                            }
                        }
                    }
                    _ => {} // Unused nested legacy messages remain opaque.
                }
                Ok(())
            })?;
        }
        Ok(())
    })?;
    if !found {
        return Err(InvalidProto);
    }
    Ok((usage, physical.or(display).map(str::to_owned)))
}

fn recorded_step(buf: &[u8]) -> ProtoResult<(i64, Option<ProtoUsage>, Option<u64>)> {
    let (mut timestamp, mut usage, mut reference) = (0, None, None);
    recorded_fields(buf, |field, value| {
        match field {
            1 => timestamp = recorded_timestamp(value.recorded_bytes()?)?,
            9 => usage = Some(recorded_usage(value.recorded_bytes()?)?),
            20 => {
                // An omitted proto3 field 3 refers to generation index 0.
                let mut index = 0;
                recorded_fields(value.recorded_bytes()?, |field, value| {
                    if field == 3 {
                        index = value.recorded_varint()?;
                    }
                    Ok(())
                })?;
                reference = Some(index);
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok((timestamp, usage, reference))
}

fn parse_recorded_connection(conn: &Connection, limit: usize) -> rusqlite::Result<RecordedDb> {
    use rusqlite::types::ValueRef;

    let mut parsed = RecordedDb::default();
    let mut generation = HashMap::new();
    let has_gen_metadata: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'gen_metadata')",
        [],
        |row| row.get(0),
    )?;
    if has_gen_metadata {
        let mut stmt = conn.prepare("SELECT idx, data FROM gen_metadata ORDER BY idx LIMIT ?1")?;
        let mut rows = stmt.query([scan::MAX_TURNS as i64 + 1])?;
        for i in 0..=scan::MAX_TURNS {
            let Some(row) = rows.next()? else { break };
            if i == scan::MAX_TURNS {
                parsed.skipped_records += 1;
                break;
            }
            let (Ok(idx), Ok(ValueRef::Blob(data))) = (row.get::<_, u64>(0), row.get_ref(1)) else {
                parsed.skipped_records += 1;
                continue;
            };
            match (data.len() <= scan::MAX_ROW_BYTES)
                .then(|| recorded_generation(data))
                .transpose()
            {
                Ok(Some(record)) => {
                    generation.insert(idx, record);
                }
                _ => parsed.skipped_records += 1,
            }
        }
    }

    // Do not read legacy status/error columns or build the rich timeline, even
    // for conversations that have no usage and fall back to their transcript.
    let max_steps = scan::MAX_TURNS * 4;
    let mut stmt = conn.prepare("SELECT step_type, metadata FROM steps ORDER BY idx LIMIT ?1")?;
    let mut rows = stmt.query([max_steps as i64 + 1])?;
    for i in 0..=max_steps {
        let Some(row) = rows.next()? else { break };
        if i == max_steps || parsed.recorded.len() == limit {
            parsed.skipped_records += 1;
            break;
        }
        let data = match (row.get::<_, i64>(0), row.get_ref(1)) {
            (Ok(step_type), Ok(ValueRef::Blob(data))) if data.len() <= scan::MAX_ROW_BYTES => {
                (step_type, data)
            }
            (Ok(_), Ok(ValueRef::Null)) => continue,
            _ => {
                parsed.skipped_records += 1;
                continue;
            }
        };
        let (step_type, bytes) = data;
        let (timestamp_ms, usage, reference) = match recorded_step(bytes) {
            Ok(step) => step,
            Err(_) => {
                parsed.skipped_records += 1;
                continue;
            }
        };
        let Some(usage) = usage else { continue };
        let generation = reference
            .filter(|_| step_type != 23)
            .and_then(|idx| generation.get(&idx));
        let gen = generation.map(|(usage, _)| usage);
        let tokens = TokenCounts::antigravity(
            usage.input_tokens.or(gen.and_then(|g| g.input_tokens)),
            usage
                .cache_read_tokens
                .or(gen.and_then(|g| g.cache_read_tokens)),
            usage.output_tokens.or(gen.and_then(|g| g.output_tokens)),
            usage
                .thinking_tokens
                .or(gen.and_then(|g| g.thinking_tokens)),
        );
        if tokens == TokenCounts::default() {
            continue;
        }
        if timestamp_ms > 0 {
            parsed.recorded.push(RecordedTurn {
                timestamp_ms,
                model: generation.and_then(|(_, name)| name.clone()),
                tokens,
            });
        } else {
            parsed.skipped_records += 1;
        }
    }
    Ok(parsed)
}

pub(super) fn read_recorded(
    source: &Source,
    budget: &mut ScanBudget,
) -> Result<RecordedDb, SnapshotError> {
    snapshot::read(
        source,
        &mut budget.bytes,
        || {},
        |conn| parse_recorded_connection(conn, budget.turns),
    )
    .map(|(_, report)| report)
}

pub fn retain_live_db_cache(live_paths: &HashSet<PathBuf>) {
    if let Some(cache) = CONV_DB_CACHE.get() {
        if let Ok(mut guard) = cache.lock() {
            guard.retain(|p, _| live_paths.contains(p));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn encode_field_varint(field_num: u32, v: u64, out: &mut Vec<u8>) {
        encode_varint(((field_num as u64) << 3) | 0, out);
        encode_varint(v, out);
    }

    fn encode_field_bytes(field_num: u32, data: &[u8], out: &mut Vec<u8>) {
        encode_varint(((field_num as u64) << 3) | 2, out);
        encode_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    fn encode_ts_or_dur(secs: u64, nanos: u64) -> Vec<u8> {
        let mut b = Vec::new();
        if secs > 0 {
            encode_field_varint(1, secs, &mut b);
        }
        if nanos > 0 {
            encode_field_varint(2, nanos, &mut b);
        }
        b
    }

    fn populate_conversation(conn: &Connection, input: u64) {
        conn.execute_batch(
            "CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB, size INTEGER DEFAULT 0);
             CREATE TABLE steps (
                idx INTEGER PRIMARY KEY,
                step_type INTEGER NOT NULL DEFAULT 0,
                status INTEGER NOT NULL DEFAULT 0,
                metadata BLOB,
                error_details BLOB
             );",
        )
        .unwrap();

        // Build gen_metadata idx=0 (TTFT=7.656s, stream=5.165s -> total=12.821s, out=1040, think=178, ctx=139400/512000)
        let mut usage_b = Vec::new();
        encode_field_varint(1, 1417, &mut usage_b);
        encode_field_varint(2, input, &mut usage_b);
        encode_field_varint(3, 1040, &mut usage_b);
        encode_field_varint(5, 135547, &mut usage_b);
        encode_field_varint(9, 178, &mut usage_b);
        encode_field_varint(10, 862, &mut usage_b);

        let mut ctx_inner = Vec::new();
        encode_field_varint(1, 139400, &mut ctx_inner);
        encode_field_varint(4, 512000, &mut ctx_inner);
        let mut ctx_outer = Vec::new();
        encode_field_bytes(10, &ctx_inner, &mut ctx_outer);

        let mut gm_inner = Vec::new();
        encode_field_varint(3, 1417, &mut gm_inner);
        encode_field_bytes(4, &usage_b, &mut gm_inner);
        encode_field_bytes(9, &ctx_outer, &mut gm_inner);
        encode_field_bytes(11, &encode_ts_or_dur(7, 656_000_000), &mut gm_inner);
        encode_field_bytes(12, &encode_ts_or_dur(5, 165_000_000), &mut gm_inner);
        encode_field_bytes(19, b"gemini-4-argon", &mut gm_inner);
        encode_field_bytes(21, b"Gemini 4 Argon (High)", &mut gm_inner);

        let mut gm_outer = Vec::new();
        encode_field_bytes(1, &gm_inner, &mut gm_outer);
        conn.execute(
            "INSERT INTO gen_metadata (idx, data) VALUES (0, ?1)",
            [&gm_outer],
        )
        .unwrap();

        // Step 1: PLANNER_RESPONSE (step_type=15) with protobuf3 default gen_meta_idx=0 omitted on wire
        let mut step1_ref = Vec::new();
        encode_field_bytes(1, b"traj-1", &mut step1_ref);
        let mut step1_meta = Vec::new();
        encode_field_bytes(1, &encode_ts_or_dur(1_795_658_000, 0), &mut step1_meta);
        encode_field_bytes(9, &usage_b, &mut step1_meta);
        encode_field_bytes(20, &step1_ref, &mut step1_meta);
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, metadata, error_details) VALUES (1, 15, 3, ?1, NULL)",
            [&step1_meta],
        )
        .unwrap();

        // Step 2: Tool call (read_file) with error_details
        let mut tool_msg = Vec::new();
        encode_field_bytes(2, b"read_file", &mut tool_msg);
        let mut step2_meta = Vec::new();
        encode_field_bytes(1, &encode_ts_or_dur(1_795_658_013, 0), &mut step2_meta);
        encode_field_bytes(4, &tool_msg, &mut step2_meta);
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, metadata, error_details) VALUES (2, 132, 7, ?1, ?2)",
            rusqlite::params![&step2_meta, b"err".as_slice()],
        )
        .unwrap();

        // Step 3: CHECKPOINT (step_type=23) — must use wall-clock (t8 - t1 = 50s), NOT borrow gm idx=0's 12.8s!
        let mut cp_usage = Vec::new();
        encode_field_varint(1, 1417, &mut cp_usage);
        encode_field_varint(2, 500_000, &mut cp_usage);
        encode_field_varint(3, 5_000, &mut cp_usage);
        encode_field_varint(9, 100, &mut cp_usage);
        let mut step3_meta = Vec::new();
        encode_field_bytes(1, &encode_ts_or_dur(1_795_658_020, 0), &mut step3_meta);
        encode_field_bytes(8, &encode_ts_or_dur(1_795_658_070, 0), &mut step3_meta);
        encode_field_bytes(9, &cp_usage, &mut step3_meta);
        encode_field_bytes(20, &step1_ref, &mut step3_meta);
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, metadata, error_details) VALUES (3, 23, 3, ?1, NULL)",
            [&step3_meta],
        )
        .unwrap();
    }

    #[test]
    fn wal_without_shm_reads_without_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = temp.path();
        let source = fixture.join("source");
        std::fs::create_dir_all(&source).unwrap();
        let writer_path = fixture.join("conversation.db");
        let writer = Connection::open(&writer_path).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        populate_conversation(&writer, 1417);
        let path = source.join("conversation.db");
        let wal = wal_path_for(&path);
        std::fs::copy(&writer_path, &path).unwrap();
        std::fs::copy(wal_path_for(&writer_path), &wal).unwrap();
        let before = [std::fs::read(&path).unwrap(), std::fs::read(&wal).unwrap()];
        let (parsed, _) = load_or_parse_conversation_db(&path).unwrap();
        assert_eq!(parsed.turns[0].input_tokens, 1417);
        assert_eq!(parsed.turns[0].output_tokens, 1040);
        assert_eq!(
            std::fs::read_dir(&source).unwrap().count(),
            2,
            "SQLite created files in the source directory"
        );
        assert_eq!(
            [std::fs::read(&path).unwrap(), std::fs::read(&wal).unwrap()],
            before
        );
    }

    #[test]
    fn shared_report_skips_malformed_protobuf_in_wal_and_keeps_valid_rows() {
        use crate::{collect, SourceStatus, UsageRange, UsageRoot, UsageRoots};

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let conversations = home.join(".gemini/antigravity/conversations");
        std::fs::create_dir_all(&conversations).unwrap();
        let writer_path = home.join("writer.db");
        let writer = Connection::open(&writer_path).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        populate_conversation(&writer, 1417);

        let mut usage = Vec::new();
        encode_field_varint(2, 9, &mut usage);
        encode_field_varint(3, 1, &mut usage);
        encode_field_varint(5, 0, &mut usage);
        let timestamp = encode_ts_or_dur(1_795_658_000, 0);
        let step = |timestamp: &[u8], usage: &[u8]| {
            let mut bytes = Vec::new();
            encode_field_bytes(1, timestamp, &mut bytes);
            encode_field_bytes(9, usage, &mut bytes);
            bytes
        };
        let valid = step(&timestamp, &usage);
        let mut invalid_tag = vec![0];
        invalid_tag.extend_from_slice(&valid);
        let mut truncated_step = valid.clone();
        truncated_step.extend([0xa2, 0x01, 0x05]); // Gen reference length 5, no payload.
        let mut truncated_time = timestamp.clone();
        truncated_time.push(0x10); // Nanos field without its value.
        let mut overflow_usage = usage.clone();
        overflow_usage.extend([
            0x10, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 2,
        ]);
        let mut wrong_wire_usage = usage.clone();
        encode_field_bytes(3, b"not a varint", &mut wrong_wire_usage);
        let mut truncated_ref = valid.clone();
        encode_field_bytes(20, &[0x18, 0x80], &mut truncated_ref);
        for (idx, data) in [
            invalid_tag,
            truncated_step,
            step(&truncated_time, &usage),
            step(&timestamp, &overflow_usage),
            step(&timestamp, &wrong_wire_usage),
            truncated_ref,
        ]
        .iter()
        .enumerate()
        {
            writer
                .execute(
                    "INSERT INTO steps (idx, step_type, metadata) VALUES (?1, 15, ?2)",
                    rusqlite::params![idx as i64 + 4, data],
                )
                .unwrap();
        }
        let mut gen_inner = Vec::new();
        encode_field_bytes(4, &overflow_usage, &mut gen_inner);
        encode_field_bytes(19, b"invalid-model", &mut gen_inner);
        let mut gen_blob = Vec::new();
        encode_field_bytes(1, &gen_inner, &mut gen_blob);
        writer
            .execute(
                "INSERT INTO gen_metadata (idx, data) VALUES (1, ?1)",
                [&gen_blob],
            )
            .unwrap();
        let mut valid_neighbor = valid;
        let mut reference = Vec::new();
        encode_field_varint(3, 1, &mut reference);
        encode_field_bytes(20, &reference, &mut valid_neighbor);
        // Unused nested legacy timing is opaque to the recorded projection.
        encode_field_bytes(6, &[0x80], &mut valid_neighbor);
        writer
            .execute(
                "INSERT INTO steps (idx, step_type, metadata) VALUES (10, 15, ?1)",
                [&valid_neighbor],
            )
            .unwrap();

        let path = conversations.join("synthetic.db");
        let wal = wal_path_for(&path);
        std::fs::copy(&writer_path, &path).unwrap();
        std::fs::copy(wal_path_for(&writer_path), &wal).unwrap();
        let inventory = || {
            let mut entries: Vec<_> = std::fs::read_dir(&conversations)
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    let metadata = entry.metadata().unwrap();
                    (
                        entry.file_name(),
                        metadata.modified().unwrap(),
                        std::fs::read(entry.path()).unwrap(),
                    )
                })
                .collect();
            entries.sort();
            entries
        };
        let before = inventory();
        assert_eq!(before.len(), 2);
        let report = collect(
            &UsageRoots {
                antigravity_home: Some(UsageRoot {
                    path: home,
                    explicit: true,
                }),
                gemini_home: None,
            },
            UsageRange::default(),
            &chrono::Utc,
        )
        .unwrap();
        assert_eq!(
            inventory(),
            before,
            "recorded reader mutated DB/WAL or created a sidecar"
        );
        let source = &report.sources[0];
        assert_eq!(source.status, SourceStatus::Partial);
        assert_eq!(source.skipped_files, 0);
        assert_eq!(source.skipped_records, 7);
        assert_eq!(source.summary.recorded_turns, 3);
        assert_eq!(source.summary.tokens.output, Some(6_041));
        assert!(source
            .models
            .iter()
            .all(|m| m.model.as_deref() != Some("invalid-model")));
    }

    #[test]
    fn changing_snapshot_is_not_cached() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("session.db");
        let replace = |input| {
            let replacement = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
            populate_conversation(&Connection::open(replacement.path()).unwrap(), input);
            replacement.persist(&path).unwrap();
        };
        replace(100);
        let mut changes = 0;
        let (parsed, cold) = load_with_hook(&path, || {
            if changes == 0 {
                replace(200);
            }
            changes += 1;
        })
        .unwrap();
        assert!(cold);
        assert_eq!(changes, 2);
        assert_eq!(parsed.turns[0].input_tokens, 200);
        assert!(!load_with_hook(&path, || panic!("cache miss")).unwrap().1);

        replace(300);
        assert!(load_with_hook(&path, || {
            replace(400 + changes);
            changes += 1;
        })
        .is_err());
        let (parsed, cold) = load_with_hook(&path, || {}).unwrap();
        assert!(cold);
        assert_eq!(parsed.turns[0].input_tokens, 403);
    }

    #[test]
    fn recorded_db_does_not_require_legacy_columns_and_skips_bad_rows() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("fixture.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, metadata BLOB); INSERT INTO steps VALUES (1, 15, 'bad metadata');").unwrap();
        let mut usage = Vec::new();
        encode_field_varint(2, 7, &mut usage);
        encode_field_varint(3, 3, &mut usage);
        encode_field_varint(5, 0, &mut usage);
        let mut metadata = Vec::new();
        encode_field_bytes(1, &encode_ts_or_dur(1_795_658_000, 0), &mut metadata);
        encode_field_bytes(9, &usage, &mut metadata);
        conn.execute("INSERT INTO steps VALUES (2, 15, ?1)", [&metadata])
            .unwrap();
        drop(conn);
        let parsed = read_recorded(
            &Source::from_path(&path).unwrap(),
            &mut ScanBudget::default(),
        )
        .unwrap();
        assert_eq!(parsed.skipped_records, 1);
        assert_eq!(parsed.recorded.len(), 1);
        assert_eq!(parsed.recorded[0].tokens.total, Some(10));
    }

    #[test]
    fn bad_db_falls_back_without_double_counting() {
        use crate::{ScanBudget, UsageRoot};
        let dir = tempfile::tempdir().unwrap();
        let root = UsageRoot {
            path: dir.path().canonicalize().unwrap(),
            explicit: true,
        };
        for (host, output) in [("antigravity-ide", 7), ("antigravity-cli", 17)] {
            let logs = root
                .path
                .join(format!(".gemini/{host}/brain/same/.system_generated/logs"));
            std::fs::create_dir_all(&logs).unwrap();
            std::fs::write(logs.join("transcript.jsonl"), format!(r#"{{"type":"PLANNER_RESPONSE","created_at":"2026-11-26T01:47:54Z","input_tokens":12,"cache_read_tokens":0,"output_tokens":{output},"thinking":"estimated"}}"#)).unwrap();
        }
        let db = root
            .path
            .join(".gemini/antigravity-ide/conversations/same.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        populate_conversation(&Connection::open(&db).unwrap(), 1417);
        let [desktop, cli] = super::super::read(&root, &mut ScanBudget::default());
        assert!(!desktop.partial);
        assert_eq!(desktop.turns.len(), 2); // planner response and checkpoint, not transcript
        assert_eq!(desktop.turns[0].record.tokens.output, Some(1040));
        assert_eq!(desktop.turns[0].record.tokens.thoughts, Some(178));
        assert_eq!(cli.turns.len(), 1);
        assert_eq!(cli.turns[0].record.tokens.output, Some(17));
        assert_eq!(cli.turns[0].record.tokens.thoughts, None);

        std::fs::write(&db, b"not SQLite").unwrap();
        let [desktop, _] = super::super::read(&root, &mut ScanBudget::default());
        assert!(desktop.partial);
        assert_eq!(desktop.turns.len(), 1);
        assert_eq!(desktop.turns[0].record.tokens.output, Some(7));
        let empty = dir.path().join("empty.db");
        let conn = Connection::open(&empty).unwrap();
        conn.execute_batch("CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, metadata BLOB, error_details BLOB);").unwrap();
        drop(conn);
        std::fs::copy(empty, db).unwrap();
        let [desktop, _] = super::super::read(&root, &mut ScanBudget::default());
        assert!(!desktop.partial);
        assert_eq!(desktop.turns.len(), 1);
        assert_eq!(desktop.turns[0].record.tokens.output, Some(7));
    }

    #[test]
    fn legacy_reader_keeps_valid_turns_when_neighbor_rows_have_wrong_types() {
        let conn = Connection::open_in_memory().unwrap();
        populate_conversation(&conn, 3814);
        conn.execute_batch(
            "INSERT INTO gen_metadata (idx, data) VALUES (1, 'not a blob');
             INSERT INTO steps (idx, step_type, status, metadata) VALUES (4, 15, 'bad', X'00');",
        )
        .unwrap();
        let parsed = parse_conversation_connection(&conn).unwrap();
        assert_eq!(parsed.turns.len(), 2);
        assert_eq!(parsed.turns[0].ttft_ms, 7_656);
    }

    #[test]
    fn legacy_reader_accepts_steps_if_gen_metadata_schema_is_unusable() {
        let conn = Connection::open_in_memory().unwrap();
        populate_conversation(&conn, 3814);
        conn.execute_batch("ALTER TABLE gen_metadata RENAME COLUMN data TO other_data;")
            .unwrap();
        assert_eq!(parse_conversation_connection(&conn).unwrap().turns.len(), 2);
    }

    #[test]
    fn parses_conversation_db_gen_metadata_and_steps_with_exact_ttft_thinking_and_checkpoint() {
        let conn = Connection::open_in_memory().unwrap();
        populate_conversation(&conn, 3814);
        let parsed = parse_conversation_connection(&conn).unwrap();
        assert_eq!(parsed.step_timestamps.len(), 3);
        assert_eq!(parsed.tool_steps.len(), 1);
        assert_eq!(parsed.tool_steps[0].tools, vec!["read_file"]);
        assert!(parsed.tool_steps[0].is_err);

        assert_eq!(parsed.turns.len(), 2);
        let t0 = &parsed.turns[0];
        assert_eq!(t0.requested_model, "Gemini 4 Argon (High)");
        assert_eq!(t0.physical_model, "gemini-4-argon");
        assert_eq!(t0.thinking_tokens, 178);
        assert_eq!(t0.ttft_ms, 7_656);
        assert_eq!(t0.streaming_duration_ms, 5_165);
        assert_eq!(t0.duration_ms, 12_821);
        assert!((t0.tps - (1040.0 * 1000.0 / 12_821.0)).abs() < 1e-4);
        assert_eq!(t0.context_used_tokens, 139_400);
        assert_eq!(t0.context_budget_tokens, 512_000);
        assert!(!t0.is_downgraded);

        let t1 = &parsed.turns[1];
        assert_eq!(t1.requested_model, "Gemini 4 Argon (High)");
        assert_eq!(t1.duration_ms, 50_000);
        assert_eq!(t1.ttft_ms, 0);
        assert!((t1.tps - 100.0).abs() < 1e-4);
    }
}
