//! ZCode OAuth flow & client identity headers.

use super::format::{normalize_provider, AuthMode, Record};
use rand::{rngs::OsRng, RngCore};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::Client;
use serde::Serialize;
use serde_json::{json, Value};
use std::{sync::Mutex, time::Duration};
use tokio::time::Instant;
use url::Url;

const OAUTH_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_APP_VERSION: &str = "4.2.1";
const DEVICE_MID_FILE: &str = "zcode_device_mid";

const ZCODE_OAUTH_URL: &str = "https://zcode.z.ai/api/v1/oauth/cli";
const BIGMODEL_USER_INFO_URL: &str = "https://open.bigmodel.cn/api/biz/customer/getCustomerInfo";
const ZAI_USER_INFO_URL: &str = "https://chat.z.ai/api/oauth/userinfo";
const ZAI_BUSINESS_LOGIN_URL: &str = "https://api.z.ai/api/auth/z/login";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStartResponse {
    pub login_id: String,
    pub provider: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval_seconds: u64,
}

#[derive(Clone)]
struct PendingLogin {
    id: String,
    provider: String,
    deadline: Instant,
    flow: Option<PollFlow>,
}

#[derive(Clone)]
struct PollFlow {
    id: String,
    token: String,
    interval: Duration,
    next_poll: Instant,
    ready: Option<Value>,
}

static PENDING_LOGIN: Mutex<Option<PendingLogin>> = Mutex::new(None);
static COMPLETION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) fn client() -> Result<Client, String> {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|error| error.to_string())
}

pub(super) fn app_version() -> String {
    std::env::var("ABV_ZCODE_APP_VERSION")
        .ok()
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        })
        .unwrap_or_else(|| DEFAULT_APP_VERSION.to_string())
}

pub(super) fn client_platform() -> String {
    format!("{}-{}", zcode_platform(), zcode_arch())
}

fn poll_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn zcode_device_mid() -> String {
    if let Ok(dir) = crate::modules::account::get_data_dir() {
        let path = dir.join(DEVICE_MID_FILE);
        if let Ok(existing) = std::fs::read_to_string(&path) {
            if let Ok(parsed) = uuid::Uuid::parse_str(existing.trim()) {
                return parsed.to_string();
            }
        }
        let generated = uuid::Uuid::new_v4().to_string();
        let _ = crate::utils::fs::write_atomic(&path, generated.as_bytes());
        return generated;
    }
    uuid::Uuid::new_v4().to_string()
}

fn zcode_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else {
        "linux"
    }
}

fn zcode_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        "x86"
    }
}

fn zcode_os_category() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else {
        "Linux"
    }
}

fn normalize_header_value(value: String) -> Option<HeaderValue> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    HeaderValue::from_str(trimmed).ok()
}

pub(crate) fn zcode_client_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    let values = [
        (USER_AGENT, format!("ZCode/{}", app_version())),
        (
            HeaderName::from_static("http-referer"),
            "https://zcode.z.ai".to_string(),
        ),
        (
            HeaderName::from_static("x-zcode-app-version"),
            app_version(),
        ),
        (
            HeaderName::from_static("x-title"),
            "Z Code@electron".to_string(),
        ),
        (
            HeaderName::from_static("x-platform"),
            format!("{}-{}", zcode_platform(), zcode_arch()),
        ),
        (
            HeaderName::from_static("x-release-channel"),
            "production".to_string(),
        ),
        (
            HeaderName::from_static("x-os-category"),
            zcode_os_category().to_string(),
        ),
        (
            HeaderName::from_static("x-client-language"),
            "en".to_string(),
        ),
        (
            HeaderName::from_static("x-client-timezone"),
            std::env::var("TZ").unwrap_or_else(|_| "UTC".to_string()),
        ),
    ];
    for (name, value) in values {
        if let Some(v) = normalize_header_value(value) {
            headers.insert(name, v);
        }
    }
    if let Some(v) = normalize_header_value(zcode_device_mid()) {
        headers.insert(HeaderName::from_static("x-device-mid"), v);
    }
    if let Some(v) = normalize_header_value(uuid::Uuid::new_v4().to_string()) {
        headers.insert(HeaderName::from_static("x-request-id"), v);
    }
    headers
}

fn parse_init(data: &Value, provider: &str) -> Result<(String, String, u64, u64), String> {
    let invalid = || "Invalid ZCode OAuth initialization response".to_string();
    let authorize = data
        .get("authorize_url")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    let url = Url::parse(authorize).map_err(|_| invalid())?;
    let expected = if provider == "zai" {
        ("chat.z.ai", "/api/oauth/authorize", "redirect_uri")
    } else {
        ("bigmodel.cn", "/login", "redirect")
    };
    let redirect = url
        .query_pairs()
        .find(|(key, _)| key == expected.2)
        .and_then(|(_, value)| Url::parse(&value).ok())
        .ok_or_else(invalid)?;
    // Use the server-owned browser callback; never hand credentials to a desktop URI handler.
    if url.scheme() != "https"
        || url.host_str() != Some(expected.0)
        || url.path() != expected.1
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || redirect.scheme() != "https"
        || redirect.host_str() != Some("zcode.z.ai")
        || redirect.path() != format!("/api/v1/oauth/cli/callback/{provider}")
        || !redirect.username().is_empty()
        || redirect.password().is_some()
        || redirect.port().is_some()
    {
        return Err(invalid());
    }
    let flow_id = data
        .get("flow_id")
        .and_then(Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 256
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        })
        .ok_or_else(invalid)?;
    let expires = data
        .get("expires_at")
        .and_then(Value::as_i64)
        .ok_or_else(invalid)?;
    let server_time = match data.get("server_time") {
        Some(value) => value.as_i64().ok_or_else(invalid)?,
        None => chrono::Utc::now().timestamp(),
    };
    let lifetime = expires
        .checked_sub(server_time)
        .filter(|seconds| *seconds > 0)
        .ok_or_else(invalid)? as u64;
    let lifetime = lifetime.min(OAUTH_TIMEOUT.as_secs());
    let interval = data
        .get("poll_interval_sec")
        .and_then(Value::as_u64)
        .filter(|seconds| *seconds > 0 && *seconds < lifetime)
        .ok_or_else(invalid)?;
    Ok((
        authorize.to_string(),
        flow_id.to_string(),
        lifetime,
        interval,
    ))
}

pub async fn start(provider: Option<&str>) -> Result<OAuthStartResponse, String> {
    let provider = normalize_provider(provider).map_err(str::to_string)?;
    let login_id = uuid::Uuid::new_v4().to_string();
    *PENDING_LOGIN
        .lock()
        .map_err(|_| "ZCode OAuth state lock poisoned".to_string())? = Some(PendingLogin {
        id: login_id.clone(),
        provider: provider.clone(),
        deadline: Instant::now() + OAUTH_TIMEOUT,
        flow: None,
    });
    let result = async {
        let token = poll_token();
        let payload = read_json(
            client()?
                .post(format!("{ZCODE_OAUTH_URL}/init"))
                .bearer_auth(&token)
                .json(&json!({ "provider": provider }))
                .send()
                .await
                .map_err(|e| format!("ZCode OAuth connection failed: {}", e.without_url()))?,
            "ZCode OAuth initialization",
        )
        .await?;
        require_success(&payload)?;
        let (verification_uri, flow_id, expires_in, interval_seconds) =
            parse_init(&payload["data"], &provider)?;
        let mut guard = PENDING_LOGIN
            .lock()
            .map_err(|_| "ZCode OAuth state lock poisoned".to_string())?;
        let pending = guard
            .as_mut()
            .filter(|pending| pending.id == login_id)
            .ok_or_else(|| "ZCode OAuth login was cancelled or replaced".to_string())?;
        pending.deadline = Instant::now() + Duration::from_secs(expires_in);
        pending.flow = Some(PollFlow {
            id: flow_id,
            token,
            interval: Duration::from_secs(interval_seconds),
            next_poll: Instant::now(),
            ready: None,
        });
        Ok(OAuthStartResponse {
            login_id: login_id.clone(),
            provider,
            verification_uri,
            expires_in,
            interval_seconds,
        })
    }
    .await;
    if result.is_err() {
        let _ = cancel(Some(&login_id));
    }
    result
}

fn require_success(payload: &Value) -> Result<(), String> {
    if payload.get("code").and_then(Value::as_i64) == Some(0) {
        Ok(())
    } else {
        // Upstream text may contain credentials; expose only the numeric business code.
        Err(format!(
            "ZCode OAuth request failed (code {})",
            payload
                .get("code")
                .and_then(Value::as_i64)
                .map(|code| code.to_string())
                .unwrap_or_else(|| "missing".to_string())
        ))
    }
}

pub fn cancel(login_id: Option<&str>) -> Result<(), String> {
    let mut guard = PENDING_LOGIN
        .lock()
        .map_err(|_| "ZCode OAuth state lock poisoned".to_string())?;
    if let Some(id) = login_id {
        if guard.as_ref().is_some_and(|p| p.id == id) {
            *guard = None;
        }
    } else {
        *guard = None;
    }
    Ok(())
}

fn pick_string(value: &Value, paths: &[&[&str]]) -> Option<String> {
    for path in paths {
        let mut cur = value;
        for key in *path {
            cur = cur.get(*key).unwrap_or(&Value::Null);
        }
        if let Some(s) = cur.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s.to_string());
        }
    }
    None
}

async fn read_json(response: reqwest::Response, context: &str) -> Result<Value, String> {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("{context} failed: HTTP {status}"));
    }
    serde_json::from_str(&text).map_err(|e| format!("Invalid {context} JSON: {e}"))
}

pub(super) async fn fetch_billing_balance(
    zcode_jwt_token: &str,
) -> Option<(Option<String>, Option<Value>)> {
    let snapshot = super::plans::fetch(zcode_jwt_token).await.ok()?;
    Some((snapshot.label(), Some(serde_json::to_value(snapshot).ok()?)))
}

// Recheck the active login under the same lock as the final synchronous write.
// A cancelled or superseded HTTP response must never publish credentials.
pub(super) fn commit<T>(
    login_id: &str,
    persist: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let mut guard = PENDING_LOGIN
        .lock()
        .map_err(|_| "ZCode OAuth state lock poisoned".to_string())?;
    let pending = guard
        .as_ref()
        .filter(|pending| pending.id == login_id)
        .ok_or_else(|| "ZCode OAuth login was cancelled or replaced".to_string())?;
    if Instant::now() >= pending.deadline {
        return Err("ZCode OAuth session expired".to_string());
    }
    let result = persist()?;
    *guard = None;
    Ok(result)
}

pub async fn complete(login_id: &str) -> Result<Option<Record>, String> {
    let _completion = COMPLETION_LOCK.lock().await;
    let pending = {
        let mut guard = PENDING_LOGIN
            .lock()
            .map_err(|_| "ZCode OAuth state lock poisoned".to_string())?;
        let pending = guard
            .as_mut()
            .filter(|pending| pending.id == login_id)
            .ok_or_else(|| "ZCode OAuth session not found or expired".to_string())?;
        if Instant::now() >= pending.deadline {
            *guard = None;
            return Err("ZCode OAuth session expired".to_string());
        }
        let flow = pending
            .flow
            .as_mut()
            .ok_or_else(|| "ZCode OAuth is still initializing".to_string())?;
        if flow.ready.is_none() && Instant::now() < flow.next_poll {
            return Ok(None);
        }
        flow.next_poll = Instant::now() + flow.interval;
        pending.clone()
    };
    let flow = pending
        .flow
        .as_ref()
        .ok_or_else(|| "ZCode OAuth is still initializing".to_string())?;
    let payload = if let Some(payload) = &flow.ready {
        payload.clone()
    } else {
        let response = read_json(
            client()?
                .get(format!("{ZCODE_OAUTH_URL}/poll/{}", flow.id))
                .bearer_auth(&flow.token)
                .send()
                .await
                .map_err(|e| format!("ZCode OAuth connection failed: {}", e.without_url()))?,
            "ZCode OAuth polling",
        )
        .await?;
        require_success(&response)?;
        let mut guard = PENDING_LOGIN
            .lock()
            .map_err(|_| "ZCode OAuth state lock poisoned".to_string())?;
        let current = guard
            .as_mut()
            .filter(|current| current.id == login_id)
            .ok_or_else(|| "ZCode OAuth login was cancelled or replaced".to_string())?;
        if Instant::now() >= current.deadline {
            return Err("ZCode OAuth session expired".to_string());
        }
        match response.pointer("/data/status").and_then(Value::as_str) {
            Some("pending") => return Ok(None),
            Some("ready") => {
                current
                    .flow
                    .as_mut()
                    .ok_or_else(|| "ZCode OAuth flow missing".to_string())?
                    .ready = Some(response.clone());
                response
            }
            Some("failed") => {
                *guard = None;
                return Err(
                    "ZCode authorization failed. Start a new login and try again.".to_string(),
                );
            }
            _ => return Err("Invalid ZCode OAuth polling status".to_string()),
        }
    };
    let record = record_from_response(payload, &pending.provider).await?;
    Ok(Some(record))
}

async fn record_from_response(token_response: Value, provider: &str) -> Result<Record, String> {
    let http = client()?;
    let zcode_jwt_token = pick_string(&token_response, &[&["data", "token"]])
        .ok_or_else(|| "ZCode OAuth response missing data.token".to_string())?;

    let expires_in = token_response
        .pointer("/data/expires_in")
        .or_else(|| token_response.pointer("/data/expiresIn"))
        .and_then(Value::as_i64);

    let (access_token, refresh_token, mut user_info) = if provider == "zai" {
        let provider_token = pick_string(
            &token_response,
            &[
                &["data", "zai", "access_token"],
                &["data", "zai", "accessToken"],
            ],
        )
        .ok_or_else(|| "Z.ai OAuth response missing access_token".to_string())?;
        let biz = read_json(
            http.post(ZAI_BUSINESS_LOGIN_URL)
                .json(&json!({ "token": provider_token }))
                .send()
                .await
                .map_err(|e| format!("Failed to exchange Z.ai business token: {e}"))?,
            "Z.ai business token",
        )
        .await?;
        let access_token =
            pick_string(&biz, &[&["data", "access_token"], &["data", "accessToken"]])
                .ok_or_else(|| "Z.ai business login response missing access_token".to_string())?;
        let user_info = token_response
            .pointer("/data/user")
            .cloned()
            .unwrap_or_else(|| json!({}));
        (access_token, None, user_info)
    } else {
        let access_token = pick_string(
            &token_response,
            &[
                &["data", "bigmodel", "access_token"],
                &["data", "bigmodel", "accessToken"],
                &["data", "access_token"],
                &["data", "accessToken"],
            ],
        )
        .ok_or_else(|| "BigModel OAuth response missing access_token".to_string())?;
        let refresh_token = pick_string(
            &token_response,
            &[
                &["data", "bigmodel", "refresh_token"],
                &["data", "refresh_token"],
            ],
        );
        (access_token, refresh_token, json!({}))
    };

    if user_info.as_object().is_none_or(|m| m.is_empty()) {
        let req = if provider == "zai" {
            http.get(ZAI_USER_INFO_URL).bearer_auth(&access_token)
        } else {
            http.get(BIGMODEL_USER_INFO_URL)
                .header(reqwest::header::AUTHORIZATION, &access_token)
        };
        if let Ok(resp) = req.send().await {
            if let Ok(payload) = read_json(resp, "ZCode user info").await {
                user_info = payload.get("data").cloned().unwrap_or(payload);
            }
        }
    }

    let user_id = pick_string(
        &user_info,
        &[&["user_id"], &["id"], &["customerNumber"], &["sub"]],
    );
    let email = pick_string(&user_info, &[&["email"]])
        .unwrap_or_else(|| format!("unknown@{}.zcode.local", provider));
    let display_name = pick_string(
        &user_info,
        &[
            &["name"],
            &["displayName"],
            &["username"],
            &["nickName"],
            &["customerName"],
        ],
    );

    let (plan_type, subscription_raw) = fetch_billing_balance(&zcode_jwt_token)
        .await
        .unwrap_or((None, None));

    let now = chrono::Utc::now().timestamp();

    Ok(Record {
        id: String::new(),
        auth_mode: AuthMode::Oauth,
        provider: provider.to_string(),
        email,
        user_id,
        display_name,
        access_token,
        refresh_token,
        zcode_jwt_token,
        api_key: None,
        expires_at: expires_in.map(|s| now + s),
        plan_type,
        subscription_raw,
        token_updated_at: Some(now),
        token_generation: 1,
        requires_reauth: false,
        created_at: now,
        last_used: now,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn initialization(provider: &str) -> Value {
        let mut url = Url::parse(if provider == "zai" {
            "https://chat.z.ai/api/oauth/authorize"
        } else {
            "https://bigmodel.cn/login"
        })
        .unwrap();
        url.query_pairs_mut().append_pair(
            if provider == "zai" {
                "redirect_uri"
            } else {
                "redirect"
            },
            &format!("https://zcode.z.ai/api/v1/oauth/cli/callback/{provider}"),
        );
        json!({ "authorize_url": url.as_str(), "flow_id": "flow-test_1",
            "expires_at": 1300, "server_time": 1000, "poll_interval_sec": 2 })
    }

    #[test]
    fn browser_login_uses_server_callback_for_both_providers() {
        for provider in ["zai", "bigmodel"] {
            let (url, flow, lifetime, interval) =
                parse_init(&initialization(provider), provider).unwrap();
            assert!(!url.contains("zcode%3A"));
            assert_eq!((flow.as_str(), lifetime, interval), ("flow-test_1", 300, 2));
        }
    }

    #[test]
    fn initialization_rejects_desktop_callbacks_and_untrusted_urls() {
        for redirect in [
            "zcode://oauth/callback",
            "https://zcode.z.ai/app/oauth/login?redirect=zcode://oauth/callback",
            "https://attacker.example/api/v1/oauth/cli/callback/zai",
            "https://zcode.z.ai/api/v1/oauth/cli/callback/bigmodel",
        ] {
            let mut data = initialization("zai");
            let mut url = Url::parse("https://chat.z.ai/api/oauth/authorize").unwrap();
            url.query_pairs_mut().append_pair("redirect_uri", redirect);
            data["authorize_url"] = json!(url.as_str());
            assert!(parse_init(&data, "zai").is_err());
        }
        for url in [
            "zcode://oauth/callback",
            "http://chat.z.ai/api/oauth/authorize",
            "https://attacker.example/api/oauth/authorize",
        ] {
            let mut data = initialization("zai");
            data["authorize_url"] = json!(url);
            assert!(parse_init(&data, "zai").is_err());
        }
    }

    #[test]
    fn initialization_uses_server_clock_and_bounds_poll_interval() {
        for (field, value) in [
            ("expires_at", json!(1000)),
            ("server_time", json!("bad")),
            ("poll_interval_sec", json!(0)),
            ("poll_interval_sec", json!(300)),
            ("flow_id", json!("../another-flow")),
        ] {
            let mut data = initialization("zai");
            data[field] = value;
            assert!(parse_init(&data, "zai").is_err());
        }
        let mut data = initialization("zai");
        data["expires_at"] = json!(10000);
        assert_eq!(parse_init(&data, "zai").unwrap().2, 300);
    }

    #[test]
    fn poll_secret_is_random_32_byte_hex() {
        let first = poll_token();
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(first, poll_token());
    }

    #[test]
    fn response_lookup_tries_later_schema_variants() {
        let response = json!({ "data": { "zai": { "accessToken": "fixture-token" } } });
        assert_eq!(
            pick_string(
                &response,
                &[
                    &["data", "zai", "access_token"],
                    &["data", "zai", "accessToken"],
                ]
            )
            .as_deref(),
            Some("fixture-token")
        );
    }

    #[test]
    fn upstream_business_errors_do_not_expose_credentials() {
        let error = require_success(&json!({ "code": 3004, "msg": "secret-token" })).unwrap_err();
        assert!(error.contains("3004"));
        assert!(!error.contains("secret-token"));
        assert!(require_success(&json!({})).is_err());
    }

    #[test]
    fn only_current_unexpired_login_can_commit_once() {
        let pending = |id: &str| PendingLogin {
            id: id.into(),
            provider: "zai".into(),
            deadline: Instant::now() + OAUTH_TIMEOUT,
            flow: None,
        };
        *PENDING_LOGIN.lock().unwrap() = Some(pending("old"));
        cancel(Some("old")).unwrap();
        assert!(commit::<()>("old", || panic!("cancelled login wrote credentials")).is_err());
        *PENDING_LOGIN.lock().unwrap() = Some(pending("new"));
        cancel(Some("old")).unwrap();
        assert!(commit::<()>("old", || panic!("replaced login wrote credentials")).is_err());
        assert!(commit::<()>("new", || Err("disk failed".into())).is_err());
        assert_eq!(commit("new", || Ok(42)).unwrap(), 42);
        assert!(commit::<()>("new", || panic!("login committed twice")).is_err());
        let mut expired = pending("expired");
        expired.deadline = Instant::now();
        *PENDING_LOGIN.lock().unwrap() = Some(expired);
        assert!(commit::<()>("expired", || panic!("expired login wrote credentials")).is_err());
        cancel(None).unwrap();
    }
}
