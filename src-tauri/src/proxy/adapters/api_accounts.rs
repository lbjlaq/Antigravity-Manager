//! Inbound/outbound protocol adaptation for configured API text accounts.
//! All four protocols normalize into the same Gemini payload before execution.

use crate::proxy::server::AppState;
use crate::proxy::upstream::openai_compatible::{ApiError, CanonicalReply};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures::StreamExt;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub enum ApiProtocol {
    Chat,
    Responses,
    Legacy,
    Claude,
    Gemini { stream: bool },
}

fn error_response(protocol: ApiProtocol, error: ApiError) -> Response {
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let kind = if error.status < 500 {
        "invalid_request_error"
    } else {
        "api_error"
    };
    let body = match protocol {
        ApiProtocol::Claude => {
            json!({"type": "error", "error": {"type": kind, "message": error.message}})
        }
        ApiProtocol::Gemini { .. } => {
            json!({"error": {"code": error.status, "message": error.message}})
        }
        _ => error.openai_body.unwrap_or_else(|| json!({"error": {"type": kind, "message": error.message}})),
    };
    let mut response = (status, Json(body)).into_response();
    if let Some(retry_after) = error
        .retry_after
        .and_then(|value| HeaderValue::from_str(&value).ok())
    {
        response.headers_mut().insert("retry-after", retry_after);
    }
    if let Some(request_id) = error.request_id.and_then(|value| HeaderValue::from_str(&value).ok()) {
        response.headers_mut().insert("x-request-id", request_id);
    }
    response
}

#[allow(clippy::too_many_arguments)]
pub async fn try_handle(
    state: &AppState,
    headers: &HeaderMap,
    body: &Value,
    model: &str,
    protocol: ApiProtocol,
    allowed_accounts: Option<&HashSet<String>>,
    recorder: Option<&crate::proxy::monitor::UpstreamRequestBodyHolder>,
) -> Option<Response> {
    let mapping = state.custom_mapping.read().await;
    let Some((account, upstream_model)) = crate::proxy::api_accounts::resolve(model, &mapping)
    else {
        return None;
    };
    drop(mapping);
    if account.is_codex() {
        if !account.available {
            return Some(error_response(
                protocol,
                ApiError::new(
                    503,
                    "No enabled Codex accounts are available. Import accounts from Cockpit Tools first",
                ),
            ));
        }
        if matches!(protocol, ApiProtocol::Responses) {
            if let Some(recorder) = recorder {
                recorder.set_value(body);
            }
            let stream = body
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut chosen_account_id: Option<String> = None;
            let mut response = match crate::proxy::upstream::codex::send_native(
                headers,
                &upstream_model,
                body,
                stream,
                state.request_timeout,
                allowed_accounts,
            )
            .await
            {
                Err(error) => error_response(protocol, error),
                Ok((account_id, crate::proxy::upstream::codex::NativeReply::Json(value))) => {
                    chosen_account_id = Some(account_id);
                    Json(value).into_response()
                }
                Ok((account_id, crate::proxy::upstream::codex::NativeReply::Sse(upstream_resp))) => {
                    chosen_account_id = Some(account_id);
                    (
                        [
                            ("content-type", "text/event-stream"),
                            ("cache-control", "no-cache"),
                            ("x-accel-buffering", "no"),
                        ],
                        Body::from_stream(
                            upstream_resp
                                .bytes_stream()
                                .map(|res| res.map_err(std::io::Error::other)),
                        ),
                    )
                        .into_response()
                }
            };
            let account_id_label = chosen_account_id.as_deref().unwrap_or(&account.id);
            let account_email_label = chosen_account_id
                .as_deref()
                .and_then(crate::modules::codex_accounts::account_label)
                .unwrap_or_else(|| account.name.clone());
            for (key, value) in [
                ("x-account-id", account_id_label),
                ("x-account-email", account_email_label.as_str()),
                ("x-mapped-model", upstream_model.as_str()),
            ] {
                if let Ok(value) = HeaderValue::from_str(value) {
                    response.headers_mut().insert(key, value);
                }
            }
            return Some(response);
        }
    }
    if account.is_zcode() {
        if !account.available {
            return Some(error_response(
                protocol,
                ApiError::new(
                    503,
                    "No enabled ZCode accounts are available. Login, add an API key, or import a ZCode account first",
                ),
            ));
        }
        if matches!(protocol, ApiProtocol::Claude) {
            if let Some(recorder) = recorder {
                recorder.set_value(body);
            }
            let stream = body
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut chosen_account_id: Option<String> = None;
            let mut response = match crate::proxy::upstream::zcode::send_native_messages(
                headers,
                &upstream_model,
                body,
                stream,
                state.request_timeout,
                allowed_accounts,
            )
            .await
            {
                Err(error) => error_response(protocol, error),
                Ok((account_id, crate::proxy::upstream::zcode::NativeReply::Json(mut value))) => {
                    chosen_account_id = Some(account_id);
                    if let Some(obj) = value.as_object_mut() {
                        obj.insert("model".into(), json!(model));
                    }
                    Json(value).into_response()
                }
                Ok((account_id, crate::proxy::upstream::zcode::NativeReply::Sse(upstream_resp))) => {
                    chosen_account_id = Some(account_id);
                    (
                        [
                            ("content-type", "text/event-stream"),
                            ("cache-control", "no-cache"),
                            ("x-accel-buffering", "no"),
                        ],
                        Body::from_stream(
                            upstream_resp
                                .bytes_stream()
                                .map(|res| res.map_err(std::io::Error::other)),
                        ),
                    )
                        .into_response()
                }
            };
            let account_id_label = chosen_account_id.as_deref().unwrap_or(&account.id);
            let account_email_label = chosen_account_id
                .as_deref()
                .and_then(crate::modules::zcode_accounts::account_label)
                .unwrap_or_else(|| account.name.clone());
            for (key, value) in [
                ("x-account-id", account_id_label),
                ("x-account-email", account_email_label.as_str()),
                ("x-mapped-model", upstream_model.as_str()),
            ] {
                if let Ok(value) = HeaderValue::from_str(value) {
                    response.headers_mut().insert(key, value);
                }
            }
            return Some(response);
        }
    }
    if account.is_workbuddy() {
        if !account.available {
            return Some(error_response(
                protocol,
                ApiError::new(
                    503,
                    "No enabled WorkBuddy AI accounts are available. Login or import a WorkBuddy AI account first",
                ),
            ));
        }
        if matches!(protocol, ApiProtocol::Chat) {
            if let Some(recorder) = recorder {
                recorder.set_value(body);
            }
            let stream = body
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut chosen_account_id: Option<String> = None;
            let mut response = match crate::proxy::upstream::workbuddy::send_native_chat(
                headers,
                &upstream_model,
                body,
                stream,
                state.request_timeout,
                allowed_accounts,
            )
            .await
            {
                Err(error) => error_response(protocol, error),
                Ok((account_id, crate::proxy::upstream::workbuddy::NativeReply::Json(mut value))) => {
                    chosen_account_id = Some(account_id);
                    if let Some(obj) = value.as_object_mut() {
                        obj.insert("model".into(), json!(model));
                    }
                    Json(value).into_response()
                }
                Ok((account_id, crate::proxy::upstream::workbuddy::NativeReply::Sse(upstream_resp))) => {
                    chosen_account_id = Some(account_id);
                    (
                        [
                            ("content-type", "text/event-stream"),
                            ("cache-control", "no-cache"),
                            ("x-accel-buffering", "no"),
                        ],
                        Body::from_stream(
                            upstream_resp
                                .bytes_stream()
                                .map(|res| res.map_err(std::io::Error::other)),
                        ),
                    )
                        .into_response()
                }
            };
            let account_id_label = chosen_account_id.as_deref().unwrap_or(&account.id);
            let account_email_label = chosen_account_id
                .as_deref()
                .and_then(crate::modules::workbuddy_accounts::account_label)
                .unwrap_or_else(|| account.name.clone());
            for (key, value) in [
                ("x-account-id", account_id_label),
                ("x-account-email", account_email_label.as_str()),
                ("x-mapped-model", upstream_model.as_str()),
            ] {
                if let Ok(value) = HeaderValue::from_str(value) {
                    response.headers_mut().insert(key, value);
                }
            }
            return Some(response);
        }
    }
    if account.is_freepi() {
        if !account.available {
            return Some(error_response(
                protocol,
                ApiError::new(
                    503,
                    "No enabled Freepi accounts are available. Login or import a Freepi account first",
                ),
            ));
        }
        if matches!(protocol, ApiProtocol::Chat) {
            if let Some(recorder) = recorder {
                recorder.set_value(body);
            }
            let stream = body
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut chosen_account_id: Option<String> = None;
            let mut response = match crate::proxy::upstream::freepi::send_native_chat(
                headers,
                &upstream_model,
                body,
                stream,
                state.request_timeout,
                allowed_accounts,
            )
            .await
            {
                Err(error) => error_response(protocol, error),
                Ok((account_id, crate::proxy::upstream::freepi::NativeReply::Json(mut value))) => {
                    chosen_account_id = Some(account_id);
                    if let Some(obj) = value.as_object_mut() {
                        obj.insert("model".into(), json!(model));
                    }
                    Json(value).into_response()
                }
                Ok((account_id, crate::proxy::upstream::freepi::NativeReply::Sse(upstream_resp))) => {
                    chosen_account_id = Some(account_id);
                    (
                        [
                            ("content-type", "text/event-stream"),
                            ("cache-control", "no-cache"),
                            ("x-accel-buffering", "no"),
                        ],
                        Body::from_stream(
                            upstream_resp
                                .bytes_stream()
                                .map(|res| res.map_err(std::io::Error::other)),
                        ),
                    )
                        .into_response()
                }
            };
            let account_id_label = chosen_account_id.as_deref().unwrap_or(&account.id);
            let account_email_label = chosen_account_id
                .as_deref()
                .and_then(crate::modules::freepi_accounts::account_label)
                .unwrap_or_else(|| account.name.clone());
            for (key, value) in [
                ("x-account-id", account_id_label),
                ("x-account-email", account_email_label.as_str()),
                ("x-mapped-model", upstream_model.as_str()),
            ] {
                if let Ok(value) = HeaderValue::from_str(value) {
                    response.headers_mut().insert(key, value);
                }
            }
            return Some(response);
        }
    }
    if account.is_qwen() {
        if !account.available {
            return Some(error_response(
                protocol,
                ApiError::new(
                    503,
                    "No enabled Qwen accounts are available. Add an API key or login with Qwen first",
                ),
            ));
        }
        if matches!(protocol, ApiProtocol::Chat) {
            if let Some(recorder) = recorder {
                recorder.set_value(body);
            }
            let stream = body
                .get("stream")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut chosen_account_id: Option<String> = None;
            let mut response = match crate::proxy::upstream::qwen::send_native_chat(
                headers,
                &upstream_model,
                body,
                stream,
                state.request_timeout,
                allowed_accounts,
            )
            .await
            {
                Err(error) => error_response(protocol, error),
                Ok((account_id, crate::proxy::upstream::qwen::NativeReply::Json(mut value))) => {
                    chosen_account_id = Some(account_id);
                    if let Some(obj) = value.as_object_mut() {
                        obj.insert("model".into(), json!(model));
                    }
                    Json(value).into_response()
                }
                Ok((account_id, crate::proxy::upstream::qwen::NativeReply::Sse(upstream_resp))) => {
                    chosen_account_id = Some(account_id);
                    (
                        [
                            ("content-type", "text/event-stream"),
                            ("cache-control", "no-cache"),
                            ("x-accel-buffering", "no"),
                        ],
                        Body::from_stream(
                            upstream_resp
                                .bytes_stream()
                                .map(|res| res.map_err(std::io::Error::other)),
                        ),
                    )
                        .into_response()
                }
            };
            let account_id_label = chosen_account_id.as_deref().unwrap_or(&account.id);
            let account_email_label = chosen_account_id
                .as_deref()
                .and_then(crate::modules::qwen_accounts::account_label)
                .unwrap_or_else(|| account.name.clone());
            for (key, value) in [
                ("x-account-id", account_id_label),
                ("x-account-email", account_email_label.as_str()),
                ("x-mapped-model", upstream_model.as_str()),
            ] {
                if let Ok(value) = HeaderValue::from_str(value) {
                    response.headers_mut().insert(key, value);
                }
            }
            return Some(response);
        }
    }
    if body.get("n").and_then(Value::as_u64).is_some_and(|n| n > 1) {
        return Some(error_response(
            protocol,
            ApiError::new(400, "API text accounts support one response per request"),
        ));
    }
    if matches!(protocol, ApiProtocol::Responses)
        && body
            .get("previous_response_id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty())
    {
        return Some(error_response(protocol, ApiError::new(400,
            "API text accounts do not store Responses chains; send the full conversation in input")));
    }
    if account.is_codex()
        && (body["background"] == true
            || body["store"] == true
            || !body["conversation"].is_null())
    {
        return Some(error_response(
            protocol,
            ApiError::new(
                400,
                "Codex requests accept the full conversation with storage and background mode disabled",
            ),
        ));
    }
    let stream = match protocol {
        ApiProtocol::Gemini { stream } => stream,
        _ => body.get("stream").and_then(Value::as_bool).unwrap_or(false),
    };
    let session = format!("api-{}-{}", account.id, uuid::Uuid::new_v4());
    let message_count = body
        .get("messages")
        .or_else(|| body.get("contents"))
        .and_then(Value::as_array)
        .map_or(1, Vec::len);
    let canonical: Result<Value, String> = match protocol {
        ApiProtocol::Claude => serde_json::from_value::<
            crate::proxy::mappers::claude::models::ClaudeRequest,
        >(body.clone())
        .map_err(|e| format!("Invalid Claude request: {}", e))
        .and_then(|request| {
            crate::proxy::mappers::claude::transform_claude_request_in(
                &request, "", false, None, &session, None,
            )
        }),
        ApiProtocol::Gemini { .. } => Ok(crate::proxy::mappers::gemini::wrap_request_v2(
            body,
            "",
            model,
            None,
            Some(&session),
            None,
            None,
            None,
            Some(&session),
            false,
        )),
        _ => {
            let mut body = body.clone();
            if matches!(protocol, ApiProtocol::Responses)
                || (body.get("messages").is_none() && body.get("input").is_some())
            {
                body = crate::proxy::handlers::openai::convert_codex_to_openai_request(body);
            } else if matches!(protocol, ApiProtocol::Legacy) && body.get("messages").is_none() {
                if let Some(prompt) = body.get("prompt").and_then(Value::as_str) {
                    body["messages"] = json!([{"role": "user", "content": prompt}]);
                }
            }
            body["model"] = json!(model);
            body["session_id"] = json!(session);
            serde_json::from_value::<crate::proxy::mappers::openai::OpenAIRequest>(body)
                .map_err(|e| format!("Invalid OpenAI request: {}", e))
                .map(|request| {
                    crate::proxy::mappers::openai::transform_openai_request(
                        &request, "", model, None,
                    )
                    .0
                })
        }
    };
    let canonical = match canonical {
        Ok(canonical) => canonical,
        Err(error) => return Some(error_response(protocol, ApiError::new(400, error))),
    };
    if let Some(recorder) = recorder {
        recorder.set_value(&canonical);
    }
    let result = crate::proxy::pipeline::api_accounts::execute(
        &account,
        headers,
        &upstream_model,
        canonical,
        stream,
        state.request_timeout,
        allowed_accounts,
    )
    .await;
    let mut chosen_account_id: Option<String> = None;
    let mut response = match result {
        Err(error) => error_response(protocol, error),
        Ok((chosen_id, CanonicalReply::Json(value))) => {
            chosen_account_id = chosen_id;
            match protocol {
                ApiProtocol::Gemini { .. } => Json(value).into_response(),
                ApiProtocol::Claude => {
                    let response = serde_json::from_value::<
                        crate::proxy::mappers::claude::models::GeminiResponse,
                    >(value)
                    .map_err(|e| e.to_string())
                    .and_then(|value| {
                        crate::proxy::mappers::claude::transform_response(
                            &value,
                            false,
                            0,
                            None,
                            model.into(),
                            message_count,
                            Vec::new(),
                        )
                    });
                    match response {
                        Ok(value) => Json(value).into_response(),
                        Err(error) => error_response(protocol, ApiError::new(502, error)),
                    }
                }
                _ => {
                    let mut chat = crate::proxy::mappers::openai::transform_openai_response(
                        &value,
                        None,
                        message_count,
                        None,
                    );
                    chat.model = model.into();
                    if matches!(protocol, ApiProtocol::Responses) {
                        let mut response =
                            crate::proxy::handlers::openai::convert_chat_response_to_responses(
                                &chat, false,
                            );
                        response["store"] = json!(false);
                        Json(response).into_response()
                    } else if matches!(protocol, ApiProtocol::Legacy) {
                        let choices: Vec<Value> = chat.choices.iter().map(|choice| json!({
                            "index": choice.index, "text": choice.message.content.as_ref().and_then(|content| {
                                match content {
                                    crate::proxy::mappers::openai::OpenAIContent::String(text) => Some(text.as_str()),
                                    _ => None,
                                }
                            }).unwrap_or_default(),
                            "finish_reason": choice.finish_reason,
                        })).collect();
                        Json(json!({"id": chat.id, "object": "text_completion", "created": chat.created,
                            "model": model, "choices": choices, "usage": chat.usage})).into_response()
                    } else {
                        Json(chat).into_response()
                    }
                }
            }
        }
        Ok((chosen_id, CanonicalReply::Stream(canonical))) => {
            chosen_account_id = chosen_id;
            let wire = match protocol {
                ApiProtocol::Gemini { .. } => {
                    let handler =
                        crate::proxy::mappers::gemini::streaming::GeminiStreamHandler::new(
                            None,
                            session.clone(),
                            model.into(),
                            message_count,
                            String::new(),
                            false,
                            None,
                            String::new(),
                            model.into(),
                        );
                    crate::proxy::pipeline::run_stream_lifecycle(
                        canonical,
                        handler,
                        crate::proxy::pipeline::StreamLifecycleConfig::new(
                            "gemini",
                            "api_account",
                            session.clone(),
                        ),
                    )
                }
                ApiProtocol::Chat => {
                    crate::proxy::mappers::openai::streaming::create_openai_sse_stream(
                        canonical,
                        model.into(),
                        session.clone(),
                        message_count,
                        None,
                        body.pointer("/stream_options/include_usage")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    )
                }
                ApiProtocol::Legacy => {
                    crate::proxy::mappers::openai::streaming::create_legacy_sse_stream(
                        canonical,
                        model.into(),
                        session.clone(),
                        message_count,
                    )
                }
                ApiProtocol::Responses => {
                    crate::proxy::mappers::openai::streaming::create_codex_sse_stream(
                        canonical,
                        model.into(),
                        session.clone(),
                        message_count,
                        message_count,
                        format!("resp_{}", uuid::Uuid::new_v4().simple()),
                        None,
                        false,
                    )
                }
                ApiProtocol::Claude => crate::proxy::mappers::claude::create_claude_sse_stream(
                    canonical,
                    session.clone(),
                    account.name.clone(),
                    None,
                    false,
                    0,
                    None,
                    message_count,
                    None,
                    Vec::new(),
                ),
            };
            (
                [
                    ("content-type", "text/event-stream"),
                    ("cache-control", "no-cache"),
                    ("x-accel-buffering", "no"),
                ],
                Body::from_stream(wire.map(|item| item.map_err(std::io::Error::other))),
            )
                .into_response()
        }
    };
    let account_id_label = chosen_account_id.as_deref().unwrap_or(&account.id);
    let account_email_label = chosen_account_id
        .as_deref()
        .and_then(|id| {
            if account.is_workbuddy() {
                crate::modules::workbuddy_accounts::account_label(id)
            } else if account.is_zcode() {
                crate::modules::zcode_accounts::account_label(id)
            } else if account.is_freepi() {
                crate::modules::freepi_accounts::account_label(id)
            } else if account.is_qwen() {
                crate::modules::qwen_accounts::account_label(id)
            } else {
                crate::modules::codex_accounts::account_label(id)
            }
        })
        .unwrap_or_else(|| account.name.clone());
    for (key, value) in [
        ("x-account-id", account_id_label),
        ("x-account-email", account_email_label.as_str()),
        ("x-mapped-model", upstream_model.as_str()),
    ] {
        if let Ok(value) = HeaderValue::from_str(value) {
            response.headers_mut().insert(key, value);
        }
    }
    Some(response)
}

pub async fn probe_model(
    model: &str,
    mapping: &std::collections::HashMap<String, String>,
    timeout_secs: u64,
    target_account_id: Option<&str>,
) -> Option<crate::proxy::handlers::warmup::WarmupResponse> {
    use crate::proxy::api_accounts::ApiBackend;
    use crate::proxy::handlers::warmup::WarmupResponse;

    let (account, upstream_model) = crate::proxy::api_accounts::resolve(model, mapping)?;
    let start = std::time::Instant::now();
    let timeout = timeout_secs.min(45).max(5);

    let result: Result<(String, Option<String>), ApiError> = match account.backend {
        ApiBackend::Codex => {
            if !account.available {
                Err(ApiError::new(
                    503,
                    "No enabled Codex accounts are available. Import accounts from Cockpit Tools first",
                ))
            } else {
                let allowed = target_account_id
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .filter(|id| crate::modules::codex_accounts::account_label(id).is_some())
                    .map(|id| HashSet::from([id.to_owned()]));
                let body = json!({ "input": "Reply with OK", "stream": false });
                crate::proxy::upstream::codex::send_native(
                    &HeaderMap::new(),
                    &upstream_model,
                    &body,
                    false,
                    timeout,
                    allowed.as_ref(),
                )
                .await
                .map(|(account_id, _)| {
                    let label = crate::modules::codex_accounts::account_label(&account_id);
                    (account_id, label)
                })
            }
        }
        ApiBackend::Qwen => {
            if !account.available {
                Err(ApiError::new(
                    503,
                    "No enabled Qwen accounts are available. Add an API key or login with Qwen first",
                ))
            } else {
                let allowed = target_account_id
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .filter(|id| crate::modules::qwen_accounts::account_label(id).is_some())
                    .map(|id| HashSet::from([id.to_owned()]));
                let body = json!({
                    "messages": [{"role": "user", "content": "Reply with OK"}],
                    "max_tokens": 16,
                    "stream": false
                });
                crate::proxy::upstream::qwen::send_native_chat(
                    &HeaderMap::new(),
                    &upstream_model,
                    &body,
                    false,
                    timeout,
                    allowed.as_ref(),
                )
                .await
                .map(|(account_id, _)| {
                    let label = crate::modules::qwen_accounts::account_label(&account_id);
                    (account_id, label)
                })
            }
        }
        ApiBackend::Freepi => {
            if !account.available {
                Err(ApiError::new(
                    503,
                    "No enabled Freepi accounts are available. Login or import a Freepi account first",
                ))
            } else {
                let allowed = target_account_id
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .filter(|id| crate::modules::freepi_accounts::account_label(id).is_some())
                    .map(|id| HashSet::from([id.to_owned()]));
                let body = json!({
                    "messages": [{"role": "user", "content": "Reply with OK"}],
                    "max_tokens": 16,
                    "stream": false
                });
                crate::proxy::upstream::freepi::send_native_chat(
                    &HeaderMap::new(),
                    &upstream_model,
                    &body,
                    false,
                    timeout,
                    allowed.as_ref(),
                )
                .await
                .map(|(account_id, _)| {
                    let label = crate::modules::freepi_accounts::account_label(&account_id);
                    (account_id, label)
                })
            }
        }
        ApiBackend::Workbuddy => {
            if !account.available {
                Err(ApiError::new(
                    503,
                    "No enabled WorkBuddy AI accounts are available. Login or import a WorkBuddy AI account first",
                ))
            } else {
                let allowed = target_account_id
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .filter(|id| crate::modules::workbuddy_accounts::account_label(id).is_some())
                    .map(|id| HashSet::from([id.to_owned()]));
                let body = json!({
                    "messages": [{"role": "user", "content": "Reply with OK"}],
                    "max_tokens": 16,
                    "stream": false
                });
                crate::proxy::upstream::workbuddy::send_native_chat(
                    &HeaderMap::new(),
                    &upstream_model,
                    &body,
                    false,
                    timeout,
                    allowed.as_ref(),
                )
                .await
                .map(|(account_id, _)| {
                    let label = crate::modules::workbuddy_accounts::account_label(&account_id);
                    (account_id, label)
                })
            }
        }
        ApiBackend::Zcode => {
            if !account.available {
                Err(ApiError::new(
                    503,
                    "No enabled ZCode accounts are available. Login, add an API key, or import a ZCode account first",
                ))
            } else {
                let allowed = target_account_id
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .filter(|id| crate::modules::zcode_accounts::account_label(id).is_some())
                    .map(|id| HashSet::from([id.to_owned()]));
                let body = json!({
                    "messages": [{"role": "user", "content": "Reply with OK"}],
                    "max_tokens": 16,
                    "stream": false
                });
                crate::proxy::upstream::zcode::send_native_messages(
                    &HeaderMap::new(),
                    &upstream_model,
                    &body,
                    false,
                    timeout,
                    allowed.as_ref(),
                )
                .await
                .map(|(account_id, _)| {
                    let label = crate::modules::zcode_accounts::account_label(&account_id);
                    (account_id, label)
                })
            }
        }
    };

    let duration_ms = start.elapsed().as_millis() as u64;
    Some(match result {
        Ok((account_id, account_email)) => WarmupResponse {
            success: true,
            message: "OK".to_string(),
            log_id: None,
            duration_ms: Some(duration_ms),
            status: Some(200),
            account_email: account_email.or_else(|| Some(account.name)),
            account_id: Some(account_id),
            is_retired: None,
            error: None,
            is_server_error: None,
            error_type: None,
        },
        Err(err) => WarmupResponse {
            success: false,
            message: err.message.clone(),
            log_id: None,
            duration_ms: Some(duration_ms),
            status: Some(err.status),
            account_email: Some(account.name),
            account_id: Some(account.id),
            is_retired: None,
            error: Some(err.message),
            is_server_error: Some(err.status >= 500),
            error_type: None,
        },
    })
}
