use crate::proxy::config::{
    effective_proxy_pool_strict_mode, ProxyEntry, ProxyPoolConfig, ProxySelectionStrategy,
};
use dashmap::DashMap;
use futures::{stream, StreamExt};
use rquest::Client;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

use rquest_util::Emulation;
use std::sync::OnceLock;

/// 全局代理池管理器单例
pub static GLOBAL_PROXY_POOL: OnceLock<Arc<ProxyPoolManager>> = OnceLock::new();

/// 获取全局代理池管理器
pub fn get_global_proxy_pool() -> Option<Arc<ProxyPoolManager>> {
    GLOBAL_PROXY_POOL.get().cloned()
}

/// 初始化全局代理池管理器（若已初始化则就地同步配置与绑定，避免重启后出现双实例分裂）
pub fn init_global_proxy_pool(config: Arc<RwLock<ProxyPoolConfig>>) -> Arc<ProxyPoolManager> {
    if let Some(existing) = GLOBAL_PROXY_POOL.get() {
        if let Ok(new_cfg) = config.try_read() {
            if let Ok(mut guard) = existing.config.try_write() {
                *guard = new_cfg.clone();
            }
            existing.account_bindings.clear();
            for (account_id, proxy_id) in &new_cfg.account_bindings {
                existing
                    .account_bindings
                    .insert(account_id.clone(), proxy_id.clone());
            }
        }
        return existing.clone();
    }
    GLOBAL_PROXY_POOL
        .get_or_init(|| Arc::new(ProxyPoolManager::new(config)))
        .clone()
}

/// 初始化或异步更新全局代理池管理器（确保 `AppState` 与 `GLOBAL_PROXY_POOL` 共享同一实例与状态锁）
pub async fn init_or_update_global_proxy_pool(
    new_config: ProxyPoolConfig,
) -> Arc<ProxyPoolManager> {
    if let Some(existing) = GLOBAL_PROXY_POOL.get() {
        {
            let mut guard = existing.config.write().await;
            *guard = new_config;
        }
        existing.sync_bindings_from_config().await;
        return existing.clone();
    }
    let config_state = Arc::new(RwLock::new(new_config));
    GLOBAL_PROXY_POOL
        .get_or_init(|| Arc::new(ProxyPoolManager::new(config_state)))
        .clone()
}

/// Load `proxy.proxy_pool` from disk config and sync into `GLOBAL_PROXY_POOL` for offline callers.
pub async fn get_or_init_global_proxy_pool_from_config() -> Arc<ProxyPoolManager> {
    let pool_cfg = crate::modules::config::load_app_config()
        .map(|cfg| cfg.proxy.proxy_pool)
        .unwrap_or_default();
    init_or_update_global_proxy_pool(pool_cfg).await
}

/// RAII 并发连接守卫：释放时自动递减对应代理的活跃连接计数
#[derive(Debug)]
pub struct ProxyInFlightGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for ProxyInFlightGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

/// 新增账号 / OAuth 流程可选预选代理及严格模式配置
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AddAccountProxyOptions {
    #[serde(default, alias = "proxy_id")]
    pub proxy_id: Option<String>,
    #[serde(default, alias = "strict_proxy")]
    pub strict_proxy: bool,
}

impl AddAccountProxyOptions {
    pub fn normalized(mut self) -> Self {
        self.proxy_id = self
            .proxy_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        self
    }

    pub fn is_empty(&self) -> bool {
        self.proxy_id.is_none() && !self.strict_proxy
    }
}

/// 已解析的 HTTP 客户端及其代理来源描述（供严格模式日志与显式报错）
pub struct ResolvedClient {
    pub client: Client,
    pub proxy_label: Option<String>,
    pub strict: bool,
}

fn describe_entry_label(entry: &ProxyEntry) -> String {
    if entry.name.trim().is_empty() {
        entry.id.clone()
    } else {
        format!("{} ({})", entry.name.trim(), entry.id)
    }
}

fn build_rquest_client_builder(emulated: bool, timeout_secs: u64) -> rquest::ClientBuilder {
    let builder = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .pool_idle_timeout(Duration::from_secs(45))
        .timeout(Duration::from_secs(timeout_secs));
    if emulated {
        builder.emulation(Emulation::Chrome123)
    } else {
        builder
    }
}

async fn load_effective_proxy_pool_config() -> ProxyPoolConfig {
    if let Some(pool) = get_global_proxy_pool() {
        return pool.config.read().await.clone();
    }
    crate::modules::config::load_app_config()
        .map(|cfg| cfg.proxy.proxy_pool)
        .unwrap_or_default()
}

/// 静态构建 rquest::Proxy 配置，供 ProxyPoolManager 与桌面离线场景复用
pub fn build_proxy_config_from_entry(entry: &ProxyEntry) -> Result<PoolProxyConfig, String> {
    let raw_url = crate::proxy::config::normalize_proxy_url(&entry.url);
    if raw_url.trim().is_empty() {
        return Err("Proxy URL is empty".to_string());
    }
    let (clean_url, parsed_auth) = ProxyPoolManager::parse_and_clean_proxy_url(&raw_url);

    let mut proxy = rquest::Proxy::all(&clean_url)
        .or_else(|_| rquest::Proxy::all(&raw_url))
        .map_err(|e| format!("Invalid proxy URL: {}", e))?;

    if let Some(auth) = &entry.auth {
        if !auth.username.is_empty() {
            if auth.password.starts_with("ag_enc_") {
                if let Some((user, pass)) = &parsed_auth {
                    tracing::warn!(
                        "[ProxyPool] Proxy password decryption failed (retains ag_enc_ prefix); falling back to credentials embedded in URL"
                    );
                    proxy = proxy.basic_auth(user, pass);
                } else {
                    tracing::warn!(
                        "[ProxyPool] Proxy password decryption failed (retains ag_enc_ prefix) and no URL credentials available; refusing to send encrypted ciphertext as password"
                    );
                }
            } else {
                proxy = proxy.basic_auth(&auth.username, &auth.password);
            }
        } else if let Some((user, pass)) = parsed_auth {
            proxy = proxy.basic_auth(&user, &pass);
        }
    } else if let Some((user, pass)) = parsed_auth {
        proxy = proxy.basic_auth(&user, &pass);
    }

    Ok(PoolProxyConfig {
        proxy,
        entry_id: entry.id.clone(),
        skip_tls_verify: entry.skip_tls_verify,
        in_flight_guard: None,
    })
}

/// Resolved outbound proxy URL suitable for CLI process env injection (`HTTPS_PROXY` etc.).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedOutboundProxy {
    pub url: String,
    pub redacted_url: String,
    pub label: String,
}

/// Normalize, validate, and format a raw proxy URL for outbound child processes.
pub fn format_raw_outbound_proxy_url(
    raw_url: &str,
    label: impl Into<String>,
) -> Result<ResolvedOutboundProxy, String> {
    let normalized = crate::proxy::config::normalize_proxy_url(raw_url);
    if normalized.trim().is_empty() {
        return Err("Proxy URL is empty".to_string());
    }

    let parsed = url::Url::parse(&normalized).map_err(|e| format!("Invalid proxy URL: {}", e))?;
    if parsed.host_str().is_none() {
        return Err("Proxy URL must include a host".to_string());
    }
    if crate::utils::crypto::is_undecrypted_ciphertext(parsed.username())
        || parsed
            .password()
            .is_some_and(crate::utils::crypto::is_undecrypted_ciphertext)
    {
        return Err("Proxy credentials retain undecrypted ag_enc_* ciphertext".to_string());
    }

    rquest::Proxy::all(parsed.as_str()).map_err(|e| format!("Invalid proxy URL: {}", e))?;

    let mut rendered = parsed.to_string();
    if parsed.path() == "/"
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && rendered.ends_with('/')
    {
        rendered.pop();
    }

    let redacted_url = ProxyPoolManager::redact_proxy_url(&rendered);
    Ok(ResolvedOutboundProxy {
        url: rendered,
        redacted_url,
        label: label.into(),
    })
}

/// Resolve and validate the outbound proxy URL from a `ProxyEntry`, merging explicit `auth`.
pub fn format_entry_outbound_proxy_url(
    entry: &ProxyEntry,
    label_prefix: &str,
) -> Result<ResolvedOutboundProxy, String> {
    let raw_url = crate::proxy::config::normalize_proxy_url(&entry.url);
    if raw_url.trim().is_empty() {
        return Err("Proxy URL is empty".to_string());
    }

    let mut parsed = url::Url::parse(&raw_url).map_err(|e| format!("Invalid proxy URL: {}", e))?;
    if let Some(auth) = &entry.auth {
        if !auth.username.is_empty() {
            if crate::utils::crypto::is_undecrypted_ciphertext(&auth.password) {
                let url_has_valid_creds = !parsed.username().is_empty()
                    && parsed.password().is_some_and(|p| {
                        !p.is_empty() && !crate::utils::crypto::is_undecrypted_ciphertext(p)
                    });
                if url_has_valid_creds {
                    tracing::warn!(
                        "[ProxyPool] Proxy '{}' password could not be decrypted (retains ag_enc_* prefix); falling back to URL credentials",
                        describe_entry_label(entry)
                    );
                } else {
                    return Err(format!(
                        "Proxy '{}' password could not be decrypted (ag_enc_* prefix) and URL has no fallback credentials",
                        describe_entry_label(entry)
                    ));
                }
            } else {
                let encoded_user = auth.username.replace('%', "%25");
                let encoded_pass = auth.password.replace('%', "%25");
                parsed.set_username(&encoded_user).map_err(|_| {
                    format!(
                        "Invalid proxy username for '{}'",
                        describe_entry_label(entry)
                    )
                })?;
                parsed
                    .set_password((!encoded_pass.is_empty()).then_some(encoded_pass.as_str()))
                    .map_err(|_| {
                        format!(
                            "Invalid proxy password for '{}'",
                            describe_entry_label(entry)
                        )
                    })?;
            }
        }
    }

    format_raw_outbound_proxy_url(
        parsed.as_str(),
        format!("{}: {}", label_prefix, describe_entry_label(entry)),
    )
}

fn select_unbound_pool_entry<'a>(
    pool_cfg: &'a ProxyPoolConfig,
    bound_ids: &std::collections::HashSet<&str>,
    require_healthy: bool,
) -> Option<&'a ProxyEntry> {
    pool_cfg
        .proxies
        .iter()
        .filter(|p| {
            p.enabled && (!require_healthy || p.is_healthy) && !bound_ids.contains(p.id.as_str())
        })
        .min_by_key(|p| p.priority)
}

/// Deterministically resolve the outbound proxy URL for an account using the same isolation and
/// strict-mode semantics as `ProxyPoolManager`.
pub fn resolve_outbound_proxy_for_account_with_config(
    account_id: Option<&str>,
    pool_cfg: &ProxyPoolConfig,
    upstream_proxy: Option<&crate::proxy::config::UpstreamProxyConfig>,
    force_strict: bool,
) -> Result<Option<ResolvedOutboundProxy>, String> {
    let strict = force_strict || effective_proxy_pool_strict_mode(pool_cfg);
    let bound_ids: std::collections::HashSet<&str> = pool_cfg
        .account_bindings
        .values()
        .map(String::as_str)
        .collect();

    if pool_cfg.enabled && !pool_cfg.proxies.is_empty() {
        if let Some(acc_id) = account_id {
            if let Some(bound_id) = pool_cfg.account_bindings.get(acc_id) {
                match pool_cfg.proxies.iter().find(|p| p.id == *bound_id) {
                    Some(entry) if entry.enabled => {
                        if entry.is_healthy {
                            return format_entry_outbound_proxy_url(entry, "bound").map(Some);
                        }
                        if !strict && pool_cfg.auto_failover {
                            if let Some(fb) = select_unbound_pool_entry(pool_cfg, &bound_ids, true)
                            {
                                if let Ok(resolved) =
                                    format_entry_outbound_proxy_url(fb, "failover")
                                {
                                    return Ok(Some(resolved));
                                }
                            }
                        }
                        return format_entry_outbound_proxy_url(entry, "bound").map(Some);
                    }
                    Some(entry) => {
                        if strict {
                            return Err(format!(
                                "[Strict Proxy] 账号 {} 绑定的代理节点 '{}' 已禁用 / Bound proxy '{}' for account {} is disabled",
                                acc_id,
                                describe_entry_label(entry),
                                describe_entry_label(entry),
                                acc_id
                            ));
                        }
                    }
                    None => {
                        if strict {
                            return Err(format!(
                                "[Strict Proxy] 账号 {} 绑定的代理节点 '{}' 不存在 / Bound proxy '{}' for account {} not found",
                                acc_id, bound_id, bound_id, acc_id
                            ));
                        }
                    }
                }
            }
        }

        if let Some(entry) = select_unbound_pool_entry(pool_cfg, &bound_ids, pool_cfg.auto_failover)
        {
            match format_entry_outbound_proxy_url(entry, "pool") {
                Ok(resolved) => return Ok(Some(resolved)),
                Err(e) if strict => return Err(e),
                Err(e) => {
                    tracing::warn!("[ProxyPool] Skipping invalid pool entry: {}", e);
                }
            }
        }
    }

    if let Some(up) = upstream_proxy {
        if up.enabled && !up.url.trim().is_empty() {
            match format_raw_outbound_proxy_url(&up.url, "upstream_proxy") {
                Ok(resolved) => return Ok(Some(resolved)),
                Err(e) if strict => {
                    return Err(format!(
                        "[Strict Proxy] 全局上游代理无效 / Invalid global upstream proxy: {}",
                        e
                    ));
                }
                Err(e) => {
                    tracing::warn!("[ProxyPool] Ignoring invalid upstream proxy: {}", e);
                }
            }
        }
    }

    if strict {
        return Err(format!(
            "[Strict Proxy] 严格代理模式已开启，但 {:?} 未解析到可用代理节点或全局上游代理 / Strict proxy mode is active, but no valid proxy was resolved for {:?}",
            account_id.unwrap_or("Generic"),
            account_id.unwrap_or("Generic")
        ));
    }

    Ok(None)
}

fn validate_add_account_proxy_options_with_config(
    options: &AddAccountProxyOptions,
    pool_cfg: &ProxyPoolConfig,
    upstream_proxy: Option<&crate::proxy::config::UpstreamProxyConfig>,
) -> Result<Option<String>, String> {
    let normalized = options.clone().normalized();
    let strict = normalized.strict_proxy || effective_proxy_pool_strict_mode(pool_cfg);

    if let Some(ref id) = normalized.proxy_id {
        let Some(entry) = pool_cfg.proxies.iter().find(|p| p.id == *id) else {
            if strict {
                return Err(format!(
                    "[Strict Proxy] 指定的代理节点 '{}' 不存在或已被删除",
                    id
                ));
            }
            tracing::warn!(
                "[ProxyPool] Pre-selected proxy '{}' not found; falling back to default routing",
                id
            );
            return Ok(None);
        };

        if !entry.enabled {
            if strict {
                return Err(format!(
                    "[Strict Proxy] 指定的代理节点 '{}' 已禁用",
                    describe_entry_label(entry)
                ));
            }
            tracing::warn!(
                "[ProxyPool] Pre-selected proxy '{}' is disabled; falling back to default routing",
                describe_entry_label(entry)
            );
            return Ok(None);
        }

        if let Err(e) = build_proxy_config_from_entry(entry) {
            if strict {
                return Err(format!(
                    "[Strict Proxy] 指定的代理节点 '{}' 配置无效: {}",
                    describe_entry_label(entry),
                    e
                ));
            }
            tracing::warn!(
                "[ProxyPool] Pre-selected proxy '{}' has invalid config ({}); falling back to default routing",
                describe_entry_label(entry),
                e
            );
            return Ok(None);
        }

        return Ok(Some(entry.id.clone()));
    }

    if strict {
        let has_pool_proxy = pool_cfg.enabled && pool_cfg.proxies.iter().any(|p| p.enabled);
        let has_upstream_proxy =
            upstream_proxy.is_some_and(|up| up.enabled && !up.url.trim().is_empty());
        if !has_pool_proxy && !has_upstream_proxy {
            return Err(
                "[Strict Proxy] 严格代理模式已开启，但未选择代理节点且未配置可用的代理池或全局上游代理，已禁止直连回退".to_string(),
            );
        }
    }

    Ok(None)
}

/// 预校验添加账号时的代理选择与严格模式约束，返回最终可用作绑定的 `proxy_id`
pub async fn validate_add_account_proxy_options(
    options: &AddAccountProxyOptions,
) -> Result<Option<String>, String> {
    let pool_cfg = load_effective_proxy_pool_config().await;
    let upstream_proxy = crate::modules::config::load_app_config()
        .ok()
        .map(|c| c.proxy.upstream_proxy);
    validate_add_account_proxy_options_with_config(options, &pool_cfg, upstream_proxy.as_ref())
}

fn check_max_accounts_limit(
    entry: &ProxyEntry,
    account_id: &str,
    bindings_iter: impl Iterator<Item = (String, String)>,
) -> Result<(), String> {
    if let Some(max) = entry.max_accounts {
        if max > 0 {
            let current_count = bindings_iter
                .filter(|(acc_id, pid)| *pid == entry.id && acc_id != account_id)
                .count();
            if current_count >= max {
                return Err(format!(
                    "Proxy {} has reached max accounts limit ({}/{})",
                    describe_entry_label(entry),
                    current_count,
                    max
                ));
            }
        }
    }
    Ok(())
}

/// 为账号绑定代理并持久化（同时兼容反代已启动的全局池与桌面未启动反代的离线配置）
pub async fn bind_account_proxy_persistent(
    account_id: String,
    proxy_id: String,
) -> Result<(), String> {
    if let Some(pool) = get_global_proxy_pool() {
        return pool.bind_account_to_proxy(account_id, proxy_id).await;
    }

    let _publication = crate::modules::config::lock_config_publication().await?;
    crate::modules::config::try_update_app_config(|app_config| {
        let entry = app_config
            .proxy
            .proxy_pool
            .proxies
            .iter()
            .find(|p| p.id == proxy_id)
            .ok_or_else(|| format!("Proxy {} not found", proxy_id))?
            .clone();

        check_max_accounts_limit(
            &entry,
            &account_id,
            app_config
                .proxy
                .proxy_pool
                .account_bindings
                .iter()
                .map(|(k, v)| (k.clone(), v.clone())),
        )?;

        app_config
            .proxy
            .proxy_pool
            .account_bindings
            .insert(account_id.clone(), proxy_id.clone());
        Ok(())
    })
    .map_err(|e| format!("Failed to persist proxy binding: {}", e))?;
    tracing::info!(
        "[ProxyPool] Bound account {} to proxy {} (offline config persisted)",
        account_id,
        proxy_id
    );
    Ok(())
}

/// 根据添加账号时的预选代理与严格模式解析最终用于请求的 HTTP Client
pub async fn resolve_client_for_add_account(
    options: &AddAccountProxyOptions,
    emulated: bool,
    timeout_secs: u64,
) -> Result<ResolvedClient, String> {
    let normalized = options.clone().normalized();
    let global_pool = get_global_proxy_pool();
    let pool_cfg = match &global_pool {
        Some(pool) => pool.config.read().await.clone(),
        None => crate::modules::config::load_app_config()
            .map(|cfg| cfg.proxy.proxy_pool)
            .unwrap_or_default(),
    };
    let app_upstream = crate::modules::config::load_app_config()
        .ok()
        .map(|cfg| cfg.proxy.upstream_proxy);

    resolve_client_for_add_account_with_config(
        &normalized,
        &pool_cfg,
        global_pool.as_deref(),
        app_upstream.as_ref(),
        emulated,
        timeout_secs,
    )
    .await
}

async fn resolve_client_for_add_account_with_config(
    options: &AddAccountProxyOptions,
    pool_cfg: &ProxyPoolConfig,
    global_pool: Option<&ProxyPoolManager>,
    upstream_proxy: Option<&crate::proxy::config::UpstreamProxyConfig>,
    emulated: bool,
    timeout_secs: u64,
) -> Result<ResolvedClient, String> {
    let strict = options.strict_proxy || effective_proxy_pool_strict_mode(pool_cfg);

    if let Some(ref proxy_id) = options.proxy_id {
        let matched = pool_cfg.proxies.iter().find(|p| p.id == *proxy_id);
        match matched {
            Some(entry) if entry.enabled => {
                // 非严格模式下，若预选节点不健康且启用了自动故障转移且代理池开启，保留现有故障转移习惯
                if !strict && !entry.is_healthy && pool_cfg.auto_failover && pool_cfg.enabled {
                    if let Some(pool) = global_pool {
                        if let Ok(Some(fallback_cfg)) = pool.select_proxy_from_pool(pool_cfg).await
                        {
                            let builder = fallback_cfg.apply_to_builder(
                                build_rquest_client_builder(emulated, timeout_secs),
                            );
                            let client = builder.build().map_err(|e| {
                                format!("Failed to build fallback proxy client: {}", e)
                            })?;
                            tracing::warn!(
                                "[Proxy] AddAccount pre-selected proxy '{}' is unhealthy; failover to pool proxy {}",
                                describe_entry_label(entry),
                                fallback_cfg.entry_id
                            );
                            return Ok(ResolvedClient {
                                client,
                                proxy_label: Some(fallback_cfg.entry_id),
                                strict,
                            });
                        }
                    }
                }

                let proxy_cfg = build_proxy_config_from_entry(entry).map_err(|e| {
                    format!(
                        "[Strict Proxy] 代理节点 '{}' 配置无效: {}",
                        describe_entry_label(entry),
                        e
                    )
                });
                match proxy_cfg {
                    Ok(cfg) => {
                        let label = describe_entry_label(entry);
                        let builder = cfg
                            .apply_to_builder(build_rquest_client_builder(emulated, timeout_secs));
                        let client = builder.build().map_err(|e| {
                            format!("[Strict Proxy] 构建代理节点 '{}' 客户端失败: {}", label, e)
                        })?;
                        tracing::info!(
                            "[Proxy] Route: AddAccount (strict={}) -> Pre-selected Proxy {}",
                            strict,
                            label
                        );
                        return Ok(ResolvedClient {
                            client,
                            proxy_label: Some(label),
                            strict,
                        });
                    }
                    Err(err_msg) => {
                        if strict {
                            return Err(err_msg);
                        }
                        tracing::warn!(
                            "[Proxy] AddAccount proxy build error ({}); falling back to default routing",
                            err_msg
                        );
                    }
                }
            }
            Some(entry) => {
                if strict {
                    return Err(format!(
                        "[Strict Proxy] 指定的代理节点 '{}' 已禁用",
                        describe_entry_label(entry)
                    ));
                }
                tracing::warn!(
                    "[Proxy] Pre-selected proxy '{}' is disabled; falling back to default routing",
                    describe_entry_label(entry)
                );
            }
            None => {
                if strict {
                    return Err(format!(
                        "[Strict Proxy] 指定的代理节点 '{}' 不存在或已被删除",
                        proxy_id
                    ));
                }
                tracing::warn!(
                    "[Proxy] Pre-selected proxy '{}' not found; falling back to default routing",
                    proxy_id
                );
            }
        }
    }

    // 未指定节点或非严格模式下回退到常规策略
    if let Some(pool) = global_pool {
        if strict {
            let client = pool
                .resolve_effective_client_inner(None, emulated, timeout_secs, true)
                .await?;
            return Ok(ResolvedClient {
                client,
                proxy_label: None,
                strict: true,
            });
        }
        let client = pool
            .resolve_effective_client_inner(None, emulated, timeout_secs, false)
            .await?;
        return Ok(ResolvedClient {
            client,
            proxy_label: None,
            strict: false,
        });
    }

    // 代理服务未启动时，使用静态配置（先查代理池默认节点，再查全局上游代理）
    if pool_cfg.enabled && !pool_cfg.proxies.is_empty() {
        let manager = ProxyPoolManager::new(Arc::new(RwLock::new(pool_cfg.clone())));
        if let Ok(Some(cfg)) = manager.select_proxy_from_pool(pool_cfg).await {
            let builder = cfg.apply_to_builder(build_rquest_client_builder(emulated, timeout_secs));
            let client = builder
                .build()
                .map_err(|e| format!("Failed to build pool proxy client: {}", e))?;
            return Ok(ResolvedClient {
                client,
                proxy_label: Some(cfg.entry_id),
                strict,
            });
        }
    }

    if let Some(up) = upstream_proxy {
        if up.enabled && !up.url.trim().is_empty() {
            let redacted_up = ProxyPoolManager::redact_proxy_url(&up.url);
            match rquest::Proxy::all(&up.url) {
                Ok(p) => {
                    let builder = build_rquest_client_builder(emulated, timeout_secs).proxy(p);
                    let client = builder.build().map_err(|e| {
                        format!(
                            "Failed to build upstream proxy client '{}': {}",
                            redacted_up, e
                        )
                    })?;
                    return Ok(ResolvedClient {
                        client,
                        proxy_label: Some(redacted_up),
                        strict,
                    });
                }
                Err(e) if strict => {
                    return Err(format!(
                        "[Strict Proxy] 全局上游代理 '{}' 无效: {}",
                        redacted_up, e
                    ));
                }
                Err(_) => {}
            }
        }
    }

    if strict {
        return Err(
            "[Strict Proxy] 严格代理模式已开启，但当前无可用代理节点或全局上游代理，已禁止直连回退"
                .to_string(),
        );
    }

    let client = match (emulated, timeout_secs) {
        (true, 15) => crate::utils::http::get_client(),
        (false, 60) => crate::utils::http::get_long_standard_client(),
        (false, 15) => crate::utils::http::get_standard_client(),
        _ => build_rquest_client_builder(emulated, timeout_secs)
            .build()
            .unwrap_or_else(|_| Client::new()),
    };
    Ok(ResolvedClient {
        client,
        proxy_label: None,
        strict: false,
    })
}

/// 代理配置 (用于构建 reqwest Client)
/// 注意：重命名为 PoolProxyConfig 以避免与 config::ProxyConfig 冲突
#[derive(Debug, Clone)]
pub struct PoolProxyConfig {
    pub proxy: rquest::Proxy,
    pub entry_id: String,
    pub skip_tls_verify: bool,
    pub in_flight_guard: Option<Arc<ProxyInFlightGuard>>,
}

impl PoolProxyConfig {
    pub fn apply_to_builder(&self, builder: rquest::ClientBuilder) -> rquest::ClientBuilder {
        builder
            .proxy(self.proxy.clone())
            .cert_verification(!self.skip_tls_verify)
    }
}

/// 代理池管理器
pub struct ProxyPoolManager {
    config: Arc<RwLock<ProxyPoolConfig>>,

    /// 活跃在途连接计数 (proxy_id -> active count，通过 ProxyInFlightGuard 自动增减)
    active_connections: Arc<DashMap<String, Arc<AtomicUsize>>>,

    /// 账号到代理的绑定 (account_id -> proxy_id)
    account_bindings: Arc<DashMap<String, String>>,

    /// 轮询索引 (用于 RoundRobin / WeightedRoundRobin 策略)
    round_robin_index: Arc<AtomicUsize>,

    /// 健康检查后台循环任务句柄（用于停止或重启时清理旧循环）
    health_check_handle: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

fn is_disallowed_health_check_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let is_this_network = octets[0] == 0;
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || is_cgnat
                || is_this_network
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4_mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_health_check_ip(std::net::IpAddr::V4(v4_mapped));
            }
            let seg0 = v6.segments()[0];
            let is_unique_local = (seg0 & 0xfe00) == 0xfc00;
            let is_unicast_link_local = (seg0 & 0xffc0) == 0xfe80;
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_unique_local
                || is_unicast_link_local
        }
    }
}

fn validate_health_check_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    let parsed = url::Url::parse(trimmed).map_err(|_| "invalid URL")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("unsupported scheme (only http/https allowed)");
    }
    let host = parsed
        .host_str()
        .ok_or("missing host")?
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err("empty host");
    }
    if host == "localhost" || host.ends_with(".localhost") || host == "metadata.google.internal" {
        return Err("loopback/metadata hostname not allowed");
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if is_disallowed_health_check_ip(ip) {
            return Err("private/loopback/link-local IP not allowed");
        }
    }
    Ok(trimmed.to_string())
}

impl ProxyPoolManager {
    pub fn new(config: Arc<RwLock<ProxyPoolConfig>>) -> Self {
        // 从配置中加载已保存的绑定关系
        let account_bindings = Arc::new(DashMap::new());

        // 使用 blocking 方式读取配置（因为 new 不是 async）
        // 注意：这里使用 try_read 避免死锁
        if let Ok(cfg) = config.try_read() {
            for (account_id, proxy_id) in &cfg.account_bindings {
                account_bindings.insert(account_id.clone(), proxy_id.clone());
            }
            if !cfg.account_bindings.is_empty() {
                tracing::info!(
                    "[ProxyPool] Loaded {} account bindings from config",
                    cfg.account_bindings.len()
                );
            }
        }

        Self {
            config,
            active_connections: Arc::new(DashMap::new()),
            account_bindings,
            round_robin_index: Arc::new(AtomicUsize::new(0)),
            health_check_handle: std::sync::Mutex::new(None),
        }
    }

    pub fn config_state(&self) -> Arc<RwLock<ProxyPoolConfig>> {
        self.config.clone()
    }

    fn acquire_in_flight_guard(&self, proxy_id: &str) -> Arc<ProxyInFlightGuard> {
        let counter = self
            .active_connections
            .entry(proxy_id.to_string())
            .or_insert_with(|| Arc::new(AtomicUsize::new(0)))
            .clone();
        counter.fetch_add(1, Ordering::Relaxed);
        Arc::new(ProxyInFlightGuard { counter })
    }

    pub fn active_connection_count(&self, proxy_id: &str) -> usize {
        self.active_connections
            .get(proxy_id)
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    pub fn redact_proxy_url(raw_url: &str) -> String {
        let normalized = crate::proxy::config::normalize_proxy_url(raw_url);
        if url::Url::parse(&normalized).is_ok() {
            return Self::parse_and_clean_proxy_url(&normalized).0;
        }
        if let Some(scheme_end) = normalized.find("://") {
            let after_scheme = &normalized[scheme_end + 3..];
            let authority_end = after_scheme
                .find(['/', '?', '#'])
                .unwrap_or(after_scheme.len());
            let authority = &after_scheme[..authority_end];
            if let Some(at_pos) = authority.rfind('@') {
                return format!(
                    "{}://***REDACTED***@{}{}",
                    &normalized[..scheme_end],
                    &authority[at_pos + 1..],
                    &after_scheme[authority_end..]
                );
            }
        }
        normalized
    }

    /// 当前代理池是否处于严格模式（受配置字段与环境变量共同控制）
    pub async fn is_strict_mode(&self) -> bool {
        let config = self.config.read().await;
        effective_proxy_pool_strict_mode(&config)
    }

    async fn resolve_effective_client_inner(
        &self,
        account_id: Option<&str>,
        emulated: bool,
        timeout_secs: u64,
        force_strict: bool,
    ) -> Result<Client, String> {
        let mut builder = build_rquest_client_builder(emulated, timeout_secs);
        let (strict, proxy_opt) = {
            let config = self.config.read().await;
            let strict = force_strict || effective_proxy_pool_strict_mode(&config);
            drop(config);

            let res = if let Some(acc_id) = account_id {
                self.get_proxy_for_account(acc_id).await
            } else {
                let config = self.config.read().await;
                if config.enabled {
                    let sel = self.select_proxy_from_pool(&config).await;
                    if let Ok(Some(ref p)) = sel {
                        tracing::info!(
                            "[Proxy] Route: Generic Request (emulated={}) -> Proxy {} (Pool)",
                            emulated,
                            p.entry_id
                        );
                    } else if sel.is_ok() {
                        tracing::warn!(
                            "[Proxy] Route: Generic Request -> No available proxy in pool"
                        );
                    }
                    sel
                } else {
                    tracing::debug!("[Proxy] Route: Generic Request -> Proxy pool disabled");
                    Ok(None)
                }
            };
            (strict, res?)
        };

        if let Some(proxy_cfg) = proxy_opt {
            builder = proxy_cfg.apply_to_builder(builder);
            return builder.build().map_err(|e| {
                format!(
                    "Failed to build HTTP client for proxy {}: {}",
                    proxy_cfg.entry_id, e
                )
            });
        }

        // 未命中代理池节点时：先检查单上游代理，严格模式下禁止静默直连回退
        if let Ok(app_cfg) = crate::modules::config::load_app_config() {
            let up = app_cfg.proxy.upstream_proxy;
            if up.enabled && !up.url.trim().is_empty() {
                let redacted_up = Self::redact_proxy_url(&up.url);
                match rquest::Proxy::all(&up.url) {
                    Ok(p) => {
                        tracing::info!(
                            "[Proxy] Route: {:?} (emulated={}) -> Upstream: {} (AppConfig)",
                            account_id.unwrap_or("Generic"),
                            emulated,
                            redacted_up
                        );
                        builder = builder.proxy(p);
                        return builder.build().map_err(|e| {
                            format!(
                                "Failed to build upstream proxy client '{}': {}",
                                redacted_up, e
                            )
                        });
                    }
                    Err(e) if strict => {
                        return Err(format!(
                            "[Strict Proxy] 全局上游代理 '{}' 无效: {}",
                            redacted_up, e
                        ));
                    }
                    Err(e) => {
                        tracing::error!("invalid upstream proxy url '{}': {}", redacted_up, e);
                    }
                }
            }
        }

        if strict {
            return Err(format!(
                "[Strict Proxy] 严格代理模式已开启，但 {:?} 未解析到可用代理节点或全局上游代理，已禁止直连回退",
                account_id.unwrap_or("Generic")
            ));
        }

        tracing::info!(
            "[Proxy] Route: {:?} (emulated={}) -> Direct",
            account_id.unwrap_or("Generic"),
            emulated
        );
        Ok(builder.build().unwrap_or_else(|_| Client::new()))
    }

    /// [NEW] 为指定账号获取“最终生效”的 HttpClient（可失败，严格模式下禁止静默回退）
    pub async fn try_get_effective_client(
        &self,
        account_id: Option<&str>,
        timeout_secs: u64,
    ) -> Result<Client, String> {
        self.resolve_effective_client_inner(account_id, true, timeout_secs, false)
            .await
    }

    /// [NEW] 为指定账号获取“最终生效”的 HttpClient
    /// 逻辑：
    /// 1. 账号显式绑定代理优先 (Account-Proxy Binding)
    /// 2. 如果无绑定，且开启了“自动全局”，取池中节点
    /// 3. 如果以上均无，则检查全局上游代理 (Upstream Proxy)
    pub async fn get_effective_client(
        &self,
        account_id: Option<&str>,
        timeout_secs: u64,
    ) -> Client {
        match self
            .try_get_effective_client(account_id, timeout_secs)
            .await
        {
            Ok(client) => client,
            Err(e) => {
                tracing::error!(
                    "[Proxy] Fallback triggered on infallible get_effective_client({:?}): {}",
                    account_id,
                    e
                );
                build_rquest_client_builder(true, timeout_secs)
                    .build()
                    .unwrap_or_else(|_| Client::new())
            }
        }
    }

    /// [NEW] 为指定账号获取“最终生效”的无特征 Standard HttpClient（可失败，严格模式下禁止静默回退）
    pub async fn try_get_effective_standard_client(
        &self,
        account_id: Option<&str>,
        timeout_secs: u64,
    ) -> Result<Client, String> {
        self.resolve_effective_client_inner(account_id, false, timeout_secs, false)
            .await
    }

    /// [NEW] 为指定账号获取“最终生效”的无特征 Standard HttpClient (专门用于纯净场景，如 OAuth 退还)
    pub async fn get_effective_standard_client(
        &self,
        account_id: Option<&str>,
        timeout_secs: u64,
    ) -> Client {
        match self
            .try_get_effective_standard_client(account_id, timeout_secs)
            .await
        {
            Ok(client) => client,
            Err(e) => {
                tracing::error!(
                    "[Proxy] Fallback triggered on infallible get_effective_standard_client({:?}): {}",
                    account_id,
                    e
                );
                build_rquest_client_builder(false, timeout_secs)
                    .build()
                    .unwrap_or_else(|_| Client::new())
            }
        }
    }

    /// 为账号获取代理
    pub async fn get_proxy_for_account(
        &self,
        account_id: &str,
    ) -> Result<Option<PoolProxyConfig>, String> {
        let config = self.config.read().await;

        if !config.enabled || config.proxies.is_empty() {
            return Ok(None);
        }

        // 1. 优先使用账号绑定 (专属 IP)
        if let Some(proxy) = self.get_bound_proxy(account_id, &config).await? {
            tracing::info!(
                "[Proxy] Route: Account {} -> Proxy {} (Bound)",
                account_id,
                proxy.entry_id
            );
            return Ok(Some(proxy));
        }

        // 2. 否则从池中策略选择 (公用池)
        let res = self.select_proxy_from_pool(&config).await?;
        if let Some(ref p) = res {
            tracing::info!(
                "[Proxy] Route: Account {} -> Proxy {} (Pool)",
                account_id,
                p.entry_id
            );
        }
        Ok(res)
    }

    /// 获取账号绑定的代理
    async fn get_bound_proxy(
        &self,
        account_id: &str,
        config: &ProxyPoolConfig,
    ) -> Result<Option<PoolProxyConfig>, String> {
        let strict = effective_proxy_pool_strict_mode(config);
        if let Some(proxy_id) = self.account_bindings.get(account_id) {
            let bound_id = proxy_id.value().clone();
            if let Some(entry) = config.proxies.iter().find(|p| p.id == bound_id) {
                if entry.enabled {
                    // 1. 若代理健康，直接使用专属绑定代理
                    if entry.is_healthy {
                        let mut cfg = self.build_proxy_config(entry)?;
                        cfg.in_flight_guard = Some(self.acquire_in_flight_guard(&entry.id));
                        return Ok(Some(cfg));
                    }

                    // 2. 非严格模式下，若代理不健康且启用了自动故障转移，优先从公用池选择其他可用代理
                    if !strict && config.auto_failover {
                        if let Ok(Some(fallback_proxy)) = self.select_proxy_from_pool(config).await
                        {
                            tracing::warn!(
                                "[Proxy] Bound proxy {} for account {} is unhealthy; auto-failover to pool proxy {}",
                                entry.id,
                                account_id,
                                fallback_proxy.entry_id
                            );
                            return Ok(Some(fallback_proxy));
                        }
                    }

                    // 3. 严格模式或不回退兜底：保持使用绑定代理，杜绝切到其他节点或 Direct 直连泄露源站 IP
                    tracing::warn!(
                        "[Proxy] Bound proxy {} for account {} is marked unhealthy (strict={}); keeping bound proxy",
                        entry.id,
                        account_id,
                        strict
                    );
                    let mut cfg = self.build_proxy_config(entry)?;
                    cfg.in_flight_guard = Some(self.acquire_in_flight_guard(&entry.id));
                    return Ok(Some(cfg));
                }

                if strict {
                    return Err(format!(
                        "[Strict Proxy] 账号 {} 绑定的代理节点 '{}' 已禁用，严格模式已禁止回退其他出口",
                        account_id,
                        describe_entry_label(entry)
                    ));
                }
            } else if strict {
                return Err(format!(
                    "[Strict Proxy] 账号 {} 绑定的代理节点 '{}' 不存在，严格模式已禁止回退其他出口",
                    account_id, bound_id
                ));
            }
        }
        Ok(None)
    }

    /// 从代理池中选择代理
    async fn select_proxy_from_pool(
        &self,
        config: &ProxyPoolConfig,
    ) -> Result<Option<PoolProxyConfig>, String> {
        // [FIX] 专属隔离逻辑：剔除所有已被绑定的代理，保护专属 IP 账号的安全
        let bound_ids: std::collections::HashSet<String> = self
            .account_bindings
            .iter()
            .map(|kv| kv.value().clone())
            .collect();

        let healthy_proxies: Vec<_> = config
            .proxies
            .iter()
            .filter(|p| {
                if !p.enabled {
                    return false;
                }
                if config.auto_failover && !p.is_healthy {
                    return false;
                }
                // 如果该代理已被某个账号“专属绑定”，则不再参与公用轮询
                if bound_ids.contains(&p.id) {
                    return false;
                }
                true
            })
            .collect();

        if healthy_proxies.is_empty() {
            // 如果所有代理都被绑定了，或者池本身为空，尝试返回池中开启了且不依赖绑定的代理
            // (这里可以根据业务进一步调整，目前保持严谨隔离)
            return Ok(None);
        }

        let selected = match config.strategy {
            ProxySelectionStrategy::RoundRobin => self.select_round_robin(&healthy_proxies),
            ProxySelectionStrategy::Random => self.select_random(&healthy_proxies),
            ProxySelectionStrategy::Priority => self.select_by_priority(&healthy_proxies),
            ProxySelectionStrategy::LeastConnections => {
                self.select_least_connections(&healthy_proxies)
            }
            ProxySelectionStrategy::WeightedRoundRobin => self.select_weighted(&healthy_proxies),
        };

        if let Some(entry) = selected {
            let mut cfg = self.build_proxy_config(entry)?;
            cfg.in_flight_guard = Some(self.acquire_in_flight_guard(&entry.id));
            Ok(Some(cfg))
        } else {
            Ok(None)
        }
    }

    fn select_round_robin<'a>(&self, proxies: &[&'a ProxyEntry]) -> Option<&'a ProxyEntry> {
        if proxies.is_empty() {
            return None;
        }
        let index = self.round_robin_index.fetch_add(1, Ordering::Relaxed);
        Some(proxies[index % proxies.len()])
    }

    fn select_random<'a>(&self, proxies: &[&'a ProxyEntry]) -> Option<&'a ProxyEntry> {
        if proxies.is_empty() {
            return None;
        }
        use rand::seq::SliceRandom;
        let mut rng = rand::thread_rng();
        proxies.choose(&mut rng).copied()
    }

    fn select_by_priority<'a>(&self, proxies: &[&'a ProxyEntry]) -> Option<&'a ProxyEntry> {
        // priority 越小越优先
        proxies.iter().min_by_key(|p| p.priority).copied()
    }

    fn select_least_connections<'a>(&self, proxies: &[&'a ProxyEntry]) -> Option<&'a ProxyEntry> {
        proxies
            .iter()
            .min_by_key(|p| self.active_connection_count(&p.id))
            .copied()
    }

    fn select_weighted<'a>(&self, proxies: &[&'a ProxyEntry]) -> Option<&'a ProxyEntry> {
        if proxies.is_empty() {
            return None;
        }
        let weights: Vec<usize> = proxies
            .iter()
            .map(|p| (101 - p.priority.clamp(1, 100)) as usize)
            .collect();
        let total_weight: usize = weights.iter().sum();
        if total_weight == 0 {
            return self.select_round_robin(proxies);
        }
        let mut slot = self.round_robin_index.fetch_add(1, Ordering::Relaxed) % total_weight;
        for (proxy, weight) in proxies.iter().zip(weights.iter()) {
            if slot < *weight {
                return Some(*proxy);
            }
            slot -= *weight;
        }
        proxies.first().copied()
    }

    /// 解析并清理 URL 中的凭据
    pub fn parse_and_clean_proxy_url(raw_url: &str) -> (String, Option<(String, String)>) {
        match url::Url::parse(raw_url) {
            Ok(mut u) => {
                // url::Url::username()/password() return percent-encoded forms; the
                // Basic auth sent to the proxy must be the decoded credentials, or a
                // password containing @, :, / or # always fails with HTTP 407.
                let decode = |s: &str| {
                    percent_encoding::percent_decode_str(s)
                        .decode_utf8()
                        .map(|d| d.into_owned())
                        .unwrap_or_else(|_| s.to_string())
                };
                let user = if !u.username().is_empty() {
                    Some(decode(u.username()))
                } else {
                    None
                };
                let pass = u.password().map(|p| decode(p));

                // 清理 URL 中的凭据以防特定底层库解析异常
                // 注意：必须先清理 password 再清理 username，确保符合 WHATWG URL 规范并杜绝凭据残留
                let _ = u.set_password(None);
                let _ = u.set_username("");

                let auth = if let (Some(user), Some(pass)) = (user, pass) {
                    Some((user, pass))
                } else {
                    None
                };
                (u.to_string(), auth)
            }
            Err(_) => (raw_url.to_string(), None),
        }
    }

    /// 构建 rquest::Proxy 配置
    fn build_proxy_config(&self, entry: &ProxyEntry) -> Result<PoolProxyConfig, String> {
        build_proxy_config_from_entry(entry)
    }

    /// 绑定账号到代理
    pub async fn bind_account_to_proxy(
        &self,
        account_id: String,
        proxy_id: String,
    ) -> Result<(), String> {
        let _publication = crate::modules::config::lock_config_publication().await?;
        // 检查代理是否存在
        {
            let config = self.config.read().await;
            let entry = config
                .proxies
                .iter()
                .find(|p| p.id == proxy_id)
                .ok_or_else(|| format!("Proxy {} not found", proxy_id))?;

            // 检查代理最大账号数限制（同一账号重复绑定不计入占用增量）
            check_max_accounts_limit(
                entry,
                &account_id,
                self.account_bindings
                    .iter()
                    .map(|kv| (kv.key().clone(), kv.value().clone())),
            )?;
        }

        // Persist first, preserving bindings written through other server instances.
        let saved = crate::modules::config::update_app_config(|app_config| {
            app_config
                .proxy
                .proxy_pool
                .account_bindings
                .insert(account_id.clone(), proxy_id.clone());
        })?;
        self.config.write().await.account_bindings = saved.proxy.proxy_pool.account_bindings;
        self.sync_bindings_from_config().await;

        tracing::info!(
            "[ProxyPool] Bound account {} to proxy {}",
            account_id,
            proxy_id
        );
        Ok(())
    }

    /// 解绑账号代理
    pub async fn unbind_account_proxy(&self, account_id: String) -> Result<(), String> {
        let _publication = crate::modules::config::lock_config_publication().await?;
        let saved = crate::modules::config::update_app_config(|app_config| {
            app_config
                .proxy
                .proxy_pool
                .account_bindings
                .remove(&account_id);
        })?;
        self.config.write().await.account_bindings = saved.proxy.proxy_pool.account_bindings;
        self.sync_bindings_from_config().await;
        tracing::info!("[ProxyPool] Unbound account {}", account_id);
        Ok(())
    }

    /// 获取账号当前绑定的代理ID
    pub fn get_account_binding(&self, account_id: &str) -> Option<String> {
        self.account_bindings
            .get(account_id)
            .map(|v| v.value().clone())
    }

    /// 获取所有绑定关系的快照
    pub fn get_all_bindings_snapshot(&self) -> std::collections::HashMap<String, String> {
        self.account_bindings
            .iter()
            .map(|kv| (kv.key().clone(), kv.value().clone()))
            .collect()
    }

    /// [HOT-RELOAD] Re-sync the in-memory DashMap from `config.account_bindings`.
    /// Called after `update_proxy_pool` so that a wholesale ProxyPoolConfig
    /// replacement (e.g. via `save_config`) does not leave the in-memory
    /// bindings stale or empty.
    pub async fn sync_bindings_from_config(&self) {
        let config = self.config.read().await;
        let snapshot = config.account_bindings.clone();
        drop(config);

        // Reset the DashMap: clear old entries, then insert fresh ones.
        self.account_bindings.clear();
        for (account_id, proxy_id) in &snapshot {
            self.account_bindings
                .insert(account_id.clone(), proxy_id.clone());
        }
        tracing::info!(
            "[ProxyPool] Re-synced {} account bindings from config (hot-reload)",
            snapshot.len()
        );
    }

    /// 批量检查代理健康状态
    pub async fn health_check(&self) -> Result<(), String> {
        let proxies_to_check: Vec<ProxyEntry> = {
            let config = self.config.read().await;
            config
                .proxies
                .iter()
                .filter(|p| p.enabled)
                .cloned()
                .collect()
        };

        let concurrency_limit = 20usize;
        let results = stream::iter(proxies_to_check)
            .map(|proxy| async move {
                let (is_healthy, latency) = self.check_proxy_health(&proxy).await;

                let latency_msg = if let Some(ms) = latency {
                    format!("{}ms", ms)
                } else {
                    "-".to_string()
                };

                tracing::info!(
                    "Proxy {} ({}) health check: {} (Latency: {})",
                    proxy.name,
                    Self::redact_proxy_url(&proxy.url),
                    if is_healthy { "✓ OK" } else { "✗ FAILED" },
                    latency_msg
                );

                (proxy.id, is_healthy, latency)
            })
            .buffer_unordered(concurrency_limit)
            .collect::<Vec<_>>()
            .await;

        // 统一更新状态
        let mut config = self.config.write().await;
        for (id, is_healthy, latency) in results {
            if let Some(proxy) = config.proxies.iter_mut().find(|p| p.id == id) {
                proxy.is_healthy = is_healthy;
                proxy.latency = latency;
                proxy.last_check_time = Some(chrono::Utc::now().timestamp());
            }
        }

        Ok(())
    }

    /// 检查单个代理健康状态
    async fn check_proxy_health(&self, entry: &ProxyEntry) -> (bool, Option<u64>) {
        const DEFAULT_HEALTH_CHECK_URL: &str = "https://cp.cloudflare.com/generate_204";

        let check_url = if let Some(url) = &entry.health_check_url {
            if url.trim().is_empty() {
                DEFAULT_HEALTH_CHECK_URL.to_string()
            } else {
                match validate_health_check_url(url) {
                    Ok(valid) => valid,
                    Err(reason) => {
                        tracing::warn!(
                            "Proxy {} rejected health_check_url: {}",
                            Self::redact_proxy_url(&entry.url),
                            reason
                        );
                        return (false, None);
                    }
                }
            }
        } else {
            DEFAULT_HEALTH_CHECK_URL.to_string()
        };

        // 尝试构建 Client，如果失败直接视为不健康
        let redacted_url = Self::redact_proxy_url(&entry.url);
        let proxy_res = self.build_proxy_config(entry);
        if let Err(e) = proxy_res {
            tracing::error!("Proxy {} build config failed: {}", redacted_url, e);
            return (false, None);
        }
        let proxy_cfg = proxy_res.unwrap();

        let client_result = Client::builder()
            .proxy(proxy_cfg.proxy)
            .cert_verification(!proxy_cfg.skip_tls_verify)
            .emulation(Emulation::Chrome123)
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(45))
            .timeout(Duration::from_secs(15))
            .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/123.0.0.0 Safari/537.36")
            .build();

        let client = match client_result {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("Proxy {} build client failed: {}", redacted_url, e);
                return (false, None);
            }
        };

        let start = std::time::Instant::now();
        match client.get(&check_url).send().await {
            Ok(resp) => {
                let latency = start.elapsed().as_millis() as u64;
                if resp.status().is_success() {
                    (true, Some(latency))
                } else {
                    tracing::warn!(
                        "Proxy {} health check status error: {}",
                        redacted_url,
                        resp.status()
                    );
                    (false, None)
                }
            }
            Err(e) => {
                tracing::warn!("Proxy {} health check request failed: {}", redacted_url, e);
                (false, None)
            }
        }
    }

    /// 停止健康检查循环
    pub fn stop_health_check_loop(&self) {
        if let Ok(mut guard) = self.health_check_handle.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
    }

    /// 启动健康检查循环（若已有旧循环运行，先终止旧循环再启动）
    pub fn start_health_check_loop(self: Arc<Self>) {
        self.stop_health_check_loop();
        let mgr = self.clone();
        let handle = tokio::spawn(async move {
            tracing::info!("Starting proxy pool health check loop...");
            loop {
                // Perform check only if enabled and silent mode is off
                let enabled = mgr.config.read().await.enabled;
                if enabled && !crate::modules::config::is_silent_mode_enabled() {
                    if let Err(e) = mgr.health_check().await {
                        tracing::error!("Proxy pool health check failed: {}", e);
                    }
                }

                // Get interval and sleep AFTER check
                let interval_secs = {
                    let cfg = mgr.config.read().await;
                    if !cfg.enabled {
                        60 // check every minute if disabled
                    } else {
                        cfg.health_check_interval.max(30) // Back to default min 30s
                    }
                };

                tokio::time::sleep(Duration::from_secs(interval_secs)).await;
            }
        });
        if let Ok(mut guard) = self.health_check_handle.lock() {
            *guard = Some(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::config::ProxyAuth;

    #[test]
    fn older_proxy_entries_default_tls_verification_to_enabled() {
        let mut value = serde_json::to_value(make_test_proxy_entry(
            "legacy",
            "https://127.0.0.1:8443",
            true,
            true,
        ))
        .unwrap();
        value.as_object_mut().unwrap().remove("skip_tls_verify");

        let entry: ProxyEntry = serde_json::from_value(value).unwrap();
        assert!(!entry.skip_tls_verify);
    }

    #[test]
    fn proxy_config_retains_scheme_and_per_entry_tls_choice() {
        let mut https = make_test_proxy_entry("https", "https://127.0.0.1:8443", true, true);
        https.skip_tls_verify = true;
        let https = build_proxy_config_from_entry(&https).unwrap();
        assert!(https.skip_tls_verify);

        let socks =
            make_test_proxy_entry("socks-remote-dns", "socks5h://127.0.0.1:1080", true, true);
        let socks = build_proxy_config_from_entry(&socks).unwrap();
        assert!(!socks.skip_tls_verify);
    }

    #[tokio::test]
    async fn offline_add_account_pool_honors_tls_verification_setting() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
        let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();
        let key = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let tls = tokio_rustls::rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![key.cert.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.key_pair.serialize_der())),
            )
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tokio_rustls::TlsAcceptor::from(Arc::new(tls))
                .accept(socket)
                .await
                .unwrap();
            let mut buf = [0; 4096];
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let count = socket.read(&mut buf).await.unwrap();
                assert!(count > 0, "proxy request ended before its headers");
                request.extend_from_slice(&buf[..count]);
                assert!(
                    request.len() <= 16 * 1024,
                    "proxy request headers too large"
                );
            }
            socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });
        let mut entry = make_test_proxy_entry("tls", &format!("https://{addr}"), true, true);
        entry.skip_tls_verify = true;
        let config = ProxyPoolConfig {
            enabled: true,
            proxies: vec![entry],
            ..Default::default()
        };
        let client = resolve_client_for_add_account_with_config(
            &AddAccountProxyOptions::default(),
            &config,
            None,
            None,
            false,
            5,
        )
        .await
        .unwrap();
        let response = tokio::time::timeout(
            Duration::from_secs(5),
            client.client.get("http://test.invalid/").send(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(response.status().as_u16(), 204);
        task.await.unwrap();
    }

    #[test]
    fn test_build_proxy_config_with_explicit_auth() {
        let pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig::default())));
        let entry = ProxyEntry {
            id: "p1".to_string(),
            name: "test".to_string(),
            url: "http://127.0.0.1:8080".to_string(),
            skip_tls_verify: false,
            auth: Some(ProxyAuth {
                username: "user".to_string(),
                password: "pass".to_string(),
            }),
            enabled: true,
            priority: 1,
            tags: vec![],
            max_accounts: None,
            health_check_url: None,
            last_check_time: None,
            is_healthy: true,
            latency: None,
        };

        let res = pool.build_proxy_config(&entry);
        assert!(res.is_ok());
        assert_eq!(res.unwrap().entry_id, "p1");
    }

    #[test]
    fn test_build_proxy_config_with_url_auth() {
        let pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig::default())));
        let entry = ProxyEntry {
            id: "p2".to_string(),
            name: "test_url_auth".to_string(),
            url: "http://user:pass@127.0.0.1:10080".to_string(),
            skip_tls_verify: false,
            auth: None,
            enabled: true,
            priority: 1,
            tags: vec![],
            max_accounts: None,
            health_check_url: None,
            last_check_time: None,
            is_healthy: true,
            latency: None,
        };

        let res = pool.build_proxy_config(&entry);
        assert!(res.is_ok());
        assert_eq!(res.unwrap().entry_id, "p2");
    }

    #[test]
    fn test_build_proxy_config_fallback_to_url_auth_on_decrypt_failure() {
        let pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig::default())));
        let entry = ProxyEntry {
            id: "p3".to_string(),
            name: "test_fallback_auth".to_string(),
            url: "http://url_user:url_pass@127.0.0.1:10080".to_string(),
            skip_tls_verify: false,
            auth: Some(ProxyAuth {
                username: "struct_user".to_string(),
                password: "ag_enc_v2_failed_decrypt_payload".to_string(),
            }),
            enabled: true,
            priority: 1,
            tags: vec![],
            max_accounts: None,
            health_check_url: None,
            last_check_time: None,
            is_healthy: true,
            latency: None,
        };

        let res = pool.build_proxy_config(&entry);
        assert!(res.is_ok());
        assert_eq!(res.unwrap().entry_id, "p3");
    }

    #[test]
    fn test_parse_and_clean_proxy_url_strips_both_user_and_pass() {
        let raw = "http://myuser:mypassword@127.0.0.1:10080";
        let (clean_url, auth) = ProxyPoolManager::parse_and_clean_proxy_url(raw);
        assert_eq!(clean_url, "http://127.0.0.1:10080/");
        assert_eq!(auth, Some(("myuser".to_string(), "mypassword".to_string())));
    }

    #[test]
    fn test_parse_and_clean_proxy_url_decodes_percent_encoded_credentials() {
        let raw = "http://us%65r:p%40ss%3Aword@127.0.0.1:10080";
        let (clean_url, auth) = ProxyPoolManager::parse_and_clean_proxy_url(raw);
        assert_eq!(clean_url, "http://127.0.0.1:10080/");
        assert_eq!(auth, Some(("user".to_string(), "p@ss:word".to_string())));
    }

    #[test]
    fn test_parse_and_clean_proxy_url_socks5h() {
        let raw = "socks5h://socks_user:socks_pass@127.0.0.1:1080";
        let (clean_url, auth) = ProxyPoolManager::parse_and_clean_proxy_url(raw);
        assert_eq!(clean_url, "socks5h://127.0.0.1:1080");
        assert_eq!(
            auth,
            Some(("socks_user".to_string(), "socks_pass".to_string()))
        );
    }

    #[test]
    fn test_build_proxy_config_blocks_ciphertext_when_no_url_auth() {
        let pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig::default())));
        let entry = ProxyEntry {
            id: "p_cipher".to_string(),
            name: "test_cipher".to_string(),
            url: "http://127.0.0.1:10080".to_string(),
            skip_tls_verify: false,
            auth: Some(ProxyAuth {
                username: "struct_user".to_string(),
                password: "ag_enc_v2_broken_key_payload".to_string(),
            }),
            enabled: true,
            priority: 1,
            tags: vec![],
            max_accounts: None,
            health_check_url: None,
            last_check_time: None,
            is_healthy: true,
            latency: None,
        };

        let res = pool.build_proxy_config(&entry);
        assert!(res.is_ok());
        assert_eq!(res.unwrap().entry_id, "p_cipher");
    }

    #[tokio::test]
    async fn test_bound_account_prevents_direct_leak_when_unhealthy() {
        let _guard = crate::modules::config::TestDataDirGuard::new("proxy_pool_unhealthy");
        let pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig {
            enabled: true,
            auto_failover: true,
            proxies: vec![ProxyEntry {
                id: "bound_p1".to_string(),
                name: "test_bound".to_string(),
                url: "http://127.0.0.1:8080".to_string(),
                skip_tls_verify: false,
                auth: None,
                enabled: true,
                priority: 1,
                tags: vec![],
                max_accounts: None,
                health_check_url: None,
                last_check_time: None,
                is_healthy: false, // Mark proxy as unhealthy
                latency: None,
            }],
            ..Default::default()
        })));

        let _ = pool
            .bind_account_to_proxy("acc_test".to_string(), "bound_p1".to_string())
            .await;

        let res = pool.get_proxy_for_account("acc_test").await;
        assert!(res.is_ok(), "Expected Ok, got {:?}", res);
        let proxy_opt = res.unwrap();
        assert!(
            proxy_opt.is_some(),
            "Bound account must NOT silently fall back to None (Direct leak)"
        );
        assert_eq!(proxy_opt.unwrap().entry_id, "bound_p1");
    }

    #[tokio::test]
    async fn test_bound_account_fails_over_to_healthy_pool_proxy() {
        let _guard = crate::modules::config::TestDataDirGuard::new("proxy_pool_failover");
        let pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig {
            enabled: true,
            auto_failover: true,
            proxies: vec![
                ProxyEntry {
                    id: "bound_p1".to_string(),
                    name: "test_bound".to_string(),
                    url: "http://127.0.0.1:8080".to_string(),
                    skip_tls_verify: false,
                    auth: None,
                    enabled: true,
                    priority: 1,
                    tags: vec![],
                    max_accounts: None,
                    health_check_url: None,
                    last_check_time: None,
                    is_healthy: false, // unhealthy
                    latency: None,
                },
                ProxyEntry {
                    id: "pool_p2".to_string(),
                    name: "test_pool".to_string(),
                    url: "http://127.0.0.1:8081".to_string(),
                    skip_tls_verify: false,
                    auth: None,
                    enabled: true,
                    priority: 1,
                    tags: vec![],
                    max_accounts: None,
                    health_check_url: None,
                    last_check_time: None,
                    is_healthy: true, // healthy
                    latency: None,
                },
            ],
            ..Default::default()
        })));

        let _ = pool
            .bind_account_to_proxy("acc_test".to_string(), "bound_p1".to_string())
            .await;

        let res = pool.get_proxy_for_account("acc_test").await;
        assert!(res.is_ok());
        let proxy_opt = res.unwrap();
        assert!(proxy_opt.is_some());
        assert_eq!(proxy_opt.unwrap().entry_id, "pool_p2");
    }

    fn make_test_proxy_entry(id: &str, url: &str, enabled: bool, is_healthy: bool) -> ProxyEntry {
        ProxyEntry {
            id: id.to_string(),
            name: format!("node-{}", id),
            url: url.to_string(),
            skip_tls_verify: false,
            auth: None,
            enabled,
            priority: 1,
            tags: vec![],
            max_accounts: None,
            health_check_url: None,
            last_check_time: None,
            is_healthy,
            latency: None,
        }
    }

    #[tokio::test]
    async fn test_strict_mode_prevents_failover_and_rejects_disabled_or_missing_bound_proxy() {
        let _guard = crate::modules::config::TestDataDirGuard::new("proxy_pool_strict");
        let pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig {
            enabled: true,
            auto_failover: true,
            strict_mode: true,
            proxies: vec![
                make_test_proxy_entry("bound_unhealthy", "http://127.0.0.1:18080", true, false),
                make_test_proxy_entry("pool_healthy", "http://127.0.0.1:18081", true, true),
                make_test_proxy_entry("bound_disabled", "http://127.0.0.1:18082", false, true),
            ],
            ..Default::default()
        })));

        // 1. Unhealthy bound proxy must remain pinned under strict_mode even when auto_failover is true
        pool.bind_account_to_proxy("acc_strict_1".to_string(), "bound_unhealthy".to_string())
            .await
            .unwrap();
        let pinned = pool
            .get_proxy_for_account("acc_strict_1")
            .await
            .expect("should stay pinned cleanly without failover");
        assert_eq!(pinned.unwrap().entry_id, "bound_unhealthy");

        // 2. Disabled bound proxy must return explicit error under strict_mode
        pool.bind_account_to_proxy("acc_strict_2".to_string(), "bound_disabled".to_string())
            .await
            .unwrap();
        let disabled_err = pool
            .get_proxy_for_account("acc_strict_2")
            .await
            .unwrap_err();
        assert!(disabled_err.contains("Strict Proxy"));

        // 3. Missing bound proxy must return explicit error under strict_mode
        pool.account_bindings
            .insert("acc_strict_missing".to_string(), "deleted_node".to_string());
        let missing_err = pool
            .get_proxy_for_account("acc_strict_missing")
            .await
            .unwrap_err();
        assert!(missing_err.contains("Strict Proxy"));
    }

    #[tokio::test]
    async fn test_bind_account_allows_rebinding_same_account_at_max_accounts() {
        let _guard = crate::modules::config::TestDataDirGuard::new("proxy_pool_max_accounts");
        let mut entry = make_test_proxy_entry("capped_node", "http://127.0.0.1:18083", true, true);
        entry.max_accounts = Some(1);

        let pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig {
            enabled: true,
            proxies: vec![entry],
            ..Default::default()
        })));

        pool.bind_account_to_proxy("acc_a".to_string(), "capped_node".to_string())
            .await
            .expect("first account bind within cap should succeed");

        // Re-binding same account must still succeed
        pool.bind_account_to_proxy("acc_a".to_string(), "capped_node".to_string())
            .await
            .expect("re-binding same account should not fail max_accounts check");

        // Second distinct account must still be rejected
        let second_err = pool
            .bind_account_to_proxy("acc_b".to_string(), "capped_node".to_string())
            .await
            .unwrap_err();
        assert!(second_err.contains("max accounts limit"));
    }

    #[tokio::test]
    async fn test_resolve_client_for_add_account_respects_strict_vs_fallback() {
        let pool_cfg = ProxyPoolConfig {
            enabled: true,
            auto_failover: true,
            strict_mode: false,
            proxies: vec![
                make_test_proxy_entry("p_ok", "http://127.0.0.1:19001", true, true),
                make_test_proxy_entry("p_disabled", "http://127.0.0.1:19002", false, true),
            ],
            ..Default::default()
        };

        // Strict mode + missing proxy -> explicit error
        let strict_missing = resolve_client_for_add_account_with_config(
            &AddAccountProxyOptions {
                proxy_id: Some("non_existent".to_string()),
                strict_proxy: true,
            },
            &pool_cfg,
            None,
            None,
            false,
            15,
        )
        .await;
        assert!(strict_missing.is_err());

        // Strict mode + disabled proxy -> explicit error
        let strict_disabled = resolve_client_for_add_account_with_config(
            &AddAccountProxyOptions {
                proxy_id: Some("p_disabled".to_string()),
                strict_proxy: true,
            },
            &pool_cfg,
            None,
            None,
            false,
            15,
        )
        .await;
        assert!(strict_disabled.is_err());

        // Non-strict mode + missing proxy -> falls back cleanly
        let non_strict = resolve_client_for_add_account_with_config(
            &AddAccountProxyOptions {
                proxy_id: Some("non_existent".to_string()),
                strict_proxy: false,
            },
            &pool_cfg,
            None,
            None,
            false,
            15,
        )
        .await
        .expect("non-strict missing proxy should fall back cleanly");
        assert!(!non_strict.strict);

        // Strict mode + valid enabled proxy -> resolved with proxy label
        let strict_ok = resolve_client_for_add_account_with_config(
            &AddAccountProxyOptions {
                proxy_id: Some("p_ok".to_string()),
                strict_proxy: true,
            },
            &pool_cfg,
            None,
            None,
            false,
            15,
        )
        .await
        .expect("valid enabled proxy under strict mode should succeed");
        assert!(strict_ok.strict);
        assert!(strict_ok.proxy_label.as_deref().unwrap().contains("p_ok"));
    }

    #[test]
    fn redact_proxy_url_strips_embedded_credentials() {
        assert_eq!(
            ProxyPoolManager::redact_proxy_url("http://alice:s3cr3t@10.0.0.5:8080"),
            "http://10.0.0.5:8080/"
        );
        assert_eq!(
            ProxyPoolManager::redact_proxy_url("socks5h://bob:pass@127.0.0.1:1080"),
            "socks5h://127.0.0.1:1080"
        );
        assert_eq!(
            ProxyPoolManager::redact_proxy_url("127.0.0.1:8080"),
            "http://127.0.0.1:8080/"
        );
        assert_eq!(
            ProxyPoolManager::redact_proxy_url("http://alice:p@ss@word@[bad]:8080/path?q=@x"),
            "http://***REDACTED***@[bad]:8080/path?q=@x"
        );
    }

    #[tokio::test]
    async fn least_connections_uses_raii_active_count_and_weighted_distributes() {
        let make_entry = |id: &str, priority: i32| ProxyEntry {
            id: id.to_string(),
            name: id.to_string(),
            url: "http://127.0.0.1:8080".to_string(),
            skip_tls_verify: false,
            auth: None,
            enabled: true,
            priority,
            tags: vec![],
            max_accounts: None,
            health_check_url: None,
            last_check_time: None,
            is_healthy: true,
            latency: None,
        };

        // 1. LeastConnections increments while guard is held and decrements on drop
        let lc_pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig {
            enabled: true,
            strategy: ProxySelectionStrategy::LeastConnections,
            proxies: vec![make_entry("p1", 1), make_entry("p2", 1)],
            ..Default::default()
        })));

        let first = lc_pool.get_proxy_for_account("a1").await.unwrap().unwrap();
        assert_eq!(lc_pool.active_connection_count(&first.entry_id), 1);

        // While first guard is alive, second selection picks the other proxy
        let second = lc_pool.get_proxy_for_account("a2").await.unwrap().unwrap();
        assert_ne!(second.entry_id, first.entry_id);
        assert_eq!(lc_pool.active_connection_count(&second.entry_id), 1);

        drop(first);
        assert_eq!(lc_pool.active_connection_count("p1"), 0);
        drop(second);
        assert_eq!(lc_pool.active_connection_count("p2"), 0);

        // 2. WeightedRoundRobin distributes across multiple healthy proxies instead of starving p2
        let w_pool = ProxyPoolManager::new(Arc::new(RwLock::new(ProxyPoolConfig {
            enabled: true,
            strategy: ProxySelectionStrategy::WeightedRoundRobin,
            proxies: vec![make_entry("high", 1), make_entry("low", 80)],
            ..Default::default()
        })));

        let mut high_hits = 0usize;
        let mut low_hits = 0usize;
        for _ in 0..121 {
            let sel = w_pool.get_proxy_for_account("a1").await.unwrap().unwrap();
            if sel.entry_id == "high" {
                high_hits += 1;
            } else if sel.entry_id == "low" {
                low_hits += 1;
            }
        }
        assert_eq!(high_hits, 100);
        assert_eq!(low_hits, 21);
    }

    #[tokio::test]
    async fn global_proxy_pool_reuses_singleton_and_aborts_prior_health_loop() {
        let _guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let cfg1 = ProxyPoolConfig {
            enabled: false,
            health_check_interval: 300,
            ..Default::default()
        };
        let mgr1 = init_or_update_global_proxy_pool(cfg1).await;
        mgr1.clone().start_health_check_loop();
        assert!(mgr1.health_check_handle.lock().unwrap().is_some());

        let cfg2 = ProxyPoolConfig {
            enabled: false,
            health_check_interval: 120,
            ..Default::default()
        };
        let mgr2 = init_or_update_global_proxy_pool(cfg2).await;
        assert!(Arc::ptr_eq(&mgr1, &mgr2));
        assert_eq!(mgr2.config_state().read().await.health_check_interval, 120);

        mgr2.clone().start_health_check_loop();
        mgr2.stop_health_check_loop();
        assert!(mgr2.health_check_handle.lock().unwrap().is_none());
    }

    #[test]
    fn test_resolve_outbound_proxy_bound_unbound_isolation_auth_encoding_and_strict_errors() {
        let mut special_auth_entry =
            make_test_proxy_entry("p_special", "10.0.0.2:8080", true, true);
        special_auth_entry.name = "US-ISP-1".to_string();
        special_auth_entry.auth = Some(ProxyAuth {
            username: "user@domain".to_string(),
            password: "p@ss:w#rd%1".to_string(),
        });

        let mut cipher_with_url_auth = make_test_proxy_entry(
            "p_cipher_fallback",
            "socks5://fallback_u:fallback_p@10.0.0.3:1080",
            true,
            true,
        );
        cipher_with_url_auth.auth = Some(ProxyAuth {
            username: "ignored".to_string(),
            password: "ag_enc_v2_corrupted_nonce.cipher".to_string(),
        });

        let mut cipher_no_url_auth =
            make_test_proxy_entry("p_cipher_only", "http://10.0.0.4:8080", true, true);
        cipher_no_url_auth.auth = Some(ProxyAuth {
            username: "alice".to_string(),
            password: "ag_enc_v2_corrupted_nonce.cipher".to_string(),
        });

        let disabled_entry =
            make_test_proxy_entry("p_disabled", "http://10.0.0.5:8080", false, true);
        let shared_pool_entry =
            make_test_proxy_entry("p_shared", "http://10.0.0.6:3128", true, true);

        let mut bindings = std::collections::HashMap::new();
        bindings.insert("acc_special".to_string(), "p_special".to_string());
        bindings.insert("acc_cipher_fb".to_string(), "p_cipher_fallback".to_string());
        bindings.insert("acc_cipher_bad".to_string(), "p_cipher_only".to_string());
        bindings.insert("acc_disabled".to_string(), "p_disabled".to_string());
        bindings.insert("acc_missing".to_string(), "p_deleted".to_string());

        let pool_cfg = ProxyPoolConfig {
            enabled: true,
            auto_failover: true,
            strict_mode: false,
            proxies: vec![
                special_auth_entry,
                cipher_with_url_auth,
                cipher_no_url_auth,
                disabled_entry,
                shared_pool_entry,
            ],
            account_bindings: bindings,
            ..Default::default()
        };

        // 1. Special characters in username/password are percent-encoded; redacted_url hides secrets
        let resolved_special = resolve_outbound_proxy_for_account_with_config(
            Some("acc_special"),
            &pool_cfg,
            None,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            resolved_special.url,
            "http://user%40domain:p%40ss%3Aw%23rd%251@10.0.0.2:8080"
        );
        assert_eq!(resolved_special.redacted_url, "http://10.0.0.2:8080/");
        assert!(resolved_special.label.contains("US-ISP-1"));

        // 2. Undecrypted ag_enc_* password falls back to URL credentials when present
        let resolved_fb = resolve_outbound_proxy_for_account_with_config(
            Some("acc_cipher_fb"),
            &pool_cfg,
            None,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            resolved_fb.url,
            "socks5://fallback_u:fallback_p@10.0.0.3:1080"
        );

        // 3. Undecrypted ag_enc_* password without URL credentials is rejected cleanly
        let cipher_err = resolve_outbound_proxy_for_account_with_config(
            Some("acc_cipher_bad"),
            &pool_cfg,
            None,
            false,
        )
        .unwrap_err();
        assert!(cipher_err.contains("ag_enc_*"));

        // 4. Unbound account only picks from unbound pool entries (never steals bound proxies)
        let unbound = resolve_outbound_proxy_for_account_with_config(
            Some("acc_unbound"),
            &pool_cfg,
            None,
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(unbound.url, "http://10.0.0.6:3128");

        // 5. Strict mode fails on disabled or missing bound proxy
        let disabled_err = resolve_outbound_proxy_for_account_with_config(
            Some("acc_disabled"),
            &pool_cfg,
            None,
            true,
        )
        .unwrap_err();
        assert!(disabled_err.contains("Strict Proxy"));

        let missing_err = resolve_outbound_proxy_for_account_with_config(
            Some("acc_missing"),
            &pool_cfg,
            None,
            true,
        )
        .unwrap_err();
        assert!(missing_err.contains("Strict Proxy"));

        // 6. Empty/disabled pool falls back to upstream_proxy when enabled, or fails in strict mode
        let empty_pool = ProxyPoolConfig::default();
        let upstream = crate::proxy::config::UpstreamProxyConfig {
            enabled: true,
            url: "socks5://127.0.0.1:1080/".to_string(),
            use_system_proxy: true,
        };
        let via_upstream = resolve_outbound_proxy_for_account_with_config(
            Some("acc_any"),
            &empty_pool,
            Some(&upstream),
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(via_upstream.url, "socks5://127.0.0.1:1080");
        assert_eq!(via_upstream.label, "upstream_proxy");

        let strict_no_proxy_err = resolve_outbound_proxy_for_account_with_config(
            Some("acc_any"),
            &empty_pool,
            None,
            true,
        )
        .unwrap_err();
        assert!(strict_no_proxy_err.contains("Strict Proxy"));
    }

    #[test]
    fn test_validate_health_check_url_allows_public_http_https() {
        for url in [
            "https://cp.cloudflare.com/generate_204",
            "http://example.com/health",
            "https://1.1.1.1/cdn-cgi/trace",
            "https://[2606:4700:4700::1111]/",
        ] {
            assert!(
                validate_health_check_url(url).is_ok(),
                "expected allowed: {url}"
            );
        }
    }

    #[test]
    fn test_validate_health_check_url_rejects_invalid_and_ssrf_targets() {
        for url in [
            "file:///etc/passwd",
            "ftp://example.com/file",
            "not-a-url",
            "http://localhost:8045/internal/warmup",
            "http://sub.localhost/api",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://127.0.0.1:8045/health",
            "http://127.10.0.1/",
            "http://10.0.0.1/",
            "http://172.16.0.5/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://224.0.0.1/",
            "http://[::1]:8045/",
            "http://[::]/",
            "http://[fc00::1]/",
            "http://[fd12:3456::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:169.254.169.254]/",
        ] {
            assert!(
                validate_health_check_url(url).is_err(),
                "expected rejected: {url}"
            );
        }
    }
}
