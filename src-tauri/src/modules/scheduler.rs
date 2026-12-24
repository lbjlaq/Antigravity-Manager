use crate::models::Account;
use crate::modules::{account, config, logger, quota};
use chrono::{DateTime, Utc};
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use tokio::time;

// Warmup history: key = "email:bucket_or_model:weekly:cycle_id", value = warmup timestamp
static WARMUP_HISTORY: Lazy<Mutex<HashMap<String, i64>>> =
    Lazy::new(|| Mutex::new(load_warmup_history()));

const WEEKLY_WARMUP_SUCCESS_COOLDOWN_SECONDS: i64 = 6 * 86400;
const WEEKLY_WARMUP_FAILURE_COOLDOWN_SECONDS: i64 = 60 * 60;

fn get_warmup_history_path() -> Result<PathBuf, String> {
    let data_dir = account::get_data_dir()?;
    Ok(data_dir.join("warmup_history.json"))
}

fn load_warmup_history() -> HashMap<String, i64> {
    match get_warmup_history_path() {
        Ok(path) if path.exists() => match std::fs::read_to_string(&path) {
            Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
            Err(_) => HashMap::new(),
        },
        _ => HashMap::new(),
    }
}

fn save_warmup_history(history: &HashMap<String, i64>) {
    if let Ok(path) = get_warmup_history_path() {
        if let Ok(content) = serde_json::to_string_pretty(history) {
            if let Err(e) = crate::utils::fs::write_atomic(&path, content.as_bytes()) {
                logger::log_warn(&format!(
                    "[Scheduler] Failed to persist warmup history atomically: {}",
                    e
                ));
            }
        }
    }
}

pub fn record_warmup_history(key: &str, timestamp: i64) {
    record_warmup_history_in(&WARMUP_HISTORY, key, timestamp, save_warmup_history);
}

fn record_warmup_history_in(
    history: &Mutex<HashMap<String, i64>>,
    key: &str,
    timestamp: i64,
    persist: impl FnOnce(&HashMap<String, i64>),
) {
    let mut history = history.lock().unwrap_or_else(|e| e.into_inner());
    history.insert(key.to_string(), timestamp);
    persist(&history);
}

pub fn check_cooldown(key: &str, cooldown_seconds: i64) -> bool {
    let history = WARMUP_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&last_ts) = history.get(key) {
        let now = chrono::Utc::now().timestamp();
        now - last_ts < cooldown_seconds
    } else {
        false
    }
}

fn warmup_failure_history_key(key: &str) -> String {
    format!("{key}:failure")
}

fn is_warmup_cooldown_active(history: &HashMap<String, i64>, key: &str, now_ts: i64) -> bool {
    history
        .get(key)
        .is_some_and(|last_ts| now_ts - last_ts < WEEKLY_WARMUP_SUCCESS_COOLDOWN_SECONDS)
        || history
            .get(&warmup_failure_history_key(key))
            .is_some_and(|last_ts| now_ts - last_ts < WEEKLY_WARMUP_FAILURE_COOLDOWN_SECONDS)
}

fn check_warmup_cooldown(key: &str) -> bool {
    check_warmup_cooldown_in(&WARMUP_HISTORY, key, Utc::now().timestamp())
}

fn check_warmup_cooldown_in(history: &Mutex<HashMap<String, i64>>, key: &str, now_ts: i64) -> bool {
    let history = history.lock().unwrap_or_else(|e| e.into_inner());
    is_warmup_cooldown_active(&history, key, now_ts)
}

fn record_warmup_failure(key: &str, timestamp: i64) {
    record_warmup_history(&warmup_failure_history_key(key), timestamp);
}

/// Helper to parse ISO8601 / RFC3339 or common slash/dash quota reset timestamps to UTC seconds
fn parse_reset_time_ts(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp());
    }
    for fmt in [
        "%Y/%m/%d %H:%M:%S %z",
        "%Y-%m-%d %H:%M:%S %z",
        "%Y/%m/%d %H:%M:%S%:z",
        "%Y-%m-%d %H:%M:%S%:z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(trimmed, fmt) {
            return Some(dt.timestamp());
        }
    }
    for fmt in [
        "%Y/%m/%d %H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y/%m/%d %H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(ndt.and_utc().timestamp());
        }
    }
    None
}

/// Determine the weekly warmup cycle identifier for a full (`remaining_fraction >= 0.999`) bucket.
///
/// - Empty `reset_time`: returns `Some("initial")` to activate an uninitialized weekly timer.
/// - Valid timestamp with `now_ts >= reset_ts - 60`: returns `Some(reset_ts.to_string())`.
/// - Future or unparseable non-empty `reset_time`: returns `None` so an unparsed format never
///   triggers a premature cold-start warmup before reset.
fn weekly_warmup_cycle_id(reset_time: &str, now_ts: i64) -> Option<String> {
    if reset_time.trim().is_empty() {
        return Some("initial".to_string());
    }
    let reset_ts = parse_reset_time_ts(reset_time)?;
    if now_ts >= reset_ts - 60 {
        Some(reset_ts.to_string())
    } else {
        None
    }
}

/// Select a real upstream model from `pool_models` to ping for a given group, honoring
/// any valid model in `monitored_models` that actually exists on the account.
///
/// Never returns logical group placeholders (such as `"claude"` or `"gemini"`) or retired IDs
/// absent from `pool_models`, avoiding upstream 404 errors during warmup.
fn pick_model_for_group(
    group_name: &str,
    bucket_id: &str,
    monitored_models: &[String],
    pool_models: &[String],
) -> String {
    let active_pool: Vec<&str> = pool_models
        .iter()
        .map(|s| s.trim())
        .filter(|m| {
            !m.is_empty()
                && !m.to_lowercase().contains("-disabled")
                && !m.to_lowercase().ends_with("_disabled")
                && !m.eq_ignore_ascii_case("gemini-flash-worker-agy")
        })
        .collect();

    let find_in_pool = |candidate: &str| -> Option<String> {
        let trimmed = candidate.trim();
        active_pool
            .iter()
            .find(|m| m.eq_ignore_ascii_case(trimmed))
            .map(|m| (*m).to_string())
    };

    let is_3p = bucket_id.to_lowercase().contains("3p")
        || group_name.to_lowercase().contains("claude")
        || group_name.to_lowercase().contains("gpt");

    if is_3p {
        for m in monitored_models {
            let l = m.to_lowercase();
            if l.contains("claude") || l.contains("gpt") {
                if let Some(actual) = find_in_pool(m) {
                    return actual;
                }
            }
        }
        // 3P 兜底：从当前账号真实拥有的激活模型中挑选，绝不发送裸 "claude" 分组占位名
        active_pool
            .iter()
            .find(|m| {
                let l = m.to_lowercase();
                l.contains("claude") || l.contains("gpt")
            })
            .map(|m| (*m).to_string())
            .unwrap_or_default()
    } else {
        for m in monitored_models {
            if m.to_lowercase().contains("gemini") {
                if let Some(actual) = find_in_pool(m) {
                    return actual;
                }
            }
        }
        // Gemini 兜底：取号池最新 flash-low / 无后缀衍生 flash；若无则回退号池首个激活 Gemini 模型
        let pool_set: std::collections::HashSet<String> =
            active_pool.iter().map(|m| (*m).to_string()).collect();
        crate::proxy::common::model_gate::pick_background_model(&pool_set).unwrap_or_else(|| {
            active_pool
                .iter()
                .find(|m| m.to_lowercase().starts_with("gemini-"))
                .map(|m| (*m).to_string())
                .unwrap_or_default()
        })
    }
}

/// Start smart weekly scheduler
pub fn start_scheduler(
    app_handle: Option<tauri::AppHandle>,
    proxy_state: crate::commands::proxy::ProxyServiceState,
) {
    tauri::async_runtime::spawn(async move {
        logger::log_info(
            "[Scheduler] Weekly Reset Warmup Scheduler started. Monitoring 7-day quota windows...",
        );

        // Stagger initial startup scan (15-60s) so restarts never fire immediate synchronized bursts.
        time::sleep(quota::warmup_jitter_duration(15_000, 60_000)).await;

        let mut first_pass = true;
        loop {
            if !first_pass {
                // Randomized 4.5-6 minute interval instead of a rigid 300s heartbeat.
                time::sleep(quota::warmup_jitter_duration(270_000, 360_000)).await;
            }
            first_pass = false;

            // Load configuration
            let Ok(app_config) = config::load_app_config() else {
                continue;
            };

            // Must be enabled by user in Settings and not paused by silent mode
            if !app_config.scheduled_warmup.enabled || config::is_silent_mode_effective(&app_config)
            {
                continue;
            }

            let Ok(accounts) = account::list_accounts() else {
                continue;
            };

            if accounts.is_empty() {
                continue;
            }

            let now_ts = Utc::now().timestamp();
            let mut tasks_to_run = Vec::new();

            for acc in &accounts {
                if !quota::is_account_eligible_for_warmup(acc, now_ts) {
                    continue;
                }

                let Ok((token, pid)) = quota::get_valid_token_for_warmup(acc).await else {
                    continue;
                };

                let Ok((fresh_quota, _)) =
                    quota::fetch_quota_with_cache(&token, &acc.email, Some(&pid), Some(&acc.id))
                        .await
                else {
                    continue;
                };

                if fresh_quota.is_forbidden {
                    continue;
                }

                // Check quota_groups for WEEKLY buckets
                if let Some(groups) = &fresh_quota.quota_groups {
                    for group in groups {
                        for bucket in &group.buckets {
                            let win_lower = bucket.window.to_lowercase();
                            let bid_lower = bucket.bucket_id.to_lowercase();
                            let is_weekly = win_lower.contains("week")
                                || bid_lower.contains("week")
                                || win_lower.contains("7d")
                                || bid_lower.contains("7d");
                            if !is_weekly {
                                continue;
                            }

                            // If fraction is 1.0 (100% full)
                            if bucket.remaining_fraction >= 0.999 {
                                if let Some(cycle_id) =
                                    weekly_warmup_cycle_id(&bucket.reset_time, now_ts)
                                {
                                    let history_key = format!(
                                        "{}:{}:weekly:{}",
                                        acc.email, bucket.bucket_id, cycle_id
                                    );

                                    if !check_warmup_cooldown(&history_key) {
                                        let pool_models: Vec<String> = fresh_quota
                                            .models
                                            .iter()
                                            .map(|m| m.name.clone())
                                            .collect();
                                        let model_to_ping = pick_model_for_group(
                                            &group.display_name,
                                            &bucket.bucket_id,
                                            &app_config.scheduled_warmup.monitored_models,
                                            &pool_models,
                                        );
                                        if model_to_ping.is_empty() {
                                            continue;
                                        }

                                        tasks_to_run.push((
                                            acc.id.clone(),
                                            acc.email.clone(),
                                            model_to_ping,
                                            token.clone(),
                                            pid.clone(),
                                            history_key,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                } else {
                    // Fallback to models if quota_groups is not populated:
                    // only warm up a single representative, policy-allowed model per account.
                    for model in &fresh_quota.models {
                        if model.percentage == 100 {
                            if !app_config
                                .scheduled_warmup
                                .monitored_models
                                .contains(&model.name)
                            {
                                continue;
                            }
                            if crate::proxy::common::model_mapping::is_model_blocked_by_config(
                                &model.name,
                                app_config.proxy.hide_unlisted_official_models,
                                &app_config.proxy.blocked_models,
                            ) {
                                continue;
                            }
                            if let Some(reset_ts) = parse_reset_time_ts(&model.reset_time) {
                                if now_ts >= reset_ts - 60 {
                                    let history_key =
                                        format!("{}:{}:weekly:{}", acc.email, model.name, reset_ts);
                                    if !check_warmup_cooldown(&history_key) {
                                        tasks_to_run.push((
                                            acc.id.clone(),
                                            acc.email.clone(),
                                            model.name.clone(),
                                            token.clone(),
                                            pid.clone(),
                                            history_key,
                                        ));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Execute weekly warmup tasks
            if !tasks_to_run.is_empty() {
                logger::log_info(&format!(
                    "[Scheduler] 🎯 Reached weekly reset for {} account targets. Triggering warmup...",
                    tasks_to_run.len()
                ));

                let handle_for_warmup = app_handle.clone();
                let state_for_warmup = proxy_state.clone();

                tokio::spawn(async move {
                    use rand::seq::SliceRandom;
                    use std::collections::HashSet;

                    tasks_to_run.shuffle(&mut rand::thread_rng());
                    let task_count = tasks_to_run.len();
                    let mut circuit_broken_accounts: HashSet<String> = HashSet::new();

                    for (idx, (acc_id, email, model, token, pid, history_key)) in
                        tasks_to_run.into_iter().enumerate()
                    {
                        if circuit_broken_accounts.contains(&acc_id) {
                            record_warmup_failure(&history_key, Utc::now().timestamp());
                            continue;
                        }

                        logger::log_info(&format!(
                            "[WeeklyWarmup] 🚀 Triggering weekly warmup for {} @ {}",
                            model, email
                        ));

                        match quota::warmup_model_directly_with_outcome(
                            &token,
                            &model,
                            &pid,
                            &email,
                            100,
                            Some(&acc_id),
                            false,
                        )
                        .await
                        {
                            quota::WarmupAttemptOutcome::Succeeded => {
                                let now = Utc::now().timestamp();
                                record_warmup_history(&history_key, now);
                                logger::log_info(&format!(
                                    "[WeeklyWarmup] ✅ Successfully started weekly timer for {} @ {}",
                                    model, email
                                ));
                            }
                            quota::WarmupAttemptOutcome::CircuitBreak => {
                                record_warmup_failure(&history_key, Utc::now().timestamp());
                                circuit_broken_accounts.insert(acc_id);
                                logger::log_warn(&format!(
                                    "[WeeklyWarmup] Circuit-breaking remaining weekly warmup targets for {} after 403/429 on {}",
                                    email, model
                                ));
                            }
                            quota::WarmupAttemptOutcome::TransientFailure => {
                                record_warmup_failure(&history_key, Utc::now().timestamp());
                            }
                        }
                        if idx + 1 < task_count {
                            time::sleep(quota::warmup_jitter_duration(3_000, 9_000)).await;
                        }
                    }

                    // Refresh UI
                    time::sleep(quota::warmup_jitter_duration(2_000, 4_000)).await;
                    let _ = refresh_quotas_after_warmup(&state_for_warmup, handle_for_warmup).await;
                });
            }

            // Regularly clean up history (keep last 30 days)
            {
                let now_ts = Utc::now().timestamp();
                let mut history = WARMUP_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
                let cutoff = now_ts - 30 * 86400;
                history.retain(|_, &mut ts| ts > cutoff);
            }
        }
    });
}

/// 预热结束后在全局配额刷新互斥锁保护下触发全量刷新；若已有刷新任务在运行中则跳过并返回 `false`。
async fn refresh_quotas_after_warmup(
    proxy_state: &crate::commands::proxy::ProxyServiceState,
    app_handle: Option<tauri::AppHandle>,
) -> bool {
    let Some(_guard) = crate::modules::auto_refresh::try_acquire_refresh_lock() else {
        logger::log_info(
            "[Scheduler] A quota refresh task is already in progress after weekly warmup, skipping duplicate refresh",
        );
        return false;
    };
    let _ = crate::commands::refresh_all_quotas_background_internal(proxy_state, app_handle).await;
    true
}

/// Trigger immediate smart warmup check for a single account (e.g. on manual trigger / recovered event)
pub async fn trigger_warmup_for_account(account: &Account) {
    if !quota::is_account_eligible_for_warmup(account, Utc::now().timestamp()) {
        return;
    }

    let Ok((token, pid)) = quota::get_valid_token_for_warmup(account).await else {
        return;
    };

    let Ok((fresh_quota, _)) =
        quota::fetch_quota_with_cache(&token, &account.email, Some(&pid), Some(&account.id)).await
    else {
        return;
    };

    if fresh_quota.is_forbidden {
        return;
    }

    let Ok(app_config) = config::load_app_config() else {
        return;
    };

    if !app_config.scheduled_warmup.enabled || config::is_silent_mode_effective(&app_config) {
        return;
    }

    let now_ts = Utc::now().timestamp();
    if let Some(groups) = fresh_quota.quota_groups {
        let mut fired_any = false;
        'groups: for group in groups {
            for bucket in group.buckets {
                let win_lower = bucket.window.to_lowercase();
                let bid_lower = bucket.bucket_id.to_lowercase();
                let is_weekly = win_lower.contains("week")
                    || bid_lower.contains("week")
                    || win_lower.contains("7d")
                    || bid_lower.contains("7d");
                if !is_weekly {
                    continue;
                }

                if bucket.remaining_fraction >= 0.999 {
                    if let Some(cycle_id) = weekly_warmup_cycle_id(&bucket.reset_time, now_ts) {
                        let history_key =
                            format!("{}:{}:weekly:{}", account.email, bucket.bucket_id, cycle_id);

                        if !check_warmup_cooldown(&history_key) {
                            let pool_models: Vec<String> =
                                fresh_quota.models.iter().map(|m| m.name.clone()).collect();
                            let model_to_ping = pick_model_for_group(
                                &group.display_name,
                                &bucket.bucket_id,
                                &app_config.scheduled_warmup.monitored_models,
                                &pool_models,
                            );
                            if model_to_ping.is_empty() {
                                continue;
                            }

                            if fired_any {
                                time::sleep(quota::warmup_jitter_duration(2_000, 5_000)).await;
                            }
                            fired_any = true;

                            match quota::warmup_model_directly_with_outcome(
                                &token,
                                &model_to_ping,
                                &pid,
                                &account.email,
                                100,
                                Some(&account.id),
                                false,
                            )
                            .await
                            {
                                quota::WarmupAttemptOutcome::Succeeded => {
                                    record_warmup_history(&history_key, now_ts);
                                }
                                quota::WarmupAttemptOutcome::CircuitBreak => {
                                    record_warmup_failure(&history_key, Utc::now().timestamp());
                                    logger::log_warn(&format!(
                                        "[WeeklyWarmup] Circuit-breaking remaining buckets for {} after 403/429 on {}",
                                        account.email, model_to_ping
                                    ));
                                    break 'groups;
                                }
                                quota::WarmupAttemptOutcome::TransientFailure => {
                                    record_warmup_failure(&history_key, Utc::now().timestamp());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_weekly_warmups_cool_down_then_retry() {
        let key = "account@example.com:claude-weekly:weekly:2026-12-12";
        let failed_at = 1_800_000_000;
        let history = HashMap::from([(warmup_failure_history_key(key), failed_at)]);

        assert!(is_warmup_cooldown_active(&history, key, failed_at + 5 * 60));
        assert!(!is_warmup_cooldown_active(
            &history,
            key,
            failed_at + 60 * 60 + 1
        ));
    }

    #[test]
    fn successful_weekly_warmups_keep_the_six_day_cooldown() {
        let key = "account@example.com:claude-weekly:weekly:2026-12-12";
        let succeeded_at = 1_800_000_000;
        let history = HashMap::from([(key.to_string(), succeeded_at)]);

        assert!(is_warmup_cooldown_active(
            &history,
            key,
            succeeded_at + 5 * 86400
        ));
        assert!(!is_warmup_cooldown_active(
            &history,
            key,
            succeeded_at + 6 * 86400 + 1
        ));
    }

    #[test]
    fn persisted_weekly_warmup_failure_history_enforces_cooldown() {
        let key = "account@example.com:claude-weekly:weekly:2026-12-12";
        let failed_at = 1_800_000_000;
        let failure_key = warmup_failure_history_key(key);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("warmup_history.json");
        let history = Mutex::new(HashMap::new());

        record_warmup_history_in(&history, &failure_key, failed_at, |entries| {
            let json = serde_json::to_vec(entries).unwrap();
            crate::utils::fs::write_atomic(&path, &json).unwrap();
        });
        assert!(check_warmup_cooldown_in(&history, key, failed_at + 5 * 60));

        let persisted: HashMap<String, i64> =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(is_warmup_cooldown_active(
            &persisted,
            key,
            failed_at + 5 * 60
        ));
    }

    #[test]
    fn test_pick_model_for_group_never_returns_bare_group_placeholders() {
        let monitored = vec!["claude".to_string(), "gemini".to_string()];
        let pool = vec![
            "gemini-3.8-flash-high".to_string(),
            "gemini-3.8-flash-low".to_string(),
            "claude-sonnet-4-6".to_string(),
            "claude-opus-4-6-thinking".to_string(),
        ];

        let claude_model =
            pick_model_for_group("Claude and GPT models", "3p-weekly", &monitored, &pool);
        assert_ne!(claude_model, "claude");
        assert!(pool.contains(&claude_model));

        let gemini_model =
            pick_model_for_group("Gemini Models", "gemini-weekly", &monitored, &pool);
        assert_ne!(gemini_model, "gemini");
        assert_eq!(gemini_model, "gemini-3.8-flash-low");
    }

    #[test]
    fn test_pick_model_for_group_honors_present_monitored_and_skips_retired() {
        let pool = vec![
            "gemini-4-neon-high".to_string(),
            "claude-opus-4-6-thinking".to_string(),
        ];

        // Present monitored model is honored
        let explicit = pick_model_for_group(
            "Claude and GPT models",
            "3p-weekly",
            &["claude-opus-4-6-thinking".to_string()],
            &pool,
        );
        assert_eq!(explicit, "claude-opus-4-6-thinking");

        // Retired monitored model not in pool falls back to an active pool model
        let fallback_gemini = pick_model_for_group(
            "Gemini Models",
            "gemini-weekly",
            &["gemini-3.1-pro-high".to_string()],
            &pool,
        );
        assert_eq!(fallback_gemini, "gemini-4-neon-high");
    }

    #[test]
    fn parse_reset_time_ts_supports_rfc3339_and_slash_or_dash_utc_formats() {
        let expected_ts = DateTime::parse_from_rfc3339("2026-04-20T12:30:45Z")
            .unwrap()
            .timestamp();

        assert_eq!(
            parse_reset_time_ts("2026-04-20T12:30:45Z"),
            Some(expected_ts)
        );
        assert_eq!(
            parse_reset_time_ts("  2026-04-20T20:30:45+08:00 "),
            Some(expected_ts)
        );
        assert_eq!(
            parse_reset_time_ts("2026/04/20 12:30:45"),
            Some(expected_ts)
        );
        assert_eq!(
            parse_reset_time_ts("2026-04-20 12:30:45"),
            Some(expected_ts)
        );
        assert_eq!(
            parse_reset_time_ts("2026/04/20 12:30:45 +0000"),
            Some(expected_ts)
        );

        let expected_hm_ts = DateTime::parse_from_rfc3339("2026-04-20T12:30:00Z")
            .unwrap()
            .timestamp();
        assert_eq!(
            parse_reset_time_ts("2026/04/20 12:30"),
            Some(expected_hm_ts)
        );
        assert_eq!(
            parse_reset_time_ts("2026-04-20 12:30"),
            Some(expected_hm_ts)
        );

        assert_eq!(parse_reset_time_ts(""), None);
        assert_eq!(parse_reset_time_ts("   "), None);
        assert_eq!(parse_reset_time_ts("TBD"), None);
    }

    #[test]
    fn weekly_warmup_cycle_id_distinguishes_cold_start_elapsed_future_and_unparseable() {
        let reset_ts = DateTime::parse_from_rfc3339("2026-04-20T12:30:45Z")
            .unwrap()
            .timestamp();

        // Legitimate empty cold start
        assert_eq!(
            weekly_warmup_cycle_id("", reset_ts - 10_000),
            Some("initial".to_string())
        );
        assert_eq!(
            weekly_warmup_cycle_id("   ", reset_ts - 10_000),
            Some("initial".to_string())
        );

        // Future timestamp (both RFC3339 and slash UTC format) stays gated
        assert_eq!(
            weekly_warmup_cycle_id("2026/04/20 12:30:45", reset_ts - 61),
            None
        );
        assert_eq!(
            weekly_warmup_cycle_id("2026-04-20T12:30:45Z", reset_ts - 61),
            None
        );

        // Within 60s buffer or elapsed triggers with cycle timestamp
        assert_eq!(
            weekly_warmup_cycle_id("2026/04/20 12:30:45", reset_ts - 60),
            Some(reset_ts.to_string())
        );
        assert_eq!(
            weekly_warmup_cycle_id("2026-04-20T12:30:45Z", reset_ts + 5),
            Some(reset_ts.to_string())
        );

        // Non-empty malformed strings must never trigger premature cold-start warmups
        assert_eq!(weekly_warmup_cycle_id("2026/99/99 invalid", reset_ts), None);
        assert_eq!(weekly_warmup_cycle_id("pending", reset_ts), None);
    }

    #[tokio::test]
    async fn refresh_quotas_after_warmup_skips_when_refresh_lock_is_already_held() {
        let held = crate::modules::auto_refresh::try_acquire_refresh_lock()
            .expect("refresh lock should be available in test");
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();
        let ran = refresh_quotas_after_warmup(&proxy_state, None).await;
        assert!(
            !ran,
            "post-warmup refresh must skip when another refresh already holds the global lock"
        );
        drop(held);
        assert!(!crate::modules::auto_refresh::is_refreshing());
    }
}
