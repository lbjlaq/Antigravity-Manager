use crate::models::Account;
use crate::modules::{account, config, logger, quota};
use chrono::Utc;
use once_cell::sync::Lazy;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use tokio::time::{self, Duration};

// Warmup history: key = "email:bucket_or_model:weekly:cycle_id", value = warmup timestamp
static WARMUP_HISTORY: Lazy<Mutex<HashMap<String, i64>>> =
    Lazy::new(|| Mutex::new(load_warmup_history()));
static WARMUP_IN_FLIGHT: Lazy<Mutex<HashSet<String>>> = Lazy::new(|| Mutex::new(HashSet::new()));

const WEEKLY_WARMUP_SUCCESS_COOLDOWN_SECONDS: i64 = 6 * 86400;
const WEEKLY_WARMUP_FAILURE_COOLDOWN_SECONDS: i64 = 60 * 60;
const WEEKLY_WINDOW_SECONDS: i64 = 7 * 86400;
// Positive delta (reset_time ahead of local observation) can only be clock skew, so it gets a
// wider window. Negative delta can also mean a timer was just started by another client, so keep
// it tighter while still absorbing normal NTP skew.
const FLOATING_WEEKLY_BEFORE_TOLERANCE_SECS: i64 = 120;
const FLOATING_WEEKLY_AFTER_TOLERANCE_SECS: i64 = 300;

struct WarmupInFlightGuard {
    account_id: String,
}

impl Drop for WarmupInFlightGuard {
    fn drop(&mut self) {
        WARMUP_IN_FLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.account_id);
    }
}

fn try_acquire_warmup_in_flight(account_id: &str) -> Option<WarmupInFlightGuard> {
    let mut in_flight = WARMUP_IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
    if in_flight.insert(account_id.to_string()) {
        Some(WarmupInFlightGuard {
            account_id: account_id.to_string(),
        })
    } else {
        None
    }
}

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

fn is_weekly_bucket(window: &str, bucket_id: &str) -> bool {
    let win_lower = window.to_lowercase();
    let bid_lower = bucket_id.to_lowercase();
    win_lower.contains("week")
        || bid_lower.contains("week")
        || win_lower.contains("7d")
        || bid_lower.contains("7d")
}

fn is_warmup_cooldown_active(history: &HashMap<String, i64>, key: &str, now_ts: i64) -> bool {
    history
        .get(key)
        .is_some_and(|last_ts| now_ts - last_ts < WEEKLY_WARMUP_SUCCESS_COOLDOWN_SECONDS)
        || history
            .get(&warmup_failure_history_key(key))
            .is_some_and(|last_ts| now_ts - last_ts < WEEKLY_WARMUP_FAILURE_COOLDOWN_SECONDS)
}

/// Checks whether `(email, bucket_or_model)` already succeeded for any weekly cycle within the
/// 6-day success cooldown window (prevents double-firing when a bucket transitions across
/// `reset_ts` -> `""` -> floating `now + 7d` within the same week).
fn has_recent_weekly_bucket_success(
    history: &HashMap<String, i64>,
    email: &str,
    bucket_or_model: &str,
    now_ts: i64,
) -> bool {
    let prefix = format!("{email}:{bucket_or_model}:weekly:");
    history.iter().any(|(k, &last_ts)| {
        k.starts_with(&prefix)
            && !k.ends_with(":failure")
            && now_ts - last_ts < WEEKLY_WARMUP_SUCCESS_COOLDOWN_SECONDS
    })
}

fn is_weekly_cycle_cooldown_active(
    history: &HashMap<String, i64>,
    email: &str,
    bucket_or_model: &str,
    key: &str,
    cycle_id: &str,
    now_ts: i64,
) -> bool {
    is_warmup_cooldown_active(history, key, now_ts)
        || (cycle_id == "initial"
            && has_recent_weekly_bucket_success(history, email, bucket_or_model, now_ts))
}

fn snapshot_warmup_history() -> HashMap<String, i64> {
    WARMUP_HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[cfg(test)]
fn check_warmup_cooldown_in(history: &Mutex<HashMap<String, i64>>, key: &str, now_ts: i64) -> bool {
    let history = history.lock().unwrap_or_else(|e| e.into_inner());
    is_warmup_cooldown_active(&history, key, now_ts)
}

fn record_warmup_failure(key: &str, timestamp: i64) {
    record_warmup_history(&warmup_failure_history_key(key), timestamp);
}

/// Helper to parse ISO8601 / RFC3339 or common slash/dash quota reset timestamps to UTC seconds
fn parse_reset_time_ts(s: &str) -> Option<i64> {
    crate::models::quota::parse_reset_timestamp(s)
}

/// Determine the weekly warmup cycle identifier for a full (`remaining_fraction >= 0.999`) bucket.
///
/// - Empty `reset_time`: returns `Some("initial")` to activate an uninitialized weekly timer.
/// - Valid timestamp with `now_ts >= reset_ts - 60`: returns `Some(reset_ts.to_string())`.
/// - Valid floating unstarted 7-day timestamp (`reset_ts ≈ observed_ts + 7d` within tolerance):
///   returns `Some("initial")` so accounts where upstream reports a rolling `now + 7d` timer
///   instead of an empty string can still be warmed up once per weekly cycle.
/// - Future non-floating or unparseable non-empty `reset_time`: returns `None` so an unparsed
///   format or already-running weekly timer never triggers a premature warmup.
fn weekly_warmup_cycle_id_with_observation(
    reset_time: &str,
    now_ts: i64,
    observed_ts: Option<i64>,
) -> Option<String> {
    if reset_time.trim().is_empty() {
        return Some("initial".to_string());
    }
    let reset_ts = parse_reset_time_ts(reset_time)?;
    if now_ts >= reset_ts - 60 {
        return Some(reset_ts.to_string());
    }
    if let Some(obs_ts) = observed_ts.filter(|&ts| ts > 0) {
        let delta = reset_ts - obs_ts;
        if (WEEKLY_WINDOW_SECONDS - FLOATING_WEEKLY_BEFORE_TOLERANCE_SECS
            ..=WEEKLY_WINDOW_SECONDS + FLOATING_WEEKLY_AFTER_TOLERANCE_SECS)
            .contains(&delta)
        {
            return Some("initial".to_string());
        }
    }
    None
}

#[cfg(test)]
fn weekly_warmup_cycle_id(reset_time: &str, now_ts: i64) -> Option<String> {
    weekly_warmup_cycle_id_with_observation(reset_time, now_ts, None)
}

fn weekly_warmup_history_key(email: &str, bucket_or_model: &str, cycle_id: &str) -> String {
    format!("{}:{}:weekly:{}", email, bucket_or_model, cycle_id)
}

/// Scheduler-compatible weekly history keys for the full weekly buckets of one quota group.
pub(crate) fn weekly_warmup_history_keys_for_group(
    email: &str,
    quota_data: &crate::models::QuotaData,
    group: &crate::models::quota::QuotaGroup,
    now_ts: i64,
) -> Vec<String> {
    let mut keys = Vec::new();
    for bucket in &group.buckets {
        if !is_weekly_bucket(&bucket.window, &bucket.bucket_id) || bucket.remaining_fraction < 0.999
        {
            continue;
        }
        let observed_ts = bucket
            .observed_at
            .map(|ms| ms / 1000)
            .or(Some(quota_data.last_updated));
        if let Some(cycle_id) =
            weekly_warmup_cycle_id_with_observation(&bucket.reset_time, now_ts, observed_ts)
        {
            let key = weekly_warmup_history_key(email, &bucket.bucket_id, &cycle_id);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    keys
}

/// Scheduler-compatible weekly history key for a full model when quota groups are unavailable.
pub(crate) fn weekly_warmup_history_keys_for_model(
    email: &str,
    quota_data: &crate::models::QuotaData,
    model_name: &str,
    now_ts: i64,
) -> Vec<String> {
    let Some(model) = quota_data
        .models
        .iter()
        .find(|model| model.name.eq_ignore_ascii_case(model_name))
    else {
        return Vec::new();
    };
    if model.percentage < 100 {
        return Vec::new();
    }
    weekly_warmup_cycle_id_with_observation(
        &model.reset_time,
        now_ts,
        Some(quota_data.last_updated),
    )
    .map(|cycle_id| vec![weekly_warmup_history_key(email, &model.name, &cycle_id)])
    .unwrap_or_default()
}

fn g4_warmup_variant_rank(name_lower: &str) -> u8 {
    if name_lower.ends_with("-low") || name_lower.contains("-low-") {
        0
    } else if name_lower.ends_with("-medium") || name_lower.contains("-medium-") {
        1
    } else if name_lower.ends_with("-high") || name_lower.contains("-high-") {
        3
    } else if name_lower.ends_with("-xhigh") || name_lower.contains("-xhigh-") {
        4
    } else {
        2
    }
}

/// Select a real, policy-allowed upstream model from `pool_models` to ping for a given group,
/// honoring any valid model in `monitored_models` that actually exists on the account.
///
/// - Never returns logical group placeholders (such as `"claude"` or `"gemini"`), retired IDs
///   absent from `pool_models`, or models blocked by `hide_unlisted_official_models` /
///   `blocked_models` (Ref #4358).
/// - Dedicated Gemini 4+ groups (e.g. Argon / Neon / Carbon) only select models matching that
///   codename instead of falling back to general Gemini Flash/Pro models.
fn pick_model_for_group_with_policy(
    group_name: &str,
    bucket_id: &str,
    monitored_models: &[String],
    pool_models: &[String],
    hide_unlisted_official_models: bool,
    blocked_models: &[String],
) -> String {
    let active_pool: Vec<&str> = pool_models
        .iter()
        .map(|s| s.trim())
        .filter(|m| {
            quota::is_warmup_model_policy_allowed(m, hide_unlisted_official_models, blocked_models)
        })
        .collect();

    let find_in_pool = |candidate: &str| -> Option<String> {
        let trimmed = candidate.trim();
        active_pool
            .iter()
            .find(|m| m.eq_ignore_ascii_case(trimmed))
            .map(|m| (*m).to_string())
    };

    let mut known_codenames: Vec<String> = Vec::new();
    for m in &active_pool {
        if let Some(code) =
            crate::proxy::common::model_mapping::extract_gemini4_codename(&m.to_lowercase())
        {
            if !known_codenames.iter().any(|c| c == &code) {
                known_codenames.push(code);
            }
        }
    }

    let dedicated_g4_code =
        crate::proxy::common::model_mapping::extract_group_g4_codename_with_known(
            &group_name.to_lowercase(),
            &bucket_id.to_lowercase(),
            &known_codenames,
        );

    if let Some(code) = dedicated_g4_code {
        for m in monitored_models {
            if crate::proxy::common::model_mapping::extract_gemini4_codename(&m.to_lowercase())
                .as_deref()
                == Some(code.as_str())
            {
                if let Some(actual) = find_in_pool(m) {
                    return actual;
                }
            }
        }
        return active_pool
            .iter()
            .filter(|m| {
                crate::proxy::common::model_mapping::extract_gemini4_codename(&m.to_lowercase())
                    .as_deref()
                    == Some(code.as_str())
            })
            .min_by_key(|m| g4_warmup_variant_rank(&m.to_lowercase()))
            .map(|m| (*m).to_string())
            .unwrap_or_default();
    }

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

#[cfg(test)]
fn pick_model_for_group(
    group_name: &str,
    bucket_id: &str,
    monitored_models: &[String],
    pool_models: &[String],
) -> String {
    pick_model_for_group_with_policy(
        group_name,
        bucket_id,
        monitored_models,
        pool_models,
        false,
        &[],
    )
}

/// Pure candidate planner shared by both periodic scheduler and post-refresh warmup trigger.
/// Returns `Vec<(model_to_ping, history_key)>`.
fn collect_weekly_warmup_candidates(
    email: &str,
    quota_data: &crate::models::QuotaData,
    app_config: &crate::models::AppConfig,
    history: &HashMap<String, i64>,
    now_ts: i64,
) -> Vec<(String, String)> {
    if quota_data.is_forbidden {
        return Vec::new();
    }

    let hide_unlisted = app_config.proxy.hide_unlisted_official_models;
    let blocked_models = &app_config.proxy.blocked_models;
    let monitored_models = &app_config.scheduled_warmup.monitored_models;
    let mut candidates = Vec::new();

    let groups = quota_data
        .quota_groups
        .as_deref()
        .filter(|groups| !groups.is_empty());

    if let Some(groups) = groups {
        let pool_models: Vec<String> = quota_data.models.iter().map(|m| m.name.clone()).collect();
        for group in groups {
            for bucket in &group.buckets {
                if !is_weekly_bucket(&bucket.window, &bucket.bucket_id) {
                    continue;
                }
                if bucket.remaining_fraction < 0.999 {
                    continue;
                }
                let observed_ts = bucket
                    .observed_at
                    .map(|ms| ms / 1000)
                    .or(Some(quota_data.last_updated));
                let Some(cycle_id) = weekly_warmup_cycle_id_with_observation(
                    &bucket.reset_time,
                    now_ts,
                    observed_ts,
                ) else {
                    continue;
                };
                let history_key = weekly_warmup_history_key(email, &bucket.bucket_id, &cycle_id);
                if is_weekly_cycle_cooldown_active(
                    history,
                    email,
                    &bucket.bucket_id,
                    &history_key,
                    &cycle_id,
                    now_ts,
                ) {
                    continue;
                }
                let model_to_ping = pick_model_for_group_with_policy(
                    &group.display_name,
                    &bucket.bucket_id,
                    monitored_models,
                    &pool_models,
                    hide_unlisted,
                    blocked_models,
                );
                if model_to_ping.is_empty() {
                    continue;
                }
                candidates.push((model_to_ping, history_key));
            }
        }
    } else {
        // Fallback to models if quota_groups is not populated:
        // only warm up a single representative, policy-allowed model per account.
        let observed_ts = Some(quota_data.last_updated);
        for model in &quota_data.models {
            if model.percentage < 100 {
                continue;
            }
            if !monitored_models.contains(&model.name) {
                continue;
            }
            if !quota::is_warmup_model_policy_allowed(&model.name, hide_unlisted, blocked_models) {
                continue;
            }
            let Some(cycle_id) =
                weekly_warmup_cycle_id_with_observation(&model.reset_time, now_ts, observed_ts)
            else {
                continue;
            };
            let history_key = weekly_warmup_history_key(email, &model.name, &cycle_id);
            if !is_weekly_cycle_cooldown_active(
                history,
                email,
                &model.name,
                &history_key,
                &cycle_id,
                now_ts,
            ) {
                candidates.push((model.name.clone(), history_key));
                break;
            }
        }
    }

    candidates
}

/// Cached-first screening so the 5-minute scheduler only hits Google live when an account
/// actually has a weekly bucket at/past its reset deadline or an uninitialized/floating timer
/// that is outside cooldown. Avoids unconditional 5-minute full-pool quota polling.
fn account_needs_live_weekly_check(
    acc: &Account,
    app_config: &crate::models::AppConfig,
    history: &HashMap<String, i64>,
    now_ts: i64,
) -> bool {
    let Some(cached_quota) = acc.quota.as_ref() else {
        return true;
    };
    if cached_quota.is_forbidden {
        return false;
    }

    let hide_unlisted = app_config.proxy.hide_unlisted_official_models;
    let blocked_models = &app_config.proxy.blocked_models;
    let monitored_models = &app_config.scheduled_warmup.monitored_models;
    let groups = cached_quota
        .quota_groups
        .as_deref()
        .filter(|groups| !groups.is_empty());

    if let Some(groups) = groups {
        let pool_models: Vec<String> = cached_quota.models.iter().map(|m| m.name.clone()).collect();
        for group in groups {
            for bucket in &group.buckets {
                if !is_weekly_bucket(&bucket.window, &bucket.bucket_id) {
                    continue;
                }

                let model_to_ping = pick_model_for_group_with_policy(
                    &group.display_name,
                    &bucket.bucket_id,
                    monitored_models,
                    &pool_models,
                    hide_unlisted,
                    blocked_models,
                );
                if model_to_ping.is_empty() {
                    continue;
                }

                // 1. If a known weekly reset deadline has arrived (or is within 60s), always
                //    verify live even if cached remaining_fraction was < 1.0 before reset.
                if let Some(reset_ts) = parse_reset_time_ts(&bucket.reset_time) {
                    if now_ts >= reset_ts - 60 {
                        let key = weekly_warmup_history_key(
                            &acc.email,
                            &bucket.bucket_id,
                            &reset_ts.to_string(),
                        );
                        if !is_warmup_cooldown_active(history, &key, now_ts) {
                            return true;
                        }
                        continue;
                    }
                }

                // 2. Otherwise, check cold-start empty or floating (now + 7d) full weekly buckets.
                if bucket.remaining_fraction >= 0.999 {
                    let observed_ts = bucket
                        .observed_at
                        .map(|ms| ms / 1000)
                        .or(Some(cached_quota.last_updated));
                    if let Some(cycle_id) = weekly_warmup_cycle_id_with_observation(
                        &bucket.reset_time,
                        now_ts,
                        observed_ts,
                    ) {
                        let key =
                            weekly_warmup_history_key(&acc.email, &bucket.bucket_id, &cycle_id);
                        if !is_weekly_cycle_cooldown_active(
                            history,
                            &acc.email,
                            &bucket.bucket_id,
                            &key,
                            &cycle_id,
                            now_ts,
                        ) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    } else {
        let observed_ts = Some(cached_quota.last_updated);
        for model in &cached_quota.models {
            if model.percentage < 100 {
                continue;
            }
            if !monitored_models.contains(&model.name) {
                continue;
            }
            if !quota::is_warmup_model_policy_allowed(&model.name, hide_unlisted, blocked_models) {
                continue;
            }
            let Some(cycle_id) =
                weekly_warmup_cycle_id_with_observation(&model.reset_time, now_ts, observed_ts)
            else {
                continue;
            };
            let key = weekly_warmup_history_key(&acc.email, &model.name, &cycle_id);
            if !is_weekly_cycle_cooldown_active(
                history,
                &acc.email,
                &model.name,
                &key,
                &cycle_id,
                now_ts,
            ) {
                return true;
            }
        }
        false
    }
}

fn should_warmup_after_fetch(
    fresh_quota: &crate::models::QuotaData,
    updated_account: &Account,
    now_ts: i64,
) -> bool {
    !fresh_quota.is_forbidden && quota::is_account_eligible_for_warmup(updated_account, now_ts)
}

/// History keys for depleted weekly buckets whose reset deadline has already passed but whose
/// fresh quota still reports the same stale reset timestamp. Recording a failure cooldown for
/// these keys prevents the 5-minute scheduler from re-polling Google indefinitely.
fn stale_weekly_reset_history_keys(
    email: &str,
    quota_data: &crate::models::QuotaData,
    now_ts: i64,
) -> Vec<String> {
    let Some(groups) = quota_data
        .quota_groups
        .as_deref()
        .filter(|groups| !groups.is_empty())
    else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for group in groups {
        for bucket in &group.buckets {
            if !is_weekly_bucket(&bucket.window, &bucket.bucket_id)
                || bucket.remaining_fraction >= 0.999
            {
                continue;
            }
            let Some(reset_ts) = parse_reset_time_ts(&bucket.reset_time) else {
                continue;
            };
            if now_ts >= reset_ts {
                keys.push(weekly_warmup_history_key(
                    email,
                    &bucket.bucket_id,
                    &reset_ts.to_string(),
                ));
            }
        }
    }
    keys
}

fn record_stale_weekly_reset_checks(
    email: &str,
    quota_data: &crate::models::QuotaData,
    now_ts: i64,
) {
    let keys = stale_weekly_reset_history_keys(email, quota_data, now_ts);
    if keys.is_empty() {
        return;
    }
    let history_snapshot = {
        let mut history = WARMUP_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        for key in keys {
            history.insert(warmup_failure_history_key(&key), now_ts);
        }
        history.clone()
    };
    save_warmup_history(&history_snapshot);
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

        // Scan every 5 minutes (300s) to check for accounts reaching weekly reset time
        let mut interval = time::interval(Duration::from_secs(300));

        loop {
            interval.tick().await;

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
            let history_snapshot = snapshot_warmup_history();
            let mut tasks_to_run = Vec::new();
            let mut warmup_guards = Vec::new();
            let mut persisted_any_quota = false;

            for acc in &accounts {
                if !quota::is_account_eligible_for_warmup(acc, now_ts) {
                    continue;
                }

                // Cached-first screening: avoid unconditionally polling Google for every account
                // every 5 minutes when no weekly bucket is due or uninitialized.
                if !account_needs_live_weekly_check(acc, &app_config, &history_snapshot, now_ts) {
                    continue;
                }

                // Use the standard retry/validation/ban-probe pipeline so scheduler persistence
                // cannot bypass model-scope demotion or validation/forbidden classification.
                let mut fetch_account = acc.clone();
                let Ok(fresh_quota) = account::fetch_quota_with_retry(&mut fetch_account).await
                else {
                    continue;
                };

                // Persist the freshly fetched quota so the live check is not discarded.
                let Ok(updated_account) =
                    account::update_account_quota_internal(&acc.id, fresh_quota.clone(), true)
                else {
                    continue;
                };
                persisted_any_quota = true;

                let fresh_now_ts = Utc::now().timestamp();
                if !should_warmup_after_fetch(&fresh_quota, &updated_account, fresh_now_ts) {
                    continue;
                }

                let current_history = snapshot_warmup_history();
                let candidates = collect_weekly_warmup_candidates(
                    &acc.email,
                    &fresh_quota,
                    &app_config,
                    &current_history,
                    fresh_now_ts,
                );
                record_stale_weekly_reset_checks(&acc.email, &fresh_quota, fresh_now_ts);
                if candidates.is_empty() {
                    continue;
                }
                let Some(in_flight_guard) = try_acquire_warmup_in_flight(&acc.id) else {
                    continue;
                };
                let Ok((token, pid)) = quota::get_valid_token_for_warmup(&updated_account).await
                else {
                    continue;
                };
                for (model_to_ping, history_key) in candidates {
                    tasks_to_run.push((
                        acc.id.clone(),
                        acc.email.clone(),
                        model_to_ping,
                        token.clone(),
                        pid.clone(),
                        history_key,
                    ));
                }
                warmup_guards.push(in_flight_guard);
            }

            if persisted_any_quota {
                crate::modules::log_bridge::emit_accounts_refreshed();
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
                    let mut circuit_broken_accounts: HashSet<String> = HashSet::new();
                    for (acc_id, email, model, token, pid, history_key) in tasks_to_run {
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
                        tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
                    }

                    // Warmup outcomes are recorded above; release in-flight guards before
                    // the post-warmup refresh triggers normal recovered-model checks.
                    drop(warmup_guards);

                    // Refresh UI
                    tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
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

/// Trigger immediate smart warmup check for a single account (e.g. right after quota refresh).
///
/// Caller must provide an account snapshot with freshly persisted `account.quota`; this path does
/// not make a pre-warmup upstream quota fetch. A per-account in-flight guard prevents duplicate
/// warmups racing with the periodic scheduler.
pub async fn trigger_warmup_for_account(account: &Account) {
    let now_ts = Utc::now().timestamp();
    if !quota::is_account_eligible_for_warmup(account, now_ts) {
        return;
    }

    let Ok(app_config) = config::load_app_config() else {
        return;
    };

    if !app_config.scheduled_warmup.enabled || config::is_silent_mode_effective(&app_config) {
        return;
    }

    let Some(cached_quota) = account.quota.as_ref() else {
        return;
    };
    if cached_quota.is_forbidden {
        return;
    }

    let history_snapshot = snapshot_warmup_history();
    let candidates = collect_weekly_warmup_candidates(
        &account.email,
        cached_quota,
        &app_config,
        &history_snapshot,
        now_ts,
    );
    if candidates.is_empty() {
        record_stale_weekly_reset_checks(&account.email, cached_quota, now_ts);
        return;
    }

    let Some(_in_flight_guard) = try_acquire_warmup_in_flight(&account.id) else {
        return;
    };
    let Ok((token, pid)) = quota::get_valid_token_for_warmup(account).await else {
        return;
    };

    let mut any_succeeded = false;
    for (model_to_ping, history_key) in candidates {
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
                any_succeeded = true;
                record_warmup_history(&history_key, Utc::now().timestamp());
            }
            quota::WarmupAttemptOutcome::CircuitBreak => {
                record_warmup_failure(&history_key, Utc::now().timestamp());
                logger::log_warn(&format!(
                    "[WeeklyWarmup] Circuit-breaking remaining buckets for {} after 403/429 on {}",
                    account.email, model_to_ping
                ));
                break;
            }
            quota::WarmupAttemptOutcome::TransientFailure => {
                record_warmup_failure(&history_key, Utc::now().timestamp());
            }
        }
    }

    if any_succeeded {
        tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
        let mut refresh_account = account.clone();
        if let Ok(updated_quota) = account::fetch_quota_with_retry(&mut refresh_account).await {
            let _ = account::update_account_quota_internal(&account.id, updated_quota, true);
            crate::modules::log_bridge::emit_accounts_refreshed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;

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

    #[test]
    fn weekly_warmup_cycle_id_detects_floating_7d_timer_without_false_positives() {
        let obs_ts = DateTime::parse_from_rfc3339("2026-12-16T16:21:58Z")
            .unwrap()
            .timestamp();
        // Floating unstarted weekly bucket: reset_time = observed_ts + 7d + 2s
        assert_eq!(
            weekly_warmup_cycle_id_with_observation("2026-12-23T16:22:00Z", obs_ts, Some(obs_ts),),
            Some("initial".to_string())
        );

        // Already-running weekly timer (6d 13h remaining): must NOT trigger prematurely
        assert_eq!(
            weekly_warmup_cycle_id_with_observation("2026-12-23T05:30:00Z", obs_ts, Some(obs_ts),),
            None
        );

        // Malformed string still returns None even with observed_ts
        assert_eq!(
            weekly_warmup_cycle_id_with_observation("invalid", obs_ts, Some(obs_ts)),
            None
        );
    }

    #[test]
    fn pick_model_for_group_with_policy_isolates_dedicated_g4_and_respects_blocked_models() {
        let pool = vec![
            "gemini-3.5-flash-lite".to_string(),
            "gemini-3.8-flash-low".to_string(),
            "gemini-4-argon-high".to_string(),
            "gemini-4-argon-low".to_string(),
            "claude-sonnet-4-6".to_string(),
        ];

        // Dedicated Argon bucket must pick an Argon model (preferring -low), never general Gemini flash
        let argon_pick = pick_model_for_group_with_policy(
            "Gemini 4 Argon",
            "gemini-argon-wtu-weekly",
            &["gemini-3.8-flash-low".to_string()],
            &pool,
            true,
            &[],
        );
        assert_eq!(argon_pick, "gemini-4-argon-low");

        // Dedicated Argon bucket with no Argon models in pool returns empty instead of mis-pinging flash
        let argon_missing = pick_model_for_group_with_policy(
            "Gemini 4 Argon",
            "gemini-argon-wtu-weekly",
            &["gemini-3.8-flash-low".to_string()],
            &["gemini-3.8-flash-low".to_string()],
            true,
            &[],
        );
        assert!(argon_missing.is_empty());

        // General Gemini bucket skips unlisted gemini-3.5-flash-lite and explicitly blocked models
        let gemini_pick = pick_model_for_group_with_policy(
            "Gemini Models",
            "gemini-weekly",
            &["gemini-3.5-flash-lite".to_string()],
            &[
                "gemini-3.5-flash-lite".to_string(),
                "gemini-3.8-flash-low".to_string(),
            ],
            true,
            &[],
        );
        assert_eq!(gemini_pick, "gemini-3.8-flash-low");

        let blocked_pick = pick_model_for_group_with_policy(
            "Claude and GPT models",
            "3p-weekly",
            &["claude-sonnet-4-6".to_string()],
            &["claude-sonnet-4-6".to_string()],
            false,
            &["claude-sonnet-4-6".to_string()],
        );
        assert!(blocked_pick.is_empty());
    }

    #[test]
    fn cached_screening_skips_mid_cycle_accounts_and_flags_due_or_floating_buckets() {
        use crate::models::quota::{ModelQuota, QuotaBucket, QuotaData, QuotaGroup};
        use crate::models::{AppConfig, TokenData};

        let make_account = |bucket: QuotaBucket, last_updated: i64| -> Account {
            let token = TokenData::new(
                "at".into(),
                "rt".into(),
                3600,
                Some("u@example.com".into()),
                Some("pid".into()),
                None,
                false,
                None,
            );
            let mut acc = Account::new("acc-1".into(), "u@example.com".into(), token);
            let mut q = QuotaData::new();
            q.last_updated = last_updated;
            q.models.push(ModelQuota {
                name: "gemini-3.8-flash-low".into(),
                percentage: 100,
                reset_time: bucket.reset_time.clone(),
                display_name: None,
                supports_images: None,
                supports_thinking: None,
                thinking_budget: None,
                recommended: None,
                max_tokens: None,
                max_output_tokens: None,
                model: None,
                supported_mime_types: None,
            });
            q.quota_groups = Some(vec![QuotaGroup {
                display_name: "Gemini Models".into(),
                description: None,
                buckets: vec![bucket],
            }]);
            acc.quota = Some(q);
            acc
        };

        let mut cfg = AppConfig::new();
        cfg.scheduled_warmup.enabled = true;
        let now_ts = DateTime::parse_from_rfc3339("2026-12-24T17:00:00Z")
            .unwrap()
            .timestamp();
        let empty_history = HashMap::new();

        // 1. Mid-cycle active weekly timer (3 days left) -> must NOT poll Google live
        let mid_cycle = make_account(
            QuotaBucket {
                bucket_id: "gemini-weekly".into(),
                window: "weekly".into(),
                remaining_fraction: 0.75,
                reset_time: "2026-12-27T17:00:00Z".into(),
                observed_at: Some(now_ts * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            },
            now_ts,
        );
        assert!(!account_needs_live_weekly_check(
            &mid_cycle,
            &cfg,
            &empty_history,
            now_ts
        ));

        // 2. Depleted bucket whose cached reset_time has now passed -> MUST verify live
        let elapsed_depleted = make_account(
            QuotaBucket {
                bucket_id: "gemini-weekly".into(),
                window: "weekly".into(),
                remaining_fraction: 0.15,
                reset_time: "2026-12-24T16:55:00Z".into(),
                observed_at: Some((now_ts - 600) * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            },
            now_ts - 600,
        );
        assert!(account_needs_live_weekly_check(
            &elapsed_depleted,
            &cfg,
            &empty_history,
            now_ts
        ));

        // 3. Unstarted floating 7d bucket (rem=1.0, reset = observed + 7d) -> MUST verify live
        let floating = make_account(
            QuotaBucket {
                bucket_id: "gemini-weekly".into(),
                window: "weekly".into(),
                remaining_fraction: 1.0,
                reset_time: "2026-12-31T17:00:02Z".into(),
                observed_at: Some(now_ts * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            },
            now_ts,
        );
        assert!(account_needs_live_weekly_check(
            &floating,
            &cfg,
            &empty_history,
            now_ts
        ));

        // 4. Once any weekly warmup for (email, bucket_id) succeeded within 6d, skip even if
        //    the cycle_id representation changed (e.g. timestamp -> initial/floating)
        let recent_history = HashMap::from([(
            "u@example.com:gemini-weekly:weekly:1798131300".to_string(),
            now_ts - 3600,
        )]);
        assert!(!account_needs_live_weekly_check(
            &floating,
            &cfg,
            &recent_history,
            now_ts
        ));
        assert!(collect_weekly_warmup_candidates(
            &floating.email,
            floating.quota.as_ref().unwrap(),
            &cfg,
            &recent_history,
            now_ts,
        )
        .is_empty());
    }

    #[test]
    fn floating_cycle_tolerance_covers_clock_skew_and_enforces_boundaries() {
        let obs_ts = DateTime::parse_from_rfc3339("2026-12-16T16:21:58Z")
            .unwrap()
            .timestamp();
        let reset_time = |delta: i64| {
            DateTime::from_timestamp(obs_ts + WEEKLY_WINDOW_SECONDS + delta, 0)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };

        assert_eq!(
            weekly_warmup_cycle_id_with_observation(
                &reset_time(-FLOATING_WEEKLY_BEFORE_TOLERANCE_SECS),
                obs_ts,
                Some(obs_ts),
            ),
            Some("initial".to_string())
        );
        assert_eq!(
            weekly_warmup_cycle_id_with_observation(
                &reset_time(-FLOATING_WEEKLY_BEFORE_TOLERANCE_SECS - 1),
                obs_ts,
                Some(obs_ts),
            ),
            None
        );
        assert_eq!(
            weekly_warmup_cycle_id_with_observation(
                &reset_time(FLOATING_WEEKLY_AFTER_TOLERANCE_SECS),
                obs_ts,
                Some(obs_ts),
            ),
            Some("initial".to_string())
        );
        assert_eq!(
            weekly_warmup_cycle_id_with_observation(
                &reset_time(FLOATING_WEEKLY_AFTER_TOLERANCE_SECS + 1),
                obs_ts,
                Some(obs_ts),
            ),
            None
        );
    }

    #[test]
    fn cold_start_and_empty_groups_fall_back_to_model_screening() {
        use crate::models::quota::{ModelQuota, QuotaData};
        use crate::models::{AppConfig, TokenData};

        let token = TokenData::new(
            "at".into(),
            "rt".into(),
            3600,
            Some("u@example.com".into()),
            Some("pid".into()),
            None,
            false,
            None,
        );
        let mut acc = Account::new("acc-1".into(), "u@example.com".into(), token);
        let mut cfg = AppConfig::new();
        cfg.scheduled_warmup.enabled = true;
        cfg.scheduled_warmup.monitored_models = vec!["gemini-3.8-flash-low".into()];
        let now_ts = 1_800_000_000;
        let empty_history = HashMap::new();

        assert!(
            account_needs_live_weekly_check(&acc, &cfg, &empty_history, now_ts),
            "accounts without any cached quota must still be live-checked like the old scheduler"
        );

        let mut quota = QuotaData::new();
        quota.last_updated = now_ts;
        quota.quota_groups = Some(Vec::new());
        quota.models.push(ModelQuota {
            name: "gemini-3.8-flash-low".into(),
            percentage: 100,
            reset_time: String::new(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        });
        acc.quota = Some(quota);

        assert!(account_needs_live_weekly_check(
            &acc,
            &cfg,
            &empty_history,
            now_ts
        ));
        let candidates = collect_weekly_warmup_candidates(
            &acc.email,
            acc.quota.as_ref().unwrap(),
            &cfg,
            &empty_history,
            now_ts,
        );
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].0, "gemini-3.8-flash-low");
        assert_eq!(
            candidates[0].1,
            "u@example.com:gemini-3.8-flash-low:weekly:initial"
        );
    }

    #[test]
    fn late_success_does_not_delay_the_next_fixed_weekly_cycle() {
        use crate::models::quota::{ModelQuota, QuotaBucket, QuotaData, QuotaGroup};
        use crate::models::{AppConfig, TokenData};

        let token = TokenData::new(
            "at".into(),
            "rt".into(),
            3600,
            Some("u@example.com".into()),
            Some("pid".into()),
            None,
            false,
            None,
        );
        let mut acc = Account::new("acc-1".into(), "u@example.com".into(), token);
        let now_ts = DateTime::parse_from_rfc3339("2026-12-24T17:00:00Z")
            .unwrap()
            .timestamp();
        let reset_ts = DateTime::parse_from_rfc3339("2026-12-24T16:55:00Z")
            .unwrap()
            .timestamp();
        let mut quota = QuotaData::new();
        quota.last_updated = now_ts - 600;
        quota.models.push(ModelQuota {
            name: "gemini-3.8-flash-low".into(),
            percentage: 100,
            reset_time: "2026-12-24T16:55:00Z".into(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        });
        quota.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".into(),
            description: None,
            buckets: vec![QuotaBucket {
                bucket_id: "gemini-weekly".into(),
                window: "weekly".into(),
                remaining_fraction: 1.0,
                reset_time: "2026-12-24T16:55:00Z".into(),
                observed_at: Some((now_ts - 600) * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            }],
        }]);
        acc.quota = Some(quota);

        let mut cfg = AppConfig::new();
        cfg.scheduled_warmup.enabled = true;
        // Previous cycle succeeded late yesterday; the new reset cycle must not be suppressed.
        let history = HashMap::from([(
            weekly_warmup_history_key(
                "u@example.com",
                "gemini-weekly",
                &(reset_ts - 7 * 86400).to_string(),
            ),
            now_ts - 86400,
        )]);

        assert!(account_needs_live_weekly_check(
            &acc, &cfg, &history, now_ts
        ));
        let candidates = collect_weekly_warmup_candidates(
            &acc.email,
            acc.quota.as_ref().unwrap(),
            &cfg,
            &history,
            now_ts,
        );
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            candidates[0].1,
            format!("u@example.com:gemini-weekly:weekly:{reset_ts}")
        );
    }

    #[test]
    fn post_fetch_warmup_gate_rechecks_updated_account_eligibility() {
        use crate::models::quota::QuotaData;
        use crate::models::TokenData;

        let token = TokenData::new(
            "at".into(),
            "rt".into(),
            3600,
            Some("u@example.com".into()),
            Some("pid".into()),
            None,
            false,
            None,
        );
        let mut account = Account::new("acc-post-fetch".into(), "u@example.com".into(), token);
        let mut quota = QuotaData::new();
        let now_ts = 1_800_000_000;

        assert!(should_warmup_after_fetch(&quota, &account, now_ts));

        account.proxy_disabled = true;
        assert!(!should_warmup_after_fetch(&quota, &account, now_ts));
        account.proxy_disabled = false;

        account.disabled = true;
        assert!(!should_warmup_after_fetch(&quota, &account, now_ts));
        account.disabled = false;

        account.banned = true;
        assert!(!should_warmup_after_fetch(&quota, &account, now_ts));
        account.banned = false;

        quota.is_forbidden = true;
        assert!(!should_warmup_after_fetch(&quota, &account, now_ts));
    }

    #[test]
    fn fallback_model_screening_enforces_full_warmup_model_policy() {
        use crate::models::quota::{ModelQuota, QuotaData};
        use crate::models::{AppConfig, TokenData};

        let token = TokenData::new(
            "at".into(),
            "rt".into(),
            3600,
            Some("u@example.com".into()),
            Some("pid".into()),
            None,
            false,
            None,
        );
        let mut account = Account::new("acc-policy".into(), "u@example.com".into(), token);
        let now_ts = 1_800_000_000;
        let mut cfg = AppConfig::new();
        cfg.scheduled_warmup.enabled = true;
        cfg.scheduled_warmup.monitored_models = vec![
            "gemini-3.8-flash-low-disabled".into(),
            "gemini-flash-worker-agy".into(),
            "gemini-3.8-flash-low".into(),
        ];
        let empty_history = HashMap::new();

        let model = |name: &str| ModelQuota {
            name: name.into(),
            percentage: 100,
            reset_time: String::new(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        };

        let mut only_disallowed = QuotaData::new();
        only_disallowed.last_updated = now_ts;
        only_disallowed.quota_groups = None;
        only_disallowed
            .models
            .push(model("gemini-3.8-flash-low-disabled"));
        let mut acc_only_disallowed = account.clone();
        acc_only_disallowed.quota = Some(only_disallowed);
        assert!(
            !account_needs_live_weekly_check(&acc_only_disallowed, &cfg, &empty_history, now_ts),
            "fallback screening must reject policy-disabled models"
        );
        assert!(collect_weekly_warmup_candidates(
            &acc_only_disallowed.email,
            acc_only_disallowed.quota.as_ref().unwrap(),
            &cfg,
            &empty_history,
            now_ts,
        )
        .is_empty());

        let mut quota = QuotaData::new();
        quota.last_updated = now_ts;
        quota.quota_groups = None;
        quota.models.push(model("gemini-3.8-flash-low-disabled"));
        quota.models.push(model("gemini-flash-worker-agy"));
        quota.models.push(model("gemini-3.8-flash-low"));
        account.quota = Some(quota);

        assert!(account_needs_live_weekly_check(
            &account,
            &cfg,
            &empty_history,
            now_ts
        ));
        let candidates = collect_weekly_warmup_candidates(
            &account.email,
            account.quota.as_ref().unwrap(),
            &cfg,
            &empty_history,
            now_ts,
        );
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].0, "gemini-3.8-flash-low");
    }

    #[test]
    fn stale_depleted_weekly_reset_gets_failure_cooldown() {
        use crate::models::quota::{ModelQuota, QuotaBucket, QuotaData, QuotaGroup};
        use crate::models::{AppConfig, TokenData};

        let token = TokenData::new(
            "at".into(),
            "rt".into(),
            3600,
            Some("stale@example.com".into()),
            Some("pid".into()),
            None,
            false,
            None,
        );
        let mut account = Account::new("acc-stale".into(), "stale@example.com".into(), token);
        let now_ts = DateTime::parse_from_rfc3339("2026-12-24T17:00:00Z")
            .unwrap()
            .timestamp();
        let reset_ts = DateTime::parse_from_rfc3339("2026-12-24T16:55:00Z")
            .unwrap()
            .timestamp();
        let mut quota = QuotaData::new();
        quota.last_updated = now_ts;
        quota.models.push(ModelQuota {
            name: "gemini-3.8-flash".into(),
            percentage: 40,
            reset_time: String::new(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        });
        quota.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".into(),
            description: None,
            buckets: vec![QuotaBucket {
                bucket_id: "gemini-weekly".into(),
                window: "weekly".into(),
                remaining_fraction: 0.25,
                reset_time: reset_ts.to_string(),
                observed_at: Some(now_ts * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            }],
        }]);
        let keys = stale_weekly_reset_history_keys(&account.email, &quota, now_ts);
        assert_eq!(keys.len(), 1);
        let key = &keys[0];
        assert!(key.ends_with(&format!(":{reset_ts}")));
        account.quota = Some(quota);

        let mut cfg = AppConfig::new();
        cfg.scheduled_warmup.enabled = true;
        let empty_history = HashMap::new();
        assert!(account_needs_live_weekly_check(
            &account,
            &cfg,
            &empty_history,
            now_ts
        ));

        let cooled_history = HashMap::from([(warmup_failure_history_key(key), now_ts)]);
        assert!(
            !account_needs_live_weekly_check(&account, &cfg, &cooled_history, now_ts),
            "stale reset must honor the recorded failure cooldown"
        );
        assert!(
            account_needs_live_weekly_check(&account, &cfg, &cooled_history, now_ts + 60 * 60 + 1),
            "cooldown expiry should re-enable live checks"
        );
    }

    #[test]
    fn per_account_in_flight_guard_blocks_duplicate_warmup_scheduling() {
        let account_id = "test-in-flight-account";
        let first = try_acquire_warmup_in_flight(account_id)
            .expect("first warmup acquisition should succeed");
        assert!(try_acquire_warmup_in_flight(account_id).is_none());
        drop(first);
        let second =
            try_acquire_warmup_in_flight(account_id).expect("guard should be released after drop");
        drop(second);
    }
}
