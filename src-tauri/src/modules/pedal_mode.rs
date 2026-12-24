//! 蹬额度模式（Pedal Mode）后端状态持久化与后台自动恢复。
//!
//! 解决轻量模式关闭主窗口（销毁 WebView）或 Headless 模式下，
//! 已激活的蹬额度账号在配额耗尽（0%）或到达官方重置时间后无法自动恢复原始优先级的问题。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};

use crate::models::Account;
use crate::modules::{account, logger};

const PEDAL_WATCHER_INTERVAL_SECS: u64 = 60;
const PEDAL_IMMINENT_WINDOW_SECS: i64 = 24 * 3600;

static PEDAL_WATCHER_STARTED: AtomicBool = AtomicBool::new(false);
static PEDAL_RECOVERY_LOCK: Lazy<tokio::sync::Mutex<()>> =
    Lazy::new(|| tokio::sync::Mutex::new(()));

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PedalModeBackendState {
    pub active: bool,
    pub target_model: String,
    #[serde(default)]
    pub target_account_ids: Vec<String>,
    #[serde(default)]
    pub original_priorities: HashMap<String, u8>,
    #[serde(default)]
    pub original_model_priorities: HashMap<String, HashMap<String, u8>>,
    #[serde(default)]
    pub temporarily_disabled_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PedalRecoveryPlan {
    pub accounts_to_restore: Vec<String>,
    pub should_exit: bool,
    pub reason: Option<&'static str>,
}

fn pedal_state_path() -> Result<PathBuf, String> {
    Ok(account::get_data_dir()?.join("pedal_mode.json"))
}

pub fn load_pedal_mode_state() -> Result<Option<PedalModeBackendState>, String> {
    let path = pedal_state_path()?;
    if !path.exists() {
        return Ok(None);
    }
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read pedal_mode.json: {e}"))?;
    let state: PedalModeBackendState = serde_json::from_str(&content)
        .map_err(|e| format!("Failed to parse pedal_mode.json: {e}"))?;
    if !state.active || state.target_account_ids.is_empty() {
        return Ok(None);
    }
    Ok(Some(state))
}

pub fn save_pedal_mode_state(mut state: PedalModeBackendState) -> Result<(), String> {
    if !state.active || state.target_account_ids.is_empty() {
        return clear_pedal_mode_state();
    }
    let normalized_model = state.target_model.trim().to_ascii_lowercase();
    if normalized_model != "gemini" && normalized_model != "claude" {
        return Err(format!(
            "Unsupported pedal target_model: {}",
            state.target_model
        ));
    }
    state.target_model = normalized_model;

    for &p in state.original_priorities.values() {
        crate::models::account::validate_priority(p)?;
    }
    for mp in state.original_model_priorities.values() {
        crate::models::account::validate_model_priorities(mp)?;
    }

    let path = pedal_state_path()?;
    let content = serde_json::to_string_pretty(&state)
        .map_err(|e| format!("Failed to serialize pedal_mode.json: {e}"))?;
    crate::utils::fs::write_atomic(&path, content.as_bytes())
        .map_err(|e| format!("Failed to persist pedal_mode.json: {e}"))
}

pub fn clear_pedal_mode_state() -> Result<(), String> {
    let path = pedal_state_path()?;
    if path.exists() {
        std::fs::remove_file(&path)
            .map_err(|e| format!("Failed to remove pedal_mode.json: {e}"))?;
    }
    Ok(())
}

fn parse_reset_ts(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp());
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(num) = trimmed.parse::<i64>() {
            return Some(if trimmed.len() <= 10 { num } else { num / 1000 });
        }
    }
    None
}

fn extract_weekly_quota_for_target(account: &Account, target_model: &str) -> Option<(i32, String)> {
    let quota = account.quota.as_ref()?;
    let groups = quota.quota_groups.as_deref()?;
    if groups.is_empty() {
        return None;
    }

    let known_codenames: Vec<String> = quota
        .models
        .iter()
        .filter_map(|m| {
            let nl = m.name.trim().to_lowercase();
            if nl.contains("-disabled") || nl.ends_with("_disabled") {
                None
            } else {
                crate::proxy::common::model_mapping::extract_gemini4_codename(&nl)
            }
        })
        .collect();

    let matching_group = if target_model == "claude" {
        groups
            .iter()
            .find(|g| g.dedicated_g4_codename(&known_codenames).is_none() && g.is_third_party())
    } else {
        groups
            .iter()
            .find(|g| {
                g.dedicated_g4_codename(&known_codenames).is_none()
                    && !g.is_third_party()
                    && (g.display_name.to_lowercase().contains("gemini")
                        || g.buckets
                            .iter()
                            .any(|b| b.bucket_id.to_lowercase().contains("gemini")))
            })
            .or_else(|| {
                groups.iter().find(|g| {
                    g.dedicated_g4_codename(&known_codenames).is_none() && !g.is_third_party()
                })
            })
    }?;

    let weekly_bucket = matching_group
        .buckets
        .iter()
        .filter(|b| {
            let w = format!("{} {}", b.window, b.bucket_id).to_lowercase();
            w.contains("week") || w.contains("7d")
        })
        .min_by(|a, b| {
            a.remaining_fraction
                .partial_cmp(&b.remaining_fraction)
                .unwrap_or(std::cmp::Ordering::Equal)
        })?;

    let pct = (weekly_bucket.remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as i32;
    Some((pct, weekly_bucket.reset_time.clone()))
}

/// 纯函数：根据目标账号最新配额快照与当前时间戳计算需要恢复优先级的账号以及是否应整体退出蹬额度模式。
pub(crate) fn evaluate_pedal_recovery(
    state: &PedalModeBackendState,
    accounts: &[Account],
    now_ts: i64,
) -> PedalRecoveryPlan {
    if !state.active || state.target_account_ids.is_empty() {
        return PedalRecoveryPlan {
            accounts_to_restore: Vec::new(),
            should_exit: false,
            reason: None,
        };
    }

    let target_accounts: Vec<&Account> = accounts
        .iter()
        .filter(|a| state.target_account_ids.iter().any(|id| id == &a.id))
        .collect();

    if target_accounts.is_empty() {
        return PedalRecoveryPlan {
            accounts_to_restore: state.target_account_ids.clone(),
            should_exit: true,
            reason: Some("target_missing"),
        };
    }

    let mut partial_restores = Vec::new();
    let mut all_drained = true;
    let mut all_reset = true;

    for acc in &target_accounts {
        let Some((pct, reset_time)) = extract_weekly_quota_for_target(acc, &state.target_model)
        else {
            // 配额未就绪时保守保护，防止误判为 0% 提前退出
            all_drained = false;
            all_reset = false;
            continue;
        };

        if pct <= 0 {
            let model_p = acc.model_priorities.get(&state.target_model).copied();
            if acc.priority <= 1 || model_p == Some(1) {
                partial_restores.push(acc.id.clone());
            }
        } else {
            all_drained = false;
        }

        let is_this_reset = parse_reset_ts(&reset_time).is_some_and(|reset_ts| {
            let diff_secs = reset_ts - now_ts;
            diff_secs <= 0 || diff_secs > PEDAL_IMMINENT_WINDOW_SECS
        });
        if !is_this_reset {
            all_reset = false;
        }
    }

    if all_drained || all_reset {
        PedalRecoveryPlan {
            accounts_to_restore: state.target_account_ids.clone(),
            should_exit: true,
            reason: Some(if all_drained {
                "all_drained"
            } else {
                "all_reset"
            }),
        }
    } else {
        PedalRecoveryPlan {
            accounts_to_restore: partial_restores,
            should_exit: false,
            reason: None,
        }
    }
}

/// 后端执行一次蹬额度自动恢复检测；若发生单账号恢复或整体退出则返回 `true`。
pub async fn check_and_auto_recover(
    proxy_state: &crate::commands::proxy::ProxyServiceState,
    app_handle: Option<&tauri::AppHandle>,
) -> bool {
    let Ok(_guard) = PEDAL_RECOVERY_LOCK.try_lock() else {
        return false;
    };

    let Ok(Some(state)) = load_pedal_mode_state() else {
        return false;
    };

    let Ok(accounts) = account::list_accounts() else {
        return false;
    };

    let now_ts = chrono::Utc::now().timestamp();
    let plan = evaluate_pedal_recovery(&state, &accounts, now_ts);
    if !plan.should_exit && plan.accounts_to_restore.is_empty() {
        return false;
    }

    if plan.should_exit {
        // 先清理后端持久化状态，防止后续事件并发重入
        if let Err(e) = clear_pedal_mode_state() {
            logger::log_warn(&format!(
                "[PedalMode] Failed to clear pedal_mode.json on exit: {}",
                e
            ));
        }
    }

    let active_managers = proxy_state.active_token_managers().await;
    for id in &plan.accounts_to_restore {
        let orig_p = state.original_priorities.get(id).copied().unwrap_or(50);
        let orig_mp = state
            .original_model_priorities
            .get(id)
            .cloned()
            .unwrap_or_default();
        match account::update_account_priority_with_models(id, orig_p, Some(orig_mp)) {
            Ok(saved_mp) => {
                for tm in &active_managers {
                    tm.update_account_model_priorities(id, orig_p, Some(saved_mp.clone()));
                }
            }
            Err(e) => {
                logger::log_warn(&format!(
                    "[PedalMode] Failed to restore priority for account {}: {}",
                    id, e
                ));
            }
        }
    }

    if plan.should_exit {
        // 容错恢复旧版本可能遗留的临时禁用账号
        for id in &state.temporarily_disabled_ids {
            let needs_enable = accounts
                .iter()
                .find(|a| &a.id == id)
                .is_none_or(|a| a.proxy_disabled);
            if needs_enable {
                if let Ok(mut acc) = account::load_account(id) {
                    if acc.proxy_disabled {
                        acc.proxy_disabled = false;
                        acc.proxy_disabled_reason = None;
                        acc.proxy_disabled_at = None;
                        let _ = account::save_account(&acc);
                    }
                }
            }
        }
        for tm in &active_managers {
            tm.clear_all_sessions();
            let _ = tm.reload_all_accounts().await;
        }
        logger::log_info(&format!(
            "[PedalMode] Auto-exited pedal mode in background (target={}, reason={:?}, restored={} account(s))",
            state.target_model,
            plan.reason,
            plan.accounts_to_restore.len()
        ));
    } else {
        logger::log_info(&format!(
            "[PedalMode] Restored priority for {} drained account(s) in background while pedal mode remains active",
            plan.accounts_to_restore.len()
        ));
    }

    crate::modules::log_bridge::emit_accounts_refreshed();
    if let Some(handle) = app_handle {
        use tauri::Emitter;
        let _ = handle.emit("accounts://refreshed", ());
        if plan.should_exit {
            let _ = handle.emit("pedal://updated", ());
        }
    }

    true
}

/// 启动后台 60 秒蹬额度恢复守卫（即使主窗口在轻量模式下已销毁也能按时自动恢复优先级）。
pub fn start_pedal_recovery_watcher(
    app_handle: Option<tauri::AppHandle>,
    proxy_state: crate::commands::proxy::ProxyServiceState,
) {
    if PEDAL_WATCHER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(PEDAL_WATCHER_INTERVAL_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            interval.tick().await;
            let _ = check_and_auto_recover(&proxy_state, app_handle.as_ref()).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::quota::{QuotaBucket, QuotaData, QuotaGroup};
    use crate::models::TokenData;

    fn make_account(
        id: &str,
        priority: u8,
        gemini_rem: f64,
        gemini_reset: &str,
        claude_rem: f64,
        claude_reset: &str,
    ) -> Account {
        let token = TokenData::new(
            "at".into(),
            "rt".into(),
            3600,
            Some(format!("{id}@example.com")),
            Some("pid".into()),
            None,
            false,
            None,
        );
        let mut acc = Account::new(id.into(), format!("{id}@example.com"), token);
        acc.priority = priority;
        let mut q = QuotaData::new();
        q.quota_groups = Some(vec![
            QuotaGroup {
                display_name: "Gemini Models".into(),
                description: None,
                buckets: vec![QuotaBucket {
                    bucket_id: "gemini-weekly".into(),
                    window: "weekly".into(),
                    remaining_fraction: gemini_rem,
                    reset_time: gemini_reset.into(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            },
            QuotaGroup {
                display_name: "Claude and GPT models".into(),
                description: None,
                buckets: vec![QuotaBucket {
                    bucket_id: "3p-weekly".into(),
                    window: "weekly".into(),
                    remaining_fraction: claude_rem,
                    reset_time: claude_reset.into(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            },
        ]);
        acc.quota = Some(q);
        acc
    }

    #[test]
    fn evaluate_pedal_recovery_restores_single_drained_and_exits_when_all_drained_or_reset() {
        let now_ts = chrono::DateTime::parse_from_rfc3339("2026-12-24T12:00:00Z")
            .unwrap()
            .timestamp();
        let soon_reset = "2026-12-24T20:00:00Z"; // +8h (< 24h)
        let past_reset = "2026-12-24T11:55:00Z"; // -5m (elapsed)
        let next_week = "2026-12-31T12:00:00Z"; // +7d (> 24h, rolled over)

        let state = PedalModeBackendState {
            active: true,
            target_model: "gemini".into(),
            target_account_ids: vec!["acc-1".into(), "acc-2".into()],
            original_priorities: HashMap::from([("acc-1".into(), 50), ("acc-2".into(), 40)]),
            original_model_priorities: HashMap::new(),
            temporarily_disabled_ids: Vec::new(),
        };

        // 1. One drained to 0%, one still has 20%: restore only acc-1, stay active
        let acc1_drained = make_account("acc-1", 1, 0.0, soon_reset, 0.8, next_week);
        let acc2_active = make_account("acc-2", 1, 0.2, soon_reset, 0.8, next_week);
        let plan1 = evaluate_pedal_recovery(&state, &[acc1_drained, acc2_active], now_ts);
        assert!(!plan1.should_exit);
        assert_eq!(plan1.accounts_to_restore, vec!["acc-1".to_string()]);

        // 2. Both drained to 0%: exit and restore both
        let acc1_zero = make_account("acc-1", 50, 0.0, soon_reset, 0.8, next_week);
        let acc2_zero = make_account("acc-2", 1, 0.0, soon_reset, 0.8, next_week);
        let plan2 = evaluate_pedal_recovery(&state, &[acc1_zero, acc2_zero], now_ts);
        assert!(plan2.should_exit);
        assert_eq!(plan2.reason, Some("all_drained"));
        assert_eq!(plan2.accounts_to_restore.len(), 2);

        // 3. Official reset time reached or rolled >24h even with remaining quota: exit
        let acc1_past = make_account("acc-1", 1, 0.3, past_reset, 0.8, next_week);
        let acc2_rolled = make_account("acc-2", 1, 1.0, next_week, 0.8, next_week);
        let plan3 = evaluate_pedal_recovery(&state, &[acc1_past, acc2_rolled], now_ts);
        assert!(plan3.should_exit);
        assert_eq!(plan3.reason, Some("all_reset"));

        // 4. Missing quota snapshot does not falsely trigger premature exit
        let mut acc1_unready = make_account("acc-1", 1, 0.0, soon_reset, 0.8, next_week);
        acc1_unready.quota = None;
        let acc2_zero2 = make_account("acc-2", 1, 0.0, soon_reset, 0.8, next_week);
        let plan4 = evaluate_pedal_recovery(&state, &[acc1_unready, acc2_zero2], now_ts);
        assert!(!plan4.should_exit);
        assert_eq!(plan4.accounts_to_restore, vec!["acc-2".to_string()]);
    }

    #[test]
    fn backend_pedal_auto_recovery_restores_disk_priority_and_clears_state_file() {
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp_dir = tempfile::tempdir().unwrap();
        let prev_dir = std::env::var_os("ABV_DATA_DIR");
        std::env::set_var("ABV_DATA_DIR", tmp_dir.path());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let acc = make_account(
                "acc-pedal-1",
                1,
                0.25,
                "2026-01-01T00:00:00Z", // already in the past -> official reset reached
                1.0,
                "2026-12-31T00:00:00Z",
            );
            account::save_account(&acc).unwrap();
            let mut index = account::load_account_index().unwrap_or_default();
            index.accounts.push(crate::models::AccountSummary {
                id: acc.id.clone(),
                email: acc.email.clone(),
                name: acc.name.clone(),
                created_at: acc.created_at,
                last_used: acc.last_used,
                disabled: false,
                proxy_disabled: false,
                protected_models: Default::default(),
            });
            account::save_account_index(&index).unwrap();

            save_pedal_mode_state(PedalModeBackendState {
                active: true,
                target_model: "gemini".into(),
                target_account_ids: vec!["acc-pedal-1".into()],
                original_priorities: HashMap::from([("acc-pedal-1".into(), 50)]),
                original_model_priorities: HashMap::from([(
                    "acc-pedal-1".into(),
                    HashMap::from([("gemini".into(), 30)]),
                )]),
                temporarily_disabled_ids: Vec::new(),
            })
            .unwrap();

            let proxy_state = crate::commands::proxy::ProxyServiceState::new();
            let recovered = check_and_auto_recover(&proxy_state, None).await;
            assert!(
                recovered,
                "backend recovery should trigger when reset elapsed"
            );
            assert!(
                load_pedal_mode_state().unwrap().is_none(),
                "pedal_mode.json must be cleared after auto-exit"
            );

            let reloaded = account::load_account("acc-pedal-1").unwrap();
            assert_eq!(reloaded.priority, 50);
            assert_eq!(reloaded.model_priorities.get("gemini"), Some(&30));
        });

        match prev_dir {
            Some(v) => std::env::set_var("ABV_DATA_DIR", v),
            None => std::env::remove_var("ABV_DATA_DIR"),
        }
    }
}
