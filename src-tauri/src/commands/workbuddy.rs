use crate::modules::workbuddy_accounts::{
    self, AccountView, ImportResult, ModelView, OAuthStartResponse,
};

#[tauri::command]
pub fn list_workbuddy_accounts() -> Result<Vec<AccountView>, String> {
    workbuddy_accounts::list_accounts()
}

#[tauri::command]
pub fn list_workbuddy_models() -> Vec<ModelView> {
    workbuddy_accounts::list_models()
}

#[tauri::command]
pub async fn refresh_workbuddy_models() -> Result<Vec<ModelView>, String> {
    workbuddy_accounts::refresh_models().await
}

#[tauri::command]
pub async fn import_workbuddy_accounts(json_content: String) -> Result<ImportResult, String> {
    workbuddy_accounts::import_accounts(&json_content).await
}

#[tauri::command]
pub async fn add_workbuddy_account_with_token(access_token: String) -> Result<AccountView, String> {
    workbuddy_accounts::add_account_with_token(&access_token).await
}

#[tauri::command]
pub fn export_workbuddy_accounts(ids: Vec<String>) -> Result<String, String> {
    workbuddy_accounts::export_accounts(&ids)
}

#[tauri::command]
pub async fn set_workbuddy_account_enabled(id: String, enabled: bool) -> Result<(), String> {
    workbuddy_accounts::set_enabled(&id, enabled).await
}

#[tauri::command]
pub async fn remove_workbuddy_account(id: String) -> Result<(), String> {
    workbuddy_accounts::remove_account(&id).await
}

#[tauri::command]
pub async fn workbuddy_oauth_login_start() -> Result<OAuthStartResponse, String> {
    workbuddy_accounts::oauth_login_start().await
}

#[tauri::command]
pub async fn workbuddy_oauth_login_complete(login_id: String) -> Result<AccountView, String> {
    workbuddy_accounts::oauth_login_complete(&login_id).await
}

#[tauri::command]
pub fn workbuddy_oauth_login_cancel(login_id: Option<String>) -> Result<(), String> {
    workbuddy_accounts::oauth_login_cancel(login_id.as_deref())
}
