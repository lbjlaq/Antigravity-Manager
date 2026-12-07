use crate::proxy::external::client::{resolve_external_http_client_with_context, EgressContext};
use crate::proxy::external::config::{
    normalize_external_base_url, ExternalProtocol, ExternalProvider,
};
use crate::proxy::external::passthrough::build_target_url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderHealthResult {
    pub provider_id: String,
    pub ok: bool,
    pub status: String,
    pub latency_ms: u64,
    pub models: Vec<String>,
    pub model_count: usize,
    pub error: Option<String>,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelTestResult {
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    pub preview: Option<String>,
    pub error: Option<String>,
}

pub fn build_models_url(base_url: &str, protocol: ExternalProtocol) -> String {
    let mut trimmed = normalize_external_base_url(base_url)
        .unwrap_or_else(|_| base_url.trim().trim_end_matches('/').to_string());
    for suffix in ["/chat/completions", "/responses", "/messages"] {
        if let Some(stripped) = trimmed.strip_suffix(suffix) {
            trimmed = stripped.to_string();
            break;
        }
    }

    let has_path = url::Url::parse(&trimmed)
        .map(|u| !u.path().trim_matches('/').is_empty())
        .unwrap_or(false);

    match protocol {
        ExternalProtocol::Gemini => {
            if trimmed.ends_with("/models") {
                trimmed
            } else if !has_path {
                format!("{}/v1beta/models", trimmed)
            } else {
                format!("{}/models", trimmed)
            }
        }
        ExternalProtocol::OpenaiChat
        | ExternalProtocol::OpenaiResponses
        | ExternalProtocol::Anthropic => {
            if trimmed.ends_with("/models") {
                trimmed
            } else if !has_path {
                format!("{}/v1/models", trimmed)
            } else {
                format!("{}/models", trimmed)
            }
        }
    }
}

fn resolve_provider_probe_key(provider: &ExternalProvider) -> Result<String, String> {
    provider
        .api_keys
        .iter()
        .find(|k| k.enabled && !k.key.trim().is_empty())
        .map(|k| k.key.trim().to_string())
        .or_else(|| provider.is_local_endpoint().then(String::new))
        .ok_or_else(|| "No enabled API key configured".to_string())
}

fn apply_provider_auth_and_headers(
    mut req: rquest::RequestBuilder,
    provider: &ExternalProvider,
    key: &str,
) -> rquest::RequestBuilder {
    match provider.protocol {
        ExternalProtocol::OpenaiChat | ExternalProtocol::OpenaiResponses => {
            if !key.is_empty() {
                req = req.header("Authorization", format!("Bearer {}", key));
            }
        }
        ExternalProtocol::Anthropic => {
            if !key.is_empty() {
                req = req.header("x-api-key", key);
            }
            req = req.header("anthropic-version", "2023-06-01");
        }
        ExternalProtocol::Gemini => {
            if !key.is_empty() {
                req = req.header("x-goog-api-key", key);
            }
        }
    }
    for (k, v) in &provider.custom_headers {
        if !k.trim().is_empty() {
            req = req.header(k.trim(), v.as_str());
        }
    }
    req
}

pub async fn fetch_provider_models(
    ctx: &EgressContext,
    provider: &ExternalProvider,
) -> Result<Vec<String>, String> {
    let normalized_base = normalize_external_base_url(&provider.base_url)?;
    let key = resolve_provider_probe_key(provider)?;

    let timeout_secs = provider.timeout_secs.unwrap_or(20).clamp(5, 120);
    let client = resolve_external_http_client_with_context(ctx, provider, timeout_secs).await?;
    let url = build_models_url(&normalized_base, provider.protocol);

    let req = apply_provider_auth_and_headers(client.get(&url), provider, &key);

    let resp = req
        .send()
        .await
        .map_err(|e| format!("Network request failed: {}", e))?;
    let status = resp.status().as_u16();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("Failed to read response body: {}", e))?;

    if !(200..300).contains(&status) {
        let preview: String = text.chars().take(240).collect();
        return Err(format!("HTTP {}: {}", status, preview));
    }

    let val: Value =
        serde_json::from_str(&text).map_err(|e| format!("Invalid JSON response: {}", e))?;

    let mut ids = Vec::new();
    if let Some(arr) = val.get("data").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                let id = id.trim();
                if !id.is_empty() {
                    ids.push(id.to_string());
                }
            }
        }
    } else if let Some(arr) = val.get("models").and_then(Value::as_array) {
        for item in arr {
            let raw = item
                .get("id")
                .and_then(Value::as_str)
                .or_else(|| item.get("name").and_then(Value::as_str));
            if let Some(name) = raw {
                let clean = name.trim().strip_prefix("models/").unwrap_or(name.trim());
                if !clean.is_empty() {
                    ids.push(clean.to_string());
                }
            }
        }
    }

    ids.sort();
    ids.dedup();
    Ok(ids)
}

pub async fn check_provider_health(
    ctx: &EgressContext,
    provider: &ExternalProvider,
) -> ProviderHealthResult {
    let start = Instant::now();
    let checked_at = chrono::Utc::now().timestamp();
    match fetch_provider_models(ctx, provider).await {
        Ok(models) => {
            let latency_ms = start.elapsed().as_millis() as u64;
            let model_count = models.len();
            ProviderHealthResult {
                provider_id: provider.id.clone(),
                ok: true,
                status: "healthy".to_string(),
                latency_ms,
                models,
                model_count,
                error: None,
                checked_at,
            }
        }
        Err(err) => {
            let latency_ms = start.elapsed().as_millis() as u64;
            ProviderHealthResult {
                provider_id: provider.id.clone(),
                ok: false,
                status: "error".to_string(),
                latency_ms,
                models: Vec::new(),
                model_count: 0,
                error: Some(err),
                checked_at,
            }
        }
    }
}

pub async fn test_provider_model(
    ctx: &EgressContext,
    provider: &ExternalProvider,
    upstream_model: &str,
) -> ModelTestResult {
    let start = Instant::now();
    let key = match resolve_provider_probe_key(provider) {
        Ok(k) => k,
        Err(err) => {
            return ModelTestResult {
                ok: false,
                status_code: None,
                latency_ms: 0,
                preview: None,
                error: Some(err),
            }
        }
    };

    let normalized_base = match normalize_external_base_url(&provider.base_url) {
        Ok(u) => u,
        Err(err) => {
            return ModelTestResult {
                ok: false,
                status_code: None,
                latency_ms: 0,
                preview: None,
                error: Some(err),
            }
        }
    };

    let timeout_secs = provider.timeout_secs.unwrap_or(30).clamp(5, 120);
    let client = match resolve_external_http_client_with_context(ctx, provider, timeout_secs).await
    {
        Ok(c) => c,
        Err(e) => {
            return ModelTestResult {
                ok: false,
                status_code: None,
                latency_ms: start.elapsed().as_millis() as u64,
                preview: None,
                error: Some(e),
            }
        }
    };

    let url = build_target_url(
        &normalized_base,
        provider.protocol,
        upstream_model,
        Some("generateContent"),
        false,
    );

    let body = match provider.protocol {
        ExternalProtocol::OpenaiChat => json!({
            "model": upstream_model,
            "messages": [{ "role": "user", "content": "Reply with OK" }],
            "max_tokens": 16,
            "stream": false
        }),
        ExternalProtocol::OpenaiResponses => json!({
            "model": upstream_model,
            "input": "Reply with OK",
            "max_output_tokens": 16,
            "stream": false
        }),
        ExternalProtocol::Anthropic => json!({
            "model": upstream_model,
            "max_tokens": 16,
            "messages": [{ "role": "user", "content": "Reply with OK" }],
            "stream": false
        }),
        ExternalProtocol::Gemini => json!({
            "contents": [{ "role": "user", "parts": [{ "text": "Reply with OK" }] }],
            "generationConfig": { "maxOutputTokens": 16 }
        }),
    };

    let req = apply_provider_auth_and_headers(
        client
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&body),
        provider,
        &key,
    );

    match req.send().await {
        Ok(resp) => {
            let status_code = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            let latency_ms = start.elapsed().as_millis() as u64;
            if (200..300).contains(&status_code) {
                let preview: String = text.chars().take(240).collect();
                ModelTestResult {
                    ok: true,
                    status_code: Some(status_code),
                    latency_ms,
                    preview: Some(preview),
                    error: None,
                }
            } else {
                let err_preview: String = text.chars().take(240).collect();
                ModelTestResult {
                    ok: false,
                    status_code: Some(status_code),
                    latency_ms,
                    preview: None,
                    error: Some(format!("HTTP {}: {}", status_code, err_preview)),
                }
            }
        }
        Err(e) => ModelTestResult {
            ok: false,
            status_code: None,
            latency_ms: start.elapsed().as_millis() as u64,
            preview: None,
            error: Some(format!("Request error: {}", e)),
        },
    }
}

/// 在「支持模型与集成」自动调度测活中，尝试探测匹配该模型的外部 API 渠道。
/// - `post_native_only == false`: 仅探测高优（`pre_native`）候选
/// - `post_native_only == true`: 探测后置降级（`post_native`）候选（例如外部独有模型或原生不可用）
pub async fn try_probe_external_for_model(
    router: &crate::proxy::external::ExternalRouter,
    ctx: &EgressContext,
    model: &str,
    post_native_only: bool,
) -> Option<crate::proxy::handlers::warmup::WarmupResponse> {
    if !router.is_enabled().await {
        return None;
    }

    for protocol in [
        ExternalProtocol::OpenaiChat,
        ExternalProtocol::Anthropic,
        ExternalProtocol::Gemini,
        ExternalProtocol::OpenaiResponses,
    ] {
        let plan = router.plan_route(model, protocol).await;
        let list = if post_native_only {
            &plan.post_native
        } else {
            &plan.pre_native
        };
        if let Some(cand) = list.first() {
            let res = test_provider_model(ctx, &cand.provider, &cand.upstream_model).await;
            return Some(crate::proxy::handlers::warmup::WarmupResponse {
                success: res.ok,
                message: if res.ok {
                    format!("外部渠道 {} 连通性测试成功", cand.provider.name)
                } else {
                    res.error
                        .clone()
                        .unwrap_or_else(|| "外部渠道测试失败".to_string())
                },
                log_id: None,
                duration_ms: Some(res.latency_ms),
                status: res.status_code,
                account_email: Some(format!("ext:{}", cand.provider.name)),
                account_id: Some(cand.provider.id.clone()),
                is_retired: None,
                error: res.error,
                is_server_error: res.status_code.map(|c| c >= 500),
                error_type: None,
            });
        }
    }

    None
}
