//! WorkBuddy AI OAuth flow & token management (`https://www.workbuddy.ai`).

use reqwest::{Client, RequestBuilder, StatusCode};
use serde::Serialize;
use serde_json::{json, Value};
use std::{sync::Mutex, time::Duration};
use tokio::{sync::watch, time::Instant};
use url::Url;

pub(super) const ORIGIN: &str = "https://www.workbuddy.ai";
pub(super) const HOST: &str = "www.workbuddy.ai";
const TIMEOUT: Duration = Duration::from_secs(300);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const START_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TRANSIENT_FAILURES: u8 = 3;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthStartResponse {
    pub login_id: String,
    pub verification_uri: String,
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    pub interval_seconds: u64,
}

struct PendingLogin {
    id: String,
    origin: String,
    state: String,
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
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .build()
        .map_err(|error| error.to_string())
}

fn anonymous(request: RequestBuilder) -> RequestBuilder {
    request
        .header("X-No-Authorization", "true")
        .header("X-No-User-Id", "true")
        .header("X-No-Enterprise-Id", "true")
        .header("X-No-Department-Info", "true")
}

enum RequestError {
    Transport(reqwest::Error),
    Http(StatusCode),
}

impl RequestError {
    fn transient(&self) -> bool {
        match self {
            Self::Transport(error) => {
                error.is_timeout()
                    || error.is_connect()
                    || (error.status().is_none() && (error.is_request() || error.is_body()))
            }
            Self::Http(status) => matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504),
        }
    }

    fn detail(&self) -> String {
        match self {
            Self::Transport(error) => error.to_string(),
            Self::Http(status) => format!("HTTP {status}"),
        }
    }

    fn oauth_message(&self, stage: &str) -> String {
        let detail = self.detail();
        match self {
            Self::Transport(error) if error.is_timeout() => {
                format!("WorkBuddy AI timeout at {stage}")
            }
            Self::Transport(error)
                if error.is_connect() || error.is_request() || error.is_body() =>
            {
                format!("WorkBuddy AI connection error at {stage}: {detail}")
            }
            _ => format!("WorkBuddy AI OAuth {stage}: {detail}"),
        }
    }
}

async fn request_json(request: RequestBuilder) -> Result<(StatusCode, Value), RequestError> {
    let response = request
        .send()
        .await
        .map_err(|error| RequestError::Transport(error.without_url()))?;
    let status = response.status();
    if matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
        return Err(RequestError::Http(status));
    }
    match response.json().await {
        Ok(body) => Ok((status, body)),
        Err(error) if error.is_decode() && !status.is_success() => Err(RequestError::Http(status)),
        Err(error) => Err(RequestError::Transport(error.without_url())),
    }
}

async fn oauth_get(
    request: impl Fn() -> RequestBuilder,
    _stage: &str,
) -> Result<(StatusCode, Value), RequestError> {
    for attempt in 1..=MAX_TRANSIENT_FAILURES {
        match request_json(request()).await {
            Ok(response) => return Ok(response),
            Err(error) if error.transient() && attempt < MAX_TRANSIENT_FAILURES => {
                tokio::time::sleep(POLL_INTERVAL * u32::from(attempt)).await;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}

fn data(status: StatusCode, body: &Value) -> Result<&Value, String> {
    let code = body.get("code").and_then(Value::as_i64);
    if status.is_success() && matches!(code, None | Some(0 | 200)) {
        if let Some(value) = body.get("data").filter(|value| value.is_object()) {
            return Ok(value);
        }
    }
    Err(format!(
        "WorkBuddy AI HTTP {status}, code {}",
        code.map_or_else(|| "-".into(), |value| value.to_string())
    ))
}

pub async fn start() -> Result<OAuthStartResponse, String> {
    start_at(ORIGIN).await
}

pub(super) async fn start_at(origin: &str) -> Result<OAuthStartResponse, String> {
    let origin = origin.trim_end_matches('/');
    let generation = {
        let mut login = LOGIN.lock().map_err(|error| error.to_string())?;
        login.generation += 1;
        login.generation
    };
    let client = client()?;
    let request = || {
        anonymous(
            client
                .post(format!("{origin}/v2/plugin/auth/state"))
                .query(&[("platform", "workbuddy-ai")])
                .header("X-Domain", HOST)
                .json(&json!({})),
        )
    };
    let (status, body) = tokio::time::timeout(START_REQUEST_TIMEOUT, async {
        match request_json(request()).await {
            Err(RequestError::Transport(error)) if error.is_connect() => {
                request_json(request()).await
            }
            result => result,
        }
    })
    .await
    .map_err(|_| "WORKBUDDY_AI_NETWORK_TIMEOUT".to_string())?
    .map_err(|error| error.oauth_message("auth/state"))?;

    let payload = data(status, &body)?;
    let state = payload["state"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or("WORKBUDDY_AI_MISSING_STATE")?;
    let mut url = Url::parse(
        payload["authUrl"]
            .as_str()
            .ok_or("WORKBUDDY_AI_MISSING_AUTH_URL")?,
    )
    .map_err(|error| error.to_string())?;
    if origin == ORIGIN && (url.scheme() != "https" || url.host_str() != Some(HOST)) {
        return Err("WORKBUDDY_AI_INVALID_AUTH_URL".into());
    }
    let id = uuid::Uuid::new_v4().to_string();
    url.query_pairs_mut().append_pair("loginSessionId", &id);
    let mut login = LOGIN.lock().map_err(|error| error.to_string())?;
    if login.generation != generation {
        return Err("WORKBUDDY_AI_LOGIN_CANCELLED".into());
    }
    let (cancel, _) = watch::channel(false);
    if let Some(old) = login.pending.replace(PendingLogin {
        id: id.clone(),
        origin: origin.to_string(),
        state: state.into(),
        client,
        deadline: Instant::now() + TIMEOUT,
        cancel,
        polling: false,
    }) {
        let _ = old.cancel.send(true);
    }
    Ok(OAuthStartResponse {
        login_id: id,
        verification_uri: url.to_string(),
        verification_uri_complete: Some(url.to_string()),
        expires_in: TIMEOUT.as_secs(),
        interval_seconds: POLL_INTERVAL.as_secs(),
    })
}

pub fn cancel(id: Option<&str>) -> Result<(), String> {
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
        let _ = cancel(Some(self.0));
    }
}

pub async fn complete(id: &str) -> Result<Value, String> {
    let (origin, state, client, deadline, mut cancel_rx) = {
        let mut guard = LOGIN.lock().map_err(|error| error.to_string())?;
        let pending = guard
            .pending
            .as_mut()
            .filter(|pending| pending.id == id)
            .ok_or("WORKBUDDY_AI_LOGIN_CANCELLED")?;
        if pending.polling {
            return Err("WORKBUDDY_AI_LOGIN_IN_PROGRESS".into());
        }
        pending.polling = true;
        (
            pending.origin.clone(),
            pending.state.clone(),
            pending.client.clone(),
            pending.deadline,
            pending.cancel.subscribe(),
        )
    };
    let _guard = CompletionGuard(id);
    tokio::select! {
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
        } => Err("WORKBUDDY_AI_LOGIN_CANCELLED".into()),
        result = tokio::time::timeout_at(deadline, poll_login(&client, &origin, &state)) => {
            result.map_err(|_| "WORKBUDDY_AI_LOGIN_TIMEOUT".to_string())?
        }
    }
}

fn domain_of(auth: &Value) -> &str {
    auth["domain"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(HOST)
}

fn token_of(auth: &Value) -> Result<&str, String> {
    auth["accessToken"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "WORKBUDDY_AI_MISSING_ACCESS_TOKEN".into())
}

fn normalize_auth(mut auth: Value) -> Value {
    let now = chrono::Utc::now().timestamp_millis();
    auth["lastRefreshTime"] = json!(now);
    for (absolute, relative) in [
        ("expiresAt", "expiresIn"),
        ("refreshExpiresAt", "refreshExpiresIn"),
    ] {
        if auth[absolute].is_null() {
            if let Some(seconds) = auth[relative].as_i64() {
                auth[absolute] = json!(now.saturating_add(seconds.saturating_mul(1000)));
            }
        }
    }
    auth
}

async fn poll(
    request: impl Fn() -> RequestBuilder,
    stage: &str,
    pending_code: i64,
    retry_account_auth: bool,
) -> Result<Value, String> {
    let mut retried = false;
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        let (status, body) = match oauth_get(&request, stage).await {
            Err(RequestError::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN))
                if retry_account_auth && !retried =>
            {
                retried = true;
                continue;
            }
            result => result.map_err(|error| error.oauth_message(stage))?,
        };
        if body["code"].as_i64() == Some(pending_code) {
            continue;
        }
        if retry_account_auth && !retried && matches!(status.as_u16(), 401 | 403) {
            retried = true;
            continue;
        }
        return data(status, &body).cloned();
    }
}

async fn fetch_accounts(client: &Client, origin: &str, auth: &Value) -> Result<Vec<Value>, String> {
    let access_token = token_of(auth)?;
    let (status, body) = oauth_get(
        || {
            client
                .get(format!("{origin}/v2/plugin/accounts"))
                .header("X-Domain", domain_of(auth))
                .bearer_auth(access_token)
        },
        "accounts",
    )
    .await
    .map_err(|error| error.oauth_message("accounts"))?;
    data(status, &body)?["accounts"]
        .as_array()
        .cloned()
        .ok_or_else(|| "WORKBUDDY_AI_MISSING_ACCOUNTS".into())
}

fn uid_of(account: &Value) -> Option<&str> {
    account["uid"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
}

fn same_account(left: &Value, right: &Value) -> bool {
    uid_of(left).is_some()
        && uid_of(left) == uid_of(right)
        && left["enterpriseId"].as_str().filter(|v| !v.is_empty())
            == right["enterpriseId"].as_str().filter(|v| !v.is_empty())
}

fn build_session(auth: Value, selected: Value, all_accounts: Vec<Value>) -> Result<Value, String> {
    if uid_of(&selected).is_none() {
        return Err("WORKBUDDY_AI_MISSING_ACCOUNT_ID".into());
    }
    let mut account = selected;
    let mut snapshot = all_accounts;
    if let Some(previous) = snapshot.iter().find(|item| same_account(item, &account)) {
        if let (Some(current), Some(details)) = (account.as_object_mut(), previous.as_object()) {
            for (key, value) in details {
                current.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
    } else {
        snapshot.push(account.clone());
    }
    let available: Vec<_> = snapshot
        .iter()
        .filter(|item| item["pluginEnabled"].as_bool() == Some(true))
        .cloned()
        .collect();
    Ok(json!({
        "auth": auth,
        "account": account,
        "accounts": available,
        "allAccounts": snapshot
    }))
}

async fn poll_login(client: &Client, origin: &str, state: &str) -> Result<Value, String> {
    let auth = normalize_auth(
        poll(
            || {
                anonymous(
                    client
                        .get(format!("{origin}/v2/plugin/auth/token"))
                        .query(&[("state", state)]),
                )
            },
            "auth/token",
            11217,
            false,
        )
        .await?,
    );
    let access_token = token_of(&auth)?;
    let selected = poll(
        || {
            client
                .get(format!("{origin}/v2/plugin/login/account"))
                .query(&[("state", state)])
                .bearer_auth(access_token)
                .header("X-Domain", domain_of(&auth))
                .header("X-No-User-Id", "true")
                .header("X-No-Enterprise-Id", "true")
                .header("X-No-Department-Info", "true")
        },
        "login/account",
        12151,
        true,
    )
    .await?;
    let snapshot = fetch_accounts(client, origin, &auth).await?;
    build_session(auth, selected, snapshot)
}

pub async fn session_from_access_token(access_token: &str) -> Result<Value, String> {
    session_from_access_token_at(ORIGIN, access_token).await
}

pub(super) async fn session_from_access_token_at(
    origin: &str,
    access_token: &str,
) -> Result<Value, String> {
    let access_token = access_token.trim();
    if access_token.is_empty() {
        return Err("WorkBuddy access token cannot be empty".into());
    }
    let client = client()?;
    let auth = json!({ "accessToken": access_token, "domain": HOST });
    let snapshot = fetch_accounts(&client, origin.trim_end_matches('/'), &auth).await?;
    let selected = snapshot
        .iter()
        .find(|item| item["lastLogin"].as_bool() == Some(true))
        .or_else(|| snapshot.first())
        .cloned()
        .ok_or("WORKBUDDY_AI_MISSING_ACCOUNTS")?;
    build_session(auth, selected, snapshot)
}

pub(super) struct RefreshedToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_secs: Option<i64>,
    pub domain: Option<String>,
}

pub(super) struct RefreshError {
    pub message: String,
    pub terminal: bool,
}

pub(super) async fn refresh_oauth_token(
    access_token: &str,
    refresh_token: &str,
    domain: &str,
) -> Result<RefreshedToken, RefreshError> {
    let origin = format!("https://{domain}");
    refresh_oauth_token_at(&origin, access_token, refresh_token, domain).await
}

pub(super) async fn refresh_oauth_token_at(
    origin: &str,
    access_token: &str,
    refresh_token: &str,
    domain: &str,
) -> Result<RefreshedToken, RefreshError> {
    let origin = origin.trim_end_matches('/');
    let client = client().map_err(|e| RefreshError {
        message: e,
        terminal: false,
    })?;
    let response = client
        .post(format!("{origin}/v2/plugin/auth/token/refresh"))
        .bearer_auth(access_token)
        .header("X-Domain", domain)
        .header("X-Refresh-Token", refresh_token)
        .header("X-Auth-Refresh-Source", "plugin")
        .json(&json!({}))
        .send()
        .await
        .map_err(|_| RefreshError {
            message: "Could not reach WorkBuddy AI to refresh token".into(),
            terminal: false,
        })?;
    let status = response.status();
    let body: Value = response.json().await.map_err(|_| RefreshError {
        message: "WorkBuddy AI returned an invalid refresh response".into(),
        terminal: false,
    })?;
    let code = body.get("code").and_then(Value::as_i64);
    if !status.is_success() || !matches!(code, None | Some(0 | 200)) {
        let terminal = matches!(status.as_u16(), 400 | 401 | 403)
            || matches!(code, Some(12005 | 11211 | 11212 | 401));
        return Err(RefreshError {
            message: format!(
                "WorkBuddy AI rejected token refresh (HTTP {}, code {:?})",
                status.as_u16(),
                code
            ),
            terminal,
        });
    }
    let payload = body
        .get("data")
        .filter(|v| v.is_object())
        .unwrap_or(&body);
    let normalized = normalize_auth(payload.clone());
    let new_access = normalized["accessToken"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| RefreshError {
            message: "WorkBuddy AI refresh response missing accessToken".into(),
            terminal: false,
        })?
        .to_owned();
    let new_refresh = normalized["refreshToken"]
        .as_str()
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    let expires_at_secs = normalized["expiresAt"]
        .as_i64()
        .map(super::format::normalize_unix_seconds);
    let new_domain = normalized["domain"]
        .as_str()
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    Ok(RefreshedToken {
        access_token: new_access,
        refresh_token: new_refresh,
        expires_at_secs,
        domain: new_domain,
    })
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
    async fn oauth_start_poll_and_complete_against_mock_server() {
        let token_calls = Arc::new(AtomicUsize::new(0));
        let token_calls_clone = token_calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let origin = format!("http://{addr}");
        let auth_url_origin = origin.clone();

        let app = Router::new()
            .route(
                "/v2/plugin/auth/state",
                post(move || {
                    let origin = auth_url_origin.clone();
                    async move {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "state": "state-123",
                                "authUrl": format!("{origin}/login?state=state-123")
                            }
                        }))
                    }
                }),
            )
            .route(
                "/v2/plugin/auth/token",
                get(move || {
                    let count = token_calls_clone.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if count == 0 {
                            Json(json!({"code": 11217}))
                        } else {
                            Json(json!({
                                "code": 0,
                                "data": {
                                    "accessToken": "wb-access-1",
                                    "refreshToken": "wb-refresh-1",
                                    "expiresIn": 3600,
                                    "domain": "www.workbuddy.ai"
                                }
                            }))
                        }
                    }
                }),
            )
            .route(
                "/v2/plugin/login/account",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "uid": "uid-mock-1",
                            "email": "mock@workbuddy.ai",
                            "nickname": "MockUser",
                            "editionType": "pro"
                        }
                    }))
                }),
            )
            .route(
                "/v2/plugin/accounts",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "accounts": [{
                                "uid": "uid-mock-1",
                                "email": "mock@workbuddy.ai",
                                "pluginEnabled": true,
                                "lastLogin": true
                            }]
                        }
                    }))
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let started = start_at(&origin).await.unwrap();
        assert!(started.verification_uri.contains("loginSessionId="));
        let session = complete(&started.login_id).await.unwrap();
        assert_eq!(session["auth"]["accessToken"], "wb-access-1");
        assert_eq!(session["account"]["email"], "mock@workbuddy.ai");
        assert!(token_calls.load(Ordering::SeqCst) >= 2);
        server.abort();
    }
}
