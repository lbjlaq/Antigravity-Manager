use crate::modules::zcode_accounts::{
    self, AccountView, ImportResult, ModelView, OAuthStartResponse,
};

#[tauri::command]
pub fn list_zcode_accounts() -> Result<Vec<AccountView>, String> {
    zcode_accounts::list_accounts()
}

#[tauri::command]
pub async fn refresh_zcode_accounts(force: Option<bool>) -> Result<Vec<AccountView>, String> {
    zcode_accounts::refresh_accounts(force.unwrap_or(false)).await
}

#[tauri::command]
pub async fn claim_zcode_plan(
    account_id: String,
    plan_id: String,
) -> Result<Vec<AccountView>, String> {
    zcode_accounts::claim_plan(&account_id, &plan_id).await
}

#[tauri::command]
pub fn list_zcode_models() -> Vec<ModelView> {
    zcode_accounts::list_models()
}

#[tauri::command]
pub async fn import_zcode_accounts(json_content: String) -> Result<ImportResult, String> {
    zcode_accounts::import_accounts(&json_content).await
}

#[tauri::command]
pub async fn add_zcode_account_with_api_key(
    provider: String,
    api_key: String,
    label: Option<String>,
) -> Result<AccountView, String> {
    zcode_accounts::add_account_with_api_key(&provider, &api_key, label.as_deref()).await
}

#[tauri::command]
pub async fn add_zcode_account_with_token(
    zcode_jwt_token: String,
    label: Option<String>,
) -> Result<AccountView, String> {
    zcode_accounts::add_account_with_token(&zcode_jwt_token, label.as_deref()).await
}

#[tauri::command]
pub fn export_zcode_accounts(ids: Vec<String>) -> Result<String, String> {
    zcode_accounts::export_accounts(&ids)
}

#[tauri::command]
pub async fn set_zcode_account_enabled(id: String, enabled: bool) -> Result<(), String> {
    zcode_accounts::set_enabled(&id, enabled).await
}

#[tauri::command]
pub async fn remove_zcode_account(id: String) -> Result<(), String> {
    zcode_accounts::remove_account(&id).await
}

#[tauri::command]
pub async fn zcode_oauth_login_start(
    provider: Option<String>,
) -> Result<OAuthStartResponse, String> {
    zcode_accounts::oauth_login_start(provider.as_deref()).await
}

#[tauri::command]
pub async fn zcode_oauth_login_complete(login_id: String) -> Result<Option<AccountView>, String> {
    zcode_accounts::oauth_login_complete(&login_id).await
}

#[tauri::command]
pub fn zcode_oauth_login_cancel(login_id: Option<String>) -> Result<(), String> {
    zcode_accounts::oauth_login_cancel(login_id.as_deref())
}
