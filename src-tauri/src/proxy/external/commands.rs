use crate::commands::proxy::ProxyServiceState;
use crate::proxy::external::client::{clear_external_client_cache, EgressContext};
use crate::proxy::external::config::{ExternalApiConfig, ExternalProvider};
use crate::proxy::external::health::{
    check_provider_health, fetch_provider_models, test_provider_model, ModelTestResult,
    ProviderHealthResult,
};
use crate::proxy::server::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use futures::stream::{self, StreamExt};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Debug, Deserialize)]
pub struct ProviderActionPayload {
    #[serde(default)]
    pub provider: Option<ExternalProvider>,
    #[serde(default, alias = "providerId")]
    pub provider_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TestModelPayload {
    #[serde(default)]
    pub provider: Option<ExternalProvider>,
    #[serde(default, alias = "providerId")]
    pub provider_id: Option<String>,
    pub model: String,
}

#[derive(Debug, Deserialize)]
pub struct SaveExternalConfigPayload {
    pub config: ExternalApiConfig,
}

fn load_external_config_from_disk() -> Result<ExternalApiConfig, String> {
    let cfg = crate::modules::config::load_app_config()?;
    Ok(cfg.proxy.external_api)
}

async fn persist_external_config(
    new_cfg: ExternalApiConfig,
    proxy_state: Option<&ProxyServiceState>,
    app_state: Option<&AppState>,
) -> Result<ExternalApiConfig, String> {
    let _pub_lock = crate::modules::config::lock_config_publication().await?;
    let saved_clone = new_cfg.clone();
    let updated_app_cfg = crate::modules::config::update_app_config(move |cfg| {
        cfg.proxy.external_api = saved_clone;
    })?;
    let saved = updated_app_cfg.proxy.external_api;

    clear_external_client_cache();

    if let Some(state) = app_state {
        state.external_router.update_config(saved.clone()).await;
        for p in &saved.providers {
            state.external_router.clear_cooldowns(&p.id);
        }
    }
    if let Some(ps) = proxy_state {
        for server in ps.active_axum_servers().await {
            server.update_external_api(saved.clone()).await;
        }
    }

    Ok(saved)
}

async fn resolve_provider_arg(
    payload_provider: Option<ExternalProvider>,
    payload_id: Option<String>,
    app_state: Option<&AppState>,
) -> Result<ExternalProvider, String> {
    if let Some(p) = payload_provider {
        return Ok(p);
    }
    let id = payload_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing provider or provider_id".to_string())?;

    if let Some(state) = app_state {
        let cfg = state.external_router.get_config().await;
        if let Some(found) = cfg.providers.into_iter().find(|p| p.id == id) {
            return Ok(found);
        }
    }

    let cfg = load_external_config_from_disk()?;
    cfg.providers
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| format!("External provider '{}' not found", id))
}

async fn apply_health_results_to_config(
    results: &[ProviderHealthResult],
    proxy_state: Option<&ProxyServiceState>,
    app_state: Option<&AppState>,
) -> Result<(), String> {
    if results.is_empty() {
        return Ok(());
    }
    let map: HashMap<String, &ProviderHealthResult> =
        results.iter().map(|r| (r.provider_id.clone(), r)).collect();

    let _pub_lock = crate::modules::config::lock_config_publication().await?;
    let updated_app_cfg = crate::modules::config::update_app_config(move |cfg| {
        for p in &mut cfg.proxy.external_api.providers {
            if let Some(res) = map.get(&p.id) {
                p.last_check_at = Some(res.checked_at);
                p.last_latency_ms = Some(res.latency_ms);
                p.last_error = res.error.clone();
                p.status = res.status.clone();
            }
        }
    })?;
    let saved = updated_app_cfg.proxy.external_api;
    if let Some(state) = app_state {
        state.external_router.update_config(saved.clone()).await;
    }
    if let Some(ps) = proxy_state {
        for server in ps.active_axum_servers().await {
            server.update_external_api(saved.clone()).await;
        }
    }
    Ok(())
}

// ============================================================================
// Tauri Commands
// ============================================================================

#[tauri::command]
pub async fn get_external_api_config() -> Result<ExternalApiConfig, String> {
    load_external_config_from_disk()
}

#[tauri::command]
pub async fn save_external_api_config(
    proxy_state: tauri::State<'_, ProxyServiceState>,
    config: ExternalApiConfig,
) -> Result<ExternalApiConfig, String> {
    persist_external_config(config, Some(&proxy_state), None).await
}

#[tauri::command]
pub async fn check_external_provider_health(
    proxy_state: tauri::State<'_, ProxyServiceState>,
    provider: Option<ExternalProvider>,
    provider_id: Option<String>,
) -> Result<ProviderHealthResult, String> {
    let target = resolve_provider_arg(provider, provider_id.clone(), None).await?;
    let ctx = match proxy_state.primary_axum_server().await {
        Some(srv) => srv.egress_context().await,
        None => EgressContext::from_disk_config(),
    };
    let result = check_provider_health(&ctx, &target).await;
    if provider_id.is_some() || !target.id.is_empty() {
        let _ =
            apply_health_results_to_config(std::slice::from_ref(&result), Some(&proxy_state), None)
                .await;
    }
    Ok(result)
}

#[tauri::command]
pub async fn check_all_external_providers(
    proxy_state: tauri::State<'_, ProxyServiceState>,
) -> Result<Vec<ProviderHealthResult>, String> {
    let cfg = load_external_config_from_disk()?;
    let ctx = match proxy_state.primary_axum_server().await {
        Some(srv) => srv.egress_context().await,
        None => EgressContext::from_disk_config(),
    };
    let targets: Vec<ExternalProvider> = cfg.providers.into_iter().filter(|p| p.enabled).collect();
    let results: Vec<ProviderHealthResult> = stream::iter(targets)
        .map(|provider| {
            let c = ctx.clone();
            async move { check_provider_health(&c, &provider).await }
        })
        .buffer_unordered(4)
        .collect()
        .await;

    apply_health_results_to_config(&results, Some(&proxy_state), None).await?;
    Ok(results)
}

#[tauri::command]
pub async fn fetch_external_provider_models(
    proxy_state: tauri::State<'_, ProxyServiceState>,
    provider: Option<ExternalProvider>,
    provider_id: Option<String>,
) -> Result<Vec<String>, String> {
    let target = resolve_provider_arg(provider, provider_id, None).await?;
    let ctx = match proxy_state.primary_axum_server().await {
        Some(srv) => srv.egress_context().await,
        None => EgressContext::from_disk_config(),
    };
    fetch_provider_models(&ctx, &target).await
}

#[tauri::command]
pub async fn test_external_provider_model(
    proxy_state: tauri::State<'_, ProxyServiceState>,
    provider: Option<ExternalProvider>,
    provider_id: Option<String>,
    model: String,
) -> Result<ModelTestResult, String> {
    let target = resolve_provider_arg(provider, provider_id, None).await?;
    let ctx = match proxy_state.primary_axum_server().await {
        Some(srv) => srv.egress_context().await,
        None => EgressContext::from_disk_config(),
    };
    Ok(test_provider_model(&ctx, &target, model.trim()).await)
}

// ============================================================================
// Axum Admin HTTP Handlers (Web / Headless Parity)
// ============================================================================

pub async fn admin_get_external_api_config(State(state): State<AppState>) -> impl IntoResponse {
    match load_external_config_from_disk() {
        Ok(cfg) => Json(cfg).into_response(),
        Err(_) => Json(state.external_router.get_config().await).into_response(),
    }
}

pub async fn admin_save_external_api_config(
    State(state): State<AppState>,
    Json(payload): Json<SaveExternalConfigPayload>,
) -> impl IntoResponse {
    match persist_external_config(payload.config, None, Some(&state)).await {
        Ok(saved) => Json(saved).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

pub async fn admin_check_external_provider_health(
    State(state): State<AppState>,
    Json(payload): Json<ProviderActionPayload>,
) -> impl IntoResponse {
    let target =
        match resolve_provider_arg(payload.provider, payload.provider_id.clone(), Some(&state))
            .await
        {
            Ok(p) => p,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": e })),
                )
                    .into_response();
            }
        };
    let ctx = EgressContext::from_state(&state).await;
    let res = check_provider_health(&ctx, &target).await;
    let _ = apply_health_results_to_config(std::slice::from_ref(&res), None, Some(&state)).await;
    Json(res).into_response()
}

pub async fn admin_check_all_external_providers(
    State(state): State<AppState>,
) -> impl IntoResponse {
    let cfg = state.external_router.get_config().await;
    let ctx = EgressContext::from_state(&state).await;
    let targets: Vec<ExternalProvider> = cfg.providers.into_iter().filter(|p| p.enabled).collect();
    let results: Vec<ProviderHealthResult> = stream::iter(targets)
        .map(|provider| {
            let c = ctx.clone();
            async move { check_provider_health(&c, &provider).await }
        })
        .buffer_unordered(4)
        .collect()
        .await;
    if let Err(e) = apply_health_results_to_config(&results, None, Some(&state)).await {
        tracing::warn!("Failed to persist external health results: {}", e);
    }
    Json(results).into_response()
}

pub async fn admin_fetch_external_provider_models(
    State(state): State<AppState>,
    Json(payload): Json<ProviderActionPayload>,
) -> impl IntoResponse {
    let target =
        match resolve_provider_arg(payload.provider, payload.provider_id, Some(&state)).await {
            Ok(p) => p,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": e })),
                )
                    .into_response();
            }
        };
    let ctx = EgressContext::from_state(&state).await;
    match fetch_provider_models(&ctx, &target).await {
        Ok(models) => Json(models).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

pub async fn admin_test_external_provider_model(
    State(state): State<AppState>,
    Json(payload): Json<TestModelPayload>,
) -> impl IntoResponse {
    let target =
        match resolve_provider_arg(payload.provider, payload.provider_id, Some(&state)).await {
            Ok(p) => p,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": e })),
                )
                    .into_response();
            }
        };
    let ctx = EgressContext::from_state(&state).await;
    let res = test_provider_model(&ctx, &target, payload.model.trim()).await;
    Json(res).into_response()
}
