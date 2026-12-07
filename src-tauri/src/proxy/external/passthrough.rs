use crate::proxy::external::client::resolve_external_http_client;
use crate::proxy::external::config::{normalize_external_base_url, ExternalProtocol};
use crate::proxy::external::router::{ExternalCandidate, ExternalRouter, RoutePlan};
use crate::proxy::middleware::auth::UserTokenIdentity;
use crate::proxy::monitor::UpstreamRequestBodyHolder;
use crate::proxy::server::AppState;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

/// 统一按模型优先级调度前置外部渠道 -> 原生账号池 -> 后置外部降级渠道
#[allow(clippy::too_many_arguments)]
pub async fn dispatch_with_external_routing<F, Fut>(
    state: &AppState,
    plan: &RoutePlan,
    incoming_protocol: ExternalProtocol,
    protocol_label: &str,
    requested_model: &str,
    incoming_headers: &HeaderMap,
    original_body: &Value,
    gemini_method: Option<&str>,
    upstream_recorder: Option<&UpstreamRequestBodyHolder>,
    user_identity: Option<&UserTokenIdentity>,
    run_native: F,
) -> Response
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Response>,
{
    if let Err(rejection) = crate::proxy::handlers::common::enforce_token_model_access(
        user_identity,
        requested_model,
        None,
        protocol_label,
        upstream_recorder,
    ) {
        return rejection;
    }

    // 1. 尝试高于原生优先级的外部渠道
    if !plan.pre_native.is_empty() {
        match execute_external_candidates(
            state,
            &state.external_router,
            &plan.pre_native,
            incoming_protocol,
            incoming_headers,
            original_body,
            gemini_method,
            upstream_recorder,
        )
        .await
        {
            Ok(resp) => return resp,
            Err(err_resp) => {
                let has_fallback =
                    plan.fallback_on_error && (plan.allow_native || !plan.post_native.is_empty());
                if !has_fallback {
                    return err_resp;
                }
                tracing::warn!(
                    model = %requested_model,
                    status = %err_resp.status(),
                    "Pre-native external provider(s) failed, falling back"
                );
            }
        }
    }

    // 2. 尝试原生 Antigravity 账号池
    if plan.allow_native {
        let native_resp = run_native().await;
        if !(plan.fallback_on_error
            && !plan.post_native.is_empty()
            && should_fallback_after_native(native_resp.status()))
        {
            return native_resp;
        }
        tracing::warn!(
            model = %requested_model,
            status = %native_resp.status(),
            "Native Antigravity route failed/exhausted, failing over to external provider(s)"
        );
    }

    // 3. 尝试后置外部降级渠道
    if !plan.post_native.is_empty() {
        return match execute_external_candidates(
            state,
            &state.external_router,
            &plan.post_native,
            incoming_protocol,
            incoming_headers,
            original_body,
            gemini_method,
            upstream_recorder,
        )
        .await
        {
            Ok(resp) | Err(resp) => resp,
        };
    }

    build_json_error(
        StatusCode::BAD_GATEWAY,
        "no_available_route",
        format!("No available route for model '{}'", requested_model),
    )
}

/// 判断原生链路响应状态码是否应当触发降级到后置外部渠道
pub fn should_fallback_after_native(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::NOT_FOUND
        || status == StatusCode::BAD_REQUEST
        || status == StatusCode::FORBIDDEN
        || status == StatusCode::BAD_GATEWAY
        || status == StatusCode::SERVICE_UNAVAILABLE
        || status == StatusCode::GATEWAY_TIMEOUT
        || status == StatusCode::INTERNAL_SERVER_ERROR
}

/// 构造外部渠道目标请求 URL
pub fn build_target_url(
    base_url: &str,
    protocol: ExternalProtocol,
    upstream_model: &str,
    gemini_method: Option<&str>,
    is_stream: bool,
) -> String {
    let normalized = normalize_external_base_url(base_url)
        .unwrap_or_else(|_| base_url.trim().trim_end_matches('/').to_string());
    let trimmed = normalized.trim_end_matches('/');
    let has_path = url::Url::parse(trimmed)
        .map(|u| {
            let p = u.path().trim_matches('/');
            !p.is_empty()
        })
        .unwrap_or(false);

    match protocol {
        ExternalProtocol::OpenaiChat => {
            if trimmed.ends_with("/chat/completions") {
                trimmed.to_string()
            } else if !has_path {
                format!("{}/v1/chat/completions", trimmed)
            } else {
                format!("{}/chat/completions", trimmed)
            }
        }
        ExternalProtocol::OpenaiResponses => {
            if trimmed.ends_with("/responses") {
                trimmed.to_string()
            } else if !has_path {
                format!("{}/v1/responses", trimmed)
            } else {
                format!("{}/responses", trimmed)
            }
        }
        ExternalProtocol::Anthropic => {
            if trimmed.ends_with("/messages") {
                trimmed.to_string()
            } else if !has_path {
                format!("{}/v1/messages", trimmed)
            } else {
                format!("{}/messages", trimmed)
            }
        }
        ExternalProtocol::Gemini => {
            let method = gemini_method.unwrap_or(if is_stream {
                "streamGenerateContent"
            } else {
                "generateContent"
            });
            let base_models = if trimmed.ends_with("/models") {
                trimmed.to_string()
            } else if !has_path {
                format!("{}/v1beta/models", trimmed)
            } else {
                format!("{}/models", trimmed)
            };
            let endpoint = format!("{}/{}:{}", base_models, upstream_model, method);
            if method == "streamGenerateContent" {
                format!("{}?alt=sse", endpoint)
            } else {
                endpoint
            }
        }
    }
}

/// 依次尝试执行外部渠道候选列表，返回首个成功响应或最后一个错误响应
#[allow(clippy::too_many_arguments)]
pub async fn execute_external_candidates(
    state: &AppState,
    router: &ExternalRouter,
    candidates: &[ExternalCandidate],
    incoming_protocol: ExternalProtocol,
    incoming_headers: &HeaderMap,
    original_body: &Value,
    gemini_method: Option<&str>,
    upstream_recorder: Option<&UpstreamRequestBodyHolder>,
) -> Result<Response, Response> {
    if candidates.is_empty() {
        return Err(build_json_error(
            StatusCode::BAD_GATEWAY,
            "external_no_candidates",
            "No external provider candidates available".to_string(),
        ));
    }

    let mut last_error_response: Option<Response> = None;

    for (idx, candidate) in candidates.iter().enumerate() {
        let has_more = idx + 1 < candidates.len();
        match execute_single_candidate(
            state,
            router,
            candidate,
            incoming_protocol,
            incoming_headers,
            original_body,
            gemini_method,
            upstream_recorder,
        )
        .await
        {
            Ok(resp) => return Ok(resp),
            Err((retryable_across_providers, err_resp)) => {
                if !retryable_across_providers || !has_more {
                    return Err(err_resp);
                }
                tracing::warn!(
                    provider = %candidate.provider.name,
                    model = %candidate.upstream_model,
                    "External provider failed, failing over to next candidate"
                );
                last_error_response = Some(err_resp);
            }
        }
    }

    Err(last_error_response.unwrap_or_else(|| {
        build_json_error(
            StatusCode::BAD_GATEWAY,
            "external_upstream_failed",
            "All external providers failed".to_string(),
        )
    }))
}

#[allow(clippy::too_many_arguments)]
async fn execute_single_candidate(
    state: &AppState,
    router: &ExternalRouter,
    candidate: &ExternalCandidate,
    incoming_protocol: ExternalProtocol,
    incoming_headers: &HeaderMap,
    original_body: &Value,
    gemini_method: Option<&str>,
    upstream_recorder: Option<&UpstreamRequestBodyHolder>,
) -> Result<Response, (bool, Response)> {
    let provider = &candidate.provider;
    let keys = router.select_ordered_keys(provider);
    if keys.is_empty() {
        return Err((
            true,
            build_json_error(
                StatusCode::BAD_GATEWAY,
                "external_no_keys",
                format!(
                    "External provider '{}' has no enabled API keys",
                    provider.name
                ),
            ),
        ));
    }

    let timeout_secs = candidate
        .model_entry
        .timeout_secs
        .or(provider.timeout_secs)
        .unwrap_or(state.request_timeout.max(30));

    let client = resolve_external_http_client(state, provider, timeout_secs)
        .await
        .map_err(|e| {
            (
                true,
                build_json_error(
                    StatusCode::BAD_GATEWAY,
                    "external_egress_error",
                    format!(
                        "Failed to resolve egress client for '{}': {}",
                        provider.name, e
                    ),
                ),
            )
        })?;

    let normalized_base = normalize_external_base_url(&provider.base_url).map_err(|e| {
        (
            false,
            build_json_error(
                StatusCode::BAD_REQUEST,
                "external_invalid_url",
                format!("Invalid base_url for '{}': {}", provider.name, e),
            ),
        )
    })?;

    let is_cross_protocol = incoming_protocol != provider.protocol;
    let (payload, is_stream) = if is_cross_protocol {
        crate::proxy::external::bridge::convert_request_body(
            incoming_protocol,
            provider.protocol,
            original_body,
            &candidate.upstream_model,
            candidate.model_entry.max_tokens_override,
            gemini_method,
        )
        .map_err(|e| {
            (
                false,
                build_json_error(
                    StatusCode::BAD_REQUEST,
                    "protocol_bridge_error",
                    format!(
                        "Failed to convert request ({:?} -> {:?}): {}",
                        incoming_protocol, provider.protocol, e
                    ),
                ),
            )
        })?
    } else {
        let mut direct_payload = original_body.clone();
        rewrite_request_payload(&mut direct_payload, candidate);
        let stream_flag = detect_wants_stream(&direct_payload, provider.protocol, gemini_method);
        (direct_payload, stream_flag)
    };

    let effective_gemini_method = if is_cross_protocol {
        None
    } else {
        gemini_method
    };
    let target_url = build_target_url(
        &normalized_base,
        provider.protocol,
        &candidate.upstream_model,
        effective_gemini_method,
        is_stream,
    );

    if let Some(holder) = upstream_recorder {
        if let Ok(serialized) = serde_json::to_string(&payload) {
            holder.set(serialized);
        }
    }

    let payload_bytes = serde_json::to_vec(&payload).map_err(|e| {
        (
            false,
            build_json_error(
                StatusCode::BAD_REQUEST,
                "invalid_payload",
                format!("Failed to serialize upstream request: {}", e),
            ),
        )
    })?;

    let mut last_err: Option<(bool, Response)> = None;

    for key_entry in keys {
        let mut req = client
            .post(&target_url)
            .header("Content-Type", "application/json")
            .body(payload_bytes.clone());

        req = apply_protocol_headers(
            req,
            provider.protocol,
            key_entry.key.trim(),
            incoming_headers,
            &provider.custom_headers,
        );

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                router.mark_key_cooldown(&provider.id, &key_entry.id, 30);
                tracing::warn!(
                    provider = %provider.name,
                    key_id = %key_entry.id,
                    error = %e,
                    "External upstream network error"
                );
                last_err = Some((
                    true,
                    build_json_error(
                        StatusCode::BAD_GATEWAY,
                        "external_network_error",
                        format!("Upstream request to '{}' failed: {}", provider.name, e),
                    ),
                ));
                continue;
            }
        };

        let status =
            StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);

        if status.is_success() {
            return build_success_response(resp, status, candidate, incoming_protocol, is_stream)
                .await
                .map_err(|e| (true, e));
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json")
            .to_string();
        let err_bytes = resp.bytes().await.unwrap_or_default();

        let (cooldown_secs, retry_next_key, retry_next_provider) = classify_http_error(status);
        if cooldown_secs > 0 {
            router.mark_key_cooldown(&provider.id, &key_entry.id, cooldown_secs);
        }

        let err_resp =
            build_passthrough_error_response(status, &content_type, err_bytes.to_vec(), candidate);
        last_err = Some((retry_next_provider, err_resp));

        if !retry_next_key {
            break;
        }
    }

    Err(last_err.unwrap_or_else(|| {
        (
            true,
            build_json_error(
                StatusCode::BAD_GATEWAY,
                "external_upstream_failed",
                format!("External provider '{}' failed", provider.name),
            ),
        )
    }))
}

fn rewrite_request_payload(payload: &mut Value, candidate: &ExternalCandidate) {
    if candidate.provider.protocol == ExternalProtocol::Gemini {
        crate::proxy::external::bridge::ensure_gemini_function_call_signatures(payload);
    }
    if let Some(obj) = payload.as_object_mut() {
        if candidate.provider.protocol != ExternalProtocol::Gemini || obj.contains_key("model") {
            obj.insert(
                "model".to_string(),
                Value::String(candidate.upstream_model.clone()),
            );
        }
        if let Some(max_tok) = candidate.model_entry.max_tokens_override {
            match candidate.provider.protocol {
                ExternalProtocol::OpenaiChat => {
                    if obj.contains_key("max_completion_tokens") {
                        obj.insert("max_completion_tokens".to_string(), json!(max_tok));
                    } else {
                        obj.insert("max_tokens".to_string(), json!(max_tok));
                    }
                }
                ExternalProtocol::OpenaiResponses => {
                    obj.insert("max_output_tokens".to_string(), json!(max_tok));
                }
                ExternalProtocol::Anthropic => {
                    obj.insert("max_tokens".to_string(), json!(max_tok));
                }
                ExternalProtocol::Gemini => {
                    let gen_cfg = obj
                        .entry("generationConfig".to_string())
                        .or_insert_with(|| json!({}));
                    if let Some(gc) = gen_cfg.as_object_mut() {
                        gc.insert("maxOutputTokens".to_string(), json!(max_tok));
                    }
                }
            }
        }
    }
}

fn detect_wants_stream(
    payload: &Value,
    protocol: ExternalProtocol,
    gemini_method: Option<&str>,
) -> bool {
    if protocol == ExternalProtocol::Gemini {
        return gemini_method == Some("streamGenerateContent");
    }
    payload
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn apply_protocol_headers(
    mut req: rquest::RequestBuilder,
    protocol: ExternalProtocol,
    api_key: &str,
    incoming_headers: &HeaderMap,
    custom_headers: &std::collections::HashMap<String, String>,
) -> rquest::RequestBuilder {
    let trimmed_key = api_key.trim();
    match protocol {
        ExternalProtocol::OpenaiChat | ExternalProtocol::OpenaiResponses => {
            if !trimmed_key.is_empty() {
                req = req.header("Authorization", format!("Bearer {}", trimmed_key));
            }
        }
        ExternalProtocol::Anthropic => {
            if !trimmed_key.is_empty() {
                req = req.header("x-api-key", trimmed_key);
            }
            let version = incoming_headers
                .get("anthropic-version")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("2023-06-01");
            req = req.header("anthropic-version", version);
            if let Some(beta) = incoming_headers
                .get("anthropic-beta")
                .and_then(|v| v.to_str().ok())
            {
                req = req.header("anthropic-beta", beta);
            }
        }
        ExternalProtocol::Gemini => {
            if !trimmed_key.is_empty() {
                req = req.header("x-goog-api-key", trimmed_key);
            }
        }
    }

    for (k, v) in custom_headers {
        let key_trim = k.trim();
        if !key_trim.is_empty() {
            req = req.header(key_trim, v.as_str());
        }
    }

    req
}

fn classify_http_error(status: StatusCode) -> (u64, bool, bool) {
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        (300, true, true)
    } else if status == StatusCode::TOO_MANY_REQUESTS {
        (60, true, true)
    } else if status == StatusCode::NOT_FOUND {
        (0, false, true)
    } else if status.is_server_error() || status == StatusCode::REQUEST_TIMEOUT {
        (30, true, true)
    } else {
        (0, false, false)
    }
}

async fn build_success_response(
    resp: rquest::Response,
    status: StatusCode,
    candidate: &ExternalCandidate,
    incoming_protocol: ExternalProtocol,
    is_stream: bool,
) -> Result<Response, Response> {
    let is_cross_protocol = incoming_protocol != candidate.provider.protocol;
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(if is_stream {
            "text/event-stream"
        } else {
            "application/json"
        })
        .to_string();

    let is_sse = is_stream
        || content_type
            .to_ascii_lowercase()
            .contains("text/event-stream");

    if is_cross_protocol {
        if is_sse {
            let mut builder = Response::builder()
                .status(status)
                .header("Content-Type", "text/event-stream")
                .header("Cache-Control", "no-cache")
                .header("X-Accel-Buffering", "no");
            builder = attach_external_meta_headers(builder, candidate);
            let body = crate::proxy::external::bridge::convert_sse_stream(
                incoming_protocol,
                candidate.provider.protocol,
                resp.bytes_stream(),
                candidate.requested_model.clone(),
            );
            return Ok(builder
                .body(body)
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()));
        }

        let raw_bytes = resp.bytes().await.map_err(|e| {
            build_json_error(
                StatusCode::BAD_GATEWAY,
                "external_body_read_error",
                format!("Failed to read upstream body: {}", e),
            )
        })?;
        let converted = crate::proxy::external::bridge::convert_non_stream_response(
            incoming_protocol,
            candidate.provider.protocol,
            &raw_bytes,
            &candidate.requested_model,
        )
        .map_err(|e| {
            build_json_error(
                StatusCode::BAD_GATEWAY,
                "protocol_bridge_error",
                format!(
                    "Failed to convert response ({:?} -> {:?}): {}",
                    candidate.provider.protocol, incoming_protocol, e
                ),
            )
        })?;
        let mut builder = Response::builder()
            .status(status)
            .header("Content-Type", "application/json");
        builder = attach_external_meta_headers(builder, candidate);
        return Ok(builder
            .body(Body::from(converted))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()));
    }

    let mut builder = Response::builder()
        .status(status)
        .header("Content-Type", content_type.as_str());

    if is_sse {
        builder = builder
            .header("Cache-Control", "no-cache")
            .header("X-Accel-Buffering", "no");
    }

    builder = attach_external_meta_headers(builder, candidate);

    if is_sse {
        let stream = resp.bytes_stream();
        Ok(builder
            .body(Body::from_stream(stream))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()))
    } else {
        let bytes = resp.bytes().await.map_err(|e| {
            build_json_error(
                StatusCode::BAD_GATEWAY,
                "external_body_read_error",
                format!("Failed to read upstream body: {}", e),
            )
        })?;
        Ok(builder
            .body(Body::from(bytes.to_vec()))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()))
    }
}

fn build_passthrough_error_response(
    status: StatusCode,
    content_type: &str,
    body_bytes: Vec<u8>,
    candidate: &ExternalCandidate,
) -> Response {
    let builder = Response::builder()
        .status(status)
        .header("Content-Type", content_type);
    let builder = attach_external_meta_headers(builder, candidate);
    builder
        .body(Body::from(body_bytes))
        .unwrap_or_else(|_| status.into_response())
}

fn attach_external_meta_headers(
    mut builder: axum::http::response::Builder,
    candidate: &ExternalCandidate,
) -> axum::http::response::Builder {
    let account_label = format!("ext:{}", candidate.provider.name);
    if account_label.is_ascii() {
        if let Ok(val) = HeaderValue::from_str(&account_label) {
            builder = builder.header("X-Account-Email", val);
        }
    } else if let Ok(fallback) = HeaderValue::from_str(&format!("ext:{}", candidate.provider.id)) {
        // 含中文等非 ASCII 字符时回退 ASCII 安全 ID，保证 HeaderValue::to_str() 与监控日志可用
        builder = builder.header("X-Account-Email", fallback);
    }
    if let Ok(val) = HeaderValue::from_str(&candidate.upstream_model) {
        builder = builder.header("X-Mapped-Model", val);
    }
    if let Ok(val) = HeaderValue::from_str(&candidate.provider.id) {
        builder = builder.header("X-External-Provider-Id", val);
    }
    builder
}

pub fn build_json_error(status: StatusCode, code: &str, message: String) -> Response {
    let body = json!({
        "error": {
            "message": message,
            "type": code,
            "code": status.as_u16(),
        }
    })
    .to_string();
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|_| status.into_response())
}
