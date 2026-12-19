//! Targeted Google reauthorization. Independent of the Add Account flow:
//! a callback can only renew the account selected before the browser opened.
use super::{account, account_service::oauth_token_data, oauth, oauth_server};
use crate::models::{token::AICODE_SCOPE, TokenData};
use crate::proxy::proxy_pool::{validate_add_account_proxy_options, AddAccountProxyOptions};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

type Code = Result<String, String>;
type Outcome = Result<(), &'static str>;

#[derive(Serialize)]
pub struct Start {
    pub ticket: String,
    pub url: String,
}

// Only the initiating UI knows the ticket. The OAuth state is a distinct
// value and must never double as the authorization to cancel or poll.
struct Pending {
    ticket: String,
    state: String,
    web_tx: Option<mpsc::Sender<Code>>,
    stop_listener: watch::Sender<bool>,
    phase: Phase,
}

enum Phase {
    Waiting,
    Saving,
    Finished(Outcome),
}

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = self.stop_listener.send(true);
    }
}

static FLOW: Mutex<Option<Pending>> = Mutex::new(None);

struct Target {
    id: String,
    email: String,
    previous_grant: [u8; 32],
    client: String,
    proxy: AddAccountProxyOptions,
    requires_cloud: bool,
}

const CLOUD: &str = "https://www.googleapis.com/auth/cloud-platform";

fn contains_scope(scope: &str, expected: &str) -> bool {
    scope.split_whitespace().any(|s| s == expected)
}

impl Target {
    fn load(id: &str) -> Result<Self, &'static str> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("changed");
        }
        let index = account::load_account_index().map_err(|_| "storage")?;
        let summary = index
            .accounts
            .iter()
            .find(|a| a.id == id)
            .ok_or("changed")?;
        let a = account::load_account(id).map_err(|_| "changed")?;
        if a.id != id || a.email.trim().is_empty() || !a.email.eq_ignore_ascii_case(&summary.email)
        {
            return Err("changed");
        }
        if !a.token.can_offer_aicode_reauth() {
            return Err("not_needed");
        }
        let client = match a.token.oauth_client_key.as_deref().map(str::trim) {
            None | Some("") | Some(oauth::BUILTIN_PERSONAL_CLIENT_KEY) => {
                oauth::BUILTIN_ENTERPRISE_CLIENT_KEY
            }
            Some(key) => key,
        };
        Ok(Self {
            id: a.id,
            email: a.email,
            previous_grant: Sha256::digest(a.token.refresh_token.as_bytes()).into(),
            client: client.to_string(),
            proxy: AddAccountProxyOptions {
                proxy_id: a.proxy_id,
                strict_proxy: false,
            },
            requires_cloud: contains_scope(
                a.token.granted_scope.as_deref().unwrap_or_default(),
                CLOUD,
            ),
        })
    }

    fn url(&self, redirect: &str, state: &str, verifier: &str) -> Result<String, &'static str> {
        let (url, _) = oauth::get_auth_url_with_client(redirect, state, Some(&self.client))
            .map_err(|_| "client")?;
        let mut url = url::Url::parse(&url).map_err(|_| "client")?;
        url.query_pairs_mut()
            .append_pair("login_hint", self.email.trim())
            .append_pair(
                "code_challenge",
                &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)),
            )
            .append_pair("code_challenge_method", "S256");
        Ok(url.into())
    }

    fn validate(
        &self,
        response: &oauth::TokenResponse,
        email: &str,
    ) -> Result<TokenData, &'static str> {
        if !self.email.trim().eq_ignore_ascii_case(email.trim()) {
            return Err("wrong_account");
        }
        let refresh = response
            .refresh_token
            .as_ref()
            .filter(|r| !r.trim().is_empty())
            .ok_or("no_refresh")?;
        let scope = response.scope.as_deref().unwrap_or_default();
        if !contains_scope(scope, AICODE_SCOPE)
            || (self.requires_cloud && !contains_scope(scope, CLOUD))
        {
            return Err("missing_scope");
        }
        if response.access_token.trim().is_empty() || response.expires_in <= 0 {
            return Err("exchange");
        }
        Ok(oauth_token_data(
            response,
            refresh.clone(),
            self.email.clone(),
            None,
        ))
    }

    async fn exchange(
        &self,
        code: &str,
        redirect: &str,
        verifier: &str,
    ) -> Result<TokenData, &'static str> {
        let mut response =
            oauth::exchange_reauth_code(code, redirect, &self.client, &self.proxy, verifier)
                .await
                .map_err(|_| "exchange")?;
        let info = oauth::get_user_info_with_options(
            &response.access_token,
            Some(&self.id),
            Some(&self.proxy),
        )
        .await
        .map_err(|_| "identity")?;
        if response
            .scope
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        {
            response.scope = oauth::fetch_token_scope(&response.access_token, Some(&self.id))
                .await
                .map_err(|_| "missing_scope")?;
        }
        self.validate(&response, &info.email)
    }

    fn save(&self, token: &TokenData) -> Outcome {
        account::replace_reauthorized_token(&self.id, &self.email, &self.previous_grant, token)
            .map_err(|err| {
                if err == "changed" {
                    "changed"
                } else {
                    "storage"
                }
            })?;
        crate::proxy::server::trigger_account_reload(&self.id);
        Ok(())
    }
}

/// The desktop uses an ephemeral local listener. The web UI uses the server's
/// existing, registered /auth/callback URL with the same state and PKCE checks.
pub async fn prepare(
    account_id: &str,
    web_redirect: impl FnOnce(&str) -> Option<String>,
) -> Result<Start, &'static str> {
    let id = account_id.to_owned();
    let mut target = tokio::task::spawn_blocking(move || Target::load(&id))
        .await
        .map_err(|_| "storage")??;
    target.proxy.proxy_id = validate_add_account_proxy_options(&target.proxy)
        .await
        .map_err(|_| "proxy")?;
    let (redirect, listener) = match web_redirect(&target.client) {
        Some(uri) => (uri, None),
        None => {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|_| "listener")?;
            let address = listener.local_addr().map_err(|_| "listener")?;
            (format!("http://{address}/oauth-callback"), Some(listener))
        }
    };
    let state = Uuid::new_v4().to_string();
    let ticket = Uuid::new_v4().to_string();
    let verifier = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let url = target.url(&redirect, &state, &verifier)?;
    let (tx, mut rx) = mpsc::channel(1);
    let (stop_listener, stop_rx) = watch::channel(false);
    {
        let mut slot = FLOW.lock().map_err(|_| "busy")?;
        if slot
            .as_ref()
            .is_some_and(|p| !matches!(p.phase, Phase::Finished(_)))
        {
            return Err("busy");
        }
        *slot = Some(Pending {
            ticket: ticket.clone(),
            state: state.clone(),
            web_tx: listener.is_none().then(|| tx.clone()),
            stop_listener: stop_listener.clone(),
            phase: Phase::Waiting,
        });
    }
    if let Some(listener) = listener {
        tokio::spawn(oauth_server::serve_oauth_callback_listener(
            listener,
            state,
            tx,
            stop_listener,
            stop_rx,
            None,
            "reauth",
        ));
    }
    let job = ticket.clone();
    tokio::spawn(async move {
        let result =
            match tokio::time::timeout(oauth_server::OAUTH_LISTENER_TIMEOUT, rx.recv()).await {
                Ok(Some(Ok(code))) if !code.is_empty() => tokio::time::timeout(
                    Duration::from_secs(100),
                    target.exchange(&code, &redirect, &verifier),
                )
                .await
                .unwrap_or(Err("exchange")),
                Ok(Some(Err(err))) if err.contains("access_denied") => Err("denied"),
                Ok(Some(Err(err))) if !err.contains("timed out") => Err("exchange"),
                _ => Err("expired"),
            };
        let _ = tokio::task::spawn_blocking(move || finish(&job, &target, result)).await;
    });
    Ok(Start { ticket, url })
}

// Claim the write only after the network requests have finished. Cancellation
// or a newer ticket wins before this point. No flow lock is held over I/O.
fn finish(ticket: &str, target: &Target, result: Result<TokenData, &'static str>) {
    {
        let mut slot = FLOW.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = slot
            .as_mut()
            .filter(|f| f.ticket == ticket && matches!(f.phase, Phase::Waiting))
        else {
            return;
        };
        active.phase = Phase::Saving;
    }
    let outcome = result.and_then(|token| target.save(&token));
    let mut slot = FLOW.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(active) = slot.as_mut().filter(|f| f.ticket == ticket) {
        active.phase = Phase::Finished(outcome);
    }
}

pub fn check(ticket: &str, cancel: bool) -> &'static str {
    let mut slot = FLOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(active) = slot.as_ref().filter(|f| f.ticket == ticket) else {
        return "expired";
    };
    match active.phase {
        Phase::Waiting if cancel => {
            *slot = None;
            "cancelled"
        }
        Phase::Waiting | Phase::Saving => "pending",
        Phase::Finished(Ok(())) => "done",
        Phase::Finished(Err(reason)) => reason,
    }
}

/// A mismatched, missing or already consumed state cannot signal this receiver.
/// A desktop flow never accepts responses via the web route.
pub fn web_callback(state: Option<&str>, code: Option<&str>, denied: bool) -> Option<bool> {
    let state = state.filter(|s| !s.trim().is_empty())?;
    let mut slot = FLOW.lock().ok()?;
    let flow = slot
        .as_mut()
        .filter(|f| f.state == state && matches!(f.phase, Phase::Waiting))?;
    let tx = flow.web_tx.as_ref()?;
    let message = if denied {
        Err("access_denied".to_string())
    } else {
        Ok(code.filter(|c| !c.trim().is_empty())?.to_string())
    };
    let sent = tx.try_send(message).is_ok();
    flow.web_tx = None;
    Some(sent && !denied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::config::TestDataDirGuard;
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn fixture() -> crate::models::Account {
        let email = format!("reauth+{}@example.invalid", Uuid::new_v4());
        let token = TokenData::new(
            "old".into(),
            "original".into(),
            3600,
            Some(email.clone()),
            Some("original-project".into()),
            Some("original-session".into()),
            false,
            Some("old-id".into()),
        )
        .with_granted_scope(Some(CLOUD.into()));
        account::upsert_account(email, Some("Keep this".into()), token).unwrap()
    }

    fn response() -> oauth::TokenResponse {
        oauth::TokenResponse {
            access_token: "new".into(),
            expires_in: 3600,
            token_type: "Bearer".into(),
            refresh_token: Some("renewed".into()),
            id_token: None,
            scope: Some(format!("{CLOUD} {AICODE_SCOPE}")),
            oauth_client_key: Some(oauth::BUILTIN_ENTERPRISE_CLIENT_KEY.into()),
        }
    }

    fn params(start: &Start) -> HashMap<String, String> {
        url::Url::parse(&start.url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    #[test]
    fn reauth_checks_identity_and_scope_before_writing() {
        let _sandbox = TestDataDirGuard::new("reauth_identity");
        let a = fixture();
        let target = Target::load(&a.id).unwrap();
        let mut r = response();
        assert_eq!(
            target.validate(&r, "other@example.invalid").unwrap_err(),
            "wrong_account"
        );
        r.scope = Some(CLOUD.into());
        assert_eq!(target.validate(&r, &a.email).unwrap_err(), "missing_scope");
        r.scope = Some(AICODE_SCOPE.into());
        assert_eq!(target.validate(&r, &a.email).unwrap_err(), "missing_scope");
        r.scope = None;
        assert_eq!(target.validate(&r, &a.email).unwrap_err(), "missing_scope");
        r.refresh_token = None;
        assert_eq!(target.validate(&r, &a.email).unwrap_err(), "no_refresh");
        assert_eq!(
            account::load_account(&a.id).unwrap().token.refresh_token,
            "original"
        );
        assert!(Target::load("../invalid").is_err());
        account::delete_account(&a.id).unwrap();
    }

    #[test]
    fn reauth_keeps_the_existing_account_and_rejects_stale_writes() {
        let _sandbox = TestDataDirGuard::new("reauth_stale");
        let a = fixture();
        let target = Target::load(&a.id).unwrap();
        let path = account::get_accounts_dir()
            .unwrap()
            .join(format!("{}.json", a.id));
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        json["other_client"] = serde_json::json!({"keep": true});
        json["custom_label"] = serde_json::json!("example");
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let replacement = target
            .validate(&response(), &a.email.to_uppercase())
            .unwrap();
        target.save(&replacement).unwrap();
        let loaded = account::load_account(&a.id).unwrap();
        assert_eq!(a.id, loaded.id);
        assert_eq!(loaded.custom_label.as_deref(), Some("example"));
        assert_eq!(loaded.token.project_id, a.token.project_id);
        assert_eq!(loaded.token.session_id, a.token.session_id);
        assert_eq!(loaded.token.refresh_token, "renewed");
        assert!(loaded.token.id_token.is_none());
        assert!(!loaded.token.can_offer_aicode_reauth());
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(json["other_client"]["keep"], true);
        assert_eq!(Target::load(&a.id).err(), Some("not_needed"));
        let mut concurrent = loaded;
        concurrent.token.granted_scope = Some(CLOUD.into());
        account::save_account(&concurrent).unwrap();
        assert_eq!(target.save(&replacement), Err("changed"));
        account::delete_account(&a.id).unwrap();
        assert_eq!(target.save(&replacement), Err("changed"));
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn reauth_web_flow_is_bound_to_one_ticket_and_one_account() {
        let _sandbox = TestDataDirGuard::new("reauth_web");
        tokio::time::timeout(Duration::from_secs(8), async {
            let a = fixture();
            let target = Target::load(&a.id).unwrap();
            let web = |_: &str| Some("http://localhost:8045/auth/callback".to_string());
            let first = prepare(&a.id, web).await.unwrap();
            let q = params(&first);
            assert_eq!(q["login_hint"], a.email);
            assert_ne!(first.ticket, q["state"]);
            assert!(contains_scope(&q["scope"], AICODE_SCOPE));
            assert_eq!(q["prompt"], "consent");
            assert_eq!(q["code_challenge_method"], "S256");
            assert_eq!(q["code_challenge"].len(), 43);
            assert!(!q.contains_key("code_verifier"));
            assert_eq!(prepare(&a.id, web).await.err(), Some("busy"));
            assert_eq!(check(&q["state"], true), "expired");
            assert_eq!(web_callback(None, None, true), None);
            assert_eq!(web_callback(Some("wrong"), None, true), None);
            assert_eq!(check(&first.ticket, false), "pending");
            assert_eq!(check(&first.ticket, true), "cancelled");
            let next = prepare(&a.id, web).await.unwrap();
            let q2 = params(&next);
            assert_ne!(q2["state"], q["state"]);
            assert_ne!(q2["code_challenge"], q["code_challenge"]);
            assert_eq!(web_callback(Some(&q["state"]), None, true), None);
            finish(
                &first.ticket,
                &target,
                target.validate(&response(), &a.email),
            );
            assert!(account::load_account(&a.id)
                .unwrap()
                .token
                .can_offer_aicode_reauth());
            assert_eq!(check(&next.ticket, false), "pending");
            assert_eq!(web_callback(Some(&q2["state"]), None, true), Some(false));
            while check(&next.ticket, false) == "pending" {
                tokio::task::yield_now().await;
            }
            assert_eq!(check(&next.ticket, false), "denied");
            let final_attempt = prepare(&a.id, web).await.unwrap();
            finish(
                &final_attempt.ticket,
                &target,
                target.validate(&response(), &a.email),
            );
            assert_eq!(check(&final_attempt.ticket, false), "done");
            assert!(!account::load_account(&a.id)
                .unwrap()
                .token
                .can_offer_aicode_reauth());
            account::delete_account(&a.id).unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn reauth_desktop_callback_validates_state_and_handles_denial() {
        let _sandbox = TestDataDirGuard::new("reauth_desktop");
        tokio::time::timeout(Duration::from_secs(8), async {
            let a = fixture();
            let login = prepare(&a.id, |_| None).await.unwrap();
            let q = params(&login);
            let redirect = url::Url::parse(&q["redirect_uri"]).unwrap();
            assert_eq!(redirect.host_str(), Some("127.0.0.1"));
            assert_eq!(web_callback(Some(&q["state"]), None, true), None);
            for state in ["unrelated", &q["state"]] {
                let addr = ("127.0.0.1", redirect.port().unwrap());
                let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
                let request = format!(
                    "GET /oauth-callback?error=access_denied&state={state} HTTP/1.1\r\n\
                     Host: localhost\r\n\r\n"
                );
                stream.write_all(request.as_bytes()).await.unwrap();
                let expected = b"HTTP/1.1 400 Bad Request";
                let mut reply = vec![0; expected.len()];
                stream.read_exact(&mut reply).await.unwrap();
                assert_eq!(&reply, expected);
                if state == "unrelated" {
                    assert_eq!(check(&login.ticket, false), "pending");
                }
            }
            while check(&login.ticket, false) == "pending" {
                tokio::task::yield_now().await;
            }
            assert_eq!(check(&login.ticket, false), "denied");
            let retry = prepare(&a.id, |_| None).await.unwrap();
            assert_eq!(check(&retry.ticket, true), "cancelled");
            assert_eq!(check(&retry.ticket, false), "expired");
            assert!(account::load_account(&a.id)
                .unwrap()
                .token
                .can_offer_aicode_reauth());
            account::delete_account(&a.id).unwrap();
        })
        .await
        .unwrap();
    }
}
