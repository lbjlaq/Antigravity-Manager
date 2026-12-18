//! Local account pool for WorkBuddy AI (`https://www.workbuddy.ai`).

pub mod format;
pub mod oauth;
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

const MODEL_PREFIX: &str = "workbuddy-";

pub(crate) use format::CatalogModel;
pub use oauth::OAuthStartResponse;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub id: String,
    pub email: String,
    pub nickname: Option<String>,
    pub uid: Option<String>,
    pub enterprise_id: Option<String>,
    pub enterprise_name: Option<String>,
    pub domain: Option<String>,
    pub plan: Option<String>,
    pub enabled: bool,
    pub requires_reauth: bool,
    pub expires_at: Option<i64>,
}

impl From<&format::Account> for AccountView {
    fn from(account: &format::Account) -> Self {
        Self {
            id: account.key.clone(),
            email: account.record.email.clone(),
            nickname: account.record.nickname.clone(),
            uid: account.record.uid.clone(),
            enterprise_id: account.record.enterprise_id.clone(),
            enterprise_name: account.record.enterprise_name.clone(),
            domain: Some(account.record.effective_domain()),
            plan: account.record.plan_type.clone(),
            enabled: account.enabled,
            requires_reauth: account.record.requires_reauth,
            expires_at: account.record.expires_at_secs(),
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
    serde_json::from_str(include_str!("../../../resources/workbuddy-models.json"))
        .expect("bundled WorkBuddy AI model catalogue")
});

pub(crate) fn models() -> &'static [CatalogModel] {
    &CATALOG
}

impl CatalogModel {
    pub(crate) fn alias(&self) -> String {
        format!("{MODEL_PREFIX}{}", self.slug)
    }
}

pub(crate) fn model_slug(alias: &str) -> Option<&str> {
    if !alias.get(..MODEL_PREFIX.len())?.eq_ignore_ascii_case(MODEL_PREFIX) {
        return None;
    }
    let slug = &alias[MODEL_PREFIX.len()..];
    if slug.is_empty()
        || slug.len() > 100
        || !slug
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
    {
        return None;
    }
    Some(slug)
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
    for model in CATALOG.iter() {
        if seen.insert(model.slug.to_ascii_lowercase()) {
            merged.push(model.clone());
        }
    }
    merged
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

pub(crate) fn candidate_ids() -> Result<Vec<String>, String> {
    Ok(store::read()?
        .into_iter()
        .filter(|account| account.enabled && !account.record.requires_reauth)
        .map(|account| account.key)
        .collect())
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
    candidate_ids()
        .map(|ids| !ids.is_empty())
        .unwrap_or(false)
}

pub(crate) fn account_label(id: &str) -> Option<String> {
    let accounts = store::read().ok()?;
    let account = accounts.into_iter().find(|account| account.key == id)?;
    let email = account.record.email.trim();
    if !email.is_empty() {
        return Some(email.to_owned());
    }
    if let Some(nickname) = account
        .record
        .nickname
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        return Some(nickname.to_owned());
    }
    if let Some(uid) = account
        .record
        .uid
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        return Some(uid.to_owned());
    }
    Some(account.key)
}

pub fn list_accounts() -> Result<Vec<AccountView>, String> {
    Ok(store::read()?.iter().map(AccountView::from).collect())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub imported: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub rejected: Vec<String>,
}

async fn upsert_accounts(accounts: Vec<format::Account>, rejected: Vec<String>) -> Result<ImportResult, String> {
    let mut result = ImportResult {
        imported: 0,
        updated: 0,
        unchanged: 0,
        rejected,
    };
    if accounts.is_empty() {
        return Ok(result);
    }
    let mut store = store::Locked::open().await?;
    for account in accounts {
        if let Some(existing) = store.accounts.iter_mut().find(|item| item.key == account.key) {
            if account.record.can_replace(&existing.record) {
                existing.record = account.record;
                existing.enabled = true;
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

pub async fn import_accounts(json_content: &str) -> Result<ImportResult, String> {
    let (accounts, rejected) = format::parse(json_content)?;
    upsert_accounts(accounts, rejected).await
}

pub async fn add_account_with_token(access_token: &str) -> Result<AccountView, String> {
    let session = oauth::session_from_access_token(access_token.trim()).await?;
    let account = format::account_from_session(&session).map_err(str::to_string)?;
    let key = account.key.clone();
    upsert_accounts(vec![account], Vec::new()).await?;
    store::read()?
        .iter()
        .find(|item| item.key == key)
        .map(AccountView::from)
        .ok_or_else(|| "WorkBuddy account could not be loaded after save".to_string())
}

pub async fn oauth_login_start() -> Result<OAuthStartResponse, String> {
    oauth::start().await
}

pub async fn oauth_login_complete(login_id: &str) -> Result<AccountView, String> {
    let session = oauth::complete(&login_id).await?;
    let account = format::account_from_session(&session).map_err(str::to_string)?;
    let key = account.key.clone();
    upsert_accounts(vec![account], Vec::new()).await?;
    store::read()?
        .iter()
        .find(|item| item.key == key)
        .map(AccountView::from)
        .ok_or_else(|| "WorkBuddy account could not be loaded after login".to_string())
}

pub fn oauth_login_cancel(login_id: Option<&str>) -> Result<(), String> {
    oauth::cancel(login_id)
}

async fn fetch_account_models(cred: &Credential) -> Result<Vec<CatalogModel>, String> {
    let scope = cred
        .enterprise_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("personal");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| "Could not create WorkBuddy model catalog client".to_string())?;
    let url = format!(
        "https://{}/console/enterprises/{}/models",
        cred.domain,
        url::form_urlencoded::byte_serialize(scope.as_bytes()).collect::<String>()
    );
    let mut request = client
        .get(url)
        .bearer_auth(&cred.access_token)
        .header("Accept", "application/json")
        .header("Accept-Language", "en")
        .header("X-Domain", &cred.domain);
    if let Some(uid) = cred.uid.as_deref().filter(|s| !s.is_empty()) {
        request = request.header("X-User-Id", uid);
    }
    if let Some(eid) = cred.enterprise_id.as_deref().filter(|s| !s.is_empty()) {
        request = request
            .header("X-Enterprise-Id", eid)
            .header("X-Tenant-Id", eid);
    }
    let response = request
        .send()
        .await
        .map_err(|_| "Could not reach WorkBuddy AI to fetch models".to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "WorkBuddy AI rejected model catalog request (HTTP {})",
            response.status().as_u16()
        ));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|_| "Invalid JSON in WorkBuddy model catalog response".to_string())?;
    let data = payload
        .get("data")
        .filter(|v| v.is_object())
        .unwrap_or(&payload);
    let mut fetched = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in data
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let tags_non_chat = entry
            .get("tags")
            .and_then(Value::as_array)
            .is_some_and(|tags| {
                tags.iter().filter_map(Value::as_str).any(|t| {
                    matches!(
                        t,
                        "text-to-image" | "image-to-image" | "text-to-video" | "image-to-video"
                    )
                })
            });
        if tags_non_chat {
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
            .get("name")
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
    let records: Vec<_> = accounts
        .iter()
        .filter(|account| ids.is_empty() || ids.contains(&account.key))
        .map(|account| &account.record)
        .collect();
    serde_json::to_string_pretty(&records)
        .map_err(|_| "Could not export WorkBuddy accounts".into())
}

pub async fn set_enabled(id: &str, enabled: bool) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let account = store
        .accounts
        .iter_mut()
        .find(|account| account.key == id)
        .ok_or("WorkBuddy account not found")?;
    account.enabled = enabled;
    store.save()
}

pub async fn remove_account(id: &str) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let index = store
        .accounts
        .iter()
        .position(|account| account.key == id)
        .ok_or("WorkBuddy account not found")?;
    store.accounts.remove(index);
    store.save()
}

#[derive(Clone)]
pub(crate) struct Credential {
    pub access_token: String,
    pub domain: String,
    pub uid: Option<String>,
    pub enterprise_id: Option<String>,
}

#[derive(Debug)]
pub(crate) struct CredentialError {
    pub status: u16,
    pub message: String,
}

impl CredentialError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

pub(crate) async fn credential(
    id: String,
    refresh_if: Option<String>,
) -> Result<Credential, CredentialError> {
    tokio::spawn(prepare_credential(id, refresh_if))
        .await
        .map_err(|_| CredentialError::new(503, "WorkBuddy credential preparation was interrupted"))?
}

async fn prepare_credential(
    id: String,
    refresh_if: Option<String>,
) -> Result<Credential, CredentialError> {
    let mut store = store::Locked::open()
        .await
        .map_err(|error| CredentialError::new(503, error))?;
    let account = store
        .accounts
        .iter_mut()
        .find(|account| account.key == id && account.enabled)
        .ok_or_else(|| CredentialError::new(401, "The WorkBuddy account is disabled or missing"))?;
    let record = &mut account.record;
    if record.requires_reauth {
        return Err(CredentialError::new(
            401,
            "Re-login or import a fresh export for this WorkBuddy account",
        ));
    }
    let now = chrono::Utc::now().timestamp();
    let expiration = record.expires_at_secs();
    let forced = refresh_if
        .as_deref()
        .is_some_and(|token| record.access_matches(token));
    let needs_refresh = forced
        || (expiration.is_some_and(|time| time <= now + 60) && record.refresh_token.is_some());
    if !needs_refresh && expiration.is_some_and(|time| time <= now) {
        return Err(CredentialError::new(
            401,
            "This WorkBuddy access token has expired. Please re-login",
        ));
    }
    if needs_refresh {
        let Some(refresh_token) = record.refresh_token.as_deref() else {
            return Err(CredentialError::new(
                401,
                "WorkBuddy credentials expired and no refresh token is stored",
            ));
        };
        let domain = record.effective_domain();
        match oauth::refresh_oauth_token(&record.access_token, refresh_token, &domain).await {
            Ok(tokens) => {
                record
                    .accept_refresh(
                        tokens.access_token,
                        tokens.refresh_token,
                        tokens.expires_at_secs,
                        tokens.domain,
                    )
                    .map_err(|error| CredentialError::new(502, error))?;
            }
            Err(oauth::RefreshError { terminal: true, .. }) => {
                record.requires_reauth = true;
                store
                    .save()
                    .map_err(|error| CredentialError::new(503, error))?;
                return Err(CredentialError::new(
                    401,
                    "WorkBuddy rejected the refresh token. Please re-login",
                ));
            }
            Err(error) if !forced && expiration.is_some_and(|time| time > now) => {
                let _ = error;
                return Ok(Credential {
                    access_token: record.access_token.clone(),
                    domain: record.effective_domain(),
                    uid: record.uid.clone(),
                    enterprise_id: record.enterprise_id.clone(),
                });
            }
            Err(error) => return Err(CredentialError::new(503, error.message)),
        }
    }
    let cred = Credential {
        access_token: record.access_token.clone(),
        domain: record.effective_domain(),
        uid: record.uid.clone(),
        enterprise_id: record.enterprise_id.clone(),
    };
    if needs_refresh {
        store
            .save()
            .map_err(|error| CredentialError::new(503, error))?;
    }
    Ok(cred)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportRequest {
    json_content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenImportRequest {
    access_token: String,
}

#[derive(Deserialize)]
struct ExportRequest {
    #[serde(default)]
    ids: Vec<String>,
}

#[derive(Deserialize)]
struct EnabledRequest {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthCompleteRequest {
    login_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthCancelRequest {
    login_id: Option<String>,
}

fn error(message: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": message })))
}

pub(crate) fn admin_routes() -> Router<crate::proxy::server::AppState> {
    Router::new()
        .route("/workbuddy/models", get(|| async { Json(list_models()) }))
        .route(
            "/workbuddy/models/refresh",
            post(|| async { refresh_models().await.map(Json).map_err(error) }),
        )
        .route(
            "/workbuddy/accounts",
            get(|| async { list_accounts().map(Json).map_err(error) }),
        )
        .route(
            "/workbuddy/accounts/import",
            post(|Json(request): Json<ImportRequest>| async move {
                import_accounts(&request.json_content)
                    .await
                    .map(Json)
                    .map_err(error)
            }),
        )
        .route(
            "/workbuddy/accounts/token",
            post(|Json(request): Json<TokenImportRequest>| async move {
                add_account_with_token(&request.access_token)
                    .await
                    .map(Json)
                    .map_err(error)
            }),
        )
        .route(
            "/workbuddy/accounts/export",
            post(|Json(request): Json<ExportRequest>| async move {
                export_accounts(&request.ids)
                    .map(|content| ([(header::CACHE_CONTROL, "no-store")], Json(content)))
                    .map_err(error)
            }),
        )
        .route(
            "/workbuddy/accounts/:id",
            patch(
                |Path(id): Path<String>, Json(request): Json<EnabledRequest>| async move {
                    set_enabled(&id, request.enabled)
                        .await
                        .map(Json)
                        .map_err(error)
                },
            )
            .delete(|Path(id): Path<String>| async move {
                remove_account(&id).await.map(Json).map_err(error)
            }),
        )
        .route(
            "/workbuddy/oauth/start",
            post(|| async { oauth_login_start().await.map(Json).map_err(error) }),
        )
        .route(
            "/workbuddy/oauth/complete",
            post(|Json(request): Json<OAuthCompleteRequest>| async move {
                oauth_login_complete(&request.login_id)
                    .await
                    .map(Json)
                    .map_err(error)
            }),
        )
        .route(
            "/workbuddy/oauth/cancel",
            post(|Json(request): Json<OAuthCancelRequest>| async move {
                oauth_login_cancel(request.login_id.as_deref())
                    .map(Json)
                    .map_err(error)
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_slug_accepts_workbuddy_aliases() {
        assert_eq!(
            model_slug("workbuddy-deepseek-v4.1-flash"),
            Some("deepseek-v4.1-flash")
        );
        assert_eq!(model_slug("WORKBUDDY-hy4flash-free"), Some("hy4flash-free"));
        assert_eq!(model_slug("codex-gpt-6.2-sol"), None);
        assert_eq!(model_slug("workbuddy-"), None);
        assert_eq!(model_slug("workbuddy-bad model"), None);
    }

    #[test]
    fn published_models_include_deepseek_v4_1_flash() {
        let items = models();
        assert!(items.iter().any(|m| m.slug == "deepseek-v4.1-flash"));
        assert!(items.iter().any(|m| m.alias() == "workbuddy-deepseek-v4.1-flash"));
    }
}
