use crate::storage::StorageManager;
use crate::types::TargetHost;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 单次请求的实时性能与指标快照
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RealtimeRequestSnapshot {
    pub timestamp: String,
    pub step_index: u64,
    pub host: TargetHost,
    pub account_email: Option<String>,
    pub model: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub duration_seconds: f64,
    pub tps: f64,
    pub first_token_latency_seconds: f64,
}

pub struct RealtimeMonitor {
    storage: StorageManager,
}

impl RealtimeMonitor {
    pub fn new() -> Result<Self> {
        Ok(Self {
            storage: StorageManager::new()?,
        })
    }

    /// 探测最新活跃的会话日志路径（优先原生 `conversations/*.db`，兼容回退 `brain/*/transcript.jsonl`）
    pub fn locate_latest_transcript() -> Option<PathBuf> {
        let home = dirs::home_dir()?;
        super::discover_sessions(&home)
            .into_values()
            .filter_map(|files| {
                if files.db.is_file() {
                    Some((super::conv_db::effective_db_mtime_ms(&files.db), files.db))
                } else {
                    let modified = files.transcript.metadata().ok()?.modified().ok()?;
                    let millis = modified
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()?
                        .as_millis();
                    Some((millis as i64, files.transcript))
                }
            })
            .max_by_key(|(time, _)| *time)
            .map(|(_, path)| path)
    }

    /// 提取指定会话数据库（`.db`）或 `transcript.jsonl` 中最后一次请求的完整指标与 TPS
    pub fn extract_latest_snapshot(&self, path: &Path) -> Result<Option<RealtimeRequestSnapshot>> {
        if path.extension().and_then(|s| s.to_str()) == Some("db") {
            if let Some((cached, _)) = super::conv_db::load_or_parse_conversation_db(path) {
                if let Some(last) = cached
                    .turns
                    .iter()
                    .rev()
                    .find(|t| t.output_tokens > 0 || t.input_tokens > 0 || t.cache_tokens > 0)
                {
                    let ts_str = last
                        .time_str
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or(&last.time_str)
                        .to_string();
                    return Ok(Some(RealtimeRequestSnapshot {
                        timestamp: ts_str,
                        step_index: last.step_index,
                        host: super::session_host(path, TargetHost::App),
                        account_email: self.account_for(path),
                        model: last.requested_model.clone(),
                        input_tokens: last.input_tokens,
                        cache_read_tokens: last.cache_tokens,
                        output_tokens: last.output_tokens,
                        duration_seconds: last.duration_ms as f64 / 1000.0,
                        tps: last.tps,
                        first_token_latency_seconds: last.ttft_ms as f64 / 1000.0,
                    }));
                }
            }
            if let (Some(root), Some(id)) = (path.parent().and_then(Path::parent), path.file_stem())
            {
                let transcript = root
                    .join("brain")
                    .join(id)
                    .join(".system_generated/logs/transcript.jsonl");
                if transcript.is_file() {
                    return self.extract_latest_snapshot(&transcript);
                }
            }
            return Ok(None);
        }
        let meta = path.metadata()?;
        let modified = meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis() as i64;
        let Some((parsed, _)) =
            super::StatsEngine::load_or_parse_transcript_file(path, modified, meta.len())
        else {
            return Ok(None);
        };
        Ok(parsed.turns.last().map(|turn| RealtimeRequestSnapshot {
            timestamp: turn
                .time_str
                .split_whitespace()
                .last()
                .unwrap_or(&turn.time_str)
                .to_owned(),
            step_index: turn.step_index,
            host: super::session_host(path, TargetHost::App),
            account_email: self.account_for(path),
            model: turn.model.clone(),
            input_tokens: turn.input_tokens,
            cache_read_tokens: turn.cache_tokens,
            output_tokens: turn.output_tokens,
            duration_seconds: turn.duration_ms as f64 / 1000.0,
            tps: turn.tps,
            first_token_latency_seconds: 0.0,
        }))
    }

    fn account_for(&self, path: &Path) -> Option<String> {
        let hosts = crate::AntigravityManager::resolve_active_hosts_with_storage(&self.storage);
        match super::session_host(path, TargetHost::App) {
            TargetHost::App => hosts.app_account,
            TargetHost::Ide => hosts.ide_account,
            TargetHost::Agy => hosts.agy_account,
            TargetHost::Plugin => hosts.plugin_account,
            TargetHost::All => None,
        }
    }
}
