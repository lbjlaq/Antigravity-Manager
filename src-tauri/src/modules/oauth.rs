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
pub const BUILTIN_GCP_CLIENT_KEY: &str = "antigravity_gcp";

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
const TOKENINFO_URL: &str = "https://oauth2.googleapis.com/tokeninfo";
/// tokeninfo only fills in optional metadata. The bound is set on the request, so it
/// holds whichever client (proxy pool or default) sends it.
const TOKENINFO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const TOKEN_REFRESH_SKEW_SECONDS: i64 = 900;

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";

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
    /// Space-separated scopes granted to this token, as Google reports them.
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(skip)]
    pub oauth_client_key: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenInfoResponse {
    #[serde(default)]
    scope: Option<String>,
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
        if seen.insert(client.key.clone()) {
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

/// Generate OAuth authorization URL with optional client selection.
/// Returns (auth_url, resolved_client_key).
pub fn get_auth_url_with_client(
    redirect_uri: &str,
    state: &str,
    client_key: Option<&str>,
) -> Result<(String, String), String> {
    let client = select_auth_client(client_key)?;

    let scopes = vec![
        "openid",
        "https://www.googleapis.com/auth/cloud-platform",
        "https://www.googleapis.com/auth/userinfo.email",
        "https://www.googleapis.com/auth/userinfo.profile",
        "https://www.googleapis.com/auth/cclog",
        "https://www.googleapis.com/auth/experimentsandconfigs",
        // Required by recent official AGY CLI releases (e.g. v1.5.x).
        "https://www.googleapis.com/auth/aicode",
    ]
    .join(" ");

    let params = vec![
        ("client_id", client.client_id.as_str()),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", &scopes),
        ("access_type", "offline"),
        ("prompt", "consent"),
        ("include_granted_scopes", "true"),
        ("state", state),
    ];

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
    code_verifier: Option<&str>,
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
        (crate::utils::http::get_long_standard_client(), false, None)
    };

    let mut params = vec![
        ("client_id", client_cfg.client_id.as_str()),
        ("client_secret", client_cfg.client_secret.as_str()),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
    ];
    if let Some(verifier) = code_verifier {
        params.push(("code_verifier", verifier));
    }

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
                "Token exchange successful via [{}], refresh_token: {}",
                client_cfg.key,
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

/// A targeted grant is bound to its original client and PKCE verifier.
pub(super) async fn exchange_reauth_code(
    code: &str,
    redirect_uri: &str,
    client_key: &str,
    proxy_options: &AddAccountProxyOptions,
    verifier: &str,
) -> Result<TokenResponse, String> {
    let client = select_auth_client(Some(client_key))?;
    exchange_code_once(
        code,
        redirect_uri,
        &client,
        Some(proxy_options),
        Some(verifier),
    )
    .await
    .map_err(|_| "exchange".to_string())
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
        match exchange_code_once(code, redirect_uri, client_cfg, proxy_options, None).await {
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
        (crate::utils::http::get_long_standard_client(), false, None)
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
    let candidates = get_candidate_clients(preferred_client_key);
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
/// If client mismatch occurs, it retries with other configured clients.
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
        (crate::utils::http::get_client(), false, None)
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

/// Ask Google which scopes an access token carries (used once for tokens saved
/// before `granted_scope` was recorded).
pub async fn fetch_token_scope(
    access_token: &str,
    account_id: Option<&str>,
) -> Result<Option<String>, String> {
    let client = if let Some(pool) = crate::proxy::proxy_pool::get_global_proxy_pool() {
        pool.try_get_effective_client(account_id, 15).await?
    } else {
        crate::utils::http::get_client()
    };
    request_token_scope(&client, TOKENINFO_URL, access_token, TOKENINFO_TIMEOUT).await
}

/// One tokeninfo request. A timeout or any other failure is returned as an error;
/// callers then leave the scope unknown, so the account is not flagged.
pub(crate) async fn request_token_scope(
    client: &rquest::Client,
    url: &str,
    access_token: &str,
    timeout: std::time::Duration,
) -> Result<Option<String>, String> {
    let response = client
        .post(url)
        .timeout(timeout)
        .form(&[("access_token", access_token)])
        .send()
        .await
        .map_err(|e| format!("Token info request failed: {}", e))?;

    if response.status().is_success() {
        response
            .json::<TokenInfoResponse>()
            .await
            .map(|info| info.scope)
            .map_err(|e| format!("Token info parsing failed: {}", e))
    } else {
        let error_text = response.text().await.unwrap_or_default();
        Err(format!("Failed to get token info: {}", error_text))
    }
}

/// Get user info
pub async fn get_user_info(
    access_token: &str,
    account_id: Option<&str>,
) -> Result<UserInfo, String> {
    get_user_info_with_options(access_token, account_id, None).await
}

/// Check and refresh Token if needed
/// Returns the latest access_token
pub async fn ensure_fresh_token(
    current_token: &crate::models::TokenData,
    account_id: Option<&str>,
) -> Result<crate::models::TokenData, String> {
    let now = chrono::Local::now().timestamp();

    // Keep enough validity to avoid immediate post-switch refresh failure.
    if current_token.expiry_timestamp > now + TOKEN_REFRESH_SKEW_SECONDS {
        return Ok(current_token.clone());
    }

    // Need to refresh
    crate::modules::logger::log_info(&format!(
        "Token expiring soon for account {:?}, refreshing...",
        account_id
    ));
    let response = refresh_access_token_with_client(
        &current_token.refresh_token,
        account_id,
        current_token.oauth_client_key.as_deref(),
    )
    .await?;

    let oauth_client_key =
        normalize_refreshed_oauth_client_key(current_token, response.oauth_client_key.clone());

    // Construct new TokenData
    Ok(crate::models::TokenData::new(
        response.access_token,
        current_token.refresh_token.clone(), // refresh_token may not be returned on refresh
        response.expires_in,
        current_token.email.clone(),
        current_token.project_id.clone(), // Keep original project_id
        None,                             // session_id will be generated in token_manager
        current_token.is_gcp_tos,
        response.id_token.or(current_token.id_token.clone()), // Use new id_token or keep old one
    )
    .with_oauth_client_key(oauth_client_key)
    .with_granted_scope(
        response
            .scope
            .or_else(|| current_token.granted_scope.clone()),
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Minimal local tokeninfo endpoint: answers with `body`, or never answers when `None`.
    pub(crate) async fn local_tokeninfo(body: Option<&'static str>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = socket.read(&mut buf).await;
            match body {
                Some(body) => {
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                }
                None => tokio::time::sleep(std::time::Duration::from_secs(30)).await,
            }
        });
        format!("http://{addr}/tokeninfo")
    }

    pub(crate) fn local_client() -> rquest::Client {
        rquest::Client::builder().no_proxy().build().unwrap()
    }

    #[tokio::test]
    async fn tokeninfo_timeout_is_an_error_and_returns_promptly() {
        let url = local_tokeninfo(None).await;
        let started = std::time::Instant::now();
        let result = request_token_scope(
            &local_client(),
            &url,
            "access",
            std::time::Duration::from_millis(300),
        )
        .await;
        assert!(
            result.is_err(),
            "a hanging tokeninfo must not yield a scope"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[tokio::test]
    async fn tokeninfo_reads_scope() {
        let url = local_tokeninfo(Some(
            r#"{"scope":"openid https://www.googleapis.com/auth/aicode"}"#,
        ))
        .await;
        let scope = request_token_scope(
            &local_client(),
            &url,
            "access",
            std::time::Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(
            scope.as_deref(),
            Some("openid https://www.googleapis.com/auth/aicode")
        );
    }

    #[test]
    fn tokeninfo_timeout_is_bounded() {
        assert!(TOKENINFO_TIMEOUT <= std::time::Duration::from_secs(15));
    }

    #[test]
    fn test_token_response_reads_scope() {
        let json = r#"{"access_token":"a","expires_in":3599,"token_type":"Bearer","scope":"openid https://www.googleapis.com/auth/aicode"}"#;
        let res: TokenResponse = serde_json::from_str(json).unwrap();
        assert_eq!(
            res.scope.as_deref(),
            Some("openid https://www.googleapis.com/auth/aicode")
        );

        let without = r#"{"access_token":"a","expires_in":3599}"#;
        let res: TokenResponse = serde_json::from_str(without).unwrap();
        assert_eq!(res.scope, None);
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
    fn test_get_auth_url_requests_aicode_scope() {
        for client_key in [BUILTIN_ENTERPRISE_CLIENT_KEY, BUILTIN_GCP_CLIENT_KEY] {
            let (auth_url, _) = get_auth_url_with_client(
                "http://localhost:8080/callback",
                "test-state",
                Some(client_key),
            )
            .expect("OAuth authorization URL should be generated");

            let parsed_url = url::Url::parse(&auth_url).expect("OAuth URL should be valid");
            let scopes = parsed_url
                .query_pairs()
                .find(|(name, _)| name == "scope")
                .map(|(_, value)| value.into_owned())
                .expect("OAuth authorization URL should include scopes");

            assert!(
                scopes
                    .split_whitespace()
                    .any(|scope| scope == "https://www.googleapis.com/auth/aicode"),
                "OAuth client {client_key} must request the aicode scope"
            );
        }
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
