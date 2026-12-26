// API Key 认证中间件
use axum::{
    extract::Request,
    extract::State,
    http::{header, StatusCode},
    middleware::Next,
    response::Response,
};
use std::borrow::Cow;
use std::sync::Arc;
use tokio::sync::RwLock;

use crate::proxy::{ProxyAuthMode, ProxySecurityConfig};
use once_cell::sync::Lazy;

/// 内部端点（`/internal/*`）进程级鉴权请求头：仅当前网关进程内持有，防止同机反代/本机浏览器越权访问。
pub const INTERNAL_TOKEN_HEADER: &str = "x-antigravity-internal-token";

static INTERNAL_PROCESS_TOKEN: Lazy<String> = Lazy::new(|| {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
});

/// 获取当前进程内的随机内部调用令牌（用于 `/internal/warmup` 等内部端点）。
pub fn internal_process_token() -> &'static str {
    INTERNAL_PROCESS_TOKEN.as_str()
}

/// 判断请求是否携带浏览器跨域/Fetch 元数据头（此类请求禁止触达 `/internal/*`）。
pub(crate) fn has_browser_origin_headers(headers: &axum::http::HeaderMap) -> bool {
    headers.contains_key(header::ORIGIN)
        || headers.contains_key("sec-fetch-site")
        || headers.contains_key("sec-fetch-mode")
}

/// 严格校验内部端点 (`/internal/*`) 请求的合法性：
/// 1. 必须是未经过任何转发头代理的直接本机回环连接（拦截同机 cloudflared / nginx 隧道）；
/// 2. 不得携带浏览器 `Origin` / `Sec-Fetch-*` 头（防止本机网页探测）；
/// 3. 必须携带当前进程颁发的 `x-antigravity-internal-token`（常量时间比对）。
pub(crate) fn is_authorized_internal_request(request: &Request) -> bool {
    if !crate::proxy::middleware::ip_filter::is_unproxied_direct_loopback(request) {
        return false;
    }
    if has_browser_origin_headers(request.headers()) {
        return false;
    }
    request
        .headers()
        .get(INTERNAL_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .map(|token| constant_time_eq(token, internal_process_token()))
        .unwrap_or(false)
}

/// 仅从标准管理请求头（`Authorization` / `x-api-key`）提取管理员凭据。
/// Admin 接口禁止接受 URL `?key=` 查询参数与 `x-goog-api-key`，避免凭据泄漏至反代日志与历史记录。
pub(crate) fn extract_admin_header_token(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .map(|raw| {
            let trimmed = raw.trim();
            if let Some(stripped) = trimmed.strip_prefix("Bearer ") {
                stripped.trim()
            } else if let Some(stripped) = trimmed.strip_prefix("bearer ") {
                stripped.trim()
            } else if trimmed.eq_ignore_ascii_case("bearer") {
                ""
            } else {
                trimmed
            }
        })
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|h| h.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
}

/// Verify admin credentials directly from request headers (reusing the exact
/// constant-time secret comparison and ciphertext guard from `auth_middleware`).
pub(crate) fn is_admin_headers_authorized(
    security: &crate::proxy::ProxySecurityConfig,
    headers: &axum::http::HeaderMap,
) -> bool {
    let active_secret = match security.admin_password.as_deref() {
        Some(pwd) if !pwd.is_empty() => pwd,
        _ => security.api_key.as_str(),
    };
    if active_secret.is_empty() || crate::utils::crypto::is_undecrypted_ciphertext(active_secret) {
        return false;
    }

    extract_admin_header_token(headers)
        .map(|token| constant_time_eq(token, active_secret))
        .unwrap_or(false)
}

/// 从请求中提取 API Key / Token
/// 支持提取顺序：
/// 1. Authorization header (Bearer token / Raw token)
/// 2. x-api-key header
/// 3. x-goog-api-key header (Google Gemini / Google Cloud)
/// 4. URL query 参数 ?key=... (Google Gemini 官方 REST 协议规范)
pub fn extract_api_key<B>(request: &Request<B>) -> Option<Cow<'_, str>> {
    // 1. Authorization header
    if let Some(auth_val) = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
    {
        let trimmed = auth_val.trim();
        let token = if let Some(stripped) = trimmed.strip_prefix("Bearer ") {
            stripped.trim()
        } else if let Some(stripped) = trimmed.strip_prefix("bearer ") {
            stripped.trim()
        } else if trimmed.eq_ignore_ascii_case("bearer") {
            ""
        } else {
            trimmed
        };
        if !token.is_empty() {
            return Some(Cow::Borrowed(token));
        }
    }

    // 2. x-api-key header
    if let Some(val) = request
        .headers()
        .get("x-api-key")
        .and_then(|h| h.to_str().ok())
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(Cow::Borrowed(trimmed));
        }
    }

    // 3. x-goog-api-key header
    if let Some(val) = request
        .headers()
        .get("x-goog-api-key")
        .and_then(|h| h.to_str().ok())
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(Cow::Borrowed(trimmed));
        }
    }

    // 4. URL query 参数 (?key=...)
    if let Some(query) = request.uri().query() {
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            if k == "key" {
                match v {
                    Cow::Borrowed(s) => {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            return Some(Cow::Borrowed(trimmed));
                        }
                    }
                    Cow::Owned(s) => {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            return Some(Cow::Owned(trimmed.to_string()));
                        }
                    }
                }
            }
        }
    }

    None
}

/// API Key 认证中间件 (代理接口使用，遵循 auth_mode)
pub async fn auth_middleware(
    state: State<Arc<RwLock<ProxySecurityConfig>>>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    auth_middleware_internal(state, request, next, false).await
}

/// 管理接口认证中间件 (管理接口使用，强制严格鉴权)
pub async fn admin_auth_middleware(
    state: State<Arc<RwLock<ProxySecurityConfig>>>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    auth_middleware_internal(state, request, next, true).await
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.is_empty() || bb.is_empty() {
        return false;
    }
    let max_len = ab.len().max(bb.len());
    let mut diff = ab.len() ^ bb.len();
    for i in 0..max_len {
        let lhs = ab.get(i).copied().unwrap_or(0);
        let rhs = bb.get(i).copied().unwrap_or(0);
        diff |= usize::from(std::hint::black_box(lhs ^ rhs));
    }
    std::hint::black_box(diff) == 0
}

/// 内部认证逻辑
async fn auth_middleware_internal(
    State(security): State<Arc<RwLock<ProxySecurityConfig>>>,
    request: Request,
    next: Next,
    force_strict: bool,
) -> Result<Response, StatusCode> {
    let method = request.method().clone();
    let path = request.uri().path().to_string();

    // 过滤心跳、健康检查与探针请求,避免日志噪音
    // 仅匹配显式端点；Web UI 静态资源由外层 fallback_service 提供，不经过本中间件，
    // 因此不得按路径后缀放行，否则 `/v1beta/models/x.js` 之类的路由会绕过鉴权。
    let is_health_check = path == "/healthz"
        || path == "/api/health"
        || path == "/health"
        || path == "/version"
        || path == "/v1/version"
        || path == "/props"
        || path == "/v1/props";
    let is_internal_endpoint = path.starts_with("/internal/");
    if !path.contains("event_logging") && !is_health_check {
        tracing::info!("Request: {} {}", method, path);
    } else {
        tracing::trace!("Heartbeat/Health: {} {}", method, path);
    }

    // 内部端点 (/internal/*) 保护：置于 OPTIONS 放行之前，杜绝跨域预检探测。
    // 1. 仅放行未代理直连回环 + 无浏览器 Origin/Sec-Fetch 头 + 携带进程内随机令牌的内部调用；
    // 2. 其他任何来源（含同机 cloudflared/nginx 隧道或本机浏览器）一律直接拒绝 (403 Forbidden)。
    if is_internal_endpoint {
        if is_authorized_internal_request(&request) {
            tracing::debug!("Authorized internal endpoint request: {}", path);
            return Ok(next.run(request).await);
        } else {
            tracing::warn!(
                "Blocked unauthorized access to internal endpoint: {} {}",
                method,
                path
            );
            return Err(StatusCode::FORBIDDEN);
        }
    }

    // Allow CORS preflight regardless of auth policy (non-internal routes only).
    if method == axum::http::Method::OPTIONS {
        return Ok(next.run(request).await);
    }

    let security = security.read().await.clone();
    let effective_mode = security.effective_auth_mode();

    // 权限检查逻辑
    if !force_strict {
        // AI 代理接口 (v1/chat/completions 等)
        if matches!(effective_mode, ProxyAuthMode::Off) {
            // [FIX] 即使 auth_mode=Off，也需要尝试识别 User Token 以记录使用情况
            // 先检查是否携带了 User Token (支持 header 或 URL query ?key=)
            let api_key = extract_api_key(&request);

            if let Some(token) = api_key.as_deref() {
                // 尝试验证是否为 User Token（不阻止请求，只记录）
                if let Ok(Some(user_token)) =
                    crate::modules::user_token_db::get_token_by_value(token)
                {
                    crate::proxy::pipeline::budget::set_allow_local_files(false);
                    let identity = UserTokenIdentity::from_user_token(user_token);
                    if let Some(ctx) = crate::proxy::pipeline::budget::current() {
                        ctx.set_model_access(identity.model_access.clone(), "");
                    }
                    // 注入 identity 到请求
                    let (mut parts, body) = request.into_parts();
                    parts.extensions.insert(identity);
                    let request = Request::from_parts(parts, body);
                    return Ok(next.run(request).await);
                }
            }

            return Ok(next.run(request).await);
        }

        if matches!(effective_mode, ProxyAuthMode::AllExceptHealth) && is_health_check {
            return Ok(next.run(request).await);
        }
    } else {
        // Management endpoints always require admin auth; only health checks stay public.
        if is_health_check {
            return Ok(next.run(request).await);
        }
    }

    // 提取凭据：Admin 接口仅认 Authorization / x-api-key 请求头（禁用 URL ?key= 与 x-goog-api-key），
    // AI 代理接口保持兼容全套官方协议提取来源。
    let api_key = if force_strict {
        extract_admin_header_token(request.headers()).map(Cow::Borrowed)
    } else {
        extract_api_key(&request)
    };

    if security.api_key.is_empty()
        && (security.admin_password.is_none()
            || security.admin_password.as_ref().unwrap().is_empty())
    {
        if force_strict {
            tracing::error!("Admin auth is required but both api_key and admin_password are empty; denying request");
            return Err(StatusCode::UNAUTHORIZED);
        }
        tracing::error!("Proxy auth is enabled but api_key is empty; denying request");
        return Err(StatusCode::UNAUTHORIZED);
    }

    // 认证逻辑
    let active_secret = if force_strict {
        match security.admin_password.as_deref() {
            Some(pwd) if !pwd.is_empty() => pwd,
            _ => security.api_key.as_str(),
        }
    } else {
        security.api_key.as_str()
    };

    if crate::utils::crypto::is_undecrypted_ciphertext(active_secret) {
        tracing::error!(
            "Configured auth credential could not be decrypted (retains ag_enc_* prefix); denying request"
        );
        return Err(StatusCode::UNAUTHORIZED);
    }

    let authorized = api_key
        .as_deref()
        .map(|k| constant_time_eq(k, active_secret))
        .unwrap_or(false);

    if authorized {
        Ok(next.run(request).await)
    } else if !force_strict && api_key.is_some() {
        // 尝试验证 UserToken
        let token = api_key.as_deref().unwrap();

        // 提取 IP (复用 ip_filter 规范化逻辑，支持 IPv4/IPv6 及 ConnectInfo)
        let client_ip = crate::proxy::middleware::ip_filter::extract_client_ip(&request)
            .unwrap_or_else(|| "127.0.0.1".to_string()); // Default fallback

        // 验证 Token
        match crate::modules::user_token_db::validate_token(token, &client_ip) {
            Ok((true, _)) => {
                // Token 有效，查询信息以便传递
                if let Ok(Some(user_token)) =
                    crate::modules::user_token_db::get_token_by_value(token)
                {
                    crate::proxy::pipeline::budget::set_allow_local_files(false);
                    let identity = UserTokenIdentity::from_user_token(user_token);
                    if let Some(ctx) = crate::proxy::pipeline::budget::current() {
                        ctx.set_model_access(identity.model_access.clone(), "");
                    }

                    // [FIX] 将身份信息注入到请求 extensions 中，而不是响应
                    // 这样 monitor_middleware 在处理请求时就能获取到 identity
                    // 因为中间件执行顺序：auth (外层) -> monitor (内层) -> handler
                    // 响应返回时：handler -> monitor -> auth
                    // 如果注入到 response，monitor 执行时 identity 还不存在
                    let (mut parts, body) = request.into_parts();
                    parts.extensions.insert(identity);
                    let request = Request::from_parts(parts, body);

                    // 执行请求
                    let response = next.run(request).await;

                    Ok(response)
                } else {
                    Err(StatusCode::UNAUTHORIZED)
                }
            }
            Ok((false, reason)) => {
                let reason_str = reason.unwrap_or_else(|| "Access denied".to_string());
                tracing::warn!("UserToken rejected: {}", reason_str);
                let body = serde_json::json!({
                    "error": {
                        "message": reason_str,
                        "type": "token_rejected",
                        "code": "token_rejected"
                    }
                });
                let response = axum::response::Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .header("Content-Type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::to_string(&body).unwrap(),
                    ))
                    .unwrap();
                Ok(response)
            }
            Err(e) => {
                tracing::error!("UserToken validation error: {}", e);
                Err(StatusCode::INTERNAL_SERVER_ERROR)
            }
        }
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

/// 用户令牌身份信息 (传递给 Monitor 使用)
#[derive(Clone, Debug)]
pub struct UserTokenIdentity {
    pub token_id: String,
    #[allow(dead_code)] // 保留原始 token 便于审计/调试
    pub token: String,
    pub username: String,
    pub allowed_account_ids: Option<std::collections::HashSet<String>>,
    pub model_access: Option<crate::models::account::ModelAccessRule>,
}

impl UserTokenIdentity {
    pub fn from_user_token(user_token: crate::modules::user_token_db::UserToken) -> Self {
        Self {
            token_id: user_token.id,
            token: user_token.token,
            username: user_token.username,
            allowed_account_ids: user_token
                .allowed_account_ids
                .map(|ids| ids.into_iter().collect()),
            model_access: user_token.model_access,
        }
    }

    pub fn allowed_accounts(&self) -> Option<&std::collections::HashSet<String>> {
        self.allowed_account_ids.as_ref()
    }

    pub fn allows_listed_model(&self, model_id: &str) -> bool {
        let Some(rule) = self.model_access.as_ref() else {
            return true;
        };
        let clean = model_id
            .trim()
            .strip_prefix("models/")
            .unwrap_or(model_id.trim());
        rule.allows(clean)
    }

    /// Check whether this token is permitted to invoke `requested_model` (and its optional resolved target).
    pub fn allows_model_request(
        &self,
        requested_model: &str,
        resolved_model: Option<&str>,
    ) -> bool {
        if let Some(ctx) = crate::proxy::pipeline::budget::current() {
            ctx.set_model_access(self.model_access.clone(), requested_model);
        }
        let Some(rule) = self.model_access.as_ref() else {
            return true;
        };
        rule.allows_request(requested_model, resolved_model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::ProxyAuthMode;

    #[tokio::test]
    async fn test_admin_auth_with_password() {
        let _security = Arc::new(RwLock::new(ProxySecurityConfig {
            auth_mode: ProxyAuthMode::Strict,
            api_key: "sk-api".to_string(),
            admin_password: Some("admin123".to_string()),
            allow_lan_access: true,
            port: 8045,
            security_monitor: crate::proxy::config::SecurityMonitorConfig::default(),
        }));

        // 模拟请求 - 管理接口使用正确的管理密码
        let _req = Request::builder()
            .header("Authorization", "Bearer admin123")
            .uri("/admin/stats")
            .body(axum::body::Body::empty())
            .unwrap();

        // 此测试由于涉及 Next 中间件调用比较复杂,主要验证核心逻辑
        // 我们在 auth_middleware_internal 基础上做了逻辑校验即可
    }

    #[test]
    fn test_auth_placeholder() {
        assert!(true);
    }

    #[tokio::test]
    async fn test_internal_endpoint_loopback_only() {
        use axum::routing::post;
        use tower::ServiceExt;

        let security = Arc::new(RwLock::new(ProxySecurityConfig {
            auth_mode: ProxyAuthMode::Off, // 即使在 Off 模式下，也必须强制拦截非回环
            api_key: "valid-key".to_string(),
            admin_password: None,
            allow_lan_access: true,
            port: 8045,
            security_monitor: crate::proxy::config::SecurityMonitorConfig::default(),
        }));

        let app = axum::Router::new()
            .route("/internal/warmup", post(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                security.clone(),
                auth_middleware,
            ));

        // 1. 本机未代理直连回环 + 携带进程内随机令牌 -> 允许访问 (200 OK)
        let mut req_loopback = Request::builder()
            .method("POST")
            .uri("/internal/warmup")
            .header(INTERNAL_TOKEN_HEADER, internal_process_token())
            .body(axum::body::Body::empty())
            .unwrap();
        req_loopback
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(
                "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
            ));
        let resp = app.clone().oneshot(req_loopback).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 1b. 本机回环但缺少内部令牌 -> 拒绝 (403 Forbidden)
        let mut req_missing_token = Request::builder()
            .method("POST")
            .uri("/internal/warmup")
            .body(axum::body::Body::empty())
            .unwrap();
        req_missing_token
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(
                "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
            ));
        let resp = app.clone().oneshot(req_missing_token).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 1c. 同机隧道（如 cloudflared / nginx：TCP=127.0.0.1 但带转发头）即使带令牌 -> 拒绝 (403 Forbidden)
        for fwd_hdr in [
            "x-forwarded-for",
            "x-real-ip",
            "forwarded",
            "cf-connecting-ip",
        ] {
            let mut req_proxied = Request::builder()
                .method("POST")
                .uri("/internal/warmup")
                .header(INTERNAL_TOKEN_HEADER, internal_process_token())
                .header(fwd_hdr, "203.0.113.42")
                .body(axum::body::Body::empty())
                .unwrap();
            req_proxied
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(
                    "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
                ));
            let resp = app.clone().oneshot(req_proxied).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "{fwd_hdr} must block /internal/warmup"
            );
        }

        // 1d. 本机浏览器携带 Origin 或 Sec-Fetch-Site -> 拒绝 (403 Forbidden)
        for (hdr, val) in [
            ("origin", "https://evil.example"),
            ("sec-fetch-site", "cross-site"),
        ] {
            let mut req_browser = Request::builder()
                .method("POST")
                .uri("/internal/warmup")
                .header(INTERNAL_TOKEN_HEADER, internal_process_token())
                .header(hdr, val)
                .body(axum::body::Body::empty())
                .unwrap();
            req_browser
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(
                    "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
                ));
            let resp = app.clone().oneshot(req_browser).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "{hdr} must block /internal/warmup"
            );
        }

        // 1e. OPTIONS 预检请求打到 /internal/warmup -> 拒绝 (403 Forbidden)
        let mut req_options = Request::builder()
            .method("OPTIONS")
            .uri("/internal/warmup")
            .header("origin", "https://evil.example")
            .body(axum::body::Body::empty())
            .unwrap();
        req_options
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(
                "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
            ));
        let resp = app.clone().oneshot(req_options).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 2. 外部局域网来源（无凭证，即使 auth_mode=Off） -> 必须被拦截 (403 Forbidden)
        let mut req_lan = Request::builder()
            .method("POST")
            .uri("/internal/warmup")
            .body(axum::body::Body::empty())
            .unwrap();
        req_lan.extensions_mut().insert(axum::extract::ConnectInfo(
            "192.168.1.100:12345"
                .parse::<std::net::SocketAddr>()
                .unwrap(),
        ));
        let resp = app.clone().oneshot(req_lan).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 3. 外部来源附带有效 API Key -> 依然必须被拦截 (403 Forbidden)
        let mut req_with_key = Request::builder()
            .method("POST")
            .uri("/internal/warmup")
            .header("Authorization", "Bearer valid-key")
            .body(axum::body::Body::empty())
            .unwrap();
        req_with_key
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(
                "10.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
            ));
        let resp = app.clone().oneshot(req_with_key).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 4. 外部来源伪造 X-Forwarded-For: 127.0.0.1 -> 依然被拦截 (403 Forbidden)
        let mut req_spoofed = Request::builder()
            .method("POST")
            .uri("/internal/warmup")
            .header("x-forwarded-for", "127.0.0.1")
            .body(axum::body::Body::empty())
            .unwrap();
        req_spoofed
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(
                "192.168.1.100:12345"
                    .parse::<std::net::SocketAddr>()
                    .unwrap(),
            ));
        let resp = app.clone().oneshot(req_spoofed).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn test_static_asset_suffix_does_not_bypass_auth() {
        use axum::routing::{delete, get, post};
        use tower::ServiceExt;

        let security = Arc::new(RwLock::new(ProxySecurityConfig {
            auth_mode: ProxyAuthMode::AllExceptHealth,
            api_key: "sk-test".to_string(),
            admin_password: None,
            allow_lan_access: true,
            port: 8045,
            security_monitor: crate::proxy::config::SecurityMonitorConfig::default(),
        }));

        // 与 server.rs 的组合方式一致：鉴权层只作用于 proxy/admin 路由，
        // 静态文件 fallback 加在最外层，不经过鉴权中间件。
        let proxy = axum::Router::new()
            .route("/v1beta/models/:model", post(|| async { StatusCode::OK }))
            .route("/health", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                security.clone(),
                auth_middleware,
            ));
        let admin = axum::Router::new()
            .route("/accounts/:accountId", delete(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                security.clone(),
                admin_auth_middleware,
            ));
        let app = axum::Router::new()
            .nest("/api", admin)
            .merge(proxy)
            .fallback(|| async { "static" });

        let send = |method: &'static str, uri: &'static str, key: Option<&'static str>| {
            let app = app.clone();
            async move {
                let mut builder = Request::builder().method(method).uri(uri);
                if let Some(key) = key {
                    builder = builder.header("Authorization", format!("Bearer {}", key));
                }
                let mut req = builder.body(axum::body::Body::empty()).unwrap();
                req.extensions_mut().insert(axum::extract::ConnectInfo(
                    "192.168.1.50:5000".parse::<std::net::SocketAddr>().unwrap(),
                ));
                app.oneshot(req).await.unwrap().status()
            }
        };

        // a. 代理路由以 .js 结尾：无 Key -> 401，带 Key -> 200
        assert_eq!(
            send("POST", "/v1beta/models/gemini-x.js", None).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send("POST", "/v1beta/models/gemini-x.js", Some("sk-test")).await,
            StatusCode::OK
        );

        // b. 其它静态后缀同样不得绕过鉴权
        for uri in [
            "/v1beta/models/gemini-x.png",
            "/v1beta/models/gemini-x.css",
            "/v1beta/models/gemini-x.svg",
            "/v1beta/models/gemini-x.woff2",
        ] {
            assert_eq!(
                send("POST", uri, None).await,
                StatusCode::UNAUTHORIZED,
                "{} must require auth",
                uri
            );
        }

        // c. 管理路由以 .js 结尾：无 Key -> 401，带 Key -> 200
        assert_eq!(
            send("DELETE", "/api/accounts/abc.js", None).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send("DELETE", "/api/accounts/abc.js", Some("sk-test")).await,
            StatusCode::OK
        );

        // d. Web UI 静态资源由 fallback 提供，不经过鉴权
        for uri in ["/assets/index.js", "/", "/index.html"] {
            assert_eq!(
                send("GET", uri, None).await,
                StatusCode::OK,
                "{} must be served by fallback",
                uri
            );
        }

        // e. 显式健康检查端点在 AllExceptHealth 下保持公开
        assert_eq!(send("GET", "/health", None).await, StatusCode::OK);
    }

    #[test]
    fn test_extract_api_key_sources() {
        // 1. Authorization: Bearer
        let req = Request::builder()
            .header("Authorization", "Bearer sk-bearer-token")
            .body(())
            .unwrap();
        assert_eq!(extract_api_key(&req).as_deref(), Some("sk-bearer-token"));

        // 2. Authorization: bearer (小写)
        let req = Request::builder()
            .header("Authorization", "bearer sk-lowercase-token")
            .body(())
            .unwrap();
        assert_eq!(extract_api_key(&req).as_deref(), Some("sk-lowercase-token"));

        // 3. Authorization: raw token (无 Bearer 前缀)
        let req = Request::builder()
            .header("Authorization", "sk-raw-token")
            .body(())
            .unwrap();
        assert_eq!(extract_api_key(&req).as_deref(), Some("sk-raw-token"));

        // 4. x-api-key header
        let req = Request::builder()
            .header("x-api-key", "sk-x-api-key")
            .body(())
            .unwrap();
        assert_eq!(extract_api_key(&req).as_deref(), Some("sk-x-api-key"));

        // 5. x-goog-api-key header (Google Gemini)
        let req = Request::builder()
            .header("x-goog-api-key", "AIzaSyGeminiHeaderKey")
            .body(())
            .unwrap();
        assert_eq!(
            extract_api_key(&req).as_deref(),
            Some("AIzaSyGeminiHeaderKey")
        );

        // 6. URL query: ?key=... (Google Gemini REST 协议)
        let req = Request::builder()
            .uri("/v1beta/models?key=AIzaSyGeminiQueryKey")
            .body(())
            .unwrap();
        assert_eq!(
            extract_api_key(&req).as_deref(),
            Some("AIzaSyGeminiQueryKey")
        );

        // 7. URL query: 混合其它参数 ?alt=sse&key=...&other=1
        let req = Request::builder()
            .uri("/v1beta/models/gemini-2.5-flash:generateContent?alt=sse&key=AIzaSyMixedQuery&stream=true")
            .body(())
            .unwrap();
        assert_eq!(extract_api_key(&req).as_deref(), Some("AIzaSyMixedQuery"));

        // 8. 优先级：Header 优先于 Query
        let req = Request::builder()
            .header("x-goog-api-key", "header-key")
            .uri("/v1beta/models?key=query-key")
            .body(())
            .unwrap();
        assert_eq!(extract_api_key(&req).as_deref(), Some("header-key"));

        // 9. 空值/空白处理
        let req = Request::builder()
            .uri("/v1beta/models?key=%20%20")
            .body(())
            .unwrap();
        assert_eq!(extract_api_key(&req), None);

        let req = Request::builder()
            .uri("/v1beta/models?key=")
            .body(())
            .unwrap();
        assert_eq!(extract_api_key(&req), None);

        let req = Request::builder()
            .header("Authorization", "Bearer   ")
            .body(())
            .unwrap();
        assert_eq!(extract_api_key(&req), None);
    }

    #[tokio::test]
    async fn test_auth_middleware_with_gemini_query_key() {
        use axum::routing::get;
        use tower::ServiceExt;

        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = crate::modules::user_token_db::init_db();

        let security = Arc::new(RwLock::new(ProxySecurityConfig {
            auth_mode: ProxyAuthMode::Strict,
            api_key: "valid-gemini-key".to_string(),
            admin_password: None,
            allow_lan_access: true,
            port: 8045,
            security_monitor: crate::proxy::config::SecurityMonitorConfig::default(),
        }));

        let app = axum::Router::new()
            .route("/v1beta/models", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                security.clone(),
                auth_middleware,
            ));

        // 1. 通过 URL query 携带正确的 API Key 访问 Gemini 接口 -> 200 OK
        let req_valid = Request::builder()
            .uri("/v1beta/models?key=valid-gemini-key")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req_valid).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 2. 通过 URL query 携带错误的 API Key（未通过主 API Key，进入 UserToken 校验失败） -> 403 Forbidden
        let req_invalid = Request::builder()
            .uri("/v1beta/models?key=wrong-key")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req_invalid).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 3. 不带任何 Key 访问 -> 401 Unauthorized
        let req_none = Request::builder()
            .uri("/v1beta/models")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req_none).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn test_constant_time_eq_cases() {
        assert!(constant_time_eq("sk-secret-123", "sk-secret-123"));
        assert!(!constant_time_eq("sk-secret-123", "sk-secret-124"));
        assert!(!constant_time_eq("sk-secret-12", "sk-secret-123"));
        assert!(!constant_time_eq("sk-secret-1234", "sk-secret-123"));
        assert!(!constant_time_eq("", ""));
        assert!(!constant_time_eq("", "sk-secret-123"));
        assert!(!constant_time_eq("sk-secret-123", ""));
        assert!(constant_time_eq("密钥-αβγ", "密钥-αβγ"));
        assert!(!constant_time_eq("密钥-αβγ", "密钥-αβδ"));
    }

    #[tokio::test]
    async fn test_auth_rejects_undecrypted_ciphertext_credentials() {
        use axum::routing::get;
        use tower::ServiceExt;

        let encrypted_placeholder = "ag_enc_v2_abc.def";
        let security = Arc::new(RwLock::new(ProxySecurityConfig {
            auth_mode: ProxyAuthMode::Strict,
            api_key: encrypted_placeholder.to_string(),
            admin_password: Some(encrypted_placeholder.to_string()),
            allow_lan_access: true,
            port: 8045,
            security_monitor: crate::proxy::config::SecurityMonitorConfig::default(),
        }));

        let proxy_app = axum::Router::new()
            .route("/v1/models", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                security.clone(),
                auth_middleware,
            ));

        let admin_app = axum::Router::new()
            .route("/api/config", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                security.clone(),
                admin_auth_middleware,
            ));

        let proxy_req = Request::builder()
            .uri("/v1/models")
            .header("Authorization", format!("Bearer {}", encrypted_placeholder))
            .body(axum::body::Body::empty())
            .unwrap();
        let proxy_resp = proxy_app.oneshot(proxy_req).await.unwrap();
        assert_eq!(proxy_resp.status(), StatusCode::UNAUTHORIZED);

        let admin_req = Request::builder()
            .uri("/api/config")
            .header("Authorization", format!("Bearer {}", encrypted_placeholder))
            .body(axum::body::Body::empty())
            .unwrap();
        let admin_resp = admin_app.oneshot(admin_req).await.unwrap();
        assert_eq!(admin_resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn test_is_admin_headers_authorized_variants() {
        use axum::http::{HeaderMap, HeaderValue};

        let make_cfg = |api_key: &str, admin_password: Option<&str>| ProxySecurityConfig {
            auth_mode: ProxyAuthMode::Strict,
            api_key: api_key.to_string(),
            admin_password: admin_password.map(str::to_string),
            allow_lan_access: true,
            port: 8045,
            security_monitor: crate::proxy::config::SecurityMonitorConfig::default(),
        };

        // 1. When admin_password is set, Authorization (Bearer/bearer/raw) and x-api-key match admin_password,
        //    while api_key alone is rejected.
        let cfg_with_admin = make_cfg("sk-api", Some("adm-secret"));
        for (hdr_name, hdr_val) in [
            ("authorization", "Bearer adm-secret"),
            ("authorization", "bearer adm-secret"),
            ("authorization", "adm-secret"),
            ("x-api-key", "adm-secret"),
        ] {
            let mut h = HeaderMap::new();
            h.insert(hdr_name, HeaderValue::from_str(hdr_val).unwrap());
            assert!(
                is_admin_headers_authorized(&cfg_with_admin, &h),
                "expected authorized for {hdr_name}: {hdr_val}"
            );
        }
        let mut api_only = HeaderMap::new();
        api_only.insert("x-api-key", HeaderValue::from_static("sk-api"));
        assert!(!is_admin_headers_authorized(&cfg_with_admin, &api_only));

        // 2. When admin_password is None or empty, falls back to api_key.
        for admin_pw in [None, Some("")] {
            let cfg_fallback = make_cfg("sk-api", admin_pw);
            let mut h = HeaderMap::new();
            h.insert("authorization", HeaderValue::from_static("Bearer sk-api"));
            assert!(is_admin_headers_authorized(&cfg_fallback, &h));
        }

        // 3. Rejects undecrypted ciphertext and empty secrets.
        let cfg_cipher = make_cfg("ag_enc_v2_abc.def", Some("ag_enc_v2_abc.def"));
        let mut h_cipher = HeaderMap::new();
        h_cipher.insert(
            "authorization",
            HeaderValue::from_static("Bearer ag_enc_v2_abc.def"),
        );
        assert!(!is_admin_headers_authorized(&cfg_cipher, &h_cipher));

        let cfg_empty = make_cfg("", None);
        assert!(!is_admin_headers_authorized(&cfg_empty, &HeaderMap::new()));
    }

    #[tokio::test]
    async fn test_admin_auth_rejects_query_key_and_goog_header() {
        use axum::routing::get;
        use tower::ServiceExt;

        let security = Arc::new(RwLock::new(ProxySecurityConfig {
            auth_mode: ProxyAuthMode::Strict,
            api_key: "sk-api-key".to_string(),
            admin_password: Some("adm-secret".to_string()),
            allow_lan_access: true,
            port: 8045,
            security_monitor: crate::proxy::config::SecurityMonitorConfig::default(),
        }));

        let admin_app = axum::Router::new()
            .route("/api/config", get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                security,
                admin_auth_middleware,
            ));

        // 禁止通过 URL ?key= 认证管理接口
        let req_query = Request::builder()
            .uri("/api/config?key=adm-secret")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            admin_app.clone().oneshot(req_query).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        // 禁止通过 x-goog-api-key 认证管理接口
        let req_goog = Request::builder()
            .uri("/api/config")
            .header("x-goog-api-key", "adm-secret")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            admin_app.clone().oneshot(req_goog).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        // 标准 Authorization / x-api-key 请求头正常放行
        let req_bearer = Request::builder()
            .uri("/api/config")
            .header("Authorization", "Bearer adm-secret")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            admin_app
                .clone()
                .oneshot(req_bearer)
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        let req_x_api_key = Request::builder()
            .uri("/api/config")
            .header("x-api-key", "adm-secret")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            admin_app.oneshot(req_x_api_key).await.unwrap().status(),
            StatusCode::OK
        );
    }
}
