//! Local account pool for Freepi (`https://api.freepi.ai`).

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
use std::sync::LazyLock;

const MODEL_PREFIX: &str = "freepi-";

pub(crate) use format::CatalogModel;
pub use oauth::OAuthStartResponse;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub id: String,
    pub handle: Option<String>,
    pub user_id: Option<String>,
    pub issuer: String,
    pub tier: Option<String>,
    pub remaining_credits_today: Option<f64>,
    pub allowance_credits: Option<f64>,
    pub remaining_usd_today: Option<f64>,
    pub cap_usd_today: Option<f64>,
    pub credit_usd: Option<f64>,
    pub enabled: bool,
    pub requires_reauth: bool,
    pub expires_at: Option<i64>,
}

impl From<&format::Account> for AccountView {
    fn from(account: &format::Account) -> Self {
        Self {
            id: account.key.clone(),
            handle: account.record.handle.clone(),
            user_id: account.record.user_id.clone(),
            issuer: account.record.effective_issuer(),
            tier: account.record.tier.clone(),
            remaining_credits_today: account.record.remaining_credits_today,
            allowance_credits: account.record.allowance_credits,
            remaining_usd_today: account.record.remaining_usd_today,
            cap_usd_today: account.record.cap_usd_today,
            credit_usd: account.record.credit_usd,
            enabled: account.enabled,
            requires_reauth: account.record.requires_reauth,
            expires_at: account.record.expires_at,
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
    serde_json::from_str(include_str!("../../../resources/freepi-models.json"))
        .expect("bundled Freepi model catalogue")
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
    if let Some(handle) = account
        .record
        .handle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(format!("@{handle}"));
    }
    if let Some(uid) = account
        .record
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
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

async fn enrich_account(account: &mut format::Account, strict_me: bool) -> Result<(), String> {
    let issuer = account.record.effective_issuer();
    if account.record.is_inference_api() {
        let fetched = oauth::fetch_inference_models(&issuer, &account.record.token).await?;
        if !fetched.is_empty() {
            account.models = fetched;
        }
        return Ok(());
    }
    match oauth::fetch_me(&issuer, &account.record.token).await {
        Ok(me) => {
            if let Some(uid) = me.user_id {
                account.record.user_id = Some(uid);
            }
            if let Some(handle) = me.handle {
                account.record.handle = Some(handle);
            }
            if let Some(tier) = me.tier {
                account.record.tier = Some(tier);
            }
            account.record.remaining_credits_today = me.remaining_credits_today;
            account.record.allowance_credits = me.allowance_credits;
            account.record.remaining_usd_today = me.remaining_usd_today;
            account.record.cap_usd_today = me.cap_usd_today;
            account.record.credit_usd = me.credit_usd;
            account.record.requires_reauth = false;
            let new_key = format::stable_key(
                account.record.user_id.as_deref(),
                account.record.handle.as_deref(),
                &issuer,
                &account.record.token,
            );
            account.key = new_key.clone();
            account.record.id = format!("freepi_{new_key}");
        }
        Err(err) if strict_me || err.contains("401") => return Err(err),
        Err(_) => {}
    }
    if let Ok(fetched) = oauth::fetch_client_models(&issuer, &account.record.token).await {
        if !fetched.is_empty() {
            account.models = fetched;
        }
    }
    Ok(())
}

async fn upsert_accounts(
    accounts: Vec<format::Account>,
    rejected: Vec<String>,
) -> Result<ImportResult, String> {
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
    let mut dirty = false;
    for mut account in accounts {
        account.record.ensure_session_id();
        if let Some(existing) = store.accounts.iter_mut().find(|item| item.key == account.key) {
            if !existing.record.session_id.trim().is_empty() {
                account.record.session_id = existing.record.session_id.clone();
            }
            if !account.models.is_empty() {
                let changed = existing.models.len() != account.models.len()
                    || existing
                        .models
                        .iter()
                        .zip(&account.models)
                        .any(|(a, b)| a.slug != b.slug || a.display_name != b.display_name);
                if changed {
                    existing.models = account.models;
                    dirty = true;
                }
            }
            if account.record.can_replace(&existing.record) {
                existing.record = account.record;
                existing.enabled = true;
                result.updated += 1;
                dirty = true;
            } else {
                result.unchanged += 1;
            }
        } else {
            store.accounts.push(account);
            result.imported += 1;
            dirty = true;
        }
    }
    if dirty {
        store.save()?;
    }
    Ok(result)
}

pub async fn import_accounts_json(json_content: &str) -> Result<ImportResult, String> {
    let (parsed, mut rejected) = format::parse_import_json(json_content)?;
    let mut ready = Vec::with_capacity(parsed.len());
    for (idx, mut account) in parsed.into_iter().enumerate() {
        match enrich_account(&mut account, false).await {
            Ok(()) => ready.push(account),
            Err(err) => rejected.push(format!("Account {}: {err}", idx + 1)),
        }
    }
    upsert_accounts(ready, rejected).await
}

pub async fn add_account_with_token(
    token: &str,
    issuer: Option<&str>,
) -> Result<AccountView, String> {
    let trimmed = token.trim();
    if !format::valid_token(trimmed) {
        return Err("Freepi token is empty or contains invalid characters".into());
    }
    let resolved_issuer = match issuer.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => format::validate_issuer(raw)?,
        None => {
            if format::looks_like_jwt(trimmed) {
                format::DEFAULT_ISSUER.to_string()
            } else {
                format::INFERENCE_ISSUER.to_string()
            }
        }
    };
    let mut account = format::account_from_token_and_issuer(trimmed.to_owned(), resolved_issuer);
    enrich_account(&mut account, true).await?;
    let key = account.key.clone();
    upsert_accounts(vec![account], Vec::new()).await?;
    store::read()?
        .iter()
        .find(|item| item.key == key)
        .map(AccountView::from)
        .ok_or_else(|| "Freepi account could not be loaded after save".to_string())
}

pub async fn oauth_login_start() -> Result<OAuthStartResponse, String> {
    oauth::start_login().await
}

pub async fn oauth_login_complete(login_id: &str) -> Result<AccountView, String> {
    let (token, origin) = oauth::complete_login(login_id).await?;
    add_account_with_token(&token, Some(&origin)).await
}

pub fn oauth_login_cancel(login_id: Option<&str>) -> Result<(), String> {
    oauth::cancel_login(login_id)
}

pub async fn refresh_models() -> Result<Vec<ModelView>, String> {
    let snapshot = store::read()?;
    let mut updates = Vec::new();
    for account in snapshot
        .into_iter()
        .filter(|account| account.enabled && !account.record.requires_reauth)
    {
        let mut updated = account;
        if enrich_account(&mut updated, false).await.is_ok() {
            updates.push(updated);
        }
    }
    if !updates.is_empty() {
        let mut store = store::Locked::open().await?;
        for updated in updates {
            if let Some(existing) = store.accounts.iter_mut().find(|a| a.key == updated.key) {
                let preserved_session = existing.record.session_id.clone();
                existing.record = updated.record;
                if !preserved_session.trim().is_empty() {
                    existing.record.session_id = preserved_session;
                }
                if !updated.models.is_empty() {
                    existing.models = updated.models;
                }
            }
        }
        store.save()?;
    }
    Ok(list_models())
}

pub fn export_accounts_json(ids: &[String]) -> Result<String, String> {
    let accounts = store::read()?;
    let records: Vec<_> = accounts
        .iter()
        .filter(|account| ids.is_empty() || ids.contains(&account.key))
        .map(|account| &account.record)
        .collect();
    serde_json::to_string_pretty(&records)
        .map_err(|_| "Could not export Freepi accounts".into())
}

pub async fn set_account_enabled(id: &str, enabled: bool) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let account = store
        .accounts
        .iter_mut()
        .find(|account| account.key == id)
        .ok_or("Freepi account not found")?;
    account.enabled = enabled;
    store.save()
}

pub async fn remove_account(id: &str) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let index = store
        .accounts
        .iter()
        .position(|account| account.key == id)
        .ok_or("Freepi account not found")?;
    store.accounts.remove(index);
    store.save()
}

pub(crate) async fn mark_requires_reauth(id: &str) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    if let Some(account) = store.accounts.iter_mut().find(|account| account.key == id) {
        account.record.requires_reauth = true;
        store.save()?;
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Credential {
    pub id: String,
    pub token: String,
    pub issuer: String,
    pub session_id: String,
    pub label: Option<String>,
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

pub(crate) async fn resolve_credential(id: &str) -> Result<Credential, CredentialError> {
    let mut store = store::Locked::open()
        .await
        .map_err(|error| CredentialError::new(503, error))?;
    let account = store
        .accounts
        .iter_mut()
        .find(|account| account.key == id && account.enabled)
        .ok_or_else(|| CredentialError::new(401, "The Freepi account is disabled or missing"))?;
    if account.record.requires_reauth {
        return Err(CredentialError::new(
            401,
            "Re-login or import a fresh export for this Freepi account",
        ));
    }
    let now = chrono::Utc::now().timestamp();
    if account.record.expires_at.is_some_and(|exp| exp <= now) {
        account.record.requires_reauth = true;
        let _ = store.save();
        return Err(CredentialError::new(
            401,
            "This Freepi JWT has expired. Please re-login",
        ));
    }
    let needs_session_save = account.record.session_id.trim().is_empty();
    account.record.ensure_session_id();
    let label = account
        .record
        .handle
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|h| format!("@{h}"))
        .or_else(|| account.record.user_id.clone());
    let cred = Credential {
        id: account.key.clone(),
        token: account.record.token.clone(),
        issuer: account.record.effective_issuer(),
        session_id: account.record.session_id.clone(),
        label,
    };
    if needs_session_save {
        let _ = store.save();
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
    #[serde(alias = "access_token", alias = "accessToken", alias = "apiKey")]
    token: String,
    #[serde(default)]
    issuer: Option<String>,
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
        .route("/freepi/models", get(|| async { Json(list_models()) }))
        .route(
            "/freepi/models/refresh",
            post(|| async { refresh_models().await.map(Json).map_err(error) }),
        )
        .route(
            "/freepi/accounts",
            get(|| async { list_accounts().map(Json).map_err(error) }),
        )
        .route(
            "/freepi/accounts/import",
            post(|Json(request): Json<ImportRequest>| async move {
                import_accounts_json(&request.json_content)
                    .await
                    .map(Json)
                    .map_err(error)
            }),
        )
        .route(
            "/freepi/accounts/token",
            post(|Json(request): Json<TokenImportRequest>| async move {
                add_account_with_token(&request.token, request.issuer.as_deref())
                    .await
                    .map(Json)
                    .map_err(error)
            }),
        )
        .route(
            "/freepi/accounts/export",
            post(|Json(request): Json<ExportRequest>| async move {
                export_accounts_json(&request.ids)
                    .map(|content| ([(header::CACHE_CONTROL, "no-store")], Json(content)))
                    .map_err(error)
            }),
        )
        .route(
            "/freepi/accounts/:id",
            patch(
                |Path(id): Path<String>, Json(request): Json<EnabledRequest>| async move {
                    set_account_enabled(&id, request.enabled)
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
            "/freepi/oauth/start",
            post(|| async { oauth_login_start().await.map(Json).map_err(error) }),
        )
        .route(
            "/freepi/oauth/complete",
            post(|Json(request): Json<OAuthCompleteRequest>| async move {
                oauth_login_complete(&request.login_id)
                    .await
                    .map(Json)
                    .map_err(error)
            }),
        )
        .route(
            "/freepi/oauth/cancel",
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
    fn model_slug_accepts_freepi_aliases() {
        assert_eq!(model_slug("freepi-particle"), Some("particle"));
        assert_eq!(
            model_slug("FREEPI-deepseek-v4.1-flash"),
            Some("deepseek-v4.1-flash")
        );
        assert_eq!(model_slug("workbuddy-particle"), None);
        assert_eq!(model_slug("freepi-"), None);
        assert_eq!(model_slug("freepi-bad model"), None);
    }

    #[test]
    fn published_models_include_core_free_unlimited_models() {
        let items = models();
        assert!(items.iter().any(|m| m.slug == "particle"));
        assert!(items.iter().any(|m| m.slug == "deepseek-v4.1-flash"));
        assert!(items.iter().any(|m| m.slug == "glm-5.3-flash"));
        assert!(items.iter().any(|m| m.alias() == "freepi-particle"));
    }
}
