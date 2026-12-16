use futures::StreamExt;
use serde_json::Value;
use std::path::PathBuf;
use tokio::fs;

use crate::proxy::config::DebugLoggingConfig;

const DEBUG_STREAM_HEAD_BYTES: usize = 256 * 1024;
const DEBUG_STREAM_TAIL_BYTES: usize = 256 * 1024;

struct BoundedStreamCapture {
    head: Vec<u8>,
    tail: Vec<u8>,
    total_bytes: usize,
}

impl BoundedStreamCapture {
    fn new() -> Self {
        Self {
            head: Vec::with_capacity(DEBUG_STREAM_HEAD_BYTES),
            tail: Vec::with_capacity(DEBUG_STREAM_TAIL_BYTES),
            total_bytes: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(bytes.len());
        let head_len = (DEBUG_STREAM_HEAD_BYTES - self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..head_len]);
        let remaining = &bytes[head_len..];
        if remaining.len() >= DEBUG_STREAM_TAIL_BYTES {
            self.tail.clear();
            self.tail
                .extend_from_slice(&remaining[remaining.len() - DEBUG_STREAM_TAIL_BYTES..]);
        } else if !remaining.is_empty() {
            let overflow = self
                .tail
                .len()
                .saturating_add(remaining.len())
                .saturating_sub(DEBUG_STREAM_TAIL_BYTES);
            if overflow > 0 {
                self.tail.drain(..overflow);
            }
            self.tail.extend_from_slice(remaining);
        }
    }

    fn truncated(&self) -> bool {
        self.total_bytes > self.head.len() + self.tail.len()
    }

    fn bounded_bytes(&self) -> Vec<u8> {
        let marker = b"\n...[debug stream truncated]...\n";
        let mut bytes = Vec::with_capacity(
            self.head.len() + self.tail.len() + usize::from(self.truncated()) * marker.len(),
        );
        bytes.extend_from_slice(&self.head);
        if self.truncated() {
            bytes.extend_from_slice(marker);
        }
        bytes.extend_from_slice(&self.tail);
        bytes
    }
}

fn sanitize_trace_id_for_filename(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect();
    let trimmed = sanitized.trim_matches('_');
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        sanitized
    }
}

fn build_filename(prefix: &str, trace_id: Option<&str>) -> String {
    let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S%.3f");
    let tid = trace_id
        .map(sanitize_trace_id_for_filename)
        .unwrap_or_else(|| "unknown".to_string());
    format!("{}_{}_{}.json", ts, tid, prefix)
}

fn resolve_output_dir(cfg: &DebugLoggingConfig) -> Option<PathBuf> {
    // An empty path joins filenames relative to the process working directory,
    // but usage cannot enumerate it. Match the cleared Settings field (#4303).
    if let Some(dir) = cfg.output_dir.as_ref().filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Ok(data_dir) = crate::modules::account::get_data_dir() {
        return Some(data_dir.join("debug_logs"));
    }
    None
}

fn resolve_exchange_output_dir(cfg: &DebugLoggingConfig) -> Option<PathBuf> {
    resolve_output_dir(cfg).map(|dir| dir.join("debug_exchanges"))
}

#[derive(Debug, Default, serde::Serialize)]
pub struct DebugFileUsage {
    pub file_count: u64,
    pub total_bytes: u64,
}

// Match build_filename and the known writers in each directory. This is an
// estimate for display, not proof of ownership for deleting files (#4303).
fn is_debug_file(name: &str, exchange: bool) -> bool {
    let Some((stamp, rest)) = name.split_at_checked(19) else {
        return false;
    };
    let Some(stem) = rest.strip_prefix('_').and_then(|s| s.strip_suffix(".json")) else {
        return false;
    };
    // A collision adds a compact UUID before .json. Keep the original trace
    // and kind checks for both legacy files and collision files.
    let stem = match stem.rsplit_once('.') {
        Some((base, suffix))
            if suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            base
        }
        Some(_) => return false,
        None => stem,
    };
    let kinds: &[&str] = if exchange {
        &[
            "original_request",
            "v1internal_request",
            "normalized_interaction_ledger",
            "exchange_summary",
            "upstream_response",
            "converted_codex_response",
            "codex_websocket_raw_request",
            "codex_websocket_local_response",
            "codex_websocket_converted_response",
        ]
    } else {
        &[
            "original_request",
            "v1internal_request",
            "endpoint_fallback",
            "upstream_response_error",
        ]
    };
    kinds.iter().any(|kind| {
        stem.strip_suffix(*kind)
            .and_then(|s| s.strip_suffix('_'))
            .is_some_and(|id| {
                !id.is_empty()
                    && id.len() <= 96
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
    }) && chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d_%H%M%S%.3f").is_ok()
}

pub(crate) fn debug_file_usage(cfg: &DebugLoggingConfig) -> Result<DebugFileUsage, String> {
    let root = resolve_output_dir(cfg).ok_or("Debug directory unavailable")?;
    let mut usage = DebugFileUsage::default();
    for (dir, exchange) in [(&root, false), (&root.join("debug_exchanges"), true)] {
        let metadata = match std::fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.to_string()),
        };
        if !metadata.is_dir() {
            if exchange {
                break;
            }
            return Err("Expected a regular debug directory".into());
        }
        for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if !entry
                .file_name()
                .to_str()
                .is_some_and(|s| is_debug_file(s, exchange))
            {
                continue;
            }
            // DirEntry::metadata does not follow symbolic links. A concurrent
            // cleanup may have removed the file since enumeration.
            match entry.metadata() {
                Ok(meta) if meta.is_file() => {
                    usage.file_count += 1;
                    usage.total_bytes = usage.total_bytes.saturating_add(meta.len());
                }
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    Ok(usage)
}

// A timestamp and a trace ID are not unique under concurrent retries (#4303).
// Never truncate an earlier capture, even when two processes share a directory.
async fn write_new_payload(path: PathBuf, bytes: Vec<u8>) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let create = |path: &std::path::Path| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
        };
        let mut file = match create(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let suffix = uuid::Uuid::new_v4().simple();
                create(&path.with_extension(format!("{suffix}.json")))?
            }
            result => result?,
        };
        file.write_all(&bytes)
    })
    .await?
}

pub async fn write_debug_payload(
    cfg: &DebugLoggingConfig,
    trace_id: Option<&str>,
    prefix: &str,
    payload: &Value,
) {
    if !is_enabled(cfg) {
        return;
    }

    let output_dir = match resolve_output_dir(cfg) {
        Some(dir) => dir,
        None => {
            tracing::warn!("[Debug-Log] Enabled but output_dir is not available.");
            return;
        }
    };

    if let Err(e) = fs::create_dir_all(&output_dir).await {
        tracing::warn!("[Debug-Log] Failed to create output dir: {}", e);
        return;
    }

    let filename = build_filename(prefix, trace_id);
    let path = output_dir.join(filename);

    match serde_json::to_vec(payload) {
        Ok(bytes) => {
            if let Err(e) = write_new_payload(path, bytes).await {
                tracing::warn!("[Debug-Log] Failed to write file: {}", e);
            }
        }
        Err(e) => {
            tracing::warn!("[Debug-Log] Failed to serialize payload: {}", e);
        }
    }
}

pub async fn write_exchange_payload(
    cfg: &DebugLoggingConfig,
    trace_id: Option<&str>,
    prefix: &str,
    payload: &Value,
) {
    if !is_enabled(cfg) {
        return;
    }

    let output_dir = match resolve_exchange_output_dir(cfg) {
        Some(dir) => dir,
        None => {
            tracing::warn!("[Debug-Exchange] Enabled but output_dir is not available.");
            return;
        }
    };

    if let Err(e) = fs::create_dir_all(&output_dir).await {
        tracing::warn!("[Debug-Exchange] Failed to create output dir: {}", e);
        return;
    }

    let filename = build_filename(prefix, trace_id);
    let path = output_dir.join(filename);

    match serde_json::to_vec(payload) {
        Ok(bytes) => {
            if let Err(e) = write_new_payload(path, bytes).await {
                tracing::warn!("[Debug-Exchange] Failed to write file: {}", e);
            }
        }
        Err(e) => {
            tracing::warn!("[Debug-Exchange] Failed to serialize payload: {}", e);
        }
    }
}

pub fn is_enabled(cfg: &DebugLoggingConfig) -> bool {
    // The live console subscribes to tracing events, not full request/response files (#4303).
    cfg.enabled
}

/// 解析 SSE 流式数据，提取 thinking 和正文内容
fn parse_sse_stream(raw: &str) -> (String, String) {
    let mut thinking_parts: Vec<String> = Vec::new();
    let mut content_parts: Vec<String> = Vec::new();

    for line in raw.lines() {
        let line = line.trim();
        if !line.starts_with("data: ") {
            continue;
        }
        let json_str = &line[6..]; // 去掉 "data: " 前缀
        if json_str.is_empty() || json_str == "[DONE]" {
            continue;
        }

        // 尝试解析 JSON
        if let Ok(parsed) = serde_json::from_str::<Value>(json_str) {
            // Gemini/v1internal 格式: response.candidates[0].content.parts[0]
            if let Some(candidates) = parsed
                .get("response")
                .and_then(|r| r.get("candidates"))
                .and_then(|c| c.as_array())
            {
                for candidate in candidates {
                    if let Some(parts) = candidate
                        .get("content")
                        .and_then(|c| c.get("parts"))
                        .and_then(|p| p.as_array())
                    {
                        for part in parts {
                            let text = part.get("text").and_then(|t| t.as_str()).unwrap_or("");
                            let is_thought = part
                                .get("thought")
                                .and_then(|t| t.as_bool())
                                .unwrap_or(false);

                            if !text.is_empty() {
                                if is_thought {
                                    thinking_parts.push(text.to_string());
                                } else {
                                    content_parts.push(text.to_string());
                                }
                            }
                        }
                    }
                }
            }
            // OpenAI 格式兼容: choices[0].delta.content
            else if let Some(choices) = parsed.get("choices").and_then(|c| c.as_array()) {
                for choice in choices {
                    if let Some(delta) = choice.get("delta") {
                        if let Some(content) = delta.get("content").and_then(|c| c.as_str()) {
                            if !content.is_empty() {
                                content_parts.push(content.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    (thinking_parts.join(""), content_parts.join(""))
}

pub fn wrap_stream_with_debug<S, E>(
    stream: std::pin::Pin<Box<S>>,
    cfg: DebugLoggingConfig,
    trace_id: String,
    prefix: &'static str,
    meta: Value,
) -> std::pin::Pin<Box<dyn futures::Stream<Item = Result<bytes::Bytes, E>> + Send>>
where
    S: futures::Stream<Item = Result<bytes::Bytes, E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    if !is_enabled(&cfg) {
        return stream;
    }

    let wrapped = async_stream::stream! {
        let mut capture = BoundedStreamCapture::new();
        let mut inner = stream;
        while let Some(item) = inner.next().await {
            if let Ok(bytes) = &item {
                capture.push(bytes);
            }
            yield item;
        }

        let raw_text = String::from_utf8_lossy(&capture.bounded_bytes()).to_string();
        let (thinking_content, response_content) = parse_sse_stream(&raw_text);

        let mut payload = serde_json::json!({
            "kind": prefix,
            "trace_id": trace_id,
            "meta": meta,
            "raw_stream": raw_text,
            "raw_stream_bytes": capture.total_bytes,
            "truncated": capture.truncated(),
        });

        // 只有在有内容时才添加对应字段
        if !thinking_content.is_empty() {
            payload["thinking_content"] = serde_json::Value::String(thinking_content);
        }
        if !response_content.is_empty() {
            payload["response_content"] = serde_json::Value::String(response_content);
        }

        write_exchange_payload(&cfg, Some(&payload["trace_id"].as_str().unwrap_or("unknown")), prefix, &payload).await;
    };

    Box::pin(wrapped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{stream, StreamExt};

    #[cfg(unix)]
    #[test]
    fn usage_skips_linked_files_and_exchange_directories() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let name = build_filename("original_request", None);
        let target = outside.path().join(&name);
        std::fs::write(&target, "other").unwrap();
        symlink(&target, tmp.path().join(&name)).unwrap();
        symlink(outside.path(), tmp.path().join("debug_exchanges")).unwrap();
        let cfg = DebugLoggingConfig {
            enabled: false,
            output_dir: Some(tmp.path().to_string_lossy().into_owned()),
        };
        assert_eq!(debug_file_usage(&cfg).unwrap().file_count, 0);
    }

    #[test]
    fn empty_debug_directory_uses_the_default_for_writes_and_usage() {
        let guard = crate::modules::config::TestDataDirGuard::new("empty_debug_dir");
        let cfg: DebugLoggingConfig = serde_json::from_value(serde_json::json!({
            "enabled": true, "output_dir": ""
        }))
        .unwrap();
        let root = guard.dir.join("debug_logs");
        let exchanges = root.join("debug_exchanges");
        assert_eq!(resolve_output_dir(&cfg).as_ref(), Some(&root));
        assert_eq!(resolve_exchange_output_dir(&cfg).as_ref(), Some(&exchanges));

        std::fs::create_dir_all(&exchanges).unwrap();
        std::fs::write(root.join(build_filename("original_request", None)), b"{}").unwrap();
        std::fs::write(
            exchanges.join(build_filename("upstream_response", None)),
            b"[]",
        )
        .unwrap();
        let usage = debug_file_usage(&cfg).unwrap();
        assert_eq!((usage.file_count, usage.total_bytes), (2, 4));
    }

    #[tokio::test]
    async fn existing_capture_is_not_truncated_on_collision() {
        let tmp = tempfile::tempdir().unwrap();
        let name = build_filename("original_request", Some("same"));
        let path = tmp.path().join(&name);
        std::fs::write(&path, b"old").unwrap();
        write_new_payload(path.clone(), b"new".to_vec())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        let other = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|p| p != &path)
            .unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"new");
        assert!(is_debug_file(
            other.file_name().unwrap().to_str().unwrap(),
            false
        ));
        assert!(!is_debug_file(
            &name.replace(".json", ".backup.json"),
            false
        ));
    }

    #[tokio::test]
    async fn concurrent_debug_writes_preserve_every_payload() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let cfg = DebugLoggingConfig {
            enabled: true,
            output_dir: Some(root.to_string_lossy().into_owned()),
        };
        let trace = "x".repeat(96);
        let records: Vec<_> = (0..48).map(|i| serde_json::json!({"i": i})).collect();
        let writes = records.iter().map(|record| async {
            write_debug_payload(&cfg, Some(&trace), "original_request", record).await;
            write_exchange_payload(&cfg, None, "upstream_response", record).await;
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            futures::future::join_all(writes),
        )
        .await
        .expect("debug writers stalled");

        let usage = debug_file_usage(&cfg).unwrap();
        let mut groups = Vec::new();
        for dir in [root.clone(), root.join("debug_exchanges")] {
            let mut ids = Vec::new();
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    let data = std::fs::read(path).unwrap();
                    let value: serde_json::Value = serde_json::from_slice(&data).unwrap();
                    ids.push(value["i"].as_u64().unwrap());
                }
            }
            ids.sort_unstable();
            groups.push(ids);
        }
        assert_eq!(usage.file_count, 96);
        for ids in groups {
            assert_eq!(ids, (0..48).collect::<Vec<u64>>());
        }
    }

    #[tokio::test]
    async fn usage_counts_only_debug_files_even_when_logging_is_off() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("capture");
        let mut cfg = DebugLoggingConfig {
            enabled: true,
            output_dir: Some(root.to_string_lossy().into_owned()),
        };
        let payload = serde_json::json!({"text":"sample"});
        let empty = debug_file_usage(&cfg).unwrap();
        assert_eq!((empty.file_count, empty.total_bytes), (0, 0));
        assert!(!root.exists());
        write_debug_payload(&cfg, Some("a_b"), "original_request", &payload).await;
        write_exchange_payload(&cfg, None, "upstream_response", &payload).await;
        cfg.enabled = false;
        std::fs::write(root.join("mine.json"), "unrelated").unwrap();
        std::fs::write(root.join("20260101_120000.123_id_other.json"), "other").unwrap();
        std::fs::create_dir(root.join("nested")).unwrap();
        std::fs::write(
            root.join("nested")
                .join(build_filename("original_request", None)),
            "other",
        )
        .unwrap();
        let usage = debug_file_usage(&cfg).unwrap();
        assert_eq!(usage.file_count, 2);
        assert_eq!(
            usage.total_bytes,
            2 * serde_json::to_vec(&payload).unwrap().len() as u64
        );
    }

    #[tokio::test]
    async fn nested_debug_files_preserve_content_without_indentation() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = DebugLoggingConfig {
            enabled: true,
            output_dir: Some(tmp.path().to_string_lossy().into_owned()),
        };
        let payload = serde_json::json!({
            "messages": [{"content": [{"text": "a  b\n中文"}]}]
        });
        write_debug_payload(&cfg, Some("sample"), "request", &payload).await;
        write_exchange_payload(&cfg, Some("sample"), "response", &payload).await;
        for dir in [tmp.path().to_owned(), tmp.path().join("debug_exchanges")] {
            let file = std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.is_file())
                .unwrap();
            let bytes = std::fs::read(file).unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), payload);
            assert!(!bytes.contains(&b'\n'), "unexpected formatting newline");
        }
    }

    #[tokio::test]
    async fn console_does_not_enable_debug_files() {
        use crate::modules::log_bridge;

        struct RestoreConsole(bool);
        impl Drop for RestoreConsole {
            fn drop(&mut self) {
                if !self.0 {
                    log_bridge::disable_debug_console();
                }
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let output = tmp.path().join("logs");
        let mut cfg = DebugLoggingConfig {
            enabled: false,
            output_dir: Some(output.to_string_lossy().into_owned()),
        };
        let _restore = RestoreConsole(log_bridge::is_debug_console_enabled());
        log_bridge::enable_debug_console();
        let payload = serde_json::json!({"test": true});
        write_debug_payload(&cfg, Some("console"), "request", &payload).await;
        write_exchange_payload(&cfg, Some("console"), "exchange", &payload).await;
        assert!(!output.exists(), "console alone created debug files");
        assert!(log_bridge::is_debug_console_enabled());

        cfg.enabled = true;
        write_debug_payload(&cfg, Some("opt_in"), "request", &payload).await;
        write_exchange_payload(&cfg, Some("opt_in"), "exchange", &payload).await;
        assert_eq!(std::fs::read_dir(&output).unwrap().count(), 2);
        assert_eq!(
            std::fs::read_dir(output.join("debug_exchanges"))
                .unwrap()
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn debug_stream_capture_is_bounded_and_forwarding_is_unchanged() {
        let data = bytes::Bytes::from(vec![b'A'; 1024 * 1024]);
        let output_dir = std::env::temp_dir().join(format!(
            "antigravity-debug-stream-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let cfg = DebugLoggingConfig {
            enabled: true,
            output_dir: Some(output_dir.to_string_lossy().into_owned()),
        };
        let wrapped = wrap_stream_with_debug(
            Box::pin(stream::iter(vec![Ok::<_, String>(data.clone())])),
            cfg,
            "bounded-stream".to_string(),
            "test_stream",
            serde_json::json!({}),
        );
        let forwarded = wrapped
            .map(|item| item.expect("forwarded chunk"))
            .collect::<Vec<_>>()
            .await;
        assert_eq!(forwarded, vec![data]);

        let exchange_dir = output_dir.join("debug_exchanges");
        let mut entries = tokio::fs::read_dir(&exchange_dir)
            .await
            .expect("debug log dir");
        let path = entries
            .next_entry()
            .await
            .expect("read debug entry")
            .expect("debug entry")
            .path();
        let payload: Value =
            serde_json::from_slice(&tokio::fs::read(path).await.expect("read debug payload"))
                .expect("debug json");
        assert_eq!(payload["raw_stream_bytes"], 1024 * 1024);
        assert_eq!(payload["truncated"], true);
        assert!(
            payload["raw_stream"].as_str().unwrap().len()
                <= DEBUG_STREAM_HEAD_BYTES + DEBUG_STREAM_TAIL_BYTES + 64
        );
        tokio::fs::remove_dir_all(output_dir)
            .await
            .expect("remove test debug dir");
    }

    #[test]
    fn build_filename_sanitizes_trace_id() {
        let name = build_filename("req", Some("../../etc/passwd:evil\\id"));
        assert!(!name.contains('/'));
        assert!(!name.contains('\\'));
        assert!(!name.contains(':'));
        assert!(!name.contains(".."));
        assert!(name.ends_with("_req.json"));

        let empty = build_filename("req", Some("///"));
        assert!(empty.ends_with("_unknown_req.json"));
    }
}
