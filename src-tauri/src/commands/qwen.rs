use crate::modules::qwen_accounts::{
    self, AccountView, ImportResult, ModelView, OAuthStartResponse,
};

#[tauri::command]
pub fn list_qwen_accounts() -> Result<Vec<AccountView>, String> {
    qwen_accounts::list_accounts()
}

#[tauri::command]
pub fn list_qwen_models() -> Vec<ModelView> {
    qwen_accounts::list_models()
}

#[tauri::command]
pub async fn refresh_qwen_models() -> Result<Vec<ModelView>, String> {
    qwen_accounts::refresh_models().await
}

#[tauri::command]
pub async fn import_qwen_accounts(json_content: String) -> Result<ImportResult, String> {
    qwen_accounts::import_accounts_content(&json_content).await
}

#[tauri::command]
pub async fn add_qwen_account_with_token(
    token: String,
    name: Option<String>,
    region: Option<String>,
    inference_origin: Option<String>,
) -> Result<AccountView, String> {
    qwen_accounts::add_account_with_token(
        &token,
        name.as_deref(),
        region.as_deref(),
        inference_origin.as_deref(),
    )
    .await
}

#[tauri::command]
pub fn export_qwen_accounts(ids: Vec<String>) -> Result<String, String> {
    qwen_accounts::export_accounts_json(&ids)
}

#[tauri::command]
pub async fn set_qwen_account_enabled(id: String, enabled: bool) -> Result<(), String> {
    qwen_accounts::set_account_enabled(&id, enabled).await
}

#[tauri::command]
pub async fn remove_qwen_account(id: String) -> Result<(), String> {
    qwen_accounts::remove_account(&id).await
}

#[tauri::command]
pub async fn qwen_oauth_login_start() -> Result<OAuthStartResponse, String> {
    qwen_accounts::oauth_login_start().await
}

#[tauri::command]
pub async fn qwen_oauth_login_complete(login_id: String) -> Result<AccountView, String> {
    qwen_accounts::oauth_login_complete(&login_id).await
}

#[tauri::command]
pub fn qwen_oauth_login_cancel(login_id: Option<String>) -> Result<(), String> {
    qwen_accounts::oauth_login_cancel(login_id.as_deref())
}
