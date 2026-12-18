//! Local account pool for ZCode (`z.ai` / `bigmodel.cn` / `zcode.z.ai`).

pub mod format;
pub mod oauth;
mod plans;
mod store;

use axum::{
    extract::Path,
    http::{header, StatusCode},
    routing::{get, patch, post},
    Json, Router,
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::LazyLock;

const MODEL_PREFIX: &str = "zcode-";

pub(crate) use format::{AuthMode, CatalogModel};
pub use oauth::OAuthStartResponse;
pub use plans::Snapshot as BillingSnapshot;
static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    pub id: String,
    pub auth_mode: AuthMode,
    pub provider: String,
    pub email: String,
    pub display_name: Option<String>,
    pub user_id: Option<String>,
    pub plan: Option<String>,
    pub enabled: bool,
    pub requires_reauth: bool,
    pub expires_at: Option<i64>,
    pub billing: Option<BillingSnapshot>,
    pub sync_error: Option<String>,
}

impl From<&format::Account> for AccountView {
    fn from(account: &format::Account) -> Self {
        Self {
            id: account.key.clone(),
            auth_mode: account.record.auth_mode,
            provider: account.record.provider.clone(),
            email: account.record.email.clone(),
            display_name: account.record.display_name.clone(),
            user_id: account.record.user_id.clone(),
            plan: account.record.plan_type.clone(),
            enabled: account.enabled,
            requires_reauth: account.record.requires_reauth,
            expires_at: account.record.expires_at,
            billing: BillingSnapshot::cached(account.record.subscription_raw.as_ref()),
            sync_error: account
                .record
                .extra
                .get("billing_sync_error")
                .and_then(Value::as_str)
                .map(str::to_string),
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
    serde_json::from_str(include_str!("../../../resources/zcode-models.json"))
        .expect("bundled ZCode model catalogue")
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
    if !alias
        .get(..MODEL_PREFIX.len())?
        .eq_ignore_ascii_case(MODEL_PREFIX)
    {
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
            let models = if account.record.auth_mode == AuthMode::Oauth {
                BillingSnapshot::cached(account.record.subscription_raw.as_ref())
                    .map(|s| s.models())
                    .unwrap_or_default()
            } else if account.models.is_empty() {
                CATALOG.clone()
            } else {
                account.models
            };
            for model in models {
                if seen.insert(model.slug.to_ascii_lowercase()) {
                    merged.push(model);
                }
            }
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
        .filter(|account| {
            account.enabled
                && !account.record.requires_reauth
                && account.record.has_inference_credential()
                && (account.record.auth_mode == AuthMode::ApiKey
                    || BillingSnapshot::cached(account.record.subscription_raw.as_ref())
                        .is_some_and(|s| s.models().iter().any(|m| s.supports(&m.slug))))
        })
        .map(|account| account.key)
        .collect())
}

pub(crate) fn candidate_ids_for_model(slug: &str) -> Result<Vec<String>, String> {
    let active: Vec<_> = store::read()?
        .into_iter()
        .filter(|account| {
            account.enabled
                && !account.record.requires_reauth
                && account.record.has_inference_credential()
        })
        .collect();
    let matching: Vec<String> = active
        .iter()
        .filter(|account| {
            if account.record.auth_mode == AuthMode::Oauth {
                BillingSnapshot::cached(account.record.subscription_raw.as_ref())
                    .is_some_and(|snapshot| snapshot.supports(slug))
            } else {
                let models = if account.models.is_empty() {
                    CATALOG.as_slice()
                } else {
                    account.models.as_slice()
                };
                models
                    .iter()
                    .any(|model| model.slug.eq_ignore_ascii_case(slug))
            }
        })
        .map(|account| account.key.clone())
        .collect();
    Ok(matching)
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
    if let Some(name) = account
        .record
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        return Some(name.to_owned());
    }
    Some(account.key)
}

pub fn list_accounts() -> Result<Vec<AccountView>, String> {
    Ok(store::read()?.iter().map(AccountView::from).collect())
}

/// Refresh outside the file lock; commit only if the credential is still current.
/// An empty authoritative response revokes old models. A network error preserves
/// the last successful snapshot and is exposed separately from authentication.
pub async fn refresh_accounts(force: bool) -> Result<Vec<AccountView>, String> {
    let _refresh = REFRESH_LOCK.lock().await;
    let now = chrono::Utc::now().timestamp();
    let pending: Vec<_> = store::read()?
        .into_iter()
        .filter(|a| {
            a.record.auth_mode == AuthMode::Oauth
                && a.enabled
                && !a.record.requires_reauth
                && format::valid_token(a.record.zcode_jwt_token.trim())
                && (force
                    || a.record
                        .extra
                        .get("billing_sync_attempted_at")
                        .and_then(Value::as_i64)
                        .is_none_or(|last| last > now || now.saturating_sub(last) >= 60))
        })
        .collect();
    if pending.is_empty() {
        return list_accounts();
    }
    let fetched: Vec<_> = futures::stream::iter(pending.into_iter().map(|a| async move {
        let result = plans::fetch(&a.record.zcode_jwt_token).await;
        (a.key, a.record.zcode_jwt_token, result)
    }))
    .buffer_unordered(3)
    .collect()
    .await;
    let mut locked = store::Locked::open().await?;
    for (id, token, result) in fetched {
        let Some(account) = locked
            .accounts
            .iter_mut()
            .find(|a| a.key == id && a.record.zcode_jwt_token == token)
        else {
            continue;
        };
        account.record.extra.insert(
            "billing_sync_attempted_at".into(),
            json!(chrono::Utc::now().timestamp()),
        );
        match result {
            Ok(snapshot) => {
                account.models = snapshot.models();
                account.record.plan_type = snapshot.label();
                account.record.subscription_raw =
                    Some(serde_json::to_value(snapshot).map_err(|e| e.to_string())?);
                account.record.extra.remove("billing_sync_error");
            }
            Err(error) => {
                account
                    .record
                    .extra
                    .insert("billing_sync_error".into(), json!(error));
            }
        }
    }
    locked.save()?;
    Ok(locked.accounts.iter().map(AccountView::from).collect())
}

pub async fn claim_plan(id: &str, plan_id: &str) -> Result<Vec<AccountView>, String> {
    if plan_id.trim().is_empty() {
        return Err("A ZCode plan ID is required".into());
    }
    let account = store::read()?
        .into_iter()
        .find(|a| {
            a.key == id
                && a.enabled
                && !a.record.requires_reauth
                && a.record.auth_mode == AuthMode::Oauth
        })
        .ok_or("ZCode account is unavailable")?;
    // Validate eligibility with a fresh server response, never an invented plan ID.
    let snapshot = plans::fetch(&account.record.zcode_jwt_token).await?;
    if !snapshot.offers.iter().any(|p| p.id == plan_id) {
        return Err(
            "This ZCode plan is not currently available to claim. Refresh your account.".into(),
        );
    }
    if !store::read()?.iter().any(|current| {
        current.key == id
            && current.enabled
            && current.record.zcode_jwt_token == account.record.zcode_jwt_token
    }) {
        return Err("ZCode account changed while checking the plan. Refresh and try again.".into());
    }
    plans::claim(&account.record.zcode_jwt_token, plan_id).await?;
    refresh_accounts(true).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub imported: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub rejected: Vec<String>,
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
    for account in accounts {
        if let Some(existing) = store
            .accounts
            .iter_mut()
            .find(|item| item.key == account.key)
        {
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
    }
    Ok(result)
}

pub async fn import_accounts(json_content: &str) -> Result<ImportResult, String> {
    let (accounts, rejected) = format::parse(json_content)?;
    upsert_accounts(accounts, rejected).await
}

pub async fn add_account_with_api_key(
    provider: &str,
    api_key: &str,
    label: Option<&str>,
) -> Result<AccountView, String> {
    let provider = format::normalize_provider(Some(provider)).map_err(str::to_string)?;
    let api_key = api_key.trim();
    if !format::valid_token(api_key) {
        return Err("Invalid ZCode API key".to_string());
    }
    let now = chrono::Utc::now().timestamp();
    let record = format::Record {
        auth_mode: AuthMode::ApiKey,
        provider: provider.clone(),
        email: label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
            .to_string(),
        display_name: label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        api_key: Some(api_key.to_string()),
        plan_type: Some(if provider == "bigmodel" {
            "BigModel API Key".to_string()
        } else {
            "Z.ai API Key".to_string()
        }),
        token_updated_at: Some(now),
        token_generation: 1,
        created_at: now,
        last_used: now,
        ..Default::default()
    };
    let account = format::account_from_record(record, true).map_err(str::to_string)?;
    let key = account.key.clone();
    upsert_accounts(vec![account], Vec::new()).await?;
    store::read()?
        .iter()
        .find(|item| item.key == key)
        .map(AccountView::from)
        .ok_or_else(|| "ZCode account could not be loaded after save".to_string())
}

pub async fn add_account_with_token(
    zcode_jwt_token: &str,
    label: Option<&str>,
) -> Result<AccountView, String> {
    let token = zcode_jwt_token.trim();
    if !format::valid_token(token) {
        return Err("Invalid ZCode JWT token".to_string());
    }
    let (plan_type, subscription_raw) = oauth::fetch_billing_balance(token)
        .await
        .unwrap_or((Some("ZCode Plan".to_string()), None));
    let now = chrono::Utc::now().timestamp();
    let record = format::Record {
        auth_mode: AuthMode::Oauth,
        provider: "zai".to_string(),
        email: label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
            .to_string(),
        display_name: label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        zcode_jwt_token: token.to_string(),
        plan_type,
        subscription_raw,
        token_updated_at: Some(now),
        token_generation: 1,
        created_at: now,
        last_used: now,
        ..Default::default()
    };
    let account = format::account_from_record(record, true).map_err(str::to_string)?;
    let key = account.key.clone();
    upsert_accounts(vec![account], Vec::new()).await?;
    store::read()?
        .iter()
        .find(|item| item.key == key)
        .map(AccountView::from)
        .ok_or_else(|| "ZCode account could not be loaded after save".to_string())
}

pub async fn oauth_login_start(provider: Option<&str>) -> Result<OAuthStartResponse, String> {
    oauth::start(provider).await
}

pub async fn oauth_login_complete(login_id: &str) -> Result<Option<AccountView>, String> {
    let Some(record) = oauth::complete(login_id).await? else {
        return Ok(None);
    };
    let account = format::account_from_record(record, true).map_err(str::to_string)?;
    let key = account.key.clone();
    let mut store = store::Locked::open().await?;
    oauth::commit(login_id, || {
        if let Some(existing) = store.accounts.iter_mut().find(|item| item.key == key) {
            if account.record.can_replace(&existing.record) {
                existing.record = account.record;
                existing.enabled = true;
            }
        } else {
            store.accounts.push(account);
        }
        store.save()?;
        store
            .accounts
            .iter()
            .find(|item| item.key == key)
            .map(AccountView::from)
            .ok_or_else(|| "ZCode account could not be loaded after login".to_string())
    })
    .map(Some)
}

pub fn oauth_login_cancel(login_id: Option<&str>) -> Result<(), String> {
    oauth::cancel(login_id)
}

pub fn export_accounts(ids: &[String]) -> Result<String, String> {
    let filter: Option<std::collections::HashSet<&str>> = if ids.is_empty() {
        None
    } else {
        Some(ids.iter().map(String::as_str).collect())
    };
    let records: Vec<_> = store::read()?
        .into_iter()
        .filter(|account| {
            filter
                .as_ref()
                .is_none_or(|set| set.contains(account.key.as_str()))
        })
        .map(|account| account.record)
        .collect();
    serde_json::to_string_pretty(&records)
        .map_err(|_| "Could not serialize ZCode accounts".to_string())
}

pub async fn set_enabled(id: &str, enabled: bool) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let account = store
        .accounts
        .iter_mut()
        .find(|account| account.key == id)
        .ok_or_else(|| format!("ZCode account not found: {id}"))?;
    account.enabled = enabled;
    store.save()
}

pub async fn remove_account(id: &str) -> Result<(), String> {
    let mut store = store::Locked::open().await?;
    let before = store.accounts.len();
    store.accounts.retain(|account| account.key != id);
    if store.accounts.len() == before {
        return Err(format!("ZCode account not found: {id}"));
    }
    store.save()
}

pub(crate) struct Credential {
    pub account_id: String,
    pub base_url: &'static str,
    pub is_oauth: bool,
    pub token: String,
}

pub(crate) fn credential(id: &str) -> Result<Credential, String> {
    let accounts = store::read()?;
    let account = accounts
        .into_iter()
        .find(|account| account.key == id)
        .ok_or_else(|| format!("ZCode account not found: {id}"))?;
    if !account.enabled || account.record.requires_reauth {
        return Err(format!("ZCode account {id} is disabled or requires reauth"));
    }
    let base_url = account.record.effective_base_url();
    match account.record.auth_mode {
        AuthMode::ApiKey => {
            let api_key = account
                .record
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|k| format::valid_token(k))
                .ok_or_else(|| format!("ZCode account {id} has no valid API key"))?;
            Ok(Credential {
                account_id: account.key,
                base_url,
                is_oauth: false,
                token: api_key.to_string(),
            })
        }
        AuthMode::Oauth => {
            let jwt = account.record.zcode_jwt_token.trim();
            if !format::valid_token(jwt) {
                return Err(format!("ZCode account {id} is missing OAuth session token"));
            }
            Ok(Credential {
                account_id: account.key,
                base_url,
                is_oauth: true,
                token: jwt.to_string(),
            })
        }
    }
}

pub(crate) async fn mark_requires_reauth(id: &str) {
    if let Ok(mut store) = store::Locked::open().await {
        if let Some(account) = store.accounts.iter_mut().find(|a| a.key == id) {
            account.record.requires_reauth = true;
            let _ = store.save();
        }
    }
}

pub(crate) async fn mark_used(id: &str) {
    if let Ok(mut store) = store::Locked::open().await {
        if let Some(account) = store.accounts.iter_mut().find(|a| a.key == id) {
            account.record.last_used = chrono::Utc::now().timestamp();
            let _ = store.save();
        }
    }
}

// --- Admin HTTP routes for headless/Docker web UI ---

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportBody {
    json_content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiKeyBody {
    provider: String,
    api_key: String,
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenBody {
    zcode_jwt_token: String,
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportBody {
    #[serde(default)]
    ids: Vec<String>,
}

#[derive(Deserialize)]
struct SetEnabledBody {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthStartBody {
    provider: Option<String>,
}

#[derive(Default, Deserialize)]
struct RefreshBody {
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaimBody {
    account_id: String,
    plan_id: String,
}

async fn api_refresh_accounts(
    body: Option<Json<RefreshBody>>,
) -> Result<Json<Vec<AccountView>>, (StatusCode, Json<Value>)> {
    refresh_accounts(body.is_some_and(|b| b.force))
        .await
        .map(Json)
        .map_err(|e| err_response(StatusCode::BAD_GATEWAY, e))
}

async fn api_claim_plan(
    Json(body): Json<ClaimBody>,
) -> Result<Json<Vec<AccountView>>, (StatusCode, Json<Value>)> {
    claim_plan(&body.account_id, &body.plan_id)
        .await
        .map(Json)
        .map_err(|e| err_response(StatusCode::BAD_REQUEST, e))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthCompleteBody {
    login_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthCancelBody {
    login_id: Option<String>,
}

fn err_response(status: StatusCode, msg: String) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": msg })))
}

async fn api_list_accounts() -> Result<Json<Vec<AccountView>>, (StatusCode, Json<Value>)> {
    list_accounts()
        .map(Json)
        .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, e))
}

async fn api_list_models() -> Json<Vec<ModelView>> {
    Json(list_models())
}

async fn api_import_accounts(
    Json(body): Json<ImportBody>,
) -> Result<Json<ImportResult>, (StatusCode, Json<Value>)> {
    import_accounts(&body.json_content)
        .await
        .map(Json)
        .map_err(|e| err_response(StatusCode::BAD_REQUEST, e))
}

async fn api_add_api_key(
    Json(body): Json<ApiKeyBody>,
) -> Result<Json<AccountView>, (StatusCode, Json<Value>)> {
    add_account_with_api_key(&body.provider, &body.api_key, body.label.as_deref())
        .await
        .map(Json)
        .map_err(|e| err_response(StatusCode::BAD_REQUEST, e))
}

async fn api_add_token(
    Json(body): Json<TokenBody>,
) -> Result<Json<AccountView>, (StatusCode, Json<Value>)> {
    add_account_with_token(&body.zcode_jwt_token, body.label.as_deref())
        .await
        .map(Json)
        .map_err(|e| err_response(StatusCode::BAD_REQUEST, e))
}

async fn api_export_accounts(
    Json(body): Json<ExportBody>,
) -> Result<([(header::HeaderName, &'static str); 1], String), (StatusCode, Json<Value>)> {
    export_accounts(&body.ids)
        .map(|json| ([(header::CONTENT_TYPE, "application/json")], json))
        .map_err(|e| err_response(StatusCode::INTERNAL_SERVER_ERROR, e))
}

async fn api_set_enabled(
    Path(id): Path<String>,
    Json(body): Json<SetEnabledBody>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    set_enabled(&id, body.enabled)
        .await
        .map(|_| StatusCode::NO_CONTENT)
        .map_err(|e| err_response(StatusCode::NOT_FOUND, e))
}

async fn api_remove_account(
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    remove_account(&id)
        .await
        .map(|_| StatusCode::NO_CONTENT)
        .map_err(|e| err_response(StatusCode::NOT_FOUND, e))
}

async fn api_oauth_start(
    body: Option<Json<OAuthStartBody>>,
) -> Result<Json<OAuthStartResponse>, (StatusCode, Json<Value>)> {
    let provider = body.and_then(|b| b.0.provider);
    oauth_login_start(provider.as_deref())
        .await
        .map(Json)
        .map_err(|e| err_response(StatusCode::BAD_GATEWAY, e))
}

async fn api_oauth_complete(
    Json(body): Json<OAuthCompleteBody>,
) -> Result<Json<Option<AccountView>>, (StatusCode, Json<Value>)> {
    oauth_login_complete(&body.login_id)
        .await
        .map(Json)
        .map_err(|e| err_response(StatusCode::BAD_REQUEST, e))
}

async fn api_oauth_cancel(
    body: Option<Json<OAuthCancelBody>>,
) -> Result<StatusCode, (StatusCode, Json<Value>)> {
    let login_id = body.and_then(|b| b.0.login_id);
    oauth_login_cancel(login_id.as_deref())
        .map(|_| StatusCode::NO_CONTENT)
        .map_err(|e| err_response(StatusCode::BAD_REQUEST, e))
}

pub(crate) fn admin_routes() -> Router<crate::proxy::server::AppState> {
    Router::new()
        .route("/zcode/accounts", get(api_list_accounts))
        .route("/zcode/models", get(api_list_models))
        .route("/zcode/accounts/import", post(api_import_accounts))
        .route("/zcode/accounts/refresh", post(api_refresh_accounts))
        .route("/zcode/plans/claim", post(api_claim_plan))
        .route("/zcode/accounts/api-key", post(api_add_api_key))
        .route("/zcode/accounts/token", post(api_add_token))
        .route("/zcode/accounts/export", post(api_export_accounts))
        .route(
            "/zcode/accounts/:id",
            patch(api_set_enabled).delete(api_remove_account),
        )
        .route("/zcode/oauth/start", post(api_oauth_start))
        .route("/zcode/oauth/complete", post(api_oauth_complete))
        .route("/zcode/oauth/cancel", post(api_oauth_cancel))
}
