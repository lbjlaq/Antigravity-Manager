use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::proxy::config::TextSchedulerConfig;

const RPM_WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct AccountTextMetrics {
    pub inflight: usize,
    pub peak_inflight: usize,
    pub rpm_in_window: usize,
    pub model_rpm_in_window: HashMap<String, usize>,
}

#[derive(Default)]
struct AccountWindowState {
    in_use: usize,
    peak_in_use: usize,
    recent_requests: VecDeque<Instant>,
    model_requests: HashMap<String, VecDeque<Instant>>,
}

#[derive(Default)]
struct TextSchedulerState {
    accounts: HashMap<String, AccountWindowState>,
}

/// 文本请求账号级并发与 RPM 调度器（进程级单例，支持热更新）
pub struct TextScheduler {
    config: RwLock<TextSchedulerConfig>,
    state: Mutex<TextSchedulerState>,
    change_tx: watch::Sender<u64>,
}

/// 文本请求并发与 RPM 许可 RAII Guard：
/// - `in_use` 在 Drop 时原子释放并唤醒等待者；
/// - `dispatched` 为 false 时（尚未发往上游即被取消），Drop 会同步回滚本次预占的 RPM 时间戳；
/// - `mark_dispatched()` 调用后，即使客户端中途断开 SSE，RPM 窗口仍保留 60s。
pub struct TextPermit {
    account_id: String,
    model_key: String,
    reserved_at: Option<Instant>,
    dispatched: bool,
    scheduler: Arc<TextScheduler>,
}

impl TextPermit {
    /// 标记请求已实际发往上游，之后即便 SSE 断流也不回滚 RPM 计数
    pub fn mark_dispatched(&mut self) {
        self.dispatched = true;
    }

    pub fn account_id(&self) -> &str {
        &self.account_id
    }
}

impl Drop for TextPermit {
    fn drop(&mut self) {
        let mut state = self
            .scheduler
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(account) = state.accounts.get_mut(&self.account_id) {
            account.in_use = account.in_use.saturating_sub(1);
            if !self.dispatched {
                if let Some(ts) = self.reserved_at {
                    remove_one_timestamp(&mut account.recent_requests, ts);
                    if let Some(q) = account.model_requests.get_mut(&self.model_key) {
                        remove_one_timestamp(q, ts);
                    }
                }
            }
        }
        drop(state);
        self.scheduler.notify_change();
    }
}

fn remove_one_timestamp(queue: &mut VecDeque<Instant>, target: Instant) {
    if let Some(pos) = queue.iter().rposition(|&t| t == target) {
        queue.remove(pos);
    }
}

fn prune_expired(queue: &mut VecDeque<Instant>, cutoff: Instant) {
    while let Some(&front) = queue.front() {
        if front <= cutoff {
            queue.pop_front();
        } else {
            break;
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SaturationInfo {
    /// 若因 RPM 满载受限，返回最早可释放一个槽位的时间点；若仅因并发满载，则为 None
    pub next_ready_at: Option<Instant>,
}

impl TextScheduler {
    pub fn new(config: TextSchedulerConfig) -> Arc<Self> {
        let (change_tx, _change_rx) = watch::channel(0);
        Arc::new(Self {
            config: RwLock::new(config.resolve_effective()),
            state: Mutex::new(TextSchedulerState::default()),
            change_tx,
        })
    }

    pub fn config(&self) -> TextSchedulerConfig {
        *self
            .config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn update_config(&self, config: TextSchedulerConfig) {
        let effective = config.resolve_effective();
        {
            let mut slot = self
                .config
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = effective;
        }
        self.notify_change();
    }

    pub fn is_active(&self) -> bool {
        self.config().is_active()
    }

    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.change_tx.subscribe()
    }

    fn notify_change(&self) {
        self.change_tx.send_modify(|gen| {
            *gen = gen.wrapping_add(1);
        });
    }

    /// 尝试为指定账号与归一化模型获取文本调度许可（无阻塞）
    pub fn try_acquire(
        self: &Arc<Self>,
        account_id: &str,
        normalized_model: &str,
    ) -> Result<TextPermit, SaturationInfo> {
        let cfg = self.config();
        let now = Instant::now();
        let cutoff = now.checked_sub(RPM_WINDOW).unwrap_or(now);

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let account = state.accounts.entry(account_id.to_string()).or_default();

        prune_expired(&mut account.recent_requests, cutoff);
        if let Some(mq) = account.model_requests.get_mut(normalized_model) {
            prune_expired(mq, cutoff);
        }

        if cfg.per_account_concurrency > 0 && account.in_use >= cfg.per_account_concurrency {
            return Err(SaturationInfo {
                next_ready_at: None,
            });
        }

        let mut earliest_rpm_ready: Option<Instant> = None;
        if cfg.per_account_rpm > 0 && account.recent_requests.len() >= cfg.per_account_rpm {
            if let Some(&front) = account.recent_requests.front() {
                earliest_rpm_ready = Some(front + RPM_WINDOW);
            }
        }
        if cfg.per_account_model_rpm > 0 {
            if let Some(mq) = account.model_requests.get(normalized_model) {
                if mq.len() >= cfg.per_account_model_rpm {
                    if let Some(&front) = mq.front() {
                        let ready = front + RPM_WINDOW;
                        earliest_rpm_ready = Some(match earliest_rpm_ready {
                            Some(prev) => prev.max(ready),
                            None => ready,
                        });
                    }
                }
            }
        }

        if earliest_rpm_ready.is_some() {
            return Err(SaturationInfo {
                next_ready_at: earliest_rpm_ready,
            });
        }

        account.in_use += 1;
        if account.in_use > account.peak_in_use {
            account.peak_in_use = account.in_use;
        }

        let track_rpm = cfg.per_account_rpm > 0 || cfg.per_account_model_rpm > 0;
        let reserved_at = if track_rpm {
            account.recent_requests.push_back(now);
            if cfg.per_account_model_rpm > 0 {
                account
                    .model_requests
                    .entry(normalized_model.to_string())
                    .or_default()
                    .push_back(now);
            }
            Some(now)
        } else {
            None
        };

        Ok(TextPermit {
            account_id: account_id.to_string(),
            model_key: normalized_model.to_string(),
            reserved_at,
            dispatched: false,
            scheduler: Arc::clone(self),
        })
    }

    /// 同账号重试（`RetrySameAccount`）时复用已有并发槽位，但重新校验并消耗 RPM 配额
    pub async fn acquire_retry_rpm_ticket(
        self: &Arc<Self>,
        account_id: &str,
        normalized_model: &str,
        wait_budget: Duration,
    ) -> Result<(), u64> {
        let cfg = self.config();
        if cfg.per_account_rpm == 0 && cfg.per_account_model_rpm == 0 {
            return Ok(());
        }

        let max_wait = Duration::from_secs(cfg.saturation_wait_seconds).min(wait_budget);
        let deadline = Instant::now() + max_wait;
        let mut changes = self.subscribe_changes();

        loop {
            changes.borrow_and_update();
            let now = Instant::now();
            let cutoff = now.checked_sub(RPM_WINDOW).unwrap_or(now);

            let mut ready_at: Option<Instant> = None;
            {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let account = state.accounts.entry(account_id.to_string()).or_default();
                prune_expired(&mut account.recent_requests, cutoff);
                if let Some(mq) = account.model_requests.get_mut(normalized_model) {
                    prune_expired(mq, cutoff);
                }

                if cfg.per_account_rpm > 0 && account.recent_requests.len() >= cfg.per_account_rpm {
                    ready_at = account.recent_requests.front().map(|&f| f + RPM_WINDOW);
                }
                if cfg.per_account_model_rpm > 0 {
                    if let Some(mq) = account.model_requests.get(normalized_model) {
                        if mq.len() >= cfg.per_account_model_rpm {
                            if let Some(&f) = mq.front() {
                                let r = f + RPM_WINDOW;
                                ready_at = Some(match ready_at {
                                    Some(prev) => prev.max(r),
                                    None => r,
                                });
                            }
                        }
                    }
                }

                if ready_at.is_none() {
                    account.recent_requests.push_back(now);
                    if cfg.per_account_model_rpm > 0 {
                        account
                            .model_requests
                            .entry(normalized_model.to_string())
                            .or_default()
                            .push_back(now);
                    }
                    return Ok(());
                }
            }

            let now = Instant::now();
            if now >= deadline {
                let retry_after = ready_at
                    .map(|r| r.saturating_duration_since(now).as_secs().max(1))
                    .unwrap_or(1);
                return Err(retry_after);
            }

            let sleep_until = ready_at.map(|r| r.min(deadline)).unwrap_or(deadline);
            tokio::select! {
                _ = tokio::time::sleep_until(sleep_until) => {}
                _ = changes.changed() => {}
            }
        }
    }

    /// 获取各账号当前文本调度指标快照
    pub fn snapshot(&self) -> HashMap<String, AccountTextMetrics> {
        let now = Instant::now();
        let cutoff = now.checked_sub(RPM_WINDOW).unwrap_or(now);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut out = HashMap::with_capacity(state.accounts.len());
        for (id, acc) in state.accounts.iter_mut() {
            prune_expired(&mut acc.recent_requests, cutoff);
            let mut model_rpm = HashMap::new();
            for (m, q) in acc.model_requests.iter_mut() {
                prune_expired(q, cutoff);
                if !q.is_empty() {
                    model_rpm.insert(m.clone(), q.len());
                }
            }
            out.insert(
                id.clone(),
                AccountTextMetrics {
                    inflight: acc.in_use,
                    peak_inflight: acc.peak_in_use,
                    rpm_in_window: acc.recent_requests.len(),
                    model_rpm_in_window: model_rpm,
                },
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn test_concurrency_limit_and_drop_release() {
        let scheduler = TextScheduler::new(TextSchedulerConfig {
            per_account_concurrency: 1,
            per_account_rpm: 0,
            per_account_model_rpm: 0,
            saturation_wait_seconds: 0,
        });

        let mut p1 = scheduler
            .try_acquire("acc-1", "claude-sonnet-4-6")
            .expect("first acquire should succeed");
        p1.mark_dispatched();
        assert!(scheduler.try_acquire("acc-1", "claude-sonnet-4-6").is_err());

        drop(p1);
        let p2 = scheduler
            .try_acquire("acc-1", "claude-sonnet-4-6")
            .expect("second acquire after drop should succeed");
        drop(p2);
    }

    #[tokio::test(start_paused = true)]
    async fn test_sliding_window_rpm_and_cancel_rollback() {
        let scheduler = TextScheduler::new(TextSchedulerConfig {
            per_account_concurrency: 0,
            per_account_rpm: 2,
            per_account_model_rpm: 0,
            saturation_wait_seconds: 0,
        });

        // 未调用 mark_dispatched 的 permit 在 Drop 时应回滚 RPM 计数
        let p_cancel = scheduler.try_acquire("acc-1", "gemini-2.5-flash").unwrap();
        drop(p_cancel);

        let mut p1 = scheduler.try_acquire("acc-1", "gemini-2.5-flash").unwrap();
        p1.mark_dispatched();
        drop(p1);

        let mut p2 = scheduler.try_acquire("acc-1", "gemini-2.5-flash").unwrap();
        p2.mark_dispatched();
        drop(p2);

        let err = scheduler
            .try_acquire("acc-1", "gemini-2.5-flash")
            .err()
            .expect("3rd request in 60s should be rejected");
        assert!(err.next_ready_at.is_some());

        tokio::time::advance(Duration::from_secs(61)).await;
        assert!(scheduler.try_acquire("acc-1", "gemini-2.5-flash").is_ok());
    }
}
