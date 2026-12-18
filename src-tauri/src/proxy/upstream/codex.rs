//! Responses transport for imported Codex OAuth accounts.

use super::openai_compatible::{
    api_client, sse_frames, ApiError, CanonicalReply, CanonicalStream, MAX_SSE_FRAME_BYTES,
};
use axum::http::HeaderMap;
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock,
    },
    time::{Duration, Instant},
};

const ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/responses";
const DEFAULT_CODEX_USER_AGENT: &str =
    "codex-tui/0.166.0 (Mac OS 26.5.0; arm64) iTerm.app/3.6.10 (codex-tui; 0.166.0)";
const DEFAULT_CODEX_ORIGINATOR: &str = "codex-tui";
const MAX_PINNED_SESSIONS: usize = 2048;
const SESSION_TTL: Duration = Duration::from_secs(2 * 60 * 60);
static NEXT_ACCOUNT: AtomicUsize = AtomicUsize::new(0);
static PINNED: LazyLock<parking_lot::Mutex<HashMap<String, (String, Instant)>>> =
    LazyLock::new(Default::default);
static COOLDOWN: LazyLock<parking_lot::Mutex<HashMap<String, Instant>>> =
    LazyLock::new(Default::default);

pub(crate) enum NativeReply {
    Json(Value),
    Sse(reqwest::Response),
}

fn request_body(canonical: &Value, model: &str) -> Result<Value, ApiError> {
    let request = canonical.get("request").unwrap_or(canonical);
    let instructions = request
        .pointer("/systemInstruction/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();

    let mut input = Vec::new();
    for content in request
        .get("contents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let role = if content.get("role").and_then(Value::as_str) == Some("model") {
            "assistant"
        } else {
            "user"
        };
        let text_type = if role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        let mut msg_parts: Vec<Value> = Vec::new();
        let flush_msg = |input: &mut Vec<Value>, msg_parts: &mut Vec<Value>| {
            if !msg_parts.is_empty() {
                input.push(json!({
                    "type": "message",
                    "role": role,
                    "content": std::mem::take(msg_parts),
                }));
            }
        };

        for part in content
            .get("parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if !text.is_empty() {
                    msg_parts.push(json!({"type": text_type, "text": text}));
                }
            }
            if role != "assistant" {
                if let Some(inline) = part.get("inlineData").filter(|v| v.is_object()) {
                    let mime = inline
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    if mime.to_ascii_lowercase().starts_with("image/") {
                        if let Some(data) = inline
                            .get("data")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            msg_parts.push(json!({
                                "type": "input_image",
                                "image_url": format!("data:{mime};base64,{data}")
                            }));
                        }
                    }
                } else if let Some(file_data) = part.get("fileData").filter(|v| v.is_object()) {
                    if let Some(uri) = file_data
                        .get("fileUri")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|u| {
                            u.starts_with("http://")
                                || u.starts_with("https://")
                                || u.starts_with("data:")
                        })
                    {
                        msg_parts.push(json!({
                            "type": "input_image",
                            "image_url": uri
                        }));
                    }
                }
            }
            if let Some(fc) = part.get("functionCall").filter(|v| v.is_object()) {
                flush_msg(&mut input, &mut msg_parts);
                let name = fc.get("name").and_then(Value::as_str).unwrap_or("");
                if !name.is_empty() {
                    let call_id = fc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("call_{}", input.len()));
                    let arguments = serde_json::to_string(fc.get("args").unwrap_or(&json!({})))
                        .unwrap_or_else(|_| "{}".into());
                    input.push(json!({
                        "type": "function_call",
                        "call_id": call_id,
                        "name": name,
                        "arguments": arguments
                    }));
                }
            }
            if let Some(fr) = part.get("functionResponse").filter(|v| v.is_object()) {
                flush_msg(&mut input, &mut msg_parts);
                let call_id = fr
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| fr.get("name").and_then(Value::as_str))
                    .unwrap_or("call_0");
                let response_val = fr.get("response").unwrap_or(&Value::Null);
                let output = if let Some(s) = response_val.as_str() {
                    s.to_owned()
                } else if let Some(s) = response_val
                    .get("result")
                    .or_else(|| response_val.get("output"))
                    .and_then(Value::as_str)
                {
                    s.to_owned()
                } else {
                    response_val.to_string()
                };
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": output
                }));
            }
        }
        flush_msg(&mut input, &mut msg_parts);
    }

    if input.is_empty() {
        return Err(ApiError::new(
            400,
            "Codex needs at least one conversation message",
        ));
    }

    let mut body = json!({
        "model": model,
        "instructions": instructions,
        "input": input,
        "stream": true,
        "store": false
    });

    let mut tools = Vec::new();
    for entry in request
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for decl in entry
            .get("functionDeclarations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = decl
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let mut tool = json!({"type": "function", "name": name});
            if let Some(desc) = decl.get("description").and_then(Value::as_str) {
                tool["description"] = json!(desc);
            }
            if let Some(params) = decl.get("parameters").filter(|v| v.is_object()) {
                tool["parameters"] = params.clone();
            }
            tools.push(tool);
        }
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }

    normalize_native(body, model)
}

enum Event {
    Text(String),
    Completed(Value),
}

fn event(value: Value) -> Result<Option<Event>, String> {
    match value["type"].as_str() {
        Some("response.output_text.delta" | "response.refusal.delta") => {
            let delta = value["delta"]
                .as_str()
                .ok_or("Invalid Codex text delta")?;
            Ok(Some(Event::Text(delta.to_owned())))
        }
        Some("response.completed") => {
            let response = value
                .get("response")
                .filter(|response| response.is_object())
                .ok_or("Missing Codex response at completion")?;
            Ok(Some(Event::Completed(response.clone())))
        }
        Some(kind @ ("error" | "response.failed" | "response.incomplete")) => {
            let detail = value
                .pointer("/response/error/message")
                .or_else(|| value.pointer("/error/message"))
                .or_else(|| value.get("message"))
                .or_else(|| value.pointer("/response/incomplete_details/reason"))
                .and_then(Value::as_str)
                .unwrap_or(kind);
            Err(format!("Codex response failed: {detail}"))
        }
        _ => Ok(None),
    }
}

fn response_events(response: reqwest::Response) -> impl Stream<Item = Result<Event, String>> {
    async_stream::try_stream! {
        let frames = sse_frames(response);
        futures::pin_mut!(frames);
        let mut completed = false;
        while let Some(frame) = frames.next().await {
            let data = frame?;
            if data.trim() == "[DONE]" {
                break;
            }
            let value = serde_json::from_str(&data).map_err(|_| "Invalid Codex SSE event".to_string())?;
            if let Some(event) = event(value)? {
                completed = matches!(event, Event::Completed(_));
                yield event;
                if completed {
                    break;
                }
            }
        }
        if !completed {
            Err("Codex disconnected before response.completed".to_string())?;
        }
    }
}

/// Shape native Responses requests using the Codex wire conventions in
/// jlcodes99/cockpit-tools@0f25d63 (codex_protocol.rs, CC BY-NC-SA 4.0).
/// Tool definitions, call IDs, results, and encrypted reasoning stay in their
/// original protocol for Codex clients.
pub(crate) fn normalize_native(mut body: Value, model: &str) -> Result<Value, ApiError> {
    let obj = body
        .as_object_mut()
        .ok_or_else(|| ApiError::new(400, "Expected a Responses object"))?;
    if ["previous_response_id", "conversation"]
        .iter()
        .any(|key| obj.get(*key).is_some_and(|v| !v.is_null()))
        || ["store", "background"]
            .iter()
            .any(|key| obj.get(*key).and_then(Value::as_bool) == Some(true))
    {
        return Err(ApiError::new(
            400,
            "Codex accepts full input history with store and background disabled",
        ));
    }
    let input = match obj.remove("input") {
        Some(Value::String(text)) => vec![json!({"role":"user","content":text})],
        Some(Value::Array(items)) => items,
        Some(Value::Object(item)) => vec![Value::Object(item)],
        _ => return Err(ApiError::new(400, "Codex requires Responses input")),
    };
    let mut normalized = Vec::with_capacity(input.len());
    for mut item in input {
        if let Some(message) = item.as_object_mut().filter(|message| {
            message.get("type").and_then(Value::as_str) == Some("message")
                || message.contains_key("role")
        }) {
            let mut role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user")
                .to_owned();
            if role == "system" {
                role = "developer".into();
            }
            message.insert("role".into(), json!(role));
            message.insert("type".into(), json!("message"));
            if let Some(Value::String(text)) = message.get_mut("content") {
                let text = std::mem::take(text);
                let kind = if role == "assistant" {
                    "output_text"
                } else {
                    "input_text"
                };
                message.insert("content".into(), json!([{"type":kind,"text":text}]));
            }
        }
        normalized.push(item);
    }
    for key in [
        "max_output_tokens",
        "max_completion_tokens",
        "temperature",
        "top_p",
        "truncation",
        "context_management",
        "user",
        "prompt_cache_retention",
        "safety_identifier",
        "stream_options",
        "previous_response_id",
        "conversation",
        "background",
    ] {
        obj.remove(key);
    }
    obj.insert("input".into(), json!(normalized));
    obj.insert("model".into(), json!(model));
    obj.insert("store".into(), json!(false));
    obj.insert("stream".into(), json!(true));
    if !obj.get("instructions").is_some_and(Value::is_string) {
        obj.insert("instructions".into(), json!(""));
    }
    if !obj
        .get("parallel_tool_calls")
        .is_some_and(Value::is_boolean)
    {
        obj.insert("parallel_tool_calls".into(), json!(true));
    }
    let mut include = obj
        .remove("include")
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    if !include
        .iter()
        .any(|value| value == "reasoning.encrypted_content")
    {
        include.push(json!("reasoning.encrypted_content"));
    }
    obj.insert("include".into(), json!(include));
    Ok(body)
}

pub(crate) async fn finish_native(response: reqwest::Response) -> Result<Value, ApiError> {
    let frames = sse_frames(response);
    futures::pin_mut!(frames);
    while let Some(frame) = frames.next().await {
        let data = frame.map_err(|_| ApiError::new(502, "Could not read the Codex stream"))?;
        if data.trim() == "[DONE]" {
            break;
        }
        let event: Value = serde_json::from_str(&data)
            .map_err(|_| ApiError::new(502, "Codex returned an invalid Responses event"))?;
        match event["type"].as_str() {
            Some("response.completed" | "response.incomplete") => {
                return event
                    .get("response")
                    .filter(|response| response.is_object())
                    .cloned()
                    .ok_or_else(|| {
                        ApiError::new(502, "Codex ended the stream without a response object")
                    })
            }
            Some("response.failed" | "error") => {
                return Err(ApiError::new(
                    502,
                    event
                        .pointer("/response/error/message")
                        .or_else(|| event.pointer("/error/message"))
                        .or_else(|| event.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("Codex failed to complete the response"),
                ))
            }
            _ => {}
        }
    }
    Err(ApiError::new(
        502,
        "Codex disconnected before completing the response",
    ))
}

fn completed_text(response: &Value) -> String {
    response["output"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["type"] == "message")
        .flat_map(|item| item["content"].as_array().into_iter().flatten())
        .filter_map(|part| match part["type"].as_str() {
            Some("output_text") => part["text"].as_str(),
            Some("refusal") => part["refusal"].as_str(),
            _ => None,
        })
        .collect()
}

fn completed_function_calls(response: &Value) -> Vec<Value> {
    response["output"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["type"] == "function_call")
        .filter_map(|item| {
            let name = item.get("name").and_then(Value::as_str)?;
            let call_id = item
                .get("call_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let args: Value = item
                .get("arguments")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_else(|| json!({}));
            Some(json!({
                "functionCall": {
                    "id": call_id,
                    "name": name,
                    "args": args
                }
            }))
        })
        .collect()
}

fn canonical(text: &str, completed: Option<&Value>) -> Value {
    let mut parts = if text.is_empty() {
        Vec::new()
    } else {
        vec![json!({"text": text})]
    };
    if let Some(completed) = completed {
        parts.extend(completed_function_calls(completed));
    }
    let mut candidate = json!({"index": 0, "content": {"role": "model", "parts": parts}});
    let mut output = json!({});
    if let Some(completed) = completed {
        candidate["finishReason"] = json!("STOP");
        if let Some(id) = completed.get("id") {
            output["responseId"] = id.clone();
        }
        if let Some(usage) = completed.get("usage").filter(|usage| usage.is_object()) {
            output["usageMetadata"] = json!({
                "promptTokenCount": usage["input_tokens"].as_u64().unwrap_or(0),
                "candidatesTokenCount": usage["output_tokens"].as_u64().unwrap_or(0),
                "totalTokenCount": usage["total_tokens"].as_u64().unwrap_or(0),
                "cachedContentTokenCount": usage.pointer("/input_tokens_details/cached_tokens")
                    .and_then(Value::as_u64).unwrap_or(0),
            });
        }
    }
    output["candidates"] = json!([candidate]);
    output
}

fn canonical_stream(response: reqwest::Response) -> CanonicalStream {
    Box::pin(async_stream::try_stream! {
        let events = response_events(response);
        futures::pin_mut!(events);
        let mut sent_text = false;
        while let Some(event) = events.next().await {
            let frame = match event? {
                Event::Text(text) => {
                    sent_text |= !text.is_empty();
                    canonical(&text, None)
                }
                Event::Completed(response) => {
                    let text = if sent_text { String::new() } else { completed_text(&response) };
                    canonical(&text, Some(&response))
                }
            };
            yield Bytes::from(format!("data: {frame}\n\n"));
        }
        yield Bytes::from_static(b"data: [DONE]\n\n");
    })
}

async fn collect(response: reqwest::Response) -> Result<CanonicalReply, ApiError> {
    let events = response_events(response);
    futures::pin_mut!(events);
    let mut text = String::new();
    while let Some(event) = events.next().await {
        match event.map_err(|message| ApiError::new(502, message))? {
            Event::Text(delta) => {
                if text.len().saturating_add(delta.len()) > MAX_SSE_FRAME_BYTES {
                    return Err(ApiError::new(502, "Codex response exceeded 24 MiB"));
                }
                text.push_str(&delta);
            }
            Event::Completed(response) => {
                if text.is_empty() {
                    text = completed_text(&response);
                }
                return Ok(CanonicalReply::Json(canonical(&text, Some(&response))));
            }
        }
    }
    Err(ApiError::new(
        502,
        "Codex response ended without completion",
    ))
}

async fn http_error(mut response: reqwest::Response) -> ApiError {
    let status = response.status().as_u16();
    let header = |key| {
        response
            .headers()
            .get(key)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let mut error = ApiError::new(status, format!("Codex returned HTTP {status}"));
    error.retry_after = header("retry-after");
    error.request_id = header("x-request-id");
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if body.len().saturating_add(chunk.len()) > 64 * 1024 {
            return error;
        }
        body.extend_from_slice(&chunk);
    }
    if let Ok(value) = serde_json::from_slice::<Value>(&body) {
        if let Some(message) = value
            .pointer("/error/message")
            .or_else(|| value.get("detail"))
            .and_then(Value::as_str)
        {
            error.message = message.into();
            error.openai_body = Some(value);
        }
    }
    error
}

fn header_session_id(headers: &HeaderMap) -> Option<String> {
    for key in ["session-id", "session_id", "conversation_id", "thread-id"] {
        if let Some(value) = headers
            .get(key)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(value.to_owned());
        }
    }
    None
}

fn session_key(headers: &HeaderMap, body: &Value) -> Option<String> {
    header_session_id(headers).or_else(|| {
        body.get("prompt_cache_key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    })
}

fn routing_hint(model: &str, body: &Value) -> Option<String> {
    let model = model.trim();
    if model.is_empty() || model.chars().any(char::is_control) {
        return None;
    }
    let mut hint = format!("model={model}");
    if let Some(tier) = body
        .get("service_tier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tier| !tier.is_empty() && !tier.chars().any(char::is_control))
    {
        hint.push_str(";tier=");
        hint.push_str(tier);
    }
    Some(hint)
}

fn select_candidates(
    model: &str,
    session: Option<&str>,
    allowed_accounts: Option<&HashSet<String>>,
) -> Result<Vec<String>, ApiError> {
    let mut eligible = crate::modules::codex_accounts::candidate_ids_for_model(model)
        .map_err(|error| ApiError::new(503, error))?;
    if let Some(allowed) = allowed_accounts {
        if !allowed.contains("codex-pool") {
            eligible.retain(|id| allowed.contains(id));
        }
        if eligible.is_empty() {
            return Err(ApiError::new(
                403,
                "Codex account pool is outside this token's allowed accounts",
            ));
        }
    } else if eligible.is_empty() {
        return Err(ApiError::new(
            503,
            "No enabled Codex accounts are available. Import accounts from Cockpit Tools first",
        ));
    }

    let now = Instant::now();
    let mut earliest_cooldown: Option<Duration> = None;
    {
        let mut cooldown = COOLDOWN.lock();
        cooldown.retain(|_, until| *until > now);
        eligible.retain(|id| {
            if let Some(until) = cooldown.get(id) {
                let remaining = until.saturating_duration_since(now);
                earliest_cooldown = Some(match earliest_cooldown {
                    Some(current) => current.min(remaining),
                    None => remaining,
                });
                false
            } else {
                true
            }
        });
    }

    if eligible.is_empty() {
        let retry_secs = earliest_cooldown.map_or(60, |d| d.as_secs().max(1));
        let mut error = ApiError::new(
            429,
            "All Codex accounts are temporarily rate-limited; retry shortly",
        );
        error.retry_after = Some(retry_secs.to_string());
        return Err(error);
    }

    let pinned_id = session.and_then(|key| {
        let mut pinned = PINNED.lock();
        pinned.retain(|_, (_, expires)| *expires > now);
        pinned.get(key).map(|(id, _)| id.clone())
    });

    let mut ordered = Vec::with_capacity(eligible.len());
    if let Some(pinned) = pinned_id {
        if let Some(pos) = eligible.iter().position(|id| id == &pinned) {
            ordered.push(eligible.remove(pos));
        }
    }
    if !eligible.is_empty() {
        let offset = NEXT_ACCOUNT.fetch_add(1, Ordering::Relaxed) % eligible.len();
        eligible.rotate_left(offset);
        ordered.extend(eligible);
    }
    Ok(ordered)
}

fn record_cooldown(account_id: &str, retry_after: Option<&str>) {
    let seconds = retry_after
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(60)
        .clamp(15, 900);
    COOLDOWN
        .lock()
        .insert(account_id.to_owned(), Instant::now() + Duration::from_secs(seconds));
}

fn record_pin(session: Option<&str>, account_id: &str) {
    let Some(key) = session else {
        return;
    };
    let now = Instant::now();
    let mut pinned = PINNED.lock();
    pinned.retain(|_, (_, expires)| *expires > now);
    if pinned.len() >= MAX_PINNED_SESSIONS && !pinned.contains_key(key) {
        if let Some(oldest) = pinned
            .iter()
            .min_by_key(|(_, (_, expires))| *expires)
            .map(|(k, _)| k.clone())
        {
            pinned.remove(&oldest);
        }
    }
    pinned.insert(key.to_owned(), (account_id.to_owned(), now + SESSION_TTL));
}

fn build_upstream_request(
    client: &reqwest::Client,
    endpoint: &str,
    token: &str,
    workspace: Option<&str>,
    session_header: Option<&str>,
    hint: Option<&str>,
    body: &Value,
) -> reqwest::RequestBuilder {
    let mut request = client
        .post(endpoint)
        .bearer_auth(token)
        .header("accept", "text/event-stream")
        .header("user-agent", DEFAULT_CODEX_USER_AGENT)
        .header("originator", DEFAULT_CODEX_ORIGINATOR);
    if let Some(ws) = workspace {
        request = request.header("chatgpt-account-id", ws);
    }
    if let Some(session_id) = session_header {
        request = request.header("session-id", session_id);
    }
    if let Some(hint) = hint {
        request = request.header("x-codex-routing-hint", hint);
    }
    request.json(body)
}

async fn send_upstream(
    endpoint: &str,
    headers: &HeaderMap,
    body: &Value,
    model: &str,
    allowed_accounts: Option<&HashSet<String>>,
    timeout_secs: u64,
) -> Result<(String, reqwest::Response), ApiError> {
    let session = session_key(headers, body);
    let session_header = header_session_id(headers);
    let hint = routing_hint(model, body);
    let candidates = select_candidates(model, session.as_deref(), allowed_accounts)?;
    let max_attempts = candidates.len().min(5);
    let timeout = Duration::from_secs(timeout_secs);
    let start = Instant::now();
    let mut last_error: Option<ApiError> = None;

    for account_id in candidates.into_iter().take(max_attempts) {
        let remaining = timeout
            .checked_sub(start.elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| ApiError::new(504, "Timed out waiting for Codex upstream"))?;

        let cred = match tokio::time::timeout(
            remaining,
            crate::modules::codex_accounts::credential(account_id.clone(), None),
        )
        .await
        {
            Ok(Ok(cred)) => cred,
            Ok(Err(error)) => {
                let err = ApiError::new(error.status, error.message);
                if matches!(error.status, 401 | 403) {
                    last_error = Some(err);
                    continue;
                }
                return Err(err);
            }
            Err(_) => return Err(ApiError::new(504, "Timed out preparing Codex credentials")),
        };

        let remaining = timeout
            .checked_sub(start.elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| ApiError::new(504, "Timed out waiting for Codex upstream"))?;
        let client = api_client(remaining)?;

        let mut response = match build_upstream_request(
            &client,
            endpoint,
            &cred.access_token,
            cred.workspace.as_deref(),
            session_header.as_deref(),
            hint.as_deref(),
            body,
        )
        .send()
        .await
        {
            Ok(response) => response,
            Err(error) => {
                last_error = Some(ApiError::new(
                    if error.is_timeout() { 504 } else { 502 },
                    "Could not reach Codex upstream",
                ));
                continue;
            }
        };

        if response.status().as_u16() == 401 {
            if let Some(refresh_remaining) = timeout
                .checked_sub(start.elapsed())
                .filter(|remaining| !remaining.is_zero())
            {
                if let Ok(Ok(refreshed)) = tokio::time::timeout(
                    refresh_remaining,
                    crate::modules::codex_accounts::credential(
                        account_id.clone(),
                        Some(cred.access_token),
                    ),
                )
                .await
                {
                    if let Some(retry_remaining) = timeout
                        .checked_sub(start.elapsed())
                        .filter(|remaining| !remaining.is_zero())
                    {
                        let retry_client = api_client(retry_remaining)?;
                        match build_upstream_request(
                            &retry_client,
                            endpoint,
                            &refreshed.access_token,
                            refreshed.workspace.as_deref(),
                            session_header.as_deref(),
                            hint.as_deref(),
                            body,
                        )
                        .send()
                        .await
                        {
                            Ok(retry_response) => response = retry_response,
                            Err(error) => {
                                last_error = Some(ApiError::new(
                                    if error.is_timeout() { 504 } else { 502 },
                                    "Could not reach Codex upstream after token refresh",
                                ));
                                continue;
                            }
                        }
                    }
                }
            }
        }

        let status = response.status().as_u16();
        if response.status().is_success() {
            if let Some(content_type) = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
            {
                let lower = content_type.trim().to_ascii_lowercase();
                if !lower.is_empty() && !lower.starts_with("text/event-stream") {
                    return Err(ApiError::new(
                        502,
                        format!("Codex returned unexpected content-type: {content_type}"),
                    ));
                }
            }
            record_pin(session.as_deref(), &account_id);
            return Ok((account_id, response));
        }

        let err = http_error(response).await;
        if status == 429 {
            record_cooldown(&account_id, err.retry_after.as_deref());
            last_error = Some(err);
            continue;
        }
        if matches!(status, 401 | 403 | 500..=599) {
            last_error = Some(err);
            continue;
        }
        return Err(err);
    }

    Err(last_error.unwrap_or_else(|| ApiError::new(503, "No Codex account succeeded")))
}

pub(crate) async fn send(
    headers: &HeaderMap,
    model: &str,
    canonical: &Value,
    stream: bool,
    timeout_secs: u64,
    allowed_accounts: Option<&HashSet<String>>,
) -> Result<(String, CanonicalReply), ApiError> {
    let body = request_body(canonical, model)?;
    let (account_id, response) =
        send_upstream(ENDPOINT, headers, &body, model, allowed_accounts, timeout_secs).await?;
    let reply = if stream {
        CanonicalReply::Stream(canonical_stream(response))
    } else {
        collect(response).await?
    };
    Ok((account_id, reply))
}

pub(crate) async fn send_native(
    headers: &HeaderMap,
    model: &str,
    body: &Value,
    stream: bool,
    timeout_secs: u64,
    allowed_accounts: Option<&HashSet<String>>,
) -> Result<(String, NativeReply), ApiError> {
    let normalized = normalize_native(body.clone(), model)?;
    let (account_id, response) = send_upstream(
        ENDPOINT,
        headers,
        &normalized,
        model,
        allowed_accounts,
        timeout_secs,
    )
    .await?;
    let reply = if stream {
        NativeReply::Sse(response)
    } else {
        NativeReply::Json(finish_native(response).await?)
    };
    Ok((account_id, reply))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_request_preserves_history_and_uses_responses_wire_format() {
        let payload = json!({ "request": {
            "systemInstruction": {"parts": [{"text":"Speak Vietnamese."}]},
            "contents": [
                {"role":"user","parts":[{"text":"Xin chào"}]},
                {"role":"model","parts":[{"text":"secret thought","thought":true},{"text":"Chào bạn"}]},
                {"role":"user","parts":[{"text":"Tiếp tục"}]}
            ],
            "generationConfig": {"temperature":0.3,"maxOutputTokens":123}
        }});
        assert_eq!(
            request_body(&payload, "gpt-6.2-sol").unwrap(),
            json!({
                "model": "gpt-6.2-sol",
                "instructions": "Speak Vietnamese.",
                "store": false,
                "stream": true,
                "parallel_tool_calls": true,
                "include": ["reasoning.encrypted_content"],
                "input": [
                    {"type":"message","role":"user","content":[{"type":"input_text","text":"Xin chào"}]},
                    {"type":"message","role":"assistant","content":[{"type":"output_text","text":"Chào bạn"}]},
                    {"type":"message","role":"user","content":[{"type":"input_text","text":"Tiếp tục"}]}
                ]
            })
        );
    }

    #[test]
    fn normalize_native_preserves_tools_and_enforces_stateless_wire() {
        let body = json!({
            "model": "codex-gpt-6.2-sol",
            "input": [
                {"role": "system", "content": "Be concise"},
                {"role": "user", "content": "Run tool"},
                {"type": "function_call", "call_id": "call_1", "name": "read_file", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "ok"}
            ],
            "tools": [{"type": "function", "name": "read_file", "parameters": {"type": "object"}}],
            "temperature": 0.2,
            "max_output_tokens": 500
        });
        let normalized = normalize_native(body, "gpt-6.2-sol").unwrap();
        assert_eq!(normalized["model"], "gpt-6.2-sol");
        assert_eq!(normalized["instructions"], "");
        assert_eq!(normalized["store"], false);
        assert_eq!(normalized["stream"], true);
        assert!(normalized.get("temperature").is_none());
        assert!(normalized.get("max_output_tokens").is_none());
        assert_eq!(normalized["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(normalized["tools"][0]["name"], "read_file");
        assert_eq!(normalized["input"][0]["role"], "developer");
        assert_eq!(
            normalized["input"][0]["content"],
            json!([{"type": "input_text", "text": "Be concise"}])
        );
        assert_eq!(normalized["input"][2]["type"], "function_call");
        assert_eq!(normalized["input"][3]["type"], "function_call_output");

        assert!(normalize_native(
            json!({"input": "hi", "previous_response_id": "resp_1"}),
            "gpt-6.2-sol"
        )
        .is_err());
        assert!(normalize_native(json!({"input": "hi", "store": true}), "gpt-6.2-sol").is_err());
        assert!(
            normalize_native(json!({"input": "hi", "background": true}), "gpt-6.2-sol").is_err()
        );
    }

    #[test]
    fn completion_emits_actual_usage_and_failures_are_errors() {
        let response = json!({
            "id":"resp_1", "output":[{"type":"message","content":[{"type":"output_text","text":"Chào"}]}],
            "usage":{"input_tokens":12,"output_tokens":5,"total_tokens":17}
        });
        let final_chunk = canonical(&completed_text(&response), Some(&response));
        assert_eq!(
            final_chunk["candidates"][0]["content"]["parts"][0]["text"],
            "Chào"
        );
        assert_eq!(final_chunk["usageMetadata"]["totalTokenCount"], 17);
        assert_eq!(final_chunk["candidates"][0]["finishReason"], "STOP");
        assert!(event(json!({"type":"response.incomplete"})).is_err());
        assert!(event(json!({"type":"response.failed"})).is_err());
    }

    async fn upstream_fixture(
        sse: &'static str,
    ) -> (reqwest::Response, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(
                move || async move { ([("content-type", "text/event-stream")], sse) },
            ),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let response = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap();
        (response, server)
    }

    #[tokio::test]
    async fn sse_is_collected_only_after_responses_completion() {
        let (response, server) = upstream_fixture(concat!(
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Xin chào\"}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\"}}\n\n",
        )).await;
        let CanonicalReply::Json(value) = collect(response).await.unwrap() else {
            panic!("expected JSON")
        };
        assert_eq!(
            value["candidates"][0]["content"]["parts"][0]["text"],
            "Xin chào"
        );
        server.abort();

        let (response, server) = upstream_fixture(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\ndata: [DONE]\n\n",
        ).await;
        let mut stream = canonical_stream(response);
        assert!(stream.next().await.unwrap().is_ok());
        assert!(stream.next().await.unwrap().is_err());
        server.abort();
    }

    #[tokio::test]
    async fn upstream_request_sends_codex_headers_and_finish_native_collects_response() {
        let captured = std::sync::Arc::new(parking_lot::Mutex::new(HashMap::<String, String>::new()));
        let captured_clone = captured.clone();
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/responses",
            axum::routing::post(move |headers: HeaderMap| {
                let captured = captured_clone.clone();
                async move {
                    let mut map = captured.lock();
                    for (k, v) in headers.iter() {
                        if let Ok(s) = v.to_str() {
                            map.insert(k.as_str().to_owned(), s.to_owned());
                        }
                    }
                    (
                        [("content-type", "text/event-stream")],
                        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_native\",\"output\":[{\"type\":\"function_call\",\"call_id\":\"c1\"}]}}\n\n",
                    )
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let body = json!({"model": "gpt-6.2-sol", "service_tier": "priority", "input": "hi"});
        let hint = routing_hint("gpt-6.2-sol", &body);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = build_upstream_request(
            &client,
            &format!("http://{address}/responses"),
            "tok-123",
            Some("ws-456"),
            Some("sess-789"),
            hint.as_deref(),
            &body,
        )
        .send()
        .await
        .unwrap();
        let finished = finish_native(resp).await.unwrap();
        assert_eq!(finished["id"], "resp_native");
        assert_eq!(finished["output"][0]["type"], "function_call");

        let headers = captured.lock();
        assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer tok-123"));
        assert_eq!(headers.get("originator").map(String::as_str), Some(DEFAULT_CODEX_ORIGINATOR));
        assert_eq!(headers.get("user-agent").map(String::as_str), Some(DEFAULT_CODEX_USER_AGENT));
        assert_eq!(headers.get("chatgpt-account-id").map(String::as_str), Some("ws-456"));
        assert_eq!(headers.get("session-id").map(String::as_str), Some("sess-789"));
        assert_eq!(
            headers.get("x-codex-routing-hint").map(String::as_str),
            Some("model=gpt-6.2-sol;tier=priority")
        );
        server.abort();
    }

    #[tokio::test]
    async fn sse_without_content_type_header_is_accepted() {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(|| async {
                axum::response::Response::builder()
                    .status(200)
                    .body(axum::body::Body::from(concat!(
                        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"OK\"}\n\n",
                        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_no_ct\"}}\n\n",
                    )))
                    .unwrap()
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let response = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap();
        assert!(response.headers().get("content-type").is_none());
        let CanonicalReply::Json(value) = collect(response).await.unwrap() else {
            panic!("expected JSON")
        };
        assert_eq!(
            value["candidates"][0]["content"]["parts"][0]["text"],
            "OK"
        );
        server.abort();
    }

    #[test]
    fn request_body_maps_images_and_tools_to_responses_wire() {
        let payload = json!({
            "request": {
                "contents": [
                    {
                        "role": "user",
                        "parts": [
                            {"text": "Inspect"},
                            {"inlineData": {"mimeType": "image/png", "data": "AQID"}},
                            {"fileData": {"fileUri": "https://example.com/a.jpg"}}
                        ]
                    },
                    {
                        "role": "model",
                        "parts": [
                            {"functionCall": {"id": "call_1", "name": "lookup", "args": {"q": "x"}}}
                        ]
                    },
                    {
                        "role": "user",
                        "parts": [
                            {"functionResponse": {"id": "call_1", "name": "lookup", "response": {"result": "done"}}}
                        ]
                    }
                ],
                "tools": [{
                    "functionDeclarations": [{
                        "name": "lookup",
                        "description": "Look up item",
                        "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
                    }]
                }]
            }
        });
        let body = request_body(&payload, "gpt-6-luna").unwrap();
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["name"], "lookup");
        assert_eq!(body["input"][0]["type"], "message");
        assert_eq!(body["input"][0]["content"][0], json!({"type": "input_text", "text": "Inspect"}));
        assert_eq!(
            body["input"][0]["content"][1],
            json!({"type": "input_image", "image_url": "data:image/png;base64,AQID"})
        );
        assert_eq!(
            body["input"][0]["content"][2],
            json!({"type": "input_image", "image_url": "https://example.com/a.jpg"})
        );
        assert_eq!(
            body["input"][1],
            json!({"type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": "{\"q\":\"x\"}"})
        );
        assert_eq!(
            body["input"][2],
            json!({"type": "function_call_output", "call_id": "call_1", "output": "done"})
        );
    }

    #[test]
    fn canonical_emits_function_calls_from_completed_response() {
        let completed = json!({
            "id": "resp_tool",
            "output": [
                {"type": "function_call", "call_id": "call_9", "name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}
            ]
        });
        let out = canonical("", Some(&completed));
        assert_eq!(
            out["candidates"][0]["content"]["parts"][0],
            json!({"functionCall": {"id": "call_9", "name": "read_file", "args": {"path": "a.txt"}}})
        );
    }
}
