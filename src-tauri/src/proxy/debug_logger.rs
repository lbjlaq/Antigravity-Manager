use futures::StreamExt;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use tokio::fs;

use crate::proxy::config::DebugLoggingConfig;

const DEBUG_STREAM_HEAD_BYTES: usize = 256 * 1024;
const DEBUG_STREAM_TAIL_BYTES: usize = 256 * 1024;
const RETENTION_WRITE_INTERVAL: u64 = 50;
const RETENTION_TIME_INTERVAL_SECS: i64 = 300;

static RETENTION_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);
static RETENTION_LAST_RUN_EPOCH: AtomicI64 = AtomicI64::new(0);
static RETENTION_RUNNING: AtomicBool = AtomicBool::new(false);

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

fn has_custom_output_dir(cfg: &DebugLoggingConfig) -> bool {
    cfg.output_dir
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
}

fn resolve_output_dir(cfg: &DebugLoggingConfig) -> Option<PathBuf> {
    // An empty path joins filenames relative to the process working directory,
    // but usage cannot enumerate it. Match the cleared Settings field (#4303).
    if let Some(dir) = cfg
        .output_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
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

#[derive(Debug, Default, serde::Serialize)]
pub struct DebugCleanupResult {
    pub deleted_files: u64,
    pub freed_bytes: u64,
}

struct DebugFileEntry {
    path: PathBuf,
    size: u64,
    timestamp: chrono::NaiveDateTime,
}

fn parse_debug_file_timestamp(name: &str, exchange: bool) -> Option<chrono::NaiveDateTime> {
    let (stamp, rest) = name.split_at_checked(19)?;
    let stem = rest
        .strip_prefix('_')
        .and_then(|s| s.strip_suffix(".json"))?;
    // A collision adds a compact UUID before .json. Keep the original trace
    // and kind checks for both legacy files and collision files.
    let stem = match stem.rsplit_once('.') {
        Some((base, suffix))
            if suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            base
        }
        Some(_) => return None,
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
    let matched_kind = kinds.iter().any(|kind| {
        stem.strip_suffix(*kind)
            .and_then(|s| s.strip_suffix('_'))
            .is_some_and(|id| {
                !id.is_empty()
                    && id.len() <= 96
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
    });
    if !matched_kind {
        return None;
    }
    chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d_%H%M%S%.3f").ok()
}

// Match build_filename and the known writers in each directory.
#[cfg(test)]
fn is_debug_file(name: &str, exchange: bool) -> bool {
    parse_debug_file_timestamp(name, exchange).is_some()
}

fn collect_debug_files(cfg: &DebugLoggingConfig) -> Result<Vec<DebugFileEntry>, String> {
    let root = resolve_output_dir(cfg).ok_or("Debug directory unavailable")?;
    let mut entries = Vec::new();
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
            let Some(timestamp) = entry
                .file_name()
                .to_str()
                .and_then(|s| parse_debug_file_timestamp(s, exchange))
            else {
                continue;
            };
            // DirEntry::metadata does not follow symbolic links. A concurrent
            // cleanup may have removed the file since enumeration.
            match entry.metadata() {
                Ok(meta) if meta.is_file() => {
                    entries.push(DebugFileEntry {
                        path: entry.path(),
                        size: meta.len(),
                        timestamp,
                    });
                }
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    Ok(entries)
}

pub(crate) fn debug_file_usage(cfg: &DebugLoggingConfig) -> Result<DebugFileUsage, String> {
    let entries = collect_debug_files(cfg)?;
    let mut usage = DebugFileUsage::default();
    for entry in entries {
        usage.file_count += 1;
        usage.total_bytes = usage.total_bytes.saturating_add(entry.size);
    }
    Ok(usage)
}

/// Extra safety guard before removing a matched debug file:
/// - Re-verify via symlink_metadata that it is a regular file (never follow symlinks).
/// - For custom output directories, verify the file starts with JSON object/array syntax
///   to avoid accidentally deleting unrelated non-JSON files with colliding names.
fn is_safe_to_delete_debug_file(path: &std::path::Path, is_custom_dir: bool) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    if !is_custom_dir {
        return true;
    }
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 64];
    let Ok(n) = file.read(&mut buf) else {
        return false;
    };
    buf[..n]
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|&b| b == b'{' || b == b'[')
}

pub(crate) fn clear_debug_files(cfg: &DebugLoggingConfig) -> Result<DebugCleanupResult, String> {
    let entries = collect_debug_files(cfg)?;
    let is_custom_dir = has_custom_output_dir(cfg);
    let mut result = DebugCleanupResult::default();
    for entry in entries {
        if !is_safe_to_delete_debug_file(&entry.path, is_custom_dir) {
            continue;
        }
        match std::fs::remove_file(&entry.path) {
            Ok(()) => {
                result.deleted_files += 1;
                result.freed_bytes = result.freed_bytes.saturating_add(entry.size);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => {
                tracing::warn!(
                    "[Debug-Log] Failed to remove debug file {:?}: {}",
                    entry.path,
                    e
                );
            }
        }
    }
    Ok(result)
}

pub(crate) fn enforce_retention(cfg: &DebugLoggingConfig) -> Result<DebugCleanupResult, String> {
    let max_storage_mb = cfg.effective_max_storage_mb();
    let retention_days = cfg.effective_retention_days();
    if max_storage_mb == 0 && retention_days == 0 {
        return Ok(DebugCleanupResult::default());
    }

    let mut entries = collect_debug_files(cfg)?;
    if entries.is_empty() {
        return Ok(DebugCleanupResult::default());
    }

    // Oldest first so we always evict earliest captures first.
    entries.sort_by_key(|e| e.timestamp);

    let is_custom_dir = has_custom_output_dir(cfg);
    let cutoff = if retention_days > 0 {
        Some(chrono::Utc::now().naive_utc() - chrono::Duration::days(retention_days as i64))
    } else {
        None
    };
    let max_bytes = max_storage_mb.saturating_mul(1024 * 1024);

    let mut remaining_bytes: u64 = entries
        .iter()
        .fold(0u64, |acc, e| acc.saturating_add(e.size));
    let mut result = DebugCleanupResult::default();

    for entry in entries {
        let expired = cutoff.is_some_and(|c| entry.timestamp < c);
        let over_quota = max_bytes > 0 && remaining_bytes > max_bytes;
        if !expired && !over_quota {
            break;
        }
        if !is_safe_to_delete_debug_file(&entry.path, is_custom_dir) {
            continue;
        }
        match std::fs::remove_file(&entry.path) {
            Ok(()) => {
                result.deleted_files += 1;
                result.freed_bytes = result.freed_bytes.saturating_add(entry.size);
                remaining_bytes = remaining_bytes.saturating_sub(entry.size);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                remaining_bytes = remaining_bytes.saturating_sub(entry.size);
            }
            Err(e) => {
                tracing::warn!(
                    "[Debug-Log] Retention failed to remove {:?}: {}",
                    entry.path,
                    e
                );
            }
        }
    }

    if result.deleted_files > 0 {
        tracing::info!(
            "[Debug-Log] Retention pruned {} files ({} bytes freed)",
            result.deleted_files,
            result.freed_bytes
        );
    }

    Ok(result)
}

fn maybe_trigger_retention(cfg: &DebugLoggingConfig) {
    if cfg.effective_max_storage_mb() == 0 && cfg.effective_retention_days() == 0 {
        return;
    }
    let count = RETENTION_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
    let now = chrono::Utc::now().timestamp();
    let last = RETENTION_LAST_RUN_EPOCH.load(Ordering::Relaxed);
    let due_by_count = count % RETENTION_WRITE_INTERVAL == 0;
    let due_by_time = now.saturating_sub(last) >= RETENTION_TIME_INTERVAL_SECS;
    if !due_by_count && !due_by_time {
        return;
    }
    if RETENTION_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    RETENTION_LAST_RUN_EPOCH.store(now, Ordering::Relaxed);

    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            RETENTION_RUNNING.store(false, Ordering::Release);
        }
    }

    let cfg_clone = cfg.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = ResetGuard;
        if let Err(e) = enforce_retention(&cfg_clone) {
            tracing::warn!("[Debug-Log] Background retention failed: {}", e);
        }
    });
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
            } else {
                maybe_trigger_retention(cfg);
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
            } else {
                maybe_trigger_retention(cfg);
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
            ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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
            ..Default::default()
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

    #[tokio::test]
    async fn clear_debug_files_removes_only_safe_debug_json_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("capture");
        let cfg = DebugLoggingConfig {
            enabled: true,
            output_dir: Some(root.to_string_lossy().into_owned()),
            max_storage_mb: 0,
            retention_days: 0,
        };
        let payload = serde_json::json!({"ok": true});
        write_debug_payload(&cfg, Some("t1"), "original_request", &payload).await;
        write_exchange_payload(&cfg, Some("t1"), "upstream_response", &payload).await;

        // Unrelated file & non-JSON colliding name in custom dir must be preserved
        let unrelated = root.join("notes.json");
        std::fs::write(&unrelated, r#"{"keep":true}"#).unwrap();
        let non_json_colliding = root.join("20260101_000000.000_fake_original_request.json");
        std::fs::write(&non_json_colliding, b"NOT_JSON_BINARY").unwrap();

        let res = clear_debug_files(&cfg).unwrap();
        assert_eq!(res.deleted_files, 2);
        assert!(res.freed_bytes > 0);
        assert!(unrelated.exists());
        assert!(non_json_colliding.exists());

        // After cleanup, only the non-JSON colliding file remains counted by filename
        let usage = debug_file_usage(&cfg).unwrap();
        assert_eq!(usage.file_count, 1);
    }

    #[test]
    fn enforce_retention_evicts_expired_and_over_quota_oldest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let now = chrono::Utc::now().naive_utc();
        let old_ts = (now - chrono::Duration::days(10)).format("%Y%m%d_%H%M%S%.3f");
        let mid_ts = (now - chrono::Duration::days(2)).format("%Y%m%d_%H%M%S%.3f");
        let new_ts = (now - chrono::Duration::hours(1)).format("%Y%m%d_%H%M%S%.3f");

        let old_file = root.join(format!("{old_ts}_old_original_request.json"));
        let mid_file = root.join(format!("{mid_ts}_mid_original_request.json"));
        let new_file = root.join(format!("{new_ts}_new_original_request.json"));

        // Each file is ~600 KB so 2 files (~1.2 MB) exceed 1 MB quota while 1 file fits
        let big_json = format!(r#"{{"pad":"{}"}}"#, "a".repeat(600 * 1024));
        std::fs::write(&old_file, &big_json).unwrap();
        std::fs::write(&mid_file, &big_json).unwrap();
        std::fs::write(&new_file, &big_json).unwrap();

        let cfg = DebugLoggingConfig {
            enabled: false,
            output_dir: Some(root.to_string_lossy().into_owned()),
            max_storage_mb: 1,
            retention_days: 7,
        };

        let res = enforce_retention(&cfg).unwrap();
        // old_file evicted by retention_days; mid_file evicted by 1 MB quota; new_file kept
        assert_eq!(res.deleted_files, 2);
        assert!(!old_file.exists());
        assert!(!mid_file.exists());
        assert!(new_file.exists());
    }
}
