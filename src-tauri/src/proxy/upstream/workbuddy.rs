//! OpenAI Chat Completions transport for WorkBuddy AI accounts (`https://www.workbuddy.ai`).

use super::openai_compatible::{
    api_client, sse_frames, ApiError, CanonicalReply, CanonicalStream, MAX_SSE_FRAME_BYTES,
};
use crate::modules::workbuddy_accounts::Credential;
use axum::http::HeaderMap;
use base64::Engine as _;
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        atomic::{AtomicUsize, Ordering},
        LazyLock,
    },
    time::{Duration, Instant},
};

const WORKBUDDY_IDE_VERSION: &str = "5.12.5";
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

fn resolve_endpoint(domain: &str) -> String {
    format!("https://{domain}/v2/chat/completions")
}

fn header_session_id(headers: &HeaderMap) -> Option<String> {
    for key in [
        "x-workbuddy-routing-hint",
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
        body.get("prompt_cache_key")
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
    let mut eligible = crate::modules::workbuddy_accounts::candidate_ids_for_model(model)
        .map_err(|error| ApiError::new(503, error))?;
    if let Some(allowed) = allowed_accounts {
        if !allowed.contains("workbuddy-pool") {
            eligible.retain(|id| allowed.contains(id));
        }
        if eligible.is_empty() {
            return Err(ApiError::new(
                403,
                "WorkBuddy AI account pool is outside this token's allowed accounts",
            ));
        }
    } else if eligible.is_empty() {
        return Err(ApiError::new(
            503,
            "No enabled WorkBuddy AI accounts are available. Login or import a WorkBuddy AI account first",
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
            "All WorkBuddy AI accounts are temporarily rate-limited; retry shortly",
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
    cred: &Credential,
    conversation_id: &str,
    stream: bool,
    body: &Value,
) -> reqwest::RequestBuilder {
    let msg_id = uuid::Uuid::new_v4().simple().to_string();
    let req_id = uuid::Uuid::new_v4().simple().to_string();
    let accept = if stream {
        "text/event-stream, application/json"
    } else {
        "application/json"
    };
    let mut request = client
        .post(endpoint)
        .bearer_auth(&cred.access_token)
        .header("content-type", "application/json")
        .header("accept", accept)
        .header("user-agent", format!("workbuddy-ai/{WORKBUDDY_IDE_VERSION}"))
        .header("x-domain", &cred.domain)
        .header("x-conversation-id", conversation_id)
        .header("x-conversation-request-id", &req_id)
        .header("x-conversation-message-id", &msg_id)
        .header("x-request-id", &msg_id)
        .header("x-agent-intent", "craft")
        .header("x-agent-runtime", "local-agent")
        .header("x-ide-type", "agent-cli")
        .header("x-ide-name", "workbuddy-ai")
        .header("x-ide-version", WORKBUDDY_IDE_VERSION)
        .header("x-product", "workbuddy-ai");
    if let Some(uid) = cred.uid.as_deref().filter(|s| !s.is_empty()) {
        request = request.header("x-user-id", uid);
        let mut info = json!({ "uin": uid });
        if let Some(eid) = cred.enterprise_id.as_deref().filter(|s| !s.is_empty()) {
            info["owner_uin"] = json!(eid);
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(info.to_string());
        request = request.header("x-userinfo", encoded);
    }
    if let Some(eid) = cred.enterprise_id.as_deref().filter(|s| !s.is_empty()) {
        request = request
            .header("x-enterprise-id", eid)
            .header("x-tenant-id", eid);
    }
    request.json(body)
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
    let mut error = ApiError::new(status, format!("WorkBuddy AI returned HTTP {status}"));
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
            .or_else(|| value.get("message"))
            .or_else(|| value.get("error_msg"))
            .or_else(|| value.get("msg"))
            .and_then(Value::as_str)
        {
            error.message = message.into();
            error.openai_body = Some(value);
        }
    } else if !body.is_empty() {
        let snippet = String::from_utf8_lossy(&body);
        if !snippet.trim().is_empty() {
            error.message = format!(
                "WorkBuddy AI returned HTTP {status}: {}",
                snippet.trim().chars().take(240).collect::<String>()
            );
        }
    }
    error
}

async fn send_upstream(
    headers: &HeaderMap,
    body: &Value,
    model: &str,
    stream: bool,
    allowed_accounts: Option<&HashSet<String>>,
    timeout_secs: u64,
    endpoint_override: Option<&str>,
) -> Result<(String, reqwest::Response), ApiError> {
    let session = session_key(headers, body);
    let conversation_id = session
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let candidates = select_candidates(model, session.as_deref(), allowed_accounts)?;
    let max_attempts = candidates.len().min(5);
    let timeout = Duration::from_secs(timeout_secs);
    let start = Instant::now();
    let mut last_error: Option<ApiError> = None;

    for account_id in candidates.into_iter().take(max_attempts) {
        let remaining = timeout
            .checked_sub(start.elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| ApiError::new(504, "Timed out waiting for WorkBuddy AI upstream"))?;

        let cred = match tokio::time::timeout(
            remaining,
            crate::modules::workbuddy_accounts::credential(account_id.clone(), None),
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
            Err(_) => {
                return Err(ApiError::new(
                    504,
                    "Timed out preparing WorkBuddy AI credentials",
                ))
            }
        };

        let remaining = timeout
            .checked_sub(start.elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| ApiError::new(504, "Timed out waiting for WorkBuddy AI upstream"))?;
        let client = api_client(remaining)?;
        let endpoint = endpoint_override
            .map(str::to_owned)
            .unwrap_or_else(|| resolve_endpoint(&cred.domain));

        let mut response = match build_upstream_request(
            &client,
            &endpoint,
            &cred,
            &conversation_id,
            stream,
            body,
        )
        .send()
        .await
        {
            Ok(response) => response,
            Err(error) => {
                last_error = Some(ApiError::new(
                    if error.is_timeout() { 504 } else { 502 },
                    "Could not reach WorkBuddy AI upstream",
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
                    crate::modules::workbuddy_accounts::credential(
                        account_id.clone(),
                        Some(cred.access_token.clone()),
                    ),
                )
                .await
                {
                    if let Some(retry_remaining) = timeout
                        .checked_sub(start.elapsed())
                        .filter(|remaining| !remaining.is_zero())
                    {
                        let retry_client = api_client(retry_remaining)?;
                        let retry_endpoint = endpoint_override
                            .map(str::to_owned)
                            .unwrap_or_else(|| resolve_endpoint(&refreshed.domain));
                        match build_upstream_request(
                            &retry_client,
                            &retry_endpoint,
                            &refreshed,
                            &conversation_id,
                            stream,
                            body,
                        )
                        .send()
                        .await
                        {
                            Ok(retry_response) => response = retry_response,
                            Err(error) => {
                                last_error = Some(ApiError::new(
                                    if error.is_timeout() { 504 } else { 502 },
                                    "Could not reach WorkBuddy AI after token refresh",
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

    Err(last_error.unwrap_or_else(|| ApiError::new(503, "No WorkBuddy AI account succeeded")))
}

#[cfg(test)]
async fn read_json_response(mut response: reqwest::Response) -> Result<Value, ApiError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| ApiError::new(502, e.without_url().to_string()))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_SSE_FRAME_BYTES {
            return Err(ApiError::new(502, "WorkBuddy AI response exceeded 24 MiB"));
        }
        body.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|_| ApiError::new(502, "Invalid JSON in WorkBuddy AI response"))?;
    if let Some(error) = value.get("error").filter(|v| !v.is_null()) {
        let msg = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("WorkBuddy AI upstream error");
        let mut api_err = ApiError::new(502, msg);
        api_err.openai_body = Some(value);
        return Err(api_err);
    }
    Ok(value)
}

fn ensure_leading_system_message(messages: &mut Vec<Value>) {
    if let Some(first) = messages.first_mut().and_then(Value::as_object_mut) {
        match first.get("role").and_then(Value::as_str) {
            Some("system") => return,
            Some("developer") => {
                first.insert("role".into(), json!("system"));
                return;
            }
            _ => {}
        }
    }
    messages.insert(
        0,
        json!({"role": "system", "content": "You are a helpful assistant."}),
    );
}

async fn collect_native_chat_sse(
    response: reqwest::Response,
    fallback_model: &str,
) -> Result<Value, ApiError> {
    let frames = sse_frames(response);
    futures::pin_mut!(frames);

    let mut id: Option<String> = None;
    let mut created: Option<u64> = None;
    let mut model: Option<String> = None;
    let mut role = String::from("assistant");
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut finish_reason: Option<String> = None;
    let mut usage: Option<Value> = None;
    let mut tool_calls: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
    let mut done = false;

    while let Some(frame) = frames
        .next()
        .await
        .transpose()
        .map_err(|msg| ApiError::new(502, msg))?
    {
        let trimmed = frame.trim();
        if trimmed == "[DONE]" {
            done = true;
            break;
        }
        let event: Value = serde_json::from_str(trimmed)
            .map_err(|_| ApiError::new(502, "Invalid JSON in WorkBuddy AI SSE"))?;
        if let Some(error) = event.get("error").filter(|v| !v.is_null()) {
            let msg = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("WorkBuddy AI upstream error");
            let mut api_err = ApiError::new(502, msg);
            api_err.openai_body = Some(event);
            return Err(api_err);
        }
        if id.is_none() {
            id = event
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if created.is_none() {
            created = event.get("created").and_then(Value::as_u64);
        }
        if model.is_none() {
            model = event
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if let Some(u) = event.get("usage").filter(|v| v.is_object()) {
            usage = Some(u.clone());
        }
        if let Some(choice) = event.pointer("/choices/0") {
            let delta = choice.get("delta").unwrap_or(&Value::Null);
            if let Some(r) = delta.get("role").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                role = r.to_owned();
            }
            if let Some(rc) = delta
                .get("reasoning_content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if reasoning.len().saturating_add(rc.len()) > MAX_SSE_FRAME_BYTES {
                    return Err(ApiError::new(502, "WorkBuddy AI response exceeded 24 MiB"));
                }
                reasoning.push_str(rc);
            }
            if let Some(text) = delta
                .get("content")
                .and_then(Value::as_str)
                .or_else(|| delta.get("refusal").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
            {
                if content.len().saturating_add(text.len()) > MAX_SSE_FRAME_BYTES {
                    return Err(ApiError::new(502, "WorkBuddy AI response exceeded 24 MiB"));
                }
                content.push_str(text);
            }
            if let Some(deltas) = delta.get("tool_calls").and_then(Value::as_array) {
                for item in deltas {
                    let idx = item.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let entry = tool_calls.entry(idx).or_default();
                    if let Some(call_id) = item
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        entry.id = call_id.to_owned();
                    }
                    if let Some(name) = item.pointer("/function/name").and_then(Value::as_str) {
                        entry.name.push_str(name);
                    }
                    if let Some(args) = item.pointer("/function/arguments").and_then(Value::as_str) {
                        entry.arguments.push_str(args);
                    }
                }
            }
            if let Some(fr) = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                finish_reason = Some(fr.to_owned());
            }
        }
    }

    if !done && finish_reason.is_none() {
        return Err(ApiError::new(
            502,
            "WorkBuddy AI SSE disconnected before completion",
        ));
    }

    let mut message = json!({
        "role": role,
        "content": if content.is_empty() && !tool_calls.is_empty() { Value::Null } else { json!(content) }
    });
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if !tool_calls.is_empty() {
        let calls: Vec<Value> = tool_calls
            .into_values()
            .filter(|tc| !tc.name.is_empty())
            .map(|tc| {
                json!({
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": if tc.arguments.is_empty() { "{}".to_owned() } else { tc.arguments }
                    }
                })
            })
            .collect();
        if !calls.is_empty() {
            message["tool_calls"] = Value::Array(calls);
        }
    }

    let mut out = json!({
        "id": id.unwrap_or_else(|| format!("chatcmpl-wb-{}", uuid::Uuid::new_v4().simple())),
        "object": "chat.completion",
        "created": created.unwrap_or_else(|| chrono::Utc::now().timestamp().max(0) as u64),
        "model": model.unwrap_or_else(|| fallback_model.to_owned()),
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish_reason.unwrap_or_else(|| "stop".to_owned()),
        }]
    });
    if let Some(u) = usage {
        out["usage"] = u;
    }
    Ok(out)
}

pub(crate) async fn send_native_chat(
    headers: &HeaderMap,
    model: &str,
    body: &Value,
    stream: bool,
    timeout_secs: u64,
    allowed_accounts: Option<&HashSet<String>>,
) -> Result<(String, NativeReply), ApiError> {
    let mut payload = body.clone();
    let Some(obj) = payload.as_object_mut() else {
        return Err(ApiError::new(400, "Expected JSON object request body"));
    };
    obj.insert("model".into(), json!(model));
    // WorkBuddy upstream requires stream=true (code 11101) and a leading system message (code 11128).
    obj.insert("stream".into(), json!(true));
    obj.remove("session_id");
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        ensure_leading_system_message(messages);
    }

    let (account_id, response) = send_upstream(
        headers,
        &payload,
        model,
        true,
        allowed_accounts,
        timeout_secs,
        None,
    )
    .await?;

    if stream {
        Ok((account_id, NativeReply::Sse(response)))
    } else {
        Ok((
            account_id,
            NativeReply::Json(collect_native_chat_sse(response, model).await?),
        ))
    }
}

pub(crate) fn to_openai_chat_request(
    canonical: &Value,
    model: &str,
    stream: bool,
) -> Result<Value, ApiError> {
    let request = canonical.get("request").unwrap_or(canonical);
    let mut messages: Vec<Value> = Vec::new();

    if let Some(parts) = request
        .pointer("/systemInstruction/parts")
        .and_then(Value::as_array)
    {
        let sys_text: String = parts
            .iter()
            .filter(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !sys_text.is_empty() {
            messages.push(json!({"role": "system", "content": sys_text}));
        }
    }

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
        let mut msg_parts: Vec<Value> = Vec::new();
        let mut tool_calls: Vec<Value> = Vec::new();
        let mut tool_responses: Vec<Value> = Vec::new();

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
                    msg_parts.push(json!({"type": "text", "text": text}));
                }
            }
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
                            "type": "image_url",
                            "image_url": {"url": format!("data:{mime};base64,{data}")}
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
                        "type": "image_url",
                        "image_url": {"url": uri}
                    }));
                }
            }
            if let Some(fc) = part.get("functionCall").filter(|v| v.is_object()) {
                if let Some(name) = fc
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let call_id = fc
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("call_{}", messages.len() + tool_calls.len()));
                    let args = serde_json::to_string(fc.get("args").unwrap_or(&json!({})))
                        .unwrap_or_else(|_| "{}".into());
                    tool_calls.push(json!({
                        "id": call_id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": args
                        }
                    }));
                }
            }
            if let Some(fr) = part.get("functionResponse").filter(|v| v.is_object()) {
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
                tool_responses.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": output
                }));
            }
        }

        if !msg_parts.is_empty() || !tool_calls.is_empty() {
            let content_val = if msg_parts.is_empty() {
                Value::Null
            } else if msg_parts.len() == 1 && msg_parts[0]["type"] == "text" {
                msg_parts[0]["text"].clone()
            } else {
                Value::Array(msg_parts)
            };
            let mut msg = json!({ "role": role, "content": content_val });
            if !tool_calls.is_empty() {
                msg["tool_calls"] = Value::Array(tool_calls);
            }
            messages.push(msg);
        }
        messages.extend(tool_responses);
    }

    if messages.is_empty() {
        return Err(ApiError::new(
            400,
            "WorkBuddy AI needs at least one conversation message",
        ));
    }
    ensure_leading_system_message(&mut messages);

    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": stream
    });

    if let Some(config) = request.get("generationConfig") {
        for (canonical_key, wire_key) in [
            ("temperature", "temperature"),
            ("topP", "top_p"),
            ("maxOutputTokens", "max_tokens"),
            ("stopSequences", "stop"),
        ] {
            if let Some(value) = config.get(canonical_key) {
                body[wire_key] = value.clone();
            }
        }
        if let Some(tc) = config.get("thinkingConfig") {
            let disabled = tc.get("includeThoughts").and_then(Value::as_bool) == Some(false)
                || tc.get("thinkingBudget").and_then(Value::as_i64) == Some(0);
            if disabled {
                body["reasoning_effort"] = json!("none");
            } else if let Some(effort) = tc
                .get("thinkingLevel")
                .or_else(|| tc.get("effort"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                body["reasoning_effort"] = json!(effort);
            }
        }
    }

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
            let mut func = json!({ "name": name });
            if let Some(desc) = decl.get("description").and_then(Value::as_str) {
                func["description"] = json!(desc);
            }
            if let Some(params) = decl.get("parameters").filter(|v| v.is_object()) {
                func["parameters"] = params.clone();
            }
            tools.push(json!({ "type": "function", "function": func }));
        }
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }

    if let Some(mode) = request
        .pointer("/toolConfig/functionCallingConfig/mode")
        .and_then(Value::as_str)
    {
        match mode.to_ascii_uppercase().as_str() {
            "AUTO" => {
                body["tool_choice"] = json!("auto");
            }
            "NONE" => {
                body["tool_choice"] = json!("none");
            }
            "ANY" => {
                body["tool_choice"] = json!("required");
            }
            _ => {}
        }
    }

    Ok(body)
}

fn map_finish_reason(reason: &str) -> &'static str {
    match reason {
        "length" => "MAX_TOKENS",
        "content_filter" => "SAFETY",
        _ => "STOP",
    }
}

fn usage_to_metadata(usage: &Value) -> Value {
    json!({
        "promptTokenCount": usage.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0),
        "candidatesTokenCount": usage.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0),
        "totalTokenCount": usage.get("total_tokens").and_then(Value::as_u64).unwrap_or(0),
        "cachedContentTokenCount": usage
            .pointer("/prompt_tokens_details/cached_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    })
}

pub(crate) fn openai_json_to_canonical(event: &Value) -> Result<Value, String> {
    if let Some(error) = event.get("error").filter(|error| !error.is_null()) {
        return Err(error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| error.to_string()));
    }
    let mut result = json!({});
    if let Some(id) = event.get("id") {
        result["responseId"] = id.clone();
    }
    if let Some(usage) = event.get("usage").filter(|usage| usage.is_object()) {
        result["usageMetadata"] = usage_to_metadata(usage);
    }
    let Some(choice) = event.pointer("/choices/0") else {
        return Err("WorkBuddy AI response has no choices".into());
    };
    let message = choice.get("message").unwrap_or(&Value::Null);
    let mut parts = Vec::new();
    if let Some(thought) = message
        .get("reasoning_content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(json!({"text": thought, "thought": true}));
    }
    if let Some(text) = message
        .get("content")
        .and_then(Value::as_str)
        .or_else(|| message.get("refusal").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
    {
        parts.push(json!({"text": text}));
    }
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let Some(name) = call.pointer("/function/name").and_then(Value::as_str) else {
                continue;
            };
            let id = call.get("id").and_then(Value::as_str).unwrap_or("");
            let args: Value = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_else(|| json!({}));
            parts.push(json!({
                "functionCall": {
                    "id": id,
                    "name": name,
                    "args": args
                }
            }));
        }
    }
    let mut candidate = json!({"index": 0, "content": {"role": "model", "parts": parts}});
    if let Some(finish) = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        candidate["finishReason"] = json!(map_finish_reason(finish));
    }
    result["candidates"] = json!([candidate]);
    Ok(result)
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
}

fn openai_sse_to_canonical_stream(response: reqwest::Response) -> CanonicalStream {
    Box::pin(async_stream::try_stream! {
        let frames = sse_frames(response);
        futures::pin_mut!(frames);
        let mut completed = false;
        let mut tool_calls: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
        while let Some(frame) = frames.next().await {
            let data = frame?;
            if data.trim() == "[DONE]" {
                if !tool_calls.is_empty() {
                    let parts: Vec<Value> = std::mem::take(&mut tool_calls)
                        .into_values()
                        .filter(|tc| !tc.name.is_empty())
                        .map(|tc| {
                            let args: Value = serde_json::from_str(&tc.arguments)
                                .unwrap_or_else(|_| json!({}));
                            json!({"functionCall": {"id": tc.id, "name": tc.name, "args": args}})
                        })
                        .collect();
                    if !parts.is_empty() {
                        let out = json!({"candidates": [{"index": 0, "content": {"role": "model", "parts": parts}, "finishReason": "STOP"}]});
                        yield Bytes::from(format!("data: {out}\n\n"));
                    }
                }
                completed = true;
                break;
            }
            let event: Value = serde_json::from_str(&data)
                .map_err(|_| "Invalid JSON in WorkBuddy AI SSE".to_string())?;
            if let Some(error) = event.get("error").filter(|v| !v.is_null()) {
                Err(error.get("message").and_then(Value::as_str).unwrap_or("WorkBuddy AI stream error").to_string())?;
            }
            let mut result = json!({});
            if let Some(id) = event.get("id") {
                result["responseId"] = id.clone();
            }
            if let Some(usage) = event.get("usage").filter(|u| u.is_object()) {
                result["usageMetadata"] = usage_to_metadata(usage);
            }
            if let Some(choice) = event.pointer("/choices/0") {
                let delta = choice.get("delta").unwrap_or(&Value::Null);
                if let Some(deltas) = delta.get("tool_calls").and_then(Value::as_array) {
                    for item in deltas {
                        let idx = item.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let entry = tool_calls.entry(idx).or_default();
                        if let Some(id) = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            entry.id = id.to_owned();
                        }
                        if let Some(name) = item.pointer("/function/name").and_then(Value::as_str) {
                            entry.name.push_str(name);
                        }
                        if let Some(args) = item.pointer("/function/arguments").and_then(Value::as_str) {
                            entry.arguments.push_str(args);
                        }
                    }
                }
                let mut parts = Vec::new();
                if let Some(thought) = delta.get("reasoning_content").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    parts.push(json!({"text": thought, "thought": true}));
                }
                if let Some(text) = delta.get("content").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    parts.push(json!({"text": text}));
                }
                let finish = choice
                    .get("finish_reason")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                if finish.is_some() && !tool_calls.is_empty() {
                    for tc in std::mem::take(&mut tool_calls).into_values() {
                        if tc.name.is_empty() {
                            continue;
                        }
                        let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                        parts.push(json!({"functionCall": {"id": tc.id, "name": tc.name, "args": args}}));
                    }
                }
                let mut candidate = json!({"index": 0, "content": {"role": "model", "parts": parts}});
                if let Some(finish) = finish {
                    candidate["finishReason"] = json!(map_finish_reason(finish));
                }
                result["candidates"] = json!([candidate]);
            }
            yield Bytes::from(format!("data: {result}\n\n"));
        }
        if !completed {
            Err("WorkBuddy AI SSE disconnected before [DONE]".to_string())?;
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
    let body = to_openai_chat_request(canonical, model, true)?;
    let (account_id, response) = send_upstream(
        headers,
        &body,
        model,
        true,
        allowed_accounts,
        timeout_secs,
        None,
    )
    .await?;
    let reply = if stream {
        CanonicalReply::Stream(openai_sse_to_canonical_stream(response))
    } else {
        let value = collect_native_chat_sse(response, model).await?;
        let canonical = openai_json_to_canonical(&value).map_err(|msg| ApiError::new(502, msg))?;
        CanonicalReply::Json(canonical)
    };
    Ok((account_id, reply))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_canonical_multimodal_and_tools_to_openai_chat() {
        let canonical = json!({
            "request": {
                "systemInstruction": {"parts": [{"text": "Be concise"}]},
                "contents": [
                    {
                        "role": "user",
                        "parts": [
                            {"text": "Check this"},
                            {"inlineData": {"mimeType": "image/png", "data": "AQID"}}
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
                            {"functionResponse": {"id": "call_1", "name": "lookup", "response": {"result": "ok"}}}
                        ]
                    }
                ],
                "tools": [{
                    "functionDeclarations": [{
                        "name": "lookup",
                        "description": "Find",
                        "parameters": {"type": "object"}
                    }]
                }],
                "toolConfig": {"functionCallingConfig": {"mode": "AUTO"}}
            }
        });
        let req = to_openai_chat_request(&canonical, "deepseek-v4.1-flash", false).unwrap();
        assert_eq!(req["model"], "deepseek-v4.1-flash");
        assert_eq!(req["messages"][0], json!({"role": "system", "content": "Be concise"}));
        assert_eq!(req["messages"][1]["content"][1]["type"], "image_url");
        assert_eq!(req["messages"][2]["tool_calls"][0]["function"]["name"], "lookup");
        assert_eq!(req["messages"][3]["role"], "tool");
        assert_eq!(req["messages"][3]["content"], "ok");
        assert_eq!(req["tool_choice"], "auto");
    }

    #[tokio::test]
    async fn upstream_sends_workbuddy_headers_and_parses_chat_response() {
        let captured = std::sync::Arc::new(parking_lot::Mutex::new(HashMap::<String, String>::new()));
        let captured_clone = captured.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/v2/chat/completions",
            axum::routing::post(move |headers: HeaderMap| {
                let captured = captured_clone.clone();
                async move {
                    let mut map = captured.lock();
                    for (k, v) in headers.iter() {
                        if let Ok(s) = v.to_str() {
                            map.insert(k.as_str().to_owned(), s.to_owned());
                        }
                    }
                    axum::Json(json!({
                        "id": "chatcmpl-1",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
                    }))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let cred = Credential {
            access_token: "wb-tok".into(),
            domain: "www.workbuddy.ai".into(),
            uid: Some("uid-9".into()),
            enterprise_id: Some("ent-9".into()),
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = build_upstream_request(
            &client,
            &format!("http://{addr}/v2/chat/completions"),
            &cred,
            "conv-1",
            false,
            &json!({"model": "deepseek-v4.1-flash", "messages": [{"role": "user", "content": "hi"}]}),
        )
        .send()
        .await
        .unwrap();
        let json_val = read_json_response(resp).await.unwrap();
        let canonical = openai_json_to_canonical(&json_val).unwrap();
        assert_eq!(canonical["candidates"][0]["content"]["parts"][0]["text"], "OK");

        let headers = captured.lock();
        assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer wb-tok"));
        assert_eq!(headers.get("x-domain").map(String::as_str), Some("www.workbuddy.ai"));
        assert_eq!(headers.get("x-user-id").map(String::as_str), Some("uid-9"));
        assert_eq!(headers.get("x-enterprise-id").map(String::as_str), Some("ent-9"));
        assert_eq!(headers.get("x-tenant-id").map(String::as_str), Some("ent-9"));
        assert_eq!(headers.get("x-product").map(String::as_str), Some("workbuddy-ai"));
        assert!(headers.get("x-userinfo").is_some());
        server.abort();
    }

    #[test]
    fn leading_system_prompt_normalized_when_missing_or_developer() {
        let mut no_sys = vec![json!({"role": "user", "content": "hi"})];
        ensure_leading_system_message(&mut no_sys);
        assert_eq!(no_sys[0]["role"], "system");
        assert_eq!(no_sys[1]["role"], "user");

        let mut dev = vec![
            json!({"role": "developer", "content": "Be brief"}),
            json!({"role": "user", "content": "hi"}),
        ];
        ensure_leading_system_message(&mut dev);
        assert_eq!(dev.len(), 2);
        assert_eq!(dev[0], json!({"role": "system", "content": "Be brief"}));

        let req = to_openai_chat_request(
            &json!({"request": {"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}}),
            "deepseek-v4.1-flash",
            true,
        )
        .unwrap();
        assert_eq!(req["messages"][0]["role"], "system");
        assert_eq!(req["messages"][1]["role"], "user");
    }

    #[tokio::test]
    async fn collect_native_chat_sse_reconstructs_full_chat_completion() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sse = concat!(
            ": heartbeat\n\n",
            "data: {\"id\":\"wb-1\",\"model\":\"deepseek-v4.1-flash\",\"created\":123,\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\",\"reasoning_content\":\"think \"},\"finish_reason\":\"\"}]}\n\n",
            "data: {\"id\":\"wb-1\",\"model\":\"deepseek-v4.1-flash\",\"created\":123,\"choices\":[{\"index\":0,\"delta\":{\"content\":\"O\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"get_info\",\"arguments\":\"{\\\"k\\\":\"}}]},\"finish_reason\":\"\"}]}\n\n",
            "data: {\"id\":\"wb-1\",\"model\":\"deepseek-v4.1-flash\",\"created\":123,\"choices\":[{\"index\":0,\"delta\":{\"content\":\"K\",\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
            "data: [DONE]\n\n"
        );
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(move || async move { ([("content-type", "text/event-stream")], sse) }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let resp = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{addr}"))
            .send()
            .await
            .unwrap();
        let chat = collect_native_chat_sse(resp, "deepseek-v4.1-flash")
            .await
            .unwrap();
        assert_eq!(chat["choices"][0]["message"]["content"], "OK");
        assert_eq!(chat["choices"][0]["message"]["reasoning_content"], "think ");
        assert_eq!(chat["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "get_info");
        assert_eq!(chat["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"], "{\"k\":1}");
        assert_eq!(chat["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(chat["usage"]["total_tokens"], 12);
        server.abort();
    }

    #[tokio::test]
    async fn sse_stream_ignores_empty_finish_reason_until_stop() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sse = concat!(
            "data: {\"id\":\"wb-2\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"},\"finish_reason\":\"\"}]}\n\n",
            "data: {\"id\":\"wb-2\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"!\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(move || async move { ([("content-type", "text/event-stream")], sse) }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let resp = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{addr}"))
            .send()
            .await
            .unwrap();
        let mut stream = openai_sse_to_canonical_stream(resp);
        let first = String::from_utf8(stream.next().await.unwrap().unwrap().to_vec()).unwrap();
        let second = String::from_utf8(stream.next().await.unwrap().unwrap().to_vec()).unwrap();
        assert!(!first.contains("finishReason"));
        assert!(second.contains("\"finishReason\":\"STOP\""));
        server.abort();
    }
}
