use crate::commands::proxy::ProxyServiceState;
use std::collections::HashMap;
use tauri::State;

async fn bind_account_proxy_impl(
    state: &ProxyServiceState,
    account_id: String,
    proxy_id: String,
) -> Result<(), String> {
    let servers = state.active_axum_servers().await;
    if servers.is_empty() {
        let pool = crate::proxy::proxy_pool::get_or_init_global_proxy_pool_from_config().await;
        return pool.bind_account_to_proxy(account_id, proxy_id).await;
    }
    for server in servers {
        server
            .proxy_pool_manager
            .bind_account_to_proxy(account_id.clone(), proxy_id.clone())
            .await?;
    }
    Ok(())
}

/// Bind an account to a specific proxy
#[tauri::command]
pub async fn bind_account_proxy(
    state: State<'_, ProxyServiceState>,
    account_id: String,
    proxy_id: String,
) -> Result<(), String> {
    bind_account_proxy_impl(&state, account_id, proxy_id).await
}

async fn unbind_account_proxy_impl(
    state: &ProxyServiceState,
    account_id: String,
) -> Result<(), String> {
    let servers = state.active_axum_servers().await;
    if servers.is_empty() {
        let pool = crate::proxy::proxy_pool::get_or_init_global_proxy_pool_from_config().await;
        pool.unbind_account_proxy(account_id).await?;
        return Ok(());
    }
    for server in servers {
        server
            .proxy_pool_manager
            .unbind_account_proxy(account_id.clone())
            .await?;
    }
    Ok(())
}

/// Unbind an account from its proxy
#[tauri::command]
pub async fn unbind_account_proxy(
    state: State<'_, ProxyServiceState>,
    account_id: String,
) -> Result<(), String> {
    unbind_account_proxy_impl(&state, account_id).await
}

async fn get_account_proxy_binding_impl(
    state: &ProxyServiceState,
    account_id: String,
) -> Result<Option<String>, String> {
    if let Some(server) = state.primary_axum_server().await {
        Ok(server.proxy_pool_manager.get_account_binding(&account_id))
    } else {
        let pool = crate::proxy::proxy_pool::get_or_init_global_proxy_pool_from_config().await;
        Ok(pool.get_account_binding(&account_id))
    }
}

/// Get the proxy binding for a specific account
#[tauri::command]
pub async fn get_account_proxy_binding(
    state: State<'_, ProxyServiceState>,
    account_id: String,
) -> Result<Option<String>, String> {
    get_account_proxy_binding_impl(&state, account_id).await
}

async fn get_all_account_bindings_impl(
    state: &ProxyServiceState,
) -> Result<HashMap<String, String>, String> {
    if let Some(server) = state.primary_axum_server().await {
        Ok(server.proxy_pool_manager.get_all_bindings_snapshot())
    } else {
        let pool = crate::proxy::proxy_pool::get_or_init_global_proxy_pool_from_config().await;
        Ok(pool.get_all_bindings_snapshot())
    }
}

/// Get all account proxy bindings
#[tauri::command]
pub async fn get_all_account_bindings(
    state: State<'_, ProxyServiceState>,
) -> Result<HashMap<String, String>, String> {
    get_all_account_bindings_impl(&state).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::config::ProxyEntry;

    #[tokio::test]
    async fn offline_account_proxy_bindings_work_and_persist_without_running_server() {
        let _guard = crate::modules::config::TestDataDirGuard::new("proxy_pool_offline");

        crate::modules::config::update_app_config(|cfg| {
            cfg.proxy.proxy_pool.proxies = vec![ProxyEntry {
                id: "proxy-us".to_string(),
                name: "US Node".to_string(),
                url: "http://127.0.0.1:18080".to_string(),
                skip_tls_verify: false,
                auth: None,
                enabled: true,
                priority: 1,
                tags: Vec::new(),
                max_accounts: None,
                health_check_url: None,
                last_check_time: None,
                is_healthy: true,
                latency: None,
            }];
            cfg.proxy
                .proxy_pool
                .account_bindings
                .insert("acc-existing".to_string(), "proxy-us".to_string());
        })
        .expect("seed offline proxy pool config");

        let state = ProxyServiceState::new();

        let initial = get_all_account_bindings_impl(&state)
            .await
            .expect("loading bindings when proxy service stopped must succeed");
        assert_eq!(
            initial.get("acc-existing").map(String::as_str),
            Some("proxy-us")
        );

        bind_account_proxy_impl(&state, "acc-new".to_string(), "proxy-us".to_string())
            .await
            .expect("binding account when proxy service stopped must succeed");

        assert_eq!(
            get_account_proxy_binding_impl(&state, "acc-new".to_string())
                .await
                .expect("querying single binding offline must succeed"),
            Some("proxy-us".to_string())
        );

        let after_bind = crate::modules::config::load_app_config().unwrap();
        assert_eq!(
            after_bind
                .proxy
                .proxy_pool
                .account_bindings
                .get("acc-new")
                .map(String::as_str),
            Some("proxy-us")
        );

        unbind_account_proxy_impl(&state, "acc-new".to_string())
            .await
            .expect("unbinding account offline must succeed");
        assert_eq!(
            get_account_proxy_binding_impl(&state, "acc-new".to_string())
                .await
                .unwrap(),
            None
        );

        let after_unbind = crate::modules::config::load_app_config().unwrap();
        assert!(!after_unbind
            .proxy
            .proxy_pool
            .account_bindings
            .contains_key("acc-new"));
    }
}
