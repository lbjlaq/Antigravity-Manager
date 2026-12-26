use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use tauri::Emitter;
use tokio::sync::{RwLock, Semaphore};

// Admission happens before spawn_blocking, so queued tasks cannot retain unlimited bodies.
static LOG_WRITERS: Semaphore = Semaphore::const_new(4);
static STATS_WRITERS: Semaphore = Semaphore::const_new(4);

/// 因写盘闸门繁忙而丢弃的请求日志计数（仅用于限流上报，不影响业务）
static LOG_DROPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyRequestLog {
    pub id: String,
    pub timestamp: i64,
    pub method: String,
    pub url: String,
    pub status: u16,
    pub duration: u64,                // ms
    pub model: Option<String>,        // 客户端请求的模型名
    pub mapped_model: Option<String>, // 实际路由后使用的模型名
    #[serde(default)]
    pub upstream_model: Option<String>,
    pub account_email: Option<String>,
    pub client_ip: Option<String>, // 客户端 IP 地址
    pub error: Option<String>,
    pub request_body: Option<String>,
    pub upstream_request_body: Option<String>, // 网关转出给上游(Antigravity)的报文
    pub response_body: Option<String>,
    #[serde(default)]
    pub request_headers: Option<String>,
    #[serde(default)]
    pub upstream_request_headers: Option<String>,
    #[serde(default)]
    pub response_headers: Option<String>,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    pub cached_tokens: Option<u32>,
    pub reasoning_tokens: Option<u32>,
    pub protocol: Option<String>, // 协议类型: "openai", "anthropic", "gemini"
    pub username: Option<String>, // User token username
    #[serde(default)]
    pub session_id: Option<String>, // 会话标识 (如 sess-xxx)
}

impl ProxyRequestLog {
    /// 获取从响应头或显式字段提取的首字延迟 (毫秒)
    pub fn ttft_ms(&self) -> Option<f64> {
        self.response_headers
            .as_deref()
            .and_then(|h| serde_json::from_str::<serde_json::Value>(h).ok())
            .and_then(|val| {
                val.get("x-timing-ttft-ms")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|&n| n > 0.0)
            })
    }

    /// 获取实际消耗配额/生效的模型名称（优先实际路由/上游模型，退化至原始请求模型）
    pub fn effective_model(&self) -> &str {
        self.mapped_model
            .as_deref()
            .or(self.upstream_model.as_deref())
            .or(self.model.as_deref())
            .unwrap_or("unknown")
    }
}

#[cfg(test)]
pub(crate) mod prompt_log_tests {
    use super::*;

    pub(crate) fn sample_log(id: &str, bytes: usize) -> ProxyRequestLog {
        serde_json::from_value(serde_json::json!({
            "id": id, "timestamp": chrono::Utc::now().timestamp_millis(),
            "method": "POST", "url": "/v1/chat/completions", "status": 500, "duration": 10,
            "request_body": "q".repeat(bytes), "response_body": "错".repeat(bytes),
            "error": "错".repeat(2048)
        }))
        .unwrap()
    }

    // Tests using ABV_DATA_DIR run serially and restore the previous process setting.
    // Unified with crate::modules::account::SHARED_TEST_ENV_LOCK to prevent split-brain mutex race.
    thread_local! {
        static REENTRANCY_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(crate) struct TestDataDir {
        _guard: Option<std::sync::MutexGuard<'static, ()>>,
        _dir: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }
    impl TestDataDir {
        pub(crate) fn new() -> Self {
            let depth = REENTRANCY_DEPTH.get();
            let guard = if depth == 0 {
                Some(
                    crate::modules::account::SHARED_TEST_ENV_LOCK
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()),
                )
            } else {
                None
            };
            REENTRANCY_DEPTH.set(depth + 1);

            let dir = tempfile::tempdir().unwrap();
            let previous = std::env::var_os("ABV_DATA_DIR");
            std::env::set_var("ABV_DATA_DIR", dir.path());
            Self {
                _guard: guard,
                _dir: dir,
                previous,
            }
        }
    }
    impl Drop for TestDataDir {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                std::env::set_var("ABV_DATA_DIR", previous);
            } else {
                std::env::remove_var("ABV_DATA_DIR");
            }
            let depth = REENTRANCY_DEPTH.get();
            if depth > 0 {
                REENTRANCY_DEPTH.set(depth - 1);
            }
        }
    }

    #[tokio::test]
    async fn prompt_log_memory_summary_and_database_detail() {
        let _dir = TestDataDir::new();
        crate::modules::proxy_db::init_db().unwrap();
        let monitor = ProxyMonitor {
            logs: RwLock::new(VecDeque::new()),
            stats: RwLock::new(ProxyStats::default()),
            max_logs: 2,
            enabled: Arc::new(AtomicBool::new(true)),
            capture_health_logs: Arc::new(AtomicBool::new(false)),
            app_handle: None,
        };
        let log = sample_log("detail", 4096);
        let response = log.response_body.clone();
        monitor.log_request(log).await;
        let _finished = LOG_WRITERS.acquire_many(4).await.unwrap();
        let logs = monitor.logs.read().await;
        assert!(logs[0].request_body.is_none() && logs[0].response_body.is_none());
        assert_eq!(logs[0].error.as_ref().unwrap().chars().count(), 1024);
        let detail = crate::modules::proxy_db::get_log_detail("detail").unwrap();
        assert_eq!(detail.response_body, response);
        assert_eq!(
            detail.request_body.as_deref(),
            Some("q".repeat(4096).as_str())
        );
        monitor.set_enabled(false);
        monitor.log_request(sample_log("disabled", 4096)).await;
        assert!(crate::modules::proxy_db::get_log_detail("disabled").is_err());
    }

    #[test]
    fn test_proxy_request_log_upstream_model_serialization() {
        let json_data = serde_json::json!({
            "id": "test-123",
            "timestamp": 1234567890,
            "method": "POST",
            "url": "/v1/chat/completions",
            "status": 200,
            "duration": 50,
            "model": "gpt-4o",
            "mapped_model": "gemini-2.5-pro",
            "upstream_model": "gemini-2.5-pro-preview-05-06"
        });

        let log: ProxyRequestLog = serde_json::from_value(json_data).unwrap();
        assert_eq!(
            log.upstream_model.as_deref(),
            Some("gemini-2.5-pro-preview-05-06")
        );

        // Summary retains upstream_model
        let summary = log.summary();
        assert_eq!(
            summary.upstream_model.as_deref(),
            Some("gemini-2.5-pro-preview-05-06")
        );

        // Round-trip serialization
        let serialized = serde_json::to_string(&log).unwrap();
        let deserialized: ProxyRequestLog = serde_json::from_str(&serialized).unwrap();
        assert_eq!(
            deserialized.upstream_model.as_deref(),
            Some("gemini-2.5-pro-preview-05-06")
        );

        // Default when omitted
        let json_no_upstream = serde_json::json!({
            "id": "test-456",
            "timestamp": 1234567890,
            "method": "POST",
            "url": "/v1/chat/completions",
            "status": 200,
            "duration": 50
        });
        let log_default: ProxyRequestLog = serde_json::from_value(json_no_upstream).unwrap();
        assert_eq!(log_default.upstream_model, None);
    }
}

impl ProxyRequestLog {
    pub(crate) fn summary(&self) -> Self {
        Self {
            id: self.id.clone(),
            timestamp: self.timestamp,
            method: self.method.clone(),
            url: self.url.clone(),
            status: self.status,
            duration: self.duration,
            model: self.model.clone(),
            mapped_model: self.mapped_model.clone(),
            upstream_model: self.upstream_model.clone(),
            account_email: self.account_email.clone(),
            client_ip: self.client_ip.clone(),
            error: self
                .error
                .as_ref()
                .map(|error| error.chars().take(1024).collect()),
            request_body: None,
            upstream_request_body: None,
            response_body: None,
            request_headers: None,
            upstream_request_headers: None,
            response_headers: self.response_headers.clone(),
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_tokens: self.cached_tokens,
            reasoning_tokens: self.reasoning_tokens,
            protocol: self.protocol.clone(),
            username: self.username.clone(),
            session_id: self.session_id.clone(),
        }
    }
}

#[derive(Default)]
pub(crate) struct UpstreamCapture {
    body: Option<String>,
    headers: Option<String>,
    attempts: Option<Vec<crate::proxy::upstream::client::FallbackAttemptLog>>,
    account_id: Option<String>,
    account_email: Option<String>,
}

#[derive(Clone, Default)]
pub struct UpstreamRequestBodyHolder(pub(crate) std::sync::Arc<std::sync::Mutex<UpstreamCapture>>);

tokio::task_local! {
    pub static CURRENT_UPSTREAM_CAPTURE: UpstreamRequestBodyHolder;
}

impl UpstreamRequestBodyHolder {
    pub fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(
            UpstreamCapture::default(),
        )))
    }

    pub fn set(&self, body: String) {
        if let Ok(mut lock) = self.0.lock() {
            lock.body = Some(body);
        }
    }

    pub fn set_headers_json(&self, headers: String) {
        if let Ok(mut lock) = self.0.lock() {
            lock.headers = Some(headers);
        }
    }

    pub fn set_account_id(&self, account_id: String) {
        let trimmed = account_id.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(mut lock) = self.0.lock() {
            lock.account_id = Some(trimmed.to_string());
        }
    }

    pub fn take_account_id(&self) -> Option<String> {
        self.0.lock().ok().and_then(|mut g| g.account_id.take())
    }

    pub fn set_account_email(&self, account_email: String) {
        let trimmed = account_email.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(mut lock) = self.0.lock() {
            lock.account_email = Some(trimmed.to_string());
        }
    }

    pub fn take_account_email(&self) -> Option<String> {
        self.0.lock().ok().and_then(|mut g| g.account_email.take())
    }

    pub fn set_value(&self, val: &serde_json::Value) {
        let clean = sanitize_upstream_debug_value(val);
        if let Ok(s) = serde_json::to_string(&clean) {
            self.set(s);
        }
    }

    pub fn take(&self) -> Option<String> {
        self.0.lock().ok().and_then(|mut g| g.body.take())
    }

    pub fn take_headers(&self) -> Option<String> {
        self.0.lock().ok().and_then(|mut g| g.headers.take())
    }

    pub fn set_attempts(&self, attempts: Vec<crate::proxy::upstream::client::FallbackAttemptLog>) {
        if let Ok(mut lock) = self.0.lock() {
            lock.attempts = Some(attempts);
        }
    }

    pub fn take_attempts(&self) -> Option<Vec<crate::proxy::upstream::client::FallbackAttemptLog>> {
        self.0.lock().ok().and_then(|mut g| g.attempts.take())
    }
}

fn sanitize_upstream_debug_value(val: &serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::String(s)
            if s.starts_with("data:image/") || s.starts_with("data:audio/") =>
        {
            serde_json::Value::String(format!("[inline data omitted: {} chars]", s.len()))
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(sanitize_upstream_debug_value).collect())
        }
        serde_json::Value::Object(map) => {
            let is_inline = map
                .get("mimeType")
                .and_then(serde_json::Value::as_str)
                .is_some()
                && map
                    .get("data")
                    .and_then(serde_json::Value::as_str)
                    .is_some();
            serde_json::Value::Object(
                map.iter()
                    .map(|(k, v)| {
                        let v = if is_inline && k == "data" {
                            serde_json::Value::String(format!(
                                "[inline data omitted: {} chars]",
                                v.as_str().map(str::len).unwrap_or_default()
                            ))
                        } else {
                            sanitize_upstream_debug_value(v)
                        };
                        (k.clone(), v)
                    })
                    .collect(),
            )
        }
        _ => val.clone(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProxyStats {
    pub total_requests: u64,
    pub success_count: u64,
    pub error_count: u64,
}

pub struct ProxyMonitor {
    pub logs: RwLock<VecDeque<ProxyRequestLog>>,
    pub stats: RwLock<ProxyStats>,
    pub max_logs: usize,
    pub enabled: Arc<AtomicBool>,
    pub capture_health_logs: Arc<AtomicBool>,
    app_handle: Option<tauri::AppHandle>,
}

/// 全局监控器弱引用：后台模块（配额刷新、封禁探针等）不在 Axum 请求上下文中，
/// 无法拿到 AppState，需要通过该注册表把探针异常写入同一份流量日志。
static GLOBAL_MONITOR: OnceLock<Weak<ProxyMonitor>> = OnceLock::new();

/// 注册全局监控器（进程内仅首次生效；反代停止后监控器仍由 ProxyServiceState 持有）。
pub fn register_global_monitor(monitor: &Arc<ProxyMonitor>) {
    let _ = GLOBAL_MONITOR.set(Arc::downgrade(monitor));
}

/// 获取全局监控器；未初始化或已被释放时返回 None。
pub fn global_monitor() -> Option<Arc<ProxyMonitor>> {
    GLOBAL_MONITOR.get().and_then(|weak| weak.upgrade())
}

/// 健康 / 探针类请求是否允许写入流量日志。
///
/// 默认只记录异常；打开面板「捕获健康请求」胶囊或设置
/// `ABV_LOG_HEALTH_CHECKS=true` 后，成功的健康探针也完整落库。
pub fn capture_health_logs_enabled(monitor: &ProxyMonitor) -> bool {
    monitor.is_capture_health_logs() || health_log_capture_enabled_by_env()
}

/// 仅按环境变量判断是否捕获健康日志（供 Axum 中间件等无 monitor 引用的场景复用）。
pub fn health_log_capture_enabled_by_env() -> bool {
    std::env::var("ABV_LOG_HEALTH_CHECKS")
        .map(|val| {
            let v = val.trim().to_ascii_lowercase();
            v == "1" || v == "true" || v == "yes" || v == "on"
        })
        .unwrap_or(false)
}

impl ProxyMonitor {
    pub fn new(max_logs: usize, app_handle: Option<tauri::AppHandle>) -> Self {
        // Initialize DB
        if let Err(e) = crate::modules::proxy_db::init_db() {
            tracing::error!("Failed to initialize proxy DB: {}", e);
        }

        let thinking_days = crate::proxy::config::get_thinking_retention_days() as i64;
        let retention = crate::modules::config::load_app_config()
            .map(|config| config.proxy.log_retention)
            .unwrap_or_default();
        tokio::task::spawn_blocking(move || {
            match crate::modules::proxy_db::apply_retention(&retention) {
                Ok((cleared, deleted)) => {
                    if cleared > 0 || deleted > 0 {
                        tracing::info!(
                            "Proxy log retention: cleared {} bodies, deleted {} rows",
                            cleared,
                            deleted
                        );
                    }
                }
                Err(e) => {
                    tracing::error!("Failed to cleanup old logs: {}", e);
                }
            }
            match crate::modules::proxy_db::cleanup_old_thinking_records(thinking_days) {
                Ok(deleted) => {
                    if deleted > 0 {
                        tracing::info!(
                            "Auto cleanup: removed {} old thinking/signature records (>{} days)",
                            deleted,
                            thinking_days
                        );
                    }
                }
                Err(e) => {
                    tracing::error!("Failed to cleanup thinking records: {}", e);
                }
            }
            crate::modules::logger::sync_internal_error_log_budget_from_config();
            if let Err(e) = crate::modules::logger::apply_internal_error_log_retention() {
                tracing::error!("Failed to apply internal error log retention: {}", e);
            }
        });

        tokio::spawn(async {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
            interval.tick().await;
            loop {
                interval.tick().await;
                let thinking_days = crate::proxy::config::get_thinking_retention_days() as i64;
                let retention = crate::modules::config::load_app_config()
                    .map(|config| config.proxy.log_retention)
                    .unwrap_or_default();
                let result = tokio::task::spawn_blocking(move || {
                    let retention_res = crate::modules::proxy_db::apply_retention(&retention);
                    let thinking_res =
                        crate::modules::proxy_db::cleanup_old_thinking_records(thinking_days);
                    crate::modules::logger::sync_internal_error_log_budget_from_config();
                    let error_log_res =
                        crate::modules::logger::apply_internal_error_log_retention();
                    (retention_res, thinking_res, error_log_res)
                })
                .await;
                match result {
                    Ok((retention_res, thinking_res, error_log_res)) => {
                        match retention_res {
                            Ok((cleared, deleted)) => {
                                if cleared > 0 || deleted > 0 {
                                    tracing::info!(
                                        "Proxy log retention: cleared {} bodies, deleted {} rows",
                                        cleared,
                                        deleted
                                    );
                                }
                            }
                            Err(error) => {
                                tracing::error!("Failed to apply proxy log retention: {}", error)
                            }
                        }
                        if let Ok(deleted) = thinking_res {
                            if deleted > 0 {
                                tracing::info!(
                                    "Auto cleanup: removed {} old thinking/signature records",
                                    deleted
                                );
                            }
                        } else if let Err(e) = thinking_res {
                            tracing::error!("Failed to cleanup thinking records: {}", e);
                        }
                        if let Err(e) = error_log_res {
                            tracing::error!("Failed to apply internal error log retention: {}", e);
                        }
                    }
                    Err(error) => tracing::error!("Proxy log retention task failed: {}", error),
                }
            }
        });

        Self {
            logs: RwLock::new(VecDeque::with_capacity(max_logs)),
            stats: RwLock::new(ProxyStats::default()),
            max_logs,
            enabled: Arc::new(AtomicBool::new(false)), // Default to disabled
            capture_health_logs: Arc::new(AtomicBool::new(false)), // Default to false
            app_handle,
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(max_logs: usize) -> Self {
        Self {
            logs: RwLock::new(VecDeque::with_capacity(max_logs)),
            stats: RwLock::new(ProxyStats::default()),
            max_logs,
            enabled: Arc::new(AtomicBool::new(false)),
            capture_health_logs: Arc::new(AtomicBool::new(false)),
            app_handle: None,
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_capture_health_logs(&self, enabled: bool) {
        self.capture_health_logs.store(enabled, Ordering::Relaxed);
    }

    pub fn is_capture_health_logs(&self) -> bool {
        self.capture_health_logs.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn is_proxy_success_status(status: u16) -> bool {
        status == 101 || (200..400).contains(&status)
    }

    pub async fn log_request(&self, log: ProxyRequestLog) {
        if let (Some(account), Some(input), Some(output)) =
            (&log.account_email, log.input_tokens, log.output_tokens)
        {
            let model = log.effective_model().to_string();
            let requested_model = log.model.clone();
            let account = account.clone();
            let cached = log.cached_tokens.unwrap_or(0);
            let reasoning = log.reasoning_tokens.unwrap_or(0);
            let ttft_ms = log.ttft_ms();
            if let Ok(permit) = STATS_WRITERS.acquire().await {
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    if let Err(e) = crate::modules::token_stats::record_usage(
                        &account,
                        &model,
                        requested_model.as_deref(),
                        input,
                        output,
                        cached,
                        reasoning,
                        ttft_ms,
                    ) {
                        tracing::debug!("Failed to record token stats: {}", e);
                    }
                });
            }
        }

        if !self.is_enabled() {
            return;
        }
        tracing::info!("[Monitor] Logging request: {} {}", log.method, log.url);
        // 封禁探针是后台健康探测，不属于业务请求：保留流量日志供排障，但不计入成功率统计。
        let is_health_probe = log.protocol.as_deref() == Some("ban_probe");
        if !is_health_probe {
            let mut stats = self.stats.write().await;
            stats.total_requests += 1;
            if Self::is_proxy_success_status(log.status) {
                stats.success_count += 1;
            } else {
                stats.error_count += 1;
            }
        }

        let summary = log.summary();
        // Add only the same summary used by the frontend to memory.
        {
            let mut logs = self.logs.write().await;
            if logs.len() >= self.max_logs {
                logs.pop_back();
            }
            logs.push_front(summary.clone());
        }

        if let Some(app) = &self.app_handle {
            let _ = app.emit("proxy://request", &summary);
        }

        let Ok(permit) = LOG_WRITERS.try_acquire() else {
            // 日志写盘繁忙时会被丢弃：这直接解释了“后台查不到这次请求”。
            // 用计数限流上报，避免日志风暴，但保证这种“静默丢日志”可见。
            let dropped = LOG_DROPS.fetch_add(1, Ordering::Relaxed) + 1;
            if dropped % 100 == 1 {
                // ERROR 级：丢弃请求日志 = 事后无法回溯，必须进 error.log
                tracing::error!(
                    "[Monitor] 日志落库繁忙，已丢弃 {} 条请求日志（不会出现在 proxy_logs.db）",
                    dropped
                );
            }
            return;
        };
        // Save to DB (respect server-side simple/full storage mode)
        let mut log_to_save = log;
        let storage_mode = crate::proxy::config::get_payload_storage_mode();
        log_to_save.request_body = crate::proxy::payload_audit::apply_storage_mode_to_body(
            log_to_save.request_body,
            &storage_mode,
        );
        log_to_save.upstream_request_body = crate::proxy::payload_audit::apply_storage_mode_to_body(
            log_to_save.upstream_request_body,
            &storage_mode,
        );
        log_to_save.response_body = crate::proxy::payload_audit::apply_storage_mode_to_body(
            log_to_save.response_body,
            &storage_mode,
        );

        let enabled = Arc::clone(&self.enabled);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if !enabled.load(Ordering::Relaxed) {
                return;
            }
            if let Err(e) = crate::modules::proxy_db::save_log(log_to_save) {
                tracing::error!("Failed to save proxy log to DB: {}", e);
            }

            // Sync to Security DB (IpAccessLogs) so it appears in Security Monitor
            if let Some(ip) = &summary.client_ip {
                let security_log = crate::modules::security_db::IpAccessLog {
                    id: uuid::Uuid::new_v4().to_string(),
                    client_ip: ip.clone(),
                    timestamp: summary.timestamp / 1000, // ms to s
                    method: Some(summary.method.clone()),
                    path: Some(summary.url.clone()),
                    user_agent: None, // We don't have UA in ProxyRequestLog easily accessible here without plumbing
                    status: Some(summary.status as i32),
                    duration: Some(summary.duration as i64),
                    api_key_hash: None,
                    blocked: false, // This comes from monitor, so it wasn't blocked by IP filter
                    block_reason: None,
                    username: summary.username.clone(),
                };

                if let Err(e) = crate::modules::security_db::save_ip_access_log(&security_log) {
                    tracing::error!("Failed to save security log: {}", e);
                }
            }
        });
    }

    pub async fn get_logs(&self, limit: usize) -> Vec<ProxyRequestLog> {
        // Try to get from DB first for true history
        let db_result =
            tokio::task::spawn_blocking(move || crate::modules::proxy_db::get_logs(limit)).await;

        match db_result {
            Ok(Ok(logs)) => logs,
            Ok(Err(e)) => {
                tracing::error!("Failed to get logs from DB: {}", e);
                // Fallback to memory
                let logs = self.logs.read().await;
                logs.iter().take(limit).cloned().collect()
            }
            Err(e) => {
                tracing::error!("Spawn blocking failed for get_logs: {}", e);
                let logs = self.logs.read().await;
                logs.iter().take(limit).cloned().collect()
            }
        }
    }

    pub async fn get_stats(&self) -> ProxyStats {
        let db_result = tokio::task::spawn_blocking(|| crate::modules::proxy_db::get_stats()).await;

        match db_result {
            Ok(Ok(stats)) => stats,
            Ok(Err(e)) => {
                tracing::error!("Failed to get stats from DB: {}", e);
                self.stats.read().await.clone()
            }
            Err(e) => {
                tracing::error!("Spawn blocking failed for get_stats: {}", e);
                self.stats.read().await.clone()
            }
        }
    }

    pub async fn get_logs_filtered(
        &self,
        page: usize,
        page_size: usize,
        search_text: Option<String>,
        level: Option<String>,
    ) -> Result<Vec<ProxyRequestLog>, String> {
        let offset = (page.max(1) - 1) * page_size;
        let errors_only = level.as_deref() == Some("error");
        let search = search_text.unwrap_or_default();

        let res = tokio::task::spawn_blocking(move || {
            crate::modules::proxy_db::get_logs_filtered(&search, errors_only, page_size, offset)
        })
        .await;

        match res {
            Ok(r) => r,
            Err(e) => Err(format!("Spawn blocking failed: {}", e)),
        }
    }

    pub async fn clear(&self) {
        let mut logs = self.logs.write().await;
        logs.clear();
        let mut stats = self.stats.write().await;
        *stats = ProxyStats::default();

        let _ = tokio::task::spawn_blocking(|| {
            if let Err(e) = crate::modules::proxy_db::clear_logs() {
                tracing::error!("Failed to clear logs in DB: {}", e);
            }
        })
        .await;
    }
}

#[cfg(test)]
mod http_101_tests {
    use super::*;

    #[tokio::test]
    async fn test_log_request_counts_101_as_success() {
        let _dir = prompt_log_tests::TestDataDir::new();
        let _ = crate::modules::proxy_db::init_db();

        let monitor = ProxyMonitor::new_for_test(16);
        monitor.set_enabled(true);

        let log: ProxyRequestLog = serde_json::from_value(serde_json::json!({
            "id": "ws-101-test",
            "timestamp": chrono::Utc::now().timestamp_millis(),
            "method": "GET",
            "url": "/v1/responses",
            "status": 101,
            "duration": 42,
            "protocol": "openai_ws"
        }))
        .unwrap();

        monitor.log_request(log).await;

        let stats = monitor.stats.read().await.clone();
        assert_eq!(stats.total_requests, 1);
        assert_eq!(stats.success_count, 1);
        assert_eq!(stats.error_count, 0);
    }
}
