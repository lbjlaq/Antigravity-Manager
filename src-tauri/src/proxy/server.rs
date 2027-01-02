use crate::models::AppConfig;
use crate::modules::{account, config, logger, migration, proxy_db, security_db, token_stats};
use crate::proxy::TokenManager;
use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Json, Response},
    routing::{delete, get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{watch, RwLock};
use tracing::{debug, error};

// [FIX] 全局待重新加载账号队列
// 当 update_account_quota 更新 protected_models 后，将账号 ID 加入此队列
// TokenManager 在 get_token 时会检查并处理这些账号
static PENDING_RELOAD_ACCOUNTS: OnceLock<std::sync::RwLock<HashSet<String>>> = OnceLock::new();

// [NEW] 全局待删除账号队列 (Issue #1477)
// 当账号被删除后，将账号 ID 加入此队列，TokenManager 在 get_token 时会检查并清理内存缓存
static PENDING_DELETE_ACCOUNTS: OnceLock<std::sync::RwLock<HashSet<String>>> = OnceLock::new();

fn get_pending_reload_accounts() -> &'static std::sync::RwLock<HashSet<String>> {
    PENDING_RELOAD_ACCOUNTS.get_or_init(|| std::sync::RwLock::new(HashSet::new()))
}

fn get_pending_delete_accounts() -> &'static std::sync::RwLock<HashSet<String>> {
    PENDING_DELETE_ACCOUNTS.get_or_init(|| std::sync::RwLock::new(HashSet::new()))
}

/// 触发账号重新加载信号（供 update_account_quota 调用）
pub fn trigger_account_reload(account_id: &str) {
    if let Ok(mut pending) = get_pending_reload_accounts().write() {
        pending.insert(account_id.to_string());
        tracing::debug!(
            "[Quota] Queued account {} for TokenManager reload",
            account_id
        );
    }
}

/// 触发账号删除信号 (Issue #1477)
pub fn trigger_account_delete(account_id: &str) {
    if let Ok(mut pending) = get_pending_delete_accounts().write() {
        pending.insert(account_id.to_string());
        tracing::debug!("[Proxy] Queued account {} for cache removal", account_id);
    }
}

/// 获取并清空待重新加载的账号列表（供 TokenManager 调用）
pub fn take_pending_reload_accounts() -> Vec<String> {
    if let Ok(mut pending) = get_pending_reload_accounts().write() {
        let accounts: Vec<String> = pending.drain().collect();
        if !accounts.is_empty() {
            tracing::debug!(
                "[Quota] Taking {} pending accounts for reload",
                accounts.len()
            );
        }
        accounts
    } else {
        Vec::new()
    }
}

/// 获取并清空待删除的账号列表 (Issue #1477)
pub fn take_pending_delete_accounts() -> Vec<String> {
    if let Ok(mut pending) = get_pending_delete_accounts().write() {
        let accounts: Vec<String> = pending.drain().collect();
        if !accounts.is_empty() {
            tracing::debug!(
                "[Proxy] Taking {} pending accounts for cache removal",
                accounts.len()
            );
        }
        accounts
    } else {
        Vec::new()
    }
}

/// Axum 应用状态
#[derive(Clone)]
pub struct AppState {
    pub token_manager: Arc<TokenManager>,
    pub custom_mapping: Arc<tokio::sync::RwLock<std::collections::HashMap<String, String>>>,
    pub request_timeout: u64, // API 请求超时(秒)
    #[allow(dead_code)]
    pub upstream_proxy: Arc<tokio::sync::RwLock<crate::proxy::config::UpstreamProxyConfig>>,
    pub upstream: Arc<crate::proxy::upstream::client::UpstreamClient>,
    pub monitor: Arc<crate::proxy::monitor::ProxyMonitor>,
    pub experimental: Arc<RwLock<crate::proxy::config::ExperimentalConfig>>,
    pub debug_logging: Arc<RwLock<crate::proxy::config::DebugLoggingConfig>>,
    pub switching: Arc<RwLock<bool>>, // [NEW] 账号切换状态，用于防止并发切换
    pub integration: crate::modules::integration::SystemManager, // [NEW] 系统集成层实现
    pub account_service: Arc<crate::modules::account_service::AccountService>, // [NEW] 账号管理服务层
    pub security: Arc<RwLock<crate::proxy::ProxySecurityConfig>>,              // [NEW] 安全配置状态
    pub cloudflared_state: Arc<crate::commands::cloudflared::CloudflaredState>, // [NEW] Cloudflared 插件状态
    pub is_running: Arc<RwLock<bool>>, // [NEW] 运行状态标识
    pub port: u16,                     // [NEW] 本地监听端口 (v4.0.8 修复)
    pub proxy_pool_state: Arc<tokio::sync::RwLock<crate::proxy::config::ProxyPoolConfig>>, // [FIX Web Mode]
    pub proxy_pool_manager: Arc<crate::proxy::proxy_pool::ProxyPoolManager>, // [FIX Web Mode]
    pub only_raw_quota_models: Arc<tokio::sync::RwLock<bool>>, // [NEW] 是否只暴露真实配额模型
    pub image_scheduler: Arc<ImageScheduler>,
    pub text_scheduler: Arc<crate::proxy::text_scheduler::TextScheduler>,
}

#[derive(Default)]
struct ImageAccountState {
    enabled: bool,
    in_use: usize,
}

#[derive(Default)]
struct ImageSchedulerState {
    accounts: HashMap<String, ImageAccountState>,
}

pub struct ImageScheduler {
    per_account_concurrency: usize,
    state: Mutex<ImageSchedulerState>,
    change_tx: watch::Sender<u64>,
}

pub struct ImagePermit {
    account_id: String,
    scheduler: Arc<ImageScheduler>,
}

impl Drop for ImagePermit {
    fn drop(&mut self) {
        let mut state = self
            .scheduler
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let remove_account = if let Some(account) = state.accounts.get_mut(&self.account_id) {
            account.in_use = account.in_use.saturating_sub(1);
            !account.enabled && account.in_use == 0
        } else {
            false
        };
        if remove_account {
            state.accounts.remove(&self.account_id);
        }
        drop(state);
        self.scheduler.notify_change();
    }
}

impl ImageScheduler {
    fn new(account_ids: Vec<String>, per_account_concurrency: usize) -> Arc<Self> {
        let (change_tx, _change_rx) = watch::channel(0);
        let scheduler = Arc::new(Self {
            per_account_concurrency,
            state: Mutex::new(ImageSchedulerState::default()),
            change_tx,
        });
        scheduler.sync_accounts(account_ids);
        scheduler
    }

    fn notify_change(&self) {
        self.change_tx.send_modify(|generation| {
            *generation = generation.wrapping_add(1);
        });
    }

    pub(crate) fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.change_tx.subscribe()
    }

    pub(crate) fn try_acquire(self: &Arc<Self>, account_id: &str) -> Option<ImagePermit> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let account = state.accounts.get_mut(account_id)?;
        if !account.enabled || account.in_use >= self.per_account_concurrency {
            return None;
        }

        account.in_use += 1;
        Some(ImagePermit {
            account_id: account_id.to_string(),
            scheduler: self.clone(),
        })
    }

    pub(crate) fn sync_accounts(&self, account_ids: Vec<String>) {
        let enabled_accounts: HashSet<String> = account_ids.into_iter().collect();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let old_enabled_count = state
            .accounts
            .values()
            .filter(|account| account.enabled)
            .count();

        for (account_id, account) in &mut state.accounts {
            account.enabled = enabled_accounts.contains(account_id);
        }
        for account_id in &enabled_accounts {
            state
                .accounts
                .entry(account_id.clone())
                .or_default()
                .enabled = true;
        }
        state
            .accounts
            .retain(|_, account| account.enabled || account.in_use > 0);

        let new_enabled_count = enabled_accounts.len();
        drop(state);
        self.notify_change();

        if old_enabled_count != new_enabled_count {
            tracing::info!(
                account_count = new_enabled_count,
                per_account_concurrency = self.per_account_concurrency,
                "Image scheduler capacity updated"
            );
        }
    }

    fn available_slots(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .accounts
            .values()
            .filter(|account| account.enabled)
            .map(|account| self.per_account_concurrency.saturating_sub(account.in_use))
            .sum()
    }

    #[cfg(test)]
    fn in_use_for(&self, account_id: &str) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .accounts
            .get(account_id)
            .map_or(0, |account| account.in_use)
    }
}

fn build_image_scheduler(
    account_ids: Vec<String>,
    per_account_concurrency: usize,
) -> Arc<ImageScheduler> {
    ImageScheduler::new(account_ids, per_account_concurrency)
}

// 为 AppState 实现 FromRef，以便中间件提取 security 状态
impl axum::extract::FromRef<AppState> for Arc<RwLock<crate::proxy::ProxySecurityConfig>> {
    fn from_ref(state: &AppState) -> Self {
        state.security.clone()
    }
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
}

#[derive(Serialize)]
struct AccountResponse {
    oauth_channels: Vec<String>,
    id: String,
    email: String,
    name: Option<String>,
    priority: u8,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    model_priorities: HashMap<String, u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_access: Option<crate::models::account::ModelAccessRule>,
    is_current: bool,
    disabled: bool,
    disabled_reason: Option<String>,
    disabled_at: Option<i64>,
    proxy_disabled: bool,
    proxy_disabled_reason: Option<String>,
    proxy_disabled_at: Option<i64>,
    protected_models: Vec<String>,
    forbidden_models: Vec<String>,
    live_limited_models: HashMap<String, crate::models::account::LiveLimitStatus>,
    /// [NEW] 403 验证阻止状态
    validation_blocked: bool,
    validation_blocked_until: Option<i64>,
    validation_blocked_reason: Option<String>,
    /// 403 VALIDATION_REQUIRED 时上游下发的验证链接。
    ///
    /// 已经提取并持久化到账号文件（见 token_manager.rs 的 #1522 逻辑），但此前没有
    /// 出现在响应里，前端 AccountErrorDialog 的首选分支因此恒为 undefined、只能回退去
    /// 解析 validation_blocked_reason 里的嵌套 JSON（issue #3631）。
    validation_url: Option<String>,
    banned: bool,
    banned_code: Option<String>,
    banned_reason: Option<String>,
    banned_at: Option<i64>,
    ban_appeal_url: Option<String>,
    quota: Option<QuotaResponse>,
    device_bound: bool,
    last_used: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    qos_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    qos_reset_seconds: Option<u64>,
}

#[derive(Serialize)]
struct QuotaResponse {
    raw_tier: Option<String>,
    models: Vec<ModelQuota>,
    last_updated: i64,
    subscription_tier: Option<String>,
    is_forbidden: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    quota_groups: Option<Vec<QuotaGroupDto>>,
}

#[derive(Serialize)]
struct ModelQuota {
    name: String,
    percentage: i32,
    reset_time: String,
}

#[derive(Serialize)]
struct QuotaGroupDto {
    display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    buckets: Vec<QuotaBucketDto>,
}

#[derive(Serialize)]
struct QuotaBucketDto {
    bucket_id: String,
    window: String,
    remaining_fraction: f64,
    reset_time: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cycle_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

/// Map a model-side QuotaGroup to the API DTO.
fn quota_group_to_dto(g: &crate::models::quota::QuotaGroup) -> QuotaGroupDto {
    QuotaGroupDto {
        display_name: g.display_name.clone(),
        description: g.description.clone(),
        buckets: g
            .buckets
            .iter()
            .map(|b| QuotaBucketDto {
                bucket_id: b.bucket_id.clone(),
                window: b.window.clone(),
                remaining_fraction: b.remaining_fraction,
                reset_time: b.reset_time.clone(),
                cycle_tokens: b.cycle_tokens,
                display_name: b.display_name.clone(),
                description: b.description.clone(),
            })
            .collect(),
    }
}

#[derive(Serialize)]
struct AccountListResponse {
    accounts: Vec<AccountResponse>,
    current_account_id: Option<String>,
}

// The admin UI needs channel labels only. Never serialize the grants here.
fn oauth_channels(token: &crate::models::TokenData) -> Vec<String> {
    let mut keys: Vec<_> = token
        .oauth_client_key
        .iter()
        .chain(token.channel_tokens.iter().flat_map(|m| m.keys()))
        .cloned()
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

fn to_account_response(
    account: &crate::models::account::Account,
    current_id: &Option<String>,
) -> AccountResponse {
    AccountResponse {
        oauth_channels: oauth_channels(&account.token),
        id: account.id.clone(),
        email: account.email.clone(),
        name: account.name.clone(),
        priority: account.priority,
        model_priorities: account.model_priorities.clone(),
        custom_label: account.custom_label.clone(),
        model_access: account.model_access.clone(),
        is_current: current_id.as_ref() == Some(&account.id),
        disabled: account.disabled,
        disabled_reason: account.disabled_reason.clone(),
        disabled_at: account.disabled_at,
        proxy_disabled: account.proxy_disabled,
        proxy_disabled_reason: account.proxy_disabled_reason.clone(),
        proxy_disabled_at: account.proxy_disabled_at,
        protected_models: account.protected_models.iter().cloned().collect(),
        forbidden_models: account.forbidden_models.iter().cloned().collect(),
        live_limited_models: account.live_limited_models.clone(),
        quota: account.quota.as_ref().map(|q| QuotaResponse {
            models: q
                .models
                .iter()
                .map(|m| ModelQuota {
                    name: m.name.clone(),
                    percentage: m.percentage,
                    reset_time: m.reset_time.clone(),
                })
                .collect(),
            last_updated: q.last_updated,
            raw_tier: q.raw_tier.clone(),
            subscription_tier: q.subscription_tier.clone(),
            is_forbidden: q.is_forbidden,
            quota_groups: q
                .quota_groups
                .as_ref()
                .map(|groups| groups.iter().map(quota_group_to_dto).collect()),
        }),
        device_bound: account.device_profile.is_some(),
        last_used: account.last_used,
        validation_blocked: account.validation_blocked,
        validation_blocked_until: account.validation_blocked_until,
        validation_blocked_reason: account.validation_blocked_reason.clone(),
        validation_url: account.validation_url.clone(),
        banned: account.banned,
        banned_code: account.banned_code.clone(),
        banned_reason: account.banned_reason.clone(),
        banned_at: account.banned_at,
        ban_appeal_url: account.ban_appeal_url.clone(),
        qos_status: account.qos_status.clone(),
        qos_reset_seconds: account.qos_reset_seconds,
    }
}

/// Axum 服务器实例
/// 默认最大 HTTP 请求体限制（256 MB）：避免多份 PDF / 多模态长程工具调用（如 `agy_cli` read_file）触发 100MB 阈值截断，
/// 同时仍保留 OOM 防线，可通过 `ABV_MAX_BODY_SIZE` 环境变量按需覆盖。
pub const DEFAULT_MAX_BODY_SIZE: usize = 256 * 1024 * 1024;

/// 解析服务端允许的最大请求体大小（字节），最低保护下限 1 MB
pub fn resolve_max_body_size() -> usize {
    std::env::var("ABV_MAX_BODY_SIZE")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|v| *v >= 1024 * 1024)
        .unwrap_or(DEFAULT_MAX_BODY_SIZE)
}

#[derive(Clone)]
pub struct AxumServer {
    cancel_token: tokio_util::sync::CancellationToken,
    custom_mapping: Arc<tokio::sync::RwLock<std::collections::HashMap<String, String>>>,
    proxy_state: Arc<tokio::sync::RwLock<crate::proxy::config::UpstreamProxyConfig>>,
    upstream: Arc<crate::proxy::upstream::client::UpstreamClient>,
    security_state: Arc<RwLock<crate::proxy::ProxySecurityConfig>>,
    experimental: Arc<RwLock<crate::proxy::config::ExperimentalConfig>>,
    debug_logging: Arc<RwLock<crate::proxy::config::DebugLoggingConfig>>,
    #[allow(dead_code)] // 预留给 cloudflared 运行状态查询与后续控制
    pub cloudflared_state: Arc<crate::commands::cloudflared::CloudflaredState>,
    pub is_running: Arc<RwLock<bool>>,
    pub host: String,
    pub port: u16,
    pub token_manager: Arc<TokenManager>, // [NEW] 暴露出 TokenManager 供反代服务复用
    pub proxy_pool_state: Arc<tokio::sync::RwLock<crate::proxy::config::ProxyPoolConfig>>, // [NEW] 代理池配置状态
    pub proxy_pool_manager: Arc<crate::proxy::proxy_pool::ProxyPoolManager>, // [NEW] 暴露代理池管理器供命令调用
    pub only_raw_quota_models: Arc<tokio::sync::RwLock<bool>>,
}

impl AxumServer {
    pub async fn update_only_raw_quota_models(&self, only_raw: bool) {
        let mut r = self.only_raw_quota_models.write().await;
        *r = only_raw;
        tracing::debug!("only_raw_quota_models 已更新: {}", only_raw);
    }

    pub async fn update_mapping(&self, config: &crate::proxy::config::ProxyConfig) {
        {
            let mut m = self.custom_mapping.write().await;
            *m = config.custom_mapping.clone();
        }
        tracing::debug!("模型映射 (Custom) 已全量热更新");
    }

    /// 更新代理配置
    pub async fn update_proxy(&self, new_config: crate::proxy::config::UpstreamProxyConfig) {
        {
            let mut proxy = self.proxy_state.write().await;
            *proxy = new_config.clone();
        }
        // [HOT-RELOAD] Rebuild default HTTP client with new upstream proxy
        self.upstream.rebuild_default_client(Some(new_config)).await;
        // Stale per-proxy clients may also be affected (e.g. fallback path)
        self.upstream.clear_client_cache();
        // 全局共享客户端（token 刷新 / 配额刷新 / 项目解析 / zai / MCP 等）同样是按
        // 构建时的代理配置定型的，必须一并失效，否则会带着旧代理继续跑。
        crate::utils::http::invalidate_shared_clients();
        tracing::info!("Upstream proxy config hot-reloaded");
    }

    /// 更新代理池配置
    pub async fn update_proxy_pool(&self, new_config: crate::proxy::config::ProxyPoolConfig) {
        {
            let mut pool = self.proxy_pool_state.write().await;
            *pool = new_config;
        }
        // [HOT-RELOAD] Re-sync in-memory account↔proxy bindings from the new config
        self.proxy_pool_manager.sync_bindings_from_config().await;
        // [HOT-RELOAD] Drop cached per-proxy HTTP clients so they rebuild with new URLs/credentials
        self.upstream.clear_client_cache();
        tracing::info!("Proxy pool config hot-reloaded");
    }

    pub async fn update_security(&self, config: &crate::proxy::config::ProxyConfig) {
        let mut sec = self.security_state.write().await;
        *sec = crate::proxy::ProxySecurityConfig::from_proxy_config(config);
        tracing::info!("反代服务安全配置已热更新");
    }

    pub async fn update_experimental(&self, config: &crate::proxy::config::ProxyConfig) {
        let mut exp = self.experimental.write().await;
        *exp = config.experimental.clone();
        drop(exp);
        crate::proxy::config::set_request_type_mode(&config.experimental.request_type_mode);
        crate::proxy::config::set_auto_ban_probe_on_quota(
            config.experimental.auto_ban_probe_on_quota,
        );
        tracing::info!("实验性配置已热更新");
    }

    pub async fn update_debug_logging(&self, config: &crate::proxy::config::ProxyConfig) {
        let mut dbg_cfg = self.debug_logging.write().await;
        *dbg_cfg = config.debug_logging.clone();
        tracing::info!("调试日志配置已热更新");
    }

    pub async fn update_user_agent(&self, config: &crate::proxy::config::ProxyConfig) {
        self.upstream
            .set_user_agent_override(config.user_agent_override.clone())
            .await;
        tracing::info!("User-Agent 配置已热更新: {:?}", config.user_agent_override);
    }

    pub fn update_qos_auto_jail(&self, enabled: bool) {
        self.token_manager.set_qos_auto_jail(enabled);
        tracing::info!("QoS 自动限流进小黑屋机制已热更新: enabled={}", enabled);
    }

    pub async fn set_running(&self, running: bool) {
        let mut r = self.is_running.write().await;
        *r = running;
        tracing::info!("反代服务运行状态更新为: {}", running);
    }

    /// 启动 Axum 服务器
    pub async fn start(
        host: String,
        port: u16,
        token_manager: Arc<TokenManager>,
        custom_mapping: std::collections::HashMap<String, String>,
        request_timeout: u64,
        upstream_proxy: crate::proxy::config::UpstreamProxyConfig,
        user_agent_override: Option<String>,
        security_config: crate::proxy::ProxySecurityConfig,
        monitor: Arc<crate::proxy::monitor::ProxyMonitor>,
        experimental_config: crate::proxy::config::ExperimentalConfig,
        debug_logging: crate::proxy::config::DebugLoggingConfig,

        integration: crate::modules::integration::SystemManager,
        cloudflared_state: Arc<crate::commands::cloudflared::CloudflaredState>,
        proxy_pool_config: crate::proxy::config::ProxyPoolConfig, // [NEW]
        only_raw_quota_models: bool,
        image_scheduler_config: crate::proxy::config::ImageSchedulerConfig,
        text_scheduler_config: crate::proxy::config::TextSchedulerConfig,
    ) -> Result<(Self, tokio::task::JoinHandle<()>), String> {
        let custom_mapping_state = Arc::new(tokio::sync::RwLock::new(custom_mapping));
        let proxy_state = Arc::new(tokio::sync::RwLock::new(upstream_proxy.clone()));
        let proxy_pool_manager =
            crate::proxy::proxy_pool::init_or_update_global_proxy_pool(proxy_pool_config).await;
        let proxy_pool_state = proxy_pool_manager.config_state();

        // Start health check loop
        proxy_pool_manager.clone().start_health_check_loop();

        let security_state = Arc::new(RwLock::new(security_config));
        crate::proxy::config::set_request_type_mode(&experimental_config.request_type_mode);
        crate::proxy::config::set_auto_ban_probe_on_quota(
            experimental_config.auto_ban_probe_on_quota,
        );
        let experimental_state = Arc::new(RwLock::new(experimental_config));
        let debug_logging_state = Arc::new(RwLock::new(debug_logging));
        let is_running_state = Arc::new(RwLock::new(false));

        let only_raw_quota_models_state = Arc::new(tokio::sync::RwLock::new(only_raw_quota_models));
        let image_account_ids = token_manager.enabled_account_ids();
        let image_account_count = image_account_ids.len();
        let image_scheduler = build_image_scheduler(
            image_account_ids,
            image_scheduler_config.per_account_concurrency,
        );
        token_manager.register_image_scheduler(&image_scheduler);
        tracing::info!(
            account_count = image_account_count,
            per_account_concurrency = image_scheduler_config.per_account_concurrency,
            capacity = image_scheduler.available_slots(),
            "Image scheduler initialized"
        );

        let text_scheduler =
            crate::proxy::text_scheduler::TextScheduler::new(text_scheduler_config);
        tracing::info!(
            per_account_concurrency = text_scheduler.config().per_account_concurrency,
            per_account_rpm = text_scheduler.config().per_account_rpm,
            per_account_model_rpm = text_scheduler.config().per_account_model_rpm,
            saturation_wait_seconds = text_scheduler.config().saturation_wait_seconds,
            "Text scheduler initialized"
        );

        let state = AppState {
            token_manager: token_manager.clone(),
            custom_mapping: custom_mapping_state.clone(),
            request_timeout,
            upstream_proxy: proxy_state.clone(),
            upstream: {
                let u = Arc::new(crate::proxy::upstream::client::UpstreamClient::new(
                    Some(upstream_proxy.clone()),
                    Some(proxy_pool_manager.clone()),
                ));
                // 初始化 User-Agent 覆盖
                if user_agent_override.is_some() {
                    u.set_user_agent_override(user_agent_override).await;
                }
                u
            },
            monitor: monitor.clone(),
            experimental: experimental_state.clone(),
            debug_logging: debug_logging_state.clone(),
            switching: Arc::new(RwLock::new(false)),
            integration: integration.clone(),
            account_service: Arc::new(crate::modules::account_service::AccountService::new(
                integration.clone(),
            )),
            security: security_state.clone(),
            cloudflared_state: cloudflared_state.clone(),
            is_running: is_running_state.clone(),
            port,
            proxy_pool_state: proxy_pool_state.clone(),
            proxy_pool_manager: proxy_pool_manager.clone(),
            only_raw_quota_models: only_raw_quota_models_state.clone(),
            image_scheduler,
            text_scheduler,
        };

        // 构建路由 - 使用新架构的 handlers！
        use crate::proxy::handlers;
        use crate::proxy::middleware::{
            auth_middleware, cors_layer, ip_filter_middleware, monitor_middleware,
            service_status_middleware,
        };
        use crate::proxy::stage_trace::stage_trace_middleware;

        // 1. 构建主 AI 代理路由 (遵循 auth_mode 配置)
        let proxy_routes = Router::new()
            .route("/health", get(health_check_handler))
            .route("/healthz", get(health_check_handler))
            // Version endpoints (vLLM / Hermes / Agent compatibility)
            .route("/version", get(handlers::openai::handle_version))
            .route("/v1/version", get(handlers::openai::handle_version))
            // Props endpoints (llama.cpp / Hermes / Local probe compatibility)
            .route("/props", get(handlers::openai::handle_props))
            .route("/v1/props", get(handlers::openai::handle_props))
            // OpenAI Protocol (Chat & Universal Models)
            .route("/v1/quota", get(handlers::quota::handle_get_quota))
            .route("/v1/models", get(handlers::openai::handle_list_models))
            .route(
                "/v1/models/:model",
                get(handlers::openai::handle_retrieve_model),
            )
            .route(
                "/v1/model/:model",
                get(handlers::openai::handle_retrieve_model),
            )
            .route(
                "/v1/chat/completions",
                post(handlers::openai::handle_chat_completions),
            )
            .route(
                "/v1/completions",
                post(handlers::openai::handle_completions),
            )
            // Responses Protocol (Codex / Responses)
            .route(
                "/v1/responses",
                post(handlers::openai::handle_completions)
                    .get(handlers::openai::handle_responses_websocket),
            ) // 兼容 Codex CLI
            .route("/responses", post(handlers::openai::handle_completions))
            .route(
                "/responses/compact",
                post(handlers::openai::handle_completions),
            )
            .route(
                "/v1/responses/models",
                get(handlers::openai::handle_list_models),
            )
            .route(
                "/v1/responses/models/:model",
                get(handlers::openai::handle_retrieve_model),
            )
            .route(
                "/responses/models",
                get(handlers::openai::handle_list_models),
            )
            .route(
                "/responses/models/:model",
                get(handlers::openai::handle_retrieve_model),
            )
            .route(
                "/v1/images/generations",
                post(handlers::openai::handle_images_generations),
            ) // 图像生成 API
            .route(
                "/v1/images/edits",
                post(handlers::openai::handle_images_edits),
            ) // 图像编辑 API
            .route(
                "/v1/audio/transcriptions",
                post(handlers::audio::handle_audio_transcription),
            ) // 音频转录 API
            // Claude Protocol
            .route("/v1/messages", post(handlers::claude::handle_messages))
            .route(
                "/v1/messages/count_tokens",
                post(handlers::claude::handle_count_tokens),
            )
            .route(
                "/v1/models/claude",
                get(handlers::claude::handle_list_models),
            )
            .route(
                "/v1/models/claude/:model",
                get(handlers::claude::handle_retrieve_model),
            )
            // Gemini Protocol (Native)
            .route("/v1beta/models", get(handlers::gemini::handle_list_models))
            // Handle both GET (get info) and POST (generateContent with colon) at the same route
            .route(
                "/v1beta/models/:model",
                get(handlers::gemini::handle_get_model).post(handlers::gemini::handle_generate),
            )
            .route(
                "/v1beta/models/:model/countTokens",
                post(handlers::gemini::handle_count_tokens),
            ) // Specific route priority
            .route(
                "/v1/models/detect",
                post(handlers::common::handle_detect_model),
            )
            .route("/internal/warmup", post(handlers::warmup::handle_warmup)) // 内部预热端点
            .route("/v1/api/event_logging/batch", post(silent_ok_handler))
            .route("/v1/api/event_logging", post(silent_ok_handler))
            .route(
                "/v1/thinking/end",
                post(handlers::thinking::handle_end_session),
            )
            .route(
                "/v1/thinking/sessions/:session_id",
                axum::routing::get(handlers::thinking::handle_session_stats)
                    .delete(handlers::thinking::handle_delete_session),
            )
            // 应用 AI 服务特定的层
            // 注意：Axum layer 执行顺序是从下往上（洋葱模型）
            // 请求: ip_filter -> auth -> decompression -> monitor -> handler
            // 响应: handler -> monitor -> decompression -> auth -> ip_filter
            // monitor 需要在 auth 之后执行才能获取 UserTokenIdentity
            // decompression 置于 auth 之后可防止未鉴权的大体积解压缩炸弹攻击，同时置于 monitor 之前确保审计层获得真实解码请求文本与模型字段
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                monitor_middleware,
            ))
            .layer(tower_http::decompression::RequestDecompressionLayer::new())
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                auth_middleware,
            ))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                ip_filter_middleware,
            ))
            // 阶段时间线中间件置于最外层：确保鉴权/IP 拦截也会留下“请求到过网关”的痕迹，
            // 且客户端中途断开时由 Drop 守卫落一条 canceled 到 error.log。
            .layer(axum::middleware::from_fn(stage_trace_middleware));

        let admin_routes = Self::build_admin_routes(&state);

        // 3. 整合并应用全局层
        // 从环境变量读取 body 大小限制，默认 256MB
        let max_body_size = resolve_max_body_size();
        tracing::info!("请求体大小限制: {} MB", max_body_size / 1024 / 1024);

        let app = Router::new()
            .nest("/api", admin_routes)
            .merge(proxy_routes)
            // 公开路由 (无需鉴权)
            .route("/auth/callback", get(handle_oauth_callback))
            // 应用全局监控与状态层 (外层)
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                service_status_middleware,
            ))
            .layer(cors_layer())
            .layer(DefaultBodyLimit::max(max_body_size)) // 放宽 body 大小限制
            .with_state(state.clone());

        // 静态文件托管 (用于 Headless/Docker 模式，可通过 ABV_DISABLE_WEB 显式关闭)
        let disable_web = std::env::var("ABV_DISABLE_WEB")
            .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
            .unwrap_or(false);

        let app = if disable_web {
            tracing::info!("Web 管理控制台已通过配置或入参关闭 (Pure-Proxy 纯代理模式)");
            app
        } else {
            let dist_path = resolve_static_dist_path();
            if let Some(path_buf) = dist_path {
                let path_str = path_buf.to_string_lossy().to_string();
                tracing::info!("正在托管静态资源: {}", path_str);
                app.fallback_service(tower_http::services::ServeDir::new(&path_buf).fallback(
                    tower_http::services::ServeFile::new(path_buf.join("index.html")),
                ))
            } else {
                tracing::warn!("未找到前端静态资源目录 (dist)，Web 仪表盘静态托管未激活");
                app
            }
        };

        // 绑定地址（使用 socket2 开启 SO_REUSEADDR，通配地址自动开启 IPv6/IPv4 双栈支持）
        let listener = bind_tcp_listener(&host, port)?;
        let display_host = if host == "0.0.0.0" || host == "::" || host == "[::]" {
            "0.0.0.0 / [::] (IPv4/IPv6 Dual-Stack)".to_string()
        } else if host.contains(':') && !host.starts_with('[') {
            format!("[{}]", host)
        } else {
            host.to_string()
        };
        tracing::info!("反代服务器启动在 http://{}:{}", display_host, port);

        // 创建统一取消令牌
        let cancel_token = tokio_util::sync::CancellationToken::new();

        let server_instance = Self {
            cancel_token: cancel_token.clone(),
            custom_mapping: custom_mapping_state.clone(),
            proxy_state,
            upstream: state.upstream.clone(),
            security_state,
            experimental: experimental_state.clone(),
            debug_logging: debug_logging_state.clone(),
            cloudflared_state,
            is_running: is_running_state,
            host,
            port,
            token_manager: token_manager.clone(),
            proxy_pool_state,
            proxy_pool_manager,
            only_raw_quota_models: only_raw_quota_models_state,
        };

        let server_cancel_token = cancel_token.clone();
        // 在新任务中启动服务器
        let handle = tokio::spawn(async move {
            use hyper::server::conn::http1;
            use hyper_util::rt::TokioIo;
            use hyper_util::service::TowerToHyperService;

            loop {
                tokio::select! {
                    _ = server_cancel_token.cancelled() => {
                        tracing::info!("反代服务器收到终止信号，停止监听并释放端口");
                        break;
                    }
                    res = listener.accept() => {
                        match res {
                            Ok((stream, remote_addr)) => {
                                let io = TokioIo::new(stream);

                                // 若为 IPv4 映射的 IPv6 地址 (如 ::ffff:192.168.1.1)，将其规范化为原生 IPv4 地址
                                let normalized_remote_addr = match remote_addr {
                                    std::net::SocketAddr::V6(v6_addr) => {
                                        if let Some(v4) = v6_addr.ip().to_ipv4_mapped() {
                                            std::net::SocketAddr::V4(std::net::SocketAddrV4::new(v4, v6_addr.port()))
                                        } else {
                                            std::net::SocketAddr::V6(v6_addr)
                                        }
                                    }
                                    v4_addr => v4_addr,
                                };

                                // 注入 ConnectInfo (用于获取真实 IP)
                                use tower::ServiceExt;
                                use hyper::body::Incoming;
                                let app_with_info = app.clone().map_request(move |mut req: axum::http::Request<Incoming>| {
                                    req.extensions_mut().insert(axum::extract::ConnectInfo(normalized_remote_addr));
                                    req
                                });

                                let service = TowerToHyperService::new(app_with_info);
                                let conn_cancel_token = server_cancel_token.clone();

                                tokio::task::spawn(async move {
                                    let conn = http1::Builder::new()
                                        .serve_connection(io, service)
                                        .with_upgrades();
                                    tokio::pin!(conn);

                                    tokio::select! {
                                        res = conn.as_mut() => {
                                            if let Err(err) = res {
                                                debug!("连接处理结束或出错: {:?}", err);
                                            }
                                        }
                                        _ = conn_cancel_token.cancelled() => {
                                            // 收到全局关闭通知，通知 Hyper 优雅终止连接
                                            conn.as_mut().graceful_shutdown();
                                            // 给予请求最多 500ms 缓冲，超时后自动强行断开并关闭底层套接字
                                            let _ = tokio::time::timeout(std::time::Duration::from_millis(500), conn).await;
                                        }
                                    }
                                });
                            }
                            Err(e) => {
                                if server_cancel_token.is_cancelled() {
                                    break;
                                }
                                error!("接收连接失败: {:?}", e);
                            }
                        }
                    }
                }
            }
        });

        Ok((server_instance, handle))
    }

    /// 停止服务器
    fn build_admin_routes(state: &AppState) -> Router<AppState> {
        use crate::proxy::middleware::{admin_auth_middleware, ip_filter_middleware};
        // 2. 构建管理 API (强制鉴权)
        Router::new()
            .route("/health", get(admin_health_check_handler))
            .route(
                "/accounts",
                get(admin_list_accounts).post(admin_add_account),
            )
            .route("/accounts/unreadable", get(admin_list_unreadable_accounts))
            .route("/accounts/current", get(admin_get_current_account))
            .route("/accounts/switch", post(admin_switch_account))
            .route("/accounts/refresh", post(admin_refresh_all_quotas))
            .route("/accounts/:accountId", delete(admin_delete_account))
            .route(
                "/accounts/:accountId/release-qos",
                post(admin_release_account_qos_jail),
            )
            .route("/accounts/:accountId/bind-device", post(admin_bind_device))
            .route(
                "/accounts/:accountId/device-profiles",
                get(admin_get_device_profiles),
            )
            .route(
                "/accounts/:accountId/device-versions",
                get(admin_list_device_versions),
            )
            .route(
                "/accounts/device-preview",
                post(admin_preview_generate_profile),
            )
            .route(
                "/accounts/:accountId/bind-device-profile",
                post(admin_bind_device_profile_with_profile),
            )
            .route(
                "/accounts/restore-original",
                post(admin_restore_original_device),
            )
            .route(
                "/accounts/:accountId/device-versions/:versionId/restore",
                post(admin_restore_device_version),
            )
            .route(
                "/accounts/:accountId/device-versions/:versionId",
                delete(admin_delete_device_version),
            )
            .route("/accounts/import/v1", post(admin_import_v1_accounts))
            .route("/accounts/import/db", post(admin_import_from_db))
            .route("/accounts/import/db-custom", post(admin_import_custom_db))
            .route("/accounts/sync/db", post(admin_sync_account_from_db))
            .route("/stats/summary", get(admin_get_token_stats_summary))
            .route("/stats/minute", get(admin_get_token_stats_minute))
            .route("/stats/hourly", get(admin_get_token_stats_hourly))
            .route("/stats/daily", get(admin_get_token_stats_daily))
            .route("/stats/weekly", get(admin_get_token_stats_weekly))
            .route("/stats/accounts", get(admin_get_token_stats_by_account))
            .route("/stats/models", get(admin_get_token_stats_by_model))
            .route("/config", get(admin_get_config).post(admin_save_config))
            .route("/proxy/cli/status", post(admin_get_cli_sync_status))
            .route("/proxy/cli/sync", post(admin_execute_cli_sync))
            .route("/proxy/cli/restore", post(admin_execute_cli_restore))
            .route("/proxy/cli/config", post(admin_get_cli_config_content))
            .route(
                "/proxy/opencode/status",
                post(admin_get_opencode_sync_status),
            )
            .route(
                "/proxy/opencode/providers",
                get(admin_get_opencode_providers),
            )
            .route("/proxy/opencode/sync", post(admin_execute_opencode_sync))
            .route(
                "/proxy/opencode/openai-sync",
                post(admin_execute_opencode_openai_sync),
            )
            .route(
                "/proxy/opencode/remove-provider",
                post(admin_execute_opencode_remove_provider),
            )
            .route(
                "/proxy/opencode/restore",
                post(admin_execute_opencode_restore),
            )
            .route("/proxy/opencode/clear", post(admin_execute_opencode_clear))
            .route(
                "/proxy/opencode/config",
                post(admin_get_opencode_config_content),
            )
            .route("/proxy/opencode/families", get(admin_get_opencode_families))
            .route("/proxy/hermes/status", post(admin_get_hermes_sync_status))
            .route("/proxy/hermes/sync", post(admin_execute_hermes_sync))
            .route("/proxy/hermes/restore", post(admin_execute_hermes_restore))
            .route("/proxy/hermes/clear", post(admin_execute_hermes_clear))
            .route(
                "/proxy/hermes/config",
                post(admin_get_hermes_config_content),
            )
            .route(
                "/proxy/openclaw/status",
                post(admin_get_openclaw_sync_status),
            )
            .route("/proxy/openclaw/sync", post(admin_execute_openclaw_sync))
            .route(
                "/proxy/openclaw/restore",
                post(admin_execute_openclaw_restore),
            )
            .route("/proxy/openclaw/clear", post(admin_execute_openclaw_clear))
            .route(
                "/proxy/openclaw/config",
                post(admin_get_openclaw_config_content),
            )
            .route("/proxy/droid/status", post(admin_get_droid_sync_status))
            .route("/proxy/droid/sync", post(admin_execute_droid_sync))
            .route("/proxy/droid/restore", post(admin_execute_droid_restore))
            .route("/proxy/droid/config", post(admin_get_droid_config_content))
            .route("/proxy/status", get(admin_get_proxy_status))
            .route("/proxy/pool/config", get(admin_get_proxy_pool_config))
            .route("/proxy/pool/bindings", get(admin_get_all_account_bindings))
            .route("/proxy/pool/bind", post(admin_bind_account_proxy))
            .route("/proxy/pool/unbind", post(admin_unbind_account_proxy))
            .route(
                "/proxy/pool/binding/:accountId",
                get(admin_get_account_proxy_binding),
            )
            .route(
                "/proxy/health-check/trigger",
                post(admin_trigger_proxy_health_check),
            )
            .route("/proxy/start", post(admin_start_proxy_service))
            .route("/proxy/stop", post(admin_stop_proxy_service))
            .route("/proxy/mapping", post(admin_update_model_mapping))
            .route("/proxy/api-key/generate", post(admin_generate_api_key))
            .route(
                "/proxy/session-bindings/clear",
                post(admin_clear_proxy_session_bindings),
            )
            .route(
                "/proxy/pedal-mode",
                get(admin_get_pedal_mode_state)
                    .post(admin_save_pedal_mode_state)
                    .delete(admin_clear_pedal_mode_state),
            )
            .route("/proxy/rate-limits", delete(admin_clear_all_rate_limits))
            .route(
                "/proxy/rate-limits/:accountId",
                delete(admin_clear_rate_limit),
            )
            .route(
                "/proxy/preferred-account",
                get(admin_get_preferred_account).post(admin_set_preferred_account),
            )
            .route("/accounts/oauth/prepare", post(admin_prepare_oauth_url))
            .route("/accounts/oauth/start", post(admin_start_oauth_login))
            .route("/accounts/oauth/complete", post(admin_complete_oauth_login))
            .route("/accounts/oauth/cancel", post(admin_cancel_oauth_login))
            .route("/accounts/oauth/submit-code", post(admin_submit_oauth_code))
            .route("/accounts/oauth/clients", get(admin_list_oauth_clients))
            .route(
                "/accounts/oauth/client",
                get(admin_get_active_oauth_client).post(admin_set_active_oauth_client),
            )
            .route(
                "/proxy/monitor/toggle",
                post(admin_set_proxy_monitor_enabled),
            )
            .route(
                "/proxy/monitor/health-logs/toggle",
                post(admin_set_proxy_capture_health_logs),
            )
            .route(
                "/proxy/cloudflared/status",
                get(admin_cloudflared_get_status),
            )
            .route(
                "/proxy/cloudflared/install",
                post(admin_cloudflared_install),
            )
            .route("/proxy/cloudflared/start", post(admin_cloudflared_start))
            .route("/proxy/cloudflared/stop", post(admin_cloudflared_stop))
            .route("/system/open-folder", post(admin_open_folder))
            .route("/proxy/stats", get(admin_get_proxy_stats))
            .route("/proxy/test-model", post(admin_test_model))
            .route("/logs", get(admin_get_proxy_logs_filtered))
            .route("/logs/count", get(admin_get_proxy_logs_count_filtered))
            .route("/logs/disk-size", get(admin_get_proxy_db_disk_size))
            .route("/logs/clear", post(admin_clear_proxy_logs))
            .route(
                "/proxy/thinking-store/clear",
                post(admin_clear_thinking_store),
            )
            .route(
                "/proxy/thinking-store/count",
                get(admin_get_thinking_store_count),
            )
            .route(
                "/proxy/signature-cache/stats",
                get(admin_get_signature_cache_stats),
            )
            .route(
                "/proxy/signature-cache/clear",
                post(admin_clear_signature_cache),
            )
            .route("/logs/:logId", get(admin_get_proxy_log_detail))
            // Debug Console (Log Bridge)
            .route("/debug/enable", post(admin_enable_debug_console))
            .route("/debug/disable", post(admin_disable_debug_console))
            .route("/debug/enabled", get(admin_is_debug_console_enabled))
            .route("/debug/files/usage", get(admin_get_debug_file_usage))
            .route("/debug/files", delete(admin_clear_debug_files))
            .route("/debug/logs", get(admin_get_debug_console_logs))
            .route("/debug/logs/clear", post(admin_clear_debug_console_logs))
            .route("/stats/token/clear", post(admin_clear_token_stats))
            .route("/stats/token/local", get(admin_get_local_recorded_usage))
            .route("/stats/token/minute", get(admin_get_token_stats_minute))
            .route("/stats/token/hourly", get(admin_get_token_stats_hourly))
            .route("/stats/token/daily", get(admin_get_token_stats_daily))
            .route("/stats/token/weekly", get(admin_get_token_stats_weekly))
            .route(
                "/stats/token/by-account",
                get(admin_get_token_stats_by_account),
            )
            .route("/stats/token/summary", get(admin_get_token_stats_summary))
            .route("/stats/token/by-model", get(admin_get_token_stats_by_model))
            .route(
                "/stats/token/model-trend/minute",
                get(admin_get_token_stats_model_trend_minute),
            )
            .route(
                "/stats/token/model-trend/hourly",
                get(admin_get_token_stats_model_trend_hourly),
            )
            .route(
                "/stats/token/model-trend/daily",
                get(admin_get_token_stats_model_trend_daily),
            )
            .route(
                "/stats/token/account-trend/minute",
                get(admin_get_token_stats_account_trend_minute),
            )
            .route(
                "/stats/token/account-trend/hourly",
                get(admin_get_token_stats_account_trend_hourly),
            )
            .route(
                "/stats/token/account-trend/daily",
                get(admin_get_token_stats_account_trend_daily),
            )
            .route("/accounts/bulk-delete", post(admin_delete_accounts))
            .route("/accounts/batch-import", post(admin_batch_import_accounts))
            .route("/accounts/export", post(admin_export_accounts))
            .route("/accounts/reorder", post(admin_reorder_accounts))
            .route("/accounts/:accountId/quota", get(admin_fetch_account_quota))
            .route(
                "/accounts/:accountId/toggle-proxy",
                post(admin_toggle_proxy_status),
            )
            .route(
                "/accounts/:accountId/clear-forbidden",
                post(admin_clear_account_forbidden),
            )
            .route(
                "/accounts/:accountId/remove-forbidden-model",
                post(admin_remove_account_forbidden_model),
            )
            .route("/accounts/warmup", post(admin_warm_up_all_accounts))
            .route("/accounts/:accountId/warmup", post(admin_warm_up_account))
            .route(
                "/accounts/:accountId/priority",
                post(admin_update_account_priority),
            )
            .route(
                "/accounts/:accountId/project-id",
                post(admin_update_account_project_id),
            )
            .route(
                "/accounts/:accountId/auto-fetch-project-id",
                post(admin_auto_fetch_account_project_id),
            )
            .route(
                "/accounts/:accountId/label",
                post(admin_update_account_label),
            )
            .route(
                "/system/data-dir",
                get(admin_get_data_dir_path).post(admin_set_data_dir),
            )
            .route(
                "/system/error-log-path",
                get(admin_get_internal_error_log_path),
            )
            .route(
                "/system/error-log-size",
                get(admin_get_internal_error_log_disk_size),
            )
            .route("/system/updates/settings", get(admin_get_update_settings))
            .route(
                "/system/updates/check-status",
                get(admin_should_check_updates),
            )
            .route("/system/updates/check", post(admin_check_for_updates))
            .route("/system/updates/touch", post(admin_update_last_check_time))
            .route("/system/updates/save", post(admin_save_update_settings))
            .route("/system/hub/fingerprint", get(admin_get_hub_fingerprint))
            .route("/system/hub/check-update", get(admin_check_hub_update))
            .route(
                "/system/hub/detect-fingerprint",
                post(admin_detect_remote_hub_fingerprint),
            )
            .route(
                "/system/timeouts/effective-first-byte",
                get(admin_get_effective_first_byte_timeouts),
            )
            .route(
                "/system/timeouts/effective-upload",
                get(admin_get_effective_upload_timeouts),
            )
            .route(
                "/system/autostart/status",
                get(admin_is_auto_launch_enabled),
            )
            .route("/system/autostart/toggle", post(admin_toggle_auto_launch))
            .route("/system/antigravity/path", get(admin_get_antigravity_path))
            .route("/system/antigravity/args", get(admin_get_antigravity_args))
            .route("/system/cache/clear", post(admin_clear_antigravity_cache))
            .route(
                "/system/cache/paths",
                get(admin_get_antigravity_cache_paths),
            )
            .route("/system/logs/clear-cache", post(admin_clear_log_cache))
            .route("/system/memory", get(admin_get_system_memory))
            .route("/system/memory/trim", post(admin_trim_system_memory))
            // Security / IP Monitoring
            .route("/security/logs", get(admin_get_ip_access_logs))
            .route("/security/logs/clear", post(admin_clear_ip_access_logs))
            .route("/security/stats", get(admin_get_ip_stats))
            .route("/security/token-stats", get(admin_get_ip_token_stats)) // For IP Token usage
            .route(
                "/security/blacklist",
                get(admin_get_ip_blacklist)
                    .post(admin_add_ip_to_blacklist)
                    .delete(admin_remove_ip_from_blacklist),
            )
            .route("/security/blacklist/clear", post(admin_clear_ip_blacklist))
            .route(
                "/security/blacklist/check",
                get(admin_check_ip_in_blacklist),
            )
            .route(
                "/security/whitelist",
                get(admin_get_ip_whitelist)
                    .post(admin_add_ip_to_whitelist)
                    .delete(admin_remove_ip_from_whitelist),
            )
            .route("/security/whitelist/clear", post(admin_clear_ip_whitelist))
            .route(
                "/security/whitelist/check",
                get(admin_check_ip_in_whitelist),
            )
            .route(
                "/security/config",
                get(admin_get_security_config).post(admin_update_security_config),
            )
            // User Tokens
            .route(
                "/user-tokens",
                get(admin_list_user_tokens).post(admin_create_user_token),
            )
            .route("/user-tokens/summary", get(admin_get_user_token_summary))
            .route("/user-tokens/ranking", get(admin_get_user_tokens_ranking))
            .route("/user-tokens/:id/renew", post(admin_renew_user_token))
            .route("/user-tokens/:id/stats", get(admin_get_user_token_stats))
            .route(
                "/user-tokens/:id",
                delete(admin_delete_user_token).patch(admin_update_user_token),
            )
            // OAuth (Web) - Admin 接口
            .route("/auth/url", get(admin_prepare_oauth_url_web))
            // 应用管理特定鉴权层与 IP 黑白名单层 (洋葱模型外层先经过 ip_filter)
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                admin_auth_middleware,
            ))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                ip_filter_middleware,
            ))
    }

    pub fn stop(&self) {
        self.cancel_token.cancel();
        self.proxy_pool_manager.stop_health_check_loop();
        tracing::info!("Axum server 停止信号已发送");
    }

    /// 仅停止当前监听任务，保留共享的全局代理池健康检查后台任务
    pub fn stop_listener_only(&self) {
        self.cancel_token.cancel();
        tracing::info!("Axum server 监听已停止（保留全局代理池健康检查循环）");
    }

    /// 检查服务器是否已被停止
    pub fn is_stopped(&self) -> bool {
        self.cancel_token.is_cancelled()
    }
}

/// 绑定单个地址（IPv4 或指定 IPv6 专用）
fn bind_single_socket(
    socket_addr: std::net::SocketAddr,
) -> Result<tokio::net::TcpListener, String> {
    let domain = if socket_addr.is_ipv6() {
        socket2::Domain::IPV6
    } else {
        socket2::Domain::IPV4
    };

    let socket = socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))
        .map_err(|e| format!("创建套接字失败 ({}): {}", socket_addr, e))?;

    // 在 Windows 和 Unix 上开启地址复用，避免在服务重启或连接处于 TIME_WAIT 状态时报 10048 端口占用
    let _ = socket.set_reuse_address(true);

    #[cfg(unix)]
    let _ = socket.set_reuse_port(true);

    socket
        .set_nonblocking(true)
        .map_err(|e| format!("设置非阻塞模式失败 ({}): {}", socket_addr, e))?;

    socket
        .bind(&socket_addr.into())
        .map_err(|e| format!("地址 {} 绑定失败: {}", socket_addr, e))?;

    socket
        .listen(1024)
        .map_err(|e| format!("监听地址 {} 失败: {}", socket_addr, e))?;

    let std_listener: std::net::TcpListener = socket.into();
    tokio::net::TcpListener::from_std(std_listener)
        .map_err(|e| format!("转换为 Tokio TcpListener 失败 ({}): {}", socket_addr, e))
}

/// 绑定 IPv6 / IPv4 双栈通配监听器 ([::]:port)，实现单套接字同时接收 IPv6 与 IPv4 客户端连接
fn bind_dual_stack_socket(port: u16) -> Result<tokio::net::TcpListener, String> {
    use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};

    let socket = socket2::Socket::new(
        socket2::Domain::IPV6,
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )
    .map_err(|e| format!("创建 IPv6 双栈套接字失败: {}", e))?;

    // 关键：Windows 默认 only_v6 为 true，必须显式设为 false 才能同时监听 IPv4
    if let Err(e) = socket.set_only_v6(false) {
        return Err(format!("开启双栈支持失败 (set_only_v6(false)): {}", e));
    }

    let _ = socket.set_reuse_address(true);

    #[cfg(unix)]
    let _ = socket.set_reuse_port(true);

    socket
        .set_nonblocking(true)
        .map_err(|e| format!("设置非阻塞模式失败: {}", e))?;

    let addr = SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0));
    socket
        .bind(&addr.into())
        .map_err(|e| format!("双栈地址 [::]:{} 绑定失败: {}", port, e))?;

    socket
        .listen(1024)
        .map_err(|e| format!("双栈监听 [::]:{} 失败: {}", port, e))?;

    let std_listener: std::net::TcpListener = socket.into();
    tokio::net::TcpListener::from_std(std_listener)
        .map_err(|e| format!("转换为 Tokio TcpListener 失败 ([::]:{}): {}", port, e))
}

/// 解析前端静态资源目录，不依赖当前工作目录。
/// 优先级：ABV_DIST_PATH > ./dist > 可执行文件同级 dist > 可执行文件上级 ../share/antigravity/dist
fn resolve_static_dist_path() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("ABV_DIST_PATH") {
        if !p.trim().is_empty() {
            candidates.push(PathBuf::from(p));
        }
    }
    candidates.push(PathBuf::from("dist"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("dist"));
            candidates.push(dir.join("../share/antigravity/dist"));
        }
    }

    candidates
        .into_iter()
        .find(|p| p.join("index.html").is_file())
}

/// 绑定 TCP 监听器（启用地址复用，遇通配地址如 0.0.0.0 / :: 时自动开启 IPv6/IPv4 双栈支持）
fn bind_tcp_listener(host: &str, port: u16) -> Result<tokio::net::TcpListener, String> {
    let clean_host = host.trim_matches('[').trim_matches(']');
    let is_wildcard = clean_host == "0.0.0.0" || clean_host == "::";

    if is_wildcard {
        // 优先尝试以 IPv6 / IPv4 双栈模式绑定 [::]:port
        match bind_dual_stack_socket(port) {
            Ok(listener) => {
                tracing::info!("TCP 监听器就绪: [::]:{} (IPv6 / IPv4 双栈模式)", port);
                return Ok(listener);
            }
            Err(e) => {
                tracing::warn!(
                    "IPv6 双栈监听绑定失败 ({})，正在优雅降级到 IPv4 监听 (0.0.0.0:{})",
                    e,
                    port
                );
            }
        }
        // 优雅降级到 IPv4 0.0.0.0
        let v4_addr =
            std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), port);
        return bind_single_socket(v4_addr);
    }

    // 精确地址绑定 (如 127.0.0.1、::1 或特定网卡 IP)
    use std::net::ToSocketAddrs;
    let addr_str = if clean_host.contains(':') {
        format!("[{}]:{}", clean_host, port)
    } else {
        format!("{}:{}", clean_host, port)
    };
    let socket_addr = addr_str
        .to_socket_addrs()
        .map_err(|e| format!("无法解析地址 {}: {}", addr_str, e))?
        .next()
        .ok_or_else(|| format!("无法解析地址: {}", addr_str))?;

    bind_single_socket(socket_addr)
}

// ===== API 处理器 (旧代码已移除，由 src/proxy/handlers/* 接管) =====

#[derive(Debug, Default, Deserialize)]
struct HealthQuery {
    deep: Option<String>,
}

impl HealthQuery {
    fn is_deep(&self) -> bool {
        self.deep
            .as_deref()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    }
}

#[derive(Debug, Clone, Copy)]
struct DeepHealthSnapshot {
    running: bool,
    locks: bool,
    db: bool,
}

impl DeepHealthSnapshot {
    fn ready(self) -> bool {
        self.running && self.locks && self.db
    }
}

const DEEP_HEALTH_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(3);

static DEEP_HEALTH_CACHE: once_cell::sync::Lazy<
    std::sync::Mutex<Option<(std::time::Instant, DeepHealthSnapshot)>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(None));

static DEEP_HEALTH_REFRESH_GATE: once_cell::sync::Lazy<tokio::sync::Mutex<()>> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(()));

static DEEP_DB_PING_IN_FLIGHT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn shallow_health_response() -> Response {
    Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION")
    }))
    .into_response()
}

fn stopped_shallow_health_response() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({
            "status": "stopped",
            "proxy_running": false,
            "admin_only": true,
            "version": env!("CARGO_PKG_VERSION")
        })),
    )
        .into_response()
}

async fn is_proxy_forwarding_running(state: &AppState) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(500),
        state.is_running.read(),
    )
    .await
    .map(|guard| *guard)
    .unwrap_or(false)
}

async fn is_deep_health_allowed(
    state: &AppState,
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: &axum::http::HeaderMap,
    is_admin_route: bool,
) -> bool {
    let addr = peer.map(|axum::extract::Extension(axum::extract::ConnectInfo(addr))| addr);
    if crate::proxy::middleware::ip_filter::is_unproxied_direct_loopback_parts(addr, headers) {
        return true;
    }
    if is_admin_route {
        if let Ok(security) =
            tokio::time::timeout(std::time::Duration::from_millis(500), state.security.read()).await
        {
            return crate::proxy::middleware::auth::is_admin_headers_authorized(&security, headers);
        }
    }
    false
}

async fn evaluate_deep_health(state: &AppState) -> DeepHealthSnapshot {
    if let Ok(cache) = DEEP_HEALTH_CACHE.lock() {
        if let Some((captured_at, snapshot)) = *cache {
            if captured_at.elapsed() < DEEP_HEALTH_CACHE_TTL {
                return snapshot;
            }
        }
    }

    // Single-flight refresh gate: coalesce concurrent probes so Probe B waits for Probe A's
    // fresh snapshot instead of tripping a spurious 503 or poisoning DEEP_HEALTH_CACHE.
    let Ok(_refresh_guard) = tokio::time::timeout(
        std::time::Duration::from_millis(1200),
        DEEP_HEALTH_REFRESH_GATE.lock(),
    )
    .await
    else {
        return DeepHealthSnapshot {
            running: false,
            locks: false,
            db: false,
        };
    };

    // Double-check cache after acquiring the single-flight gate.
    if let Ok(cache) = DEEP_HEALTH_CACHE.lock() {
        if let Some((captured_at, snapshot)) = *cache {
            if captured_at.elapsed() < DEEP_HEALTH_CACHE_TTL {
                return snapshot;
            }
        }
    }

    let running = is_proxy_forwarding_running(state).await;

    let async_locks_ok = tokio::time::timeout(std::time::Duration::from_millis(500), async {
        let _mapping = state.custom_mapping.read().await;
        let _security = state.security.read().await;
        let _pref = state.token_manager.get_preferred_account().await;
    })
    .await
    .is_ok();
    let catalog_locks_ok = crate::models::official_model::OfficialModelCatalog::try_health_check();
    let locks = async_locks_ok && catalog_locks_ok;

    // Single-flight DB ping: never pile up blocking threads if a prior SQLite probe timed out.
    let (db, db_probe_executed) = if DEEP_DB_PING_IN_FLIGHT
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_ok()
    {
        struct InFlightReset;
        impl Drop for InFlightReset {
            fn drop(&mut self) {
                DEEP_DB_PING_IN_FLIGHT.store(false, std::sync::atomic::Ordering::SeqCst);
            }
        }
        // Construct guard before spawn_blocking so even a dropped/cancelled task clears the flag.
        let reset = InFlightReset;
        let ok = tokio::time::timeout(
            std::time::Duration::from_millis(1000),
            tokio::task::spawn_blocking(move || {
                let _reset = reset;
                crate::modules::proxy_db::ping().is_ok()
            }),
        )
        .await
        .ok()
        .and_then(|res| res.ok())
        .unwrap_or(false);
        (ok, true)
    } else {
        // A prior timed-out blocking ping is still stuck; report degraded without caching.
        (false, false)
    };

    let snapshot = DeepHealthSnapshot { running, locks, db };
    if db_probe_executed {
        if let Ok(mut cache) = DEEP_HEALTH_CACHE.lock() {
            *cache = Some((std::time::Instant::now(), snapshot));
        }
    }
    snapshot
}

async fn handle_health_check(
    state: AppState,
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    query: Option<Query<HealthQuery>>,
    is_admin_route: bool,
) -> Response {
    let want_deep = query.as_ref().is_some_and(|Query(q)| q.is_deep());
    if !want_deep || !is_deep_health_allowed(&state, peer, &headers, is_admin_route).await {
        if !is_admin_route && !is_proxy_forwarding_running(&state).await {
            return stopped_shallow_health_response();
        }
        return shallow_health_response();
    }

    let snapshot = evaluate_deep_health(&state).await;
    let ready = snapshot.ready();
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(serde_json::json!({
            "status": if ready { "ok" } else { "degraded" },
            "version": env!("CARGO_PKG_VERSION"),
            "ready": ready,
            "checks": {
                "running": snapshot.running,
                "locks": snapshot.locks,
                "db": snapshot.db
            }
        })),
    )
        .into_response()
}

/// 公开健康检查处理器（`/health`、`/healthz`；默认浅探针，直连 loopback 可选 `?deep=1`）
async fn health_check_handler(
    State(state): State<AppState>,
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    query: Option<Query<HealthQuery>>,
) -> Response {
    handle_health_check(state, peer, headers, query, false).await
}

/// 管理端健康检查处理器（`/api/health`；直连 loopback 或合法管理员凭据支持 `?deep=1`）
async fn admin_health_check_handler(
    State(state): State<AppState>,
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    query: Option<Query<HealthQuery>>,
) -> Response {
    handle_health_check(state, peer, headers, query, true).await
}

/// 静默成功处理器 (用于拦截遥测日志等)
async fn silent_ok_handler() -> Response {
    StatusCode::OK.into_response()
}

// ============================================================================
// [PHASE 1] 整合后的 Admin Handlers
// ============================================================================

// [整合清理] 旧模型定义与映射器已上移

async fn admin_list_unreadable_accounts(
) -> Result<Json<Vec<crate::modules::account::UnreadableAccount>>, (StatusCode, Json<ErrorResponse>)>
{
    let accounts = tokio::task::spawn_blocking(crate::modules::account::list_unreadable_accounts)
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: error.to_string(),
                }),
            )
        })?
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error }),
            )
        })?;
    Ok(Json(accounts))
}

async fn admin_list_accounts(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let accounts = state.account_service.list_accounts().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    let current_id = state.account_service.get_current_id().ok().flatten();

    let account_responses: Vec<AccountResponse> = accounts
        .into_iter()
        .map(|acc| {
            let is_current = current_id.as_ref().map(|id| id == &acc.id).unwrap_or(false);
            let quota = acc.quota.map(|q| QuotaResponse {
                models: q
                    .models
                    .into_iter()
                    .map(|m| ModelQuota {
                        name: m.name,
                        percentage: m.percentage,
                        reset_time: m.reset_time,
                    })
                    .collect(),
                last_updated: q.last_updated,
                raw_tier: q.raw_tier,
                subscription_tier: q.subscription_tier,
                is_forbidden: q.is_forbidden,
                quota_groups: q
                    .quota_groups
                    .map(|groups| groups.iter().map(quota_group_to_dto).collect()),
            });

            let qos_state = state.token_manager.qos_guardian.get_state(&acc.id);
            let qos_status = match qos_state {
                crate::proxy::qos_guardian::AccountQoSState::Suspicious { .. } => {
                    Some("suspicious".to_string())
                }
                crate::proxy::qos_guardian::AccountQoSState::Jailed { .. } => {
                    Some("jailed".to_string())
                }
                crate::proxy::qos_guardian::AccountQoSState::Probing { .. } => {
                    Some("probing".to_string())
                }
                crate::proxy::qos_guardian::AccountQoSState::HalfOpen { .. } => {
                    Some("half_open".to_string())
                }
                crate::proxy::qos_guardian::AccountQoSState::Healthy => None,
            };
            let qos_reset_seconds = state
                .token_manager
                .qos_guardian
                .get_jailed_remaining_seconds(&acc.id);

            AccountResponse {
                oauth_channels: oauth_channels(&acc.token),
                id: acc.id,
                email: acc.email,
                name: acc.name,
                priority: acc.priority,
                model_priorities: acc.model_priorities,
                custom_label: acc.custom_label,
                model_access: acc.model_access,
                is_current,
                disabled: acc.disabled,
                disabled_reason: acc.disabled_reason,
                disabled_at: acc.disabled_at,
                proxy_disabled: acc.proxy_disabled,
                proxy_disabled_reason: acc.proxy_disabled_reason,
                proxy_disabled_at: acc.proxy_disabled_at,
                protected_models: acc.protected_models.into_iter().collect(),
                forbidden_models: acc.forbidden_models.into_iter().collect(),
                live_limited_models: acc.live_limited_models,
                validation_blocked: acc.validation_blocked,
                validation_blocked_until: acc.validation_blocked_until,
                validation_blocked_reason: acc.validation_blocked_reason,
                validation_url: acc.validation_url,
                banned: acc.banned,
                banned_code: acc.banned_code,
                banned_reason: acc.banned_reason,
                banned_at: acc.banned_at,
                ban_appeal_url: acc.ban_appeal_url,
                quota,
                device_bound: acc.device_profile.is_some(),
                last_used: acc.last_used,
                qos_status,
                qos_reset_seconds,
            }
        })
        .collect();

    Ok(Json(AccountListResponse {
        current_account_id: current_id,
        accounts: account_responses,
    }))
}

/// Export accounts with refresh tokens (for backup/migration)
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportAccountsRequest {
    account_ids: Vec<String>,
}

async fn admin_export_accounts(
    State(_state): State<AppState>,
    Json(payload): Json<ExportAccountsRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let response = account::export_accounts_by_ids(&payload.account_ids).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    Ok(Json(response))
}

async fn admin_get_current_account(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let current_id = state.account_service.get_current_id().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    let response = if let Some(id) = current_id {
        let acc = account::load_account(&id).ok();
        acc.map(|acc| {
            let quota = acc.quota.map(|q| QuotaResponse {
                models: q
                    .models
                    .into_iter()
                    .map(|m| ModelQuota {
                        name: m.name,
                        percentage: m.percentage,
                        reset_time: m.reset_time,
                    })
                    .collect(),
                last_updated: q.last_updated,
                raw_tier: q.raw_tier,
                subscription_tier: q.subscription_tier,
                is_forbidden: q.is_forbidden,
                quota_groups: q
                    .quota_groups
                    .map(|groups| groups.iter().map(quota_group_to_dto).collect()),
            });

            let qos_state = state.token_manager.qos_guardian.get_state(&acc.id);
            let qos_status = match qos_state {
                crate::proxy::qos_guardian::AccountQoSState::Suspicious { .. } => {
                    Some("suspicious".to_string())
                }
                crate::proxy::qos_guardian::AccountQoSState::Jailed { .. } => {
                    Some("jailed".to_string())
                }
                crate::proxy::qos_guardian::AccountQoSState::Probing { .. } => {
                    Some("probing".to_string())
                }
                crate::proxy::qos_guardian::AccountQoSState::HalfOpen { .. } => {
                    Some("half_open".to_string())
                }
                crate::proxy::qos_guardian::AccountQoSState::Healthy => None,
            };
            let qos_reset_seconds = state
                .token_manager
                .qos_guardian
                .get_jailed_remaining_seconds(&acc.id);

            AccountResponse {
                oauth_channels: oauth_channels(&acc.token),
                id: acc.id,
                email: acc.email,
                name: acc.name,
                priority: acc.priority,
                model_priorities: acc.model_priorities,
                custom_label: acc.custom_label,
                model_access: acc.model_access,
                is_current: true,
                disabled: acc.disabled,
                disabled_reason: acc.disabled_reason,
                disabled_at: acc.disabled_at,
                proxy_disabled: acc.proxy_disabled,
                proxy_disabled_reason: acc.proxy_disabled_reason,
                proxy_disabled_at: acc.proxy_disabled_at,
                protected_models: acc.protected_models.into_iter().collect(),
                forbidden_models: acc.forbidden_models.into_iter().collect(),
                live_limited_models: acc.live_limited_models,
                validation_blocked: acc.validation_blocked,
                validation_blocked_until: acc.validation_blocked_until,
                validation_blocked_reason: acc.validation_blocked_reason,
                validation_url: acc.validation_url,
                banned: acc.banned,
                banned_code: acc.banned_code,
                banned_reason: acc.banned_reason,
                banned_at: acc.banned_at,
                ban_appeal_url: acc.ban_appeal_url,
                quota,
                device_bound: acc.device_profile.is_some(),
                last_used: acc.last_used,
                qos_status,
                qos_reset_seconds,
            }
        })
    } else {
        None
    };

    Ok(Json(response))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddAccountRequest {
    refresh_token: String,
    #[serde(default, alias = "proxy_id")]
    proxy_id: Option<String>,
    #[serde(default, alias = "strict_proxy")]
    strict_proxy: bool,
}

async fn admin_add_account(
    State(state): State<AppState>,
    Json(payload): Json<AddAccountRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let proxy_options = crate::proxy::proxy_pool::AddAccountProxyOptions {
        proxy_id: payload.proxy_id,
        strict_proxy: payload.strict_proxy,
    };
    let account = state
        .account_service
        .add_account_with_options(&payload.refresh_token, proxy_options)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;

    // [FIX #1166] 账号变动后立即重新加载 TokenManager
    if let Err(e) = state.token_manager.load_accounts().await {
        logger::log_error(&format!(
            "[API] Failed to reload accounts after adding: {}",
            e
        ));
    }

    let current_id = state.account_service.get_current_id().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(to_account_response(&account, &current_id)))
}

async fn admin_release_account_qos_jail(
    State(state): State<AppState>,
    axum::extract::Path(account_id): axum::extract::Path<String>,
) -> impl IntoResponse {
    state.token_manager.release_account_qos_jail(&account_id);
    StatusCode::OK
}

async fn admin_delete_account(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    state
        .account_service
        .delete_account(&account_id)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;

    // [FIX #1166] 账号变动后立即重新加载 TokenManager
    if let Err(e) = state.token_manager.load_accounts().await {
        logger::log_error(&format!(
            "[API] Failed to reload accounts after deletion: {}",
            e
        ));
    }

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SwitchRequest {
    account_id: String,
    #[serde(default)]
    target_ide: Option<String>,
}

async fn admin_switch_account(
    State(state): State<AppState>,
    Json(payload): Json<SwitchRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    {
        let switching = state.switching.read().await;
        if *switching {
            return Err((
                StatusCode::CONFLICT,
                Json(ErrorResponse {
                    error: "Another switch operation is already in progress".to_string(),
                }),
            ));
        }
    }

    {
        let mut switching = state.switching.write().await;
        *switching = true;
    }

    let resolved_account_id = match account::resolve_account_summary(
        Some(&payload.account_id),
        payload.target_ide.as_deref(),
    ) {
        Ok(summary) => summary.id,
        Err(_) => payload.account_id.clone(),
    };

    logger::log_info(&format!(
        "[API] Starting account switch: {} (resolved: {}) (target_ide: {:?})",
        payload.account_id, resolved_account_id, payload.target_ide
    ));

    let result = state
        .account_service
        .switch_account(&resolved_account_id, payload.target_ide.as_deref())
        .await;

    {
        let mut switching = state.switching.write().await;
        *switching = false;
    }

    match result {
        Ok(()) => {
            logger::log_info(&format!(
                "[API] Account switch successful: {}",
                resolved_account_id
            ));

            // [FIX #1166] 账号切换后立即同步内存状态
            state.token_manager.clear_all_sessions();
            if let Err(e) = state.token_manager.load_accounts().await {
                logger::log_error(&format!(
                    "[API] Failed to reload accounts after switch: {}",
                    e
                ));
            }

            Ok(StatusCode::OK)
        }
        Err(e) => {
            logger::log_error(&format!("[API] Account switch failed: {}", e));
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            ))
        }
    }
}

async fn admin_refresh_all_quotas(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let _guard = crate::modules::auto_refresh::try_acquire_refresh_lock().ok_or_else(|| {
        (
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                error: "A quota refresh task is already in progress, please wait.".to_string(),
            }),
        )
    })?;

    logger::log_info("[API] Starting refresh of all account quotas");
    let stats = account::refresh_all_quotas_logic().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // 对齐桌面端 refresh_all_quotas_internal：刷新完成后重置后台定时刷新锚点并同步反代内存账号池
    crate::modules::auto_refresh::record_refresh_timestamp(chrono::Utc::now().timestamp());
    if let Err(e) = state.token_manager.reload_all_accounts().await {
        logger::log_warn(&format!(
            "[API] Failed to reload proxy token pool after quota refresh: {}",
            e
        ));
    }

    Ok(Json(stats))
}

// --- OAuth Handlers ---

#[derive(Deserialize, Default)]
struct AdminOAuthRequest {
    #[serde(
        default,
        alias = "client_key",
        alias = "clientKey",
        alias = "oauthClientKey"
    )]
    oauth_client_key: Option<String>,
    #[serde(default, alias = "proxyId", alias = "proxy_id")]
    proxy_id: Option<String>,
    #[serde(default, alias = "strictProxy", alias = "strict_proxy")]
    strict_proxy: bool,
}

async fn admin_prepare_oauth_url(
    State(state): State<AppState>,
    body: Option<Json<AdminOAuthRequest>>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let proxy_options = crate::proxy::proxy_pool::AddAccountProxyOptions {
        proxy_id: req.proxy_id,
        strict_proxy: req.strict_proxy,
    };
    let url = state
        .account_service
        .prepare_oauth_url_with_options(req.oauth_client_key, proxy_options)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(serde_json::json!({ "url": url })))
}

async fn admin_start_oauth_login(
    State(state): State<AppState>,
    body: Option<Json<AdminOAuthRequest>>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let proxy_options = crate::proxy::proxy_pool::AddAccountProxyOptions {
        proxy_id: req.proxy_id,
        strict_proxy: req.strict_proxy,
    };
    let account = state
        .account_service
        .start_oauth_login_with_options(req.oauth_client_key, proxy_options)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    let current_id = state.account_service.get_current_id().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(to_account_response(&account, &current_id)))
}

async fn admin_complete_oauth_login(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let account = state
        .account_service
        .complete_oauth_login()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    let current_id = state.account_service.get_current_id().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(to_account_response(&account, &current_id)))
}

async fn admin_cancel_oauth_login(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    state.account_service.cancel_oauth_login();
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct SubmitCodeRequest {
    code: String,
    state: Option<String>,
    #[serde(default, alias = "proxyId", alias = "proxy_id")]
    proxy_id: Option<String>,
    #[serde(default, alias = "strictProxy", alias = "strict_proxy")]
    strict_proxy: Option<bool>,
}

async fn admin_submit_oauth_code(
    State(state): State<AppState>,
    Json(payload): Json<SubmitCodeRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let override_opts = if payload.proxy_id.is_some() || payload.strict_proxy.is_some() {
        Some(crate::proxy::proxy_pool::AddAccountProxyOptions {
            proxy_id: payload.proxy_id,
            strict_proxy: payload.strict_proxy.unwrap_or(false),
        })
    } else {
        None
    };
    let account = state
        .account_service
        .submit_oauth_code_with_options(payload.code, payload.state, override_opts)
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e })))?;

    if let Err(e) = state.token_manager.load_accounts().await {
        error!(
            "Failed to reload accounts after manual OAuth code submission: {}",
            e
        );
    }

    Ok((
        StatusCode::OK,
        Json(serde_json::json!({ "account": account })),
    ))
}

#[derive(Deserialize)]
struct SetOAuthClientRequest {
    #[serde(alias = "clientKey", alias = "oauthClientKey")]
    client_key: String,
}

async fn admin_list_oauth_clients() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)>
{
    let clients = crate::modules::oauth::list_oauth_clients().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(serde_json::json!({ "clients": clients })))
}

async fn admin_get_active_oauth_client(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let client_key = crate::modules::oauth::get_active_oauth_client_key().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(serde_json::json!({ "client_key": client_key })))
}

async fn admin_set_active_oauth_client(
    Json(payload): Json<SetOAuthClientRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::modules::oauth::set_active_oauth_client_key(&payload.client_key)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e })))?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct BindDeviceRequest {
    #[serde(default = "default_bind_mode")]
    mode: String,
}

fn default_bind_mode() -> String {
    "generate".to_string()
}

async fn admin_bind_device(
    Path(account_id): Path<String>,
    Json(payload): Json<BindDeviceRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let result = account::bind_device_profile(&account_id, &payload.mode).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    Ok(Json(serde_json::json!({
        "success": true,
        "message": "Device fingerprint bound successfully",
        "device_profile": result,
    })))
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)] // 预留日志接口结构体
struct LogsRequest {
    #[serde(default)]
    limit: usize,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    filter: String,
    #[serde(default, alias = "errors_only")]
    errors_only: bool,
}

#[allow(dead_code)] // 预留日志接口
async fn admin_get_logs(
    Query(params): Query<LogsRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let limit = if params.limit == 0 { 50 } else { params.limit };
    let total =
        proxy_db::get_logs_count_filtered(&params.filter, params.errors_only).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    let logs =
        proxy_db::get_logs_filtered(&params.filter, params.errors_only, limit, params.offset)
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { error: e }),
                )
            })?;

    Ok(Json(serde_json::json!({
        "total": total,
        "logs": logs,
    })))
}

async fn admin_get_config() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let cfg = config::load_app_config().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(cfg))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveConfigWrapper {
    config: AppConfig,
}

async fn admin_save_config(
    State(state): State<AppState>,
    Json(payload): Json<SaveConfigWrapper>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let _publication = config::lock_config_publication().await.map_err(|error| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse { error }),
        )
    })?;
    let mut new_config = payload.config;
    // 确保保存的 User-Agent 满足最低版本要求 (>= 4.3.0)，与桌面端 save_config 保持一致
    if let Some(ref ua) = new_config.proxy.user_agent_override {
        new_config.proxy.user_agent_override =
            Some(crate::constants::sanitize_egress_user_agent(ua));
    }
    if let Some(ref ua) = new_config.proxy.saved_user_agent {
        new_config.proxy.saved_user_agent = Some(crate::constants::sanitize_egress_user_agent(ua));
    }

    // 1. 持久化（序列化写锁并保留专用接口管理的字段，防止旧前端快照回写覆盖）
    let new_config = config::save_generic_app_config(new_config).map_err(|e| {
        (
            if e.starts_with("CONFIG_CONFLICT:") {
                StatusCode::CONFLICT
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            },
            Json(ErrorResponse { error: e }),
        )
    })?;

    crate::modules::logger::set_internal_error_log_budget_bytes(
        new_config.proxy.internal_error_log_retention.budget_bytes(),
    );
    if let Ok(Err(e)) =
        tokio::task::spawn_blocking(crate::modules::logger::apply_internal_error_log_retention)
            .await
    {
        tracing::warn!("Failed to apply internal error log retention: {}", e);
    }

    // 2. 热更新内存状态
    // 这里我们直接复用内部组件的 update 方法
    // 注意：AppState 本身持有各个组件的 Arc<RwLock> 或直接持有引用

    // 我们需要一个方式获取到当前的 AxumServer 实例来进行热更新，
    // 或者直接操作 AppState 里的各状态。
    // 在本重构中，各个状态已经在 AppState 中了。

    // 更新模型映射
    {
        let mut mapping = state.custom_mapping.write().await;
        *mapping = new_config.clone().proxy.custom_mapping;
    }

    // 更新“仅暴露真实配额模型”状态 (Fixes #3730)
    {
        let mut only_raw = state.only_raw_quota_models.write().await;
        *only_raw = new_config.proxy.only_raw_quota_models;
    }

    // 提前同步上传/传输配置（含 connect_secs 与 http2_keepalive_enabled），
    // 确保下方 rebuild_default_client / clear_client_cache 立即读取最新快照
    crate::proxy::update_upload_timeout_config(new_config.proxy.upload_timeouts.clone());

    // 更新上游代理
    {
        let mut proxy = state.upstream_proxy.write().await;
        *proxy = new_config.clone().proxy.upstream_proxy;
    }
    // [HOT-RELOAD] Rebuild default HTTP client with new upstream proxy
    state
        .upstream
        .rebuild_default_client(Some(new_config.proxy.upstream_proxy.clone()))
        .await;
    state.upstream.clear_client_cache();
    crate::utils::http::invalidate_shared_clients();

    // 更新安全策略
    {
        let mut security = state.security.write().await;
        *security = crate::proxy::ProxySecurityConfig::from_proxy_config(&new_config.proxy);
    }

    // 更新实验性配置
    {
        let mut exp = state.experimental.write().await;
        *exp = new_config.clone().proxy.experimental;
    }

    // 更新调试日志配置
    {
        let mut dbg = state.debug_logging.write().await;
        *dbg = new_config.clone().proxy.debug_logging;
    }

    // 更新代理池配置（Web/Docker 保存配置时热更新）
    {
        let mut pool = state.proxy_pool_state.write().await;
        *pool = new_config.clone().proxy.proxy_pool;
    }
    state.proxy_pool_manager.sync_bindings_from_config().await;

    // 更新 User-Agent 配置
    state
        .upstream
        .set_user_agent_override(new_config.proxy.user_agent_override.clone())
        .await;

    // 同步 QoS 自动限流进小黑屋机制开关、调度策略与熔断配置
    state
        .token_manager
        .set_qos_auto_jail(new_config.proxy.qos_auto_jail);
    state
        .token_manager
        .set_silent_mode(crate::modules::config::is_silent_mode_effective(
            &new_config,
        ));
    state
        .token_manager
        .update_sticky_config(new_config.proxy.scheduling.clone())
        .await;
    crate::proxy::pipeline::rotation::set_request_429_grace_ms(
        new_config.proxy.scheduling.resolve_request_429_grace_ms(),
    );
    state
        .token_manager
        .update_circuit_breaker_config(new_config.circuit_breaker.clone())
        .await;
    state
        .text_scheduler
        .update_config(new_config.proxy.text_scheduler);

    // 同步监控开关与健康检查日志捕获开关
    state.monitor.set_enabled(new_config.proxy.enable_logging);
    state
        .monitor
        .set_capture_health_logs(new_config.proxy.capture_health_logs);

    // 同步 Hub 指纹
    crate::modules::hub_version::update_hub_fingerprint(
        new_config.proxy.hub_version.as_deref(),
        new_config.proxy.hub_cl.as_deref(),
        new_config.proxy.hub_platform.as_deref(),
    );

    // 同步全局内存配置（热更新思考预算、系统提示词、图像思考模式与审计策略）
    crate::proxy::update_thinking_budget_config(new_config.proxy.thinking_budget.clone());
    crate::proxy::update_global_system_prompt_config(new_config.proxy.global_system_prompt.clone());
    crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::update_prompt_rewrite_config(
        &new_config.proxy.prompt_rewrite,
    );
    crate::proxy::update_image_thinking_mode(new_config.proxy.image_thinking_mode.clone());
    crate::proxy::update_multimodal_config(new_config.proxy.multimodal.clone());
    crate::proxy::update_stream_timeout_config(new_config.proxy.stream_timeouts.clone());
    crate::proxy::config::update_global_audit_config(
        new_config.proxy.experimental.payload_storage_mode.clone(),
        new_config.proxy.experimental.log_retention_days,
        new_config.proxy.experimental.thinking_store_enabled,
        new_config.proxy.experimental.thinking_retention_days,
        Some(new_config.proxy.experimental.thinking_max_memory_turns),
        Some(new_config.proxy.experimental.enable_global_compaction_strip),
    );
    crate::proxy::config::set_request_type_mode(&new_config.proxy.experimental.request_type_mode);
    crate::proxy::config::set_auto_ban_probe_on_quota(
        new_config.proxy.experimental.auto_ban_probe_on_quota,
    );

    Ok(Json(new_config))
}

// [FIX Web Mode] Get proxy pool config
async fn admin_get_proxy_pool_config(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let config = state.proxy_pool_state.read().await;
    Ok(Json(config.clone()))
}

// [FIX Web Mode] Get all account proxy bindings
async fn admin_get_all_account_bindings(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let bindings = state.proxy_pool_manager.get_all_bindings_snapshot();
    Ok(Json(bindings))
}

// [FIX Web Mode] Bind account to proxy
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BindAccountProxyRequest {
    account_id: String,
    proxy_id: String,
}

async fn admin_bind_account_proxy(
    State(state): State<AppState>,
    Json(payload): Json<BindAccountProxyRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    state
        .proxy_pool_manager
        .bind_account_to_proxy(payload.account_id, payload.proxy_id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(StatusCode::OK)
}

// [FIX Web Mode] Unbind account from proxy
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnbindAccountProxyRequest {
    account_id: String,
}

async fn admin_unbind_account_proxy(
    State(state): State<AppState>,
    Json(payload): Json<UnbindAccountProxyRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    state
        .proxy_pool_manager
        .unbind_account_proxy(payload.account_id)
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error }),
            )
        })?;
    Ok(StatusCode::OK)
}

// [FIX Web Mode] Get account proxy binding
async fn admin_get_account_proxy_binding(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let binding = state.proxy_pool_manager.get_account_binding(&account_id);
    Ok(Json(binding))
}

// [FIX Web Mode] Trigger proxy pool health check
async fn admin_trigger_proxy_health_check(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    state.proxy_pool_manager.health_check().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // 返回更新后的代理池配置（包含健康状态）
    let config = state.proxy_pool_state.read().await;
    Ok(Json(serde_json::json!({
        "success": true,
        "message": "Health check completed",
        "proxies": config.proxies,
    })))
}

async fn admin_get_proxy_status(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    // 在 Headless/Axum 模式下，AxumServer 既然在运行，通常就是 running
    let active_accounts = state.token_manager.len();

    let is_running = { *state.is_running.read().await };
    Ok(Json(serde_json::json!({
        "running": is_running,
        "port": state.port,
        "base_url": format!("http://127.0.0.1:{}", state.port),
        "active_accounts": active_accounts,
    })))
}

async fn admin_start_proxy_service(State(state): State<AppState>) -> impl IntoResponse {
    // 1. 持久化配置 (修复 #1166)
    let _ = crate::modules::config::update_app_config(|config| {
        config.proxy.auto_start = true;
    });

    // 2. 确保账号已加载 (如果是第一次启动)
    if let Err(e) = state.token_manager.load_accounts().await {
        logger::log_error(&format!("[API] 启用服务并加载账号失败: {}", e));
    }

    state
        .token_manager
        .set_silent_mode(crate::modules::config::is_silent_mode_enabled());
    state.token_manager.start_auto_cleanup().await;

    let mut running = state.is_running.write().await;
    *running = true;
    logger::log_info("[API] 反代服务功能已启用 (持久化已同步)");
    StatusCode::OK
}

async fn admin_set_proxy_capture_health_logs(
    State(state): State<AppState>,
    Json(payload): Json<serde_json::Value>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let _publication = config::lock_config_publication().await.map_err(|error| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse { error }),
        )
    })?;
    let enabled = payload
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    config::update_app_config_if(|cfg| {
        if cfg.proxy.capture_health_logs != enabled {
            cfg.proxy.capture_health_logs = enabled;
            true
        } else {
            false
        }
    })
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    if state.monitor.is_capture_health_logs() != enabled {
        state.monitor.set_capture_health_logs(enabled);
        logger::log_info(&format!("[API] 捕获健康检查日志状态已设置为: {}", enabled));
    }

    Ok(StatusCode::OK)
}

async fn admin_stop_proxy_service(State(state): State<AppState>) -> impl IntoResponse {
    // 1. 持久化配置 (修复 #1166)
    let _ = crate::modules::config::update_app_config(|config| {
        config.proxy.auto_start = false;
    });

    state.token_manager.abort_background_tasks().await;
    let mut running = state.is_running.write().await;
    *running = false;
    logger::log_info("[API] 反代服务功能已禁用 (Axum 模式 / 持久化已同步)");
    StatusCode::OK
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateMappingWrapper {
    config: crate::proxy::config::ProxyConfig,
}

async fn admin_update_model_mapping(
    State(state): State<AppState>,
    Json(payload): Json<UpdateMappingWrapper>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let _publication = config::lock_config_publication().await.map_err(|error| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse { error }),
        )
    })?;
    let config = payload.config;

    // 2. 持久化到硬盘 (修复 #1149)
    let custom_mapping = config.custom_mapping;
    let custom_mapping_expose = config.custom_mapping_expose;
    let saved = crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.custom_mapping = custom_mapping;
        app_config.proxy.custom_mapping_expose = custom_mapping_expose;
    })
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    *state.custom_mapping.write().await = saved.proxy.custom_mapping;

    logger::log_info("[API] 模型映射已通过 API 热更新并保存");
    Ok(StatusCode::OK)
}

async fn admin_generate_api_key() -> impl IntoResponse {
    let new_key = format!("sk-{}", uuid::Uuid::new_v4().to_string().replace("-", ""));
    Json(new_key)
}

async fn admin_clear_proxy_session_bindings(State(state): State<AppState>) -> impl IntoResponse {
    state.token_manager.clear_all_sessions();
    logger::log_info("[API] 已清除所有会话绑定");
    StatusCode::OK
}

async fn admin_get_pedal_mode_state() -> impl IntoResponse {
    match crate::modules::pedal_mode::load_pedal_mode_state() {
        Ok(state) => (StatusCode::OK, Json(state)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavePedalModePayload {
    Wrapped {
        state: crate::modules::pedal_mode::PedalModeBackendState,
    },
    Direct(crate::modules::pedal_mode::PedalModeBackendState),
}

async fn admin_save_pedal_mode_state(
    Json(payload): Json<SavePedalModePayload>,
) -> impl IntoResponse {
    let state = match payload {
        SavePedalModePayload::Wrapped { state } | SavePedalModePayload::Direct(state) => state,
    };
    match crate::modules::pedal_mode::save_pedal_mode_state(state) {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e })).into_response(),
    }
}

async fn admin_clear_pedal_mode_state() -> impl IntoResponse {
    match crate::modules::pedal_mode::clear_pedal_mode_state() {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
            .into_response(),
    }
}

async fn admin_clear_all_rate_limits(State(state): State<AppState>) -> impl IntoResponse {
    state.token_manager.clear_all_rate_limits();
    logger::log_info("[API] 已清除所有限流记录");
    StatusCode::OK
}

async fn admin_clear_rate_limit(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
) -> impl IntoResponse {
    let cleared = state.token_manager.clear_rate_limit(&account_id);
    if cleared {
        logger::log_info(&format!("[API] 已清除账号 {} 的限流记录", account_id));
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn admin_get_preferred_account(State(state): State<AppState>) -> impl IntoResponse {
    let pref = state.token_manager.get_preferred_account().await;
    Json(pref)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPreferredAccountRequest {
    #[serde(alias = "account_id")]
    account_id: Option<String>,
}

async fn admin_set_preferred_account(
    State(state): State<AppState>,
    Json(payload): Json<SetPreferredAccountRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let _publication = config::lock_config_publication().await.map_err(|error| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse { error }),
        )
    })?;
    // 过滤空字符串为 None，与桌面端 set_preferred_account 命令保持一致
    let cleaned_id = payload.account_id.filter(|s| !s.trim().is_empty());

    // 1. 先持久化到配置文件，避免写盘失败导致内存状态与磁盘不一致
    let persisted_id = cleaned_id.clone();
    config::update_app_config(|app_config| {
        app_config.proxy.preferred_account_id = persisted_id;
    })
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // 2. 更新内存状态
    state.token_manager.set_preferred_account(cleaned_id).await;

    Ok(StatusCode::OK)
}

async fn admin_set_proxy_monitor_enabled(
    State(state): State<AppState>,
    Json(payload): Json<serde_json::Value>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let _publication = config::lock_config_publication().await.map_err(|error| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse { error }),
        )
    })?;
    let enabled = payload
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    config::update_app_config_if(|cfg| {
        if cfg.proxy.enable_logging != enabled {
            cfg.proxy.enable_logging = enabled;
            true
        } else {
            false
        }
    })
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // [FIX #1269] 只有在状态真正改变时才记录日志并设置，避免重复触发导致的"重启"错觉
    if state.monitor.is_enabled() != enabled {
        state.monitor.set_enabled(enabled);
        logger::log_info(&format!("[API] 监控状态已设置为: {}", enabled));
    }

    Ok(StatusCode::OK)
}

async fn admin_get_proxy_logs_count_filtered(
    Query(params): Query<LogsRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let res: Result<Result<u64, String>, tokio::task::JoinError> =
        tokio::task::spawn_blocking(move || {
            proxy_db::get_logs_count_filtered(&params.filter, params.errors_only)
        })
        .await;

    match res {
        Ok(Ok(count)) => Ok(Json(count)),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )),
    }
}

async fn admin_clear_proxy_logs() -> impl IntoResponse {
    let _ = tokio::task::spawn_blocking(|| {
        if let Err(e) = proxy_db::clear_logs() {
            logger::log_error(&format!("[API] 清除反代日志失败: {}", e));
        }
    })
    .await;
    logger::log_info("[API] 已清除所有反代日志");
    StatusCode::OK
}

async fn admin_clear_thinking_store() -> impl IntoResponse {
    crate::proxy::thinking_store::ThinkingStore::global().clear();
    crate::proxy::SignatureCache::global().clear();
    let res = tokio::task::spawn_blocking(crate::modules::proxy_db::clear_all_thinking_data).await;
    match res {
        Ok(Ok(deleted)) => {
            logger::log_info(&format!(
                "[API] 已清空思考块存储 (共删除 {} 条记录)",
                deleted
            ));
            (StatusCode::OK, Json(json!({ "deleted": deleted })))
        }
        Ok(Err(e)) => {
            logger::log_error(&format!("[API] 清空思考块存储失败: {}", e));
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e })),
            )
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        ),
    }
}

async fn admin_get_thinking_store_count() -> impl IntoResponse {
    let res =
        tokio::task::spawn_blocking(crate::modules::proxy_db::get_thinking_records_count).await;
    match res {
        Ok(Ok(count)) => (StatusCode::OK, Json(json!({ "count": count }))),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        ),
    }
}

async fn admin_get_signature_cache_stats() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "profile": crate::proxy::cache_profile(),
            "stats": crate::proxy::signature_cache::signature_cache_stats(),
            "thinking": crate::proxy::thinking_store::thinking_store_stats(),
            "process": crate::modules::memory_stats::collect_process_memory_stats(),
        })),
    )
}

async fn admin_get_system_memory(State(state): State<AppState>) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "process": crate::modules::memory_stats::collect_process_memory_stats(),
            "allocator": crate::modules::memory_stats::collect_allocator_stats(),
            "caches": {
                "profile": crate::proxy::cache_profile(),
                "signature_cache": crate::proxy::signature_cache::signature_cache_stats(),
                "thinking_store": crate::proxy::thinking_store::thinking_store_stats(),
                "session_accounts": state.token_manager.session_accounts_len(),
                "websocket_tool_calls": crate::proxy::handlers::openai::websocket_tool_call_cache_len(),
                "session_bumps": crate::proxy::common::session::session_bumps_len(),
            },
        })),
    )
}

async fn admin_trim_system_memory() -> impl IntoResponse {
    let res = tokio::task::spawn_blocking(|| {
        let before = crate::modules::memory_stats::collect_process_memory_stats();
        let released = crate::modules::memory_stats::trim_process_heap();
        let after = crate::modules::memory_stats::collect_process_memory_stats();
        let allocator = crate::modules::memory_stats::collect_allocator_stats();
        (before, after, released, allocator)
    })
    .await;
    match res {
        Ok((before, after, released, allocator)) => (
            StatusCode::OK,
            Json(json!({
                "released": released,
                "before": before,
                "after": after,
                "allocator": allocator,
            })),
        ),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        ),
    }
}

async fn admin_clear_signature_cache() -> impl IntoResponse {
    let res = tokio::task::spawn_blocking(|| {
        let before = crate::proxy::signature_cache::signature_cache_stats().l1_entries;
        crate::proxy::SignatureCache::global().clear();
        before
    })
    .await;
    match res {
        Ok(before) => (StatusCode::OK, Json(json!({ "cleared": before }))),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        ),
    }
}

async fn admin_get_proxy_db_disk_size(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    run_blocking_json(proxy_db::get_proxy_db_disk_bytes).await
}

async fn admin_get_proxy_log_detail(
    Path(log_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let res: Result<
        Result<crate::proxy::monitor::ProxyRequestLog, String>,
        tokio::task::JoinError,
    > = tokio::task::spawn_blocking(move || crate::modules::proxy_db::get_log_detail(&log_id))
        .await;

    match res {
        Ok(Ok(log)) => Ok(Json(log)),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )),
    }
}

fn default_logs_limit() -> usize {
    20
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
struct LogsFilterQuery {
    #[serde(default)]
    filter: String,
    #[serde(default, alias = "errors_only")]
    errors_only: bool,
    #[serde(default = "default_logs_limit")]
    limit: usize,
    #[serde(default)]
    offset: usize,
}

async fn admin_get_proxy_logs_filtered(
    Query(params): Query<LogsFilterQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let res: Result<
        Result<Vec<crate::proxy::monitor::ProxyRequestLog>, String>,
        tokio::task::JoinError,
    > = tokio::task::spawn_blocking(move || {
        crate::modules::proxy_db::get_logs_filtered(
            &params.filter,
            params.errors_only,
            params.limit,
            params.offset,
        )
    })
    .await;

    match res {
        Ok(Ok(logs)) => Ok(Json(logs)),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )),
    }
}

async fn admin_get_proxy_stats(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let stats = state.monitor.get_stats().await;
    Ok(Json(stats))
}

#[derive(serde::Deserialize)]
struct AdminTestModelRequest {
    model: String,
    #[serde(default, rename = "targetAccountId")]
    target_account_id: Option<String>,
}

fn probe_selection_error_response(
    error: crate::modules::probe::ProbeSelectionError,
) -> (StatusCode, Json<ErrorResponse>) {
    let status = match error {
        crate::modules::probe::ProbeSelectionError::NoCandidates => StatusCode::BAD_REQUEST,
        crate::modules::probe::ProbeSelectionError::AllCandidatesFailed { .. } => {
            StatusCode::BAD_GATEWAY
        }
    };
    (
        status,
        Json(ErrorResponse {
            error: error.to_string(),
        }),
    )
}

async fn admin_test_model(
    State(state): State<AppState>,
    Json(payload): Json<AdminTestModelRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let port = state.port;
    let accounts = crate::modules::account::list_accounts().unwrap_or_default();

    let (chosen_account, token, pid) = if let Some(acc_id) = payload
        .target_account_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        let acc = accounts
            .iter()
            .find(|a| a.id == acc_id)
            .cloned()
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    Json(ErrorResponse {
                        error: "未找到指定的账号".to_string(),
                    }),
                )
            })?;
        let (t, p) = crate::modules::quota::get_valid_token_for_warmup(&acc)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { error: e }),
                )
            })?;
        (acc, t, p)
    } else {
        // Web 端“自动调度”遵循反代号池语义：默认排除手动禁用反代的账号。
        let probe =
            crate::modules::probe::pick_auto_probe_account(&accounts, &payload.model, false)
                .await
                .map_err(probe_selection_error_response)?;
        (probe.account, probe.access_token, probe.project_id)
    };

    let warmup_url = format!("http://127.0.0.1:{}/internal/warmup", port);
    let body = serde_json::json!({
        "email": chosen_account.email,
        "model": payload.model,
        "access_token": token,
        "project_id": pid,
        "account_id": chosen_account.id,
        "probe_intent": true
    });

    let client = rquest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .no_proxy()
        .build()
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("创建客户端失败: {}", e),
                }),
            )
        })?;

    let resp = client
        .post(&warmup_url)
        .header("Content-Type", "application/json")
        .header(
            crate::proxy::middleware::auth::INTERNAL_TOKEN_HEADER,
            crate::proxy::middleware::auth::internal_process_token(),
        )
        .json(&body)
        .send()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("发送预热检测请求失败: {}", e),
                }),
            )
        })?;

    let result = resp
        .json::<crate::proxy::handlers::warmup::WarmupResponse>()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("解析预热检测结果失败: {}", e),
                }),
            )
        })?;

    Ok(Json(result))
}

async fn admin_get_data_dir_path() -> impl IntoResponse {
    match crate::modules::account::get_data_dir() {
        Ok(p) => Json(crate::modules::account::format_data_dir_path(&p)),
        Err(e) => Json(format!("Error: {}", e)),
    }
}

async fn admin_get_internal_error_log_path() -> impl IntoResponse {
    match crate::modules::logger::internal_error_log_path() {
        Ok(p) => Json(crate::modules::account::format_data_dir_path(&p)),
        Err(e) => Json(format!("Error: {}", e)),
    }
}

async fn admin_get_internal_error_log_disk_size() -> impl IntoResponse {
    match tokio::task::spawn_blocking(crate::modules::logger::internal_error_log_disk_size).await {
        Ok(Ok(bytes)) => Json(bytes).into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct SetDataDirRequest {
    path: String,
}

fn require_unproxied_loopback(
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: &axum::http::HeaderMap,
) -> Result<(), (StatusCode, Json<ErrorResponse>)> {
    let addr = peer.map(|axum::extract::Extension(axum::extract::ConnectInfo(addr))| addr);
    if crate::proxy::middleware::ip_filter::is_unproxied_direct_loopback_parts(addr, headers) {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(ErrorResponse {
                error: "Host filesystem operation requires direct loopback access".to_string(),
            }),
        ))
    }
}

async fn admin_set_data_dir(
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<SetDataDirRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    require_unproxied_loopback(peer, &headers)?;
    let path = payload.path;
    let new_path = tokio::task::spawn_blocking(move || {
        crate::modules::account::migrate_data_dir(std::path::PathBuf::from(path))
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
    })?
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(crate::modules::account::format_data_dir_path(
        &new_path,
    )))
}

// --- User Token Handlers ---

async fn admin_list_user_tokens() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let tokens = crate::commands::user_token::list_user_tokens()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(tokens))
}

async fn admin_get_user_token_summary(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let summary = crate::commands::user_token::get_user_token_summary()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(summary))
}

async fn admin_create_user_token(
    Json(payload): Json<crate::commands::user_token::CreateTokenRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let token = crate::commands::user_token::create_user_token(payload)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(token))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenewTokenRequest {
    expires_type: String,
}

async fn admin_renew_user_token(
    Path(id): Path<String>,
    Json(payload): Json<RenewTokenRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::commands::user_token::renew_user_token(id, payload.expires_type)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(StatusCode::OK)
}

async fn admin_delete_user_token(
    Path(id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::commands::user_token::delete_user_token(id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_update_user_token(
    Path(id): Path<String>,
    Json(payload): Json<crate::commands::user_token::UpdateTokenRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::commands::user_token::update_user_token(id, payload)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize, Debug, Default)]
struct TokenStatsQuery {
    time_range: Option<String>,
    #[serde(rename = "timeRange")]
    time_range_camel: Option<String>,
    start_ts: Option<i64>,
    #[serde(rename = "startTs")]
    start_ts_camel: Option<i64>,
}

impl TokenStatsQuery {
    fn resolved_time_range(self) -> Option<String> {
        self.time_range.or(self.time_range_camel)
    }

    fn resolved_parts(self) -> (Option<String>, Option<i64>) {
        (
            self.time_range.or(self.time_range_camel),
            self.start_ts.or(self.start_ts_camel),
        )
    }
}

async fn admin_get_user_token_stats(
    Path(id): Path<String>,
    Query(query): Query<TokenStatsQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let stats = crate::commands::user_token::get_user_token_stats(id, query.resolved_time_range())
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(stats))
}

async fn admin_get_user_tokens_ranking(
    Query(query): Query<TokenStatsQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let (time_range, start_ts) = query.resolved_parts();
    let list = crate::commands::user_token::get_user_tokens_ranking(time_range, start_ts)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(list))
}

async fn admin_should_check_updates() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)>
{
    let settings = crate::modules::update_checker::load_update_settings().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    let should = crate::modules::update_checker::should_check_for_updates(&settings);
    Ok(Json(should))
}

async fn admin_get_antigravity_path() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)>
{
    let path = crate::commands::get_antigravity_path(Some(true))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(path))
}

async fn admin_get_antigravity_args() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)>
{
    let args = crate::commands::get_antigravity_args().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(args))
}

async fn admin_clear_antigravity_cache(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let res = crate::commands::clear_antigravity_cache()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(res))
}

async fn admin_get_antigravity_cache_paths(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let res = crate::commands::get_antigravity_cache_paths()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(res))
}

async fn admin_clear_log_cache() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::commands::clear_log_cache().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(StatusCode::OK)
}

// Token Stats Handlers
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalUsageQuery {
    #[serde(alias = "start_ts_ms")]
    start_ts_ms: Option<i64>,
    #[serde(alias = "end_ts_ms")]
    end_ts_ms: Option<i64>,
}

async fn admin_get_local_recorded_usage(
    query: Result<Query<LocalUsageQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    use crate::modules::local_usage::{get_report_async, LocalUsageAccess, ReportError};
    let result = match query {
        Ok(Query(query)) => {
            get_report_async(
                LocalUsageAccess::Server,
                am_local_usage::UsageRange {
                    start_ts_ms: query.start_ts_ms,
                    end_ts_ms: query.end_ts_ms,
                },
            )
            .await
        }
        Err(_) => Err(ReportError::InvalidRange),
    };
    let mut response = match result {
        Ok(report) => Json(report).into_response(),
        Err(error) => {
            let status = match error {
                ReportError::InvalidRange => StatusCode::BAD_REQUEST,
                ReportError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                ReportError::ScanFailed => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (
                status,
                Json(ErrorResponse {
                    error: error.to_string(),
                }),
            )
                .into_response()
        }
    };
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    response
}

#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
struct StatsPeriodQuery {
    minutes: Option<i64>,
    #[serde(alias = "step_minutes")]
    step_minutes: Option<i64>,
    hours: Option<i64>,
    days: Option<i64>,
    weeks: Option<i64>,
    #[serde(alias = "start_ts")]
    start_ts: Option<i64>,
    #[serde(alias = "view_mode")]
    view_mode: Option<String>,
}

async fn run_blocking_json<T, F>(f: F) -> Result<Json<T>, (StatusCode, Json<ErrorResponse>)>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(val)) => Ok(Json(val)),
        Ok(Err(e)) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )),
        Err(e) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )),
    }
}

impl StatsPeriodQuery {
    fn minute_window(&self) -> (i64, i64) {
        (self.minutes.unwrap_or(60), self.step_minutes.unwrap_or(1))
    }
}

async fn admin_get_token_stats_minute(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let (minutes, step_minutes) = p.minute_window();
    run_blocking_json(move || token_stats::get_minute_stats(minutes, step_minutes, p.start_ts))
        .await
}

async fn admin_get_token_stats_model_trend_minute(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let (minutes, step_minutes) = p.minute_window();
    let view_mode = p.view_mode;
    run_blocking_json(move || {
        token_stats::get_model_trend_minute(minutes, step_minutes, view_mode.as_deref(), p.start_ts)
    })
    .await
}

async fn admin_get_token_stats_account_trend_minute(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let (minutes, step_minutes) = p.minute_window();
    run_blocking_json(move || {
        token_stats::get_account_trend_minute(minutes, step_minutes, p.start_ts)
    })
    .await
}

async fn admin_get_token_stats_hourly(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let hours = p.hours.unwrap_or(24);
    let start_ts = p.start_ts;
    run_blocking_json(move || token_stats::get_hourly_stats(hours, start_ts)).await
}

async fn admin_get_token_stats_daily(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let days = p.days.unwrap_or(7);
    let start_ts = p.start_ts;
    run_blocking_json(move || token_stats::get_daily_stats(days, start_ts)).await
}

async fn admin_get_token_stats_weekly(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let weeks = p.weeks.unwrap_or(4);
    let start_ts = p.start_ts;
    run_blocking_json(move || token_stats::get_weekly_stats(weeks, start_ts)).await
}

async fn admin_get_token_stats_by_account(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let hours = p.hours.unwrap_or(168);
    let start_ts = p.start_ts;
    run_blocking_json(move || token_stats::get_account_stats(hours, start_ts)).await
}

async fn admin_get_token_stats_summary(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let hours = p.hours.unwrap_or(168);
    let start_ts = p.start_ts;
    run_blocking_json(move || token_stats::get_summary_stats(hours, start_ts)).await
}

async fn admin_get_token_stats_by_model(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let hours = p.hours.unwrap_or(168);
    let view_mode = p.view_mode;
    let start_ts = p.start_ts;
    run_blocking_json(move || token_stats::get_model_stats(hours, view_mode.as_deref(), start_ts))
        .await
}

async fn admin_get_token_stats_model_trend_hourly(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let hours = p.hours.unwrap_or(24);
    let view_mode = p.view_mode;
    let start_ts = p.start_ts;
    run_blocking_json(move || {
        token_stats::get_model_trend_hourly(hours, view_mode.as_deref(), start_ts)
    })
    .await
}

async fn admin_get_token_stats_model_trend_daily(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let days = p.days.unwrap_or(7);
    let view_mode = p.view_mode;
    let start_ts = p.start_ts;
    run_blocking_json(move || {
        token_stats::get_model_trend_daily(days, view_mode.as_deref(), start_ts)
    })
    .await
}

async fn admin_get_token_stats_account_trend_hourly(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let hours = p.hours.unwrap_or(24);
    let start_ts = p.start_ts;
    run_blocking_json(move || token_stats::get_account_trend_hourly(hours, start_ts)).await
}

async fn admin_get_token_stats_account_trend_daily(
    Query(p): Query<StatsPeriodQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let days = p.days.unwrap_or(7);
    let start_ts = p.start_ts;
    run_blocking_json(move || token_stats::get_account_trend_daily(days, start_ts)).await
}

async fn admin_clear_token_stats() -> impl IntoResponse {
    let result = tokio::task::spawn_blocking(token_stats::clear_db)
        .await
        .map_err(|e| e.to_string())
        .and_then(|result| result);
    match result {
        Ok(()) => {
            logger::log_info("[API] 已清除所有 Token 统计数据");
            StatusCode::OK
        }
        Err(e) => {
            logger::log_error(&format!("[API] 清除 Token 统计数据失败: {}", e));
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

async fn admin_get_update_settings() -> impl IntoResponse {
    // 從真實模組加載設置
    match crate::modules::update_checker::load_update_settings() {
        Ok(s) => Json(serde_json::to_value(s).unwrap_or_default()),
        Err(_) => Json(serde_json::json!({
            "auto_check": true,
            "last_check_time": 0,
            "check_interval_hours": 24
        })),
    }
}

#[derive(Debug, Deserialize)]
struct AdminCheckForUpdatesPayload {
    channel: Option<crate::modules::update_checker::UpdateChannel>,
}

async fn admin_check_for_updates(
    payload: Option<Json<AdminCheckForUpdatesPayload>>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let target_channel = payload.and_then(|p| p.0.channel);
    let info_result = if let Some(ch) = target_channel {
        crate::modules::update_checker::check_for_updates_with_channel(ch).await
    } else {
        crate::modules::update_checker::check_for_updates().await
    };

    let info = info_result.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(info))
}

async fn admin_update_last_check_time(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::modules::update_checker::update_last_check_time().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(StatusCode::OK)
}

/// Web 模式请求体：
/// - `Wrapped`：前端 `invoke` 映射原样透传的 `{"settings": { ... }}`；
/// - `Flat`：Headless/CLI 直接平铺的字段（保留既有调用方式）。
///
/// `UpdateSettingsPatch` 的字段全部可选，因此必须先尝试 `Wrapped`，
/// 否则平铺变体会把外层 `settings` 当作未知字段忽略并得到空补丁。
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SaveUpdateSettingsPayload {
    Wrapped {
        settings: crate::modules::update_checker::UpdateSettingsPatch,
    },
    Flat(crate::modules::update_checker::UpdateSettingsPatch),
}

impl SaveUpdateSettingsPayload {
    fn into_patch(self) -> crate::modules::update_checker::UpdateSettingsPatch {
        match self {
            Self::Wrapped { settings } => settings,
            Self::Flat(settings) => settings,
        }
    }
}

async fn admin_save_update_settings(
    Json(payload): Json<SaveUpdateSettingsPayload>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let patch = payload.into_patch();
    if patch.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "Empty update settings patch: expected at least one of \
                        auto_check, last_check_time, check_interval_hours, update_channel"
                    .to_string(),
            }),
        ));
    }

    // 局部合并后落盘，并把无效的持久化错误如实返回，避免“写了但没生效”的静默成功。
    let settings = crate::modules::update_checker::patch_update_settings(patch).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    Ok(Json(settings))
}

async fn admin_is_auto_launch_enabled() -> impl IntoResponse {
    // Note: Autostart requires tauri::AppHandle, which is not available in Axum State easily.
    // For now, return false in Web mode.
    Json(false)
}

async fn admin_get_hub_fingerprint() -> impl IntoResponse {
    Json(crate::modules::hub_version::get_current_hub_fingerprint())
}

async fn admin_check_hub_update() -> impl IntoResponse {
    Json(crate::commands::proxy::check_hub_update().await)
}

#[derive(Debug, Deserialize)]
struct DetectHubFingerprintPayload {
    #[serde(rename = "customVersion", alias = "custom_version")]
    custom_version: Option<String>,
    #[serde(rename = "customCl", alias = "custom_cl")]
    custom_cl: Option<String>,
    #[serde(rename = "hubPlatform", alias = "hub_platform")]
    hub_platform: Option<String>,
}

async fn admin_detect_remote_hub_fingerprint(
    Json(payload): Json<DetectHubFingerprintPayload>,
) -> impl IntoResponse {
    let fp = crate::modules::hub_version::detect_and_update_hub_fingerprint_with(
        payload.custom_version.as_deref(),
        payload.custom_cl.as_deref(),
        payload.hub_platform.as_deref(),
        true,
    )
    .await;
    Json(fp)
}

async fn admin_get_effective_first_byte_timeouts() -> impl IntoResponse {
    Json(crate::commands::proxy::get_effective_first_byte_timeouts())
}

async fn admin_get_effective_upload_timeouts() -> impl IntoResponse {
    Json(crate::commands::proxy::get_effective_timeout_config())
}

async fn admin_toggle_auto_launch(Json(_payload): Json<serde_json::Value>) -> impl IntoResponse {
    // Note: Autostart requires tauri::AppHandle.
    StatusCode::NOT_IMPLEMENTED
}

// [整合清理] 冗餘導入已移除

#[derive(Deserialize)]
struct BulkDeleteRequest {
    #[serde(rename = "accountIds")]
    account_ids: Vec<String>,
}

async fn admin_delete_accounts(
    State(state): State<AppState>,
    Json(payload): Json<BulkDeleteRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::modules::account::delete_accounts(&payload.account_ids).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // [FIX #3806] 批量删除后立即重新加载 TokenManager
    if let Err(e) = state.token_manager.load_accounts().await {
        tracing::warn!("[API] Failed to reload accounts after bulk deletion: {}", e);
    }

    Ok(StatusCode::OK)
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum BatchImportPayload {
    Wrapped {
        entries: Vec<crate::models::ImportAccountEntry>,
    },
    Bare(Vec<crate::models::ImportAccountEntry>),
}

impl BatchImportPayload {
    fn into_entries(self) -> Vec<crate::models::ImportAccountEntry> {
        match self {
            Self::Wrapped { entries } => entries,
            Self::Bare(entries) => entries,
        }
    }
}

async fn admin_batch_import_accounts(
    State(state): State<AppState>,
    Json(payload): Json<BatchImportPayload>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let entries = payload.into_entries();
    let result = crate::modules::account::batch_import_accounts_logic(None, entries)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;

    if let Err(e) = state.token_manager.load_accounts().await {
        tracing::warn!("[API] Failed to reload accounts after batch import: {}", e);
    }

    Ok((StatusCode::OK, Json(result)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReorderRequest {
    account_ids: Vec<String>,
}

async fn admin_reorder_accounts(
    State(state): State<AppState>,
    Json(payload): Json<ReorderRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::modules::account::reorder_accounts(&payload.account_ids).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // [FIX #1166] 排序变动后立即重新加载 TokenManager
    if let Err(e) = state.token_manager.load_accounts().await {
        logger::log_error(&format!(
            "[API] Failed to reload accounts after reorder: {}",
            e
        ));
    }

    Ok(StatusCode::OK)
}

async fn admin_fetch_account_quota(
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let mut account = crate::modules::load_account(&account_id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    let quota = crate::modules::account::fetch_quota_with_retry_forced(&mut account)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: e.to_string(),
                }),
            )
        })?;

    crate::modules::update_account_quota(&account_id, quota.clone()).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    let mut quota = quota;
    quota.ensure_subscription_tier();

    Ok(Json(quota))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToggleProxyRequest {
    enable: bool,
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountPriorityRequest {
    #[serde(deserialize_with = "crate::models::account::deserialize_priority")]
    priority: u8,
    #[serde(
        default,
        alias = "model_priorities",
        deserialize_with = "crate::models::account::deserialize_optional_model_priorities"
    )]
    model_priorities: Option<std::collections::HashMap<String, u8>>,
}

async fn admin_update_account_priority(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
    Json(payload): Json<AccountPriorityRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let has_model_override = payload.model_priorities.is_some();
    let saved_model_priorities = crate::modules::account::update_account_priority_with_models(
        &account_id,
        payload.priority,
        payload.model_priorities,
    )
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    state.token_manager.update_account_model_priorities(
        &account_id,
        payload.priority,
        if has_model_override {
            Some(saved_model_priorities)
        } else {
            None
        },
    );
    Ok(StatusCode::OK)
}

#[derive(Debug, Deserialize)]
struct AccountProjectIdRequest {
    #[serde(default, alias = "projectId")]
    project_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AccountLabelRequest {
    label: String,
}

async fn admin_update_account_project_id(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
    Json(payload): Json<AccountProjectIdRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::modules::account::update_account_project_id(&account_id, payload.project_id.clone())
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    state
        .token_manager
        .update_account_project_id(&account_id, payload.project_id);
    Ok(StatusCode::OK)
}

async fn admin_auto_fetch_account_project_id(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<serde_json::Value>)> {
    let pid = crate::modules::account::auto_fetch_account_project_id(&account_id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e })),
            )
        })?;
    state
        .token_manager
        .update_account_project_id(&account_id, Some(pid.clone()));
    Ok(Json(serde_json::json!(pid)))
}

async fn admin_update_account_label(
    Path(account_id): Path<String>,
    Json(payload): Json<AccountLabelRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::commands::update_account_label(account_id, payload.label)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(StatusCode::OK)
}

async fn admin_toggle_proxy_status(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
    Json(payload): Json<ToggleProxyRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::modules::account::toggle_proxy_status(
        &account_id,
        payload.enable,
        payload.reason.as_deref(),
    )
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // 同步到运行中的反代服务（含固定账号清理与手动恢复时运行态解锁）
    if !payload.enable {
        let pref_id = state.token_manager.get_preferred_account().await;
        if pref_id.as_deref() == Some(&account_id) {
            state.token_manager.set_preferred_account(None).await;
            let _ = crate::modules::config::update_app_config_if(|cfg| {
                if cfg.proxy.preferred_account_id.as_deref() == Some(&account_id) {
                    cfg.proxy.preferred_account_id = None;
                    true
                } else {
                    false
                }
            });
        }
    } else {
        state.token_manager.prepare_manual_enable(&account_id);
    }
    let _ = state.token_manager.reload_account(&account_id).await;

    Ok(StatusCode::OK)
}

async fn admin_clear_account_forbidden(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::modules::account::clear_account_forbidden_lock(&account_id)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e })))?;

    state.token_manager.prepare_manual_enable(&account_id);
    let _ = state.token_manager.reload_account(&account_id).await;

    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct RemoveForbiddenModelRequest {
    #[serde(default)]
    model: Option<String>,
}

async fn admin_remove_account_forbidden_model(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
    Json(payload): Json<RemoveForbiddenModelRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let removed = crate::modules::account::remove_account_forbidden_model(
        &account_id,
        payload.model.as_deref(),
    )
    .map_err(|e| (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e })))?;

    let _ = state.token_manager.reload_account(&account_id).await;
    Ok(Json(removed))
}

async fn admin_warm_up_all_accounts() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)>
{
    let result = crate::commands::warm_up_all_accounts().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(result))
}

async fn admin_warm_up_account(
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let result = crate::commands::warm_up_account(account_id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(result))
}

// Cloudflared Handlers
async fn admin_cloudflared_get_status(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    state
        .cloudflared_state
        .ensure_manager()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;

    let lock = state.cloudflared_state.manager.read().await;
    if let Some(manager) = lock.as_ref() {
        let (installed, version) = manager.check_installed().await;
        let mut status = manager.get_status().await;
        status.installed = installed;
        status.version = version;
        if !installed {
            status.running = false;
            status.url = None;
        }
        Ok(Json(status))
    } else {
        Ok(Json(
            crate::modules::cloudflared::CloudflaredStatus::default(),
        ))
    }
}

async fn admin_cloudflared_install(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    state
        .cloudflared_state
        .ensure_manager()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;

    let lock = state.cloudflared_state.manager.read().await;
    if let Some(manager) = lock.as_ref() {
        let status = manager.install().await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
        Ok(Json(status))
    } else {
        Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: "Manager not initialized".to_string(),
            }),
        ))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloudflaredStartRequest {
    config: crate::modules::cloudflared::CloudflaredConfig,
}

async fn admin_cloudflared_start(
    State(state): State<AppState>,
    Json(payload): Json<CloudflaredStartRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    state
        .cloudflared_state
        .ensure_manager()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;

    let lock = state.cloudflared_state.manager.read().await;
    if let Some(manager) = lock.as_ref() {
        let status = manager.start(payload.config).await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
        Ok(Json(status))
    } else {
        Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: "Manager not initialized".to_string(),
            }),
        ))
    }
}

async fn admin_cloudflared_stop(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    state
        .cloudflared_state
        .ensure_manager()
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;

    let lock = state.cloudflared_state.manager.read().await;
    if let Some(manager) = lock.as_ref() {
        let status = manager.stop().await.map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
        Ok(Json(status))
    } else {
        Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: "Manager not initialized".to_string(),
            }),
        ))
    }
}

// --- Supplementary Account Handlers ---

async fn admin_get_device_profiles(
    State(_state): State<AppState>,
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let profiles = account::get_device_profiles(&account_id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(profiles))
}

async fn admin_list_device_versions(
    State(_state): State<AppState>,
    Path(account_id): Path<String>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let profiles = account::get_device_profiles(&account_id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(profiles))
}

async fn admin_preview_generate_profile(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let profile = crate::modules::device::generate_profile();
    Ok(Json(profile))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BindDeviceProfileWrapper {
    #[serde(default)]
    account_id: String,
    #[serde(alias = "profile")]
    profile_wrapper: DeviceProfileApiWrapper,
}

// 用于 API 的 DeviceProfile 包装器，支持 camelCase 输入
#[derive(Deserialize)]
struct DeviceProfileApiWrapper {
    #[serde(alias = "machineId")]
    machine_id: String,
    #[serde(alias = "macMachineId")]
    mac_machine_id: String,
    #[serde(alias = "devDeviceId")]
    dev_device_id: String,
    #[serde(alias = "sqmId")]
    sqm_id: String,
}

impl From<DeviceProfileApiWrapper> for crate::models::account::DeviceProfile {
    fn from(wrapper: DeviceProfileApiWrapper) -> Self {
        Self {
            machine_id: wrapper.machine_id,
            mac_machine_id: wrapper.mac_machine_id,
            dev_device_id: wrapper.dev_device_id,
            sqm_id: wrapper.sqm_id,
        }
    }
}

async fn admin_bind_device_profile_with_profile(
    State(_state): State<AppState>,
    Path(account_id): Path<String>,
    Json(payload): Json<BindDeviceProfileWrapper>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    // 优先使用 payload 中的 account_id（前端发送的），如果没有则使用路径参数
    let target_account_id = if !payload.account_id.is_empty() {
        &payload.account_id
    } else {
        &account_id
    };

    let profile: crate::models::account::DeviceProfile = payload.profile_wrapper.into();

    let result = account::bind_device_profile_with_profile(target_account_id, profile, None)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(result))
}

async fn admin_restore_original_device(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let msg = account::restore_original_device().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(msg))
}

async fn admin_restore_device_version(
    State(_state): State<AppState>,
    Path((account_id, version_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let profile = account::restore_device_version(&account_id, &version_id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(profile))
}

async fn admin_delete_device_version(
    State(_state): State<AppState>,
    Path((account_id, version_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    account::delete_device_version(&account_id, &version_id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_open_folder(
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    require_unproxied_loopback(peer, &headers)?;
    // Note: In Web mode, this may not actually open a local folder unless the backend handles it.
    // For ABV_Refactor, the backend should use opener to open it on the server (the desktop).
    crate::commands::open_data_folder().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(StatusCode::OK)
}

// --- Import Handlers ---

async fn admin_import_v1_accounts(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let accounts = migration::import_from_v1().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // [FIX #1166] 导入后立即加载
    let _ = state.token_manager.load_accounts().await;

    let current_id = state.account_service.get_current_id().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    let responses: Vec<AccountResponse> = accounts
        .iter()
        .map(|a| to_account_response(a, &current_id))
        .collect();
    Ok(Json(responses))
}

async fn admin_import_from_db(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let account = migration::import_from_db(None).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // [FIX #820] 导入后清除过期的会话绑定
    state.token_manager.clear_all_sessions();

    // [FIX #1166] 导入后立即加载
    let _ = state.token_manager.load_accounts().await;

    let current_id = state.account_service.get_current_id().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(to_account_response(&account, &current_id)))
}

#[derive(Deserialize)]
struct CustomDbRequest {
    path: String,
}

fn resolve_custom_db_path(raw: &str) -> Result<String, &'static str> {
    if raw.contains("..") {
        return Err("非法路径: 不允许目录遍历");
    }
    let canonical_path =
        std::fs::canonicalize(raw).map_err(|_| "非法路径: 目标文件不存在或无法解析")?;
    if !canonical_path.is_file() {
        return Err("非法路径: 目标不是普通文件");
    }
    Ok(canonical_path.to_string_lossy().to_string())
}

async fn admin_import_custom_db(
    State(state): State<AppState>,
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    Json(payload): Json<CustomDbRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    require_unproxied_loopback(peer, &headers)?;
    // [SECURITY] 禁止目录遍历并规范化路径，确保目标为普通文件（放进 spawn_blocking 避免阻塞 Tokio 线程）
    let raw_path = payload.path;
    let path_str = tokio::task::spawn_blocking(move || resolve_custom_db_path(&raw_path))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("路径校验任务异常: {}", e),
                }),
            )
        })?
        .map_err(|msg| {
            (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    error: msg.to_string(),
                }),
            )
        })?;

    let account = migration::import_from_custom_db_path(path_str)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;

    // [FIX #820] 导入后清除过期的会话绑定
    state.token_manager.clear_all_sessions();

    // [FIX #1166] 导入后立即加载
    let _ = state.token_manager.load_accounts().await;

    let current_id = state.account_service.get_current_id().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(to_account_response(&account, &current_id)))
}

async fn admin_sync_account_from_db(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let index = account::load_account_index().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    let current_target = index.current_target_ide.as_deref();
    let is_agy = current_target == Some("agy");
    let is_acp = crate::modules::integration::is_acp_target(current_target);

    // 逻辑参考自 sync_account_from_db command
    let credential = if is_agy {
        crate::modules::integration::read_from_system_keyring_only()
            .map(|state| state.refresh_token)
    } else if is_acp {
        crate::modules::integration::read_acp_credentials().map(|state| state.refresh_token)
    } else {
        migration::get_refresh_token_from_db(current_target)
    };
    let db_refresh_token = match credential {
        Ok(token) => token,
        Err(_e) => {
            return Ok(Json(None));
        }
    };
    let curr_account = account::get_current_account().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    if let Some(acc) = curr_account {
        if acc.token.matches_refresh_token(&db_refresh_token) {
            return Ok(Json(None));
        }
    }

    let account = if is_agy || is_acp {
        let accounts = account::list_accounts().map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
        account::find_agy_account(accounts, &db_refresh_token)
            .map_err(|e| (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e })))?
    } else {
        migration::import_from_db(current_target)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { error: e }),
                )
            })?
    };

    let account_id = account.id.clone();
    account::set_current_account_id_with_target(&account_id, current_target).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    // [FIX #820] 同步后清除过期的会话绑定
    state.token_manager.clear_all_sessions();

    // [FIX #1166] 同步后立即重新加载 TokenManager
    let _ = state.token_manager.load_accounts().await;

    let current_id = state.account_service.get_current_id().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(Some(to_account_response(&account, &current_id))))
}

// --- CLI Sync Handlers ---

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CliSyncStatusRequest {
    app_type: crate::proxy::cli_sync::CliApp,
    proxy_url: String,
}

async fn admin_get_cli_sync_status(
    Json(payload): Json<CliSyncStatusRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::cli_sync::get_cli_sync_status(payload.app_type, payload.proxy_url)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CliSyncRequest {
    app_type: crate::proxy::cli_sync::CliApp,
    proxy_url: String,
    api_key: String,
    pub model: Option<String>,
}

async fn admin_execute_cli_sync(
    Json(payload): Json<CliSyncRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::cli_sync::execute_cli_sync(
        payload.app_type,
        payload.proxy_url,
        payload.api_key,
        payload.model,
    )
    .await
    .map(|_| StatusCode::OK)
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CliRestoreRequest {
    app_type: crate::proxy::cli_sync::CliApp,
}

async fn admin_execute_cli_restore(
    Json(payload): Json<CliRestoreRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::cli_sync::execute_cli_restore(payload.app_type)
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CliConfigContentRequest {
    app_type: crate::proxy::cli_sync::CliApp,
    file_name: Option<String>,
}

async fn admin_get_cli_config_content(
    Json(payload): Json<CliConfigContentRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::cli_sync::get_cli_config_content(payload.app_type, payload.file_name)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

#[derive(Deserialize)]
struct OAuthParams {
    code: Option<String>,
    state: Option<String>,
    #[allow(dead_code)]
    scope: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Renders the OAuth callback failure page. The message may contain untrusted
/// text (query params, upstream error strings), so it is always HTML-escaped.
fn oauth_failure_html(message: &str) -> String {
    format!(
        r#"<html><body style="font-family:sans-serif;text-align:center;padding:50px;"><h1 style="color:red;">❌ Authorization Failed</h1><p>{}</p></body></html>"#,
        crate::utils::html::escape_html(message)
    )
}

/// Outcome of validating an OAuth callback against the active flow, before any side effect.
#[derive(Debug, PartialEq, Eq)]
enum OAuthCallbackPrecheck {
    /// Matching state with an authorization code: safe to exchange.
    Proceed { code: String },
    /// Matching state, but the provider reported an error: the active flow may be cancelled.
    ProviderError { description: String },
    /// Matching state without a usable code or error.
    MissingCode,
    /// No active flow registered: nothing to verify against, never touch flow state.
    RejectNoFlow,
    /// Missing or different state: not our flow, never touch flow state.
    RejectStateMismatch,
}

/// Validates the callback against the active flow's `state` first. Only a callback whose
/// state matches may cancel the flow (provider error) or reach the code exchange, so an
/// unauthenticated request cannot cancel or inject into a login in progress.
fn precheck_oauth_callback(
    active_flow_state: Option<&str>,
    params: &OAuthParams,
) -> OAuthCallbackPrecheck {
    // A flow without a usable (non-blank) state cannot authenticate any callback: treat it
    // as no flow, so an empty `state=` can never match it and nothing is cancelled.
    let Some(expected_state) = active_flow_state.filter(|s| !s.trim().is_empty()) else {
        return OAuthCallbackPrecheck::RejectNoFlow;
    };
    match params.state.as_deref() {
        Some(supplied) if !supplied.trim().is_empty() && supplied == expected_state => {}
        _ => return OAuthCallbackPrecheck::RejectStateMismatch,
    }
    if let Some(err) = params.error.as_ref() {
        let description = params
            .error_description
            .clone()
            .unwrap_or_else(|| err.clone());
        return OAuthCallbackPrecheck::ProviderError { description };
    }
    match params.code.as_ref() {
        Some(c) if !c.trim().is_empty() => OAuthCallbackPrecheck::Proceed { code: c.clone() },
        _ => OAuthCallbackPrecheck::MissingCode,
    }
}

async fn handle_oauth_callback(
    Query(params): Query<OAuthParams>,
    State(state): State<AppState>,
) -> Result<Html<String>, StatusCode> {
    // A legitimate callback always belongs to a flow registered by the desktop or
    // the web login entry point (both store `state` in the shared flow registry).
    // Validate against it before any side effect (cancel / code exchange), which
    // prevents login CSRF, account injection and unauthenticated flow cancellation.
    let flow_context = crate::modules::oauth_server::get_active_oauth_flow_full_context();
    let code =
        match precheck_oauth_callback(flow_context.as_ref().map(|c| c.state.as_str()), &params) {
            OAuthCallbackPrecheck::Proceed { code } => code,
            OAuthCallbackPrecheck::ProviderError { description } => {
                error!(
                    "OAuth callback received error from provider: {}",
                    description
                );
                crate::modules::oauth_server::cancel_oauth_flow();
                return Ok(Html(oauth_failure_html(&format!(
                    "Provider returned error: {}",
                    description
                ))));
            }
            OAuthCallbackPrecheck::MissingCode => {
                return Ok(Html(oauth_failure_html(
                    "Missing authorization code in callback.",
                )));
            }
            OAuthCallbackPrecheck::RejectNoFlow => {
                error!("OAuth callback received without an active OAuth flow, ignoring");
                return Ok(Html(oauth_failure_html(
                    "No active OAuth login flow. Please start the login again from the app.",
                )));
            }
            OAuthCallbackPrecheck::RejectStateMismatch => {
                error!("OAuth callback state mismatch (CSRF protection)");
                return Ok(Html(oauth_failure_html(
                    "Error: OAuth state mismatch (CSRF protection)",
                )));
            }
        };
    let Some(flow_ctx) = flow_context else {
        return Ok(Html(oauth_failure_html(
            "No active OAuth login flow. Please start the login again from the app.",
        )));
    };

    match crate::modules::oauth::exchange_code_with_options(
        &code,
        &flow_ctx.redirect_uri,
        Some(&flow_ctx.client_key),
        Some(&flow_ctx.proxy_options),
    )
    .await
    {
        Ok(token_resp) => {
            if let Err(e) = state
                .account_service
                .process_oauth_token_with_options(token_resp, flow_ctx.proxy_options)
                .await
            {
                error!("Failed to save account in OAuth callback: {}", e);
                return Ok(Html(oauth_failure_html(&format!(
                    "Failed to save account: {}",
                    e
                ))));
            }

            crate::modules::oauth_server::cancel_oauth_flow();

            if let Err(e) = state.token_manager.load_accounts().await {
                error!("Failed to reload accounts after OAuth callback: {}", e);
            }

            // Success HTML
            Ok(Html(
                r#"
                <!DOCTYPE html>
                <html>
                <head>
                    <title>Authorization Successful</title>
                    <style>
                        body { font-family: system-ui, -apple-system, sans-serif; display: flex; flex-direction: column; align-items: center; justify-content: center; min-height: 100vh; margin: 0; background-color: #f9fafb; padding: 20px; box-sizing: border-box; }
                        .card { background: white; padding: 2rem; border-radius: 1.5rem; box-shadow: 0 10px 25px -5px rgb(0 0 0 / 0.1); text-align: center; max-width: 500px; width: 100%; }
                        .icon { font-size: 3rem; margin-bottom: 1rem; }
                        h1 { color: #059669; margin: 0 0 1rem 0; font-size: 1.5rem; }
                        p { color: #4b5563; line-height: 1.5; margin-bottom: 1.5rem; }
                        .fallback-box { background-color: #f3f4f6; padding: 1.25rem; border-radius: 1rem; border: 1px dashed #d1d5db; text-align: left; margin-top: 1.5rem; }
                        .fallback-title { font-weight: 600; font-size: 0.875rem; color: #1f2937; margin-bottom: 0.5rem; display: block; }
                        .fallback-text { font-size: 0.75rem; color: #4b5563; line-height: 1.5; display: block; }
                    </style>
                </head>
                <body>
                    <div class="card">
                        <div class="icon">✅</div>
                        <h1>Authorization Successful</h1>
                        <p>Account credentials have been saved. You can close this window and return to Antigravity Manager.</p>
                        <div class="fallback-box">
                            <span class="fallback-title">What happens next</span>
                            <span class="fallback-text">The application tab will sync and close the login dialog automatically within a few seconds. If not, close this tab and click Refresh in the Accounts list.</span>
                        </div>
                    </div>
                    <script>
                        var payload = { type: 'oauth-success', message: 'login success' };
                        if (window.opener) {
                            try { window.opener.postMessage(payload, '*'); } catch (_) {}
                        }
                        if ('BroadcastChannel' in window) {
                            try {
                                var ch = new BroadcastChannel('abv-oauth-channel');
                                ch.postMessage(payload);
                                ch.close();
                            } catch (_) {}
                        }
                    </script>
                </body>
                </html>
            "#
                .to_string(),
            ))
        }
        Err(e) => {
            error!("OAuth exchange failed: {}", e);
            crate::modules::oauth_server::cancel_oauth_flow();
            Ok(Html(oauth_failure_html(&format!("Error: {}", e))))
        }
    }
}

#[derive(Deserialize, Default)]
struct WebOAuthClientQuery {
    #[serde(
        default,
        alias = "client_key",
        alias = "clientKey",
        alias = "oauthClientKey"
    )]
    oauth_client_key: Option<String>,
    #[serde(default, alias = "proxyId", alias = "proxy_id")]
    proxy_id: Option<String>,
    #[serde(default, alias = "strictProxy", alias = "strict_proxy")]
    strict_proxy: bool,
}

async fn admin_prepare_oauth_url_web(
    Query(client_query): Query<WebOAuthClientQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ErrorResponse>)> {
    let mut proxy_options = crate::proxy::proxy_pool::AddAccountProxyOptions {
        proxy_id: client_query.proxy_id,
        strict_proxy: client_query.strict_proxy,
    }
    .normalized();
    let validated_proxy_id =
        crate::proxy::proxy_pool::validate_add_account_proxy_options(&proxy_options)
            .await
            .map_err(|e| (StatusCode::BAD_REQUEST, Json(ErrorResponse { error: e })))?;
    proxy_options.proxy_id = validated_proxy_id;

    let port = state.security.read().await.port;
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get("host"))
        .and_then(|h| h.to_str().ok());
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|h| h.to_str().ok());
    let redirect_uri =
        get_oauth_redirect_uri(port, host, proto, client_query.oauth_client_key.as_deref());

    let auth_url = crate::modules::oauth_server::prepare_oauth_flow_manually_with_options(
        redirect_uri,
        client_query.oauth_client_key,
        proxy_options,
    )
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    Ok(Json(serde_json::json!({
        "url": auth_url,
    })))
}

fn is_loopback_host_str(host: &str) -> bool {
    let h = host.trim().trim_matches(|c| c == '[' || c == ']');
    h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1"
}

fn is_loopback_url(raw_url: &str) -> bool {
    if let Ok(parsed) = url::Url::parse(raw_url.trim()) {
        if let Some(host) = parsed.host_str() {
            return is_loopback_host_str(host);
        }
    }
    false
}

fn parse_request_host(raw_host: Option<&str>) -> Option<(String, Option<u16>)> {
    let first = raw_host?.split(',').next()?.trim();
    if first.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(&format!("http://{}", first)).ok()?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?.to_string();
    Some((host, parsed.port()))
}

fn resolve_oauth_redirect_uri_with_request(
    port: u16,
    public_url_override: Option<&str>,
    request_host: Option<&str>,
    request_proto: Option<&str>,
    is_builtin_client: bool,
) -> String {
    if let Some(raw_public_url) = public_url_override {
        let base = raw_public_url.trim().trim_end_matches('/');
        if !base.is_empty() {
            if !is_builtin_client || is_loopback_url(base) {
                return format!("{}/auth/callback", base);
            }
            crate::modules::logger::log_warn(&format!(
                "Ignored non-loopback ABV_PUBLIC_URL '{}' for built-in Google OAuth client (loopback required); falling back to request host/localhost:{}",
                base, port
            ));
        }
    }

    if let Some((host_str, explicit_port)) = parse_request_host(request_host) {
        let scheme = match request_proto
            .and_then(|p| p.split(',').next())
            .map(str::trim)
        {
            Some(p) if p.eq_ignore_ascii_case("https") => "https",
            _ => "http",
        };

        if !is_builtin_client {
            let authority = match explicit_port {
                Some(p) => format!("{}:{}", host_str, p),
                None => host_str,
            };
            return format!("{}://{}/auth/callback", scheme, authority);
        }

        // Built-in Google Desktop OAuth clients only accept loopback hosts, but preserve
        // both explicit mapped Docker ports (e.g. :18045 -> :8045) and exact loopback hostnames.
        let target_port = explicit_port.unwrap_or(port);
        if is_loopback_host_str(&host_str) {
            return format!("http://{}:{}/auth/callback", host_str, target_port);
        }
        return format!("http://localhost:{}/auth/callback", target_port);
    }

    format!("http://localhost:{}/auth/callback", port)
}

#[cfg_attr(not(test), allow(dead_code))]
fn resolve_oauth_redirect_uri(
    port: u16,
    public_url_override: Option<&str>,
    is_builtin_client: bool,
) -> String {
    resolve_oauth_redirect_uri_with_request(
        port,
        public_url_override,
        None,
        None,
        is_builtin_client,
    )
}

fn get_oauth_redirect_uri(
    port: u16,
    host: Option<&str>,
    proto: Option<&str>,
    client_key: Option<&str>,
) -> String {
    let public_url = std::env::var("ABV_PUBLIC_URL").ok();
    let is_builtin = crate::modules::oauth::is_builtin_oauth_client(client_key);
    resolve_oauth_redirect_uri_with_request(port, public_url.as_deref(), host, proto, is_builtin)
}

// ============================================================================
// Security / IP Management Handlers
// ============================================================================

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IpAccessLogQuery {
    #[serde(default = "default_page")]
    page: usize,
    #[serde(default = "default_page_size")]
    page_size: usize,
    search: Option<String>,
    #[serde(default)]
    blocked_only: bool,
}

fn default_page() -> usize {
    1
}
fn default_page_size() -> usize {
    50
}

#[derive(Serialize)]
struct IpAccessLogResponse {
    logs: Vec<crate::modules::security_db::IpAccessLog>,
    total: usize,
}

async fn admin_get_ip_access_logs(
    Query(q): Query<IpAccessLogQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let offset = (q.page.max(1) - 1) * q.page_size;
    let logs =
        security_db::get_ip_access_logs(q.page_size, offset, q.search.as_deref(), q.blocked_only)
            .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;

    let total = logs.len(); // Simple total

    Ok(Json(IpAccessLogResponse { logs, total }))
}

async fn admin_clear_ip_access_logs() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)>
{
    security_db::clear_ip_access_logs().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(StatusCode::OK)
}

#[derive(Serialize)]
struct IpStatsResponse {
    total_requests: usize,
    unique_ips: usize,
    blocked_requests: usize,
    top_ips: Vec<crate::modules::security_db::IpRanking>,
}

async fn admin_get_ip_stats() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let stats = security_db::get_ip_stats().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    let top_ips = security_db::get_top_ips(10, 24).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    let response = IpStatsResponse {
        total_requests: stats.total_requests as usize,
        unique_ips: stats.unique_ips as usize,
        blocked_requests: stats.blocked_count as usize,
        top_ips,
    };
    Ok(Json(response))
}

#[derive(Deserialize)]
struct IpTokenStatsQuery {
    limit: Option<usize>,
    hours: Option<i64>,
}

async fn admin_get_ip_token_stats(
    Query(q): Query<IpTokenStatsQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let stats = proxy_db::get_token_usage_by_ip(q.limit.unwrap_or(100), q.hours.unwrap_or(720))
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    Ok(Json(stats))
}

async fn admin_get_ip_blacklist() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let list = security_db::get_blacklist().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(list))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddBlacklistRequest {
    ip_pattern: String,
    reason: Option<String>,
    expires_at: Option<i64>,
}

async fn admin_add_ip_to_blacklist(
    Json(req): Json<AddBlacklistRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    security_db::add_to_blacklist(
        &req.ip_pattern,
        req.reason.as_deref(),
        req.expires_at,
        "manual",
    )
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoveIpRequest {
    ip_pattern: String,
}

async fn admin_remove_ip_from_blacklist(
    Query(q): Query<RemoveIpRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let entries = security_db::get_blacklist().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    if let Some(entry) = entries.iter().find(|e| e.ip_pattern == q.ip_pattern) {
        security_db::remove_from_blacklist(&entry.id).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    } else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("IP pattern {} not found", q.ip_pattern),
            }),
        ));
    }

    Ok(StatusCode::OK)
}

async fn admin_clear_ip_blacklist() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)>
{
    let entries = security_db::get_blacklist().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    for entry in entries {
        security_db::remove_from_blacklist(&entry.id).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    }
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckIpQuery {
    ip: String,
}

async fn admin_check_ip_in_blacklist(
    Query(q): Query<CheckIpQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let result = security_db::is_ip_in_blacklist(&q.ip).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(serde_json::json!({ "result": result })))
}

async fn admin_get_ip_whitelist() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let list = security_db::get_whitelist().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(list))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddWhitelistRequest {
    ip_pattern: String,
    description: Option<String>,
}

async fn admin_add_ip_to_whitelist(
    Json(req): Json<AddWhitelistRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    security_db::add_to_whitelist(&req.ip_pattern, req.description.as_deref()).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(StatusCode::CREATED)
}

async fn admin_remove_ip_from_whitelist(
    Query(q): Query<RemoveIpRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let entries = security_db::get_whitelist().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    if let Some(entry) = entries.iter().find(|e| e.ip_pattern == q.ip_pattern) {
        security_db::remove_from_whitelist(&entry.id).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    } else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(ErrorResponse {
                error: format!("IP pattern {} not found", q.ip_pattern),
            }),
        ));
    }
    Ok(StatusCode::OK)
}

async fn admin_clear_ip_whitelist() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)>
{
    let entries = security_db::get_whitelist().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    for entry in entries {
        security_db::remove_from_whitelist(&entry.id).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })?;
    }
    Ok(StatusCode::OK)
}

async fn admin_check_ip_in_whitelist(
    Query(q): Query<CheckIpQuery>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let result = security_db::is_ip_in_whitelist(&q.ip).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;
    Ok(Json(serde_json::json!({ "result": result })))
}

async fn admin_get_security_config(
    State(_state): State<AppState>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let app_config = crate::modules::config::load_app_config().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
    })?;

    Ok(Json(app_config.proxy.security_monitor))
}

#[derive(Deserialize)]
struct UpdateSecurityConfigWrapper {
    config: crate::proxy::config::SecurityMonitorConfig,
}

async fn admin_update_security_config(
    State(state): State<AppState>,
    Json(payload): Json<UpdateSecurityConfigWrapper>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let _publication = config::lock_config_publication().await.map_err(|error| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorResponse { error }),
        )
    })?;
    let security_cfg = payload.config;
    let app_config = crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.security_monitor = security_cfg;
    })
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })?;

    {
        let mut sec = state.security.write().await;
        *sec = crate::proxy::ProxySecurityConfig::from_proxy_config(&app_config.proxy);
        tracing::info!("[Security] Runtime security config hot-reloaded via Web API");
    }

    Ok(StatusCode::OK)
}

// --- Debug Console Handlers ---

async fn admin_enable_debug_console() -> impl IntoResponse {
    crate::modules::log_bridge::enable_log_bridge();
    StatusCode::OK
}

async fn admin_disable_debug_console() -> impl IntoResponse {
    crate::modules::log_bridge::disable_log_bridge();
    StatusCode::OK
}

async fn admin_is_debug_console_enabled() -> impl IntoResponse {
    Json(crate::modules::log_bridge::is_log_bridge_enabled())
}

async fn admin_get_debug_file_usage(
    State(state): State<AppState>,
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    require_unproxied_loopback(peer, &headers)?;
    let cfg = state.debug_logging.read().await.clone();
    run_blocking_json(move || crate::proxy::debug_logger::debug_file_usage(&cfg)).await
}

#[derive(Deserialize)]
struct ClearDebugFilesRequest {
    #[serde(alias = "expectedDir")]
    expected_dir: String,
}

async fn admin_clear_debug_files(
    State(state): State<AppState>,
    peer: Option<axum::extract::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    body: Option<Json<ClearDebugFilesRequest>>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    require_unproxied_loopback(peer, &headers)?;
    let expected_dir = body.map(|Json(req)| req.expected_dir).unwrap_or_default();
    let cfg = state.debug_logging.read().await.clone();
    run_blocking_json(move || crate::proxy::debug_logger::clear_debug_files(&cfg, &expected_dir))
        .await
}

async fn admin_get_debug_console_logs() -> impl IntoResponse {
    let logs = crate::modules::log_bridge::get_buffered_logs();
    Json(logs)
}

async fn admin_clear_debug_console_logs() -> impl IntoResponse {
    crate::modules::log_bridge::clear_log_buffer();
    StatusCode::OK
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpencodeSyncStatusRequest {
    proxy_url: String,
}

async fn admin_get_opencode_sync_status(
    Json(payload): Json<OpencodeSyncStatusRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::opencode_sync::get_opencode_sync_status(payload.proxy_url)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

async fn admin_get_opencode_families() -> impl IntoResponse {
    Json(crate::proxy::opencode_sync::get_canonical_families())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpencodeSyncRequest {
    proxy_url: String,
    api_key: String,
    #[serde(default)]
    sync_accounts: bool,
    pub models: Option<Vec<crate::proxy::opencode_sync::ModelInput>>,
}

async fn admin_execute_opencode_sync(
    Json(payload): Json<OpencodeSyncRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::opencode_sync::execute_opencode_sync(
        payload.proxy_url,
        payload.api_key,
        Some(payload.sync_accounts),
        payload.models,
    )
    .await
    .map(|_| StatusCode::OK)
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpencodeOpenaiSyncRequest {
    proxy_url: String,
    api_key: String,
    #[serde(default)]
    provider_id: Option<String>,
    #[serde(default)]
    provider_name: Option<String>,
    models: Option<Vec<crate::proxy::opencode_sync::ModelInput>>,
}

async fn admin_execute_opencode_openai_sync(
    Json(payload): Json<OpencodeOpenaiSyncRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::opencode_sync::execute_opencode_openai_sync(
        payload.proxy_url,
        payload.api_key,
        payload.provider_id,
        payload.provider_name,
        payload.models,
    )
    .await
    .map(|_| StatusCode::OK)
    .map_err(|e| {
        let status = if crate::proxy::opencode_sync::is_provider_validation_error(&e) {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        (status, Json(ErrorResponse { error: e }))
    })
}

async fn admin_get_opencode_providers(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::opencode_sync::get_opencode_providers()
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpencodeRemoveProviderRequest {
    provider_id: String,
}

async fn admin_execute_opencode_remove_provider(
    Json(payload): Json<OpencodeRemoveProviderRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::opencode_sync::execute_opencode_remove_provider(payload.provider_id)
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| {
            let status = if crate::proxy::opencode_sync::is_provider_validation_error(&e) {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (status, Json(ErrorResponse { error: e }))
        })
}

async fn admin_execute_opencode_restore(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::opencode_sync::execute_opencode_restore()
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetOpencodeConfigRequest {
    file_name: Option<String>,
}

async fn admin_get_opencode_config_content(
    Json(payload): Json<GetOpencodeConfigRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    let file_name = payload.file_name;
    tokio::task::spawn_blocking(move || {
        crate::proxy::opencode_sync::read_opencode_config_content(file_name)
    })
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: e.to_string(),
            }),
        )
    })?
    .map(Json)
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpencodeClearRequest {
    proxy_url: Option<String>,
    clear_legacy: Option<bool>,
}

async fn admin_execute_opencode_clear(
    Json(payload): Json<OpencodeClearRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::opencode_sync::execute_opencode_clear(payload.proxy_url, payload.clear_legacy)
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

// ── Hermes Agent Sync Admin Handlers ──

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HermesSyncStatusRequest {
    #[serde(default)]
    proxy_url: Option<String>,
}

async fn admin_get_hermes_sync_status(
    Json(payload): Json<HermesSyncStatusRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::hermes_sync::get_hermes_sync_status(payload.proxy_url)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HermesSyncRequest {
    proxy_url: String,
    api_key: String,
    discover_models: bool,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    activate: bool,
    #[serde(default)]
    default_model: Option<String>,
}

async fn admin_execute_hermes_sync(
    Json(payload): Json<HermesSyncRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::hermes_sync::execute_hermes_sync(
        payload.proxy_url,
        payload.api_key,
        payload.discover_models,
        payload.models,
        payload.activate,
        payload.default_model,
    )
    .await
    .map(|_| StatusCode::OK)
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })
}

async fn admin_execute_hermes_restore(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::hermes_sync::execute_hermes_restore()
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

async fn admin_execute_hermes_clear() -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)>
{
    crate::proxy::hermes_sync::execute_hermes_clear()
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

async fn admin_get_hermes_config_content(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::hermes_sync::get_hermes_config_content()
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

// ── OpenClaw Sync Admin Handlers ──

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenClawSyncStatusRequest {
    #[serde(default)]
    proxy_url: Option<String>,
}

async fn admin_get_openclaw_sync_status(
    Json(payload): Json<OpenClawSyncStatusRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::openclaw_sync::get_openclaw_sync_status(payload.proxy_url)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenClawSyncRequest {
    proxy_url: String,
    api_key: String,
    #[serde(default = "default_openclaw_target_version")]
    target_version: String,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    activate: bool,
    #[serde(default)]
    default_model: Option<String>,
}

fn default_openclaw_target_version() -> String {
    "v2".to_string()
}

async fn admin_execute_openclaw_sync(
    Json(payload): Json<OpenClawSyncRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::openclaw_sync::execute_openclaw_sync(
        payload.proxy_url,
        payload.api_key,
        payload.target_version,
        payload.models,
        payload.activate,
        payload.default_model,
    )
    .await
    .map(|_| StatusCode::OK)
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { error: e }),
        )
    })
}

async fn admin_execute_openclaw_restore(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::openclaw_sync::execute_openclaw_restore()
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

async fn admin_execute_openclaw_clear(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::openclaw_sync::execute_openclaw_clear()
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

async fn admin_get_openclaw_config_content(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::openclaw_sync::get_openclaw_config_content()
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

// ── Droid (Factory CLI) Sync Admin Handlers ──

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DroidSyncStatusRequest {
    #[serde(alias = "proxy_url")]
    proxy_url: String,
}

async fn admin_get_droid_sync_status(
    Json(payload): Json<DroidSyncStatusRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::droid_sync::get_droid_sync_status(payload.proxy_url)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DroidSyncRequest {
    #[serde(alias = "custom_models")]
    custom_models: Vec<serde_json::Value>,
}

async fn admin_execute_droid_sync(
    Json(payload): Json<DroidSyncRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::droid_sync::execute_droid_sync(payload.custom_models)
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

async fn admin_execute_droid_restore(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::droid_sync::execute_droid_restore()
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

async fn admin_get_droid_config_content(
) -> Result<impl IntoResponse, (StatusCode, Json<ErrorResponse>)> {
    crate::proxy::droid_sync::get_droid_config_content()
        .await
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { error: e }),
            )
        })
}

#[cfg(test)]
mod image_scheduler_tests {
    use super::{build_image_scheduler, ImagePermit, ImageScheduler};
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot, Semaphore};
    use tokio::task::JoinSet;

    async fn acquire(scheduler: &Arc<ImageScheduler>, account_ids: &[String]) -> ImagePermit {
        let mut changes = scheduler.subscribe_changes();
        loop {
            changes.borrow_and_update();
            for account_id in account_ids {
                if let Some(permit) = scheduler.try_acquire(account_id) {
                    return permit;
                }
            }
            changes.changed().await.unwrap();
        }
    }

    #[tokio::test]
    async fn task_image_scheduler_enforces_each_account_capacity_and_queues_excess() {
        let account_ids: Vec<String> = (0..3).map(|index| format!("account-{index}")).collect();
        let scheduler = build_image_scheduler(account_ids.clone(), 2);
        let release_gate = std::sync::Arc::new(Semaphore::new(0));
        let (started_tx, mut started_rx) = mpsc::channel(8);
        let mut tasks = JoinSet::new();

        for task_index in 0..8 {
            let scheduler = scheduler.clone();
            let account_ids = account_ids.clone();
            let release_gate = release_gate.clone();
            let started_tx = started_tx.clone();
            tasks.spawn(async move {
                let permit = acquire(&scheduler, &account_ids).await;
                started_tx
                    .send((task_index, permit.account_id.clone()))
                    .await
                    .unwrap();
                let release = release_gate.acquire().await.unwrap();
                release.forget();
            });
        }
        drop(started_tx);

        let mut per_account = HashMap::new();
        for _ in 0..6 {
            let (_, account_id) = tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
                .await
                .unwrap()
                .unwrap();
            *per_account.entry(account_id).or_insert(0) += 1;
        }
        assert_eq!(per_account.len(), 3);
        assert!(per_account.values().all(|count| *count == 2));
        assert_eq!(scheduler.available_slots(), 0);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), started_rx.recv())
                .await
                .is_err()
        );

        release_gate.add_permits(1);
        tasks.join_next().await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
            .await
            .unwrap()
            .unwrap();
        release_gate.add_permits(8);
        while let Some(task) = tasks.join_next().await {
            task.unwrap();
        }
    }

    #[tokio::test]
    async fn task_image_permits_release_and_account_sync_preserves_inflight_usage() {
        let account_ids = vec!["account-1".to_string()];
        let scheduler = build_image_scheduler(account_ids.clone(), 1);
        let mut tasks = JoinSet::new();

        let success_scheduler = scheduler.clone();
        let success_accounts = account_ids.clone();
        tasks.spawn(async move {
            let _permit = acquire(&success_scheduler, &success_accounts).await;
            Ok::<(), ()>(())
        });
        assert!(tasks.join_next().await.unwrap().unwrap().is_ok());
        assert_eq!(scheduler.available_slots(), 1);

        let failure_scheduler = scheduler.clone();
        let failure_accounts = account_ids.clone();
        tasks.spawn(async move {
            let _permit = acquire(&failure_scheduler, &failure_accounts).await;
            Err::<(), ()>(())
        });
        assert!(tasks.join_next().await.unwrap().unwrap().is_err());
        assert_eq!(scheduler.available_slots(), 1);

        let (acquired_tx, acquired_rx) = oneshot::channel();
        let cancelled_scheduler = scheduler.clone();
        let cancelled_accounts = account_ids.clone();
        let cancelled = tokio::spawn(async move {
            let _permit = acquire(&cancelled_scheduler, &cancelled_accounts).await;
            let _ = acquired_tx.send(());
            std::future::pending::<()>().await;
        });
        acquired_rx.await.unwrap();
        assert_eq!(scheduler.in_use_for("account-1"), 1);
        cancelled.abort();
        assert!(cancelled.await.unwrap_err().is_cancelled());
        assert_eq!(scheduler.available_slots(), 1);

        let permit = acquire(&scheduler, &account_ids).await;
        scheduler.sync_accounts(Vec::new());
        scheduler.sync_accounts(account_ids.clone());
        assert!(scheduler.try_acquire("account-1").is_none());
        drop(permit);
        assert_eq!(scheduler.available_slots(), 1);
    }

    #[test]
    fn dual_channel_web_response_exposes_only_channel_names() {
        let legacy = crate::models::TokenData::new(
            "secret-at".into(),
            "secret-rt".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some("antigravity".into()));
        let mut newer = legacy
            .clone()
            .with_oauth_client_key(Some("antigravity_unified".into()));
        newer.merge_authorization(&legacy);
        let account = crate::models::Account::new("test".into(), "a@example.invalid".into(), newer);
        let payload = serde_json::to_value(super::to_account_response(&account, &None)).unwrap();
        assert_eq!(
            payload["oauth_channels"],
            serde_json::json!(["antigravity", "antigravity_unified"])
        );
        assert!(!payload.to_string().contains("secret-"));
    }

    #[test]
    fn account_priority_web_response_preserves_saved_and_default_values() {
        let token = crate::models::TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = crate::models::Account::new(
            "test-priority".into(),
            "test-priority@test.invalid".into(),
            token,
        );

        for priority in [7, 50] {
            account.priority = priority;
            let payload =
                serde_json::to_value(super::to_account_response(&account, &None)).unwrap();
            assert_eq!(payload.get("priority"), Some(&serde_json::json!(priority)));
            assert!(payload.get("model_priorities").is_none());
        }

        account
            .model_priorities
            .insert("gemini-4-argon".to_string(), 5);
        account.model_priorities.insert("claude".to_string(), 80);
        let payload = serde_json::to_value(super::to_account_response(&account, &None)).unwrap();
        assert_eq!(
            payload.get("model_priorities"),
            Some(&serde_json::json!({
                "gemini-4-argon": 5,
                "claude": 80
            }))
        );
    }

    #[test]
    fn test_switch_request_deserialization_with_and_without_target_ide() {
        use super::SwitchRequest;
        let with_ide: SwitchRequest =
            serde_json::from_str(r#"{"accountId": "acc_1", "targetIde": "agy"}"#).unwrap();
        assert_eq!(with_ide.account_id, "acc_1");
        assert_eq!(with_ide.target_ide.as_deref(), Some("agy"));

        let without_ide: SwitchRequest = serde_json::from_str(r#"{"accountId": "acc_2"}"#).unwrap();
        assert_eq!(without_ide.account_id, "acc_2");
        assert_eq!(without_ide.target_ide, None);
    }

    #[tokio::test]
    async fn test_bind_tcp_listener_and_reuse() {
        let port = 18099;
        let listener1 =
            super::bind_tcp_listener("127.0.0.1", port).expect("first bind should succeed");
        drop(listener1);
        let listener2 = super::bind_tcp_listener("127.0.0.1", port)
            .expect("immediate re-bind must succeed with SO_REUSEADDR");
        drop(listener2);
    }

    #[tokio::test]
    async fn test_bind_tcp_listener_wildcard_dual_stack() {
        let port = 18100;
        let listener = super::bind_tcp_listener("0.0.0.0", port)
            .expect("wildcard dual-stack bind should succeed");
        drop(listener);
        let listener_v6 = super::bind_tcp_listener("::", port)
            .expect("wildcard v6 dual-stack bind should succeed");
        drop(listener_v6);
    }
}

#[cfg(test)]
mod save_update_settings_payload_tests {
    use super::{resolve_oauth_redirect_uri, SaveUpdateSettingsPayload};
    use crate::modules::update_checker::UpdateChannel;

    #[test]
    fn accepts_wrapped_web_invoke_body() {
        // 复现 Issue #3754：Web 模式前端经 invoke 映射发送的 {"settings": {...}}
        let payload: SaveUpdateSettingsPayload = serde_json::from_value(serde_json::json!({
            "settings": { "auto_check": false, "update_channel": "beta" }
        }))
        .expect("wrapped web body should deserialize");

        let patch = payload.into_patch();
        assert_eq!(patch.auto_check, Some(false));
        assert_eq!(patch.update_channel, Some(UpdateChannel::Beta));
        assert_eq!(patch.last_check_time, None);
        assert!(!patch.is_empty());
    }

    #[test]
    fn accepts_flat_headless_body() {
        let payload: SaveUpdateSettingsPayload = serde_json::from_value(serde_json::json!({
            "auto_check": true,
            "last_check_time": 0,
            "check_interval_hours": 12,
            "update_channel": "stable"
        }))
        .expect("flat headless body should deserialize");

        let patch = payload.into_patch();
        assert_eq!(patch.auto_check, Some(true));
        assert_eq!(patch.last_check_time, Some(0));
        assert_eq!(patch.check_interval_hours, Some(12));
        assert_eq!(patch.update_channel, Some(UpdateChannel::Stable));
    }

    #[test]
    fn empty_patch_material_is_rejected() {
        let payload: SaveUpdateSettingsPayload =
            serde_json::from_value(serde_json::json!({ "unknown": 1 })).unwrap();
        assert!(payload.into_patch().is_empty());
    }

    #[test]
    fn batch_import_payload_accepts_wrapped_and_bare() {
        use super::BatchImportPayload;
        // 1. 验证 Web 模式下 invoke("batch_import_accounts", { entries }) 发出的 {"entries": [...]}
        let wrapped: BatchImportPayload = serde_json::from_value(serde_json::json!({
            "entries": [
                { "email": "test@example.com", "refresh_token": "1//test_rt" }
            ]
        }))
        .expect("wrapped payload should deserialize");
        let entries = wrapped.into_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].email.as_deref(), Some("test@example.com"));

        // 2. 验证原生 API POST 的裸数组 [...]
        let bare: BatchImportPayload = serde_json::from_value(serde_json::json!([
            { "email": "bare@example.com", "refresh_token": "1//bare_rt" }
        ]))
        .expect("bare payload should deserialize");
        let entries = bare.into_entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].email.as_deref(), Some("bare@example.com"));
    }

    #[test]
    fn test_resolve_oauth_redirect_uri_loopback_guard() {
        assert_eq!(
            resolve_oauth_redirect_uri(8045, None, true),
            "http://localhost:8045/auth/callback"
        );
        assert_eq!(
            resolve_oauth_redirect_uri(8045, Some("https://my-domain.example.com/"), true),
            "http://localhost:8045/auth/callback"
        );
        assert_eq!(
            resolve_oauth_redirect_uri(8045, Some("http://127.0.0.1:18045/"), true),
            "http://127.0.0.1:18045/auth/callback"
        );
        assert_eq!(
            resolve_oauth_redirect_uri(8045, Some("http://localhost:18045/"), true),
            "http://localhost:18045/auth/callback"
        );
        assert_eq!(
            resolve_oauth_redirect_uri(8045, Some("https://my-domain.example.com/"), false),
            "https://my-domain.example.com/auth/callback"
        );
    }

    #[test]
    fn test_resolve_oauth_redirect_uri_with_request_docker_and_nas() {
        use super::resolve_oauth_redirect_uri_with_request;

        // Docker mapped port on 127.0.0.1 keeps exact loopback host + external port
        assert_eq!(
            resolve_oauth_redirect_uri_with_request(
                8045,
                None,
                Some("127.0.0.1:18045"),
                None,
                true
            ),
            "http://127.0.0.1:18045/auth/callback"
        );
        // Docker mapped port accessed via NAS LAN IP keeps mapped port while using localhost for built-in client
        assert_eq!(
            resolve_oauth_redirect_uri_with_request(
                8045,
                None,
                Some("192.168.1.50:18045"),
                None,
                true
            ),
            "http://localhost:18045/auth/callback"
        );
        // Non-builtin custom OAuth client honors proxy host + scheme
        assert_eq!(
            resolve_oauth_redirect_uri_with_request(
                8045,
                None,
                Some("nas.local:18045"),
                Some("https"),
                false
            ),
            "https://nas.local:18045/auth/callback"
        );
        // Rejects malformed Host header injection cleanly
        assert_eq!(
            resolve_oauth_redirect_uri_with_request(
                8045,
                None,
                Some("evil.com/path?x=1"),
                None,
                false
            ),
            "http://localhost:8045/auth/callback"
        );
    }
}

#[cfg(test)]
mod admin_test_model_tests {
    use super::*;
    use crate::modules::probe::ProbeSelectionError;

    #[test]
    fn test_probe_selection_error_status_mapping() {
        let (no_candidates, _) = probe_selection_error_response(ProbeSelectionError::NoCandidates);
        assert_eq!(no_candidates, StatusCode::BAD_REQUEST);

        let (all_failed, _) =
            probe_selection_error_response(ProbeSelectionError::AllCandidatesFailed {
                reasons: vec!["account@example.com: token refresh failed".to_string()],
            });
        assert_eq!(all_failed, StatusCode::BAD_GATEWAY);
    }

    #[test]
    fn test_admin_test_model_request_deserialization() {
        use super::AdminTestModelRequest;

        // 1. 带 targetAccountId 的请求（Web 前端单模型测试）
        let with_account: AdminTestModelRequest = serde_json::from_value(serde_json::json!({
            "model": "gemini-2.5-pro",
            "targetAccountId": "acc-12345"
        }))
        .expect("should deserialize with targetAccountId");
        assert_eq!(with_account.model, "gemini-2.5-pro");
        assert_eq!(with_account.target_account_id.as_deref(), Some("acc-12345"));

        // 2. targetAccountId 为 null（Web 前端自动调度模式）
        let auto_dispatch_null: AdminTestModelRequest = serde_json::from_value(serde_json::json!({
            "model": "gemini-2.5-flash",
            "targetAccountId": null
        }))
        .expect("should deserialize with null targetAccountId");
        assert_eq!(auto_dispatch_null.model, "gemini-2.5-flash");
        assert_eq!(auto_dispatch_null.target_account_id, None);

        // 3. 缺少 targetAccountId 字段（原生 API 调用）
        let bare: AdminTestModelRequest = serde_json::from_value(serde_json::json!({
            "model": "claude-sonnet-4-5"
        }))
        .expect("should deserialize without targetAccountId");
        assert_eq!(bare.model, "claude-sonnet-4-5");
        assert_eq!(bare.target_account_id, None);
    }
}

#[cfg(test)]
mod oauth_callback_tests {
    use super::{oauth_failure_html, precheck_oauth_callback, OAuthCallbackPrecheck, OAuthParams};

    fn params(
        code: Option<&str>,
        state: Option<&str>,
        error: Option<&str>,
        error_description: Option<&str>,
    ) -> OAuthParams {
        OAuthParams {
            code: code.map(str::to_string),
            state: state.map(str::to_string),
            scope: None,
            error: error.map(str::to_string),
            error_description: error_description.map(str::to_string),
        }
    }

    #[test]
    fn precheck_rejects_when_no_active_flow() {
        // Neither a code nor a provider error may act without a registered flow.
        for p in [
            params(Some("c"), Some("s1"), None, None),
            params(None, Some("s1"), Some("access_denied"), None),
            params(None, None, Some("access_denied"), None),
        ] {
            assert_eq!(
                precheck_oauth_callback(None, &p),
                OAuthCallbackPrecheck::RejectNoFlow
            );
        }
    }

    #[test]
    fn precheck_provider_error_with_wrong_or_missing_state_is_rejected_not_cancelled() {
        // Only `ProviderError` makes the handler cancel the flow; these must never produce it.
        for p in [
            params(None, Some("other"), Some("access_denied"), None),
            params(None, None, Some("access_denied"), Some("denied")),
        ] {
            assert_eq!(
                precheck_oauth_callback(Some("s1"), &p),
                OAuthCallbackPrecheck::RejectStateMismatch
            );
        }
    }

    #[test]
    fn precheck_rejects_code_with_wrong_or_missing_state() {
        for p in [
            params(Some("c"), Some("other"), None, None),
            params(Some("c"), None, None, None),
        ] {
            assert_eq!(
                precheck_oauth_callback(Some("s1"), &p),
                OAuthCallbackPrecheck::RejectStateMismatch
            );
        }
    }

    #[test]
    fn precheck_rejects_empty_active_state_with_empty_callback_state() {
        // An empty active state must not be matched by an empty `state=`.
        for active in [Some(""), Some("   ")] {
            for supplied in [Some(""), Some("   "), None] {
                let p = params(Some("c"), supplied, None, None);
                assert_eq!(
                    precheck_oauth_callback(active, &p),
                    OAuthCallbackPrecheck::RejectNoFlow,
                    "active={active:?} supplied={supplied:?}"
                );
            }
        }
    }

    #[test]
    fn precheck_rejects_valid_active_state_with_empty_callback_state() {
        for supplied in [Some(""), Some("  ")] {
            let p = params(Some("c"), supplied, None, None);
            assert_eq!(
                precheck_oauth_callback(Some("s1"), &p),
                OAuthCallbackPrecheck::RejectStateMismatch
            );
        }
    }

    #[test]
    fn precheck_empty_active_state_with_provider_error_is_rejected_not_cancelled() {
        // Only `ProviderError` cancels the flow; an empty-state flow must never yield it.
        for supplied in [Some(""), None] {
            let p = params(None, supplied, Some("access_denied"), Some("denied"));
            let out = precheck_oauth_callback(Some(""), &p);
            assert_eq!(out, OAuthCallbackPrecheck::RejectNoFlow);
            assert!(!matches!(out, OAuthCallbackPrecheck::ProviderError { .. }));
        }
    }

    #[test]
    fn precheck_matching_state_with_provider_error_cancels() {
        let p = params(None, Some("s1"), Some("access_denied"), Some("User denied"));
        assert_eq!(
            precheck_oauth_callback(Some("s1"), &p),
            OAuthCallbackPrecheck::ProviderError {
                description: "User denied".to_string()
            }
        );
        let p = params(None, Some("s1"), Some("access_denied"), None);
        assert_eq!(
            precheck_oauth_callback(Some("s1"), &p),
            OAuthCallbackPrecheck::ProviderError {
                description: "access_denied".to_string()
            }
        );
    }

    #[test]
    fn precheck_matching_state_with_code_proceeds() {
        let p = params(Some("4/0Acode"), Some("s1"), None, None);
        assert_eq!(
            precheck_oauth_callback(Some("s1"), &p),
            OAuthCallbackPrecheck::Proceed {
                code: "4/0Acode".to_string()
            }
        );
    }

    #[test]
    fn precheck_matching_state_without_usable_code_is_missing_code() {
        for p in [
            params(None, Some("s1"), None, None),
            params(Some("  "), Some("s1"), None, None),
        ] {
            assert_eq!(
                precheck_oauth_callback(Some("s1"), &p),
                OAuthCallbackPrecheck::MissingCode
            );
        }
    }

    #[test]
    fn failure_html_escapes_script_tag() {
        let html = oauth_failure_html("<script>alert(1)</script>");
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    }

    #[test]
    fn failure_html_escapes_attribute_breakout() {
        let html = oauth_failure_html(r#""><img src=x onerror=alert(1)>"#);
        assert!(!html.contains("<img"));
        assert!(html.contains("&quot;&gt;&lt;img src=x onerror=alert(1)&gt;"));
    }

    #[test]
    fn failure_html_keeps_plain_message() {
        let html = oauth_failure_html("Missing authorization code in callback.");
        assert!(html.contains("<p>Missing authorization code in callback.</p>"));
        assert!(html.contains("Authorization Failed"));
    }
}

#[cfg(test)]
pub(crate) mod admin_parity_tests {
    use super::{
        DroidSyncRequest, DroidSyncStatusRequest, LogsFilterQuery, SetPreferredAccountRequest,
        StatsPeriodQuery,
    };

    #[tokio::test]
    async fn debug_usage_matches_desktop_and_reflects_live_directory_changes() {
        use axum::response::IntoResponse;
        let guard = crate::modules::config::TestDataDirGuard::new("debug_usage");
        let state = build_test_app_state(guard.dir.clone());
        let root = guard.dir.join("debug_logs");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("20261201_121314.111_demo_original_request.json"),
            b"{}",
        )
        .unwrap();
        let desktop = crate::commands::get_debug_file_usage().await.unwrap();
        assert_eq!((desktop.file_count, desktop.total_bytes), (1, 2));
        for expected in [1, 0] {
            let peer = axum::extract::ConnectInfo("127.0.0.1:10001".parse().unwrap());
            let response = super::admin_get_debug_file_usage(
                axum::extract::State(state.clone()),
                Some(axum::extract::Extension(peer)),
                axum::http::HeaderMap::new(),
            )
            .await
            .unwrap()
            .into_response();
            let bytes = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let expected_dir = if expected == 1 {
                guard.dir.join("debug_logs")
            } else {
                guard.dir.join("missing")
            };
            assert_eq!(
                body,
                serde_json::json!({
                    "file_count": expected,
                    "total_bytes": 2 * expected,
                    "managed_file_count": 0,
                    "managed_bytes": 0,
                    "resolved_dir": expected_dir.to_string_lossy().into_owned(),
                })
            );
            state.debug_logging.write().await.output_dir =
                Some(guard.dir.join("missing").to_string_lossy().into_owned());
        }
    }

    async fn local_stats_fixture_subprocess(test: &str, home_mode: &str) {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let chats = home.join(".gemini/tmp/project/chats");
        std::fs::create_dir_all(&chats).unwrap();
        std::fs::write(
            chats.join("session-fixture.jsonl"),
            concat!(
                "{\"sessionId\":\"fixture\"}\n",
                r#"{"type":"gemini","id":"turn","timestamp":"2026-12-05T00:00:00.000Z","model":"fixture-model","tokens":{"input":100,"output":30,"cached":65,"thoughts":5,"tool":2,"total":137}}"#,
                "\n",
            ),
        )
        .unwrap();
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                &format!("{}::{test}", module_path!().split_once("::").unwrap().1),
                "--nocapture",
            ])
            .env("ABV_LOCAL_STATS_FIXTURE_CHILD", home_mode)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("APPDATA", &home)
            .env("LOCALAPPDATA", &home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("ABV_DATA_DIR", temp.path().join("gateway"))
            .env("GEMINI_CLI_HOME", &home)
            .env("TZ", "UTC")
            .env_remove("ABV_LOCAL_USAGE_HOME")
            // A Gemini override alone must not enable Web access.
            .env("ABV_LOCAL_USAGE_GEMINI_HOME", &home)
            .kill_on_drop(true)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        match home_mode {
            "unconfigured" => {}
            "configured" => {
                child.env("ABV_LOCAL_USAGE_HOME", &home);
            }
            "invalid-primary" => {
                child.env("ABV_LOCAL_USAGE_HOME", "relative-fixture-home");
                // Even a valid Gemini override cannot enable scans without an absolute opt-in.
            }
            "invalid-gemini" => {
                child.env("ABV_LOCAL_USAGE_HOME", &home);
                child.env("ABV_LOCAL_USAGE_GEMINI_HOME", "relative-fixture-home");
            }
            _ => unreachable!("unknown local usage fixture mode"),
        }
        let output = tokio::time::timeout(std::time::Duration::from_secs(30), child.output())
            .await
            .expect("isolated local stats test timed out")
            .expect("launch isolated local stats test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn local_stats_test_app() -> axum::Router {
        let state = build_test_app_state(crate::modules::account::get_data_dir().unwrap());
        {
            let mut security = state.security.try_write().unwrap();
            security.auth_mode = crate::proxy::config::ProxyAuthMode::Off;
            security.api_key = "fixture-gateway-key".into();
            security.admin_password = Some("fixture-admin-key".into());
        }
        axum::Router::new()
            .nest("/api", super::AxumServer::build_admin_routes(&state))
            .with_state(state)
    }

    async fn get_stats(
        app: &axum::Router,
        path: &str,
        credential: Option<&str>,
    ) -> axum::response::Response {
        use tower::ServiceExt;
        let mut request = axum::http::Request::builder().uri(path);
        if let Some(credential) = credential {
            request = request.header("authorization", format!("Bearer {credential}"));
        }
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            app.clone()
                .oneshot(request.body(axum::body::Body::empty()).unwrap()),
        )
        .await
        .expect("local stats router timed out")
        .unwrap()
    }

    #[tokio::test]
    async fn local_stats_unconfigured_never_scans_home() {
        const TEST: &str = "local_stats_unconfigured_never_scans_home";
        let Ok(mode) = std::env::var("ABV_LOCAL_STATS_FIXTURE_CHILD") else {
            local_stats_fixture_subprocess(TEST, "unconfigured").await;
            return;
        };
        assert_eq!(mode, "unconfigured");
        let app = local_stats_test_app();
        let response = get_stats(&app, "/api/stats/token/local", Some("fixture-admin-key")).await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let (_, body) = response_json(response).await;
        let sources = body["sources"].as_array().unwrap();
        assert_eq!(sources.len(), 3);
        for source in sources {
            assert_eq!(source["status"], "unconfigured");
            assert_eq!(source["summary"]["recorded_turns"], 0);
        }
    }

    #[tokio::test]
    async fn local_stats_invalid_roots_never_fall_back() {
        const TEST: &str = "local_stats_invalid_roots_never_fall_back";
        let Ok(mode) = std::env::var("ABV_LOCAL_STATS_FIXTURE_CHILD") else {
            local_stats_fixture_subprocess(TEST, "invalid-primary").await;
            local_stats_fixture_subprocess(TEST, "invalid-gemini").await;
            return;
        };
        let app = local_stats_test_app();
        let response = get_stats(&app, "/api/stats/token/local", Some("fixture-admin-key")).await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let (_, body) = response_json(response).await;
        let sources = body["sources"].as_array().unwrap();
        let expected = if mode == "invalid-primary" {
            ["partial"; 3]
        } else {
            ["complete", "complete", "partial"]
        };
        assert_eq!(sources.len(), expected.len());
        for (source, status) in sources.iter().zip(expected) {
            assert_eq!(source["status"], status);
            assert_eq!(source["summary"]["recorded_turns"], 0);
        }
    }

    #[tokio::test]
    async fn token_stats_clear_http_is_atomic() {
        const TEST: &str = "token_stats_clear_http_is_atomic";
        if std::env::var_os("ABV_LOCAL_STATS_FIXTURE_CHILD").is_none() {
            local_stats_fixture_subprocess(TEST, "configured").await;
            return;
        }

        use crate::modules::token_stats;
        use axum::http::StatusCode;
        use rusqlite::Connection;
        use std::time::Duration;

        token_stats::init_db().unwrap();
        let db_path = token_stats::get_db_path().unwrap();
        let mut observer = Connection::open(&db_path).unwrap();
        let record = || {
            token_stats::record_usage(
                "test@example.invalid",
                "test-model",
                None,
                17,
                3,
                2,
                0,
                None,
            )
            .unwrap();
        };
        let totals = |conn: &Connection| -> (i64, i64) {
            conn.query_row(
                "SELECT (SELECT COUNT(*) FROM token_usage),
                        (SELECT COALESCE(SUM(request_count), 0) FROM token_stats_hourly)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/api/stats/token/clear",
            listener.local_addr().unwrap()
        );
        let app = local_stats_test_app();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            // Give SQLite's lock wait and the runner scheduler time to return a
            // server response; the client must not time out in place of the server.
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap();
        let clear = |phase: &'static str| {
            let request = client.post(&url).bearer_auth("fixture-admin-key");
            async move {
                request
                    .send()
                    .await
                    .unwrap_or_else(|e| panic!("token stats clear ({phase}): {e:?}"))
                    .status()
            }
        };

        record();
        assert_eq!(totals(&observer), (1, 1));

        // The second DELETE fails after the first one has run. Neither table may change.
        observer
            .execute_batch(
                "CREATE TRIGGER refuse_hourly_delete BEFORE DELETE ON token_stats_hourly
                 BEGIN SELECT RAISE(ABORT, 'fixture refuses hourly deletion'); END;",
            )
            .unwrap();
        assert_eq!(
            clear("injected deletion failure").await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(totals(&observer), (1, 1));
        observer
            .execute_batch("DROP TRIGGER refuse_hourly_delete")
            .unwrap();

        // Hold the SQLite writer slot throughout the HTTP request. It must fail
        // with a bounded wait without replacing a database this connection is using.
        let writer = observer
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        writer
            .execute("UPDATE token_usage SET ttft_ms = 42", [])
            .unwrap();
        assert_eq!(
            clear("writer contention").await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        writer.commit().unwrap();
        assert_eq!(totals(&observer), (1, 1));
        assert_eq!(
            observer
                .query_row("SELECT ttft_ms FROM token_usage", [], |row| row
                    .get::<_, f64>(0))
                .unwrap(),
            42.0
        );

        // An active WAL reader keeps its snapshot, then sees the new state on
        // the same connection. Writes after clear still reach both tables.
        let snapshot = observer.transaction().unwrap();
        assert_eq!(totals(&snapshot), (1, 1));
        assert_eq!(clear("active reader").await, StatusCode::OK);
        assert_eq!(totals(&snapshot), (1, 1));
        snapshot.commit().unwrap();
        assert_eq!(totals(&observer), (0, 0));
        assert_eq!(clear("already empty").await, StatusCode::OK);
        record();
        assert_eq!(totals(&observer), (1, 1));
        drop(observer);
        assert_eq!(totals(&Connection::open(db_path).unwrap()), (1, 1));
        server.abort();
    }

    #[tokio::test]
    async fn local_stats_web_requires_admin() {
        if std::env::var_os("ABV_LOCAL_STATS_FIXTURE_CHILD").is_none() {
            local_stats_fixture_subprocess("local_stats_web_requires_admin", "configured").await;
            return;
        }
        use crate::modules::token_stats;
        use axum::http::StatusCode;
        token_stats::init_db().unwrap();
        token_stats::record_usage(
            "test@example.invalid",
            "test-model",
            None,
            17,
            3,
            2,
            0,
            None,
        )
        .unwrap();
        let app = local_stats_test_app();
        let admin = Some("fixture-admin-key");
        let uri = "/api/stats/token/local";
        let gateway = "/api/stats/token/summary";
        for credential in [None, Some("incorrect"), Some("fixture-gateway-key")] {
            assert_eq!(
                get_stats(&app, uri, credential).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let (status, before) = response_json(get_stats(&app, gateway, admin).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(before["total_tokens"], 20);

        let desktop = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            crate::commands::get_local_recorded_usage(
                Some(1_796_428_800_000),
                Some(1_796_428_800_000),
            ),
        )
        .await
        .expect("desktop local usage timed out")
        .unwrap();
        assert_eq!(desktop.sources[2].summary.tokens.total, Some(137));
        let resp = get_stats(
            &app,
            &format!(
                "{uri}?startTsMs=1796428800000&end_ts_ms=1796428800000&home=ignored&root=ignored"
            ),
            admin,
        )
        .await;
        assert_eq!(resp.headers()["cache-control"], "private, no-store");
        let (status, web) = response_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(web, serde_json::to_value(desktop).unwrap());
        for query in [
            "startTsMs=not-a-date",
            "start_ts_ms=2&endTsMs=1",
            "endTsMs=9223372036854775807",
        ] {
            let (status, body) =
                response_json(get_stats(&app, &format!("{uri}?{query}"), admin).await).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], "invalid local usage time range");
        }
        let (status, after) = response_json(get_stats(&app, gateway, admin).await).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(after, before);
    }

    #[test]
    fn stats_period_query_accepts_camel_and_snake_case_params() {
        let camel: StatsPeriodQuery = serde_json::from_value(serde_json::json!({
            "minutes": 60,
            "stepMinutes": 5,
            "viewMode": "canonical"
        }))
        .unwrap();
        assert_eq!(camel.minutes, Some(60));
        assert_eq!(camel.step_minutes, Some(5));
        assert_eq!(camel.view_mode.as_deref(), Some("canonical"));

        let snake: StatsPeriodQuery = serde_json::from_value(serde_json::json!({
            "minutes": 1440,
            "step_minutes": 15,
            "view_mode": "raw"
        }))
        .unwrap();
        assert_eq!(snake.minutes, Some(1440));
        assert_eq!(snake.step_minutes, Some(15));
        assert_eq!(snake.view_mode.as_deref(), Some("raw"));
    }

    #[test]
    fn preferred_account_logs_filter_and_droid_requests_accept_defaults_and_aliases() {
        let camel_pref: SetPreferredAccountRequest =
            serde_json::from_value(serde_json::json!({ "accountId": "acc-1" })).unwrap();
        assert_eq!(camel_pref.account_id.as_deref(), Some("acc-1"));

        let snake_pref: SetPreferredAccountRequest =
            serde_json::from_value(serde_json::json!({ "account_id": "acc-9" })).unwrap();
        assert_eq!(snake_pref.account_id.as_deref(), Some("acc-9"));

        let query: LogsFilterQuery = serde_json::from_value(serde_json::json!({
            "errors_only": true,
            "filter": "api"
        }))
        .unwrap();
        assert_eq!(query.limit, 20);
        assert!(query.errors_only);
        assert_eq!(query.filter, "api");

        let droid_status: DroidSyncStatusRequest = serde_json::from_value(serde_json::json!({
            "proxy_url": "http://127.0.0.1:8045"
        }))
        .unwrap();
        assert_eq!(droid_status.proxy_url, "http://127.0.0.1:8045");

        let droid_sync: DroidSyncRequest = serde_json::from_value(serde_json::json!({
            "custom_models": [{ "id": "gemini-2.5-pro" }]
        }))
        .unwrap();
        assert_eq!(droid_sync.custom_models.len(), 1);
    }

    #[test]
    fn host_fs_admin_guard_allows_only_unproxied_loopback() {
        use axum::http::{HeaderMap, HeaderValue, StatusCode};

        let loopback_peer = Some(axum::extract::Extension(axum::extract::ConnectInfo(
            "127.0.0.1:51234".parse().unwrap(),
        )));
        let lan_peer = Some(axum::extract::Extension(axum::extract::ConnectInfo(
            "192.168.1.50:51234".parse().unwrap(),
        )));

        let empty_headers = HeaderMap::new();
        assert!(super::require_unproxied_loopback(loopback_peer, &empty_headers).is_ok());

        let mut proxied_headers = HeaderMap::new();
        proxied_headers.insert("x-forwarded-for", HeaderValue::from_static("1.2.3.4"));
        let loopback_peer_proxied = Some(axum::extract::Extension(axum::extract::ConnectInfo(
            "127.0.0.1:51234".parse().unwrap(),
        )));
        assert_eq!(
            super::require_unproxied_loopback(loopback_peer_proxied, &proxied_headers)
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );

        assert_eq!(
            super::require_unproxied_loopback(lan_peer, &empty_headers)
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            super::require_unproxied_loopback(None, &empty_headers)
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
    }

    fn build_health_test_state(data_dir: std::path::PathBuf) -> super::AppState {
        let token_manager = std::sync::Arc::new(crate::proxy::TokenManager::new(data_dir));
        let monitor = std::sync::Arc::new(crate::proxy::monitor::ProxyMonitor::new(100, None));
        let mut proxy_cfg = crate::proxy::config::ProxyConfig::default();
        proxy_cfg.api_key = "sk-test-health-key".to_string();
        proxy_cfg.admin_password = Some("admin-secret-health".to_string());
        let proxy_pool_state =
            std::sync::Arc::new(tokio::sync::RwLock::new(proxy_cfg.proxy_pool.clone()));
        let proxy_pool_manager = std::sync::Arc::new(
            crate::proxy::proxy_pool::ProxyPoolManager::new(proxy_pool_state.clone()),
        );
        let upstream = std::sync::Arc::new(crate::proxy::upstream::client::UpstreamClient::new(
            Some(proxy_cfg.upstream_proxy.clone()),
            Some(proxy_pool_manager.clone()),
        ));
        let integration = crate::modules::integration::SystemManager::Headless;
        super::AppState {
            token_manager,
            custom_mapping: std::sync::Arc::new(tokio::sync::RwLock::new(
                proxy_cfg.custom_mapping.clone(),
            )),
            request_timeout: 30,
            upstream_proxy: std::sync::Arc::new(tokio::sync::RwLock::new(
                proxy_cfg.upstream_proxy.clone(),
            )),
            upstream,
            monitor,
            experimental: std::sync::Arc::new(tokio::sync::RwLock::new(
                proxy_cfg.experimental.clone(),
            )),
            debug_logging: std::sync::Arc::new(tokio::sync::RwLock::new(
                proxy_cfg.debug_logging.clone(),
            )),
            switching: std::sync::Arc::new(tokio::sync::RwLock::new(false)),
            account_service: std::sync::Arc::new(
                crate::modules::account_service::AccountService::new(integration.clone()),
            ),
            integration,
            security: std::sync::Arc::new(tokio::sync::RwLock::new(
                crate::proxy::ProxySecurityConfig::from_proxy_config(&proxy_cfg),
            )),
            cloudflared_state: std::sync::Arc::new(
                crate::commands::cloudflared::CloudflaredState::new(),
            ),
            is_running: std::sync::Arc::new(tokio::sync::RwLock::new(true)),
            port: 8045,
            proxy_pool_state,
            proxy_pool_manager,
            only_raw_quota_models: std::sync::Arc::new(tokio::sync::RwLock::new(false)),
            image_scheduler: super::build_image_scheduler(Vec::new(), 1),
            text_scheduler: crate::proxy::text_scheduler::TextScheduler::new(Default::default()),
        }
    }

    pub(crate) fn build_test_app_state(data_dir: std::path::PathBuf) -> super::AppState {
        let token_manager = std::sync::Arc::new(crate::proxy::TokenManager::new(data_dir));
        let monitor = std::sync::Arc::new(crate::proxy::monitor::ProxyMonitor::new(100, None));
        let proxy_cfg = crate::proxy::config::ProxyConfig::default();
        let proxy_pool_state =
            std::sync::Arc::new(tokio::sync::RwLock::new(proxy_cfg.proxy_pool.clone()));
        let proxy_pool_manager = std::sync::Arc::new(
            crate::proxy::proxy_pool::ProxyPoolManager::new(proxy_pool_state.clone()),
        );
        let upstream = std::sync::Arc::new(crate::proxy::upstream::client::UpstreamClient::new(
            Some(proxy_cfg.upstream_proxy.clone()),
            Some(proxy_pool_manager.clone()),
        ));
        let integration = crate::modules::integration::SystemManager::Headless;
        super::AppState {
            token_manager,
            custom_mapping: std::sync::Arc::new(tokio::sync::RwLock::new(
                proxy_cfg.custom_mapping.clone(),
            )),
            request_timeout: 30,
            upstream_proxy: std::sync::Arc::new(tokio::sync::RwLock::new(
                proxy_cfg.upstream_proxy.clone(),
            )),
            upstream,
            monitor,
            experimental: std::sync::Arc::new(tokio::sync::RwLock::new(
                proxy_cfg.experimental.clone(),
            )),
            debug_logging: std::sync::Arc::new(tokio::sync::RwLock::new(
                proxy_cfg.debug_logging.clone(),
            )),
            switching: std::sync::Arc::new(tokio::sync::RwLock::new(false)),
            account_service: std::sync::Arc::new(
                crate::modules::account_service::AccountService::new(integration.clone()),
            ),
            integration,
            security: std::sync::Arc::new(tokio::sync::RwLock::new(
                crate::proxy::ProxySecurityConfig::from_proxy_config(&proxy_cfg),
            )),
            cloudflared_state: std::sync::Arc::new(
                crate::commands::cloudflared::CloudflaredState::new(),
            ),
            is_running: std::sync::Arc::new(tokio::sync::RwLock::new(true)),
            port: 8045,
            proxy_pool_state,
            proxy_pool_manager,
            only_raw_quota_models: std::sync::Arc::new(tokio::sync::RwLock::new(false)),
            image_scheduler: super::build_image_scheduler(Vec::new(), 1),
            text_scheduler: crate::proxy::text_scheduler::TextScheduler::new(Default::default()),
        }
    }

    async fn response_json(
        resp: axum::response::Response,
    ) -> (axum::http::StatusCode, serde_json::Value) {
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .expect("read body");
        let val = serde_json::from_slice(&bytes).expect("parse json");
        (status, val)
    }

    #[tokio::test]
    async fn health_handler_shallow_and_deep_modes_behave_safely() {
        use axum::http::{HeaderMap, HeaderValue, StatusCode};
        use axum::routing::get;
        use tower::ServiceExt;

        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        struct EnvRestore(Option<String>, std::path::PathBuf);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                if let Some(ref prev) = self.0 {
                    std::env::set_var("ABV_DATA_DIR", prev);
                } else {
                    std::env::remove_var("ABV_DATA_DIR");
                }
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }
        let prev_env = std::env::var("ABV_DATA_DIR").ok();
        let temp_dir =
            std::env::temp_dir().join(format!("ag_health_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let _restore = EnvRestore(prev_env, temp_dir.clone());
        std::env::set_var("ABV_DATA_DIR", &temp_dir);

        let state = build_health_test_state(temp_dir.clone());
        state.monitor.set_enabled(true);
        let app = axum::Router::new()
            .route("/health", get(super::health_check_handler))
            .route("/api/health", get(super::admin_health_check_handler))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                crate::proxy::middleware::monitor::monitor_middleware,
            ))
            .with_state(state.clone());

        // 1. Shallow /health and malformed/unexpected queries always return legacy 200 without 400
        for uri in ["/health", "/health?foo=bar", "/health?deep=invalid"] {
            let req = axum::http::Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            let (status, body) = response_json(app.clone().oneshot(req).await.unwrap()).await;
            assert_eq!(status, StatusCode::OK, "uri={uri}");
            assert_eq!(body["status"], "ok");
            assert!(
                body.get("ready").is_none(),
                "shallow response must stay backward compatible"
            );
        }

        // 2a. Remote unauthenticated /health?deep=1 stays shallow (no DoS / info exposure)
        let mut req = axum::http::Request::builder()
            .uri("/health?deep=1")
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "192.168.1.99:50000"
                .parse::<std::net::SocketAddr>()
                .unwrap(),
        ));
        let (status, body) = response_json(app.clone().oneshot(req).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.get("ready").is_none());

        // 2b. Reverse-proxied loopback (127.0.0.1 + X-Forwarded-For) must ALSO stay shallow
        let mut req = axum::http::Request::builder()
            .uri("/health?deep=1")
            .header("x-forwarded-for", HeaderValue::from_static("203.0.113.10"))
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:50009".parse::<std::net::SocketAddr>().unwrap(),
        ));
        let (status, body) = response_json(app.clone().oneshot(req).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.get("ready").is_none(),
            "proxied loopback request must not trigger public deep health"
        );

        // 3a. Direct loopback /health?deep=1 and ?deep=true return 200 + ready=true when running
        for uri in ["/health?deep=1", "/health?deep=true"] {
            if let Ok(mut c) = super::DEEP_HEALTH_CACHE.lock() {
                *c = None;
            }
            let mut req = axum::http::Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            req.extensions_mut().insert(axum::extract::ConnectInfo(
                "127.0.0.1:50001".parse::<std::net::SocketAddr>().unwrap(),
            ));
            let (status, body) = response_json(app.clone().oneshot(req).await.unwrap()).await;
            assert_eq!(status, StatusCode::OK, "uri={uri} body={body}");
            assert_eq!(body["status"], "ok");
            assert_eq!(body["ready"], true);
            assert_eq!(body["checks"]["running"], true);
            assert_eq!(body["checks"]["locks"], true);
            assert_eq!(body["checks"]["db"], true);
        }

        // 3b. Concurrent cold-cache deep health probes coalesce cleanly (no spurious 503/poisoning)
        if let Ok(mut c) = super::DEEP_HEALTH_CACHE.lock() {
            *c = None;
        }
        let (snap_a, snap_b) = tokio::join!(
            super::evaluate_deep_health(&state),
            super::evaluate_deep_health(&state),
        );
        assert!(snap_a.ready(), "probe A must succeed: {:?}", snap_a);
        assert!(
            snap_b.ready(),
            "probe B must coalesce cleanly: {:?}",
            snap_b
        );

        // 4. Remote authenticated /api/health?deep=1 succeeds with admin_password, and reports 503 when stopped
        *state.is_running.write().await = false;
        if let Ok(mut c) = super::DEEP_HEALTH_CACHE.lock() {
            *c = None;
        }
        let mut req = axum::http::Request::builder()
            .uri("/api/health?deep=1")
            .header("x-api-key", HeaderValue::from_static("admin-secret-health"))
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "198.51.100.5:50002"
                .parse::<std::net::SocketAddr>()
                .unwrap(),
        ));
        let (status, body) = response_json(app.clone().oneshot(req).await.unwrap()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["status"], "degraded");
        assert_eq!(body["ready"], false);
        assert_eq!(body["checks"]["running"], false);

        // 4b. Direct loopback /health?deep=1 returning 503 must bypass monitor_middleware (no DB log write)
        let mut req = axum::http::Request::builder()
            .uri("/health?deep=1")
            .body(axum::body::Body::empty())
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:50008".parse::<std::net::SocketAddr>().unwrap(),
        ));
        let (status, _) = response_json(app.clone().oneshot(req).await.unwrap()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            state.monitor.get_logs(10).await.is_empty(),
            "monitor_middleware must exempt /health and /api/health 503 responses from logging"
        );

        // 5. Remote /api/health?deep=1 with wrong key falls back to shallow (never triggers deep checks)
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", HeaderValue::from_static("wrong-key"));
        assert!(
            !super::is_deep_health_allowed(
                &state,
                Some(axum::extract::Extension(axum::extract::ConnectInfo(
                    "198.51.100.5:50003".parse().unwrap(),
                ))),
                &headers,
                true,
            )
            .await
        );
    }

    #[tokio::test]
    async fn shallow_public_health_returns_503_when_stopped_while_admin_shallow_stays_ok() {
        use axum::http::StatusCode;
        use axum::routing::get;
        use tower::ServiceExt;

        let guard = crate::modules::config::TestDataDirGuard::new("stopped_health_shallow");
        let state = build_health_test_state(guard.dir.clone());
        state.monitor.set_enabled(true);
        *state.is_running.write().await = false;

        let app = axum::Router::new()
            .route("/health", get(super::health_check_handler))
            .route("/healthz", get(super::health_check_handler))
            .route("/api/health", get(super::admin_health_check_handler))
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                crate::proxy::middleware::monitor::monitor_middleware,
            ))
            .with_state(state.clone());

        for uri in ["/health", "/healthz"] {
            let req = axum::http::Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            let (status, body) = response_json(app.clone().oneshot(req).await.unwrap()).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "uri={uri}");
            assert_eq!(body["status"], "stopped");
            assert_eq!(body["proxy_running"], false);
            assert_eq!(body["admin_only"], true);
        }
        assert!(
            state.monitor.get_logs(10).await.is_empty(),
            "stopped /health and /healthz 503 probes must not pollute proxy logs"
        );

        let admin_req = axum::http::Request::builder()
            .uri("/api/health")
            .body(axum::body::Body::empty())
            .unwrap();
        let (admin_status, admin_body) =
            response_json(app.clone().oneshot(admin_req).await.unwrap()).await;
        assert_eq!(admin_status, StatusCode::OK);
        assert_eq!(admin_body["status"], "ok");

        *state.is_running.write().await = true;
        let active_req = axum::http::Request::builder()
            .uri("/healthz")
            .body(axum::body::Body::empty())
            .unwrap();
        let (active_status, active_body) =
            response_json(app.oneshot(active_req).await.unwrap()).await;
        assert_eq!(active_status, StatusCode::OK);
        assert_eq!(active_body["status"], "ok");
    }

    #[tokio::test]
    async fn review_regressions_config_publication_serializes_dedicated_writes() {
        use axum::{extract::State, Json};
        use std::time::Duration;
        let guard = crate::modules::config::TestDataDirGuard::new("review_config_publish");
        let state = build_test_app_state(guard.dir.clone());
        let mut initial = crate::modules::config::load_app_config().unwrap();
        initial.proxy.proxy_pool.proxies.push(
            serde_json::from_value(serde_json::json!({
                "id":"review-proxy", "name":"review", "url":"http://127.0.0.1:9",
                "enabled":false, "priority":0, "tags":[], "is_healthy":true
            }))
            .unwrap(),
        );
        let revision = initial.config_revision;
        let mapping_guard = state.custom_mapping.write().await;
        let full_state = state.clone();
        let full = tokio::spawn(async move {
            super::admin_save_config(
                State(full_state),
                Json(super::SaveConfigWrapper { config: initial }),
            )
            .await
            .map(|_| ())
        });
        // Hold a real publication boundary after disk commit, then race the dedicated entries.
        tokio::time::timeout(Duration::from_secs(5), async {
            while crate::modules::config::load_app_config()
                .unwrap()
                .config_revision
                == revision
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let dedicated_state = state.clone();
        let dedicated = tokio::spawn(async move {
            let mut mapping = crate::proxy::config::ProxyConfig::default();
            mapping
                .custom_mapping
                .insert("review".into(), "gemini-2.5-flash".into());
            super::admin_update_model_mapping(
                State(dedicated_state.clone()),
                Json(super::UpdateMappingWrapper { config: mapping }),
            )
            .await
            .unwrap();
            let mut security = crate::proxy::config::SecurityMonitorConfig::default();
            security.blacklist.enabled = true;
            super::admin_update_security_config(
                State(dedicated_state.clone()),
                Json(super::UpdateSecurityConfigWrapper { config: security }),
            )
            .await
            .unwrap();
            super::admin_set_proxy_monitor_enabled(
                State(dedicated_state.clone()),
                Json(serde_json::json!({"enabled":true})),
            )
            .await
            .unwrap();
            super::admin_bind_account_proxy(
                State(dedicated_state.clone()),
                Json(super::BindAccountProxyRequest {
                    account_id: "account".into(),
                    proxy_id: "review-proxy".into(),
                }),
            )
            .await
            .unwrap();
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!dedicated.is_finished());
        drop(mapping_guard);
        tokio::time::timeout(Duration::from_secs(5), full)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), dedicated)
            .await
            .unwrap()
            .unwrap();
        let disk = crate::modules::config::load_app_config().unwrap();
        assert_eq!(
            *state.custom_mapping.read().await,
            disk.proxy.custom_mapping
        );
        assert!(disk.proxy.security_monitor.blacklist.enabled);
        assert_eq!(
            serde_json::to_value(&state.security.read().await.security_monitor).unwrap(),
            serde_json::to_value(&disk.proxy.security_monitor).unwrap()
        );
        assert!(state.monitor.is_enabled() && disk.proxy.enable_logging);
        assert_eq!(
            state.proxy_pool_manager.get_all_bindings_snapshot(),
            disk.proxy.proxy_pool.account_bindings
        );
        tokio::time::timeout(
            Duration::from_secs(5),
            super::admin_unbind_account_proxy(
                State(state.clone()),
                Json(super::UnbindAccountProxyRequest {
                    account_id: "account".into(),
                }),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(state
            .proxy_pool_manager
            .get_all_bindings_snapshot()
            .is_empty());
        assert!(crate::modules::config::load_app_config()
            .unwrap()
            .proxy
            .proxy_pool
            .account_bindings
            .is_empty());
    }

    #[tokio::test]
    async fn review_regressions_admin_rejects_stale_config_without_runtime_or_disk_changes() {
        use axum::response::IntoResponse;
        let guard = crate::modules::config::TestDataDirGuard::new("review_config_cas");
        let state = build_test_app_state(guard.dir.clone());
        let first = crate::modules::config::load_app_config().unwrap();
        assert!(first.config_revision > 0);
        let mut changed = first.clone();
        changed
            .proxy
            .custom_mapping
            .insert("review-alias".into(), "claude-opus-5-5".into());
        let saved_response = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::admin_save_config(
                axum::extract::State(state.clone()),
                axum::Json(super::SaveConfigWrapper { config: changed }),
            ),
        )
        .await
        .unwrap()
        .unwrap()
        .into_response();
        let (_, saved_json) = response_json(saved_response).await;
        let saved: crate::models::AppConfig = serde_json::from_value(saved_json).unwrap();
        assert!(saved.config_revision > first.config_revision);
        let disk_path = guard.dir.join("gui_config.json");
        let before = std::fs::read(&disk_path).unwrap();
        let mut stale = first;
        stale.theme = "dark".into();
        let rejected = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::admin_save_config(
                axum::extract::State(state.clone()),
                axum::Json(super::SaveConfigWrapper { config: stale }),
            ),
        )
        .await
        .unwrap()
        .err()
        .expect("stale full snapshot must conflict");
        assert_eq!(rejected.0, axum::http::StatusCode::CONFLICT);
        assert_eq!(std::fs::read(&disk_path).unwrap(), before);
        assert_eq!(
            state
                .custom_mapping
                .read()
                .await
                .get("review-alias")
                .map(String::as_str),
            Some("claude-opus-5-5")
        );
        // The returned revision permits a subsequent edit, until a dedicated mutation advances it.
        let mut next = saved;
        next.theme = "dark".into();
        crate::modules::config::save_generic_app_config(next.clone()).unwrap();
        assert!(crate::modules::config::save_generic_app_config(next)
            .unwrap_err()
            .starts_with("CONFIG_CONFLICT:"));
        let latest = crate::modules::config::load_app_config().unwrap();
        crate::modules::config::update_app_config(|cfg| cfg.language = "zh".into()).unwrap();
        assert!(crate::modules::config::save_generic_app_config(latest).is_err());
    }

    #[tokio::test]
    async fn admin_save_config_preserves_preferred_account_and_hot_reloads_scheduling_and_monitor()
    {
        let guard = crate::modules::config::TestDataDirGuard::new("admin_save_parity");
        let state = build_test_app_state(guard.dir.clone());

        // Seed config with a fixed account, then disable it via the dedicated admin endpoint
        let mut initial = crate::models::AppConfig::new();
        initial.proxy.preferred_account_id = Some("acc-old".to_string());
        crate::modules::config::save_app_config(&initial).unwrap();

        super::admin_set_preferred_account(
            axum::extract::State(state.clone()),
            axum::Json(SetPreferredAccountRequest { account_id: None }),
        )
        .await
        .expect("clear preferred account");
        assert_eq!(state.token_manager.get_preferred_account().await, None);

        // Now send a stale AppConfig payload (still carrying acc-old) with updated scheduling,
        // circuit breaker, and enable_logging=false
        let mut stale = crate::modules::config::load_app_config().unwrap();
        stale.proxy.preferred_account_id = initial.proxy.preferred_account_id.clone();
        stale.proxy.scheduling.mode = crate::proxy::sticky_config::SchedulingMode::Balance;
        stale.proxy.scheduling.max_wait_seconds = 123;
        stale.proxy.enable_logging = false;
        stale.circuit_breaker.enabled = false;

        super::admin_save_config(
            axum::extract::State(state.clone()),
            axum::Json(super::SaveConfigWrapper { config: stale }),
        )
        .await
        .expect("admin_save_config");

        // 1. Stale preferred_account_id was NOT resurrected on disk or in memory
        let persisted = crate::modules::config::load_app_config().unwrap();
        assert_eq!(persisted.proxy.preferred_account_id, None);
        assert_eq!(state.token_manager.get_preferred_account().await, None);

        // 2. Scheduling, circuit breaker & monitor hot-reloaded immediately in memory
        let sticky = state.token_manager.get_sticky_config().await;
        assert_eq!(
            sticky.mode,
            crate::proxy::sticky_config::SchedulingMode::Balance
        );
        assert_eq!(sticky.max_wait_seconds, 123);
        assert!(
            !state
                .token_manager
                .get_circuit_breaker_config()
                .await
                .enabled
        );
        assert!(!state.monitor.is_enabled());

        // 3. Dedicated monitor toggles persist to disk and sync memory
        super::admin_set_proxy_monitor_enabled(
            axum::extract::State(state.clone()),
            axum::Json(serde_json::json!({ "enabled": true })),
        )
        .await
        .expect("enable monitor");
        assert!(state.monitor.is_enabled());
        assert!(
            crate::modules::config::load_app_config()
                .unwrap()
                .proxy
                .enable_logging
        );

        super::admin_set_proxy_capture_health_logs(
            axum::extract::State(state.clone()),
            axum::Json(serde_json::json!({ "enabled": true })),
        )
        .await
        .expect("enable capture_health_logs");
        assert!(state.monitor.is_capture_health_logs());
        assert!(
            crate::modules::config::load_app_config()
                .unwrap()
                .proxy
                .capture_health_logs
        );
    }

    #[tokio::test]
    async fn admin_refresh_all_quotas_enforces_refresh_lock_and_syncs_timer_and_pool() {
        use axum::response::IntoResponse;

        let guard = crate::modules::config::TestDataDirGuard::new("admin_refresh_all_lock");
        let state = build_test_app_state(guard.dir.clone());

        let accounts_dir = guard.dir.join("accounts");
        std::fs::create_dir_all(&accounts_dir).unwrap();
        let now = chrono::Utc::now().timestamp();
        let account_json = serde_json::json!({
            "id": "acc-admin-refresh",
            "email": "admin-refresh@example.com",
            "token": {
                "access_token": "atk-test",
                "refresh_token": "rtk-test",
                "expires_in": 3600,
                "expiry_timestamp": now + 3600
            },
            "disabled": false,
            "proxy_disabled": false,
            "created_at": now,
            "last_used": now
        });
        std::fs::write(
            accounts_dir.join("acc-admin-refresh.json"),
            serde_json::to_string_pretty(&account_json).unwrap(),
        )
        .unwrap();
        let seeded_index = serde_json::json!({
            "version": "2.0",
            "accounts": [{
                "id": "acc-admin-refresh",
                "email": "admin-refresh@example.com",
                "disabled": false,
                "proxy_disabled": false,
                "created_at": now,
                "last_used": now
            }],
            "current_account_id": "acc-admin-refresh"
        });
        std::fs::write(
            guard.dir.join("accounts.json"),
            serde_json::to_string_pretty(&seeded_index).unwrap(),
        )
        .unwrap();
        state.token_manager.load_accounts().await.unwrap();
        assert_eq!(state.token_manager.len(), 1);

        // Clear accounts.json so refresh_all_quotas_logic stays offline while token_manager holds stale state.
        std::fs::write(
            guard.dir.join("accounts.json"),
            r#"{"version":"2.0","accounts":[],"current_account_id":null}"#,
        )
        .unwrap();

        let prior_ts = 1_700_000_000_i64;
        crate::modules::auto_refresh::record_refresh_timestamp(prior_ts);

        // 1. Reject concurrent invocation with 409 Conflict when another refresh holds the global lock.
        let held = crate::modules::auto_refresh::try_acquire_refresh_lock()
            .expect("refresh lock should be free");
        let rejected =
            match super::admin_refresh_all_quotas(axum::extract::State(state.clone())).await {
                Ok(_) => panic!("admin_refresh_all_quotas must reject concurrent refresh"),
                Err(err) => err,
            };
        assert_eq!(rejected.0, axum::http::StatusCode::CONFLICT);
        assert!(
            rejected.1 .0.error.contains("already in progress"),
            "unexpected conflict error message: {}",
            rejected.1 .0.error
        );
        assert_eq!(
            crate::modules::auto_refresh::get_last_refresh_timestamp(),
            prior_ts
        );
        assert_eq!(state.token_manager.len(), 1);
        drop(held);

        // 2. When unlocked, admin_refresh_all_quotas succeeds, updates refresh timestamp, reloads pool, and releases lock.
        let response = super::admin_refresh_all_quotas(axum::extract::State(state.clone()))
            .await
            .expect("unlocked admin_refresh_all_quotas should succeed")
            .into_response();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert!(
            !crate::modules::auto_refresh::is_refreshing(),
            "refresh lock must be released after completion"
        );
        assert!(
            crate::modules::auto_refresh::get_last_refresh_timestamp() > prior_ts,
            "admin_refresh_all_quotas must update auto_refresh timestamp"
        );
        assert_eq!(
            state.token_manager.len(),
            0,
            "admin_refresh_all_quotas must reload token_manager pool"
        );
    }
}

#[cfg(test)]
mod stats_query_deserialization_tests {
    use super::*;
    use axum::http::Uri;

    #[test]
    fn test_stats_period_query_camel_and_snake_case() {
        let camel_uri: Uri =
            "/stats/token/minute?minutes=1440&stepMinutes=5&startTs=1700000000&viewMode=requested"
                .parse()
                .unwrap();
        let Query(camel) = Query::<StatsPeriodQuery>::try_from_uri(&camel_uri).unwrap();
        assert_eq!(camel.minutes, Some(1440));
        assert_eq!(camel.step_minutes, Some(5));
        assert_eq!(camel.start_ts, Some(1_700_000_000));
        assert_eq!(camel.view_mode.as_deref(), Some("requested"));

        let snake_uri: Uri =
            "/stats/token/minute?minutes=60&step_minutes=1&start_ts=1700000100&view_mode=routed"
                .parse()
                .unwrap();
        let Query(snake) = Query::<StatsPeriodQuery>::try_from_uri(&snake_uri).unwrap();
        assert_eq!(snake.minutes, Some(60));
        assert_eq!(snake.step_minutes, Some(1));
        assert_eq!(snake.start_ts, Some(1_700_000_100));
        assert_eq!(snake.view_mode.as_deref(), Some("routed"));
    }

    #[test]
    fn test_token_stats_query_camel_snake_and_dual_keys() {
        let camel_uri: Uri = "/user-tokens/ranking?timeRange=daily&startTs=1700000000"
            .parse()
            .unwrap();
        let Query(camel) = Query::<TokenStatsQuery>::try_from_uri(&camel_uri).unwrap();
        assert_eq!(
            camel.resolved_parts(),
            (Some("daily".to_string()), Some(1_700_000_000))
        );

        let snake_uri: Uri = "/user-tokens/ranking?time_range=weekly&start_ts=1700000200"
            .parse()
            .unwrap();
        let Query(snake) = Query::<TokenStatsQuery>::try_from_uri(&snake_uri).unwrap();
        assert_eq!(
            snake.resolved_parts(),
            (Some("weekly".to_string()), Some(1_700_000_200))
        );

        // Legacy / dual-key clients sending both camelCase and snake_case must not 400
        let dual_uri: Uri =
            "/user-tokens/ranking?timeRange=daily&time_range=daily&startTs=1700000300&start_ts=1700000300"
                .parse()
                .unwrap();
        let Query(dual) = Query::<TokenStatsQuery>::try_from_uri(&dual_uri).unwrap();
        assert_eq!(
            dual.resolved_parts(),
            (Some("daily".to_string()), Some(1_700_000_300))
        );
    }

    #[test]
    fn test_resolve_custom_db_path_validation() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("state.vscdb");
        let conn = rusqlite::Connection::open(&file_path).unwrap();
        conn.execute("CREATE TABLE ItemTable (key TEXT, value TEXT)", [])
            .unwrap();
        drop(conn);

        let resolved = resolve_custom_db_path(file_path.to_str().unwrap()).unwrap();
        assert_eq!(
            std::path::PathBuf::from(&resolved),
            std::fs::canonicalize(&file_path).unwrap()
        );
        // Verify canonicalized path (including Windows verbatim \\?\ prefix) opens cleanly in SQLite.
        let reopened = rusqlite::Connection::open(&resolved).unwrap();
        let count: i64 = reopened
            .query_row("SELECT COUNT(*) FROM ItemTable", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);

        assert!(resolve_custom_db_path(dir.path().to_str().unwrap()).is_err());
        assert!(
            resolve_custom_db_path(dir.path().join("missing.vscdb").to_str().unwrap()).is_err()
        );
        assert!(resolve_custom_db_path("../state.vscdb").is_err());
    }
}
