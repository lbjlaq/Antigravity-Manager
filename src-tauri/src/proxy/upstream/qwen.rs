//! OpenAI Chat Completions transport for Qwen (DashScope / Model Studio & Qwen Code OAuth).

use super::openai_compatible::{
    api_client, sse_frames, ApiError, CanonicalReply, CanonicalStream, MAX_SSE_FRAME_BYTES,
};
use crate::modules::qwen_accounts::Credential;
use axum::http::HeaderMap;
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

fn resolve_endpoint(inference_origin: &str) -> String {
    let trimmed = inference_origin.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

fn header_session_id(headers: &HeaderMap) -> Option<String> {
    for key in [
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

fn partition_candidates(
    mut eligible: Vec<String>,
    session: Option<&str>,
    now: Instant,
) -> Vec<String> {
    let mut ready = Vec::with_capacity(eligible.len());
    let mut cooling: Vec<(String, Duration)> = Vec::new();
    {
        let mut cooldown = COOLDOWN.lock();
        cooldown.retain(|_, until| *until > now);
        for id in eligible.drain(..) {
            if let Some(until) = cooldown.get(&id) {
                cooling.push((id, until.saturating_duration_since(now)));
            } else {
                ready.push(id);
            }
        }
    }

    // If every candidate is cooling down (e.g. only 1 account), still attempt in earliest-expiry
    // order so the real upstream status/message is returned rather than a local 429.
    let mut active = if ready.is_empty() {
        cooling.sort_by_key(|(_, remaining)| *remaining);
        cooling.into_iter().map(|(id, _)| id).collect()
    } else {
        ready
    };

    let pinned_id = session.and_then(|key| {
        let mut pinned = PINNED.lock();
        pinned.retain(|_, (_, expires)| *expires > now);
        pinned.get(key).map(|(id, _)| id.clone())
    });

    let mut ordered = Vec::with_capacity(active.len());
    if let Some(pinned) = pinned_id {
        if let Some(pos) = active.iter().position(|id| id == &pinned) {
            ordered.push(active.remove(pos));
        }
    }
    if !active.is_empty() {
        let offset = NEXT_ACCOUNT.fetch_add(1, Ordering::Relaxed) % active.len();
        active.rotate_left(offset);
        ordered.extend(active);
    }
    ordered
}

fn select_candidates(
    model: &str,
    session: Option<&str>,
    allowed_accounts: Option<&HashSet<String>>,
) -> Result<Vec<String>, ApiError> {
    let mut eligible = crate::modules::qwen_accounts::candidate_ids_for_model(model)
        .map_err(|error| ApiError::new(503, error))?;
    if let Some(allowed) = allowed_accounts {
        if !allowed.contains("qwen-pool") {
            eligible.retain(|id| allowed.contains(id));
        }
        if eligible.is_empty() {
            return Err(ApiError::new(
                403,
                "Qwen account pool is outside this token's allowed accounts",
            ));
        }
    } else if eligible.is_empty() {
        return Err(ApiError::new(
            503,
            "No enabled Qwen accounts are available. Add an API key or login with Qwen first",
        ));
    }

    Ok(partition_candidates(eligible, session, Instant::now()))
}

fn record_cooldown_secs(account_id: &str, seconds: u64) {
    COOLDOWN.lock().insert(
        account_id.to_owned(),
        Instant::now() + Duration::from_secs(seconds.clamp(1, 600)),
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
    stream: bool,
    body: &Value,
) -> reqwest::RequestBuilder {
    let accept = if stream {
        "text/event-stream"
    } else {
        "application/json"
    };
    client
        .post(endpoint)
        .header("content-type", "application/json")
        .header("accept", accept)
        .bearer_auth(&cred.access_token)
        .json(body)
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
    let mut error = ApiError::new(status, format!("Qwen returned HTTP {status}"));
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
            .and_then(Value::as_str)
        {
            error.message = message.into();
            error.openai_body = Some(value);
        } else {
            error.openai_body = Some(value);
        }
    } else if !body.is_empty() {
        let snippet = String::from_utf8_lossy(&body);
        if !snippet.trim().is_empty() {
            error.message = format!(
                "Qwen returned HTTP {status}: {}",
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
    let candidates = select_candidates(model, session.as_deref(), allowed_accounts)?;
    let max_attempts = candidates.len().min(5);
    let timeout = Duration::from_secs(timeout_secs);
    let start = Instant::now();
    let mut last_error: Option<ApiError> = None;

    for account_id in candidates.into_iter().take(max_attempts) {
        let remaining = timeout
            .checked_sub(start.elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| ApiError::new(504, "Timed out waiting for Qwen upstream"))?;

        let mut cred = match crate::modules::qwen_accounts::credential_for_account(&account_id).await
        {
            Ok(cred) => cred,
            Err(error) => {
                let err = ApiError::new(error.status, error.message);
                if matches!(error.status, 401 | 403) {
                    last_error = Some(err);
                    continue;
                }
                return Err(err);
            }
        };

        let mut tried_refresh = false;
        loop {
            let client = api_client(remaining)?;
            let endpoint = endpoint_override
                .map(str::to_owned)
                .unwrap_or_else(|| resolve_endpoint(&cred.inference_origin));

            let response = match build_upstream_request(&client, &endpoint, &cred, stream, body)
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    last_error = Some(ApiError::new(
                        if error.is_timeout() { 504 } else { 502 },
                        "Could not reach Qwen upstream",
                    ));
                    break;
                }
            };

            let status = response.status().as_u16();
            if response.status().is_success() {
                record_pin(session.as_deref(), &account_id);
                return Ok((account_id, response));
            }

            let err = http_error(response).await;
            if status == 401 {
                if !tried_refresh && cred.auth_mode.eq_ignore_ascii_case("oauth") && cred.can_refresh
                {
                    tried_refresh = true;
                    match crate::modules::qwen_accounts::force_refresh_account(&account_id).await {
                        Ok(refreshed) => {
                            cred = refreshed;
                            continue;
                        }
                        Err(refresh_err) => {
                            last_error = Some(ApiError::new(refresh_err.status, refresh_err.message));
                            break;
                        }
                    }
                }
                let _ = crate::modules::qwen_accounts::mark_requires_reauth(&account_id).await;
                last_error = Some(err);
                break;
            }
            if status == 402 {
                record_cooldown_secs(&account_id, 600);
                last_error = Some(err);
                break;
            }
            if status == 429 {
                let retry_secs = err
                    .retry_after
                    .as_deref()
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(60)
                    .clamp(15, 600);
                record_cooldown_secs(&account_id, retry_secs);
                last_error = Some(err);
                break;
            }
            if status >= 500 {
                record_cooldown_secs(&account_id, 30);
                last_error = Some(err);
                break;
            }
            return Err(err);
        }
    }

    Err(last_error.unwrap_or_else(|| ApiError::new(503, "No Qwen account succeeded")))
}

async fn read_json_response(mut response: reqwest::Response) -> Result<Value, ApiError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| ApiError::new(502, e.without_url().to_string()))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_SSE_FRAME_BYTES {
            return Err(ApiError::new(502, "Qwen response exceeded 24 MiB"));
        }
        body.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|_| ApiError::new(502, "Invalid JSON in Qwen response"))?;
    if let Some(error) = value.get("error").filter(|v| !v.is_null()) {
        let msg = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Qwen upstream error");
        let mut api_err = ApiError::new(502, msg);
        api_err.openai_body = Some(value);
        return Err(api_err);
    }
    Ok(value)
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
    obj.insert("stream".into(), json!(stream));
    obj.remove("session_id");
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        super::freepi::normalize_developer_roles(messages);
    }

    let (account_id, response) = send_upstream(
        headers,
        &payload,
        model,
        stream,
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
            NativeReply::Json(read_json_response(response).await?),
        ))
    }
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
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
                .map_err(|_| "Invalid JSON in Qwen SSE".to_string())?;
            if let Some(error) = event.get("error").filter(|v| !v.is_null()) {
                Err(error.get("message").and_then(Value::as_str).unwrap_or("Qwen stream error").to_string())?;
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
            Err("Qwen SSE disconnected before [DONE]".to_string())?;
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
    let body = super::freepi::to_openai_chat_request(canonical, model, stream)?;
    let (account_id, response) = send_upstream(
        headers,
        &body,
        model,
        stream,
        allowed_accounts,
        timeout_secs,
        None,
    )
    .await?;
    let reply = if stream {
        CanonicalReply::Stream(openai_sse_to_canonical_stream(response))
    } else {
        let value = read_json_response(response).await?;
        let canonical = super::freepi::openai_json_to_canonical(&value)
            .map_err(|msg| ApiError::new(502, msg))?;
        CanonicalReply::Json(canonical)
    };
    Ok((account_id, reply))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_compatible_mode_and_v1_endpoints() {
        assert_eq!(
            resolve_endpoint("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions"
        );
        assert_eq!(
            resolve_endpoint("https://portal.qwen.ai/v1/"),
            "https://portal.qwen.ai/v1/chat/completions"
        );
        assert_eq!(
            resolve_endpoint("https://custom.example.com"),
            "https://custom.example.com/v1/chat/completions"
        );
    }

    #[test]
    fn single_cooling_account_still_routes_instead_of_fake_429() {
        record_cooldown_secs("qwen-only", 600);
        let ordered = partition_candidates(vec!["qwen-only".into()], None, Instant::now());
        assert_eq!(ordered, vec!["qwen-only".to_string()]);
    }

    #[tokio::test]
    async fn mock_chat_and_sse_streaming_preserve_reasoning_content() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/compatible-mode/v1/chat/completions",
            axum::routing::post(|headers: HeaderMap, axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(
                    headers.get("authorization").and_then(|v| v.to_str().ok()),
                    Some("Bearer sk-test-qwen")
                );
                if body.get("stream").and_then(Value::as_bool) == Some(true) {
                    let sse = concat!(
                        "data: {\"id\":\"cmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"think\",\"content\":\"\"}}]}\n\n",
                        "data: {\"id\":\"cmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"OK\"},\"finish_reason\":\"stop\"}]}\n\n",
                        "data: [DONE]\n\n"
                    );
                    return axum::response::Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(sse))
                        .unwrap();
                }
                axum::response::IntoResponse::into_response(axum::Json(json!({
                    "id": "cmpl-1",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}]
                })))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let endpoint = format!("http://{addr}/compatible-mode/v1/chat/completions");
        let cred = Credential {
            id: "q1".into(),
            access_token: "sk-test-qwen".into(),
            inference_origin: endpoint.clone(),
            auth_mode: "api_key".into(),
            can_refresh: false,
        };
        let r1 = build_upstream_request(
            &client,
            &endpoint,
            &cred,
            false,
            &json!({"model": "qwen-plus", "messages": [{"role": "user", "content": "hi"}], "stream": false}),
        )
        .send()
        .await
        .unwrap();
        let v1 = read_json_response(r1).await.unwrap();
        assert_eq!(v1["choices"][0]["message"]["content"], "OK");

        let r2 = build_upstream_request(
            &client,
            &endpoint,
            &cred,
            true,
            &json!({"model": "qwen-plus", "messages": [{"role": "user", "content": "hi"}], "stream": true}),
        )
        .send()
        .await
        .unwrap();
        let mut s = openai_sse_to_canonical_stream(r2);
        let mut chunks = Vec::new();
        while let Some(chunk) = s.next().await {
            chunks.push(String::from_utf8(chunk.unwrap().to_vec()).unwrap());
        }
        let joined = chunks.join("");
        assert!(joined.contains("\"thought\":true"));
        assert!(joined.contains("\"OK\""));
        assert!(joined.contains("data: [DONE]"));
        server.abort();
    }
}
