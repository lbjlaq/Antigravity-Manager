//! Freepi OAuth Connect flow & account/catalog discovery (`https://api.freepi.ai`).

use super::format::CatalogModel;
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{json, Value};
use std::{sync::Mutex, time::Duration};
use tokio::{sync::watch, time::Instant};
use url::Url;

pub(crate) const ORIGIN: &str = "https://api.freepi.ai";
pub(crate) const CLIENT_VERSION: &str = "0.6.36";
const CONSENT_VERSION: &str = "4";
const TIMEOUT: Duration = Duration::from_secs(600);
const START_REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const POLL_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStartResponse {
    pub login_id: String,
    pub auth_url: String,
    pub confirm_code: String,
    pub expires_in: u64,
    pub interval_seconds: u64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct MeInfo {
    pub user_id: Option<String>,
    pub handle: Option<String>,
    pub tier: Option<String>,
    pub remaining_credits_today: Option<f64>,
    pub allowance_credits: Option<f64>,
    pub remaining_usd_today: Option<f64>,
    pub cap_usd_today: Option<f64>,
    pub credit_usd: Option<f64>,
}

struct PendingLogin {
    id: String,
    origin: String,
    session_id: String,
    poll_secret: String,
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

fn client() -> Result<Client, String> {
    Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(POLL_REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|error| error.to_string())
}

pub async fn start_login() -> Result<OAuthStartResponse, String> {
    start_login_at(ORIGIN).await
}

pub(super) async fn start_login_at(origin: &str) -> Result<OAuthStartResponse, String> {
    let origin = origin.trim_end_matches('/');
    let generation = {
        let mut login = LOGIN.lock().map_err(|error| error.to_string())?;
        login.generation += 1;
        login.generation
    };
    let client = client()?;
    let endpoint = format!("{origin}/auth/connect/start");
    let body = json!({
        "consent_version": CONSENT_VERSION,
        "client": {
            "os": std::env::consts::OS,
            "cli_version": CLIENT_VERSION,
        }
    });
    let response = tokio::time::timeout(
        START_REQUEST_TIMEOUT,
        client
            .post(&endpoint)
            .header("content-type", "application/json")
            .header("x-signin-exp", "1")
            .header("x-client-version", CLIENT_VERSION)
            .json(&body)
            .send(),
    )
    .await
    .map_err(|_| "FREEPI_NETWORK_TIMEOUT".to_string())?
    .map_err(|error| format!("Freepi connection error at auth/connect/start: {}", error.without_url()))?;

    let status = response.status();
    let payload: Value = response
        .json()
        .await
        .map_err(|_| "Freepi returned an invalid auth/connect/start response".to_string())?;
    if !status.is_success() {
        let msg = payload
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Freepi connect start failed");
        return Err(format!("Freepi HTTP {}: {msg}", status.as_u16()));
    }

    let session_id = payload["session_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("FREEPI_MISSING_SESSION_ID")?
        .to_owned();
    let poll_secret = payload["poll_secret"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("FREEPI_MISSING_POLL_SECRET")?
        .to_owned();
    let confirm_code = payload["confirm_code"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("FREEPI_MISSING_CONFIRM_CODE")?
        .to_owned();
    let connect_url = payload["connect_url"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("FREEPI_MISSING_CONNECT_URL")?;
    let parsed_url = Url::parse(connect_url).map_err(|error| error.to_string())?;
    if origin == ORIGIN {
        let host = parsed_url.host_str().unwrap_or("");
        if parsed_url.scheme() != "https" || !super::format::is_trusted_host(host) {
            return Err("FREEPI_INVALID_CONNECT_URL".into());
        }
    }
    let expires_in = payload["expires_in"].as_u64().unwrap_or(1800).max(60);
    let interval_secs = payload["interval"].as_u64().unwrap_or(2).clamp(1, 30);

    let login_id = uuid::Uuid::new_v4().to_string();
    let deadline = Instant::now() + TIMEOUT.min(Duration::from_secs(expires_in));
    let mut login = LOGIN.lock().map_err(|error| error.to_string())?;
    if login.generation != generation {
        return Err("FREEPI_LOGIN_CANCELLED".into());
    }
    let (cancel, _) = watch::channel(false);
    if let Some(old) = login.pending.replace(PendingLogin {
        id: login_id.clone(),
        origin: origin.to_string(),
        session_id,
        poll_secret,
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
        confirm_code,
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

pub(super) async fn complete_login(id: &str) -> Result<(String, String), String> {
    let (origin, session_id, poll_secret, interval_secs, client, deadline, mut cancel_rx) = {
        let mut guard = LOGIN.lock().map_err(|error| error.to_string())?;
        let pending = guard
            .pending
            .as_mut()
            .filter(|pending| pending.id == id)
            .ok_or("FREEPI_LOGIN_CANCELLED")?;
        if pending.polling {
            return Err("FREEPI_LOGIN_IN_PROGRESS".into());
        }
        pending.polling = true;
        (
            pending.origin.clone(),
            pending.session_id.clone(),
            pending.poll_secret.clone(),
            pending.interval_secs,
            pending.client.clone(),
            pending.deadline,
            pending.cancel.subscribe(),
        )
    };
    let _guard = CompletionGuard(id);
    let token = tokio::select! {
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
        } => return Err("FREEPI_LOGIN_CANCELLED".into()),
        result = tokio::time::timeout_at(
            deadline,
            poll_connect(&client, &origin, &session_id, &poll_secret, interval_secs),
        ) => {
            result.map_err(|_| "FREEPI_LOGIN_TIMEOUT".to_string())??
        }
    };
    Ok((token, origin))
}

async fn poll_connect(
    client: &Client,
    origin: &str,
    session_id: &str,
    poll_secret: &str,
    initial_interval: u64,
) -> Result<String, String> {
    let endpoint = format!("{origin}/auth/connect/poll");
    let mut wait_secs = initial_interval.max(1);
    let mut transient_failures = 0u8;

    loop {
        tokio::time::sleep(Duration::from_secs(wait_secs)).await;
        let response = match client
            .post(&endpoint)
            .header("content-type", "application/json")
            .header("x-client-version", CLIENT_VERSION)
            .json(&json!({
                "session_id": session_id,
                "poll_secret": poll_secret,
            }))
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                transient_failures += 1;
                if transient_failures >= 6 {
                    return Err(format!(
                        "Freepi connection error while polling login: {}",
                        error.without_url()
                    ));
                }
                wait_secs = wait_secs.max(5);
                continue;
            }
        };

        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        let code = body.get("code").and_then(Value::as_str).unwrap_or("");

        if status.is_success() {
            transient_failures = 0;
            if let Some(token) = body
                .get("token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Ok(token.to_owned());
            }
            if code == "consent_required" {
                return Err("Freepi server requires consent before polling".into());
            }
            if let Some(retry_after) = body.get("retry_after").and_then(Value::as_u64) {
                if retry_after > wait_secs {
                    wait_secs = retry_after;
                }
            }
            continue;
        }

        if status == StatusCode::FORBIDDEN {
            return match code {
                "denied" | "access_denied" => Err("Freepi sign-in was denied".into()),
                "consent_required" => Err("Freepi server requires consent before polling".into()),
                _ => Err(format!(
                    "Freepi sign-in rejected: {}",
                    body.get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("forbidden")
                )),
            };
        }
        if status == StatusCode::GONE && code == "expired" {
            return Err("Freepi login session expired".into());
        }
        if status == StatusCode::CONFLICT && code == "already_used" {
            return Err("Freepi login session has already been used".into());
        }
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            transient_failures += 1;
            if transient_failures >= 6 {
                return Err(format!("Freepi poll failed (HTTP {})", status.as_u16()));
            }
            wait_secs = wait_secs.max(5);
            continue;
        }
        let message = body
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Freepi login failed");
        return Err(format!("Freepi HTTP {}: {message}", status.as_u16()));
    }
}

pub(super) async fn fetch_me(origin: &str, token: &str) -> Result<MeInfo, String> {
    let origin = origin.trim_end_matches('/');
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(format!("{origin}/me"))
        .bearer_auth(token)
        .header("x-client-version", CLIENT_VERSION)
        .send()
        .await
        .map_err(|e| format!("Could not reach Freepi /me: {}", e.without_url()))?;
    let status = response.status();
    if status == StatusCode::UNAUTHORIZED {
        return Err("Freepi token is invalid or expired (HTTP 401)".into());
    }
    if !status.is_success() {
        return Err(format!("Freepi /me returned HTTP {}", status.as_u16()));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "Freepi /me returned invalid JSON".to_string())?;
    Ok(MeInfo {
        user_id: body
            .get("user_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        handle: body
            .get("handle")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        tier: body
            .get("tier")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        remaining_credits_today: body.get("remaining_credits_today").and_then(Value::as_f64),
        allowance_credits: body.get("allowance_credits").and_then(Value::as_f64),
        remaining_usd_today: body.get("remaining_usd_today").and_then(Value::as_f64),
        cap_usd_today: body.get("cap_usd_today").and_then(Value::as_f64),
        credit_usd: body.get("credit_usd").and_then(Value::as_f64),
    })
}

pub(super) async fn fetch_client_models(
    origin: &str,
    token: &str,
) -> Result<Vec<CatalogModel>, String> {
    let origin = origin.trim_end_matches('/');
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(format!("{origin}/client-version"))
        .bearer_auth(token)
        .header("x-client-version", CLIENT_VERSION)
        .send()
        .await
        .map_err(|_| "Could not reach Freepi /client-version".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "Freepi /client-version returned HTTP {}",
            response.status().as_u16()
        ));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "Invalid JSON from Freepi /client-version".to_string())?;
    let mut fetched = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in body
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if entry.get("unavailable").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(slug) = entry
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(slug.to_ascii_lowercase()) {
            continue;
        }
        let display_name = entry
            .get("display_name")
            .or_else(|| entry.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(slug)
            .to_owned();
        fetched.push(CatalogModel {
            slug: slug.to_owned(),
            display_name,
        });
    }
    Ok(fetched)
}

pub(super) async fn fetch_inference_models(
    origin: &str,
    api_key: &str,
) -> Result<Vec<CatalogModel>, String> {
    let origin = origin.trim_end_matches('/');
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(format!("{origin}/v1/models"))
        .bearer_auth(api_key)
        .send()
        .await
        .map_err(|_| "Could not reach Freepi /v1/models".to_string())?;
    let status = response.status();
    if status == StatusCode::UNAUTHORIZED {
        return Err("Freepi inference API key is invalid (HTTP 401)".into());
    }
    if !status.is_success() {
        return Err(format!("Freepi /v1/models returned HTTP {}", status.as_u16()));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "Invalid JSON from Freepi /v1/models".to_string())?;
    let mut fetched = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in body
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(slug) = entry
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(slug.to_ascii_lowercase()) {
            continue;
        }
        fetched.push(CatalogModel {
            slug: slug.to_owned(),
            display_name: slug.to_owned(),
        });
    }
    Ok(fetched)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::{get, post}, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[tokio::test]
    async fn oauth_start_poll_and_me_against_mock_server() {
        let poll_calls = Arc::new(AtomicUsize::new(0));
        let poll_calls_clone = poll_calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let connect_origin = origin.clone();

        let app = Router::new()
            .route(
                "/auth/connect/start",
                post(move || {
                    let origin = connect_origin.clone();
                    async move {
                        Json(json!({
                            "session_id": "11111111-1111-1111-1111-111111111111",
                            "poll_secret": "poll-secret-1",
                            "token": "unused",
                            "confirm_code": "U4SP-8HJS",
                            "connect_url": format!("{origin}/connect#t=abc"),
                            "expires_in": 1800,
                            "interval": 1
                        }))
                    }
                }),
            )
            .route(
                "/auth/connect/poll",
                post(move || {
                    let count = poll_calls_clone.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if count == 0 {
                            Json(json!({
                                "status": "pending",
                                "opened": true
                            }))
                        } else {
                            Json(json!({
                                "token": "mock.jwt.token"
                            }))
                        }
                    }
                }),
            )
            .route(
                "/me",
                get(|| async {
                    Json(json!({
                        "user_id": "user-mock-1",
                        "handle": "mockuser",
                        "tier": "new",
                        "remaining_credits_today": 4000,
                        "allowance_credits": 4000,
                        "remaining_usd_today": 0.4,
                        "cap_usd_today": 0.4,
                        "credit_usd": 0
                    }))
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let started = start_login_at(&origin).await.unwrap();
        assert_eq!(started.confirm_code, "U4SP-8HJS");
        assert!(started.auth_url.contains("/connect#t=abc"));

        let (token, used_origin) = complete_login(&started.login_id).await.unwrap();
        assert_eq!(token, "mock.jwt.token");
        assert_eq!(used_origin, origin);
        assert!(poll_calls.load(Ordering::SeqCst) >= 2);

        let me = fetch_me(&origin, &token).await.unwrap();
        assert_eq!(me.handle.as_deref(), Some("mockuser"));
        assert_eq!(me.remaining_credits_today, Some(4000.0));
        server.abort();
    }
}
