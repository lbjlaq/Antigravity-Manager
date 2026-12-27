use crate::models::{Account, TokenData};
use crate::modules::{account, db};
use crate::utils::protobuf;
use base64::{engine::general_purpose, Engine as _};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ImportedOAuthState {
    pub refresh_token: String,
    pub is_gcp_tos: bool,
    pub project_id: Option<String>,
    pub oauth_client_key: Option<String>,
}

/// Scan and import V1 data
pub async fn import_from_v1() -> Result<Vec<Account>, String> {
    use crate::modules::oauth;

    let home = dirs::home_dir().ok_or("Failed to get home directory")?;

    // V1 data directory (confirmed cross-platform consistency from utils.py)
    let v1_dir = home.join(".antigravity-agent");

    let mut imported_accounts = Vec::new();

    // Try multiple possible filenames
    let index_files = vec![
        "antigravity_accounts.json", // Directly use string literal
        "accounts.json",
    ];

    let mut found_index = false;

    for index_filename in index_files {
        let v1_accounts_path = v1_dir.join(index_filename);

        if !v1_accounts_path.exists() {
            continue;
        }

        found_index = true;
        crate::modules::logger::log_info(&format!("V1 data discovered: {:?}", v1_accounts_path));

        let content = match fs::read_to_string(&v1_accounts_path) {
            Ok(c) => c,
            Err(e) => {
                crate::modules::logger::log_warn(&format!("Failed to read index: {}", e));
                continue;
            }
        };

        let v1_index: Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                crate::modules::logger::log_warn(&format!("Failed to parse index JSON: {}", e));
                continue;
            }
        };

        // Compatible with two formats: direct map, or contains "accounts" field
        let accounts_map = if let Some(map) = v1_index.as_object() {
            if let Some(accounts) = map.get("accounts").and_then(|v| v.as_object()) {
                accounts
            } else {
                map
            }
        } else {
            continue;
        };

        for (id, acc_info) in accounts_map {
            let email_placeholder = acc_info
                .get("email")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown")
                .to_string();

            // Skip non-account keys (e.g. "current_account_id")
            if !acc_info.is_object() {
                continue;
            }

            let backup_file_str = acc_info.get("backup_file").and_then(|v| v.as_str());
            let data_file_str = acc_info.get("data_file").and_then(|v| v.as_str());

            // Prefer backup_file, then data_file
            let target_file = backup_file_str.or(data_file_str);

            if target_file.is_none() {
                crate::modules::logger::log_warn(&format!(
                    "Account {} ({}) missing data file path",
                    id, email_placeholder
                ));
                continue;
            }

            let mut backup_path = PathBuf::from(target_file.unwrap());

            // If relative path, try joining with v1_dir
            if !backup_path.exists() {
                backup_path = v1_dir.join(backup_path.file_name().unwrap_or_default());
            }

            // Try joining data/ or backups/ subdirectories again
            if !backup_path.exists() {
                let file_name = backup_path.file_name().unwrap_or_default();
                let try_backups = v1_dir.join("backups").join(file_name);
                if try_backups.exists() {
                    backup_path = try_backups;
                } else {
                    let try_accounts = v1_dir.join("accounts").join(file_name);
                    if try_accounts.exists() {
                        backup_path = try_accounts;
                    }
                }
            }

            if !backup_path.exists() {
                crate::modules::logger::log_warn(&format!(
                    "Account {} ({}) backup file not found: {:?}",
                    id, email_placeholder, backup_path
                ));
                continue;
            }

            // Read backup file
            if let Ok(backup_content) = fs::read_to_string(&backup_path) {
                if let Ok(backup_json) = serde_json::from_str::<Value>(&backup_content) {
                    // Compatible with two formats:
                    // 1. V1 backup: jetskiStateSync.agentManagerInitState -> Protobuf
                    // 2. V2/Script data: JSON containing "token" field

                    let mut refresh_token_opt = None;

                    // Try format 2
                    if let Some(token_data) = backup_json.get("token") {
                        if let Some(rt) = token_data.get("refresh_token").and_then(|v| v.as_str()) {
                            refresh_token_opt = Some(rt.to_string());
                        }
                    }

                    // Try format 1
                    if refresh_token_opt.is_none() {
                        if let Some(state_b64) = backup_json
                            .get("jetskiStateSync.agentManagerInitState")
                            .and_then(|v| v.as_str())
                        {
                            // Parse Protobuf
                            if let Ok(blob) = general_purpose::STANDARD.decode(state_b64) {
                                if let Ok(Some(oauth_data)) = protobuf::find_field(&blob, 6) {
                                    if let Ok(Some(refresh_bytes)) =
                                        protobuf::find_field(&oauth_data, 3)
                                    {
                                        if let Ok(rt) = String::from_utf8(refresh_bytes) {
                                            refresh_token_opt = Some(rt);
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(refresh_token) = refresh_token_opt {
                        crate::modules::logger::log_info(&format!(
                            "Importing account: {}",
                            email_placeholder
                        ));
                        let (email, access_token, expires_in, oauth_client_key) =
                            match oauth::refresh_access_token(&refresh_token, None).await {
                                Ok(token_resp) => {
                                    let oauth_client_key = token_resp.oauth_client_key.clone();
                                    match oauth::get_user_info(&token_resp.access_token, None).await
                                    {
                                        Ok(user_info) => (
                                            user_info.email,
                                            token_resp.access_token,
                                            token_resp.expires_in,
                                            oauth_client_key,
                                        ),
                                        Err(_) => (
                                            email_placeholder.clone(),
                                            token_resp.access_token,
                                            token_resp.expires_in,
                                            oauth_client_key,
                                        ),
                                    }
                                }
                                Err(e) => {
                                    crate::modules::logger::log_warn(&format!(
                                        "Token refresh failed (likely expired): {}",
                                        e
                                    ));
                                    (
                                        email_placeholder.clone(),
                                        "imported_access_token".to_string(),
                                        0,
                                        None,
                                    )
                                }
                            };
                        let token_data = TokenData::new(
                            access_token,
                            refresh_token,
                            expires_in,
                            Some(email.clone()),
                            None, // project_id will be fetched on demand
                            None, // session_id
                            true, // V1 tokens are Antigravity Google OAuth tokens
                            None, // V1 doesn't have id_token saved
                        )
                        .with_oauth_client_key(oauth_client_key);
                        // Name already fetched in get_user_info at line 153, but outside match scope, use None to be safe
                        match account::upsert_account(email.clone(), None, token_data) {
                            Ok(acc) => {
                                crate::modules::logger::log_info(&format!(
                                    "Import successful: {}",
                                    email
                                ));
                                imported_accounts.push(acc);
                            }
                            Err(e) => crate::modules::logger::log_error(&format!(
                                "Import save failed {}: {}",
                                email, e
                            )),
                        }
                    } else {
                        crate::modules::logger::log_warn(&format!(
                            "Account {} data file missing Refresh Token",
                            email_placeholder
                        ));
                    }
                }
            }
        }
    }

    if !found_index {
        return Err("V1 account data file not found".to_string());
    }

    Ok(imported_accounts)
}

/// Import account from custom database path
pub async fn import_from_custom_db_path(path_str: String) -> Result<Account, String> {
    use crate::modules::oauth;

    let path = PathBuf::from(path_str);
    if !path.exists() {
        return Err(format!("File does not exist: {:?}", path));
    }

    let oauth_state = extract_oauth_state_from_file(&path)?;
    let refresh_token = oauth_state.refresh_token.clone();

    // 3. Use Refresh Token to get latest Access Token and user info
    crate::modules::logger::log_info("Getting user info using Refresh Token...");
    let token_resp = oauth::refresh_access_token_with_client(
        &refresh_token,
        None,
        oauth_state.oauth_client_key.as_deref(),
    )
    .await?;
    let user_info = oauth::get_user_info(&token_resp.access_token, None).await?;

    let email = user_info.email;

    crate::modules::logger::log_info(&format!("Successfully retrieved account info: {}", email));

    let mut token_data = TokenData::new(
        token_resp.access_token,
        refresh_token,
        token_resp.expires_in,
        Some(email.clone()),
        oauth_state.project_id,
        None, // session_id will be generated in token_manager
        oauth_state.is_gcp_tos,
        token_resp.id_token,
    )
    .with_oauth_client_key(token_resp.oauth_client_key.or(oauth_state.oauth_client_key));
    token_data.normalize_consumer_unified_client();
    // 4. Add or update account
    account::upsert_account(email.clone(), user_info.name, token_data)
}

/// Scan all local Antigravity sources (Keyring/Keychain, IDE & Classic Databases, Antigravity CLI) and import all unique accounts
pub async fn import_all_local_accounts(target_ide: Option<&str>) -> Result<Vec<Account>, String> {
    use crate::modules::{integration, oauth};

    let mut imported_accounts = Vec::new();
    let mut seen_refresh_tokens = std::collections::HashSet::new();

    // 1. 系统 Keyring / Keychain（仅在未指定目标或显式为经典款时探测，避免影响单纯 IDE 导入）
    if target_ide != Some("ide") {
        if let Ok(oauth_state) = integration::read_from_system_keyring_only() {
            let refresh_token = oauth_state.refresh_token.clone();
            if !refresh_token.is_empty() && seen_refresh_tokens.insert(refresh_token.clone()) {
                crate::modules::logger::log_info(
                    "Discovered OAuth state in System Keyring/Keychain",
                );
                if let Ok(token_resp) = oauth::refresh_access_token_with_client(
                    &refresh_token,
                    None,
                    oauth_state.oauth_client_key.as_deref(),
                )
                .await
                {
                    let email = match oauth::get_user_info(&token_resp.access_token, None).await {
                        Ok(info) => info.email,
                        Err(_) => "Unknown".to_string(),
                    };
                    let mut token_data = TokenData::new(
                        token_resp.access_token,
                        refresh_token,
                        token_resp.expires_in,
                        Some(email.clone()),
                        oauth_state.project_id,
                        None,
                        oauth_state.is_gcp_tos,
                        token_resp.id_token,
                    )
                    .with_oauth_client_key(
                        token_resp.oauth_client_key.or(oauth_state.oauth_client_key),
                    );
                    token_data.normalize_consumer_unified_client();

                    if let Ok(acc) = account::upsert_account(email, None, token_data) {
                        imported_accounts.push(acc);
                    }
                }
            }
        }
    }

    // 2. Antigravity CLI (agy) 原生凭据与备份
    for oauth_state in integration::read_antigravity_cli_credentials() {
        let refresh_token = oauth_state.refresh_token.clone();
        if !refresh_token.is_empty() && seen_refresh_tokens.insert(refresh_token.clone()) {
            crate::modules::logger::log_info(
                "Discovered OAuth state in Antigravity CLI credentials",
            );
            if let Ok(token_resp) = oauth::refresh_access_token_with_client(
                &refresh_token,
                None,
                oauth_state.oauth_client_key.as_deref(),
            )
            .await
            {
                let email = match oauth::get_user_info(&token_resp.access_token, None).await {
                    Ok(info) => info.email,
                    Err(_) => "Unknown".to_string(),
                };
                let mut token_data = TokenData::new(
                    token_resp.access_token,
                    refresh_token,
                    token_resp.expires_in,
                    Some(email.clone()),
                    oauth_state.project_id,
                    None,
                    oauth_state.is_gcp_tos,
                    token_resp.id_token,
                )
                .with_oauth_client_key(
                    token_resp.oauth_client_key.or(oauth_state.oauth_client_key),
                );
                token_data.normalize_consumer_unified_client();

                if let Ok(acc) = account::upsert_account(email, None, token_data) {
                    imported_accounts.push(acc);
                }
            }
        }
    }

    // 2.5 Antigravity IDE Plugin (antigravity-acp) native credentials
    for oauth_state in integration::read_antigravity_acp_credentials() {
        let refresh_token = oauth_state.refresh_token.clone();
        if !refresh_token.is_empty() && seen_refresh_tokens.insert(refresh_token.clone()) {
            crate::modules::logger::log_info(
                "Discovered OAuth state in Antigravity ACP IDE Plugin credentials",
            );
            if let Ok(token_resp) = oauth::refresh_access_token_with_client(
                &refresh_token,
                None,
                oauth_state.oauth_client_key.as_deref(),
            )
            .await
            {
                let email = match oauth::get_user_info(&token_resp.access_token, None).await {
                    Ok(info) => info.email,
                    Err(_) => "Unknown".to_string(),
                };
                let mut token_data = TokenData::new(
                    token_resp.access_token,
                    refresh_token,
                    token_resp.expires_in,
                    Some(email.clone()),
                    oauth_state.project_id,
                    None,
                    oauth_state.is_gcp_tos,
                    token_resp.id_token,
                )
                .with_oauth_client_key(
                    token_resp.oauth_client_key.or(oauth_state.oauth_client_key),
                );
                token_data.normalize_consumer_unified_client();

                if let Ok(acc) = account::upsert_account(email, None, token_data) {
                    imported_accounts.push(acc);
                }
            }
        }
    }

    // 3. 扫描本地所有 Antigravity 数据库（同时覆盖经典款 Antigravity 与 IDE 款 Antigravity IDE）
    let candidate_paths = if target_ide.is_none() || target_ide == Some("all") {
        db::get_all_antigravity_db_paths()
    } else {
        db::get_all_candidate_db_paths(target_ide)
    };

    for db_path in candidate_paths {
        if db_path.exists() {
            if let Ok(oauth_state) = extract_oauth_state_from_file(&db_path) {
                let refresh_token = oauth_state.refresh_token.clone();
                if !refresh_token.is_empty() && seen_refresh_tokens.insert(refresh_token.clone()) {
                    crate::modules::logger::log_info(&format!(
                        "Discovered OAuth state in Antigravity DB path: {:?}",
                        db_path
                    ));
                    if let Ok(token_resp) = oauth::refresh_access_token(&refresh_token, None).await
                    {
                        let email = match oauth::get_user_info(&token_resp.access_token, None).await
                        {
                            Ok(info) => info.email,
                            Err(_) => "Unknown".to_string(),
                        };
                        let mut token_data = TokenData::new(
                            token_resp.access_token,
                            refresh_token,
                            token_resp.expires_in,
                            Some(email.clone()),
                            oauth_state.project_id,
                            None,
                            oauth_state.is_gcp_tos,
                            token_resp.id_token,
                        )
                        .with_oauth_client_key(token_resp.oauth_client_key);
                        token_data.normalize_consumer_unified_client();

                        if let Ok(acc) = account::upsert_account(email, None, token_data) {
                            imported_accounts.push(acc);
                        }
                    }
                }
            }
        }
    }

    if imported_accounts.is_empty() {
        return Err(
            "No login state data found across Antigravity Keyring, IDE/Classic databases, or CLI credentials"
                .to_string(),
        );
    }

    Ok(imported_accounts)
}

/// Import current logged-in accounts from all local sources (Keyring, candidate DBs, V1 CLI)
pub async fn import_from_db(target_ide: Option<&str>) -> Result<Account, String> {
    let accounts = import_all_local_accounts(target_ide).await?;
    accounts
        .into_iter()
        .next()
        .ok_or_else(|| "No accounts found".to_string())
}

/// Get current Refresh Token from database (common logic)
pub fn extract_refresh_token_from_file(db_path: &PathBuf) -> Result<String, String> {
    extract_oauth_state_from_file(db_path).map(|state| state.refresh_token)
}

fn extract_enterprise_project_id_from_conn(
    conn: &rusqlite::Connection,
) -> Result<Option<String>, String> {
    let entry_b64: Option<String> = conn
        .query_row(
            "SELECT value FROM ItemTable WHERE key = ?",
            ["antigravityUnifiedStateSync.enterprisePreferences"],
            |row| row.get(0),
        )
        .ok();

    let Some(entry_b64) = entry_b64 else {
        return Ok(None);
    };

    let (sentinel_key, payload) = protobuf::decode_unified_state_entry(&entry_b64)?;
    if sentinel_key != "enterpriseGcpProjectId" {
        return Ok(None);
    }

    let Some(project_bytes) = protobuf::find_field(&payload, 3)? else {
        return Ok(None);
    };

    let project_id = String::from_utf8(project_bytes)
        .map_err(|_| "enterpriseGcpProjectId is not UTF-8 encoded".to_string())?;
    if project_id.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(project_id))
    }
}

pub fn extract_oauth_state_from_file(db_path: &PathBuf) -> Result<ImportedOAuthState, String> {
    use base64::{engine::general_purpose, Engine as _};

    if !db_path.exists() {
        return Err(format!("Database file not found: {:?}", db_path));
    }

    // Connect to database
    let conn = rusqlite::Connection::open(db_path)
        .map_err(|e| format!("Failed to open database: {}", e))?;

    // 1. 尝试新版格式 (>= 1.16.5)
    // 键: antigravityUnifiedStateSync.oauthToken
    // 结构: Outer(F1) -> Inner(F2) -> Inner2(F1) -> Base64 -> OAuthInfo
    let new_format_data: Option<String> = conn
        .query_row(
            "SELECT value FROM ItemTable WHERE key = ?",
            ["antigravityUnifiedStateSync.oauthToken"],
            |row| row.get(0),
        )
        .ok();

    if let Some(outer_b64) = new_format_data {
        crate::modules::logger::log_info(
            "Detected new format database (antigravityUnifiedStateSync.oauthToken)",
        );
        let (sentinel_key, oauth_info_blob) = protobuf::decode_unified_state_entry_with_target(
            &outer_b64,
            Some("oauthTokenInfoSentinelKey"),
        )?;
        if sentinel_key != "oauthTokenInfoSentinelKey" {
            return Err(format!("Unexpected OAuth sentinel key: {}", sentinel_key));
        }

        // 解析 OAuthInfo (Field 3) -> Refresh Token
        let refresh_bytes = protobuf::find_field(&oauth_info_blob, 3)
            .map_err(|e| format!("Parsing OAuthInfo Field 3 failed: {}", e))?
            .ok_or("Refresh Token not found in OAuthInfo (Field 3)")?;

        let refresh_token = String::from_utf8(refresh_bytes)
            .map_err(|_| "Refresh Token is not UTF-8 encoded".to_string())?;
        let is_gcp_tos = protobuf::find_varint_field(&oauth_info_blob, 6)?.unwrap_or(1) != 0;
        let project_id = extract_enterprise_project_id_from_conn(&conn)?;

        return Ok(ImportedOAuthState {
            refresh_token,
            is_gcp_tos,
            project_id,
            oauth_client_key: None,
        });
    }

    // 2. 尝试旧版格式 (< 1.16.5)
    crate::modules::logger::log_info(
        "Falling back to old format database (jetskiStateSync.agentManagerInitState)",
    );
    let current_data: String = conn
        .query_row(
            "SELECT value FROM ItemTable WHERE key = ?",
            ["jetskiStateSync.agentManagerInitState"],
            |row| row.get(0),
        )
        .map_err(|_| "Login state data not found in either format".to_string())?;

    // Base64 decode
    let blob = general_purpose::STANDARD
        .decode(&current_data)
        .map_err(|e| format!("Base64 decoding failed: {}", e))?;

    // 1. Find oauthTokenInfo (Field 6)
    let oauth_data = protobuf::find_field(&blob, 6)
        .map_err(|e| format!("Protobuf parsing failed: {}", e))?
        .ok_or("OAuth data not found (Field 6)")?;

    // 2. Extract refresh_token (Field 3)
    let refresh_bytes = protobuf::find_field(&oauth_data, 3)
        .map_err(|e| format!("OAuth data parsing failed: {}", e))?
        .ok_or("Refresh Token not included in data (Field 3)")?;

    let refresh_token = String::from_utf8(refresh_bytes)
        .map_err(|_| "Refresh Token is not UTF-8 encoded".to_string())?;

    Ok(ImportedOAuthState {
        refresh_token,
        is_gcp_tos: true,
        project_id: extract_enterprise_project_id_from_conn(&conn)?,
        oauth_client_key: None,
    })
}

/// Get current Refresh Token from System Keyring or candidate databases
pub fn get_refresh_token_from_db(target_ide: Option<&str>) -> Result<String, String> {
    use crate::modules::integration;

    if integration::is_acp_target(target_ide) {
        return integration::read_acp_credentials().map(|state| state.refresh_token);
    }

    // 严禁对 IDE 目标查询系统 Keyring：
    // 系统 Keyring（如 Keychain/Secret Service）专属于原生桌面端 (>= 2.0.0) 或 CLI (agy)，
    // 基于 VS Code 架构的 Antigravity IDE 凭据严格存储在 state.vscdb 中。
    // 如果 target_ide == Some("ide")，必须直接从 IDE 数据库候选路径读取，
    // 否则后台自动同步任务会从 Keyring 读取到经典版账号，误判后逆向覆盖 IDE 的当前账号！
    if target_ide != Some("ide") {
        if let Ok(oauth_state) = integration::read_from_system_keyring() {
            return Ok(oauth_state.refresh_token);
        }
    }

    let candidate_paths = db::get_all_candidate_db_paths(target_ide);
    for db_path in candidate_paths {
        if db_path.exists() {
            if let Ok(token) = extract_refresh_token_from_file(&db_path) {
                return Ok(token);
            }
        }
    }

    Err("Login state data not found in keyring or any database format".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_refresh_token_from_db_does_not_leak_keyring_for_ide() {
        // 当查询不存在的 IDE 数据库路径时，如果指定 target_ide = Some("ide")，
        // 绝不能回退读取宿主机实际存在的系统 Keyring（如果有的话），而是必须返回未找到错误
        // 从而阻断后台任务误把 Keyring 经典账号逆向覆盖到 IDE 账号
        let result = get_refresh_token_from_db(Some("ide"));
        // 验证返回结果：如果系统中不存在真实 IDE state.vscdb，必须明确返回 Err，而绝不能是 Keyring 的值
        let candidate_paths = db::get_all_candidate_db_paths(Some("ide"));
        let has_real_db = candidate_paths.iter().any(|p| p.exists());
        if !has_real_db {
            assert!(
                result.is_err(),
                "When no IDE database exists, get_refresh_token_from_db(Some(\"ide\")) must return Err instead of falling back to system keyring"
            );
        }
    }
}
