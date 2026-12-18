//! Local account pool for Qwen (Alibaba Cloud Model Studio / DashScope & Qwen Code OAuth).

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
use std::{collections::HashSet, sync::LazyLock};

const MODEL_PREFIX: &str = "qwenai-";
const REFRESH_LEEWAY_SECS: i64 = 60;

pub(crate) use format::CatalogModel;
pub use oauth::OAuthStartResponse;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub id: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub user_id: Option<String>,
    pub auth_mode: String,
    pub region: String,
    pub issuer: String,
    pub inference_origin: String,
    pub model_count: usize,
    pub enabled: bool,
    pub requires_reauth: bool,
    pub expires_at: Option<i64>,
}

impl From<&format::Account> for AccountView {
    fn from(account: &format::Account) -> Self {
        Self {
            id: account.key.clone(),
            name: account.record.name.clone(),
            email: account.record.email.clone(),
            user_id: account.record.user_id.clone(),
            auth_mode: account.record.auth_mode.clone(),
            region: account.record.effective_region(),
            issuer: account.record.effective_issuer(),
            inference_origin: account.record.effective_inference_origin(),
            model_count: account.models.len(),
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
    serde_json::from_str(include_str!("../../../resources/qwen-models.json"))
        .expect("bundled Qwen model catalogue")
});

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
    let mut seen = HashSet::new();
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
    if let Some(name) = account
        .record
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(name.to_owned());
    }
    if let Some(email) = account
        .record
        .email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(email.to_owned());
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
    Some(format!("qwen_{}", account.key))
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

async fn enrich_account(account: &mut format::Account, strict: bool) -> Result<(), String> {
    let inference_origin = account.record.effective_inference_origin();
    match oauth::fetch_models(&inference_origin, &account.record.access_token).await {
        Ok(models) => {
            account.record.requires_reauth = false;
            if !models.is_empty() {
                account.models = models;
            }
            Ok(())
        }
        Err(err) if strict || err.contains("401") => Err(err),
        Err(_) => Ok(()),
    }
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
    for account in accounts {
        if let Some(existing) = store.accounts.iter_mut().find(|item| item.key == account.key) {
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

pub async fn import_accounts_content(content: &str) -> Result<ImportResult, String> {
    let (parsed, mut rejected) = format::parse_import_content(content)?;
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
    name: Option<&str>,
    region: Option<&str>,
    inference_origin: Option<&str>,
) -> Result<AccountView, String> {
    let trimmed = token.trim();
    if !format::valid_token(trimmed) {
        return Err("Qwen API key / token is empty or contains invalid characters".into());
    }

    let resolved_inference = if let Some(raw) = inference_origin
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        format::normalize_inference_origin(raw)?
    } else if let Some(reg_origin) = region.and_then(format::origin_for_region) {
        reg_origin.to_string()
    } else {
        format::DEFAULT_DASHSCOPE_INTL_ORIGIN.to_string()
    };

    let resolved_region = region
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format::detect_region(&resolved_inference));
    let auth_mode = if resolved_region.eq_ignore_ascii_case("portal")
        || resolved_inference.contains("portal.qwen.ai")
    {
        "oauth"
    } else {
        "api_key"
    };

    let mut account = format::build_account(
        trimmed.to_owned(),
        None,
        None,
        auth_mode,
        Some(resolved_region),
        format::DEFAULT_OAUTH_ISSUER.to_string(),
        resolved_inference,
        name.map(str::to_owned),
        None,
        None,
    );
    enrich_account(&mut account, auth_mode != "oauth").await?;
    let key = account.key.clone();
    upsert_accounts(vec![account], Vec::new()).await?;
    store::read()?
        .iter()
        .find(|item| item.key == key)
        .map(AccountView::from)
        .ok_or_else(|| "Qwen account could not be loaded after save".to_string())
}

pub async fn oauth_login_start() -> Result<OAuthStartResponse, String> {
    oauth::start_login().await
}

pub async fn oauth_login_complete(login_id: &str) -> Result<AccountView, String> {
    let (tok, issuer) = oauth::complete_login(login_id).await?;
    let mut account = format::build_account(
        tok.access_token,
        tok.refresh_token,
        tok.expires_at,
        "oauth",
        Some(format::detect_region(&tok.inference_origin)),
        issuer,
        tok.inference_origin,
        None,
        None,
        None,
    );
    let _ = enrich_account(&mut account, false).await;
    let key = account.key.clone();
    upsert_accounts(vec![account], Vec::new()).await?;
    store::read()?
        .iter()
        .find(|item| item.key == key)
        .map(AccountView::from)
        .ok_or_else(|| "Qwen account could not be loaded after OAuth save".to_string())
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
                existing.record = updated.record;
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
    serde_json::to_string_pretty(&records).map_err(|_| "Could not export Qwen accounts".into())
}

pub async fn set_account_enabled(id: &str, enabled: bool) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let account = store
        .accounts
        .iter_mut()
        .find(|account| account.key == id)
        .ok_or("Qwen account not found")?;
    account.enabled = enabled;
    store.save()
}

pub async fn remove_account(id: &str) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let index = store
        .accounts
        .iter()
        .position(|account| account.key == id)
        .ok_or("Qwen account not found")?;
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
    pub access_token: String,
    pub inference_origin: String,
    pub auth_mode: String,
    pub can_refresh: bool,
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

pub(crate) async fn credential_for_account(id: &str) -> Result<Credential, CredentialError> {
    let account = {
        let accounts = store::read().map_err(|error| CredentialError::new(503, error))?;
        accounts
            .into_iter()
            .find(|account| account.key == id && account.enabled)
            .ok_or_else(|| CredentialError::new(401, "The Qwen account is disabled or missing"))?
    };
    if account.record.requires_reauth {
        return Err(CredentialError::new(
            401,
            "Re-login or import fresh credentials for this Qwen account",
        ));
    }

    let now = chrono::Utc::now().timestamp();
    let needs_proactive_refresh = account.record.is_oauth()
        && account.record.refresh_token.is_some()
        && account
            .record
            .expires_at
            .is_some_and(|exp| exp <= now + REFRESH_LEEWAY_SECS);

    if needs_proactive_refresh {
        return force_refresh_account(id).await;
    }

    Ok(Credential {
        id: account.key.clone(),
        access_token: account.record.access_token.clone(),
        inference_origin: account.record.effective_inference_origin(),
        auth_mode: account.record.auth_mode.clone(),
        can_refresh: account.record.is_oauth() && account.record.refresh_token.is_some(),
    })
}

pub(crate) async fn force_refresh_account(id: &str) -> Result<Credential, CredentialError> {
    let (issuer, refresh_token, old_origin) = {
        let accounts = store::read().map_err(|error| CredentialError::new(503, error))?;
        let account = accounts
            .into_iter()
            .find(|account| account.key == id && account.enabled)
            .ok_or_else(|| CredentialError::new(401, "The Qwen account is disabled or missing"))?;
        let rt = account
            .record
            .refresh_token
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| CredentialError::new(401, "Qwen account has no refresh_token"))?;
        (
            account.record.effective_issuer(),
            rt,
            account.record.effective_inference_origin(),
        )
    };

    match oauth::refresh_access_token(&issuer, &refresh_token).await {
        Ok(tok) => {
            let mut store = store::Locked::open()
                .await
                .map_err(|error| CredentialError::new(503, error))?;
            let account = store
                .accounts
                .iter_mut()
                .find(|account| account.key == id)
                .ok_or_else(|| CredentialError::new(401, "Qwen account removed during refresh"))?;
            account.record.access_token = tok.access_token.clone();
            if let Some(new_rt) = tok.refresh_token {
                account.record.refresh_token = Some(new_rt);
            }
            if let Some(exp) = tok.expires_at {
                account.record.expires_at = Some(exp);
            }
            let effective_origin = if tok.inference_origin.is_empty() {
                old_origin
            } else {
                account.record.inference_origin = tok.inference_origin.clone();
                tok.inference_origin
            };
            account.record.requires_reauth = false;
            let cred = Credential {
                id: account.key.clone(),
                access_token: tok.access_token,
                inference_origin: effective_origin,
                auth_mode: account.record.auth_mode.clone(),
                can_refresh: account.record.refresh_token.is_some(),
            };
            store
                .save()
                .map_err(|error| CredentialError::new(503, error))?;
            Ok(cred)
        }
        Err(oauth::RefreshError::InvalidGrant(msg)) => {
            let _ = mark_requires_reauth(id).await;
            Err(CredentialError::new(401, msg))
        }
        Err(oauth::RefreshError::Transient(msg)) => Err(CredentialError::new(502, msg)),
    }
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
    name: Option<String>,
    #[serde(default)]
    region: Option<String>,
    #[serde(default, alias = "inference_origin", alias = "baseUrl", alias = "base_url")]
    inference_origin: Option<String>,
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
        .route("/qwen/models", get(|| async { Json(list_models()) }))
        .route(
            "/qwen/models/refresh",
            post(|| async { refresh_models().await.map(Json).map_err(error) }),
        )
        .route(
            "/qwen/accounts",
            get(|| async { list_accounts().map(Json).map_err(error) }),
        )
        .route(
            "/qwen/accounts/import",
            post(|Json(request): Json<ImportRequest>| async move {
                import_accounts_content(&request.json_content)
                    .await
                    .map(Json)
                    .map_err(error)
            }),
        )
        .route(
            "/qwen/accounts/token",
            post(|Json(request): Json<TokenImportRequest>| async move {
                add_account_with_token(
                    &request.token,
                    request.name.as_deref(),
                    request.region.as_deref(),
                    request.inference_origin.as_deref(),
                )
                .await
                .map(Json)
                .map_err(error)
            }),
        )
        .route(
            "/qwen/accounts/export",
            post(|Json(request): Json<ExportRequest>| async move {
                export_accounts_json(&request.ids)
                    .map(|content| ([(header::CACHE_CONTROL, "no-store")], Json(content)))
                    .map_err(error)
            }),
        )
        .route(
            "/qwen/accounts/:id",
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
            "/qwen/oauth/start",
            post(|| async { oauth_login_start().await.map(Json).map_err(error) }),
        )
        .route(
            "/qwen/oauth/complete",
            post(|Json(request): Json<OAuthCompleteRequest>| async move {
                oauth_login_complete(&request.login_id)
                    .await
                    .map(Json)
                    .map_err(error)
            }),
        )
        .route(
            "/qwen/oauth/cancel",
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
    fn model_slug_accepts_qwenai_aliases() {
        assert_eq!(model_slug("qwenai-qwen3-coder-plus"), Some("qwen3-coder-plus"));
        assert_eq!(model_slug("QWENAI-qwen-max"), Some("qwen-max"));
        assert_eq!(model_slug("qwen-max"), None);
        assert_eq!(model_slug("qwenai-"), None);
        assert_eq!(model_slug("qwenai-bad/model"), None);
        assert_eq!(model_slug("qwenai-bad model"), None);
    }

    #[test]
    fn bundled_models_include_expected_aliases() {
        assert!(CATALOG.iter().any(|m| m.slug == "qwen3-coder-plus"));
        assert!(CATALOG.iter().any(|m| m.slug == "qwen3.8-max"));
        assert!(CATALOG.iter().any(|m| m.alias() == "qwenai-qwen-plus"));
    }
}
