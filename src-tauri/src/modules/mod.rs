pub mod account;
pub mod account_service;
pub mod codex_accounts;
pub mod freepi_accounts;
pub mod qwen_accounts;
pub mod workbuddy_accounts;
pub mod zcode_accounts;
pub mod auto_refresh;
pub mod auto_switch;
pub mod cache;
pub mod cli_handler;
pub mod cloudflared;
pub mod config;
pub mod db;
pub mod device;
pub mod hub_version;
pub mod i18n;
pub mod integration;
pub mod lightweight;
pub mod log_bridge;
pub mod logger;
pub mod memory_stats;
pub mod migration;
pub mod oauth;
pub mod oauth_server;
pub mod probe;
pub mod process;
pub mod proxy_db;
pub mod quota;
pub mod scheduler;
pub mod security_db;
pub mod startup_quiet;
pub mod startup_refresh;
pub mod token_stats;
pub mod tray;
pub mod update_checker;
pub mod user_token_db;
pub mod version;
pub mod wsl_sync;

use crate::models;

// Re-export commonly used functions to the top level of the modules namespace for easy external calling
pub use account::*;
pub use config::*;
#[allow(unused_imports)]
pub use logger::*;
#[allow(unused_imports)]
pub use quota::*;
// pub use device::*;

pub async fn fetch_quota(
    access_token: &str,
    email: &str,
    account_id: Option<&str>,
) -> crate::error::AppResult<(models::QuotaData, Option<String>)> {
    quota::fetch_quota(access_token, email, account_id).await
}
