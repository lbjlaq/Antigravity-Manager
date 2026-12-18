use crate::modules::codex_accounts::{self, AccountView, ImportResult, ModelView};

#[tauri::command]
pub fn list_codex_accounts() -> Result<Vec<AccountView>, String> {
    codex_accounts::list_accounts()
}

#[tauri::command]
pub fn list_codex_models() -> Vec<ModelView> {
    codex_accounts::list_models()
}

#[tauri::command]
pub async fn refresh_codex_models() -> Result<Vec<ModelView>, String> {
    codex_accounts::refresh_models().await
}

#[tauri::command]
pub async fn import_codex_accounts(json_content: String) -> Result<ImportResult, String> {
    codex_accounts::import_accounts(&json_content).await
}

#[tauri::command]
pub fn export_codex_accounts(ids: Vec<String>) -> Result<String, String> {
    codex_accounts::export_accounts(&ids)
}

#[tauri::command]
pub async fn set_codex_account_enabled(id: String, enabled: bool) -> Result<(), String> {
    codex_accounts::set_enabled(&id, enabled).await
}

#[tauri::command]
pub async fn remove_codex_account(id: String) -> Result<(), String> {
    codex_accounts::remove_account(&id).await
}
