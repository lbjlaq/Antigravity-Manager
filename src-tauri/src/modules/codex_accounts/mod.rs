//! Local account pool for Codex credentials imported from Cockpit Tools.

mod format;
mod store;

use axum::{
    extract::Path,
    http::{header, StatusCode},
    routing::{get, patch, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{sync::LazyLock, time::Duration};

const MODEL_PREFIX: &str = "codex-";
const TOKEN_ENDPOINT: &str = "https://auth.openai.com/oauth/token";
const MODELS_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/models?client_version=0.166.0";
const CLIENT_USER_AGENT: &str =
    "codex-tui/0.166.0 (Mac OS 26.5.0; arm64) iTerm.app/3.6.10 (codex-tui; 0.166.0)";
const CLIENT_ORIGINATOR: &str = "codex-tui";
// Public OAuth client used to refresh the credentials from a native Codex export.
// See jlcodes99/cockpit-tools@0f25d63 crates/cockpit-core/src/modules/codex_oauth.rs.
const NATIVE_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

pub(crate) use format::CatalogModel;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    id: String,
    email: String,
    workspace: Option<String>,
    name: Option<String>,
    plan: Option<String>,
    enabled: bool,
    requires_reauth: bool,
    expires_at: Option<i64>,
}

impl From<&format::Account> for AccountView {
    fn from(account: &format::Account) -> Self {
        Self {
            id: account.key.clone(),
            email: account.record.email.clone(),
            workspace: account.record.account_id.clone(),
            name: account.record.account_name.clone(),
            plan: account.record.plan_type.clone(),
            enabled: account.enabled,
            requires_reauth: account.record.requires_reauth,
            expires_at: account.record.expires_at(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelView {
    pub alias: String,
    pub slug: String,
    pub display_name: String,
}

static CATALOG: LazyLock<Vec<CatalogModel>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../resources/codex-models.json"))
        .expect("bundled Cockpit Codex model catalogue")
});

pub(crate) fn models() -> &'static [CatalogModel] {
    &CATALOG
}

pub(crate) fn published_models() -> Vec<CatalogModel> {
    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    if let Ok(accounts) = store::read() {
        for account in accounts
            .into_iter()
            .filter(|account| account.enabled && !account.record.requires_reauth)
        {
            for model in account.models {
                if seen.insert(model.slug.to_ascii_lowercase()) {
                    merged.push(model);
                }
            }
        }
    }
    if merged.is_empty() {
        CATALOG.clone()
    } else {
        merged
    }
}

pub fn list_models() -> Vec<ModelView> {
    published_models()
        .into_iter()
        .map(|model| ModelView {
            alias: model.alias(),
            slug: model.slug,
            display_name: model.display_name,
        })
        .collect()
}

pub(crate) fn model_slug(alias: &str) -> Option<&str> {
    if !alias.get(..MODEL_PREFIX.len())?.eq_ignore_ascii_case(MODEL_PREFIX) {
        return None;
    }
    let slug = &alias[MODEL_PREFIX.len()..];
    if slug.len() > 100 || !slug.get(..4)?.eq_ignore_ascii_case("gpt-")
        || !slug.bytes().all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
    {
        return None;
    }
    Some(slug)
}

impl CatalogModel {
    pub(crate) fn alias(&self) -> String {
        format!("{MODEL_PREFIX}{}", self.slug)
    }
}

pub(crate) fn candidate_ids() -> Result<Vec<String>, String> {
    Ok(store::read()?.into_iter()
        .filter(|account| account.enabled && !account.record.requires_reauth)
        .map(|account| account.key).collect())
}

pub(crate) fn candidate_ids_for_model(slug: &str) -> Result<Vec<String>, String> {
    let active: Vec<_> = store::read()?
        .into_iter()
        .filter(|account| account.enabled && !account.record.requires_reauth)
        .collect();
    let matching: Vec<String> = active
        .iter()
        .filter(|account| {
            account.models.is_empty()
                || account
                    .models
                    .iter()
                    .any(|model| model.slug.eq_ignore_ascii_case(slug))
        })
        .map(|account| account.key.clone())
        .collect();
    if matching.is_empty() {
        Ok(active.into_iter().map(|account| account.key).collect())
    } else {
        Ok(matching)
    }
}

pub(crate) fn has_available_accounts() -> bool {
    candidate_ids().map(|ids| !ids.is_empty()).unwrap_or(false)
}

pub(crate) fn account_label(id: &str) -> Option<String> {
    let accounts = store::read().ok()?;
    let account = accounts.into_iter().find(|account| account.key == id)?;
    let email = account.record.email.trim();
    if !email.is_empty() {
        return Some(email.to_owned());
    }
    if let Some(name) = account.record.account_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        return Some(name.to_owned());
    }
    Some(account.key)
}

pub fn list_accounts() -> Result<Vec<AccountView>, String> {
    Ok(store::read()?.iter().map(AccountView::from).collect())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    imported: usize,
    updated: usize,
    unchanged: usize,
    rejected: Vec<String>,
}

pub async fn import_accounts(json_content: &str) -> Result<ImportResult, String> {
    let (accounts, rejected) = format::parse(json_content)?;
    let mut result = ImportResult { imported: 0, updated: 0, unchanged: 0, rejected };
    if accounts.is_empty() {
        return Ok(result);
    }
    let mut store = store::Locked::open().await?;
    for account in accounts {
        if let Some(existing) = store.accounts.iter_mut().find(|item| item.key == account.key) {
            if account.record.can_replace(&existing.record) {
                existing.record = account.record;
                result.updated += 1;
            } else {
                result.unchanged += 1;
            }
        } else {
            store.accounts.push(account);
            result.imported += 1;
        }
    }
    if result.updated + result.imported > 0 {
        store.save()?;
        drop(store);
        let _ = refresh_models().await;
    }
    Ok(result)
}

async fn fetch_account_models(cred: &Credential) -> Result<Vec<CatalogModel>, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| "Could not create Codex model catalog client".to_string())?;
    let mut request = client
        .get(MODELS_ENDPOINT)
        .bearer_auth(&cred.access_token)
        .header("originator", CLIENT_ORIGINATOR)
        .header("user-agent", CLIENT_USER_AGENT)
        .header("accept", "application/json");
    if let Some(workspace) = cred.workspace.as_deref() {
        request = request.header("chatgpt-account-id", workspace);
    }
    let response = request
        .send()
        .await
        .map_err(|_| "Could not reach OpenAI to fetch Codex models".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "OpenAI rejected the Codex model catalog request (HTTP {})",
            response.status().as_u16()
        ));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|_| "Invalid JSON in Codex model catalog response".to_string())?;
    let mut fetched = Vec::new();
    for item in payload
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if item.get("visibility").and_then(Value::as_str) != Some("list") {
            continue;
        }
        let Some(slug) = item
            .get("slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|slug| slug.len() >= 4 && slug[..4].eq_ignore_ascii_case("gpt-"))
        else {
            continue;
        };
        let display_name = item
            .get("display_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(slug)
            .to_owned();
        fetched.push(CatalogModel {
            slug: slug.to_owned(),
            display_name,
        });
    }
    Ok(fetched)
}

pub async fn refresh_models() -> Result<Vec<ModelView>, String> {
    let ids = candidate_ids()?;
    let mut updates = Vec::new();
    for id in ids {
        let Ok(cred) = credential(id.clone(), None).await else {
            continue;
        };
        if let Ok(fetched) = fetch_account_models(&cred).await {
            if !fetched.is_empty() {
                updates.push((id, fetched));
            }
        }
    }
    if !updates.is_empty() {
        let mut store = store::Locked::open().await?;
        for (id, models) in updates {
            if let Some(account) = store.accounts.iter_mut().find(|account| account.key == id) {
                account.models = models;
            }
        }
        store.save()?;
    }
    Ok(list_models())
}

pub fn export_accounts(ids: &[String]) -> Result<String, String> {
    let accounts = store::read()?;
    let records: Vec<_> = accounts.iter()
        .filter(|account| ids.is_empty() || ids.contains(&account.key))
        .map(|account| &account.record).collect();
    serde_json::to_string_pretty(&records).map_err(|_| "Could not export Codex accounts".into())
}

pub async fn set_enabled(id: &str, enabled: bool) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let account = store.accounts.iter_mut().find(|account| account.key == id)
        .ok_or("Codex account not found")?;
    account.enabled = enabled;
    store.save()
}

pub async fn remove_account(id: &str) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let index = store.accounts.iter().position(|account| account.key == id)
        .ok_or("Codex account not found")?;
    store.accounts.remove(index);
    store.save()
}

pub(crate) struct Credential {
    pub access_token: String,
    pub workspace: Option<String>,
}

#[derive(Debug)]
pub(crate) struct CredentialError {
    pub status: u16,
    pub message: String,
}

impl CredentialError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
}

pub(crate) async fn credential(id: String, refresh_if: Option<String>) -> Result<Credential, CredentialError> {
    // A rotating refresh still completes when the inference client disconnects.
    tokio::spawn(prepare_credential(id, refresh_if)).await
        .map_err(|_| CredentialError::new(503, "Codex credential preparation was interrupted"))?
}

async fn prepare_credential(id: String, refresh_if: Option<String>) -> Result<Credential, CredentialError> {
    let mut store = store::Locked::open().await
        .map_err(|error| CredentialError::new(503, error))?;
    let account = store.accounts.iter_mut().find(|account| account.key == id && account.enabled)
        .ok_or_else(|| CredentialError::new(401, "The Codex account is disabled or missing"))?;
    let record = &mut account.record;
    if record.requires_reauth {
        return Err(CredentialError::new(401, "Import a fresh export for this Codex account"));
    }
    let now = chrono::Utc::now().timestamp();
    let expiration = record.expires_at();
    let forced = refresh_if.as_deref().is_some_and(|token| record.access_matches(token));
    let needs_refresh = forced || expiration.is_some_and(|time| time <= now + 60)
        && record.tokens.refresh_token.is_some();
    if !needs_refresh && expiration.is_some_and(|time| time <= now) {
        return Err(CredentialError::new(401, "This Codex access token has expired. Import an updated export"));
    }
    if needs_refresh {
        let Some(refresh_token) = record.tokens.refresh_token.as_deref() else {
            return Err(CredentialError::new(401, "Import updated Codex credentials with a refresh token"));
        };
        match refresh(refresh_token).await {
            Ok(tokens) => {
                record.accept_refresh(tokens.access_token, tokens.id_token, tokens.refresh_token)
                    .map_err(|error| CredentialError::new(502, error))?;
            }
            Err(RefreshError { terminal: true, .. }) => {
                record.requires_reauth = true;
                store.save().map_err(|error| CredentialError::new(503, error))?;
                return Err(CredentialError::new(401, "Codex rejected the refresh token. Import an updated export"));
            }
            Err(error) if !forced && expiration.is_some_and(|time| time > now) => {
                let _ = error;
                return Ok(Credential { access_token: record.tokens.access_token.clone(), workspace: record.account_id.clone() });
            }
            Err(error) => return Err(CredentialError::new(503, error.message)),
        }
    }
    let credential = Credential { access_token: record.tokens.access_token.clone(), workspace: record.account_id.clone() };
    if needs_refresh {
        store.save().map_err(|error| CredentialError::new(503, error))?;
    }
    Ok(credential)
}

#[derive(Deserialize)]
struct Refreshed {
    access_token: String,
    id_token: Option<String>,
    refresh_token: Option<String>,
}

struct RefreshError {
    message: String,
    terminal: bool,
}

impl RefreshError {
    fn retryable(message: impl Into<String>) -> Self {
        Self { message: message.into(), terminal: false }
    }
}

async fn refresh(refresh_token: &str) -> Result<Refreshed, RefreshError> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12)).connect_timeout(Duration::from_secs(5))
        .build().map_err(|_| RefreshError::retryable("Could not create the Codex token client"))?;
    let mut response = client.post(TOKEN_ENDPOINT)
        .header("user-agent", concat!("AntigravityManager/", env!("CARGO_PKG_VERSION")))
        .json(&json!({"client_id":NATIVE_CLIENT_ID,"grant_type":"refresh_token","refresh_token":refresh_token}))
        .send().await.map_err(|_| RefreshError::retryable("Could not reach OpenAI to refresh the Codex token"))?;
    let status = response.status();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| RefreshError::retryable("Could not read the Codex refresh response"))? {
        if body.len().saturating_add(chunk.len()) > 1024 * 1024 {
            return Err(RefreshError::retryable("The Codex refresh response exceeded 1 MiB"));
        }
        body.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        let value: Value = serde_json::from_slice(&body).unwrap_or_default();
        let code = value["error"].as_str().or_else(|| value.pointer("/error/code").and_then(Value::as_str));
        return Err(RefreshError {
            message: format!("OpenAI rejected the Codex refresh request (HTTP {})", status.as_u16()),
            terminal: matches!(code, Some("invalid_grant" | "invalid_refresh_token" | "refresh_token_expired"
                | "refresh_token_invalidated" | "refresh_token_reused" | "token_expired")),
        });
    }
    serde_json::from_slice(&body).map_err(|_| RefreshError::retryable("OpenAI returned an invalid Codex refresh response"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportRequest { json_content: String }

#[derive(Deserialize)]
struct ExportRequest { #[serde(default)] ids: Vec<String> }

#[derive(Deserialize)]
struct EnabledRequest { enabled: bool }

fn error(message: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({"error":message})))
}

pub(crate) fn admin_routes() -> Router<crate::proxy::server::AppState> {
    Router::new()
        .route("/codex/models", get(|| async { Json(list_models()) }))
        .route("/codex/models/refresh", post(|| async { refresh_models().await.map(Json).map_err(error) }))
        .route("/codex/accounts", get(|| async { list_accounts().map(Json).map_err(error) }))
        .route("/codex/accounts/import", post(|Json(request): Json<ImportRequest>| async move {
            import_accounts(&request.json_content).await.map(Json).map_err(error)
        }))
        .route("/codex/accounts/export", post(|Json(request): Json<ExportRequest>| async move {
            export_accounts(&request.ids)
                .map(|content| ([(header::CACHE_CONTROL, "no-store")], Json(content)))
                .map_err(error)
        }))
        .route("/codex/accounts/:id", patch(|Path(id): Path<String>, Json(request): Json<EnabledRequest>| async move {
            set_enabled(&id, request.enabled).await.map(Json).map_err(error)
        }).delete(|Path(id): Path<String>| async move {
            remove_account(&id).await.map(Json).map_err(error)
        }))
}
