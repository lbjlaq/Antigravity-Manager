use crate::proxy::config::{ProxyPoolConfig, UpstreamProxyConfig};
use crate::proxy::external::config::{EgressProxyMode, ExternalProvider};
use crate::proxy::proxy_pool::{build_proxy_config_from_entry, ProxyPoolManager};
use crate::proxy::server::AppState;
use crate::proxy::upstream::client::UpstreamClient;
use dashmap::DashMap;
use once_cell::sync::Lazy;
use rquest::Client;
use std::sync::Arc;
use std::time::Duration;

static EXTERNAL_CLIENT_CACHE: Lazy<DashMap<String, Client>> = Lazy::new(DashMap::new);

pub fn clear_external_client_cache() {
    EXTERNAL_CLIENT_CACHE.clear();
}

/// 出口代理上下文（统一兼容运行态 AppState 与离线/Tauri 命令态）
#[derive(Clone)]
pub struct EgressContext {
    pub upstream_proxy: UpstreamProxyConfig,
    pub proxy_pool: ProxyPoolConfig,
    pub proxy_pool_manager: Option<Arc<ProxyPoolManager>>,
    pub upstream_client: Option<Arc<UpstreamClient>>,
}

impl EgressContext {
    pub async fn from_state(state: &AppState) -> Self {
        let upstream_proxy = state.upstream_proxy.read().await.clone();
        let proxy_pool = state.proxy_pool_state.read().await.clone();
        Self {
            upstream_proxy,
            proxy_pool,
            proxy_pool_manager: Some(state.proxy_pool_manager.clone()),
            upstream_client: Some(state.upstream.clone()),
        }
    }

    pub fn from_disk_config() -> Self {
        let app_cfg = crate::modules::config::load_app_config().unwrap_or_default();
        Self {
            upstream_proxy: app_cfg.proxy.upstream_proxy,
            proxy_pool: app_cfg.proxy.proxy_pool,
            proxy_pool_manager: crate::proxy::proxy_pool::get_global_proxy_pool(),
            upstream_client: None,
        }
    }
}

/// 为外部渠道解析并构建出站 HTTP 客户端，默认继承原有反代出口配置
pub async fn resolve_external_http_client(
    state: &AppState,
    provider: &ExternalProvider,
    timeout_secs: u64,
) -> Result<Client, String> {
    let ctx = EgressContext::from_state(state).await;
    resolve_external_http_client_with_context(&ctx, provider, timeout_secs).await
}

pub async fn resolve_external_http_client_with_context(
    ctx: &EgressContext,
    provider: &ExternalProvider,
    timeout_secs: u64,
) -> Result<Client, String> {
    let effective_timeout = timeout_secs.clamp(5, 7200);
    match provider.egress_mode {
        EgressProxyMode::Direct => get_or_build_direct_client(effective_timeout),
        EgressProxyMode::BoundProxy => {
            if let Some(proxy_id) = provider
                .bound_proxy_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(entry) = ctx.proxy_pool.proxies.iter().find(|p| p.id == proxy_id) {
                    let cache_key =
                        format!("bound:{}:{}:{}", entry.id, entry.url, effective_timeout);
                    if let Some(cached) = EXTERNAL_CLIENT_CACHE.get(&cache_key) {
                        return Ok(cached.clone());
                    }
                    let pool_proxy = build_proxy_config_from_entry(entry)?;
                    let client = build_client_builder(effective_timeout)
                        .proxy(pool_proxy.proxy)
                        .build()
                        .map_err(|e| format!("Failed to build bound proxy client: {}", e))?;
                    EXTERNAL_CLIENT_CACHE.insert(cache_key, client.clone());
                    return Ok(client);
                }
                tracing::warn!(
                    provider = %provider.name,
                    proxy_id = %proxy_id,
                    "Bound proxy node not found in proxy_pool; falling back to inherited egress"
                );
            }
            resolve_inherited_egress_client(ctx, effective_timeout).await
        }
        EgressProxyMode::Inherit => resolve_inherited_egress_client(ctx, effective_timeout).await,
    }
}

async fn resolve_inherited_egress_client(
    ctx: &EgressContext,
    timeout_secs: u64,
) -> Result<Client, String> {
    if ctx.proxy_pool.enabled {
        if let Some(pool_mgr) = &ctx.proxy_pool_manager {
            return pool_mgr.try_get_effective_client(None, timeout_secs).await;
        }
        if let Some(first_enabled) = ctx.proxy_pool.proxies.iter().find(|p| p.enabled) {
            let pool_proxy = build_proxy_config_from_entry(first_enabled)?;
            return build_client_builder(timeout_secs)
                .proxy(pool_proxy.proxy)
                .build()
                .map_err(|e| format!("Failed to build pool proxy client: {}", e));
        }
    }

    if ctx.upstream_proxy.enabled && !ctx.upstream_proxy.url.trim().is_empty() {
        let normalized = crate::proxy::config::normalize_proxy_url(&ctx.upstream_proxy.url);
        let cache_key = format!("upstream:{}:{}", normalized, timeout_secs);
        if let Some(cached) = EXTERNAL_CLIENT_CACHE.get(&cache_key) {
            return Ok(cached.clone());
        }
        let proxy = rquest::Proxy::all(&normalized)
            .map_err(|e| format!("Invalid upstream proxy URL: {}", e))?;
        let client = build_client_builder(timeout_secs)
            .proxy(proxy)
            .build()
            .map_err(|e| format!("Failed to build upstream proxy client: {}", e))?;
        EXTERNAL_CLIENT_CACHE.insert(cache_key, client.clone());
        return Ok(client);
    }

    if let Some(upstream) = &ctx.upstream_client {
        return Ok(upstream.get_client(None).await);
    }

    get_or_build_direct_client(timeout_secs)
}

fn get_or_build_direct_client(timeout_secs: u64) -> Result<Client, String> {
    let cache_key = format!("direct:{}", timeout_secs);
    if let Some(cached) = EXTERNAL_CLIENT_CACHE.get(&cache_key) {
        return Ok(cached.clone());
    }
    let client = build_client_builder(timeout_secs)
        .build()
        .map_err(|e| format!("Failed to build direct HTTP client: {}", e))?;
    EXTERNAL_CLIENT_CACHE.insert(cache_key, client.clone());
    Ok(client)
}

fn build_client_builder(timeout_secs: u64) -> rquest::ClientBuilder {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(10)
        .pool_idle_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(timeout_secs))
}
