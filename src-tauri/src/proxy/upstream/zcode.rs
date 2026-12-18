//! Anthropic Messages API transport for ZCode accounts (`z.ai` / `bigmodel.cn` / `zcode.z.ai`).

use super::openai_compatible::{
    api_client, sse_frames, ApiError, CanonicalReply, CanonicalStream, MAX_SSE_FRAME_BYTES,
};
use crate::modules::zcode_accounts::{oauth::zcode_client_headers, Credential};
use axum::http::HeaderMap;
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock,
    },
    time::{Duration, Instant},
};

const MAX_PINNED_SESSIONS: usize = 2048;
const SESSION_TTL: Duration = Duration::from_secs(2 * 60 * 60);
const DEFAULT_MAX_TOKENS: u64 = 16384;

static NEXT_ACCOUNT: AtomicUsize = AtomicUsize::new(0);
static PINNED: LazyLock<parking_lot::Mutex<HashMap<String, (String, Instant)>>> =
    LazyLock::new(Default::default);
static COOLDOWN: LazyLock<parking_lot::Mutex<HashMap<String, Instant>>> =
    LazyLock::new(Default::default);

pub(crate) enum NativeReply {
    Json(Value),
    Sse(reqwest::Response),
}

fn resolve_endpoint(base_url: &str) -> String {
    format!("{}/v1/messages", base_url.trim_end_matches('/'))
}

fn header_session_id(headers: &HeaderMap) -> Option<String> {
    for key in [
        "x-zcode-routing-hint",
        "session-id",
        "x-session-id",
        "conversation_id",
        "thread-id",
    ] {
        if let Some(value) = headers
            .get(key)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
        {
            return Some(value.to_owned());
        }
    }
    None
}

fn session_key(headers: &HeaderMap, body: &Value) -> Option<String> {
    header_session_id(headers).or_else(|| {
        body.get("metadata")
            .and_then(|m| m.get("user_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
            .map(str::to_owned)
    })
}

fn select_candidates(
    model: &str,
    session: Option<&str>,
    allowed_accounts: Option<&HashSet<String>>,
) -> Result<Vec<String>, ApiError> {
    let mut eligible = crate::modules::zcode_accounts::candidate_ids_for_model(model)
        .map_err(|error| ApiError::new(503, error))?;
    if eligible.is_empty() {
        return Err(ApiError::new(503,
            "No enabled ZCode account has remaining quota for this model. Refresh account plans and choose a model granted to your account"));
    }
    if let Some(allowed) = allowed_accounts {
        if !allowed.contains("zcode-pool") {
            eligible.retain(|id| allowed.contains(id));
        }
        if eligible.is_empty() {
            return Err(ApiError::new(
                403,
                "ZCode account pool is outside this token's allowed accounts",
            ));
        }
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
            "All ZCode accounts are temporarily rate-limited; retry shortly",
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
    COOLDOWN.lock().insert(
        account_id.to_owned(),
        Instant::now() + Duration::from_secs(seconds),
    );
}

fn pin_session(session: Option<&str>, account_id: &str) {
    let Some(key) = session else { return };
    let now = Instant::now();
    let mut pinned = PINNED.lock();
    pinned.retain(|_, (_, expires)| *expires > now);
    if pinned.len() >= MAX_PINNED_SESSIONS {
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

async fn send_once(
    cred: &Credential,
    body: &Value,
    timeout: Duration,
) -> Result<reqwest::Response, ApiError> {
    let client = api_client(timeout)?;
    let endpoint = resolve_endpoint(cred.base_url);
    let mut req = client
        .post(&endpoint)
        .header("x-api-key", &cred.token)
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json");

    if cred.is_oauth {
        req = req
            .headers(zcode_client_headers())
            .bearer_auth(&cred.token);
    } else {
        req = req.bearer_auth(&cred.token);
    }

    req.json(body)
        .send()
        .await
        .map_err(|err| ApiError::new(502, format!("ZCode upstream request failed: {err}")))
}

async fn send_upstream(
    headers: &HeaderMap,
    body: &Value,
    model: &str,
    allowed_accounts: Option<&HashSet<String>>,
    timeout_secs: u64,
) -> Result<(String, reqwest::Response), ApiError> {
    let timeout = Duration::from_secs(timeout_secs.max(1));
    crate::modules::zcode_accounts::refresh_accounts(false).await
        .map_err(|error| ApiError::new(503, error))?;
    let session = session_key(headers, body);
    let candidates = select_candidates(model, session.as_deref(), allowed_accounts)?;
    let mut last_error: Option<ApiError> = None;

    for account_id in candidates {
        let cred = match crate::modules::zcode_accounts::credential(&account_id) {
            Ok(c) => c,
            Err(err) => {
                last_error = Some(ApiError::new(503, err));
                continue;
            }
        };

        let response = match send_once(&cred, body, timeout).await {
            Ok(r) => r,
            Err(err) => {
                last_error = Some(err);
                continue;
            }
        };

        let status = response.status();
        if status.is_success() {
            pin_session(session.as_deref(), &account_id);
            let used_id = account_id.clone();
            tokio::spawn(async move {
                crate::modules::zcode_accounts::mark_used(&used_id).await;
            });
            return Ok((account_id, response));
        }

        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let err_text = response.text().await.unwrap_or_default();
        if err_text.trim_start().starts_with('<') {
            return Err(ApiError::new(502, format!(
                "ZCode gateway returned HTML instead of a model response (upstream HTTP {}). Successful login and quota lookups do not confirm model access; the gateway rejected this direct request.", status.as_u16()
            )));
        }
        let err_msg = serde_json::from_str::<Value>(&err_text)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message").or_else(|| e.get("msg")))
                    .or_else(|| v.get("msg"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| {
                format!("ZCode gateway rejected the model request (HTTP {}). No model response was generated. Account login and quota do not guarantee gateway access.", status.as_u16())
            });

        if matches!(status.as_u16(), 401 | 403) {
            let reauth_id = account_id.clone();
            tokio::spawn(async move {
                crate::modules::zcode_accounts::mark_requires_reauth(&reauth_id).await;
            });
            last_error = Some(ApiError::new(status.as_u16(), err_msg));
            continue;
        }
        if status.as_u16() == 429 {
            record_cooldown(&account_id, retry_after.as_deref());
            let mut err = ApiError::new(429, err_msg);
            err.retry_after = retry_after;
            last_error = Some(err);
            continue;
        }
        if status.is_server_error() {
            last_error = Some(ApiError::new(status.as_u16(), err_msg));
            continue;
        }

        return Err(ApiError::new(status.as_u16(), err_msg));
    }

    Err(last_error.unwrap_or_else(|| ApiError::new(503, "No ZCode account succeeded")))
}

pub(crate) async fn send_native_messages(
    headers: &HeaderMap,
    model: &str,
    body: &Value,
    stream: bool,
    timeout_secs: u64,
    allowed_accounts: Option<&HashSet<String>>,
) -> Result<(String, NativeReply), ApiError> {
    let mut payload = body.clone();
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("model".into(), json!(model));
        obj.insert("stream".into(), json!(stream));
        if !obj.contains_key("max_tokens") {
            obj.insert("max_tokens".into(), json!(DEFAULT_MAX_TOKENS));
        }
    }
    let (account_id, response) =
        send_upstream(headers, &payload, model, allowed_accounts, timeout_secs).await?;
    if stream {
        Ok((account_id, NativeReply::Sse(response)))
    } else {
        let value: Value = response
            .json()
            .await
            .map_err(|e| ApiError::new(502, format!("Invalid ZCode JSON response: {e}")))?;
        Ok((account_id, NativeReply::Json(value)))
    }
}

fn to_anthropic_messages_request(
    canonical: &Value,
    model: &str,
    stream: bool,
) -> Result<Value, ApiError> {
    let req = canonical.get("request").unwrap_or(canonical);
    let mut body = serde_json::Map::new();
    body.insert("model".into(), json!(model));
    body.insert("stream".into(), json!(stream));

    if let Some(sys) = req.get("systemInstruction") {
        let mut system_blocks = Vec::new();
        if let Some(parts) = sys.get("parts").and_then(Value::as_array) {
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        system_blocks.push(json!({ "type": "text", "text": text }));
                    }
                }
            }
        }
        if !system_blocks.is_empty() {
            body.insert("system".into(), Value::Array(system_blocks));
        }
    }

    let mut messages = Vec::new();
    if let Some(contents) = req.get("contents").and_then(Value::as_array) {
        for content in contents {
            let role = match content.get("role").and_then(Value::as_str).unwrap_or("user") {
                "model" | "assistant" => "assistant",
                _ => "user",
            };
            let mut blocks = Vec::new();
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for part in parts {
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                blocks.push(json!({ "type": "thinking", "thinking": text }));
                            }
                        }
                    } else if let Some(text) = part.get("text").and_then(Value::as_str) {
                        if !text.is_empty() {
                            blocks.push(json!({ "type": "text", "text": text }));
                        }
                    } else if let Some(inline) = part.get("inlineData") {
                        if let (Some(mime), Some(data)) = (
                            inline.get("mimeType").and_then(Value::as_str),
                            inline.get("data").and_then(Value::as_str),
                        ) {
                            blocks.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": mime,
                                    "data": data
                                }
                            }));
                        }
                    } else if let Some(fc) = part.get("functionCall") {
                        let name = fc.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let id = fc
                            .get("id")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("toolu_{}", uuid::Uuid::new_v4().simple()));
                        let input = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": input
                        }));
                    } else if let Some(fr) = part.get("functionResponse") {
                        let id = fr
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("toolu_unknown");
                        let resp_val = fr.get("response").cloned().unwrap_or_else(|| json!(""));
                        let content_str = if let Some(s) = resp_val.as_str() {
                            s.to_string()
                        } else if let Some(s) = resp_val.get("result").and_then(Value::as_str) {
                            s.to_string()
                        } else {
                            serde_json::to_string(&resp_val).unwrap_or_default()
                        };
                        blocks.push(json!({
                            "type": "tool_result",
                            "tool_use_id": id,
                            "content": content_str
                        }));
                    }
                }
            }
            if !blocks.is_empty() {
                messages.push(json!({ "role": role, "content": blocks }));
            }
        }
    }
    body.insert("messages".into(), Value::Array(messages));

    if let Some(tools) = req.get("tools").and_then(Value::as_array) {
        let mut anthropic_tools = Vec::new();
        for tool in tools {
            if let Some(decls) = tool.get("functionDeclarations").and_then(Value::as_array) {
                for decl in decls {
                    let Some(name) = decl.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let description = decl
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let input_schema = decl
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                    anthropic_tools.push(json!({
                        "name": name,
                        "description": description,
                        "input_schema": input_schema
                    }));
                }
            }
        }
        if !anthropic_tools.is_empty() {
            body.insert("tools".into(), Value::Array(anthropic_tools));
        }
    }

    let gen = req.get("generationConfig");
    let max_tokens = gen
        .and_then(|g| g.get("maxOutputTokens"))
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_MAX_TOKENS);
    body.insert("max_tokens".into(), json!(max_tokens));

    if let Some(temp) = gen.and_then(|g| g.get("temperature")).and_then(Value::as_f64) {
        body.insert("temperature".into(), json!(temp));
    }
    if let Some(top_p) = gen.and_then(|g| g.get("topP")).and_then(Value::as_f64) {
        body.insert("top_p".into(), json!(top_p));
    }
    if let Some(stops) = gen.and_then(|g| g.get("stopSequences")).and_then(Value::as_array) {
        if !stops.is_empty() {
            body.insert("stop_sequences".into(), Value::Array(stops.clone()));
        }
    }

    Ok(Value::Object(body))
}

fn map_stop_reason(reason: Option<&str>) -> &'static str {
    match reason {
        Some("max_tokens") => "MAX_TOKENS",
        Some("stop_sequence") | Some("end_turn") | Some("tool_use") | None => "STOP",
        _ => "STOP",
    }
}

fn anthropic_json_to_canonical(value: &Value) -> Result<Value, String> {
    let mut parts = Vec::new();
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("thinking") => {
                    if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                        parts.push(json!({ "text": t, "thought": true }));
                    }
                }
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        parts.push(json!({ "text": t }));
                    }
                }
                Some("tool_use") => {
                    let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                    parts.push(json!({
                        "functionCall": {
                            "id": id,
                            "name": name,
                            "args": input
                        }
                    }));
                }
                _ => {}
            }
        }
    }

    let finish_reason = map_stop_reason(value.get("stop_reason").and_then(Value::as_str));
    let usage = value.get("usage");
    let input_tokens = usage.and_then(|u| u.get("input_tokens")).and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = usage.and_then(|u| u.get("output_tokens")).and_then(Value::as_u64).unwrap_or(0);
    let cached_tokens = usage
        .and_then(|u| u.get("cache_read_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    Ok(json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": parts
            },
            "finishReason": finish_reason,
            "index": 0
        }],
        "usageMetadata": {
            "promptTokenCount": input_tokens,
            "candidatesTokenCount": output_tokens,
            "totalTokenCount": input_tokens + output_tokens,
            "cachedContentTokenCount": cached_tokens
        }
    }))
}

fn anthropic_sse_to_canonical_stream(response: reqwest::Response) -> CanonicalStream {
    Box::pin(async_stream::try_stream! {
        let mut frames = std::pin::pin!(sse_frames(response));
        let mut active_tool: Option<(usize, String, String, String)> = None;
        let mut input_tokens: u64 = 0;
        let mut output_tokens: u64 = 0;
        let mut cached_tokens: u64 = 0;
        let mut completed = false;

        while let Some(frame) = frames.next().await {
            let raw = frame?;
            if raw.len() > MAX_SSE_FRAME_BYTES {
                Err("ZCode SSE frame exceeded 24 MiB".to_string())?;
            }
            let Ok(event) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
            match event_type {
                "message_start" => {
                    if let Some(u) = event.pointer("/message/usage") {
                        input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                        cached_tokens = u.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0);
                    }
                }
                "content_block_start" => {
                    let index = event.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(cb) = event.get("content_block") {
                        if cb.get("type").and_then(Value::as_str) == Some("tool_use") {
                            let id = cb.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                            let name = cb.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                            active_tool = Some((index, id, name, String::new()));
                        }
                    }
                }
                "content_block_delta" => {
                    let Some(delta) = event.get("delta") else { continue };
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                let chunk = json!({
                                    "candidates": [{
                                        "content": { "role": "model", "parts": [{ "text": text }] },
                                        "index": 0
                                    }]
                                });
                                yield Bytes::from(format!("data: {}\n\n", chunk));
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                                let chunk = json!({
                                    "candidates": [{
                                        "content": { "role": "model", "parts": [{ "text": thinking, "thought": true }] },
                                        "index": 0
                                    }]
                                });
                                yield Bytes::from(format!("data: {}\n\n", chunk));
                            }
                        }
                        Some("input_json_delta") => {
                            if let (Some((_, _, _, ref mut buf)), Some(partial)) = (
                                active_tool.as_mut(),
                                delta.get("partial_json").and_then(Value::as_str),
                            ) {
                                buf.push_str(partial);
                            }
                        }
                        _ => {}
                    }
                }
                "content_block_stop" => {
                    let index = event.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some((tool_idx, id, name, buf)) = active_tool.take() {
                        if tool_idx == index {
                            let args: Value = serde_json::from_str(&buf).unwrap_or_else(|_| json!({}));
                            let chunk = json!({
                                "candidates": [{
                                    "content": {
                                        "role": "model",
                                        "parts": [{
                                            "functionCall": { "id": id, "name": name, "args": args }
                                        }]
                                    },
                                    "index": 0
                                }]
                            });
                            yield Bytes::from(format!("data: {}\n\n", chunk));
                        }
                    }
                }
                "message_delta" => {
                    if let Some(u) = event.get("usage") {
                        output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(output_tokens);
                    }
                    let finish_reason = map_stop_reason(
                        event.pointer("/delta/stop_reason").and_then(Value::as_str),
                    );
                    let chunk = json!({
                        "candidates": [{
                            "content": { "role": "model", "parts": [] },
                            "finishReason": finish_reason,
                            "index": 0
                        }],
                        "usageMetadata": {
                            "promptTokenCount": input_tokens,
                            "candidatesTokenCount": output_tokens,
                            "totalTokenCount": input_tokens + output_tokens,
                            "cachedContentTokenCount": cached_tokens
                        }
                    });
                    yield Bytes::from(format!("data: {}\n\n", chunk));
                }
                "message_stop" => {
                    completed = true;
                    break;
                }
                "error" => {
                    let msg = event
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("ZCode upstream stream error");
                    Err(msg.to_string())?;
                }
                _ => {}
            }
        }

        if !completed {
            // Emit final stop if stream ended cleanly without message_stop
            let chunk = json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [] },
                    "finishReason": "STOP",
                    "index": 0
                }]
            });
            yield Bytes::from(format!("data: {}\n\n", chunk));
        }
        yield Bytes::from_static(b"data: [DONE]\n\n");
    })
}

pub(crate) async fn send(
    headers: &HeaderMap,
    model: &str,
    canonical: &Value,
    stream: bool,
    timeout_secs: u64,
    allowed_accounts: Option<&HashSet<String>>,
) -> Result<(String, CanonicalReply), ApiError> {
    let body = to_anthropic_messages_request(canonical, model, stream)?;
    let (account_id, response) =
        send_upstream(headers, &body, model, allowed_accounts, timeout_secs).await?;
    let reply = if stream {
        CanonicalReply::Stream(anthropic_sse_to_canonical_stream(response))
    } else {
        let value: Value = response
            .json()
            .await
            .map_err(|e| ApiError::new(502, format!("Invalid ZCode JSON response: {e}")))?;
        let canonical =
            anthropic_json_to_canonical(&value).map_err(|msg| ApiError::new(502, msg))?;
        CanonicalReply::Json(canonical)
    };
    Ok((account_id, reply))
}
