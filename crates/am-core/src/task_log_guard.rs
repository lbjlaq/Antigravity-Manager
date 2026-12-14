use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_THRESHOLD_MB: u64 = 5;

const RULE_START_MARKER: &str = "<!-- ANTIGRAVITY-MANAGER:TASK-LOG-GUARD:START -->";
const RULE_END_MARKER: &str = "<!-- ANTIGRAVITY-MANAGER:TASK-LOG-GUARD:END -->";

const GUARD_RULE_BODY: &str = r#"<!-- ANTIGRAVITY-MANAGER:TASK-LOG-GUARD:START -->
## Task Log Guard (SSD Write Protection)
To avoid Antigravity background task log write amplification (`task-*.log` full-file rewrite):
- Always cap search output by bytes/columns instead of lines alone (minified JSON can have 200MB+ single lines).
- Prefer `rg --max-columns 300 --max-columns-preview --max-filesize 2M "<pattern>"` when searching repositories.
- When using `grep` or other text tools, pipe through byte limits (e.g. `head -c 65536`) rather than `head -n` alone.
- Avoid leaving unbounded streaming commands (`tail -f`, noisy watchers, recursive full-repo dumps) running unattended in background tasks.
<!-- ANTIGRAVITY-MANAGER:TASK-LOG-GUARD:END -->"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskLogEntry {
    pub source: String,
    pub session_id: String,
    pub file_name: String,
    pub path: String,
    pub dir_path: String,
    pub size_bytes: u64,
    pub size_delta_bytes: i64,
    pub is_active: bool,
    pub estimated_write_rate_bps: u64,
    pub modified_epoch_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskLogScanReport {
    pub threshold_mb: u64,
    pub total_logs_scanned: usize,
    pub oversized_count: usize,
    pub active_oversized_count: usize,
    pub total_oversized_bytes: u64,
    pub rule_installed: bool,
    pub rule_path: String,
    pub entries: Vec<TaskLogEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanTaskLogsResult {
    pub removed_count: usize,
    pub freed_bytes: u64,
    pub skipped_active_count: usize,
}

#[derive(Debug, Clone)]
struct RawSample {
    source: String,
    session_id: String,
    file_name: String,
    path: PathBuf,
    size_bytes: u64,
    modified: Option<SystemTime>,
}

fn default_roots() -> Vec<(&'static str, PathBuf)> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let gemini = home.join(".gemini");
    vec![
        ("app", gemini.join("antigravity").join("brain")),
        ("ide", gemini.join("antigravity-ide").join("brain")),
        ("cli", gemini.join("antigravity-cli").join("brain")),
    ]
}

fn sample_roots(roots: &[(&str, PathBuf)]) -> Vec<RawSample> {
    let mut samples = Vec::new();
    for (source, brain_dir) in roots {
        let Ok(sessions) = fs::read_dir(brain_dir) else {
            continue;
        };
        for session_entry in sessions.flatten() {
            let session_path = session_entry.path();
            if !session_path.is_dir() {
                continue;
            }
            let session_id = session_entry.file_name().to_string_lossy().to_string();
            let tasks_dir = session_path.join(".system_generated").join("tasks");
            let Ok(task_files) = fs::read_dir(&tasks_dir) else {
                continue;
            };
            for file_entry in task_files.flatten() {
                let path = file_entry.path();
                let file_name = file_entry.file_name().to_string_lossy().to_string();
                if !file_name.ends_with(".log") {
                    continue;
                }
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                samples.push(RawSample {
                    source: (*source).to_string(),
                    session_id: session_id.clone(),
                    file_name,
                    path,
                    size_bytes: meta.len(),
                    modified: meta.modified().ok(),
                });
            }
        }
    }
    samples
}

fn system_time_to_epoch(t: Option<SystemTime>) -> u64 {
    t.and_then(|st| st.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 跨平台双采样扫描 Antigravity 后台任务日志（纯元数据 stat，不读取文件内容）
pub fn scan_task_logs(threshold_mb: u64, sample_interval_ms: u64) -> TaskLogScanReport {
    let roots = default_roots();
    let rule_path = guard_rule_path();
    let rule_installed = is_guard_rule_installed_at(&rule_path);
    scan_task_logs_in(
        &roots,
        threshold_mb,
        sample_interval_ms,
        &rule_path,
        rule_installed,
    )
}

fn scan_task_logs_in(
    roots: &[(&str, PathBuf)],
    threshold_mb: u64,
    sample_interval_ms: u64,
    rule_path: &Path,
    rule_installed: bool,
) -> TaskLogScanReport {
    let threshold_bytes = threshold_mb.saturating_mul(1024 * 1024);
    let first = sample_roots(roots);
    let first_map: HashMap<PathBuf, (u64, Option<SystemTime>)> = first
        .iter()
        .map(|s| (s.path.clone(), (s.size_bytes, s.modified)))
        .collect();

    if sample_interval_ms > 0 && !first.is_empty() {
        std::thread::sleep(Duration::from_millis(sample_interval_ms));
    }

    let second = if sample_interval_ms > 0 && !first.is_empty() {
        sample_roots(roots)
    } else {
        first
    };

    let total_logs_scanned = second.len();
    let mut entries = Vec::new();
    let mut total_oversized_bytes = 0u64;
    let mut active_oversized_count = 0usize;

    for s in second {
        if s.size_bytes < threshold_bytes {
            continue;
        }
        let (prev_size, prev_mod) = first_map
            .get(&s.path)
            .cloned()
            .unwrap_or((s.size_bytes, s.modified));
        let size_delta_bytes = s.size_bytes as i64 - prev_size as i64;
        let is_active =
            sample_interval_ms > 0 && (s.size_bytes != prev_size || s.modified != prev_mod);
        let estimated_write_rate_bps = if is_active { s.size_bytes } else { 0 };

        if is_active {
            active_oversized_count += 1;
        }
        total_oversized_bytes = total_oversized_bytes.saturating_add(s.size_bytes);

        let dir_path = s
            .path
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

        entries.push(TaskLogEntry {
            source: s.source,
            session_id: s.session_id,
            file_name: s.file_name,
            path: s.path.to_string_lossy().to_string(),
            dir_path,
            size_bytes: s.size_bytes,
            size_delta_bytes,
            is_active,
            estimated_write_rate_bps,
            modified_epoch_secs: system_time_to_epoch(s.modified),
        });
    }

    // 活跃重写优先置顶，其次按体积降序
    entries.sort_by(|a, b| {
        b.is_active
            .cmp(&a.is_active)
            .then_with(|| b.size_bytes.cmp(&a.size_bytes))
    });

    TaskLogScanReport {
        threshold_mb,
        total_logs_scanned,
        oversized_count: entries.len(),
        active_oversized_count,
        total_oversized_bytes,
        rule_installed,
        rule_path: rule_path.to_string_lossy().to_string(),
        entries,
    }
}

/// 仅安全清理静止的超大 task-*.log（绝不删除活跃日志或数据库）
pub fn clean_stale_task_logs(threshold_mb: u64) -> CleanTaskLogsResult {
    let report = scan_task_logs(threshold_mb, 1500);
    clean_stale_entries(&report.entries)
}

fn clean_stale_entries(entries: &[TaskLogEntry]) -> CleanTaskLogsResult {
    let mut removed_count = 0usize;
    let mut freed_bytes = 0u64;
    let mut skipped_active_count = 0usize;

    for entry in entries {
        if entry.is_active {
            skipped_active_count += 1;
            continue;
        }
        let path = Path::new(&entry.path);
        if path.extension().and_then(|e| e.to_str()) != Some("log") {
            continue;
        }
        if fs::remove_file(path).is_ok() {
            removed_count += 1;
            freed_bytes = freed_bytes.saturating_add(entry.size_bytes);
        }
    }

    CleanTaskLogsResult {
        removed_count,
        freed_bytes,
        skipped_active_count,
    }
}

pub fn guard_rule_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".gemini")
        .join("GEMINI.md")
}

pub fn is_guard_rule_installed() -> bool {
    is_guard_rule_installed_at(&guard_rule_path())
}

fn is_guard_rule_installed_at(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|content| content.contains(RULE_START_MARKER) && content.contains(RULE_END_MARKER))
        .unwrap_or(false)
}

/// 安装温和防护规则到 `~/.gemini/GEMINI.md`（保留用户原有全部内容）
pub fn install_guard_rule() -> Result<PathBuf> {
    let path = guard_rule_path();
    install_guard_rule_at(&path)?;
    Ok(path)
}

fn install_guard_rule_at(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("Failed to create ~/.gemini directory")?;
    }
    let existing = fs::read_to_string(path).unwrap_or_default();
    if existing.contains(RULE_START_MARKER) && existing.contains(RULE_END_MARKER) {
        return Ok(());
    }
    let next = if existing.trim().is_empty() {
        format!("{}\n", GUARD_RULE_BODY)
    } else {
        format!("{}\n\n{}\n", existing.trim_end(), GUARD_RULE_BODY)
    };
    fs::write(path, next).context("Failed to write task log guard rule to GEMINI.md")?;
    Ok(())
}

/// 无痕卸载防护规则（仅移除标记块，保留用户原有内容）
pub fn uninstall_guard_rule() -> Result<PathBuf> {
    let path = guard_rule_path();
    uninstall_guard_rule_at(&path)?;
    Ok(path)
}

fn uninstall_guard_rule_at(path: &Path) -> Result<()> {
    let Ok(existing) = fs::read_to_string(path) else {
        return Ok(());
    };
    let (Some(start), Some(end)) = (
        existing.find(RULE_START_MARKER),
        existing.find(RULE_END_MARKER),
    ) else {
        return Ok(());
    };
    if end < start {
        return Ok(());
    }
    let after_end = end + RULE_END_MARKER.len();
    let before = existing[..start].trim_end();
    let after = existing[after_end..].trim_start();
    let next = match (before.is_empty(), after.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!("{}\n", before),
        (true, false) => format!("{}\n", after),
        (false, false) => format!("{}\n\n{}\n", before, after),
    };
    fs::write(path, next).context("Failed to remove task log guard rule from GEMINI.md")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_rule_install_and_uninstall_preserves_user_content() {
        let dir = std::env::temp_dir().join(format!("am-log-guard-{}", uuid::Uuid::new_v4()));
        let rule_file = dir.join("GEMINI.md");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&rule_file, "# User Rules\nKeep it concise.\n").unwrap();

        assert!(!is_guard_rule_installed_at(&rule_file));
        install_guard_rule_at(&rule_file).unwrap();
        assert!(is_guard_rule_installed_at(&rule_file));

        // Idempotent second install
        install_guard_rule_at(&rule_file).unwrap();
        let installed = fs::read_to_string(&rule_file).unwrap();
        assert_eq!(installed.matches(RULE_START_MARKER).count(), 1);
        assert!(installed.contains("# User Rules"));

        // Clean uninstall restores user content
        uninstall_guard_rule_at(&rule_file).unwrap();
        assert!(!is_guard_rule_installed_at(&rule_file));
        let restored = fs::read_to_string(&rule_file).unwrap();
        assert_eq!(restored, "# User Rules\nKeep it concise.\n");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_and_clean_only_removes_stale_oversized_logs() {
        let dir = std::env::temp_dir().join(format!("am-log-scan-{}", uuid::Uuid::new_v4()));
        let tasks_dir = dir
            .join("brain")
            .join("sess-1")
            .join(".system_generated")
            .join("tasks");
        fs::create_dir_all(&tasks_dir).unwrap();

        let big_log = tasks_dir.join("task-1.log");
        let small_log = tasks_dir.join("task-2.log");
        fs::write(&big_log, vec![b'a'; 2 * 1024 * 1024]).unwrap();
        fs::write(&small_log, b"tiny").unwrap();

        let roots = vec![("app", dir.join("brain"))];
        let report = scan_task_logs_in(&roots, 1, 0, &dir.join("GEMINI.md"), false);
        assert_eq!(report.total_logs_scanned, 2);
        assert_eq!(report.oversized_count, 1);
        assert_eq!(report.entries[0].file_name, "task-1.log");
        assert!(!report.entries[0].is_active);

        let cleaned = clean_stale_entries(&report.entries);
        assert_eq!(cleaned.removed_count, 1);
        assert!(!big_log.exists());
        assert!(small_log.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
