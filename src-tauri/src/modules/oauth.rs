use crate::proxy::proxy_pool::AddAccountProxyOptions;
use serde::{Deserialize, Serialize};

// Google OAuth configuration
// 个人版官方客户端 (IDE 默认)
const CLIENT_ID: &str = "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
const CLIENT_SECRET: &str = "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";

// 企业版 / GCP (Vertex AI) 官方客户端
const GCP_CLIENT_ID: &str =
    "884354919052-36trc1jjb3tguiac32ov6cod268c5blh.apps.googleusercontent.com";
const GCP_CLIENT_SECRET: &str = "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";

pub const BUILTIN_PERSONAL_CLIENT_KEY: &str = "antigravity_personal";
pub const BUILTIN_ENTERPRISE_CLIENT_KEY: &str = "antigravity_enterprise";
pub const BUILTIN_UNIFIED_CLIENT_KEY: &str = "antigravity_unified";
pub const BUILTIN_GCP_CLIENT_KEY: &str = "antigravity_gcp";

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
pub(crate) const TOKEN_REFRESH_SKEW_SECONDS: i64 = 900;

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const FLEXIBLE_API_SCOPE: &str = "https://www.googleapis.com/auth/flexible-api";

#[derive(Debug, Serialize, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub expires_in: i64,
    #[serde(default)]
    pub token_type: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(skip)]
    pub oauth_client_key: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UserInfo {
    pub email: String,
    pub name: Option<String>,
    pub given_name: Option<String>,
    pub family_name: Option<String>,
    pub picture: Option<String>,
}

impl UserInfo {
    /// Get best display name
    pub fn get_display_name(&self) -> Option<String> {
        // Prefer name
        if let Some(name) = &self.name {
            if !name.trim().is_empty() {
                return Some(name.clone());
            }
        }

        // If name is empty, combine given_name and family_name
        match (&self.given_name, &self.family_name) {
            (Some(given), Some(family)) => Some(format!("{} {}", given, family)),
            (Some(given), None) => Some(given.clone()),
            (None, Some(family)) => Some(family.clone()),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Clone)]
struct OAuthClientConfig {
    key: String,
    label: String,
    client_id: String,
    client_secret: String,
    is_builtin: bool,
}

#[derive(Debug, Clone)]
struct OAuthClientRegistry {
    clients: Vec<OAuthClientConfig>,
    active_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthClientDescriptor {
    pub key: String,
    pub label: String,
    pub client_id: String,
    pub is_active: bool,
    pub is_builtin: bool,
    #[serde(default)]
    pub is_gcp_tos: bool,
}

const OAUTH_CLIENTS_ENV: &str = "ANTIGRAVITY_OAUTH_CLIENTS";
const ACTIVE_OAUTH_CLIENT_ENV: &str = "ANTIGRAVITY_OAUTH_CLIENT_KEY";
const DEFAULT_OAUTH_CLIENT_KEY: &str = "antigravity_enterprise";

static OAUTH_CLIENT_REGISTRY: std::sync::OnceLock<std::sync::RwLock<OAuthClientRegistry>> =
    std::sync::OnceLock::new();

fn normalize_client_key(key: &str) -> String {
    key.trim().to_ascii_lowercase()
}

pub fn is_gcp_enterprise_client(client_key: Option<&str>) -> bool {
    let key = match client_key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => k.to_ascii_lowercase(),
        None => return false,
    };
    key == BUILTIN_GCP_CLIENT_KEY || key.contains("gcp") || key.contains("vertex")
}

fn build_registry() -> OAuthClientRegistry {
    let mut clients: Vec<OAuthClientConfig> = vec![
        OAuthClientConfig {
            key: normalize_client_key(DEFAULT_OAUTH_CLIENT_KEY),
            label: "Antigravity (Standard)".to_string(),
            client_id: CLIENT_ID.to_string(),
            client_secret: CLIENT_SECRET.to_string(),
            is_builtin: true,
        },
        OAuthClientConfig {
            key: normalize_client_key(BUILTIN_GCP_CLIENT_KEY),
            label: "Google Cloud / Vertex AI (Enterprise)".to_string(),
            client_id: GCP_CLIENT_ID.to_string(),
            client_secret: GCP_CLIENT_SECRET.to_string(),
            is_builtin: true,
        },
        OAuthClientConfig {
            key: BUILTIN_UNIFIED_CLIENT_KEY.into(),
            label: "Antigravity Unified (Personal, 2.40+)".into(),
            client_id: GCP_CLIENT_ID.into(),
            client_secret: GCP_CLIENT_SECRET.into(),
            is_builtin: true,
        },
    ];

    if let Ok(raw_extra_clients) = std::env::var(OAUTH_CLIENTS_ENV) {
        for entry in raw_extra_clients.split(';') {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }

            // Expected format: key|client_id|client_secret|optional_label
            let parts: Vec<&str> = trimmed.split('|').map(|v| v.trim()).collect();
            if parts.len() < 3 {
                crate::modules::logger::log_warn(&format!(
                    "Ignored invalid OAuth client entry in {}: {}",
                    OAUTH_CLIENTS_ENV, trimmed
                ));
                continue;
            }

            let key = normalize_client_key(parts[0]);
            if key.is_empty() || parts[1].is_empty() || parts[2].is_empty() {
                crate::modules::logger::log_warn(&format!(
                    "Ignored incomplete OAuth client entry in {}: {}",
                    OAUTH_CLIENTS_ENV, trimmed
                ));
                continue;
            }

            let label = if parts.len() >= 4 && !parts[3].is_empty() {
                parts[3].to_string()
            } else {
                key.clone()
            };

            let custom_client = OAuthClientConfig {
                key: key.clone(),
                label,
                client_id: parts[1].to_string(),
                client_secret: parts[2].to_string(),
                is_builtin: false,
            };

            if let Some(existing_index) = clients.iter().position(|c| c.key == key) {
                clients[existing_index] = custom_client;
                crate::modules::logger::log_info(&format!(
                    "OAuth client '{}' overridden by {}",
                    key, OAUTH_CLIENTS_ENV
                ));
            } else {
                clients.push(custom_client);
                crate::modules::logger::log_info(&format!(
                    "OAuth client '{}' loaded from {}",
                    key, OAUTH_CLIENTS_ENV
                ));
            }
        }
    }

    let mut active_key = std::env::var(ACTIVE_OAUTH_CLIENT_ENV)
        .ok()
        .map(|v| normalize_client_key(&v))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| normalize_client_key(DEFAULT_OAUTH_CLIENT_KEY));

    if !clients.iter().any(|c| c.key == active_key) {
        active_key = clients
            .first()
            .map(|c| c.key.clone())
            .unwrap_or_else(|| normalize_client_key(DEFAULT_OAUTH_CLIENT_KEY));
    }

    OAuthClientRegistry {
        clients,
        active_key,
    }
}

fn oauth_registry() -> &'static std::sync::RwLock<OAuthClientRegistry> {
    OAUTH_CLIENT_REGISTRY.get_or_init(|| std::sync::RwLock::new(build_registry()))
}

fn get_client_by_key<'a>(
    clients: &'a [OAuthClientConfig],
    client_key: &str,
) -> Option<&'a OAuthClientConfig> {
    let normalized = normalize_client_key(client_key);
    clients.iter().find(|c| c.key == normalized)
}

fn active_or_first_client(registry: &OAuthClientRegistry) -> Option<OAuthClientConfig> {
    if let Some(active) = get_client_by_key(&registry.clients, &registry.active_key) {
        return Some(active.clone());
    }
    registry.clients.first().cloned()
}

fn select_auth_client(client_key: Option<&str>) -> Result<OAuthClientConfig, String> {
    let registry_guard = oauth_registry().read().map_err(|e| e.to_string())?;
    let registry = &*registry_guard;

    if registry.clients.is_empty() {
        return Err("No OAuth clients configured".to_string());
    }

    if let Some(key) = client_key {
        if let Some(client) = get_client_by_key(&registry.clients, key) {
            return Ok(client.clone());
        }
        return Err(format!("Unknown OAuth client key: {}", key));
    }

    active_or_first_client(registry).ok_or_else(|| "No OAuth clients configured".to_string())
}

fn get_candidate_clients(preferred_client_key: Option<&str>) -> Vec<OAuthClientConfig> {
    let registry_guard = match oauth_registry().read() {
        Ok(guard) => guard,
        Err(_) => return vec![],
    };
    let registry = &*registry_guard;

    let mut candidates = Vec::new();
    let mut seen = std::collections::HashSet::new();

    let mut push_candidate = |client: &OAuthClientConfig| {
        if seen.insert(client.client_id.clone()) {
            candidates.push(client.clone());
        }
    };

    if let Some(preferred_key) = preferred_client_key {
        if let Some(preferred) = get_client_by_key(&registry.clients, preferred_key) {
            push_candidate(preferred);
        } else {
            crate::modules::logger::log_warn(&format!(
                "Preferred OAuth client '{}' not found; fallback to active client list",
                preferred_key
            ));
        }
    }

    if let Some(active) = get_client_by_key(&registry.clients, &registry.active_key) {
        push_candidate(active);
    }

    for client in &registry.clients {
        push_candidate(client);
    }

    candidates
}

fn is_client_mismatch_error(status: reqwest::StatusCode, error_text: &str) -> bool {
    let text = error_text.to_ascii_lowercase();
    status == reqwest::StatusCode::BAD_REQUEST
        || status == reqwest::StatusCode::UNAUTHORIZED
        || status == reqwest::StatusCode::FORBIDDEN
        || text.contains("unauthorized_client")
        || text.contains("invalid_client")
}

fn normalize_refreshed_oauth_client_key(
    current_token: &crate::models::TokenData,
    refreshed_client_key: Option<String>,
) -> Option<String> {
    let resolved = refreshed_client_key.or_else(|| current_token.oauth_client_key.clone());
    let project_missing = current_token
        .project_id
        .as_deref()
        .map(str::trim)
        .map(|value| value.is_empty())
        .unwrap_or(true);

    if current_token.oauth_client_key.is_none()
        && project_missing
        && matches!(resolved.as_deref(), Some("antigravity_enterprise"))
    {
        crate::modules::logger::log_warn(
            "Refreshed token via enterprise client for a legacy account without project_id; keep oauth_client_key unset to avoid accidental enterprise lock",
        );
        return None;
    }

    resolved
}

pub fn list_oauth_clients() -> Result<Vec<OAuthClientDescriptor>, String> {
    let registry_guard = oauth_registry().read().map_err(|e| e.to_string())?;
    let registry = &*registry_guard;

    Ok(registry
        .clients
        .iter()
        .map(|client| OAuthClientDescriptor {
            key: client.key.clone(),
            label: client.label.clone(),
            client_id: client.client_id.clone(),
            is_active: client.key == registry.active_key,
            is_builtin: client.is_builtin,
            is_gcp_tos: is_gcp_enterprise_client(Some(&client.key)),
        })
        .collect())
}

pub fn get_active_oauth_client_key() -> Result<String, String> {
    let registry_guard = oauth_registry().read().map_err(|e| e.to_string())?;
    Ok(registry_guard.active_key.clone())
}

pub fn set_active_oauth_client_key(client_key: &str) -> Result<(), String> {
    let mut registry_guard = oauth_registry().write().map_err(|e| e.to_string())?;
    let normalized = normalize_client_key(client_key);

    if get_client_by_key(&registry_guard.clients, &normalized).is_none() {
        let available = registry_guard
            .clients
            .iter()
            .map(|c| c.key.clone())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "Unknown OAuth client key '{}'. Available: {}",
            client_key, available
        ));
    }

    registry_guard.active_key = normalized.clone();
    crate::modules::logger::log_info(&format!("Active OAuth client switched to '{}'", normalized));
    Ok(())
}

/// Check whether the resolved OAuth client for `client_key` (or active client when `None`) is the built-in client.
pub fn is_builtin_oauth_client(client_key: Option<&str>) -> bool {
    select_auth_client(client_key)
        .map(|c| c.is_builtin)
        .unwrap_or(true)
}

fn uses_flexible_api_scope(client: &OAuthClientConfig) -> bool {
    let key = normalize_client_key(&client.key);
    key == BUILTIN_GCP_CLIENT_KEY
        || key == BUILTIN_UNIFIED_CLIENT_KEY
        || client.client_id == GCP_CLIENT_ID
}

/// Generate OAuth authorization URL with optional client selection.
/// Returns (auth_url, resolved_client_key).
pub fn get_auth_url_with_client(
    redirect_uri: &str,
    state: &str,
    client_key: Option<&str>,
) -> Result<(String, String), String> {
    let client = select_auth_client(client_key)?;
    let use_flexible_api = uses_flexible_api_scope(&client);

    let scopes = if use_flexible_api {
        FLEXIBLE_API_SCOPE.to_string()
    } else {
        [
            "openid",
            "https://www.googleapis.com/auth/cloud-platform",
            "https://www.googleapis.com/auth/userinfo.email",
            "https://www.googleapis.com/auth/userinfo.profile",
            "https://www.googleapis.com/auth/cclog",
            "https://www.googleapis.com/auth/experimentsandconfigs",
            // Required by recent official AGY CLI releases (e.g. v1.5.x).
            "https://www.googleapis.com/auth/aicode",
        ]
        .join(" ")
    };

    let mut params = vec![
        ("client_id", client.client_id.as_str()),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", scopes.as_str()),
        ("access_type", "offline"),
        ("prompt", "consent"),
        ("state", state),
    ];
    if !use_flexible_api {
        params.push(("include_granted_scopes", "true"));
    }

    let url = url::Url::parse_with_params(AUTH_URL, &params)
        .map_err(|e| format!("Invalid Auth URL: {}", e))?;
    Ok((url.to_string(), client.key))
}

/// Generate OAuth authorization URL using current active client.
pub fn get_auth_url(redirect_uri: &str, state: &str) -> String {
    get_auth_url_with_client(redirect_uri, state, None)
        .map(|(url, _)| url)
        .expect("Failed to build OAuth URL")
}

/// 判断是否属于未到达 Google 授权服务或服务端临时故障的瞬态网络错误。
///
/// 关键依据：OAuth 授权码（authorization_code）是一次性使用的凭据，
/// 仅当请求真实到达 Google 且由 Google 明确返回 4xx 业务响应（如 invalid_grant、unauthorized_client）时，
/// 授权码才被服务端核验并标记消耗。
/// 若在传输层阶段遭遇连接中断、超时、DNS/TLS 握手失败，或者 Google 抛出 5xx 服务端瞬态异常，
/// 授权码在服务端根本未被消耗，进行轻量退避重试可有效挽救网络抖动，杜绝浪费用户已完成的浏览器授权。
pub fn is_transient_exchange_error(status: Option<reqwest::StatusCode>) -> bool {
    match status {
        // 无状态码说明在网络传输/连接/超时阶段即发生错误，请求未获得 HTTP 响应
        None => true,
        // 5xx 服务端错误属 Google 侧瞬态抖动，授权码未成功用于业务鉴权，可重试
        Some(s) if s.is_server_error() => true,
        // 429 频率限制属于瞬态可退避重试
        Some(s) if s == reqwest::StatusCode::TOO_MANY_REQUESTS => true,
        // 其余情况（如 4xx 业务错误：400 Bad Request、401 Unauthorized）不可重试
        _ => false,
    }
}

fn format_strict_proxy_network_error(
    action: &str,
    proxy_label: Option<&str>,
    err: impl std::fmt::Display,
) -> String {
    match proxy_label {
        Some(label) => format!(
            "[Strict Proxy] 通过代理节点 '{}' 执行 {} 失败: {}（严格代理模式已禁止回退到其他出口或直连）",
            label, action, err
        ),
        None => format!(
            "[Strict Proxy] 严格代理模式下执行 {} 失败: {}（已禁止回退直连）",
            action, err
        ),
    }
}

async fn exchange_code_once(
    code: &str,
    redirect_uri: &str,
    client_cfg: &OAuthClientConfig,
    proxy_options: Option<&AddAccountProxyOptions>,
) -> Result<TokenResponse, (Option<reqwest::StatusCode>, String)> {
    let (client, strict_mode, proxy_label) = if let Some(opts) = proxy_options {
        let resolved = crate::proxy::proxy_pool::resolve_client_for_add_account(opts, false, 60)
            .await
            .map_err(|e| (None, e))?;
        (resolved.client, resolved.strict, resolved.proxy_label)
    } else if let Some(pool) = crate::proxy::proxy_pool::get_global_proxy_pool() {
        let strict = pool.is_strict_mode().await;
        let client = pool
            .try_get_effective_standard_client(None, 60)
            .await
            .map_err(|e| (None, e))?;
        (client, strict, None)
    } else {
        (
            crate::utils::http::build_ephemeral_standard_client(60),
            false,
            None,
        )
    };

    let params = [
        ("client_id", client_cfg.client_id.as_str()),
        ("client_secret", client_cfg.client_secret.as_str()),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
    ];

    tracing::debug!(
        "[OAuth] Sending exchange_code request with User-Agent: {}",
        crate::constants::NATIVE_OAUTH_USER_AGENT.as_str()
    );

    const MAX_EXCHANGE_ATTEMPTS: usize = 3;
    let mut last_status: Option<reqwest::StatusCode> = None;
    let mut last_err_msg = String::new();

    for attempt in 1..=MAX_EXCHANGE_ATTEMPTS {
        if attempt > 1 {
            let backoff_ms = (attempt - 1) as u64 * 500;
            tracing::info!(
                "[OAuth] Retrying token exchange for [{}] (attempt {}/{}) after {}ms backoff...",
                client_cfg.key,
                attempt,
                MAX_EXCHANGE_ATTEMPTS,
                backoff_ms
            );
            tokio::time::sleep(tokio::time::Duration::from_millis(backoff_ms)).await;
        }

        let send_res = client
            .post(TOKEN_URL)
            .header(
                rquest::header::USER_AGENT,
                crate::constants::NATIVE_OAUTH_USER_AGENT.as_str(),
            )
            .form(&params)
            .send()
            .await;

        let response = match send_res {
            Ok(resp) => resp,
            Err(e) => {
                last_status = None;
                last_err_msg = if strict_mode {
                    format_strict_proxy_network_error("OAuth Token 交换", proxy_label.as_deref(), e)
                } else {
                    format!(
                        "Token exchange request failed: {}. 浏览器已成功完成授权，但客户端连接 Google 授权端点失败。桌面客户端网络不自动沿用浏览器专用代理，请在设置中配置代理（或检查网络连通性）后重试。",
                        e
                    )
                };
                // 传输层失败未到达 Google，授权码未消耗，继续瞬态退避重试
                continue;
            }
        };

        let status = response.status();
        if status.is_success() {
            let mut token_res = response
                .json::<TokenResponse>()
                .await
                .map_err(|e| (None, format!("Token parsing failed: {}", e)))?;
            token_res.oauth_client_key = Some(client_cfg.key.clone());

            // Add detailed logs
            crate::modules::logger::log_info(&format!(
                "Token exchange successful via [{}]! access_token: {}..., refresh_token: {}",
                client_cfg.key,
                &token_res.access_token.chars().take(20).collect::<String>(),
                if token_res.refresh_token.is_some() {
                    "✓"
                } else {
                    "✗ Missing"
                }
            ));

            // Log warning if refresh_token is missing
            if token_res.refresh_token.is_none() {
                crate::modules::logger::log_warn(
                    "Warning: Google did not return a refresh_token. Potential reasons:\n\
                     1. User has previously authorized this application\n\
                     2. Need to revoke access in Google Cloud Console and retry\n\
                     3. OAuth parameter configuration issue",
                );
            }

            return Ok(token_res);
        }

        let error_text = response.text().await.unwrap_or_default();
        last_status = Some(status);
        last_err_msg = format!("Token exchange failed (HTTP {}): {}", status, error_text);

        // 若不是瞬态错误（例如 4xx 业务错误，如 client mismatch 或 invalid grant），立即跳出重试循环，
        // 允许外部根据 mismatch 决定是否切换下一个候选 client，避免用已被消耗的 code 做无意义重试
        if !is_transient_exchange_error(Some(status)) {
            break;
        }
    }

    Err((last_status, last_err_msg))
}

/// Exchange authorization code for token using optional preferred client and proxy options.
pub async fn exchange_code_with_options(
    code: &str,
    redirect_uri: &str,
    preferred_client_key: Option<&str>,
    proxy_options: Option<&AddAccountProxyOptions>,
) -> Result<TokenResponse, String> {
    let candidates = get_candidate_clients(preferred_client_key);
    if candidates.is_empty() {
        return Err("No OAuth clients configured".to_string());
    }

    let mut attempt_errors: Vec<String> = Vec::new();

    for (idx, client_cfg) in candidates.iter().enumerate() {
        match exchange_code_once(code, redirect_uri, client_cfg, proxy_options).await {
            Ok(token_res) => {
                if idx > 0 {
                    crate::modules::logger::log_info(&format!(
                        "OAuth code exchange recovered via fallback client [{}]",
                        client_cfg.key
                    ));
                }
                return Ok(token_res);
            }
            Err((status_opt, err_msg)) => {
                let should_fallback = status_opt
                    .map(|status| is_client_mismatch_error(status, &err_msg))
                    .unwrap_or(false);

                attempt_errors.push(format!("{} => {}", client_cfg.key, err_msg));

                if should_fallback {
                    crate::modules::logger::log_warn(&format!(
                        "OAuth code exchange failed for client [{}], trying next client: {}",
                        client_cfg.key, err_msg
                    ));
                    continue;
                }

                return Err(format!(
                    "Token exchange failed for client [{}]: {}",
                    client_cfg.key, err_msg
                ));
            }
        }
    }

    Err(format!(
        "Token exchange failed for all OAuth clients: {}",
        attempt_errors.join(" | ")
    ))
}

/// Exchange authorization code for token using optional preferred client.
/// When preferred/active client mismatches, fallback to other configured clients.
pub async fn exchange_code_with_client(
    code: &str,
    redirect_uri: &str,
    preferred_client_key: Option<&str>,
) -> Result<TokenResponse, String> {
    exchange_code_with_options(code, redirect_uri, preferred_client_key, None).await
}

/// Exchange authorization code for token
pub async fn exchange_code(code: &str, redirect_uri: &str) -> Result<TokenResponse, String> {
    exchange_code_with_client(code, redirect_uri, None).await
}

async fn refresh_access_token_once(
    refresh_token: &str,
    account_id: Option<&str>,
    client_cfg: &OAuthClientConfig,
    proxy_options: Option<&AddAccountProxyOptions>,
) -> Result<TokenResponse, (Option<reqwest::StatusCode>, String)> {
    let (client, strict_mode, proxy_label) = if let Some(opts) = proxy_options {
        let resolved = crate::proxy::proxy_pool::resolve_client_for_add_account(opts, false, 60)
            .await
            .map_err(|e| (None, e))?;
        (resolved.client, resolved.strict, resolved.proxy_label)
    } else if let Some(pool) = crate::proxy::proxy_pool::get_global_proxy_pool() {
        let strict = pool.is_strict_mode().await;
        let client = pool
            .try_get_effective_standard_client(account_id, 60)
            .await
            .map_err(|e| (None, e))?;
        (client, strict, None)
    } else {
        (
            crate::utils::http::get_long_standard_client_for_account(account_id),
            false,
            None,
        )
    };

    let params = [
        ("client_id", client_cfg.client_id.as_str()),
        ("client_secret", client_cfg.client_secret.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];

    // [FIX #1583] 提供更详细的日志，帮助诊断 Docker 环境下的代理问题
    if let Some(id) = account_id {
        crate::modules::logger::log_info(&format!("Refreshing Token for account: {}...", id));
    } else {
        crate::modules::logger::log_info("Refreshing Token for generic request (no account_id)...");
    }

    tracing::debug!(
        "[OAuth] Sending refresh_access_token request with User-Agent: {}",
        crate::constants::NATIVE_OAUTH_USER_AGENT.as_str()
    );

    let response = client
        .post(TOKEN_URL)
        .header(
            rquest::header::USER_AGENT,
            crate::constants::NATIVE_OAUTH_USER_AGENT.as_str(),
        )
        .form(&params)
        .send()
        .await
        .map_err(|e| {
            if strict_mode {
                (
                    None,
                    format_strict_proxy_network_error(
                        "Refresh Token 校验/刷新",
                        proxy_label.as_deref(),
                        e,
                    ),
                )
            } else if e.is_connect() || e.is_timeout() {
                (
                    None,
                    format!(
                        "Refresh request failed: {}. 无法连接 Google 授权服务器，请检查代理设置。",
                        e
                    ),
                )
            } else {
                (None, format!("Refresh request failed: {}", e))
            }
        })?;

    if response.status().is_success() {
        let mut token_data = response
            .json::<TokenResponse>()
            .await
            .map_err(|e| (None, format!("Refresh data parsing failed: {}", e)))?;
        token_data.oauth_client_key = Some(client_cfg.key.clone());

        crate::modules::logger::log_info(&format!(
            "Token refreshed successfully via [{}]! Expires in: {} seconds",
            client_cfg.key, token_data.expires_in
        ));
        Ok(token_data)
    } else {
        let status = response.status();
        let error_text = response.text().await.unwrap_or_default();
        Err((Some(status), format!("Refresh failed: {}", error_text)))
    }
}

/// Refresh access_token using refresh_token with optional preferred OAuth client key and proxy options.
pub async fn refresh_access_token_with_options(
    refresh_token: &str,
    account_id: Option<&str>,
    preferred_client_key: Option<&str>,
    proxy_options: Option<&AddAccountProxyOptions>,
) -> Result<TokenResponse, String> {
    // AM uses "antigravity" for the legacy desktop client. Keep fallback
    // discovery for imports without a known issuer, not for named grants.
    let candidates = match preferred_client_key.filter(|k| !k.trim().is_empty()) {
        Some(key) => {
            let resolved = match key {
                "antigravity" | BUILTIN_PERSONAL_CLIENT_KEY => BUILTIN_ENTERPRISE_CLIENT_KEY,
                _ => key,
            };
            let mut client = select_auth_client(Some(resolved))?;
            client.key = key.to_owned();
            vec![client]
        }
        None => get_candidate_clients(None),
    };
    if candidates.is_empty() {
        return Err("No OAuth clients configured".to_string());
    }

    let mut attempt_errors: Vec<String> = Vec::new();

    for (idx, client_cfg) in candidates.iter().enumerate() {
        let mut last_attempt_err = None;
        let mut recovered_token = None;

        // 对同一个 OAuth Client 最多执行 2 次尝试（首次遇 invalid_grant 进行 500ms 短退避重试确认）
        for retry_count in 0..2 {
            if retry_count > 0 {
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            }
            match refresh_access_token_once(refresh_token, account_id, client_cfg, proxy_options)
                .await
            {
                Ok(token_res) => {
                    recovered_token = Some(token_res);
                    break;
                }
                Err((status_opt, err_msg)) => {
                    let is_grant_error = err_msg.contains("invalid_grant");
                    if is_grant_error && retry_count == 0 {
                        crate::modules::logger::log_warn(&format!(
                            "[OAuth] Client [{}] 收到疑似 invalid_grant，将在 500ms 后进行二次退避确认...",
                            client_cfg.key
                        ));
                        last_attempt_err = Some((status_opt, err_msg));
                        continue;
                    }
                    last_attempt_err = Some((status_opt, err_msg));
                    break;
                }
            }
        }

        if let Some(token_res) = recovered_token {
            if idx > 0 {
                crate::modules::logger::log_info(&format!(
                    "Refresh recovered via fallback OAuth client [{}]",
                    client_cfg.key
                ));
            }
            return Ok(token_res);
        }

        if let Some((status_opt, err_msg)) = last_attempt_err {
            let should_fallback = status_opt
                .map(|status| is_client_mismatch_error(status, &err_msg))
                .unwrap_or(false);

            attempt_errors.push(format!("{} => {}", client_cfg.key, err_msg));

            if should_fallback {
                crate::modules::logger::log_warn(&format!(
                    "Refresh failed for client [{}], trying next client: {}",
                    client_cfg.key, err_msg
                ));
                continue;
            }

            return Err(format!(
                "Refresh failed for client [{}]: {}",
                client_cfg.key, err_msg
            ));
        }
    }

    Err(format!(
        "Refresh failed for all OAuth clients: {}",
        attempt_errors.join(" | ")
    ))
}

/// Refresh access_token using refresh_token with optional preferred OAuth client key.
/// Only unbound imports may try multiple configured clients.
pub async fn refresh_access_token_with_client(
    refresh_token: &str,
    account_id: Option<&str>,
    preferred_client_key: Option<&str>,
) -> Result<TokenResponse, String> {
    refresh_access_token_with_options(refresh_token, account_id, preferred_client_key, None).await
}

/// Refresh access_token using refresh_token
pub async fn refresh_access_token(
    refresh_token: &str,
    account_id: Option<&str>,
) -> Result<TokenResponse, String> {
    refresh_access_token_with_client(refresh_token, account_id, None).await
}

/// Get user info with optional pre-selected proxy options
pub async fn get_user_info_with_options(
    access_token: &str,
    account_id: Option<&str>,
    proxy_options: Option<&AddAccountProxyOptions>,
) -> Result<UserInfo, String> {
    let (client, strict_mode, proxy_label) = if let Some(opts) = proxy_options {
        let resolved =
            crate::proxy::proxy_pool::resolve_client_for_add_account(opts, true, 15).await?;
        (resolved.client, resolved.strict, resolved.proxy_label)
    } else if let Some(pool) = crate::proxy::proxy_pool::get_global_proxy_pool() {
        let strict = pool.is_strict_mode().await;
        let client = pool.try_get_effective_client(account_id, 15).await?;
        (client, strict, None)
    } else {
        (
            crate::utils::http::get_client_for_account(account_id),
            false,
            None,
        )
    };

    let response = client
        .get(USERINFO_URL)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| {
            if strict_mode {
                format_strict_proxy_network_error("获取 Google 用户信息", proxy_label.as_deref(), e)
            } else {
                format!("User info request failed: {}", e)
            }
        })?;

    if response.status().is_success() {
        response
            .json::<UserInfo>()
            .await
            .map_err(|e| format!("User info parsing failed: {}", e))
    } else {
        let error_text = response.text().await.unwrap_or_default();
        Err(format!("Failed to get user info: {}", error_text))
    }
}

/// Get user info
pub async fn get_user_info(
    access_token: &str,
    account_id: Option<&str>,
) -> Result<UserInfo, String> {
    get_user_info_with_options(access_token, account_id, None).await
}

use crate::models::{token::ChannelToken, TokenData};

pub const ALL_OAUTH_CHANNELS_INVALID_GRANT_MARKER: &str = "all OAuth channels invalid_grant";

pub fn is_terminal_invalid_grant_for_token(token: &TokenData, err: &str) -> bool {
    let is_invalid_grant = err.contains("\"invalid_grant\"") || err.contains("invalid_grant");
    if !is_invalid_grant {
        return false;
    }
    !token.has_independent_channel() || err.contains(ALL_OAUTH_CHANNELS_INVALID_GRANT_MARKER)
}

fn is_promotable_sibling(token: &TokenData, sibling_key: &str, sibling: &ChannelToken) -> bool {
    if sibling.is_gcp_tos != token.is_gcp_tos {
        return false;
    }
    if !token.is_gcp_tos && sibling_key == BUILTIN_GCP_CLIENT_KEY {
        return false;
    }
    true
}

async fn try_failover_after_primary_invalid_grant<F, Fut>(
    token: &TokenData,
    primary_key: &str,
    primary_before: &ChannelToken,
    primary_err: String,
    exchange: &mut F,
) -> Result<TokenData, String>
where
    F: FnMut(String, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<TokenResponse, String>>,
{
    let mut candidates: Vec<(String, ChannelToken)> = Vec::new();
    for (sib_key, ch) in token.channel_tokens.iter().flatten() {
        if ch.refresh_token.trim().is_empty() || ch.same_grant(primary_before) {
            continue;
        }
        if let Some((_, existing)) = candidates
            .iter_mut()
            .find(|(k, v)| compatible_keys(k, sib_key) && v.same_grant(ch))
        {
            if !ch.access_token.is_empty()
                && (existing.access_token.is_empty()
                    || ch.expiry_timestamp > existing.expiry_timestamp)
            {
                existing.copy_credentials(ch);
            }
        } else {
            candidates.push((sib_key.clone(), ch.clone()));
        }
    }

    if candidates.is_empty() {
        return Err(primary_err);
    }

    if !token.is_gcp_tos {
        candidates.sort_by_key(|(k, _)| {
            if k == BUILTIN_UNIFIED_CLIENT_KEY {
                0
            } else {
                1
            }
        });
    }

    let mut all_siblings_invalid_grant = true;
    let mut dead_keys: Vec<String> = vec![primary_key.to_string()];
    let mut dead_grants: Vec<(String, ChannelToken)> = Vec::new();

    for (sib_key, mut sib_grant) in candidates {
        if !is_promotable_sibling(token, &sib_key, &sib_grant) {
            // Never cross-promote GCP-TOS and consumer grants, and never discard a
            // potentially rotated refresh token from an unpromotable sibling.
            all_siblings_invalid_grant = false;
            continue;
        }

        let sib_before = sib_grant.clone();
        match exchange(sib_grant.refresh_token.clone(), Some(sib_key.clone())).await {
            Ok(resp) => {
                sib_grant.access_token = resp.access_token;
                sib_grant.expires_in = resp.expires_in;
                sib_grant.expiry_timestamp = chrono::Utc::now().timestamp() + resp.expires_in;
                if let Some(rt) = resp.refresh_token.filter(|s| !s.trim().is_empty()) {
                    sib_grant.refresh_token = rt;
                }
                if let Some(id) = resp.id_token {
                    sib_grant.id_token = Some(id);
                }
                if !resp.token_type.is_empty() {
                    sib_grant.token_type = resp.token_type;
                }

                let resolved_key = resp
                    .oauth_client_key
                    .filter(|k| {
                        !k.trim().is_empty() && (token.is_gcp_tos || k != BUILTIN_GCP_CLIENT_KEY)
                    })
                    .unwrap_or_else(|| sib_key.clone());

                let mut promoted = token.clone();
                promoted.set_primary(&sib_grant);
                promoted.oauth_client_key = Some(resolved_key.clone());

                // Retain `Some(channels)` with the dead primary (and any confirmed-dead
                // siblings) purged so `commit_refresh` overwrites `doc["token"]["channel_tokens"]`
                // instead of leaving stale JSON.
                let mut channels = promoted.channel_tokens.take().unwrap_or_default();
                channels.retain(|k, ch| {
                    !(compatible_keys(primary_key, k) && ch.same_grant(primary_before))
                        && !dead_grants
                            .iter()
                            .any(|(dk, dg)| compatible_keys(dk, k) && ch.same_grant(dg))
                });
                let mut updated_existing = false;
                for (k, ch) in channels.iter_mut() {
                    if compatible_keys(&sib_key, k) && ch.same_grant(&sib_before) {
                        ch.copy_credentials(&sib_grant);
                        updated_existing = true;
                    }
                }
                if !updated_existing || !channels.contains_key(&resolved_key) {
                    channels.insert(resolved_key.clone(), sib_grant);
                }
                promoted.channel_tokens = Some(channels);

                tracing::warn!(
                    "Primary OAuth channel {} returned invalid_grant; automatically promoted live sibling channel {}",
                    primary_key,
                    resolved_key
                );
                return Ok(promoted);
            }
            Err(sib_err) => {
                if sib_err.contains("\"invalid_grant\"") || sib_err.contains("invalid_grant") {
                    dead_keys.push(sib_key.clone());
                    dead_grants.push((sib_key, sib_before));
                } else {
                    all_siblings_invalid_grant = false;
                    tracing::warn!(
                        "Sibling OAuth channel {} failed with non-terminal error during primary invalid_grant failover: {}",
                        sib_key,
                        sib_err
                    );
                }
            }
        }
    }

    if all_siblings_invalid_grant {
        return Err(format!(
            "{} ({}: {})",
            primary_err,
            ALL_OAUTH_CHANNELS_INVALID_GRANT_MARKER,
            dead_keys.join(", ")
        ));
    }

    Err(primary_err)
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum RefreshScope {
    Primary(i64),
    Quota,
    Switch,
    Classic(bool),
    Forced,
}

fn compatible_keys(a: &str, b: &str) -> bool {
    let unified = |k: &str| matches!(k, BUILTIN_GCP_CLIENT_KEY | BUILTIN_UNIFIED_CLIENT_KEY);
    let legacy = |k: &str| {
        matches!(
            k,
            "antigravity" | BUILTIN_ENTERPRISE_CLIENT_KEY | BUILTIN_PERSONAL_CLIENT_KEY
        )
    };
    a == b || (unified(a) && unified(b)) || (legacy(a) && legacy(b))
}

// A top-level token is a compatibility mirror, not a third grant.
// Group before refreshing so a rotated RT cannot trigger a second exchange.
async fn refresh_channels<F, Fut>(
    token: &TokenData,
    scope: RefreshScope,
    mut exchange: F,
) -> Result<TokenData, String>
where
    F: FnMut(String, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Result<TokenResponse, String>>,
{
    let mut result = token.clone();
    let now = chrono::Utc::now().timestamp();
    let primary = token.snapshot();
    let mut groups = vec![(token.key().to_owned(), primary.clone())];
    let target = match scope {
        RefreshScope::Classic(modern) => token.classic_channel(modern),
        RefreshScope::Switch => token.unified_channel(),
        _ => None,
    }
    .map(|(k, _)| k);
    for (key, ch) in token.channel_tokens.iter().flatten() {
        if ch.refresh_token.trim().is_empty() {
            continue;
        }
        if let Some((_, existing)) = groups
            .iter_mut()
            .find(|(k, v)| compatible_keys(k, key) && v.same_grant(ch))
        {
            if !ch.access_token.is_empty()
                && (existing.access_token.is_empty()
                    || ch.expiry_timestamp > existing.expiry_timestamp)
            {
                existing.copy_credentials(ch);
            }
        } else if matches!(scope, RefreshScope::Quota) || Some(key.as_str()) == target {
            groups.push((key.clone(), ch.clone()));
        }
    }
    tracing::debug!(target: "account_channels", "[channels] plan scope={scope:?} grants={} slots={}", groups.len(), 1 + token.channel_tokens.as_ref().map_or(0, |m| m.len()));
    for (i, (key, mut grant)) in groups.into_iter().enumerate() {
        let before = grant.clone();
        let skew = match scope {
            RefreshScope::Primary(secs) => secs,
            RefreshScope::Quota if i > 0 => 300,
            _ => TOKEN_REFRESH_SKEW_SECONDS,
        };
        if matches!(scope, RefreshScope::Forced)
            || grant.access_token.is_empty()
            || grant.expiry_timestamp <= now + skew
        {
            let preferred = if i == 0 {
                token.oauth_client_key.clone()
            } else {
                Some(key.clone())
            };
            let channel = match key.as_str() {
                BUILTIN_GCP_CLIENT_KEY => "gcp",
                BUILTIN_UNIFIED_CLIENT_KEY => "unified",
                BUILTIN_ENTERPRISE_CLIENT_KEY | BUILTIN_PERSONAL_CLIENT_KEY | "antigravity" => {
                    "legacy"
                }
                _ => "custom",
            };
            tracing::debug!(target: "account_channels", "[channels] refresh start slot={i} channel={channel}");
            let exchange_result = exchange(grant.refresh_token.clone(), preferred).await;
            if let Err(e) = &exchange_result {
                let reason = [
                    "invalid_grant",
                    "unauthorized_client",
                    "invalid_client",
                    "timed out",
                ]
                .into_iter()
                .find(|kind| e.contains(kind))
                .unwrap_or("other");
                tracing::debug!(target: "account_channels", "[channels] refresh failed slot={i} channel={channel} reason={reason}");
            }
            let response = match exchange_result {
                Ok(r) => r,
                Err(_) if i > 0 && matches!(scope, RefreshScope::Quota) => {
                    tracing::warn!("Optional OAuth channel refresh failed for {}", key);
                    continue;
                }
                Err(e)
                    if i == 0
                        && (e.contains("\"invalid_grant\"") || e.contains("invalid_grant"))
                        && token.has_independent_channel() =>
                {
                    return try_failover_after_primary_invalid_grant(
                        token,
                        &key,
                        &before,
                        e,
                        &mut exchange,
                    )
                    .await;
                }
                Err(e) => return Err(e),
            };
            if i == 0 {
                result.oauth_client_key =
                    normalize_refreshed_oauth_client_key(token, response.oauth_client_key);
            }
            tracing::debug!(target: "account_channels", "[channels] refresh ok slot={i} channel={channel} ttl={}", response.expires_in);
            grant.access_token = response.access_token;
            grant.expires_in = response.expires_in;
            grant.expiry_timestamp = chrono::Utc::now().timestamp() + response.expires_in;
            if let Some(rt) = response.refresh_token.filter(|s| !s.trim().is_empty()) {
                grant.refresh_token = rt;
            }
            if let Some(id) = response.id_token {
                grant.id_token = Some(id);
            }
            if !response.token_type.is_empty() {
                grant.token_type = response.token_type;
            }
        }
        if i == 0 {
            result.set_primary(&grant);
        }
        for (k, ch) in result.channel_tokens.iter_mut().flatten() {
            if compatible_keys(&key, k) && ch.same_grant(&before) {
                ch.copy_credentials(&grant);
            }
        }
    }
    Ok(result)
}

pub(crate) async fn refresh_for(
    token: &TokenData,
    id: Option<&str>,
    scope: RefreshScope,
) -> Result<TokenData, String> {
    refresh_channels(token, scope, |rt, key| async move {
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            refresh_access_token_with_client(&rt, id, key.as_deref()),
        )
        .await
        .map_err(|_| "OAuth refresh timed out".to_string())?
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_channel_registry_distinguishes_unified_from_gcp() {
        let unified = select_auth_client(Some(BUILTIN_UNIFIED_CLIENT_KEY)).unwrap();
        let gcp = select_auth_client(Some(BUILTIN_GCP_CLIENT_KEY)).unwrap();
        assert_eq!(unified.client_id, gcp.client_id);
        assert!(!is_gcp_enterprise_client(Some(&unified.key)));
        assert!(is_gcp_enterprise_client(Some(&gcp.key)));
        assert_eq!(
            get_candidate_clients(Some(&unified.key))[0].key,
            unified.key
        );
    }

    #[tokio::test]
    async fn dual_channel_single_grant_stays_single_and_forced_refresh_rotates() {
        let token = TokenData::new(
            "old".into(),
            "rt".into(),
            3600,
            None,
            Some("pid".into()),
            Some("sid".into()),
            false,
            None,
        );
        let fresh = refresh_channels(&token, RefreshScope::Forced, |_, _| {
            std::future::ready(Ok(TokenResponse {
                access_token: "fresh".into(),
                refresh_token: Some("new".into()),
                expires_in: 3600,
                token_type: "Bearer".into(),
                id_token: None,
                oauth_client_key: None,
            }))
        })
        .await
        .unwrap();
        assert_eq!(fresh.refresh_token, "new");
        assert_eq!(fresh.session_id, token.session_id);
        assert_eq!(fresh.project_id, token.project_id);
        assert!(serde_json::to_value(fresh)
            .unwrap()
            .get("channel_tokens")
            .is_none());
    }

    #[tokio::test]
    async fn dual_channel_quota_rotates_each_grant_once() {
        let legacy = TokenData::new("a".into(), "old".into(), 0, None, None, None, false, None)
            .with_oauth_client_key(Some(BUILTIN_ENTERPRISE_CLIENT_KEY.into()));
        let mut token = TokenData::new(
            "b".into(),
            "main".into(),
            0,
            None,
            None,
            None,
            false,
            Some("keep".into()),
        )
        .with_oauth_client_key(Some(BUILTIN_UNIFIED_CLIENT_KEY.into()));
        token.merge_authorization(&legacy);
        let mut calls = Vec::new();
        let fresh = refresh_channels(&token, RefreshScope::Quota, |rt, key| {
            calls.push((rt.clone(), key.clone()));
            std::future::ready(Ok(TokenResponse {
                access_token: format!("new-{rt}"),
                refresh_token: Some(format!("rotated-{rt}")),
                token_type: "Bearer".into(),
                expires_in: 3600,
                id_token: None,
                oauth_client_key: key,
            }))
        })
        .await
        .unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].1.as_deref(), Some(BUILTIN_UNIFIED_CLIENT_KEY));
        assert_eq!(calls[1].1.as_deref(), Some(BUILTIN_ENTERPRISE_CLIENT_KEY));
        assert_eq!(fresh.id_token.as_deref(), Some("keep"));
        let map = fresh.channel_tokens.as_ref().unwrap();
        assert_eq!(map[BUILTIN_UNIFIED_CLIENT_KEY], fresh.snapshot());
        assert_eq!(
            map[BUILTIN_ENTERPRISE_CLIENT_KEY].refresh_token,
            "rotated-old"
        );
        assert!(!fresh.is_gcp_tos);
        let mut expired = fresh.clone();
        expired
            .channel_tokens
            .as_mut()
            .unwrap()
            .get_mut(BUILTIN_ENTERPRISE_CLIENT_KEY)
            .unwrap()
            .expiry_timestamp = 0;
        let preserved = refresh_channels(&expired, RefreshScope::Quota, |_, _| {
            std::future::ready(Err("invalid_grant".into()))
        })
        .await
        .unwrap();
        assert_eq!(preserved, expired);
    }

    #[tokio::test]
    async fn dual_channel_primary_invalid_grant_fails_over_to_live_compatible_sibling() {
        let legacy = TokenData::new(
            "old-access".into(),
            "rt-legacy".into(),
            0,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(BUILTIN_ENTERPRISE_CLIENT_KEY.into()));
        let mut token = TokenData::new(
            "unified-access".into(),
            "rt-unified".into(),
            0,
            None,
            Some("proj-1".into()),
            Some("sess-1".into()),
            false,
            None,
        )
        .with_oauth_client_key(Some(BUILTIN_UNIFIED_CLIENT_KEY.into()));
        token.merge_authorization(&legacy);

        let mut calls = Vec::new();
        let promoted = refresh_channels(&token, RefreshScope::Quota, |rt, key| {
            calls.push((rt.clone(), key.clone()));
            if rt == "rt-unified" {
                std::future::ready(Err(
                    "invalid_grant: Token has been expired or revoked".into()
                ))
            } else {
                std::future::ready(Ok(TokenResponse {
                    access_token: "fresh-legacy-access".into(),
                    refresh_token: Some("rt-legacy-rotated".into()),
                    expires_in: 3600,
                    token_type: "Bearer".into(),
                    id_token: None,
                    oauth_client_key: key,
                }))
            }
        })
        .await
        .expect("live compatible sibling should be promoted on primary invalid_grant");

        assert_eq!(calls.len(), 2);
        assert_eq!(promoted.key(), BUILTIN_ENTERPRISE_CLIENT_KEY);
        assert_eq!(promoted.access_token, "fresh-legacy-access");
        assert_eq!(promoted.refresh_token, "rt-legacy-rotated");
        assert_eq!(promoted.project_id.as_deref(), Some("proj-1"));
        assert_eq!(promoted.session_id.as_deref(), Some("sess-1"));
        assert!(!promoted.has_independent_channel());
        let map = promoted
            .channel_tokens
            .as_ref()
            .expect("channel_tokens stays Some so commit_refresh removes dead primary slot");
        assert!(!map.contains_key(BUILTIN_UNIFIED_CLIENT_KEY));
        assert_eq!(
            map[BUILTIN_ENTERPRISE_CLIENT_KEY].refresh_token,
            "rt-legacy-rotated"
        );
    }

    #[tokio::test]
    async fn dual_channel_all_channels_invalid_grant_marks_terminal_error() {
        let legacy = TokenData::new(
            "old-access".into(),
            "rt-legacy".into(),
            0,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(BUILTIN_ENTERPRISE_CLIENT_KEY.into()));
        let mut token = TokenData::new(
            "unified-access".into(),
            "rt-unified".into(),
            0,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(BUILTIN_UNIFIED_CLIENT_KEY.into()));
        token.merge_authorization(&legacy);

        let err = refresh_channels(&token, RefreshScope::Primary(900), |_, _| {
            std::future::ready(Err(
                "invalid_grant: Token has been expired or revoked".into()
            ))
        })
        .await
        .expect_err("all dead channels must fail");

        assert!(err.contains(ALL_OAUTH_CHANNELS_INVALID_GRANT_MARKER));
        assert!(is_terminal_invalid_grant_for_token(&token, &err));
    }

    #[tokio::test]
    async fn dual_channel_primary_invalid_grant_with_transient_sibling_error_is_non_terminal() {
        let legacy = TokenData::new(
            "old-access".into(),
            "rt-legacy".into(),
            0,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(BUILTIN_ENTERPRISE_CLIENT_KEY.into()));
        let mut token = TokenData::new(
            "unified-access".into(),
            "rt-unified".into(),
            0,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(BUILTIN_UNIFIED_CLIENT_KEY.into()));
        token.merge_authorization(&legacy);

        let err = refresh_channels(&token, RefreshScope::Primary(900), |rt, _| {
            if rt == "rt-unified" {
                std::future::ready(Err("invalid_grant".into()))
            } else {
                std::future::ready(Err("OAuth refresh timed out".into()))
            }
        })
        .await
        .expect_err("transient sibling error must not silently succeed");

        assert!(!err.contains(ALL_OAUTH_CHANNELS_INVALID_GRANT_MARKER));
        assert!(!is_terminal_invalid_grant_for_token(&token, &err));
    }

    #[tokio::test]
    async fn dual_channel_never_promotes_cross_track_gcp_sibling_onto_consumer_account() {
        let gcp = TokenData::new(
            "gcp-access".into(),
            "rt-gcp".into(),
            0,
            None,
            None,
            None,
            true,
            None,
        )
        .with_oauth_client_key(Some(BUILTIN_GCP_CLIENT_KEY.into()));
        let mut token = TokenData::new(
            "unified-access".into(),
            "rt-unified".into(),
            0,
            None,
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(BUILTIN_UNIFIED_CLIENT_KEY.into()));
        token.merge_authorization(&gcp);

        let mut called_rts = Vec::new();
        let err = refresh_channels(&token, RefreshScope::Primary(900), |rt, _| {
            called_rts.push(rt);
            std::future::ready(Err("invalid_grant".into()))
        })
        .await
        .expect_err("must not promote GCP-TOS sibling onto consumer primary");

        assert_eq!(called_rts, vec!["rt-unified".to_string()]);
        assert!(!err.contains(ALL_OAUTH_CHANNELS_INVALID_GRANT_MARKER));
        assert!(!is_terminal_invalid_grant_for_token(&token, &err));
    }

    #[test]
    fn test_get_auth_url_contains_state() {
        let redirect_uri = "http://localhost:8080/callback";
        let state = "test-state-123456";
        let url = get_auth_url(redirect_uri, state);

        assert!(url.contains("state=test-state-123456"));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A8080%2Fcallback"));
        assert!(url.contains("response_type=code"));
    }

    #[test]
    fn test_get_auth_url_requests_aicode_scope_for_personal_client() {
        let (auth_url, _) = get_auth_url_with_client(
            "http://localhost:8080/callback",
            "test-state",
            Some(BUILTIN_ENTERPRISE_CLIENT_KEY),
        )
        .expect("OAuth authorization URL should be generated");

        let scopes = parse_auth_scopes(&auth_url);
        assert!(
            scopes
                .iter()
                .any(|scope| scope == "https://www.googleapis.com/auth/aicode"),
            "Personal client must request the aicode scope"
        );
    }

    #[test]
    fn test_884_clients_request_only_flexible_api_scope() {
        for client_key in [BUILTIN_GCP_CLIENT_KEY, BUILTIN_UNIFIED_CLIENT_KEY] {
            let (auth_url, _) = get_auth_url_with_client(
                "http://localhost:8080/callback",
                "test-state",
                Some(client_key),
            )
            .expect("OAuth authorization URL should be generated");

            let parsed_url = url::Url::parse(&auth_url).expect("OAuth URL should be valid");
            let scopes = parse_auth_scopes(&auth_url);
            assert_eq!(
                scopes,
                vec![FLEXIBLE_API_SCOPE.to_string()],
                "OAuth client {client_key} must request only the flexible-api scope"
            );
            assert!(
                !parsed_url
                    .query_pairs()
                    .any(|(name, _)| name == "include_granted_scopes"),
                "OAuth client {client_key} should match native Unified flow without include_granted_scopes"
            );
        }
    }

    fn parse_auth_scopes(auth_url: &str) -> Vec<String> {
        url::Url::parse(auth_url)
            .expect("OAuth URL should be valid")
            .query_pairs()
            .find(|(name, _)| name == "scope")
            .map(|(_, value)| value.split_whitespace().map(str::to_owned).collect())
            .expect("OAuth authorization URL should include scopes")
    }

    #[test]
    fn test_is_builtin_oauth_client_default() {
        assert!(is_builtin_oauth_client(None));
        assert!(is_builtin_oauth_client(Some("antigravity_enterprise")));
        assert!(is_builtin_oauth_client(Some("unknown_non_existent_key")));
    }

    #[test]
    fn test_is_transient_exchange_error() {
        // 网络/传输/超时未收到 HTTP 响应（None）属于瞬态错误，授权码未到达 Google 未被消耗，应当重试
        assert!(is_transient_exchange_error(None));

        // 5xx 服务端异常与 429 限流属于临时故障，应当重试
        assert!(is_transient_exchange_error(Some(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR
        )));
        assert!(is_transient_exchange_error(Some(
            reqwest::StatusCode::BAD_GATEWAY
        )));
        assert!(is_transient_exchange_error(Some(
            reqwest::StatusCode::SERVICE_UNAVAILABLE
        )));
        assert!(is_transient_exchange_error(Some(
            reqwest::StatusCode::GATEWAY_TIMEOUT
        )));
        assert!(is_transient_exchange_error(Some(
            reqwest::StatusCode::TOO_MANY_REQUESTS
        )));

        // 4xx 业务错误（已到达 Google 且授权码已消耗/或 client 不匹配）绝不可当作瞬态重试
        assert!(!is_transient_exchange_error(Some(
            reqwest::StatusCode::BAD_REQUEST
        )));
        assert!(!is_transient_exchange_error(Some(
            reqwest::StatusCode::UNAUTHORIZED
        )));
        assert!(!is_transient_exchange_error(Some(
            reqwest::StatusCode::FORBIDDEN
        )));
        assert!(!is_transient_exchange_error(Some(
            reqwest::StatusCode::NOT_FOUND
        )));
    }
}
