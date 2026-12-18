use crate::modules::freepi_accounts::{
    self, AccountView, ImportResult, ModelView, OAuthStartResponse,
};

#[tauri::command]
pub fn list_freepi_accounts() -> Result<Vec<AccountView>, String> {
    freepi_accounts::list_accounts()
}

#[tauri::command]
pub fn list_freepi_models() -> Vec<ModelView> {
    freepi_accounts::list_models()
}

#[tauri::command]
pub async fn refresh_freepi_models() -> Result<Vec<ModelView>, String> {
    freepi_accounts::refresh_models().await
}

#[tauri::command]
pub async fn import_freepi_accounts(json_content: String) -> Result<ImportResult, String> {
    freepi_accounts::import_accounts_json(&json_content).await
}

#[tauri::command]
pub async fn add_freepi_account_with_token(
    token: String,
    issuer: Option<String>,
) -> Result<AccountView, String> {
    freepi_accounts::add_account_with_token(&token, issuer.as_deref()).await
}

#[tauri::command]
pub fn export_freepi_accounts(ids: Vec<String>) -> Result<String, String> {
    freepi_accounts::export_accounts_json(&ids)
}

#[tauri::command]
pub async fn set_freepi_account_enabled(id: String, enabled: bool) -> Result<(), String> {
    freepi_accounts::set_account_enabled(&id, enabled).await
}

#[tauri::command]
pub async fn remove_freepi_account(id: String) -> Result<(), String> {
    freepi_accounts::remove_account(&id).await
}

#[tauri::command]
pub async fn freepi_oauth_login_start() -> Result<OAuthStartResponse, String> {
    freepi_accounts::oauth_login_start().await
}

#[tauri::command]
pub async fn freepi_oauth_login_complete(login_id: String) -> Result<AccountView, String> {
    freepi_accounts::oauth_login_complete(&login_id).await
}

#[tauri::command]
pub fn freepi_oauth_login_cancel(login_id: Option<String>) -> Result<(), String> {
    freepi_accounts::oauth_login_cancel(login_id.as_deref())
}
