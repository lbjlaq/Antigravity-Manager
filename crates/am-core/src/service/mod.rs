use crate::auth::OAuthClient;
use crate::config::AppConfig;
use crate::quota::QuotaClient;
use crate::storage::StorageManager;
use crate::strategy::{AccountSelectionFilter, ModelPoolPreference, SwitchStrategy};
use crate::switcher::SwitchEngine;
use crate::types::{Account, TargetHost};
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tracing::{info, warn};

/// 后台智能守护服务 (负责 AT 惰性保鲜、配额轮询与耗尽自动切号)
pub struct CoreDaemonService {
    storage: Arc<StorageManager>,
    oauth: Arc<OAuthClient>,
    quota_client: Arc<QuotaClient>,
    running: Arc<AtomicBool>,
    wakeup: Arc<Notify>,
    on_accounts_changed: Option<Arc<dyn Fn() + Send + Sync>>,
}

struct AccountsChangedGuard<'a> {
    service: &'a CoreDaemonService,
    changed: bool,
}

impl Drop for AccountsChangedGuard<'_> {
    fn drop(&mut self) {
        if self.changed {
            self.service.notify_accounts_changed();
        }
    }
}

impl CoreDaemonService {
    pub fn new() -> Result<Self> {
        let storage = Arc::new(StorageManager::new()?);
        let oauth = Arc::new(OAuthClient::new());
        let quota_client = Arc::new(QuotaClient::new());
        Ok(Self::from_shared(storage, oauth, quota_client))
    }

    /// 复用主管理器已有的存储、OAuth 与配额客户端实例，避免在进程内维护多份重复状态
    pub fn from_shared(
        storage: Arc<StorageManager>,
        oauth: Arc<OAuthClient>,
        quota_client: Arc<QuotaClient>,
    ) -> Self {
        Self {
            storage,
            oauth,
            quota_client,
            running: Arc::new(AtomicBool::new(false)),
            wakeup: Arc::new(Notify::new()),
            on_accounts_changed: None,
        }
    }

    /// 设置后台账号数据变更（配额刷新落盘或自动切号）后的通知回调
    pub fn set_on_accounts_changed(&mut self, callback: Arc<dyn Fn() + Send + Sync>) {
        self.on_accounts_changed = Some(callback);
    }

    fn notify_accounts_changed(&self) {
        if let Some(cb) = &self.on_accounts_changed {
            cb();
        }
    }

    /// 判断配置变更是否影响了 `run_loop` 的睡眠调度或启用状态，避免修改无关偏好时意外重置轮询倒计时
    pub fn config_changes_schedule(before: &AppConfig, after: &AppConfig) -> bool {
        before.quota_polling.enabled != after.quota_polling.enabled
            || before.auto_switch.enabled != after.auto_switch.enabled
            || (after.quota_polling.enabled
                && before.quota_polling.interval_minutes.max(5)
                    != after.quota_polling.interval_minutes.max(5))
    }

    /// 返回配置变更唤醒句柄（保存设置后调用 `notify_one()` 立即重算调度周期，无需 60s 忙等轮询）
    pub fn wakeup_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.wakeup)
    }

    /// 惰性令牌刷新: 只有当 Access Token 距离过期不足 5 分钟 (300秒) 时才发起 Google OAuth 刷新
    pub async fn ensure_valid_token(
        account: &mut Account,
        storage: &StorageManager,
        oauth: &OAuthClient,
    ) -> Result<bool> {
        let now = chrono::Utc::now().timestamp();
        let expiry = account.token.expiry_timestamp.unwrap_or(0);

        // 如果距离过期还有 5 分钟以上且 access_token 不为空，无需刷新
        if !account.token.access_token.trim().is_empty() && (expiry - now) > 300 {
            return Ok(false);
        }

        // 需要刷新 AT
        if account.token.refresh_token.trim().is_empty() {
            anyhow::bail!("Account {} has no refresh_token", account.email);
        }

        info!(
            "Access token expired or expiring soon for {}, refreshing...",
            account.email
        );
        match oauth
            .refresh_access_token_with_client(
                &account.token.refresh_token,
                account.token.oauth_client_key.as_deref(),
            )
            .await
        {
            Ok(new_token) => {
                account.token.access_token = new_token.access_token;
                account.token.expires_in = new_token.expires_in;
                account.token.expiry_timestamp = new_token.expiry_timestamp;
                if new_token.token_type.is_some() {
                    account.token.token_type = new_token.token_type;
                }
                if new_token.id_token.is_some() {
                    account.token.id_token = new_token.id_token;
                }
                if !new_token.refresh_token.trim().is_empty() {
                    account.token.refresh_token = new_token.refresh_token;
                }
                storage.save_account(account)?;
                info!("Successfully refreshed access token for {}", account.email);
                Ok(true)
            }
            Err(e) => {
                warn!(
                    "Failed to refresh access token for {}: {}",
                    account.email, e
                );
                Err(e)
            }
        }
    }

    /// 执行单次健康检查与智能轮转检查 (供定时器或事件触发)
    pub async fn check_and_auto_rotate(&self) -> Result<()> {
        let app_cfg = AppConfig::load();
        let cfg = &app_cfg.auto_switch;
        if !cfg.enabled {
            return Ok(());
        }

        let threshold_pct = cfg.effective_exhaustion_threshold_pct();
        let storage_for_hosts = Arc::clone(&self.storage);
        let active_hosts = tokio::task::spawn_blocking(move || {
            crate::AntigravityManager::resolve_active_hosts_with_storage(&storage_for_hosts)
        })
        .await
        .unwrap_or_else(|_| SwitchEngine::detect_active_hosts());
        let full_accounts = self.storage.list_full_accounts()?;
        let mut notify_guard = AccountsChangedGuard {
            service: self,
            changed: false,
        };

        for target in &cfg.targets {
            let is_running = match target {
                TargetHost::App => active_hosts.app_running,
                TargetHost::Ide => active_hosts.ide_running,
                TargetHost::Plugin => active_hosts.plugin_running,
                _ => true,
            };

            if !is_running {
                continue;
            }

            let current_acc = match target {
                TargetHost::App => active_hosts.app_account.as_ref(),
                TargetHost::Ide => active_hosts.ide_account.as_ref(),
                TargetHost::Plugin => active_hosts.plugin_account.as_ref(),
                TargetHost::Agy => active_hosts.agy_account.as_ref(),
                TargetHost::All => None,
            };

            let Some(current_email) = current_acc else {
                continue;
            };

            // 查找当前使用的账号对象
            let current = full_accounts
                .iter()
                .find(|a| a.email.eq_ignore_ascii_case(current_email));
            let Some(current_account) = current else {
                continue;
            };

            // 检查额度是否低于阈值 (统一 0.0 ~ 100.0 百分制)
            let mut is_exhausted = false;
            if let Some(quota) = &current_account.quota {
                let pool = cfg.pool.to_lowercase();
                let pct = if pool == "claude" {
                    quota.claude_percentage.unwrap_or(0.0)
                } else if pool == "gemini" {
                    quota.gemini_percentage.unwrap_or(0.0)
                } else {
                    quota
                        .gemini_percentage
                        .unwrap_or(0.0)
                        .min(quota.claude_percentage.unwrap_or(0.0))
                };

                if pct <= threshold_pct {
                    is_exhausted = true;
                }
            }

            if is_exhausted {
                info!(
                    "Target {:?} active account {} quota exhausted (<= {:.1}%), selecting replacement...",
                    target, current_email, threshold_pct
                );

                let strategy_type: SwitchStrategy =
                    cfg.strategy.parse().unwrap_or(SwitchStrategy::MaxQuota);
                let pool_type: ModelPoolPreference =
                    cfg.pool.parse().unwrap_or(ModelPoolPreference::Balanced);

                let filter = AccountSelectionFilter {
                    strategy: Some(strategy_type),
                    prefer_pool: Some(pool_type),
                    required_tag: None,
                    healthy_only: true,
                    min_quota_percentage: Some((threshold_pct + 5.0).min(95.0)),
                };

                let manager = crate::AntigravityManager::from_arcs(
                    Arc::clone(&self.storage),
                    Arc::clone(&self.oauth),
                    Arc::clone(&self.quota_client),
                );
                if let Some(mut next_account) = manager
                    .pick_ranked_accounts(filter)?
                    .into_iter()
                    .find(|acc| acc.id != current_account.id)
                {
                    {
                        info!(
                            "Auto-switching target {:?} to {}",
                            target, next_account.email
                        );
                        let _ =
                            Self::ensure_valid_token(&mut next_account, &self.storage, &self.oauth)
                                .await;
                        let acc_clone = next_account.clone();
                        let target_copy = *target;
                        tokio::task::spawn_blocking(move || {
                            SwitchEngine::switch(&acc_clone, target_copy, false)
                        })
                        .await
                        .map_err(|e| anyhow::anyhow!("Switch join error: {}", e))??;
                        SwitchEngine::invalidate_active_hosts_cache();
                        let target_str = match target {
                            TargetHost::App => "app",
                            TargetHost::Ide => "ide",
                            TargetHost::Plugin => "plugin",
                            TargetHost::Agy => "agy",
                            TargetHost::All => "all",
                        };
                        let _ = self
                            .storage
                            .set_active_account_id(target_str, &next_account.id);
                        notify_guard.changed = true;

                        if cfg.desktop_notification {
                            Self::send_desktop_notification(
                                "Antigravity 自动切号",
                                &format!(
                                    "应用 {:?} 额度耗尽，已自动切至 {}",
                                    target, next_account.email
                                ),
                            );
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// 发送跨平台系统原生通知 (macOS osascript / Windows toast / Linux notify-send)
    pub fn send_desktop_notification(title: &str, body: &str) {
        #[cfg(target_os = "macos")]
        {
            let escape_applescript = |s: &str| {
                s.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\r', " ")
                    .replace('\n', " ")
            };
            let script = format!(
                "display notification \"{}\" with title \"{}\"",
                escape_applescript(body),
                escape_applescript(title)
            );
            let mut cmd = std::process::Command::new("osascript");
            cmd.arg("-e").arg(script);
            crate::runtime::spawn_and_reap(cmd);
        }

        #[cfg(target_os = "windows")]
        {
            let escape_xml = |s: &str| {
                s.replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
                    .replace('"', "&quot;")
                    .replace('\'', "&apos;")
            };
            let xml = format!(
                "<toast><visual><binding template=\"ToastText02\"><text id=\"1\">{}</text><text id=\"2\">{}</text></binding></visual></toast>",
                escape_xml(title),
                escape_xml(body)
            );
            let ps_script = format!(
                "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
                 $doc = New-Object Windows.Data.Xml.Dom.XmlDocument; \
                 $doc.LoadXml('{}'); \
                 $toast = New-Object Windows.UI.Notifications.ToastNotification $doc; \
                 [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('Antigravity Manager').Show($toast)",
                xml.replace('\'', "''")
            );
            let mut cmd = std::process::Command::new("powershell");
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &ps_script,
            ]);
            crate::runtime::spawn_and_reap(cmd);
        }

        #[cfg(target_os = "linux")]
        {
            let mut cmd = std::process::Command::new("notify-send");
            cmd.arg("--").arg(title).arg(body);
            crate::runtime::spawn_and_reap(cmd);
        }
    }

    /// 启动后台事件驱动循环：
    /// - 当配额轮询与自动换号均关闭时彻底挂起等待 `wakeup` 通知（0 定时唤醒，允许 macOS App Nap / 笔记本深度节能）
    /// - 开启任一功能时按周期精准睡眠，并在刷新后执行耗尽自动换号检查
    pub async fn run_loop(&self) {
        self.running.store(true, Ordering::SeqCst);

        while self.running.load(Ordering::SeqCst) {
            let cfg = AppConfig::load();
            if !cfg.quota_polling.enabled && !cfg.auto_switch.enabled {
                self.wakeup.notified().await;
                continue;
            }

            let wait_minutes = if cfg.quota_polling.enabled {
                cfg.quota_polling.interval_minutes.max(5)
            } else {
                5
            };
            let wait_secs = wait_minutes.saturating_mul(60);

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {
                    if !self.running.load(Ordering::SeqCst) {
                        break;
                    }
                    let latest = AppConfig::load();
                    if latest.quota_polling.enabled || latest.auto_switch.enabled {
                        let force_active_only = !latest.quota_polling.enabled && latest.auto_switch.enabled;
                        let _ = self.poll_quotas_internal(force_active_only).await;
                    }
                    if latest.auto_switch.enabled {
                        let _ = self.check_and_auto_rotate().await;
                    }
                }
                _ = self.wakeup.notified() => {
                    // 配置更新或收到停止信号，立刻重新评估状态
                }
            }
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.wakeup.notify_one();
    }

    /// 执行后台配额静默轮询
    pub async fn poll_quotas(&self) -> Result<()> {
        self.poll_quotas_internal(false).await
    }

    async fn poll_quotas_internal(&self, force_active_only: bool) -> Result<()> {
        let cfg = AppConfig::load();
        let active_only = force_active_only || cfg.quota_polling.active_only;
        self.poll_quotas_with_active_only(active_only).await
    }

    async fn poll_quotas_with_active_only(&self, active_only: bool) -> Result<()> {
        let storage = Arc::clone(&self.storage);
        let full_accounts = tokio::task::spawn_blocking(move || -> Result<Vec<Account>> {
            if !active_only {
                return storage.list_full_accounts();
            }
            let hosts = crate::AntigravityManager::resolve_active_hosts_with_storage(&storage);
            let emails = [
                hosts.app_account,
                hosts.ide_account,
                hosts.plugin_account,
                hosts.agy_account,
            ];
            let mut active = Vec::new();
            // Unindexed legacy stores are discovered by list_full_accounts.
            if !storage.index_path().is_file() {
                return Ok(storage
                    .list_full_accounts()?
                    .into_iter()
                    .filter(|a| {
                        emails
                            .iter()
                            .flatten()
                            .any(|e| e.eq_ignore_ascii_case(&a.email))
                    })
                    .collect());
            }
            for summary in storage.list_account_summaries()? {
                if emails
                    .iter()
                    .flatten()
                    .any(|e| e.eq_ignore_ascii_case(&summary.email))
                {
                    if let Some(account) = storage.get_account(&summary.id)? {
                        active.push(account);
                    }
                }
            }
            Ok(active)
        })
        .await??;

        let mut polled_idx = 0usize;
        let mut updated_count = 0usize;
        for mut acc in full_accounts {
            if acc.disabled || acc.banned {
                continue;
            }

            if polled_idx > 0 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            polled_idx += 1;

            // 惰性确保 AT 有效；若刷新失败则跳过后续空/过期 AT 请求
            if Self::ensure_valid_token(&mut acc, &self.storage, &self.oauth)
                .await
                .is_err()
            {
                continue;
            }

            let token = &acc.token.access_token;
            let metadata = self.quota_client.fetch_project_and_tier(token);
            let (pid, fetched_tier, fetched_raw_tier, result) =
                match acc.token.project_id.as_deref().filter(|p| !p.is_empty()) {
                    Some(project) => {
                        let ((_, tier, raw), quota) = tokio::join!(
                            metadata,
                            self.quota_client.fetch_quota_safe(token, Some(project))
                        );
                        (Some(project.to_owned()), tier, raw, quota)
                    }
                    None => {
                        let (project, tier, raw) = metadata.await;
                        let quota = self
                            .quota_client
                            .fetch_quota_safe(token, project.as_deref())
                            .await;
                        (project, tier, raw, quota)
                    }
                };
            if let crate::quota::QuotaFetchResult::Success(mut summary) = result {
                if let Some(t) = fetched_tier {
                    summary.subscription_tier = Some(t);
                } else if summary.subscription_tier.is_none() {
                    summary.subscription_tier =
                        acc.quota.as_ref().and_then(|q| q.subscription_tier.clone());
                }
                if summary.raw_tier.is_none() {
                    summary.raw_tier = fetched_raw_tier
                        .or_else(|| acc.quota.as_ref().and_then(|q| q.raw_tier.clone()));
                }
                acc.quota = Some(summary);
                acc.token.project_id = pid;
                if self.storage.save_account(&acc).is_ok() {
                    updated_count += 1;
                }
            }
        }

        if updated_count > 0 {
            self.notify_accounts_changed();
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    async fn spawn_mock_quota_server(fail_quota: bool) -> String {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mut stream = BufReader::new(stream);
                let mut request_line = String::new();
                if stream.read_line(&mut request_line).await.unwrap() == 0 {
                    continue;
                }
                let mut body_len = 0usize;
                let mut line = String::new();
                while stream.read_line(&mut line).await.unwrap() > 2 {
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            body_len = value.trim().parse().unwrap_or(0);
                        }
                    }
                    line.clear();
                }
                if body_len > 0 {
                    let mut buf = vec![0u8; body_len];
                    let _ = stream.read_exact(&mut buf).await;
                }

                let (status, body) = if request_line.contains("loadCodeAssist") {
                    (
                        "200 OK",
                        r#"{"cloudaicompanionProject":"proj-1","currentTier":{"id":"standard-tier"}}"#,
                    )
                } else if fail_quota {
                    ("503 Service Unavailable", r#"{"error":"unavailable"}"#)
                } else if request_line.contains("retrieveUserQuotaSummary") {
                    (
                        "200 OK",
                        r#"{"groups":[{"displayName":"Claude","buckets":[{"window":"5h","remainingFraction":0.75}]},{"displayName":"Gemini","buckets":[{"window":"5h","remainingFraction":0.9}]}]}"#,
                    )
                } else {
                    ("200 OK", r#"{"models":{}}"#)
                };

                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        base_url
    }

    fn seed_valid_account(storage: &StorageManager, id: &str, email: &str) {
        let future_exp = chrono::Utc::now().timestamp() + 3600;
        let account: Account = serde_json::from_value(serde_json::json!({
            "id": id,
            "email": email,
            "token": {
                "access_token": "valid-at",
                "refresh_token": "valid-rt",
                "expiry_timestamp": future_exp
            }
        }))
        .unwrap();
        storage.save_account(&account).unwrap();
    }

    #[tokio::test]
    async fn poll_quotas_notifies_once_when_accounts_saved_and_skips_when_unchanged() {
        let root = std::env::temp_dir().join(format!("am-daemon-poll-{}", uuid::Uuid::new_v4()));
        let storage = Arc::new(StorageManager::with_dir(root.clone()).unwrap());
        seed_valid_account(&storage, "acc-1", "one@example.test");
        seed_valid_account(&storage, "acc-2", "two@example.test");

        let ok_base = spawn_mock_quota_server(false).await;
        let mut daemon = CoreDaemonService::from_shared(
            Arc::clone(&storage),
            Arc::new(OAuthClient::new()),
            Arc::new(QuotaClient::with_base_url(
                reqwest::Client::builder().no_proxy().build().unwrap(),
                ok_base,
            )),
        );
        let notifications = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&notifications);
        daemon.set_on_accounts_changed(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));

        daemon.poll_quotas_with_active_only(false).await.unwrap();
        assert_eq!(notifications.load(Ordering::SeqCst), 1);
        let saved = storage.get_account("acc-1").unwrap().unwrap();
        assert_eq!(saved.quota.unwrap().claude_percentage, Some(75.0));

        // 配额接口均失败且无账号落盘时，不应触发无意义通知
        let err_base = spawn_mock_quota_server(true).await;
        let mut failing_daemon = CoreDaemonService::from_shared(
            Arc::clone(&storage),
            Arc::new(OAuthClient::new()),
            Arc::new(QuotaClient::with_base_url(
                reqwest::Client::builder().no_proxy().build().unwrap(),
                err_base,
            )),
        );
        let fail_counter = Arc::clone(&notifications);
        failing_daemon.set_on_accounts_changed(Arc::new(move || {
            fail_counter.fetch_add(1, Ordering::SeqCst);
        }));

        failing_daemon
            .poll_quotas_with_active_only(false)
            .await
            .unwrap();
        assert_eq!(notifications.load(Ordering::SeqCst), 1);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn config_changes_schedule_ignores_unrelated_preferences() {
        let mut base = AppConfig::default();
        base.quota_polling.enabled = true;
        base.quota_polling.interval_minutes = 5;

        let mut unrelated = base.clone();
        unrelated.tray.lightweight_mode = !base.tray.lightweight_mode;
        unrelated.update.auto_check = !base.update.auto_check;
        unrelated.quota_polling.active_only = !base.quota_polling.active_only;
        assert!(!CoreDaemonService::config_changes_schedule(
            &base, &unrelated
        ));

        let mut interval_changed = base.clone();
        interval_changed.quota_polling.interval_minutes = 15;
        assert!(CoreDaemonService::config_changes_schedule(
            &base,
            &interval_changed
        ));

        let mut auto_switch_toggled = base.clone();
        auto_switch_toggled.auto_switch.enabled = true;
        assert!(CoreDaemonService::config_changes_schedule(
            &base,
            &auto_switch_toggled
        ));

        let mut polling_toggled = base.clone();
        polling_toggled.quota_polling.enabled = false;
        assert!(CoreDaemonService::config_changes_schedule(
            &base,
            &polling_toggled
        ));
    }
}
