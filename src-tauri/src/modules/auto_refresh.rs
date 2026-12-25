//! 后台全量配额自动刷新调度器 (Fixes #3958)。
//!
//! 在后端常驻轮询协程中消费 `auto_refresh` 与 `refresh_interval` 配置，
//! 确保无论在无头模式 (`--headless`) 还是 GUI 模式下均能独立且定时地刷新账号配额；
//! 同时收敛全局定时刷新权威来源，避免多前端窗口（如主窗口 + 悬浮窗）并发重复轮询。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use once_cell::sync::Lazy;

use crate::models::quota::parse_reset_timestamp;
use crate::modules::{config, logger};

/// 启动后给账号索引加载留出的短暂等待
const INITIAL_STARTUP_DELAY: Duration = Duration::from_secs(5);
/// 调度器状态检测轮询步长（秒）
const POLL_INTERVAL_SECS: u64 = 10;
/// 倒计时归零后等待上游翻桶的宽限时间（秒）
const EXPIRED_RESET_GRACE_SECS: i64 = 5;
/// 到期定向补刷扫描节流间隔（秒），避免 10 秒心跳持续读取账号文件
const EXPIRED_RESET_SCAN_INTERVAL_SECS: i64 = 30;
/// 单个账号到期定向刷新的基础重试冷却时间（秒），防止上游延迟翻桶或网络失败导致高频刷屏
const EXPIRED_RESET_RETRY_COOLDOWN_SECS: i64 = 120;
/// 到期定向刷新指数退避后的最大冷却时间（秒），避免沿用陈旧 reset_time 的账号无限高频重试
const EXPIRED_RESET_MAX_RETRY_COOLDOWN_SECS: i64 = 1800;

/// 单账号到期定向刷新尝试记录：连续未翻桶时按指数退避拉长重试间隔。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExpiredResetAttempt {
    pub last_ts: i64,
    pub streak: u32,
}

impl ExpiredResetAttempt {
    pub(crate) fn new(last_ts: i64, streak: u32) -> Self {
        Self {
            last_ts,
            streak: streak.max(1),
        }
    }

    fn cooldown_secs(self) -> i64 {
        let shift = self.streak.saturating_sub(1).min(8);
        EXPIRED_RESET_RETRY_COOLDOWN_SECS
            .saturating_mul(1_i64 << shift)
            .min(EXPIRED_RESET_MAX_RETRY_COOLDOWN_SECS)
    }
}

/// 单进程只允许启动一次后台定时器
static AUTO_REFRESH_STARTED: AtomicBool = AtomicBool::new(false);
/// 上次成功触发/完成全量刷新的时间戳（秒）
static LAST_REFRESH_TIMESTAMP: AtomicI64 = AtomicI64::new(0);
/// 上次成功触发/完成活跃账号刷新的时间戳（秒）
static LAST_ACTIVE_REFRESH_TIMESTAMP: AtomicI64 = AtomicI64::new(0);
/// 标识当前是否有全量刷新任务正在执行中，防止慢速网络下多轮任务重叠并发
static IS_REFRESHING: AtomicBool = AtomicBool::new(false);
/// 记录每个账号最近一次到期定向刷新尝试及连续未解决次数
static EXPIRED_RESET_ATTEMPTS: Lazy<Mutex<HashMap<String, ExpiredResetAttempt>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// 后台自动刷新动作类型（支持区分活跃账号与其余闲置账号，Ref #4206）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoRefreshAction {
    None,
    Full,
    ActiveOnly,
}

/// 记录全量配额刷新的最新时间戳（无论由启动刷新、手动触发还是后台定时触发）
pub fn record_refresh_timestamp(ts: i64) {
    LAST_REFRESH_TIMESTAMP.store(ts, Ordering::SeqCst);
    LAST_ACTIVE_REFRESH_TIMESTAMP.store(ts, Ordering::SeqCst);
}

/// 记录仅活跃账号刷新的最新时间戳
pub fn record_active_refresh_timestamp(ts: i64) {
    LAST_ACTIVE_REFRESH_TIMESTAMP.store(ts, Ordering::SeqCst);
}

/// 获取上次全量刷新的时间戳
pub fn get_last_refresh_timestamp() -> i64 {
    LAST_REFRESH_TIMESTAMP.load(Ordering::SeqCst)
}

/// 获取上次活跃账号刷新的时间戳
pub fn get_last_active_refresh_timestamp() -> i64 {
    LAST_ACTIVE_REFRESH_TIMESTAMP.load(Ordering::SeqCst)
}

/// 检查当前是否正在执行全量刷新
pub fn is_refreshing() -> bool {
    IS_REFRESHING.load(Ordering::SeqCst)
}

/// 判断当前时间点是否满足自动刷新触发条件（纯函数，便于单测验证）
pub fn should_trigger_auto_refresh(
    auto_refresh_enabled: bool,
    refresh_interval_mins: i32,
    now_ts: i64,
    last_refresh_ts: i64,
    currently_refreshing: bool,
) -> bool {
    if !auto_refresh_enabled || refresh_interval_mins <= 0 {
        return false;
    }
    if currently_refreshing {
        return false;
    }
    let interval_secs = (refresh_interval_mins.max(1) as i64).saturating_mul(60);
    now_ts.saturating_sub(last_refresh_ts) >= interval_secs
}

/// 根据主刷新间隔（当前/活跃账号）与闲置账号刷新间隔决定本次调度动作（纯函数，便于单测）
pub fn resolve_auto_refresh_action(
    auto_refresh_enabled: bool,
    refresh_interval_mins: i32,
    idle_refresh_interval_mins: Option<i32>,
    now_ts: i64,
    last_full_ts: i64,
    last_active_ts: i64,
    currently_refreshing: bool,
) -> AutoRefreshAction {
    if !auto_refresh_enabled || refresh_interval_mins <= 0 || currently_refreshing {
        return AutoRefreshAction::None;
    }

    let active_interval_secs = (refresh_interval_mins.max(1) as i64).saturating_mul(60);
    match idle_refresh_interval_mins {
        // 未配置独立闲置间隔，或与主间隔一致：保持原有全量刷新行为
        None => {
            if now_ts.saturating_sub(last_full_ts) >= active_interval_secs {
                AutoRefreshAction::Full
            } else {
                AutoRefreshAction::None
            }
        }
        Some(idle_mins) if idle_mins == refresh_interval_mins => {
            if now_ts.saturating_sub(last_full_ts) >= active_interval_secs {
                AutoRefreshAction::Full
            } else {
                AutoRefreshAction::None
            }
        }
        // 0 或负数：禁用闲置账号自动轮询，仅按主间隔刷新当前/活跃账号
        Some(idle_mins) if idle_mins <= 0 => {
            if now_ts.saturating_sub(last_active_ts) >= active_interval_secs {
                AutoRefreshAction::ActiveOnly
            } else {
                AutoRefreshAction::None
            }
        }
        // 独立闲置间隔：满闲置间隔执行全量刷新（同时覆盖活跃账号），否则满主间隔执行活跃账号刷新
        Some(idle_mins) => {
            let idle_interval_secs = (idle_mins as i64).saturating_mul(60);
            if now_ts.saturating_sub(last_full_ts) >= idle_interval_secs {
                AutoRefreshAction::Full
            } else if now_ts.saturating_sub(last_active_ts) >= active_interval_secs {
                AutoRefreshAction::ActiveOnly
            } else {
                AutoRefreshAction::None
            }
        }
    }
}

/// RAII 刷新并发互斥守卫：保证在任务成功、失败或异常 Panic 栈展开时均能安全释放锁
pub struct RefreshLockGuard;

impl Drop for RefreshLockGuard {
    fn drop(&mut self) {
        IS_REFRESHING.store(false, Ordering::SeqCst);
    }
}

/// 尝试获取刷新任务并发锁；若当前已有刷新任务在执行中则返回 None
pub fn try_acquire_refresh_lock() -> Option<RefreshLockGuard> {
    if IS_REFRESHING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        Some(RefreshLockGuard)
    } else {
        None
    }
}

fn should_scan_expired_resets(
    auto_refresh_enabled: bool,
    silent_mode: bool,
    refresh_interval_mins: i32,
    currently_refreshing: bool,
    last_scan_ts: i64,
    now_ts: i64,
) -> bool {
    auto_refresh_enabled
        && !silent_mode
        && refresh_interval_mins > 0
        && !currently_refreshing
        && now_ts.saturating_sub(last_scan_ts) >= EXPIRED_RESET_SCAN_INTERVAL_SECS
}

/// 判断单个账号是否存在“有消耗且已跨过重置时间点”的配额桶/模型（纯函数，不发网络请求）。
///
/// 要求：
/// 1. 账号非停用/封禁/代理禁用/验证锁/403 受限；
/// 2. 目标桶剩余比例 `< 100%`（忽略满额闲置号的浮动重置时间，避免无意义请求）；
/// 3. 上次观测时重置时间仍在未来（`observed_ts < reset_ts`），且当前时间已越过
///    `reset_ts + EXPIRED_RESET_GRACE_SECS`。
pub(crate) fn account_has_expired_depleted_reset(
    account: &crate::models::Account,
    now_ts: i64,
) -> bool {
    if account.disabled
        || account.banned
        || account.proxy_disabled
        || account.is_validation_block_active(now_ts)
    {
        return false;
    }
    let Some(quota) = account.quota.as_ref() else {
        return false;
    };
    if quota.is_forbidden {
        return false;
    }

    let last_updated = quota.last_updated;
    let mut saw_group_bucket = false;
    if let Some(groups) = quota.quota_groups.as_deref() {
        for group in groups {
            for bucket in &group.buckets {
                saw_group_bucket = true;
                if bucket.remaining_fraction >= 0.999 {
                    continue;
                }
                let observed_ts = bucket
                    .observed_at
                    .map(|ms| ms / 1000)
                    .unwrap_or(last_updated);
                if let Some(reset_ts) = parse_reset_timestamp(&bucket.reset_time) {
                    if observed_ts < reset_ts
                        && now_ts >= reset_ts.saturating_add(EXPIRED_RESET_GRACE_SECS)
                    {
                        return true;
                    }
                }
            }
        }
    }
    if saw_group_bucket {
        return false;
    }
    for model in &quota.models {
        if model.percentage >= 100 {
            continue;
        }
        if let Some(reset_ts) = parse_reset_timestamp(&model.reset_time) {
            if last_updated < reset_ts
                && now_ts >= reset_ts.saturating_add(EXPIRED_RESET_GRACE_SECS)
            {
                return true;
            }
        }
    }
    false
}

/// 筛选出所有需要到点定向刷新的账号 ID（叠加单账号重试冷却防抖）。
pub(crate) fn collect_expired_reset_account_ids(
    accounts: &[crate::models::Account],
    now_ts: i64,
    recent_attempts: &HashMap<String, ExpiredResetAttempt>,
) -> Vec<String> {
    accounts
        .iter()
        .filter(|acc| {
            let in_cooldown = recent_attempts.get(&acc.id).is_some_and(|attempt| {
                now_ts.saturating_sub(attempt.last_ts) < attempt.cooldown_secs()
            });
            !in_cooldown && account_has_expired_depleted_reset(acc, now_ts)
        })
        .map(|acc| acc.id.clone())
        .collect()
}

fn snapshot_expired_reset_attempts() -> HashMap<String, ExpiredResetAttempt> {
    EXPIRED_RESET_ATTEMPTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn record_expired_reset_attempts(ids: &[String], now_ts: i64) {
    let mut map = EXPIRED_RESET_ATTEMPTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for id in ids {
        let streak = map
            .get(id)
            .map(|attempt| attempt.streak.saturating_add(1))
            .unwrap_or(1);
        map.insert(id.clone(), ExpiredResetAttempt::new(now_ts, streak));
    }
    let prune_cutoff =
        now_ts.saturating_sub(EXPIRED_RESET_MAX_RETRY_COOLDOWN_SECS.saturating_mul(2));
    map.retain(|_, attempt| attempt.last_ts >= prune_cutoff);
}

fn clear_expired_reset_attempts() {
    EXPIRED_RESET_ATTEMPTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// 启动后台自动配额刷新调度协程
pub fn start_auto_refresh(
    app_handle: Option<tauri::AppHandle>,
    proxy_state: crate::commands::proxy::ProxyServiceState,
) {
    if AUTO_REFRESH_STARTED.swap(true, Ordering::SeqCst) {
        logger::log_info("[AutoRefresh] Background auto-refresh worker is already running");
        return;
    }

    tauri::async_runtime::spawn(async move {
        logger::log_info(
            "[AutoRefresh] Background auto-refresh scheduler started. Initializing timer...",
        );

        // 初始等待，避开启动阶段的瞬态并发
        tokio::time::sleep(INITIAL_STARTUP_DELAY).await;

        // 如果启动时未设置时间戳，初始化为当前时间戳（等待满一个周期再触发首次定时刷新）
        if get_last_refresh_timestamp() == 0 {
            record_refresh_timestamp(chrono::Utc::now().timestamp());
        }

        let mut interval = tokio::time::interval(Duration::from_secs(POLL_INTERVAL_SECS));
        // 系统从睡眠/休眠中恢复时跳过补发堆积 ticks，防止瞬间突发磁盘读与 CPU 颠簸
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut cached_config: Option<crate::models::AppConfig> = None;
        let mut consecutive_config_errors = 0u32;
        let mut last_expired_reset_scan = 0i64;

        loop {
            interval.tick().await;

            let app_config = match config::load_app_config() {
                Ok(cfg) => {
                    consecutive_config_errors = 0;
                    cached_config = Some(cfg.clone());
                    cfg
                }
                Err(e) => {
                    consecutive_config_errors = consecutive_config_errors.saturating_add(1);
                    if consecutive_config_errors == 1
                        || consecutive_config_errors.is_multiple_of(60)
                    {
                        logger::log_warn(&format!(
                            "[AutoRefresh] Failed to load config in scheduler tick (streak: {}): {}",
                            consecutive_config_errors, e
                        ));
                    }
                    match cached_config.as_ref() {
                        Some(cached) => cached.clone(),
                        None => continue,
                    }
                }
            };

            let now = chrono::Utc::now().timestamp();
            let last_full = get_last_refresh_timestamp();
            let last_active = get_last_active_refresh_timestamp();

            // 检测系统时钟回拨（如休眠唤醒、NTP对时修正），重置权威锚点避免调度死锁
            if last_full > now || last_active > now || last_expired_reset_scan > now {
                logger::log_warn(
                    "[AutoRefresh] System clock moved backward; resetting refresh anchor to current time",
                );
                record_refresh_timestamp(now);
                clear_expired_reset_attempts();
                last_expired_reset_scan = 0;
            }

            let effective_silent = config::is_silent_mode_effective(&app_config);
            let action = resolve_auto_refresh_action(
                !effective_silent && app_config.auto_refresh,
                app_config.refresh_interval,
                app_config.idle_refresh_interval,
                now,
                last_full,
                last_active,
                is_refreshing(),
            );

            match action {
                AutoRefreshAction::None => {
                    // 定向到点补刷 (Ref #4356)：当自动刷新开启且非静默模式时，检测本地缓存中
                    // 有消耗且刚刚跨过 reset_time 的账号，仅对该单个/少量到期账号触发定向刷新，
                    // 避免倒计时归零后卡在 0h 0m / 0% 干等下一轮全量周期。
                    if should_scan_expired_resets(
                        app_config.auto_refresh,
                        effective_silent,
                        app_config.refresh_interval,
                        is_refreshing(),
                        last_expired_reset_scan,
                        now,
                    ) {
                        last_expired_reset_scan = now;
                        if let Ok(accounts) =
                            crate::modules::account::list_accounts_for_reset_expiry()
                        {
                            let attempts = snapshot_expired_reset_attempts();
                            let expired_ids =
                                collect_expired_reset_account_ids(&accounts, now, &attempts);
                            if !expired_ids.is_empty() {
                                if let Some(guard) = try_acquire_refresh_lock() {
                                    record_expired_reset_attempts(&expired_ids, now);
                                    logger::log_info(&format!(
                                        "[AutoRefresh] ⏰ Detected {} account(s) past quota reset deadline; triggering targeted refresh...",
                                        expired_ids.len()
                                    ));
                                    let state_clone = proxy_state.clone();
                                    let handle_clone = app_handle.clone();
                                    tokio::spawn(async move {
                                        let _task_guard = guard;
                                        match crate::commands::refresh_accounts_quotas_targeted_internal(
                                            &state_clone,
                                            handle_clone,
                                            &expired_ids,
                                        )
                                        .await
                                        {
                                            Ok(stats) => {
                                                logger::log_info(&format!(
                                                    "[AutoRefresh] ✅ Targeted reset-expiry refresh completed: {}/{} success, {} failed",
                                                    stats.success, stats.total, stats.failed
                                                ));
                                            }
                                            Err(e) => {
                                                logger::log_warn(&format!(
                                                    "[AutoRefresh] ❌ Targeted reset-expiry refresh failed: {}",
                                                    e
                                                ));
                                            }
                                        }
                                    });
                                }
                            }
                        }
                    }
                }
                AutoRefreshAction::Full => {
                    if let Some(guard) = try_acquire_refresh_lock() {
                        let effective_mins = app_config
                            .idle_refresh_interval
                            .filter(|&m| m > 0)
                            .unwrap_or(app_config.refresh_interval);
                        logger::log_info(&format!(
                            "[AutoRefresh] ⏰ Full refresh interval elapsed ({} mins). Auto-refreshing all account quotas in background...",
                            effective_mins
                        ));

                        let state_clone = proxy_state.clone();
                        let handle_clone = app_handle.clone();

                        tokio::spawn(async move {
                            let _task_guard = guard;
                            match crate::commands::refresh_all_quotas_background_internal(
                                &state_clone,
                                handle_clone,
                            )
                            .await
                            {
                                Ok(stats) => {
                                    logger::log_info(&format!(
                                        "[AutoRefresh] ✅ Background full auto-refresh completed: {}/{} success, {} failed",
                                        stats.success, stats.total, stats.failed
                                    ));
                                    record_refresh_timestamp(chrono::Utc::now().timestamp());
                                }
                                Err(e) => {
                                    logger::log_warn(&format!(
                                        "[AutoRefresh] ❌ Background full auto-refresh failed: {}. Will retry in 60s.",
                                        e
                                    ));
                                    let interval_secs =
                                        (effective_mins.max(1) as i64).saturating_mul(60);
                                    let now_ts = chrono::Utc::now().timestamp();
                                    let retry_anchor =
                                        now_ts.saturating_sub(interval_secs).saturating_add(60);
                                    record_refresh_timestamp(retry_anchor);
                                }
                            }
                        });
                    }
                }
                AutoRefreshAction::ActiveOnly => {
                    if let Some(guard) = try_acquire_refresh_lock() {
                        let refresh_interval_mins = app_config.refresh_interval;
                        let active_window_secs =
                            (refresh_interval_mins.max(1) as i64).saturating_mul(60);
                        logger::log_info(&format!(
                            "[AutoRefresh] ⏰ Active refresh interval elapsed ({} mins). Auto-refreshing active account quotas in background...",
                            refresh_interval_mins
                        ));

                        let state_clone = proxy_state.clone();
                        let handle_clone = app_handle.clone();

                        tokio::spawn(async move {
                            let _task_guard = guard;
                            match crate::commands::refresh_active_quotas_internal(
                                &state_clone,
                                handle_clone,
                                active_window_secs,
                            )
                            .await
                            {
                                Ok(stats) => {
                                    logger::log_info(&format!(
                                        "[AutoRefresh] ✅ Background active auto-refresh completed: {}/{} success, {} failed",
                                        stats.success, stats.total, stats.failed
                                    ));
                                    record_active_refresh_timestamp(chrono::Utc::now().timestamp());
                                }
                                Err(e) => {
                                    logger::log_warn(&format!(
                                        "[AutoRefresh] ❌ Background active auto-refresh failed: {}. Will retry in 60s.",
                                        e
                                    ));
                                    let now_ts = chrono::Utc::now().timestamp();
                                    let retry_anchor = now_ts
                                        .saturating_sub(active_window_secs)
                                        .saturating_add(60);
                                    record_active_refresh_timestamp(retry_anchor);
                                }
                            }
                        });
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_trigger_auto_refresh_disabled() {
        let now = 10000;
        let last = 9000; // 1000s ago
        assert!(!should_trigger_auto_refresh(false, 15, now, last, false));
    }

    #[test]
    fn test_should_trigger_auto_refresh_invalid_interval() {
        let now = 10000;
        let last = 9000;
        assert!(!should_trigger_auto_refresh(true, 0, now, last, false));
        assert!(!should_trigger_auto_refresh(true, -5, now, last, false));
    }

    #[test]
    fn test_should_trigger_auto_refresh_currently_refreshing() {
        let now = 10000;
        let last = 1000; // 9000s ago (> 15 mins)
        assert!(!should_trigger_auto_refresh(true, 15, now, last, true));
    }

    #[test]
    fn test_should_trigger_auto_refresh_interval_not_elapsed() {
        let now = 10000;
        let last = 10000 - 14 * 60; // 14 mins ago (< 15 mins)
        assert!(!should_trigger_auto_refresh(true, 15, now, last, false));
    }

    #[test]
    fn test_should_trigger_auto_refresh_interval_elapsed() {
        let now = 10000;
        let last = 10000 - 15 * 60; // Exactly 15 mins ago
        assert!(should_trigger_auto_refresh(true, 15, now, last, false));

        let last_older = 10000 - 20 * 60; // 20 mins ago
        assert!(should_trigger_auto_refresh(
            true, 15, now, last_older, false
        ));
    }

    #[test]
    fn test_record_and_get_refresh_timestamp() {
        let ts = 1731670000;
        record_refresh_timestamp(ts);
        assert_eq!(get_last_refresh_timestamp(), ts);
        assert_eq!(get_last_active_refresh_timestamp(), ts);
    }

    #[test]
    fn test_resolve_auto_refresh_action_split_intervals() {
        let now = 100_000;
        // None => 兼容旧逻辑，满主间隔触发全量刷新
        assert_eq!(
            resolve_auto_refresh_action(true, 5, None, now, now - 300, now - 300, false),
            AutoRefreshAction::Full
        );
        // Some(0) => 仅刷新活跃账号，永不触发全量
        assert_eq!(
            resolve_auto_refresh_action(true, 5, Some(0), now, now - 7200, now - 300, false),
            AutoRefreshAction::ActiveOnly
        );
        assert_eq!(
            resolve_auto_refresh_action(true, 5, Some(0), now, now - 7200, now - 200, false),
            AutoRefreshAction::None
        );
        // Some(30) => 未满 30 分钟但满 5 分钟 => ActiveOnly
        assert_eq!(
            resolve_auto_refresh_action(true, 5, Some(30), now, now - 600, now - 300, false),
            AutoRefreshAction::ActiveOnly
        );
        // Some(30) => 满 30 分钟 => Full（覆盖活跃+闲置）
        assert_eq!(
            resolve_auto_refresh_action(true, 5, Some(30), now, now - 1800, now - 100, false),
            AutoRefreshAction::Full
        );
    }

    #[test]
    fn test_should_trigger_auto_refresh_disabled_with_elapsed_time() {
        let now = 10000;
        let last = 10000 - 3600; // 1 hour ago (> 15 mins)
        assert!(!should_trigger_auto_refresh(false, 15, now, last, false));
    }

    #[test]
    fn test_should_trigger_auto_refresh_boundary_condition() {
        let now = 10000;
        let interval_mins = 15;
        let interval_secs = 15 * 60; // 900s

        // Exact boundary - 1 sec (899s elapsed): must NOT trigger
        let last_899 = now - (interval_secs - 1);
        assert!(!should_trigger_auto_refresh(
            true,
            interval_mins,
            now,
            last_899,
            false
        ));

        // Exact boundary (900s elapsed): must trigger
        let last_900 = now - interval_secs;
        assert!(should_trigger_auto_refresh(
            true,
            interval_mins,
            now,
            last_900,
            false
        ));

        // Exact boundary + 1 sec (901s elapsed): must trigger
        let last_901 = now - (interval_secs + 1);
        assert!(should_trigger_auto_refresh(
            true,
            interval_mins,
            now,
            last_901,
            false
        ));
    }

    #[test]
    fn test_should_trigger_auto_refresh_minimum_valid_interval() {
        let now = 5000;
        let interval_mins = 1; // 60s
        assert!(!should_trigger_auto_refresh(
            true,
            interval_mins,
            now,
            now - 59,
            false
        ));
        assert!(should_trigger_auto_refresh(
            true,
            interval_mins,
            now,
            now - 60,
            false
        ));
        assert!(should_trigger_auto_refresh(
            true,
            interval_mins,
            now,
            now - 61,
            false
        ));
    }

    #[test]
    fn test_should_trigger_auto_refresh_clock_skew_backward() {
        let now = 10000;
        // Minor clock skew: last refresh is slightly in the future
        let last_future = 10005;
        assert!(!should_trigger_auto_refresh(
            true,
            15,
            now,
            last_future,
            false
        ));

        // Major clock skew: last refresh is far in the future
        let last_far_future = 13600;
        assert!(!should_trigger_auto_refresh(
            true,
            15,
            now,
            last_far_future,
            false
        ));

        // Negative now_ts relative to last_refresh
        assert!(!should_trigger_auto_refresh(true, 15, -1000, 1000, false));
    }

    #[test]
    fn test_should_trigger_auto_refresh_overflow_and_extremes() {
        // Extreme negative interval: i32::MIN must not panic and must return false
        assert!(!should_trigger_auto_refresh(
            true,
            i32::MIN,
            10000,
            9000,
            false
        ));

        // Extremely large interval: i32::MAX mins
        // (i32::MAX as i64) * 60 = 128_849_018_820 seconds
        let large_interval = i32::MAX;
        let now = 200_000_000_000_i64;
        let last_recent = now - 1000;
        assert!(!should_trigger_auto_refresh(
            true,
            large_interval,
            now,
            last_recent,
            false
        ));

        let last_ancient = 0_i64;
        assert!(should_trigger_auto_refresh(
            true,
            large_interval,
            now,
            last_ancient,
            false
        ));

        // Arithmetic saturation bounds
        assert!(should_trigger_auto_refresh(true, 15, i64::MAX, 0, false));
        assert!(!should_trigger_auto_refresh(true, 15, i64::MIN, 0, false));
    }

    #[test]
    fn test_is_refreshing_concurrency_cas_invariant() {
        // Ensure starting from clean state
        IS_REFRESHING.store(false, Ordering::SeqCst);
        assert!(!is_refreshing());

        // First lock acquisition must succeed
        let guard_first = try_acquire_refresh_lock();
        assert!(guard_first.is_some(), "First acquisition must succeed");
        assert!(is_refreshing(), "is_refreshing() must reflect active state");

        // Second competing acquisition while active must fail
        let guard_second = try_acquire_refresh_lock();
        assert!(
            guard_second.is_none(),
            "Second acquisition must fail while task is in flight"
        );

        // Drop first guard to release lock
        drop(guard_first);
        assert!(
            !is_refreshing(),
            "is_refreshing() must return to false after guard is dropped"
        );

        // Now acquisition can succeed again
        let guard_third = try_acquire_refresh_lock();
        assert!(
            guard_third.is_some(),
            "Lock can be acquired again after drop"
        );
    }

    #[test]
    fn test_timestamp_synchronization_with_trigger_decision() {
        let base_time = 1731670000_i64;
        record_refresh_timestamp(base_time);
        assert_eq!(get_last_refresh_timestamp(), base_time);

        let recorded = get_last_refresh_timestamp();
        let interval_mins = 15;
        let interval_secs = 15 * 60;

        // Sub-interval: not ready
        assert!(!should_trigger_auto_refresh(
            true,
            interval_mins,
            recorded + interval_secs - 1,
            recorded,
            false
        ));

        // Exact interval: ready
        assert!(should_trigger_auto_refresh(
            true,
            interval_mins,
            recorded + interval_secs,
            recorded,
            false
        ));

        // Advance timestamp to simulate completed cycle
        let next_refresh_time = recorded + interval_secs;
        record_refresh_timestamp(next_refresh_time);
        assert_eq!(get_last_refresh_timestamp(), next_refresh_time);

        // Same point in time is now not ready
        assert!(!should_trigger_auto_refresh(
            true,
            interval_mins,
            next_refresh_time,
            get_last_refresh_timestamp(),
            false
        ));
    }

    #[test]
    fn test_collect_expired_reset_account_ids_targets_only_depleted_past_reset_accounts() {
        use crate::models::quota::{ModelQuota, QuotaBucket, QuotaData, QuotaGroup};
        use crate::models::{Account, TokenData};

        let make_account = |id: &str, rem: f64, reset: &str, observed_ts: i64| -> Account {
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
            let mut q = QuotaData::new();
            q.last_updated = observed_ts;
            q.quota_groups = Some(vec![QuotaGroup {
                display_name: "Gemini Models".into(),
                description: None,
                buckets: vec![QuotaBucket {
                    bucket_id: "gemini-5h".into(),
                    window: "5h".into(),
                    remaining_fraction: rem,
                    reset_time: reset.into(),
                    observed_at: Some(observed_ts * 1000),
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            }]);
            acc.quota = Some(q);
            acc
        };

        let reset_ts = chrono::DateTime::parse_from_rfc3339("2026-12-24T19:45:20Z")
            .unwrap()
            .timestamp();
        let observed_before = reset_ts - 3600;

        // 1. Depleted bucket that just crossed reset + grace -> MUST trigger
        let expired_depleted =
            make_account("expired", 0.0, "2026-12-24T19:45:20Z", observed_before);
        // 2. Full (100%) idle bucket whose floating reset passed -> MUST skip
        let expired_full = make_account("full-idle", 1.0, "2026-12-24T19:45:20Z", observed_before);
        // 3. Depleted bucket already refreshed AFTER reset_ts -> MUST skip
        let already_refreshed =
            make_account("refreshed", 0.2, "2026-12-24T19:45:20Z", reset_ts + 10);
        // 4. Disabled account -> MUST skip
        let mut disabled = make_account("disabled", 0.0, "2026-12-24T19:45:20Z", observed_before);
        disabled.disabled = true;
        // 5. Fallback account without quota_groups (models only) -> MUST trigger
        let mut models_only = make_account("models-only", 0.0, "", observed_before);
        models_only.quota.as_mut().unwrap().quota_groups = None;
        models_only.quota.as_mut().unwrap().models.push(ModelQuota {
            name: "gemini-3.8-flash".into(),
            percentage: 40,
            reset_time: "2026-12-24T19:45:20Z".into(),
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

        let accounts = vec![
            expired_depleted,
            expired_full,
            already_refreshed,
            disabled,
            models_only,
        ];
        let empty = HashMap::new();

        // Within grace window (< 5s past reset): not yet due
        assert!(collect_expired_reset_account_ids(&accounts, reset_ts + 4, &empty).is_empty());

        // Past grace window: picks only expired + models-only
        let picked = collect_expired_reset_account_ids(&accounts, reset_ts + 5, &empty);
        assert_eq!(
            picked,
            vec!["expired".to_string(), "models-only".to_string()]
        );

        // Per-account cooldown blocks tight re-polling until cooldown expires
        let attempts = HashMap::from([(
            "expired".to_string(),
            ExpiredResetAttempt::new(reset_ts + 5, 1),
        )]);
        let during_cd = collect_expired_reset_account_ids(&accounts, reset_ts + 60, &attempts);
        assert_eq!(during_cd, vec!["models-only".to_string()]);

        let after_cd = collect_expired_reset_account_ids(
            &accounts,
            reset_ts + 5 + EXPIRED_RESET_RETRY_COOLDOWN_SECS,
            &attempts,
        );
        assert_eq!(
            after_cd,
            vec!["expired".to_string(), "models-only".to_string()]
        );

        // Repeated attempts with the same stale reset grow the cooldown exponentially and cap it
        let high_streak = HashMap::from([(
            "expired".to_string(),
            ExpiredResetAttempt::new(reset_ts + 5, 6),
        )]);
        assert_eq!(
            collect_expired_reset_account_ids(
                &accounts,
                reset_ts + 5 + EXPIRED_RESET_RETRY_COOLDOWN_SECS * 4,
                &high_streak,
            ),
            vec!["models-only".to_string()]
        );
        assert_eq!(
            collect_expired_reset_account_ids(
                &accounts,
                reset_ts + 5 + EXPIRED_RESET_MAX_RETRY_COOLDOWN_SECS,
                &high_streak,
            ),
            vec!["expired".to_string(), "models-only".to_string()]
        );
    }

    #[test]
    fn test_should_scan_expired_resets_gate_semantics() {
        let now = 10_000_i64;
        assert!(should_scan_expired_resets(
            true,
            false,
            15,
            false,
            0,
            EXPIRED_RESET_SCAN_INTERVAL_SECS
        ));
        assert!(!should_scan_expired_resets(false, false, 15, false, 0, now));
        assert!(!should_scan_expired_resets(true, true, 15, false, 0, now));
        assert!(!should_scan_expired_resets(true, false, 0, false, 0, now));
        assert!(!should_scan_expired_resets(true, false, 15, true, 0, now));
        assert!(!should_scan_expired_resets(
            true,
            false,
            15,
            false,
            now - (EXPIRED_RESET_SCAN_INTERVAL_SECS - 1),
            now
        ));
        assert!(!should_scan_expired_resets(
            true,
            false,
            15,
            false,
            now + 5,
            now
        ));
    }

    #[test]
    fn test_expired_reset_attempts_record_prune_and_clear() {
        clear_expired_reset_attempts();
        let base = 1_000_000_i64;
        record_expired_reset_attempts(&["a".into(), "b".into()], base);
        let snapshot = snapshot_expired_reset_attempts();
        assert_eq!(snapshot.get("a"), Some(&ExpiredResetAttempt::new(base, 1)));
        assert_eq!(snapshot.get("b"), Some(&ExpiredResetAttempt::new(base, 1)));

        record_expired_reset_attempts(&["a".into()], base + 200);
        let snapshot = snapshot_expired_reset_attempts();
        assert_eq!(
            snapshot.get("a"),
            Some(&ExpiredResetAttempt::new(base + 200, 2))
        );

        let next = base + EXPIRED_RESET_MAX_RETRY_COOLDOWN_SECS * 2 + 500;
        record_expired_reset_attempts(&["c".into()], next);
        let snapshot = snapshot_expired_reset_attempts();
        assert!(!snapshot.contains_key("a"));
        assert!(!snapshot.contains_key("b"));
        assert_eq!(snapshot.get("c"), Some(&ExpiredResetAttempt::new(next, 1)));

        clear_expired_reset_attempts();
        assert!(snapshot_expired_reset_attempts().is_empty());
    }

    #[test]
    fn test_collect_expired_reset_account_ids_falls_back_when_groups_have_no_buckets() {
        use crate::models::quota::{ModelQuota, QuotaData, QuotaGroup};
        use crate::models::{Account, TokenData};

        let token = TokenData::new(
            "at".into(),
            "rt".into(),
            3600,
            Some("empty-groups@example.com".into()),
            Some("pid".into()),
            None,
            false,
            None,
        );
        let mut account = Account::new(
            "empty-groups".into(),
            "empty-groups@example.com".into(),
            token,
        );
        let reset_ts = chrono::DateTime::parse_from_rfc3339("2026-12-24T19:45:20Z")
            .unwrap()
            .timestamp();
        let mut quota = QuotaData::new();
        quota.last_updated = reset_ts - 3600;
        quota.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".into(),
            description: None,
            buckets: Vec::new(),
        }]);
        quota.models.push(ModelQuota {
            name: "gemini-3.8-flash".into(),
            percentage: 40,
            reset_time: "2026-12-24T19:45:20Z".into(),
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
        account.quota = Some(quota);

        let empty = HashMap::new();
        let picked = collect_expired_reset_account_ids(&[account], reset_ts + 5, &empty);
        assert_eq!(picked, vec!["empty-groups".to_string()]);
    }
}
