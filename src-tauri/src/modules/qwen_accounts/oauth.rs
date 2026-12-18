//! Official Qwen Code CLI OAuth2 Device Authorization Grant (RFC 8628 + PKCE S256),
//! token refresh, and OpenAI-compatible `/models` discovery.

use super::format::{
    normalize_inference_origin, CatalogModel, DEFAULT_OAUTH_INFERENCE_ORIGIN, DEFAULT_OAUTH_ISSUER,
};
use base64::Engine as _;
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{sync::Mutex, time::Duration};
use tokio::{sync::watch, time::Instant};
use url::Url;

pub(crate) const OAUTH_CLIENT_ID: &str = "f0304373b74a44d2b584a3fb70ca9e56";
pub(crate) const OAUTH_SCOPE: &str = "openid profile email model.completion";
pub(crate) const DEVICE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";
const TIMEOUT: Duration = Duration::from_secs(900);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStartResponse {
    pub login_id: String,
    pub auth_url: String,
    pub user_code: String,
    pub expires_in: u64,
    pub interval_seconds: u64,
}

#[derive(Debug, Clone)]
pub(super) struct OAuthTokenResult {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<i64>,
    pub inference_origin: String,
}

#[derive(Debug)]
pub(super) enum RefreshError {
    InvalidGrant(String),
    Transient(String),
}

struct PendingLogin {
    id: String,
    issuer: String,
    device_code: String,
    code_verifier: String,
    interval_secs: u64,
    client: Client,
    deadline: Instant,
    cancel: watch::Sender<bool>,
    polling: bool,
}

#[derive(Default)]
struct LoginState {
    generation: u64,
    pending: Option<PendingLogin>,
}

static LOGIN: Mutex<LoginState> = Mutex::new(LoginState {
    generation: 0,
    pending: None,
});

fn build_client(timeout_secs: u64) -> Result<Client, String> {
    Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(timeout_secs.max(5)))
        .build()
        .map_err(|error| format!("Failed to construct Qwen HTTP client: {error}"))
}

fn generate_code_verifier() -> String {
    let mut bytes = [0u8; 48];
    for chunk in bytes.chunks_exact_mut(16) {
        chunk.copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn code_challenge_s256(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

pub(crate) fn resolve_models_endpoint(inference_origin: &str) -> String {
    let trimmed = inference_origin.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        format!("{trimmed}/models")
    } else {
        format!("{trimmed}/v1/models")
    }
}

pub async fn start_login() -> Result<OAuthStartResponse, String> {
    start_login_at(DEFAULT_OAUTH_ISSUER).await
}

pub(super) async fn start_login_at(issuer: &str) -> Result<OAuthStartResponse, String> {
    let issuer = issuer.trim_end_matches('/');
    let generation = {
        let mut login = LOGIN.lock().map_err(|error| error.to_string())?;
        login.generation += 1;
        login.generation
    };

    let code_verifier = generate_code_verifier();
    let code_challenge = code_challenge_s256(&code_verifier);
    let client = build_client(15)?;
    let endpoint = format!("{issuer}/api/v1/oauth2/device/code");

    let response = tokio::time::timeout(
        REQUEST_TIMEOUT,
        client
            .post(&endpoint)
            .header("accept", "application/json")
            .form(&[
                ("client_id", OAUTH_CLIENT_ID),
                ("scope", OAUTH_SCOPE),
                ("code_challenge", code_challenge.as_str()),
                ("code_challenge_method", "S256"),
            ])
            .send(),
    )
    .await
    .map_err(|_| "QWEN_NETWORK_TIMEOUT".to_string())?
    .map_err(|error| format!("Qwen OAuth connection error at device/code: {}", error.without_url()))?;

    let status = response.status();
    let payload: Value = response
        .json()
        .await
        .map_err(|_| "Qwen OAuth returned an invalid device/code response".to_string())?;
    if !status.is_success() {
        let msg = payload
            .get("error_description")
            .or_else(|| payload.get("message"))
            .or_else(|| payload.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("Qwen device authorization failed");
        return Err(format!("Qwen OAuth HTTP {}: {msg}", status.as_u16()));
    }

    let device_code = payload
        .get("device_code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("QWEN_MISSING_DEVICE_CODE")?
        .to_owned();
    let user_code = payload
        .get("user_code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("QWEN_MISSING_USER_CODE")?
        .to_owned();
    let verification_url = payload
        .get("verification_uri_complete")
        .or_else(|| payload.get("verification_uri"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("QWEN_MISSING_VERIFICATION_URI")?;

    let parsed_url = Url::parse(verification_url).map_err(|error| error.to_string())?;
    let host = parsed_url.host_str().unwrap_or("");
    let is_loopback = cfg!(test) && matches!(host, "127.0.0.1" | "localhost");
    if parsed_url.scheme() != "https" && !is_loopback {
        return Err("QWEN_INVALID_VERIFICATION_URI".into());
    }

    let expires_in = payload
        .get("expires_in")
        .and_then(Value::as_u64)
        .unwrap_or(900)
        .max(60);
    let interval_secs = payload
        .get("interval")
        .and_then(Value::as_u64)
        .unwrap_or(2)
        .clamp(1, 30);

    let login_id = uuid::Uuid::new_v4().to_string();
    let deadline = Instant::now() + TIMEOUT.min(Duration::from_secs(expires_in));
    let mut login = LOGIN.lock().map_err(|error| error.to_string())?;
    if login.generation != generation {
        return Err("QWEN_LOGIN_CANCELLED".into());
    }
    let (cancel, _) = watch::channel(false);
    if let Some(old) = login.pending.replace(PendingLogin {
        id: login_id.clone(),
        issuer: issuer.to_string(),
        device_code,
        code_verifier,
        interval_secs,
        client,
        deadline,
        cancel,
        polling: false,
    }) {
        let _ = old.cancel.send(true);
    }

    Ok(OAuthStartResponse {
        login_id,
        auth_url: parsed_url.to_string(),
        user_code,
        expires_in,
        interval_seconds: interval_secs,
    })
}

pub fn cancel_login(id: Option<&str>) -> Result<(), String> {
    let mut login = LOGIN.lock().map_err(|error| error.to_string())?;
    if id.is_none() {
        login.generation += 1;
    }
    if login
        .pending
        .as_ref()
        .is_some_and(|pending| id.is_none_or(|target| target == pending.id))
    {
        if let Some(pending) = login.pending.take() {
            let _ = pending.cancel.send(true);
        }
    }
    Ok(())
}

struct CompletionGuard<'a>(&'a str);
impl Drop for CompletionGuard<'_> {
    fn drop(&mut self) {
        let _ = cancel_login(Some(self.0));
    }
}

fn parse_token_payload(payload: &Value) -> Result<OAuthTokenResult, String> {
    let access_token = payload
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Qwen OAuth response missing access_token".to_string())?
        .to_owned();
    let refresh_token = payload
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let expires_at = payload
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|secs| *secs > 0)
        .map(|secs| chrono::Utc::now().timestamp() + secs);
    let inference_origin = payload
        .get("resource_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| normalize_inference_origin(raw).ok())
        .unwrap_or_else(|| DEFAULT_OAUTH_INFERENCE_ORIGIN.to_string());

    Ok(OAuthTokenResult {
        access_token,
        refresh_token,
        expires_at,
        inference_origin,
    })
}

pub(super) async fn complete_login(id: &str) -> Result<(OAuthTokenResult, String), String> {
    let (issuer, device_code, code_verifier, interval_secs, client, deadline, mut cancel_rx) = {
        let mut guard = LOGIN.lock().map_err(|error| error.to_string())?;
        let pending = guard
            .pending
            .as_mut()
            .filter(|pending| pending.id == id)
            .ok_or("QWEN_LOGIN_CANCELLED")?;
        if pending.polling {
            return Err("QWEN_LOGIN_IN_PROGRESS".into());
        }
        pending.polling = true;
        (
            pending.issuer.clone(),
            pending.device_code.clone(),
            pending.code_verifier.clone(),
            pending.interval_secs,
            pending.client.clone(),
            pending.deadline,
            pending.cancel.subscribe(),
        )
    };
    let _guard = CompletionGuard(id);
    let result = tokio::select! {
        biased;
        _ = async {
            loop {
                if *cancel_rx.borrow() {
                    break;
                }
                if cancel_rx.changed().await.is_err() {
                    break;
                }
            }
        } => return Err("QWEN_LOGIN_CANCELLED".into()),
        res = tokio::time::timeout_at(
            deadline,
            poll_token(&client, &issuer, &device_code, &code_verifier, interval_secs),
        ) => {
            res.map_err(|_| "QWEN_LOGIN_TIMEOUT".to_string())??
        }
    };
    Ok((result, issuer))
}

async fn poll_token(
    client: &Client,
    issuer: &str,
    device_code: &str,
    code_verifier: &str,
    initial_interval: u64,
) -> Result<OAuthTokenResult, String> {
    let endpoint = format!("{issuer}/api/v1/oauth2/token");
    let mut wait_secs = initial_interval.max(1);
    let mut transient_failures = 0u8;

    loop {
        tokio::time::sleep(Duration::from_secs(wait_secs)).await;
        let response = match client
            .post(&endpoint)
            .header("accept", "application/json")
            .form(&[
                ("grant_type", DEVICE_GRANT_TYPE),
                ("client_id", OAUTH_CLIENT_ID),
                ("device_code", device_code),
                ("code_verifier", code_verifier),
            ])
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                transient_failures += 1;
                if transient_failures >= 6 {
                    return Err(format!(
                        "Qwen OAuth connection error while polling token: {}",
                        error.without_url()
                    ));
                }
                wait_secs = wait_secs.max(5);
                continue;
            }
        };

        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        let err_code = body.get("error").and_then(Value::as_str).unwrap_or("");

        if status.is_success() && body.get("access_token").is_some() {
            return parse_token_payload(&body);
        }

        if err_code == "authorization_pending" {
            transient_failures = 0;
            continue;
        }
        if err_code == "slow_down" {
            transient_failures = 0;
            wait_secs = (wait_secs + 5).min(30);
            continue;
        }
        if err_code == "access_denied" {
            return Err("Qwen OAuth sign-in was denied".into());
        }
        if err_code == "expired_token" {
            return Err("Qwen OAuth login session expired".into());
        }
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            transient_failures += 1;
            if transient_failures >= 6 {
                return Err(format!("Qwen OAuth poll failed (HTTP {})", status.as_u16()));
            }
            wait_secs = wait_secs.max(5);
            continue;
        }

        let desc = body
            .get("error_description")
            .or_else(|| body.get("message"))
            .and_then(Value::as_str)
            .unwrap_or(if err_code.is_empty() {
                "Qwen OAuth login failed"
            } else {
                err_code
            });
        return Err(format!("Qwen OAuth HTTP {}: {desc}", status.as_u16()));
    }
}

pub(super) async fn refresh_access_token(
    issuer: &str,
    refresh_token: &str,
) -> Result<OAuthTokenResult, RefreshError> {
    let client = build_client(15).map_err(RefreshError::Transient)?;
    let endpoint = format!("{}/api/v1/oauth2/token", issuer.trim_end_matches('/'));
    let resp = client
        .post(&endpoint)
        .header("accept", "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", OAUTH_CLIENT_ID),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await
        .map_err(|e| RefreshError::Transient(format!("Failed to refresh Qwen token: {e}")))?;

    let status = resp.status();
    let payload: Value = resp
        .json()
        .await
        .map_err(|e| RefreshError::Transient(format!("Invalid Qwen refresh JSON: {e}")))?;

    if status.is_success() {
        return parse_token_payload(&payload).map_err(RefreshError::Transient);
    }

    let err_code = payload.get("error").and_then(Value::as_str).unwrap_or("");
    let desc = payload
        .get("error_description")
        .or_else(|| payload.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("Qwen token refresh failed");
    if status == StatusCode::UNAUTHORIZED
        || status == StatusCode::BAD_REQUEST
        || err_code == "invalid_grant"
    {
        Err(RefreshError::InvalidGrant(format!(
            "HTTP {}: {desc}",
            status.as_u16()
        )))
    } else {
        Err(RefreshError::Transient(format!(
            "HTTP {}: {desc}",
            status.as_u16()
        )))
    }
}

pub(super) async fn fetch_models(
    inference_origin: &str,
    access_token: &str,
) -> Result<Vec<CatalogModel>, String> {
    let client = build_client(15)?;
    let url = resolve_models_endpoint(inference_origin);
    let resp = client
        .get(&url)
        .bearer_auth(access_token)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("Failed to fetch Qwen models: {e}"))?;

    if resp.status() == StatusCode::UNAUTHORIZED {
        return Err("HTTP 401: Qwen credential rejected by /models".into());
    }
    if !resp.status().is_success() {
        return Err(format!(
            "Qwen /models returned HTTP {}",
            resp.status().as_u16()
        ));
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| format!("Invalid JSON from Qwen /models: {e}"))?;
    let mut models = Vec::new();
    if let Some(arr) = payload.get("data").and_then(Value::as_array) {
        for item in arr {
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let display_name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_owned();
            let context_limit = item
                .get("context_length")
                .or_else(|| item.get("context_window"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let output_limit = item
                .get("max_output_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            models.push(CatalogModel {
                slug: id.to_owned(),
                display_name,
                context_limit,
                output_limit,
            });
        }
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, Form};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[tokio::test]
    async fn pkce_device_flow_poll_refresh_and_models() {
        let polls = Arc::new(AtomicUsize::new(0));
        let polls_clone = polls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let base_for_dev = base.clone();

        let app = axum::Router::new()
            .route(
                "/api/v1/oauth2/device/code",
                axum::routing::post(move |Form(form): Form<HashMap<String, String>>| {
                    let b = base_for_dev.clone();
                    async move {
                        assert_eq!(form.get("client_id").map(String::as_str), Some(OAUTH_CLIENT_ID));
                        assert_eq!(form.get("code_challenge_method").map(String::as_str), Some("S256"));
                        assert!(!form.get("code_challenge").unwrap().is_empty());
                        axum::Json(json!({
                            "device_code": "dev_code_123",
                            "user_code": "ABCD-EFGH",
                            "verification_uri_complete": format!("{b}/authorize?user_code=ABCD-EFGH"),
                            "expires_in": 300,
                            "interval": 1
                        }))
                    }
                }),
            )
            .route(
                "/api/v1/oauth2/token",
                axum::routing::post(move |Form(form): Form<HashMap<String, String>>| {
                    let polls = polls_clone.clone();
                    async move {
                        let grant = form.get("grant_type").map(String::as_str).unwrap_or("");
                        if grant == "refresh_token" {
                            assert_eq!(form.get("refresh_token").map(String::as_str), Some("qwen_ref_1"));
                            return (
                                StatusCode::OK,
                                axum::Json(json!({
                                    "access_token": "qwen_acc_2",
                                    "refresh_token": "qwen_ref_2",
                                    "expires_in": 3600,
                                    "resource_url": "portal.qwen.ai"
                                })),
                            );
                        }
                        let n = polls.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            return (
                                StatusCode::BAD_REQUEST,
                                axum::Json(json!({ "error": "authorization_pending" })),
                            );
                        }
                        (
                            StatusCode::OK,
                            axum::Json(json!({
                                "access_token": "qwen_acc_1",
                                "refresh_token": "qwen_ref_1",
                                "expires_in": 3600,
                                "resource_url": "portal.qwen.ai"
                            })),
                        )
                    }
                }),
            )
            .route(
                "/v1/models",
                axum::routing::get(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers.get("authorization").and_then(|v| v.to_str().ok()),
                        Some("Bearer qwen_acc_2")
                    );
                    axum::Json(json!({
                        "data": [
                            {"id": "qwen3-coder-plus", "name": "Qwen3-Coder-Plus"},
                            {"id": "qwen-max"}
                        ]
                    }))
                }),
            );

        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let started = start_login_at(&base).await.unwrap();
        assert_eq!(started.user_code, "ABCD-EFGH");

        let (tok, issuer) = complete_login(&started.login_id).await.unwrap();
        assert_eq!(issuer, base);
        assert_eq!(tok.access_token, "qwen_acc_1");
        assert_eq!(tok.refresh_token.as_deref(), Some("qwen_ref_1"));
        assert_eq!(tok.inference_origin, "https://portal.qwen.ai/v1");

        let refreshed = refresh_access_token(&base, tok.refresh_token.as_deref().unwrap())
            .await
            .unwrap();
        assert_eq!(refreshed.access_token, "qwen_acc_2");

        let models = fetch_models(&format!("{base}/v1"), &refreshed.access_token)
            .await
            .unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].slug, "qwen3-coder-plus");
        server.abort();
    }
}
