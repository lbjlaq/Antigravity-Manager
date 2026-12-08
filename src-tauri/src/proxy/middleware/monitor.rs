use crate::proxy::middleware::auth::UserTokenIdentity;
use crate::proxy::monitor::{ProxyRequestLog, UpstreamRequestBodyHolder};
use crate::proxy::server::AppState;
use axum::{
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use base64::Engine as _;
use futures::{Stream, StreamExt};
use serde_json::Value;
use std::time::Instant;

const MAX_REQUEST_LOG_SIZE: usize = 100 * 1024 * 1024; // 100MB log capture cap (never drops larger bodies)
const MAX_RESPONSE_LOG_SIZE: usize = 100 * 1024 * 1024; // 100MB for image responses
/// Bound in-memory SSE log capture to prevent unbounded per-stream heap growth (Issue #4054).
const MAX_STREAM_CAPTURE_BYTES: usize = 4 * 1024 * 1024; // 4MB
const MAX_LOGGED_FIELD_CHARS: usize = 500;

fn parse_content_length(headers: &axum::http::HeaderMap) -> Option<usize> {
    headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
}

fn build_body_error_response(
    status: axum::http::StatusCode,
    code: &str,
    message: String,
) -> Response {
    let body = serde_json::json!({
        "error": {
            "message": message,
            "type": code,
            "code": status.as_u16()
        }
    })
    .to_string();
    Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn is_body_length_limit_error(err: &axum::Error) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = current {
        if e.to_string().to_ascii_lowercase().contains("length limit") {
            return true;
        }
        current = e.source();
    }
    false
}

async fn prepare_post_request_for_monitor(
    request: Request,
    max_body_size: usize,
    max_log_size: usize,
    request_content_type: &str,
    uri: &str,
    model: &mut Option<String>,
) -> Result<(Request, Option<String>), Response> {
    if let Some(declared_len) = parse_content_length(request.headers()) {
        if declared_len > max_body_size {
            tracing::warn!(
                declared_bytes = declared_len,
                limit_bytes = max_body_size,
                uri = uri,
                "Rejecting POST request exceeding max body limit with HTTP 413"
            );
            return Err(build_body_error_response(
                axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                format!(
                    "Request body size ({} bytes) exceeds gateway limit ({} MB). Raise ABV_MAX_BODY_SIZE or enable Multimodal Sliding Window.",
                    declared_len,
                    (max_body_size / (1024 * 1024)).max(1)
                ),
            ));
        }

        // Larger than log capture cap but within max_body_size: pass original Body through
        // without double-buffering or replacing with Body::empty().
        if declared_len > max_log_size {
            return Ok((
                request,
                Some(format!(
                    "[Large Request Body: {} bytes, log capture skipped]",
                    declared_len
                )),
            ));
        }
    }

    let (parts, body) = request.into_parts();
    match axum::body::to_bytes(body, max_body_size).await {
        Ok(bytes) => {
            let captured = if bytes.len() > max_log_size {
                Some(format!(
                    "[Large Request Body: {} bytes, log capture skipped]",
                    bytes.len()
                ))
            } else if request_content_type.starts_with("multipart/form-data") {
                if let Some((summary, multipart_model)) =
                    summarize_multipart_request(&bytes, request_content_type, uri)
                {
                    if model.is_none() {
                        *model = multipart_model;
                    }
                    Some(summary)
                } else {
                    Some(format!(
                        "[Multipart Request Data: {} bytes, failed to parse summary]",
                        bytes.len()
                    ))
                }
            } else if let Ok(s) = std::str::from_utf8(&bytes) {
                if model.is_none() {
                    *model = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| {
                        v.get("model")
                            .and_then(|m| m.as_str())
                            .map(|m_str| m_str.to_string())
                    });
                }
                Some(s.to_string())
            } else {
                Some("[Binary Request Data]".to_string())
            };
            Ok((Request::from_parts(parts, Body::from(bytes)), captured))
        }
        Err(err) => {
            if is_body_length_limit_error(&err) {
                tracing::warn!(
                    limit_bytes = max_body_size,
                    uri = uri,
                    "Streaming POST body exceeded max body limit; returning HTTP 413"
                );
                Err(build_body_error_response(
                    axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                    "payload_too_large",
                    format!(
                        "Request body exceeds gateway limit ({} MB). Raise ABV_MAX_BODY_SIZE or enable Multimodal Sliding Window.",
                        (max_body_size / (1024 * 1024)).max(1)
                    ),
                ))
            } else {
                tracing::warn!(
                    error = %err,
                    uri = uri,
                    "Failed to buffer POST request body in monitor middleware"
                );
                Err(build_body_error_response(
                    axum::http::StatusCode::BAD_REQUEST,
                    "invalid_request_body",
                    format!("Failed to read request body: {}", err),
                ))
            }
        }
    }
}

async fn next_chunk_while_receiver_open<S, T>(
    stream: &mut S,
    tx: &tokio::sync::mpsc::Sender<T>,
) -> Option<S::Item>
where
    S: Stream + Unpin,
{
    tokio::select! {
        biased;
        _ = tx.closed() => None,
        chunk = stream.next() => chunk,
    }
}

fn truncate_for_log(value: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in value.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            return out;
        }
        out.push(ch);
    }
    out
}

fn extract_quoted_param(header: &str, key: &str) -> Option<String> {
    let needle = format!("{}=\"", key);
    let start = header.find(&needle)? + needle.len();
    let rest = &header[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_boundary(content_type: &str) -> Option<String> {
    content_type.split(';').find_map(|part| {
        let trimmed = part.trim();
        let value = trimmed.strip_prefix("boundary=")?;
        Some(value.trim_matches('"').to_string())
    })
}

/// 检测纯文本是否为典型探活/连通性探测词
fn is_probe_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let clean = lower.trim_end_matches(&['.', '?', '!', '~', '。', '？', '！', '～', '=', ' '][..]);
    let clean_no_spaces = clean.replace(' ', "");

    matches!(
        clean,
        "hi" | "hello"
            | "hey"
            | "ping"
            | "pong"
            | "test"
            | "testing"
            | "echo"
            | "health"
            | "healthcheck"
            | "health_check"
            | "health check"
            | "check"
            | "are you there"
            | "are you alive"
            | "warmup"
            | "你好"
            | "您好"
            | "在吗"
            | "测试"
            | "测速"
    ) || matches!(clean_no_spaces.as_str(), "1+1" | "1+1=2" | "1+2" | "2+2")
}

/// 检测 Gemini 格式负载（包括顶层或位于 "request" 内部）是否为纯粹的探针请求
fn is_gemini_probe_payload(val: &Value) -> bool {
    let req_obj = val.get("request").unwrap_or(val);

    // 1. 系统指令：若存在非空 systemInstruction，绝非探针
    if let Some(sys) = req_obj
        .get("systemInstruction")
        .or_else(|| req_obj.get("system_instruction"))
    {
        if let Some(parts) = sys.get("parts").and_then(|p| p.as_array()) {
            let has_content = parts.iter().any(|p| {
                p.get("text")
                    .and_then(|t| t.as_str())
                    .map_or(false, |s| !s.trim().is_empty())
            });
            if has_content {
                return false;
            }
        }
    }

    // 2. 工具调用：若包含 tools 且非空，绝非探针
    if let Some(tools) = req_obj.get("tools").and_then(|t| t.as_array()) {
        if !tools.is_empty() {
            return false;
        }
    }

    // 3. contents 数组：必须严格只有 1 条消息且角色为 "user"
    let Some(contents) = req_obj.get("contents").and_then(|c| c.as_array()) else {
        return false;
    };
    if contents.len() != 1 {
        return false;
    }

    let first_content = &contents[0];
    let role = first_content
        .get("role")
        .and_then(|r| r.as_str())
        .unwrap_or("");
    if role != "user" {
        return false;
    }

    // 4. parts 数组：必须严格只有 1 个 part，且为纯文本
    let Some(parts) = first_content.get("parts").and_then(|p| p.as_array()) else {
        return false;
    };
    if parts.len() != 1 {
        return false;
    }

    let first_part = &parts[0];
    if first_part.get("inlineData").is_some()
        || first_part.get("functionCall").is_some()
        || first_part.get("fileData").is_some()
    {
        return false;
    }

    let Some(text) = first_part.get("text").and_then(|t| t.as_str()) else {
        return false;
    };

    is_probe_text(text)
}

/// 检测原始客户端请求报文（兼容 OpenAI / Claude 等不同协议格式）是否为纯粹的探针请求
fn is_raw_request_probe_payload(val: &Value) -> bool {
    // 1. 系统指令/提示词检查
    if let Some(sys) = val.get("system") {
        match sys {
            Value::String(s) if !s.trim().is_empty() => return false,
            Value::Array(arr) if !arr.is_empty() => return false,
            _ => {}
        }
    }
    if let Some(ins) = val.get("instructions").and_then(|v| v.as_str()) {
        if !ins.trim().is_empty() {
            return false;
        }
    }

    // 2. 工具调用检查
    if let Some(tools) = val.get("tools").and_then(|t| t.as_array()) {
        if !tools.is_empty() {
            return false;
        }
    }

    // 3. OpenAI / Claude 风格 messages 检查
    if let Some(messages) = val.get("messages").and_then(|m| m.as_array()) {
        if messages.len() != 1 {
            return false;
        }
        let msg = &messages[0];
        let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
        if role != "user" {
            return false;
        }

        // content 可以是字符串，也可以是 ContentBlock 数组
        if let Some(content_str) = msg.get("content").and_then(|c| c.as_str()) {
            return is_probe_text(content_str);
        } else if let Some(content_arr) = msg.get("content").and_then(|c| c.as_array()) {
            if content_arr.len() == 1 {
                let first_block = &content_arr[0];
                if let Some(text) = first_block.get("text").and_then(|t| t.as_str()) {
                    return is_probe_text(text);
                }
            }
        }
        return false;
    }

    // 4. OpenAI Responses API 风格 input 检查
    if let Some(input) = val.get("input").and_then(|i| i.as_array()) {
        if input.len() != 1 {
            return false;
        }
        let item = &input[0];
        let role = item.get("role").and_then(|r| r.as_str()).unwrap_or("");
        if role != "user" {
            return false;
        }
        if let Some(content_str) = item.get("content").and_then(|c| c.as_str()) {
            return is_probe_text(content_str);
        }
        return false;
    }

    // 5. 原生 Gemini 格式 contents 检查
    if val.get("contents").is_some() {
        return is_gemini_probe_payload(val);
    }

    false
}

/// 综合判断是否为第三方网关探测请求
fn is_third_party_probe_request(request_body: Option<&str>, upstream_body: Option<&str>) -> bool {
    // 优先从转换后的上游 Gemini 报文进行协议无关判定
    if let Some(up_str) = upstream_body {
        if let Ok(json_val) = serde_json::from_str::<Value>(up_str) {
            if is_gemini_probe_payload(&json_val) {
                return true;
            }
        }
    }

    // 兜底从客户端原始请求报文判定
    if let Some(raw_str) = request_body {
        if let Ok(json_val) = serde_json::from_str::<Value>(raw_str) {
            if is_raw_request_probe_payload(&json_val) {
                return true;
            }
        }
    }

    false
}

/// 噪音请求日志抑制判定。
///
/// 面板「捕获健康请求」胶囊开关（`capture_health_logs`）**默认关闭**。关闭时：
/// 1. **所有 GET 成功请求一律不记录、不落库**（含 `/v1/models`、`/v1beta/models`、`/v1/models/claude`
/// 等模型列表轮询，以及 `/health` `/healthz` `/api/health` 探针）。
/// 2. **第三方网关（如 NewAPI / OneAPI 等）发送的纯粹探活/测试请求（POST 且仅含单条极简测试消息如 "hi"）成功时不记录、不落库**。
///
/// 之所以抑制这类请求：真实客户端的健康/能力探测会高频轮询模型列表或定期发送 "hi" 探活探测，
/// 这类请求没有对话语义、无业务价值，却会把真实业务日志挤出视图。
///
/// 边界（刻意保守，绝不影响排障）：
/// - 失败请求（非 2xx）**始终记录**，无论路径与方法，报错始终展示；
/// - 真实业务请求（多轮对话、带系统提示词、带工具、非探针文本等）**始终记录**；
/// - 开关开启（或环境变量 `ABV_LOG_HEALTH_CHECKS` 为真）时全部记录并落库。
fn should_skip_request_log(
    method: &str,
    status: axum::http::StatusCode,
    capture_enabled: bool,
    request_body: Option<&str>,
    upstream_body: Option<&str>,
) -> bool {
    if capture_enabled || !status.is_success() {
        return false;
    }

    if method.eq_ignore_ascii_case("GET") {
        return true;
    }

    if method.eq_ignore_ascii_case("POST") {
        return is_third_party_probe_request(request_body, upstream_body);
    }

    false
}

fn should_log_health_checks() -> bool {
    crate::proxy::monitor::health_log_capture_enabled_by_env()
}

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || start >= haystack.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|idx| start + idx)
}

fn trim_part_tail(mut part: &[u8]) -> &[u8] {
    if part.ends_with(b"\r\n") {
        part = &part[..part.len() - 2];
    } else if part.ends_with(b"\n") {
        part = &part[..part.len() - 1];
    }
    part
}

fn summarize_multipart_request(
    bytes: &[u8],
    content_type: &str,
    uri: &str,
) -> Option<(String, Option<String>)> {
    let boundary = extract_boundary(content_type)?;
    let marker = format!("--{}", boundary).into_bytes();
    let mut cursor = find_subslice(bytes, &marker, 0)?;
    let mut fields = serde_json::Map::new();
    let mut files = Vec::new();
    let mut model = None;

    loop {
        cursor += marker.len();
        if cursor >= bytes.len() || bytes[cursor..].starts_with(b"--") {
            break;
        }
        if bytes[cursor..].starts_with(b"\r\n") {
            cursor += 2;
        } else if bytes[cursor..].starts_with(b"\n") {
            cursor += 1;
        }

        let Some(next_boundary) = find_subslice(bytes, &marker, cursor) else {
            break;
        };
        let part = trim_part_tail(&bytes[cursor..next_boundary]);
        cursor = next_boundary;

        let (headers, body) = if let Some(idx) = find_subslice(part, b"\r\n\r\n", 0) {
            (&part[..idx], &part[idx + 4..])
        } else if let Some(idx) = find_subslice(part, b"\n\n", 0) {
            (&part[..idx], &part[idx + 2..])
        } else {
            continue;
        };

        let headers_text = String::from_utf8_lossy(headers);
        let disposition = headers_text
            .lines()
            .find(|line| {
                line.to_ascii_lowercase()
                    .starts_with("content-disposition:")
            })
            .unwrap_or("");
        let content_type = headers_text
            .lines()
            .find(|line| line.to_ascii_lowercase().starts_with("content-type:"))
            .and_then(|line| {
                line.split_once(':')
                    .map(|(_, value)| value.trim().to_string())
            });
        let Some(name) = extract_quoted_param(disposition, "name") else {
            continue;
        };
        let filename = extract_quoted_param(disposition, "filename");

        if filename.is_some() || content_type.as_deref().unwrap_or("").starts_with("image/") {
            files.push(serde_json::json!({
                "field": name,
                "filename": filename,
                "content_type": content_type,
                "bytes": body.len()
            }));
        } else if let Ok(text) = std::str::from_utf8(body) {
            let value = truncate_for_log(text.trim(), MAX_LOGGED_FIELD_CHARS);
            if name == "model" {
                model = Some(value.clone());
            }
            fields.insert(name, Value::String(value));
        } else {
            fields.insert(
                name,
                Value::String(format!("[binary field: {} bytes]", body.len())),
            );
        }
    }

    let summary = serde_json::json!({
        "content_type": "multipart/form-data",
        "path": uri,
        "fields": fields,
        "files": files,
        "raw_bytes": bytes.len()
    });
    let rendered = serde_json::to_string_pretty(&summary).ok()?;
    Some((rendered, model))
}

fn image_mime_and_dimensions(bytes: &[u8]) -> (String, Option<(u32, u32)>) {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 {
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return ("image/png".to_string(), Some((width, height)));
    }

    if bytes.starts_with(b"\xff\xd8") {
        let mut idx = 2;
        while idx + 9 < bytes.len() {
            if bytes[idx] != 0xff {
                idx += 1;
                continue;
            }
            let marker = bytes[idx + 1];
            if marker == 0xd9 || marker == 0xda {
                break;
            }
            if idx + 4 > bytes.len() {
                break;
            }
            let segment_len = u16::from_be_bytes([bytes[idx + 2], bytes[idx + 3]]) as usize;
            if segment_len < 2 || idx + 2 + segment_len > bytes.len() {
                break;
            }
            if matches!(
                marker,
                0xc0 | 0xc1
                    | 0xc2
                    | 0xc3
                    | 0xc5
                    | 0xc6
                    | 0xc7
                    | 0xc9
                    | 0xca
                    | 0xcb
                    | 0xcd
                    | 0xce
                    | 0xcf
            ) && segment_len >= 7
            {
                let height = u16::from_be_bytes([bytes[idx + 5], bytes[idx + 6]]) as u32;
                let width = u16::from_be_bytes([bytes[idx + 7], bytes[idx + 8]]) as u32;
                return ("image/jpeg".to_string(), Some((width, height)));
            }
            idx += 2 + segment_len;
        }
        return ("image/jpeg".to_string(), None);
    }

    ("application/octet-stream".to_string(), None)
}

fn summarize_image_json_response(json: &Value) -> Option<String> {
    let mut summary = json.clone();
    let data = summary.get_mut("data")?.as_array_mut()?;
    for item in data.iter_mut() {
        if let Some(obj) = item.as_object_mut() {
            if let Some(b64) = obj.get("b64_json").and_then(|v| v.as_str()) {
                let decoded = base64::engine::general_purpose::STANDARD.decode(b64).ok();
                let (mime_type, dimensions, bytes) = decoded
                    .as_deref()
                    .map(|bytes| {
                        let (mime, dims) = image_mime_and_dimensions(bytes);
                        (mime, dims, bytes.len())
                    })
                    .unwrap_or_else(|| ("unknown".to_string(), None, b64.len() * 3 / 4));
                obj.remove("b64_json");
                obj.insert(
                    "image".to_string(),
                    serde_json::json!({
                        "encoding": "base64",
                        "redacted": true,
                        "mime_type": mime_type,
                        "bytes": bytes,
                        "dimensions": dimensions.map(|(width, height)| serde_json::json!({
                            "width": width,
                            "height": height
                        }))
                    }),
                );
            } else if let Some(url) = obj.get("url").and_then(|v| v.as_str()) {
                if url.starts_with("data:image/") {
                    obj.insert(
                        "url".to_string(),
                        Value::String(format!("[data URL redacted: {} chars]", url.len())),
                    );
                }
            }
        }
    }
    serde_json::to_string_pretty(&summary).ok()
}

/// Helper function to record User Token usage
fn record_user_token_usage(
    user_token_identity: &Option<UserTokenIdentity>,
    log: &ProxyRequestLog,
    user_agent: Option<String>,
) {
    if let Some(identity) = user_token_identity {
        let _ = crate::modules::user_token_db::record_token_usage_and_ip(
            &identity.token_id,
            log.client_ip.as_deref().unwrap_or("127.0.0.1"),
            log.effective_model(),
            log.input_tokens.unwrap_or(0) as i32,
            log.output_tokens.unwrap_or(0) as i32,
            log.status as u16,
            user_agent,
        );
    }
}

fn extract_cached_tokens(usage: &Value) -> Option<u32> {
    let c = crate::proxy::pipeline::CanonicalUsage::from_gemini(usage);
    if c.cached_tokens > 0 {
        Some(c.cached_tokens)
    } else {
        None
    }
}

fn extract_input_tokens(usage: &Value) -> Option<u32> {
    let has_field = usage.get("prompt_tokens").is_some()
        || usage.get("input_tokens").is_some()
        || usage.get("total_input_tokens").is_some()
        || usage.get("promptTokenCount").is_some();
    if !has_field {
        return None;
    }
    let c = crate::proxy::pipeline::CanonicalUsage::from_gemini(usage);
    Some(c.total_input_tokens)
}

fn extract_reasoning_tokens(usage: &Value) -> Option<u32> {
    let c = crate::proxy::pipeline::CanonicalUsage::from_gemini(usage);
    if c.reasoning_tokens > 0 {
        Some(c.reasoning_tokens)
    } else {
        None
    }
}

fn extract_output_tokens(usage: &Value) -> Option<u32> {
    let has_field = usage.get("completion_tokens").is_some()
        || usage.get("output_tokens").is_some()
        || usage.get("total_output_tokens").is_some()
        || usage.get("candidatesTokenCount").is_some();
    if !has_field {
        return None;
    }
    let c = crate::proxy::pipeline::CanonicalUsage::from_gemini(usage);
    Some(c.output_tokens)
}

fn build_canonical_consolidated_response(
    thinking_content: String,
    mut thinking_signature: String,
    response_content: String,
    tool_calls: Vec<Value>,
    session_id: Option<&str>,
    log_id: &str,
    timing_obj: serde_json::Map<String, Value>,
    usage_obj: Option<serde_json::Map<String, Value>>,
) -> Value {
    // 权威网关签名回填：若当前签名为空，尝试通过工具调用ID或会话ID从网关状态机(内存 L1 / SQLite L2 DB 思考持久化)恢复
    if thinking_signature.is_empty() {
        for tc in &tool_calls {
            if let Some(call_id) = tc.get("id").and_then(|v| v.as_str()) {
                if !call_id.is_empty() {
                    if let Some(sig) = session_id.and_then(|sid| {
                        crate::proxy::SignatureCache::global().get_tool_signature(sid, call_id)
                    }) {
                        thinking_signature = sig;
                        break;
                    }
                }
            }
        }
        if thinking_signature.is_empty() {
            // 1. 优先按当前轮次的思考文本片段精准直捞专属签名
            if !thinking_content.is_empty() {
                let trimmed = thinking_content.trim();
                let snippet = crate::proxy::mappers::common_utils::safe_truncate_str(trimmed, 32);
                if let Some(sig) =
                    crate::modules::proxy_db::lookup_signature_by_thought_snippet(snippet)
                {
                    thinking_signature = sig;
                }
            }

            // 2. 兜底按会话状态机与会话数据库查找最新签名
            if thinking_signature.is_empty() {
                if let Some(sid) = session_id {
                    if let Some(sig) =
                        crate::proxy::SignatureCache::global().get_session_signature(sid)
                    {
                        thinking_signature = sig;
                    } else if let Some(sig) =
                        crate::modules::proxy_db::lookup_latest_thinking_signature(sid)
                    {
                        thinking_signature = sig;
                    }
                }
            }
        }
    }

    let mut consolidated = serde_json::Map::new();

    // 1. 会话/思考唯一标识
    let candidate_id = session_id.unwrap_or(log_id);
    consolidated.insert(
        "_session_thinking_id".to_string(),
        Value::String(candidate_id.to_string()),
    );

    // 2. 思考文本与权威签名
    if !thinking_content.is_empty() {
        consolidated.insert("thinking".to_string(), Value::String(thinking_content));
    }
    if !thinking_signature.is_empty() {
        consolidated.insert(
            "thinking_signature".to_string(),
            Value::String(thinking_signature),
        );
    }

    // 3. 正文输出
    if !response_content.is_empty() {
        consolidated.insert("content".to_string(), Value::String(response_content));
    }

    // 4. 工具调用列表 (过滤 Null)
    let clean_tool_calls: Vec<Value> = tool_calls.into_iter().filter(|v| !v.is_null()).collect();
    if !clean_tool_calls.is_empty() {
        consolidated.insert("tool_calls".to_string(), Value::Array(clean_tool_calls));
    }

    // 5. 耗时诊断
    if !timing_obj.is_empty() {
        consolidated.insert("_timing".to_string(), Value::Object(timing_obj));
    }

    // 6. 用量统计
    if let Some(usage) = usage_obj {
        if !usage.is_empty() {
            consolidated.insert("usage".to_string(), Value::Object(usage));
        }
    }

    Value::Object(consolidated)
}

fn consolidate_non_streaming_response(
    raw_json: &Value,
    log: &ProxyRequestLog,
    headers_map: &serde_json::Map<String, Value>,
    upstream_attempts: Option<Vec<crate::proxy::upstream::client::FallbackAttemptLog>>,
) -> Option<Value> {
    // 若本就已是统一的 consolidated 格式 (例如带有顶层 thinking/tool_calls 且无 choices/candidates)，直接返回 None
    if (raw_json.get("thinking").is_some()
        || raw_json.get("tool_calls").is_some()
        || raw_json.get("_session_thinking_id").is_some())
        && raw_json.get("choices").is_none()
        && raw_json.get("candidates").is_none()
    {
        return None;
    }

    let mut thinking_content = String::new();
    let mut thinking_signature = String::new();
    let mut response_content = String::new();
    let mut tool_calls = Vec::new();

    // 1. OpenAI 格式 (choices)
    if let Some(choices) = raw_json.get("choices").and_then(|c| c.as_array()) {
        for choice in choices {
            if let Some(msg) = choice.get("message") {
                if let Some(rc) = msg.get("reasoning_content").and_then(|v| v.as_str()) {
                    thinking_content.push_str(rc);
                }
                if let Some(th) = msg.get("thinking").and_then(|v| v.as_str()) {
                    thinking_content.push_str(th);
                }
                if let Some(sig) = msg
                    .get("thoughtSignature")
                    .or_else(|| msg.get("thought_signature"))
                    .or_else(|| msg.get("signature"))
                    .and_then(|v| v.as_str())
                {
                    thinking_signature = sig.to_string();
                }
                if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
                    response_content.push_str(c);
                }
                if let Some(tcs) = msg.get("tool_calls").and_then(|t| t.as_array()) {
                    for tc in tcs {
                        let id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let name = tc
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(|n| n.as_str())
                            .unwrap_or("");
                        let args = tc
                            .get("function")
                            .and_then(|f| f.get("arguments"))
                            .map(|a| {
                                if let Some(s) = a.as_str() {
                                    s.to_string()
                                } else {
                                    a.to_string()
                                }
                            })
                            .unwrap_or_else(|| "{}".to_string());
                        tool_calls.push(serde_json::json!({
                            "id": id,
                            "type": "function",
                            "function": { "name": name, "arguments": args }
                        }));
                    }
                }
            }
        }
    }
    // 2. Gemini 格式 (candidates)
    else if let Some(candidates) = raw_json.get("candidates").and_then(|c| c.as_array()) {
        for cand in candidates {
            if let Some(parts) = cand
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(|p| p.as_array())
            {
                for part in parts {
                    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                        if part
                            .get("thought")
                            .and_then(|t| t.as_bool())
                            .unwrap_or(false)
                        {
                            thinking_content.push_str(text);
                        } else {
                            response_content.push_str(text);
                        }
                    }
                    if let Some(sig) = part
                        .get("thoughtSignature")
                        .or_else(|| part.get("thought_signature"))
                        .or_else(|| part.get("signature"))
                        .or_else(|| {
                            part.get("functionCall")
                                .and_then(|fc| fc.get("thoughtSignature"))
                        })
                        .or_else(|| {
                            part.get("functionCall")
                                .and_then(|fc| fc.get("thought_signature"))
                        })
                        .and_then(|s| s.as_str())
                    {
                        thinking_signature = sig.to_string();
                    }
                    if let Some(fc) = part.get("functionCall") {
                        if let Some(name) = fc.get("name").and_then(|n| n.as_str()) {
                            let call_id = if let Some(id_str) = fc
                                .get("id")
                                .and_then(|i| i.as_str())
                                .filter(|s| !s.is_empty())
                            {
                                id_str.to_string()
                            } else {
                                crate::proxy::thinking_store::synthesize_tool_id(
                                    name,
                                    fc.get("args"),
                                    "root",
                                    tool_calls.len(),
                                )
                            };
                            let args = fc
                                .get("args")
                                .map(|a| a.to_string())
                                .unwrap_or_else(|| "{}".to_string());
                            tool_calls.push(serde_json::json!({
                                "id": call_id,
                                "type": "function",
                                "function": { "name": name, "arguments": args }
                            }));
                        }
                    }
                }
            }
        }
    }
    // 3. Claude 格式 (content 数组)
    else if let Some(content) = raw_json.get("content").and_then(|c| c.as_array()) {
        for block in content {
            match block.get("type").and_then(|t| t.as_str()) {
                Some("thinking") => {
                    if let Some(th) = block.get("thinking").and_then(|t| t.as_str()) {
                        thinking_content.push_str(th);
                    }
                    if let Some(sig) = block
                        .get("signature")
                        .or_else(|| block.get("thought_signature"))
                        .or_else(|| block.get("thoughtSignature"))
                        .and_then(|s| s.as_str())
                    {
                        thinking_signature = sig.to_string();
                    }
                }
                Some("text") => {
                    if let Some(txt) = block.get("text").and_then(|t| t.as_str()) {
                        response_content.push_str(txt);
                    }
                }
                Some("tool_use") => {
                    let id = block.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let args = block
                        .get("input")
                        .map(|a| a.to_string())
                        .unwrap_or_else(|| "{}".to_string());
                    tool_calls.push(serde_json::json!({
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": args }
                    }));
                }
                _ => {}
            }
        }
    }

    if thinking_content.is_empty()
        && thinking_signature.is_empty()
        && response_content.is_empty()
        && tool_calls.is_empty()
    {
        return None;
    }

    // 提取耗时诊断
    let mut timing_obj = serde_json::Map::new();
    for key in [
        "clean_ms",
        "norm_ms",
        "thinking_ms",
        "ttft_ms",
        "ttft_overhead_ms",
        "stream_ms",
        "total_ms",
    ] {
        let hdr_key = format!("x-timing-{}", key);
        if let Some(val) = headers_map.get(&hdr_key).and_then(|v| v.as_str()) {
            if let Ok(n) = val.parse::<f64>() {
                if key == "ttft_ms" && n <= 0.0 {
                    continue;
                }
                let out_key = key.replace("_ms", "_s");
                timing_obj.insert(out_key, serde_json::json!(n / 1000.0));
            }
        }
    }
    if !timing_obj.contains_key("ttft_s") {
        if let Some(hms) = headers_map
            .get("x-timing-headers-ms")
            .and_then(|v| v.as_str())
        {
            if let Ok(n) = hms.parse::<f64>() {
                if n > 0.0 {
                    timing_obj.insert("ttft_s".to_string(), serde_json::json!(n / 1000.0));
                }
            }
        }
    }
    if let (Some(ttft), Some(overhead)) = (
        timing_obj.get("ttft_s").and_then(|v| v.as_f64()),
        timing_obj.get("ttft_overhead_s").and_then(|v| v.as_f64()),
    ) {
        if ttft > 0.0 && overhead > 0.0 {
            timing_obj.insert(
                "ttft_total_wait_s".to_string(),
                serde_json::json!(ttft + overhead),
            );
        }
    }

    if let Some(attempts) = upstream_attempts {
        if !attempts.is_empty() {
            timing_obj.insert(
                "ttft_attempts".to_string(),
                serde_json::to_value(&attempts).unwrap_or(serde_json::Value::Null),
            );
        }
    }
    if !timing_obj.contains_key("total_s") {
        timing_obj.insert(
            "total_s".to_string(),
            serde_json::json!(log.duration as f64 / 1000.0),
        );
    }

    // 提取 Token 用量与缓存命中率
    let usage_source = raw_json
        .get("usage")
        .or_else(|| raw_json.get("usageMetadata"));
    let mut usage_obj = serde_json::Map::new();
    let input_toks = log
        .input_tokens
        .or_else(|| usage_source.and_then(extract_input_tokens))
        .unwrap_or(0);
    let output_toks = log
        .output_tokens
        .or_else(|| usage_source.and_then(extract_output_tokens))
        .unwrap_or(0);
    let cached_toks = log
        .cached_tokens
        .or_else(|| usage_source.and_then(extract_cached_tokens))
        .unwrap_or(0);
    let reasoning_toks = usage_source.and_then(extract_reasoning_tokens).unwrap_or(0);

    let total_in = if cached_toks > input_toks {
        input_toks + cached_toks
    } else {
        input_toks
    };
    let total_toks = total_in + output_toks;

    usage_obj.insert("input_tokens".to_string(), serde_json::json!(total_in));
    usage_obj.insert("output_tokens".to_string(), serde_json::json!(output_toks));
    usage_obj.insert("total_tokens".to_string(), serde_json::json!(total_toks));
    if cached_toks > 0 {
        usage_obj.insert("cached_tokens".to_string(), serde_json::json!(cached_toks));
        if total_in > 0 {
            let hit_rate = (cached_toks as f64 / total_in as f64 * 100.0)
                .min(100.0)
                .max(0.0);
            usage_obj.insert(
                "cache_hit_rate".to_string(),
                serde_json::json!(format!("{:.1}%", hit_rate)),
            );
        }
    }
    if reasoning_toks > 0 {
        usage_obj.insert(
            "reasoning_tokens".to_string(),
            serde_json::json!(reasoning_toks),
        );
    }

    Some(build_canonical_consolidated_response(
        thinking_content,
        thinking_signature,
        response_content,
        tool_calls,
        log.session_id.as_deref(),
        &log.id,
        timing_obj,
        Some(usage_obj),
    ))
}

pub async fn monitor_middleware(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let _logging_enabled = state.monitor.is_enabled();

    let method = request.method().to_string();
    let path = request.uri().path();
    let uri = crate::proxy::payload_audit::redact_uri(&request.uri().to_string());

    if uri.contains("event_logging")
        || uri.contains("/api/")
        || uri.starts_with("/internal/")
        || matches!(path, "/health" | "/healthz" | "/api/health")
    {
        return next.run(request).await;
    }

    let start = Instant::now();

    // Extract client IP from headers (X-Forwarded-For or X-Real-IP)
    // IMPORTANT: Extract from Request headers, not Response headers (since we want the client's IP)
    // Note: We need to do this BEFORE consuming the request body if possible, or extract it from the original request
    let client_ip = request
        .headers()
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or(s).trim().to_string())
        .or_else(|| {
            request
                .headers()
                .get("x-real-ip")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        });

    let user_agent = request
        .headers()
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let request_content_type = request
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let mut model = if uri.contains("/v1beta/models/") {
        uri.split("/v1beta/models/")
            .nth(1)
            .and_then(|s| s.split(':').next())
            .and_then(|s| s.split('?').next())
            .map(|s| s.to_string())
    } else if uri.contains("/v1/models/claude/") {
        uri.split("/v1/models/claude/")
            .nth(1)
            .and_then(|s| s.split('?').next())
            .map(|s| s.to_string())
    } else if uri.contains("/v1/models/") {
        uri.split("/v1/models/")
            .nth(1)
            .and_then(|s| s.split('?').next())
            .map(|s| s.to_string())
    } else if uri.contains("/v1/model/") {
        uri.split("/v1/model/")
            .nth(1)
            .and_then(|s| s.split('?').next())
            .map(|s| s.to_string())
    } else if uri.contains("/responses/models/") {
        uri.split("/responses/models/")
            .nth(1)
            .and_then(|s| s.split('?').next())
            .map(|s| s.to_string())
    } else {
        None
    };

    let request_headers_json =
        crate::proxy::payload_audit::headers_to_redacted_json(request.headers());

    // [FIX] 从请求 extensions 提取 UserTokenIdentity (由 Auth 中间件注入)
    // 必须在处理 request body 之前提取，因为 into_parts() 后需要保留这个值
    let user_token_identity = request.extensions().get::<UserTokenIdentity>().cloned();

    let (request, request_body_str) = if method == "POST" {
        match prepare_post_request_for_monitor(
            request,
            crate::proxy::server::resolve_max_body_size(),
            MAX_REQUEST_LOG_SIZE,
            &request_content_type,
            &uri,
            &mut model,
        )
        .await
        {
            Ok(ok) => ok,
            Err(err_response) => return err_response,
        }
    } else {
        (request, None)
    };

    let upstream_holder = UpstreamRequestBodyHolder::new();
    let mut request = request;
    request.extensions_mut().insert(upstream_holder.clone());

    let response = crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE
        .scope(upstream_holder.clone(), next.run(request))
        .await;
    let upstream_request_body = upstream_holder.take();
    let upstream_request_headers = upstream_holder.take_headers();
    let upstream_attempts = upstream_holder.take_attempts();
    let captured_account_email = upstream_holder.take_account_email();
    let captured_account_id = upstream_holder.take_account_id();
    let response_headers_json =
        crate::proxy::payload_audit::headers_to_redacted_json(response.headers());

    // user_token_identity 已在上面从请求 extensions 中提取

    let duration = start.elapsed().as_millis() as u64;
    let status = response.status().as_u16();

    // 过滤噪音请求，避免客户端探针刷屏淹没真实业务日志 (Issue #3498 + `/v1/models` 轮询刷屏 + 三方网关探活)
    // 胶囊开关关闭时（默认）：所有 GET 成功请求与 POST 探针成功请求不记录、不落库；失败请求与非探针业务请求始终记录。
    // 详见 `should_skip_request_log` 的行为边界说明。
    let capture_health_enabled =
        state.monitor.is_capture_health_logs() || should_log_health_checks();
    if should_skip_request_log(
        &method,
        response.status(),
        capture_health_enabled,
        request_body_str.as_deref(),
        upstream_request_body.as_deref(),
    ) {
        return response;
    }

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    // Extract account email from X-Account-Email header, falling back to upstream capture
    let header_account_email = response
        .headers()
        .get("X-Account-Email")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let account_email = resolve_logged_account_email(
        header_account_email,
        captured_account_email,
        captured_account_id.as_deref(),
        |aid| {
            crate::modules::account::load_account(aid)
                .ok()
                .map(|acc| acc.email)
        },
    );

    // Extract mapped model from X-Mapped-Model header if present
    let mapped_model = response
        .headers()
        .get("X-Mapped-Model")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    // Extract upstream model from X-Upstream-Model header if present
    let upstream_model = response
        .headers()
        .get("X-Upstream-Model")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    // Determine protocol from URL path
    let protocol = if uri.contains("/v1/messages") || uri.contains("/v1/models/claude") {
        Some("anthropic".to_string())
    } else if uri.contains("/v1beta/models") {
        Some("gemini".to_string())
    } else if uri.contains("/responses") {
        Some("responses".to_string())
    } else if uri.starts_with("/v1/") {
        Some("openai".to_string())
    } else {
        None
    };

    // Client IP has been extracted at the beginning of the function

    // Extract username from UserTokenIdentity if present
    let username = user_token_identity
        .as_ref()
        .map(|identity| identity.username.clone());
    let is_image_route = uri.contains("/v1/images/");

    // Extract session ID from response headers (e.g. X-Session-Id or X-Antigravity-Session-Id)
    let session_id = response
        .headers()
        .get("X-Session-Id")
        .or_else(|| response.headers().get("X-Antigravity-Session-Id"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    let monitor = state.monitor.clone();
    let mut log = ProxyRequestLog {
        id: uuid::Uuid::new_v4().to_string(),
        timestamp: chrono::Utc::now().timestamp_millis(),
        method,
        url: uri,
        status,
        duration,
        model,
        mapped_model,
        upstream_model,
        account_email,
        client_ip,
        error: None,
        request_body: request_body_str,
        upstream_request_body,
        response_body: None,
        request_headers: Some(request_headers_json),
        upstream_request_headers,
        response_headers: Some(response_headers_json),
        input_tokens: None,
        output_tokens: None,
        cached_tokens: None,
        reasoning_tokens: None,
        protocol,
        username,
        session_id,
    };

    if content_type.contains("text/event-stream") {
        let stream_ttft_capture = response
            .extensions()
            .get::<crate::proxy::pipeline::timing::StreamTtftCapture>()
            .cloned();
        let (parts, body) = response.into_parts();
        let mut stream = body.into_data_stream();
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        let start_instant = start;
        let mut attempts_for_stream = upstream_attempts.clone();

        tokio::spawn(async move {
            let stream_start = std::time::Instant::now();
            let mut all_stream_data = Vec::new();
            let mut total_stream_bytes: usize = 0;
            let mut stream_capture_truncated = false;
            let mut last_few_bytes = Vec::new();
            let mut first_chunk_elapsed_ms: Option<f64> = None;

            while let Some(chunk_res) = next_chunk_while_receiver_open(&mut stream, &tx).await {
                if let Ok(chunk) = chunk_res {
                    if first_chunk_elapsed_ms.is_none() && !chunk.is_empty() {
                        first_chunk_elapsed_ms =
                            Some(start_instant.elapsed().as_secs_f64() * 1000.0);
                    }
                    total_stream_bytes = total_stream_bytes.saturating_add(chunk.len());
                    if !stream_capture_truncated {
                        if all_stream_data.len().saturating_add(chunk.len())
                            <= MAX_STREAM_CAPTURE_BYTES
                        {
                            all_stream_data.extend_from_slice(&chunk);
                        } else {
                            stream_capture_truncated = true;
                        }
                    }

                    if chunk.len() > 8192 {
                        last_few_bytes = chunk.slice(chunk.len() - 8192..).to_vec();
                    } else {
                        last_few_bytes.extend_from_slice(&chunk);
                        if last_few_bytes.len() > 8192 {
                            last_few_bytes.drain(0..last_few_bytes.len() - 8192);
                        }
                    }
                    if tx.send(Ok::<_, axum::Error>(chunk)).await.is_err() {
                        break;
                    }
                } else if let Err(e) = chunk_res {
                    if tx.send(Err(axum::Error::new(e))).await.is_err() {
                        break;
                    }
                }
            }
            drop(stream);

            let stream_ms = stream_start.elapsed().as_micros() as f64 / 1000.0;
            let total_ms = start_instant.elapsed().as_micros() as f64 / 1000.0;
            log.duration = total_ms.round() as u64;

            let mut headers_map: serde_json::Map<String, Value> = log
                .response_headers
                .as_ref()
                .and_then(|h| serde_json::from_str(h).ok())
                .unwrap_or_default();

            // 解析真实纯净 TTFT (消除发头时 -1 哨兵值造成的负时间 Bug)
            let mut final_ttft_ms: Option<f64> = None;
            // 1. 优先使用生效端点探针捕获到的真实首包耗时
            if let Some(cap) = stream_ttft_capture.as_ref().and_then(|c| c.get()) {
                if cap > 0.0 {
                    final_ttft_ms = Some(cap);
                }
            }
            // 2. 其次使用 monitor 自身观测到的首个非空数据块耗时
            if final_ttft_ms.is_none() {
                if let Some(ms) = first_chunk_elapsed_ms {
                    if ms > 0.0 {
                        final_ttft_ms = Some(ms);
                    }
                }
            }
            // 3. 再次使用 headers_map 中有效的正数 TTFT
            if final_ttft_ms.is_none() {
                if let Some(ttft) = headers_map.get("x-timing-ttft-ms").and_then(|v| v.as_str()) {
                    if let Ok(n) = ttft.parse::<f64>() {
                        if n > 0.0 {
                            final_ttft_ms = Some(n);
                        }
                    }
                }
            }
            // 4. 再次兜底使用响应头到达耗时 (x-timing-headers-ms)
            if final_ttft_ms.is_none() {
                if let Some(hms) = headers_map
                    .get("x-timing-headers-ms")
                    .and_then(|v| v.as_str())
                {
                    if let Ok(n) = hms.parse::<f64>() {
                        if n > 0.0 {
                            final_ttft_ms = Some(n);
                        }
                    }
                }
            }
            // 5. 再次兜底使用生效端点尝试的 duration_s
            if final_ttft_ms.is_none() {
                if let Some(attempts) = &attempts_for_stream {
                    if let Some(eff) = attempts.iter().find(|a| a.is_effective) {
                        if eff.duration_s > 0.0 {
                            final_ttft_ms = Some(eff.duration_s * 1000.0);
                        }
                    }
                }
            }

            // 回填真实 TTFT 到响应头，彻底消除 -1.000
            if let Some(ttft_ms) = final_ttft_ms {
                headers_map.insert(
                    "x-timing-ttft-ms".to_string(),
                    serde_json::json!(format!("{:.3}", ttft_ms)),
                );
                if let Some(ref mut attempts) = attempts_for_stream {
                    if let Some(eff) = attempts.iter_mut().find(|a| a.is_effective) {
                        eff.duration_s = ttft_ms / 1000.0;
                    }
                }
            } else if headers_map
                .get("x-timing-ttft-ms")
                .and_then(|v| v.as_str())
                .map_or(false, |s| s.starts_with('-'))
            {
                headers_map.remove("x-timing-ttft-ms");
            }

            headers_map.insert(
                "x-timing-stream-ms".to_string(),
                serde_json::json!(format!("{:.3}", stream_ms)),
            );
            headers_map.insert(
                "x-timing-total-ms".to_string(),
                serde_json::json!(format!("{:.3}", total_ms)),
            );
            log.response_headers = serde_json::to_string(&Value::Object(headers_map.clone())).ok();

            // Parse and consolidate stream data into readable format
            if let Ok(full_response) = std::str::from_utf8(&all_stream_data) {
                let mut thinking_content = String::new();
                let mut response_content = String::new();
                let mut thinking_signature = String::new();
                let mut tool_calls: Vec<Value> = Vec::new();
                let mut cached_tokens: Option<u32> = None;
                let mut reasoning_tokens: Option<u32> = None;

                for line in full_response.lines() {
                    if !line.starts_with("data: ") {
                        continue;
                    }
                    let json_str = line.trim_start_matches("data: ").trim();
                    if json_str == "[DONE]" {
                        continue;
                    }

                    if let Ok(json) = serde_json::from_str::<Value>(json_str) {
                        // OpenAI format: choices[0].delta.content / reasoning_content / tool_calls
                        if let Some(choices) = json.get("choices").and_then(|c| c.as_array()) {
                            for choice in choices {
                                if let Some(delta) = choice.get("delta") {
                                    // Thinking/reasoning content
                                    if let Some(thinking) =
                                        delta.get("reasoning_content").and_then(|v| v.as_str())
                                    {
                                        thinking_content.push_str(thinking);
                                    }
                                    // Thinking signature in OpenAI delta
                                    if let Some(sig) = delta
                                        .get("signature")
                                        .or_else(|| delta.get("thought_signature"))
                                        .and_then(|v| v.as_str())
                                    {
                                        thinking_signature = sig.to_string();
                                    }
                                    // Main response content
                                    if let Some(content) =
                                        delta.get("content").and_then(|v| v.as_str())
                                    {
                                        response_content.push_str(content);
                                    }
                                    // Tool calls
                                    if let Some(delta_tool_calls) =
                                        delta.get("tool_calls").and_then(|t| t.as_array())
                                    {
                                        for tc in delta_tool_calls {
                                            if let Some(index) =
                                                tc.get("index").and_then(|i| i.as_u64())
                                            {
                                                let idx = index as usize;
                                                while tool_calls.len() <= idx {
                                                    tool_calls.push(serde_json::json!({
                                                        "id": "",
                                                        "type": "function",
                                                        "function": { "name": "", "arguments": "" }
                                                    }));
                                                }
                                                let current_tc = &mut tool_calls[idx];
                                                if let Some(id) =
                                                    tc.get("id").and_then(|v| v.as_str())
                                                {
                                                    current_tc["id"] =
                                                        Value::String(id.to_string());
                                                }
                                                if let Some(func) = tc.get("function") {
                                                    if let Some(name) =
                                                        func.get("name").and_then(|v| v.as_str())
                                                    {
                                                        current_tc["function"]["name"] =
                                                            Value::String(name.to_string());
                                                    }
                                                    if let Some(args) = func
                                                        .get("arguments")
                                                        .and_then(|v| v.as_str())
                                                    {
                                                        let old_args = current_tc["function"]
                                                            ["arguments"]
                                                            .as_str()
                                                            .unwrap_or("");
                                                        current_tc["function"]["arguments"] =
                                                            Value::String(format!(
                                                                "{}{}",
                                                                old_args, args
                                                            ));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Gemini format: candidates[0].content.parts
                        if let Some(candidates) = json.get("candidates").and_then(|c| c.as_array())
                        {
                            for cand in candidates {
                                if let Some(content) = cand.get("content") {
                                    if let Some(parts) =
                                        content.get("parts").and_then(|p| p.as_array())
                                    {
                                        for part in parts {
                                            if let Some(text) =
                                                part.get("text").and_then(|t| t.as_str())
                                            {
                                                if part
                                                    .get("thought")
                                                    .and_then(|t| t.as_bool())
                                                    .unwrap_or(false)
                                                {
                                                    thinking_content.push_str(text);
                                                } else {
                                                    response_content.push_str(text);
                                                }
                                            }
                                            let sig = part
                                                .get("thoughtSignature")
                                                .or_else(|| part.get("thought_signature"))
                                                .or_else(|| part.get("signature"))
                                                .or_else(|| {
                                                    part.get("functionCall")
                                                        .and_then(|fc| fc.get("thoughtSignature"))
                                                })
                                                .or_else(|| {
                                                    part.get("functionCall")
                                                        .and_then(|fc| fc.get("thought_signature"))
                                                })
                                                .and_then(|s| s.as_str());
                                            if let Some(s) = sig {
                                                thinking_signature = s.to_string();
                                            }
                                            if let Some(fc) = part.get("functionCall") {
                                                if let Some(name) =
                                                    fc.get("name").and_then(|n| n.as_str())
                                                {
                                                    let call_id = if let Some(id_str) = fc
                                                        .get("id")
                                                        .and_then(|i| i.as_str())
                                                        .filter(|s| !s.is_empty())
                                                    {
                                                        id_str.to_string()
                                                    } else {
                                                        crate::proxy::thinking_store::synthesize_tool_id(
                                                            name,
                                                            fc.get("args"),
                                                            "root",
                                                            tool_calls.len(),
                                                        )
                                                    };
                                                    let args = fc
                                                        .get("args")
                                                        .map(|a| a.to_string())
                                                        .unwrap_or_else(|| "{}".to_string());
                                                    tool_calls.push(serde_json::json!({
                                                        "id": call_id,
                                                        "type": "function",
                                                        "function": { "name": name, "arguments": args }
                                                    }));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Claude/Anthropic format: content_block_start, content_block_delta, etc.
                        let msg_type = json.get("type").and_then(|t| t.as_str());
                        match msg_type {
                            Some("content_block_start") => {
                                if let (Some(index), Some(block)) = (
                                    json.get("index").and_then(|i| i.as_u64()),
                                    json.get("content_block"),
                                ) {
                                    let idx = index as usize;
                                    if block.get("type").and_then(|t| t.as_str())
                                        == Some("tool_use")
                                    {
                                        let id =
                                            block.get("id").and_then(|v| v.as_str()).unwrap_or("");
                                        let name = block
                                            .get("name")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        while tool_calls.len() <= idx {
                                            tool_calls.push(Value::Null);
                                        }
                                        tool_calls[idx] = serde_json::json!({
                                            "id": id,
                                            "type": "function",
                                            "function": { "name": name, "arguments": "" }
                                        });
                                    }
                                    if let Some(thinking) =
                                        block.get("thinking").and_then(|v| v.as_str())
                                    {
                                        thinking_content.push_str(thinking);
                                    }
                                    if let Some(sig) = block
                                        .get("signature")
                                        .or_else(|| block.get("thought_signature"))
                                        .or_else(|| block.get("thoughtSignature"))
                                        .and_then(|v| v.as_str())
                                    {
                                        thinking_signature = sig.to_string();
                                    }
                                }
                            }
                            Some("content_block_delta") => {
                                if let (Some(index), Some(delta)) = (
                                    json.get("index").and_then(|i| i.as_u64()),
                                    json.get("delta"),
                                ) {
                                    let idx = index as usize;

                                    // Tool use input delta (Anthropic 官方协议为 partial_json 增量)
                                    let delta_json = delta
                                        .get("partial_json")
                                        .or_else(|| delta.get("input_json_delta"))
                                        .or_else(|| delta.get("text"))
                                        .and_then(|v| v.as_str());

                                    if let Some(delta_str) = delta_json {
                                        if idx < tool_calls.len() && !tool_calls[idx].is_null() {
                                            let old_args = tool_calls[idx]["function"]["arguments"]
                                                .as_str()
                                                .unwrap_or("");
                                            tool_calls[idx]["function"]["arguments"] =
                                                Value::String(format!("{}{}", old_args, delta_str));
                                        }
                                    }
                                    // Legacy/Native thinking block
                                    if let Some(thinking) =
                                        delta.get("thinking").and_then(|v| v.as_str())
                                    {
                                        thinking_content.push_str(thinking);
                                    }
                                    // Thinking signature in delta (Claude signature_delta or direct signature)
                                    if let Some(sig) = delta
                                        .get("signature")
                                        .or_else(|| delta.get("thought_signature"))
                                        .or_else(|| delta.get("thoughtSignature"))
                                        .and_then(|v| v.as_str())
                                    {
                                        thinking_signature = sig.to_string();
                                    }
                                    // Text content
                                    if let Some(text) = delta.get("text").and_then(|v| v.as_str()) {
                                        response_content.push_str(text);
                                    }
                                }
                            }
                            Some("message_delta") => {
                                if let Some(delta) = json.get("delta") {
                                    if let Some(usage) = delta.get("usage") {
                                        if let Some(output_tokens) =
                                            usage.get("output_tokens").and_then(|v| v.as_u64())
                                        {
                                            log.output_tokens = Some(output_tokens as u32);
                                        }
                                    }
                                }
                            }
                            Some("response.output_text.delta") => {
                                if let Some(text) = json.get("delta").and_then(|v| v.as_str()) {
                                    response_content.push_str(text);
                                }
                            }
                            Some("response.reasoning_summary_text.delta") => {
                                if let Some(text) = json.get("delta").and_then(|v| v.as_str()) {
                                    thinking_content.push_str(text);
                                }
                            }
                            Some("response.output_item.added") => {
                                if let Some(item) = json.get("item") {
                                    if matches!(
                                        item.get("type").and_then(Value::as_str),
                                        Some("function_call" | "custom_tool_call")
                                    ) {
                                        let name =
                                            item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                                        let id = item
                                            .get("call_id")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        tool_calls.push(serde_json::json!({
                                            "id": id,
                                            "type": "function",
                                            "function": { "name": name, "arguments": "" }
                                        }));
                                    }
                                }
                            }
                            Some("response.custom_tool_call_input.delta") => {
                                if let (Some(call_id), Some(delta)) = (
                                    json.get("call_id").and_then(Value::as_str),
                                    json.get("delta").and_then(Value::as_str),
                                ) {
                                    if let Some(call) = tool_calls.iter_mut().find(|call| {
                                        call.get("id").and_then(Value::as_str) == Some(call_id)
                                    }) {
                                        let old_args =
                                            call["function"]["arguments"].as_str().unwrap_or("");
                                        call["function"]["arguments"] =
                                            Value::String(format!("{}{}", old_args, delta));
                                    }
                                }
                            }
                            Some("response.function_call_arguments.delta") => {
                                if let Some(delta) = json.get("delta").and_then(|v| v.as_str()) {
                                    if let Some(last_tc) = tool_calls.last_mut() {
                                        let old_args =
                                            last_tc["function"]["arguments"].as_str().unwrap_or("");
                                        last_tc["function"]["arguments"] =
                                            Value::String(format!("{}{}", old_args, delta));
                                    }
                                }
                            }
                            _ => {}
                        }

                        // Legacy Claude delta (for older implementations or simplified streams)
                        if msg_type.is_none() {
                            if let Some(delta) = json.get("delta") {
                                // Thinking block
                                if let Some(thinking) =
                                    delta.get("thinking").and_then(|v| v.as_str())
                                {
                                    thinking_content.push_str(thinking);
                                }
                                // Thinking signature
                                if let Some(sig) = delta.get("signature").and_then(|v| v.as_str()) {
                                    thinking_signature = sig.to_string();
                                }
                                // Text content
                                if let Some(text) = delta.get("text").and_then(|v| v.as_str()) {
                                    response_content.push_str(text);
                                }
                            }
                        }

                        // Token usage extraction
                        if let Some(usage) = json
                            .get("usage")
                            .or(json.get("usageMetadata"))
                            .or(json.get("response").and_then(|r| r.get("usage")))
                            .or(json.get("response").and_then(|r| r.get("usageMetadata")))
                        {
                            log.input_tokens = extract_input_tokens(usage);
                            log.output_tokens = extract_output_tokens(usage);
                            cached_tokens = cached_tokens.or_else(|| extract_cached_tokens(usage));
                            log.cached_tokens = log.cached_tokens.or(cached_tokens);
                            reasoning_tokens =
                                reasoning_tokens.or_else(|| extract_reasoning_tokens(usage));
                            log.reasoning_tokens = log.reasoning_tokens.or(reasoning_tokens);

                            if log.input_tokens.is_none() && log.output_tokens.is_none() {
                                log.output_tokens = usage
                                    .get("total_tokens")
                                    .or(usage.get("totalTokenCount"))
                                    .and_then(|v| v.as_u64())
                                    .map(|v| v as u32);
                            }
                        }
                    }
                }

                // [Timing Diagnostics] 注入耗时诊断元数据 (秒)
                let mut timing_obj = serde_json::Map::new();
                if let Some(clean) = headers_map
                    .get("x-timing-clean-ms")
                    .and_then(|v| v.as_str())
                {
                    if let Ok(n) = clean.parse::<f64>() {
                        timing_obj.insert("clean_s".to_string(), serde_json::json!(n / 1000.0));
                    }
                }
                if let Some(norm) = headers_map.get("x-timing-norm-ms").and_then(|v| v.as_str()) {
                    if let Ok(n) = norm.parse::<f64>() {
                        timing_obj.insert("norm_s".to_string(), serde_json::json!(n / 1000.0));
                    }
                }
                if let Some(th) = headers_map
                    .get("x-timing-thinking-ms")
                    .and_then(|v| v.as_str())
                {
                    if let Ok(n) = th.parse::<f64>() {
                        timing_obj.insert("thinking_s".to_string(), serde_json::json!(n / 1000.0));
                    }
                }
                let mut ttft_val = 0.0;
                if let Some(ttft_ms) = final_ttft_ms {
                    ttft_val = ttft_ms / 1000.0;
                    timing_obj.insert("ttft_s".to_string(), serde_json::json!(ttft_val));
                } else if let Some(ttft) =
                    headers_map.get("x-timing-ttft-ms").and_then(|v| v.as_str())
                {
                    if let Ok(n) = ttft.parse::<f64>() {
                        if n > 0.0 {
                            ttft_val = n / 1000.0;
                            timing_obj.insert("ttft_s".to_string(), serde_json::json!(ttft_val));
                        }
                    }
                }
                if let Some(oh) = headers_map
                    .get("x-timing-ttft-overhead-ms")
                    .and_then(|v| v.as_str())
                {
                    if let Ok(n) = oh.parse::<f64>() {
                        let overhead_s = n / 1000.0;
                        if overhead_s > 0.0 {
                            timing_obj.insert(
                                "ttft_overhead_s".to_string(),
                                serde_json::json!(overhead_s),
                            );
                            if ttft_val > 0.0 {
                                timing_obj.insert(
                                    "ttft_total_wait_s".to_string(),
                                    serde_json::json!(ttft_val + overhead_s),
                                );
                            }
                        }
                    }
                }

                if let Some(attempts) = attempts_for_stream {
                    if !attempts.is_empty() {
                        timing_obj.insert(
                            "ttft_attempts".to_string(),
                            serde_json::to_value(&attempts).unwrap_or(serde_json::Value::Null),
                        );
                    }
                }
                timing_obj.insert(
                    "stream_s".to_string(),
                    serde_json::json!(stream_ms / 1000.0),
                );
                timing_obj.insert("total_s".to_string(), serde_json::json!(total_ms / 1000.0));

                // 优先从 tail 兜底提取 token（若当前尚无 token 数据）
                if log.input_tokens.is_none() && log.output_tokens.is_none() {
                    if let Ok(full_tail) = std::str::from_utf8(&last_few_bytes) {
                        for line in full_tail.lines().rev() {
                            if line.starts_with("data: ")
                                && (line.contains("\"usage\"")
                                    || line.contains("\"usageMetadata\""))
                            {
                                let json_str = line.trim_start_matches("data: ").trim();
                                if let Ok(json) = serde_json::from_str::<Value>(json_str) {
                                    if let Some(usage) = json
                                        .get("usage")
                                        .or(json.get("usageMetadata"))
                                        .or(json.get("response").and_then(|r| r.get("usage")))
                                        .or(json
                                            .get("response")
                                            .and_then(|r| r.get("usageMetadata")))
                                    {
                                        log.input_tokens = extract_input_tokens(usage);
                                        log.output_tokens = extract_output_tokens(usage);
                                        cached_tokens =
                                            cached_tokens.or_else(|| extract_cached_tokens(usage));
                                        log.cached_tokens = log.cached_tokens.or(cached_tokens);
                                        reasoning_tokens = reasoning_tokens
                                            .or_else(|| extract_reasoning_tokens(usage));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }

                let has_actual_content = !response_content.is_empty()
                    || !tool_calls.is_empty()
                    || !thinking_content.is_empty();

                let mut usage_obj = serde_json::Map::new();
                if has_actual_content || log.input_tokens.is_some() || log.output_tokens.is_some() {
                    let input_toks = log.input_tokens.unwrap_or(0);
                    let output_toks = log.output_tokens.unwrap_or(0);
                    let cached_toks = cached_tokens.or(log.cached_tokens).unwrap_or(0);
                    let reasoning_toks = reasoning_tokens.unwrap_or(0);

                    let total_in = if cached_toks > input_toks {
                        input_toks + cached_toks
                    } else {
                        input_toks
                    };
                    let total_toks = total_in + output_toks;

                    usage_obj.insert("input_tokens".to_string(), serde_json::json!(total_in));
                    usage_obj.insert("output_tokens".to_string(), serde_json::json!(output_toks));
                    usage_obj.insert("total_tokens".to_string(), serde_json::json!(total_toks));
                    if cached_toks > 0 {
                        usage_obj
                            .insert("cached_tokens".to_string(), serde_json::json!(cached_toks));
                        if total_in > 0 {
                            let hit_rate = (cached_toks as f64 / total_in as f64 * 100.0)
                                .min(100.0)
                                .max(0.0);
                            usage_obj.insert(
                                "cache_hit_rate".to_string(),
                                serde_json::json!(format!("{:.1}%", hit_rate)),
                            );
                        }
                    }
                    if reasoning_toks > 0 {
                        usage_obj.insert(
                            "reasoning_tokens".to_string(),
                            serde_json::json!(reasoning_toks),
                        );
                    }
                }

                // 🌟 构建统一的满血简要版响应报文 (包含网关权威签名回填与确定性 Tool ID)
                let consolidated = build_canonical_consolidated_response(
                    thinking_content,
                    thinking_signature,
                    response_content,
                    tool_calls,
                    log.session_id.as_deref(),
                    &log.id,
                    timing_obj,
                    if usage_obj.is_empty() {
                        None
                    } else {
                        Some(usage_obj)
                    },
                );

                if consolidated
                    .as_object()
                    .map(|m| m.is_empty())
                    .unwrap_or(true)
                {
                    // Fallback: store raw SSE data if parsing failed
                    log.response_body = Some(full_response.to_string());
                } else {
                    log.response_body = Some(
                        serde_json::to_string_pretty(&consolidated)
                            .unwrap_or_else(|_| full_response.to_string()),
                    );
                }
            } else {
                log.response_body = Some(format!(
                    "[Binary Stream Data: {} bytes]",
                    total_stream_bytes
                ));
            }
            // Release captured SSE buffer immediately before downstream async logging (Issue #4054)
            drop(all_stream_data);

            // Fallback token extraction from tail if not already extracted (also covers truncated streams)
            if (log.input_tokens.is_none() && log.output_tokens.is_none())
                || (stream_capture_truncated && log.output_tokens.is_none())
            {
                if let Ok(full_tail) = std::str::from_utf8(&last_few_bytes) {
                    for line in full_tail.lines().rev() {
                        if line.starts_with("data: ")
                            && (line.contains("\"usage\"") || line.contains("\"usageMetadata\""))
                        {
                            let json_str = line.trim_start_matches("data: ").trim();
                            if let Ok(json) = serde_json::from_str::<Value>(json_str) {
                                if let Some(usage) = json
                                    .get("usage")
                                    .or(json.get("usageMetadata"))
                                    .or(json.get("response").and_then(|r| r.get("usage")))
                                    .or(json.get("response").and_then(|r| r.get("usageMetadata")))
                                {
                                    log.input_tokens = extract_input_tokens(usage);
                                    log.output_tokens = extract_output_tokens(usage);
                                    log.cached_tokens =
                                        log.cached_tokens.or_else(|| extract_cached_tokens(usage));
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            if log.status >= 400 {
                log.error = Some("Stream Error or Failed".to_string());
            }

            // Fallback input token estimation prefers the transit (upstream) body
            if log.input_tokens.is_none() {
                let estimated = log
                    .upstream_request_body
                    .as_ref()
                    .or(log.request_body.as_ref())
                    .map(|body| {
                        crate::proxy::mappers::context_manager::estimate_raw_tokens_from_payload(
                            body,
                        )
                    })
                    .unwrap_or(0);
                if estimated > 0 {
                    log.input_tokens = Some(estimated);
                }
            }

            // [Cache-Opt:Settling Delay] 记录巨型冷请求完成（构建了未命中的大体积新 KV Cache）
            if let Some(sid) = log.session_id.as_deref().filter(|s| !s.is_empty()) {
                let in_toks = log.input_tokens.unwrap_or(0);
                let cached_toks = log.cached_tokens.unwrap_or(0);
                if in_toks >= 16_000 && cached_toks == 0 && log.status == 200 {
                    crate::proxy::cache_manager::global_cache_manager()
                        .record_heavy_miss_completion(sid, in_toks);
                }
            }

            // Record User Token Usage
            record_user_token_usage(&user_token_identity, &log, user_agent.clone());

            monitor.log_request(log).await;
        });

        Response::from_parts(
            parts,
            Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)),
        )
    } else if content_type.contains("application/json") || content_type.contains("text/") {
        let total_ms = start.elapsed().as_micros() as f64 / 1000.0;
        log.duration = total_ms.round() as u64;

        let mut headers_map: serde_json::Map<String, Value> = log
            .response_headers
            .as_ref()
            .and_then(|h| serde_json::from_str(h).ok())
            .unwrap_or_default();

        headers_map.insert(
            "x-timing-total-ms".to_string(),
            serde_json::json!(format!("{:.3}", total_ms)),
        );
        headers_map.insert(
            "x-timing-ttft-ms".to_string(),
            serde_json::json!(format!("{:.3}", total_ms)),
        );
        log.response_headers = serde_json::to_string(&Value::Object(headers_map.clone())).ok();

        let (parts, body) = response.into_parts();
        match axum::body::to_bytes(body, MAX_RESPONSE_LOG_SIZE).await {
            Ok(bytes) => {
                if let Ok(s) = std::str::from_utf8(&bytes) {
                    if let Ok(json) = serde_json::from_str::<Value>(&s) {
                        // 支持 OpenAI "usage" 或 Gemini "usageMetadata"
                        if let Some(usage) = json
                            .get("usage")
                            .or(json.get("usageMetadata"))
                            .or(json.get("response").and_then(|r| r.get("usage")))
                            .or(json.get("response").and_then(|r| r.get("usageMetadata")))
                        {
                            log.input_tokens = extract_input_tokens(usage);
                            log.output_tokens = extract_output_tokens(usage);
                            log.cached_tokens =
                                log.cached_tokens.or_else(|| extract_cached_tokens(usage));
                            log.reasoning_tokens = log
                                .reasoning_tokens
                                .or_else(|| extract_reasoning_tokens(usage));

                            if log.input_tokens.is_none() && log.output_tokens.is_none() {
                                log.output_tokens = usage
                                    .get("total_tokens")
                                    .or(usage.get("totalTokenCount"))
                                    .and_then(|v| v.as_u64())
                                    .map(|v| v as u32);
                            }
                        }
                    }
                    if is_image_route {
                        log.response_body = serde_json::from_str::<Value>(&s)
                            .ok()
                            .and_then(|json| summarize_image_json_response(&json))
                            .or_else(|| Some(s.to_string()));
                    } else if let Ok(json) = serde_json::from_str::<Value>(&s) {
                        // 🌟 非流式响应入库统一转换为满血简要版 (包含网关权威签名回填与防雪崩确定性 Tool ID)
                        if let Some(canonical) = consolidate_non_streaming_response(
                            &json,
                            &log,
                            &headers_map,
                            upstream_attempts.clone(),
                        ) {
                            log.response_body = serde_json::to_string_pretty(&canonical)
                                .ok()
                                .or_else(|| Some(s.to_string()));
                        } else {
                            log.response_body = serde_json::to_string_pretty(&json)
                                .ok()
                                .or_else(|| Some(s.to_string()));
                        }
                    } else {
                        log.response_body = Some(s.to_string());
                    }
                } else {
                    log.response_body = Some("[Binary Response Data]".to_string());
                }

                if log.status >= 400 {
                    log.error = log.response_body.clone();
                }

                // Fallback input token estimation prefers the transit (upstream) body
                if log.input_tokens.is_none() {
                    let estimated = log
                        .upstream_request_body
                        .as_ref()
                        .or(log.request_body.as_ref())
                        .map(|body| {
                            crate::proxy::mappers::context_manager::estimate_raw_tokens_from_payload(body)
                        })
                        .unwrap_or(0);
                    if estimated > 0 {
                        log.input_tokens = Some(estimated);
                    }
                }

                // Record User Token Usage
                record_user_token_usage(&user_token_identity, &log, user_agent.clone());

                // [Cache-Opt:Settling Delay] 记录巨型冷请求完成（构建了未命中的大体积新 KV Cache）
                if let Some(sid) = log.session_id.as_deref().filter(|s| !s.is_empty()) {
                    let in_toks = log.input_tokens.unwrap_or(0);
                    let cached_toks = log.cached_tokens.unwrap_or(0);
                    if in_toks >= 16_000 && cached_toks == 0 && log.status == 200 {
                        crate::proxy::cache_manager::global_cache_manager()
                            .record_heavy_miss_completion(sid, in_toks);
                    }
                }

                monitor.log_request(log).await;
                Response::from_parts(parts, Body::from(bytes))
            }
            Err(_) => {
                log.response_body = Some("[Response too large (>100MB)]".to_string());

                // Record User Token Usage (even if too large)
                record_user_token_usage(&user_token_identity, &log, user_agent.clone());

                monitor.log_request(log).await;
                Response::from_parts(parts, Body::empty())
            }
        }
    } else {
        log.response_body = Some(format!("[{}]", content_type));

        // Record User Token Usage
        record_user_token_usage(&user_token_identity, &log, user_agent);

        monitor.log_request(log).await;
        response
    }
}

fn resolve_logged_account_email(
    header_email: Option<String>,
    captured_email: Option<String>,
    captured_account_id: Option<&str>,
    resolve_by_id: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    header_email
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            captured_email
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            captured_account_id
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(resolve_by_id)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

#[cfg(test)]
mod tests {
    use super::next_chunk_while_receiver_open;
    use futures::stream;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use std::task::Poll;

    #[tokio::test]
    async fn responses_custom_tool_call_is_recorded_in_stream_log() {
        use axum::{
            body::{to_bytes, Body},
            http::Request,
            middleware,
            routing::post,
            Router,
        };
        use tower::ServiceExt;
        let guard = crate::modules::config::TestDataDirGuard::new("monitor_custom_tool");
        let state =
            crate::proxy::server::admin_parity_tests::build_test_app_state(guard.dir.clone());
        state.monitor.set_enabled(true);
        let monitor = state.monitor.clone();
        let app = Router::new().route("/v1/responses", post(|| async {
            ([ ("content-type", "text/event-stream") ], concat!(
                "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"call_id\":\"call-0\",\"name\":\"lookup\"}}\n\n",
                "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"delta\":\"{}\"}\n\n",
                "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"custom_tool_call\",\"id\":\"item-1\",\"call_id\":\"call-1\",\"name\":\"exec\",\"input\":\"\"}}\n\n",
                "data: {\"type\":\"response.custom_tool_call_input.delta\",\"output_index\":1,\"item_id\":\"item-1\",\"call_id\":\"call-1\",\"delta\":\"ls -la\"}\n\n"
            ))
        })).layer(middleware::from_fn_with_state(state, super::monitor_middleware));
        let response = app
            .oneshot(Request::post("/v1/responses").body(Body::empty()).unwrap())
            .await
            .unwrap();
        to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(summary) = monitor.logs.read().await.front() {
                    if let Ok(log) = crate::modules::proxy_db::get_log_detail(&summary.id) {
                        if let Some(body) = log.response_body {
                            break body;
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("response log was not persisted");
        let logged: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(logged["tool_calls"][0]["id"], "call-0");
        assert_eq!(logged["tool_calls"][0]["function"]["arguments"], "{}");
        assert_eq!(logged["tool_calls"][1]["id"], "call-1");
        assert_eq!(logged["tool_calls"][1]["function"]["name"], "exec");
        assert_eq!(logged["tool_calls"][1]["function"]["arguments"], "ls -la");
    }

    #[tokio::test]
    async fn claude_generated_tool_events_are_persisted_by_monitor() {
        use crate::proxy::mappers::claude::models::{FunctionCall, GeminiPart};
        use crate::proxy::mappers::claude::streaming::{BlockType, PartProcessor, StreamingState};
        use axum::{
            body::{to_bytes, Body},
            http::Request,
            middleware,
            routing::post,
            Router,
        };
        use tower::ServiceExt;

        let guard = crate::modules::config::TestDataDirGuard::new("monitor_claude_tool");
        let state =
            crate::proxy::server::admin_parity_tests::build_test_app_state(guard.dir.clone());
        state.monitor.set_enabled(true);
        let monitor = state.monitor.clone();
        let mut stream_state = StreamingState::new();
        let part = GeminiPart {
            text: None,
            thought: None,
            thought_signature: None,
            inline_data: None,
            function_response: None,
            function_call: Some(FunctionCall {
                name: "WebFetch".into(),
                id: Some("tool_123".into()),
                args: Some(serde_json::json!({"url":"https://example.test"})),
            }),
        };
        let mut chunks = stream_state.start_block(
            BlockType::Thinking,
            serde_json::json!({"type":"thinking", "thinking":""}),
        );
        chunks.push(stream_state.emit_delta(
            "thinking_delta",
            serde_json::json!({"thinking":"Need to fetch"}),
        ));
        chunks.extend(stream_state.end_block());
        chunks.extend(PartProcessor::new(&mut stream_state).process(&part));
        let events = chunks
            .iter()
            .map(|chunk| String::from_utf8_lossy(chunk))
            .collect::<String>();
        assert!(events.contains("input_json_delta"));
        let app = Router::new()
            .route(
                "/v1/messages",
                post(move || async move { ([("content-type", "text/event-stream")], events) }),
            )
            .layer(middleware::from_fn_with_state(
                state,
                super::monitor_middleware,
            ));
        let response = app
            .oneshot(Request::post("/v1/messages").body(Body::empty()).unwrap())
            .await
            .unwrap();
        to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(summary) = monitor.logs.read().await.front() {
                    if let Ok(log) = crate::modules::proxy_db::get_log_detail(&summary.id) {
                        if let Some(body) = log.response_body {
                            break body;
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("response log was not persisted");
        let logged: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(logged["thinking"], "Need to fetch");
        assert_eq!(logged["tool_calls"][0]["id"], "tool_123");
        assert_eq!(logged["tool_calls"][0]["function"]["name"], "WebFetch");
        let args: serde_json::Value = serde_json::from_str(
            logged["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(args, serde_json::json!({"url":"https://example.test"}));
    }

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn receiver_close_stops_waiting_and_drops_source_stream() {
        let dropped = Arc::new(AtomicBool::new(false));
        let drop_flag = DropFlag(dropped.clone());
        let (polled_tx, polled_rx) = tokio::sync::oneshot::channel();
        let (tx, rx) = tokio::sync::mpsc::channel::<()>(1);

        let task = tokio::spawn(async move {
            let mut polled_tx = Some(polled_tx);
            let mut source = stream::poll_fn(move |_| {
                let _ = &drop_flag;
                if let Some(polled_tx) = polled_tx.take() {
                    let _ = polled_tx.send(());
                }
                Poll::<Option<()>>::Pending
            });

            assert!(next_chunk_while_receiver_open(&mut source, &tx)
                .await
                .is_none());
        });

        polled_rx.await.expect("source stream was not polled");
        drop(rx);
        tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .expect("forwarder did not stop after receiver closed")
            .expect("forwarder task panicked");
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn test_extract_tokens_anthropic() {
        use serde_json::json;
        let usage = json!({
            "input_tokens": 1200,
            "cache_read_input_tokens": 8800,
            "cache_creation_input_tokens": 0,
            "output_tokens": 150
        });
        assert_eq!(super::extract_input_tokens(&usage), Some(10000));
        assert_eq!(super::extract_cached_tokens(&usage), Some(8800));
        assert_eq!(super::extract_output_tokens(&usage), Some(150));
    }

    #[test]
    fn test_extract_tokens_openai_chat() {
        use serde_json::json;
        let usage = json!({
            "prompt_tokens": 10000,
            "completion_tokens": 150,
            "total_tokens": 10150,
            "prompt_tokens_details": {
                "cached_tokens": 8800
            }
        });
        assert_eq!(super::extract_input_tokens(&usage), Some(10000));
        assert_eq!(super::extract_cached_tokens(&usage), Some(8800));
        assert_eq!(super::extract_output_tokens(&usage), Some(150));
    }

    #[test]
    fn test_extract_tokens_openai_responses() {
        use serde_json::json;
        let usage = json!({
            "input_tokens": 10000,
            "output_tokens": 150,
            "total_tokens": 10150,
            "input_tokens_details": {
                "cached_tokens": 8800
            }
        });
        assert_eq!(super::extract_input_tokens(&usage), Some(10000));
        assert_eq!(super::extract_cached_tokens(&usage), Some(8800));
        assert_eq!(super::extract_output_tokens(&usage), Some(150));
    }

    #[test]
    fn test_extract_tokens_gemini_raw() {
        use serde_json::json;
        let usage = json!({
            "promptTokenCount": 10000,
            "candidatesTokenCount": 150,
            "totalTokenCount": 10150,
            "cachedContentTokenCount": 8800
        });
        assert_eq!(super::extract_input_tokens(&usage), Some(10000));
        assert_eq!(super::extract_cached_tokens(&usage), Some(8800));
        assert_eq!(super::extract_output_tokens(&usage), Some(150));
    }

    #[test]
    fn test_should_skip_request_log_only_suppresses_successful_get() {
        use axum::http::StatusCode;

        // 胶囊开关关闭（默认）：GET 成功请求一律不记录 —— 含 /v1/models 轮询（本次修复的核心场景）
        // 与 /health 探针，且与路径无关（GET 成功即噪音）
        for path in [
            "/v1/models",
            "/v1/models?limit=100",
            "/v1beta/models",
            "/v1/models/claude",
            "/health",
            "/healthz?t=123",
            "/api/health/",
            "/stats/overview",
        ] {
            for status in [200, 204, 201] {
                assert!(
                    super::should_skip_request_log(
                        "GET",
                        StatusCode::from_u16(status).unwrap(),
                        false,
                        None,
                        None,
                    ),
                    "GET {status} {path} 应被抑制"
                );
            }
        }

        // 大写的 GET 同样识别
        assert!(super::should_skip_request_log(
            "get",
            StatusCode::OK,
            false,
            None,
            None
        ));

        // 失败请求始终记录（供排障）—— 无论路径与方法
        for status in [400, 401, 403, 404, 429, 500, 502, 503, 504] {
            assert!(
                !super::should_skip_request_log(
                    "GET",
                    StatusCode::from_u16(status).unwrap(),
                    false,
                    None,
                    None,
                ),
                "GET {status} 必须记录"
            );
        }

        // 非探针的普通 POST 业务请求始终记录
        for method in ["POST", "PUT", "PATCH", "DELETE", "post"] {
            assert!(
                !super::should_skip_request_log(method, StatusCode::OK, false, None, None,),
                "{method} 200 必须记录"
            );
        }

        // 开关开启（或 ABV_LOG_HEALTH_CHECKS=true）→ 全部记录并落库
        for (method, status) in [("GET", 200), ("GET", 503), ("POST", 200)] {
            assert!(
                !super::should_skip_request_log(
                    method,
                    StatusCode::from_u16(status).unwrap(),
                    true,
                    None,
                    None,
                ),
                "开关开启时 {method} {status} 必须记录"
            );
        }
    }

    #[test]
    fn test_should_skip_request_log_third_party_gateway_probes() {
        use axum::http::StatusCode;

        // 1. 用户真实 NewAPI / OneAPI 典型探针报文 (原始 OpenAI / Claude 格式)
        let raw_probe_openai = r#"{
            "model": "gemini-3.8-flash-high",
            "messages": [
                {
                    "role": "user",
                    "content": "hi"
                }
            ],
            "tools": [],
            "max_tokens": 16
        }"#;

        // 2. 转换后的上游 Gemini 统一中转报文
        let upstream_probe_gemini = r#"{
            "requestId": "agent/76533e612681bbc3/1792560854720/687cf1c1/1",
            "sessionId": "4698154524659342629",
            "model": "gemini-3.8-flash-high",
            "generationConfig": {
                "maxOutputTokens": 65536,
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": -1
                }
            },
            "contents": [
                {
                    "role": "user",
                    "parts": [
                        {
                            "text": "hi"
                        }
                    ]
                }
            ],
            "safetySettings": []
        }"#;

        // 默认关闭开关 (capture_enabled = false) 时，成功探针请求必须被跳过过滤
        assert!(
            super::should_skip_request_log(
                "POST",
                StatusCode::OK,
                false,
                Some(raw_probe_openai),
                Some(upstream_probe_gemini),
            ),
            "成功的 POST 探针请求在开关关闭时必须被抑制"
        );

        // 即使仅有上游报文，也能协议无关精准识别并跳过
        assert!(
            super::should_skip_request_log(
                "POST",
                StatusCode::OK,
                false,
                None,
                Some(upstream_probe_gemini),
            ),
            "仅基于上游 Gemini 探针报文在开关关闭时必须被抑制"
        );

        // 即使仅有客户端原始报文，也能兜底识别并跳过
        assert!(
            super::should_skip_request_log(
                "POST",
                StatusCode::OK,
                false,
                Some(raw_probe_openai),
                None,
            ),
            "仅基于客户端原始报文在开关关闭时必须被抑制"
        );

        // 各种常见探针测试词汇变体均应被识别
        for probe_word in [
            "hello",
            "ping",
            "test",
            "你好",
            "您好",
            "在吗",
            "1+1=?",
            "1+1",
            "1 + 1 = 2",
            "check",
            "health",
        ] {
            let raw_var = format!(
                r#"{{"model": "test", "messages": [{{"role": "user", "content": "{}"}}]}}"#,
                probe_word
            );
            assert!(
                super::should_skip_request_log("POST", StatusCode::OK, false, Some(&raw_var), None,),
                "探针词 '{probe_word}' 应该被识别并抑制"
            );
        }

        // 🌟 核心要求：“报错还是要显示”
        // 即使是探针请求，只要状态码非 2xx（例如 400, 401, 403, 429, 500, 502, 503 等），绝不可跳过！
        for err_status in [400, 401, 403, 404, 429, 500, 502, 503, 504] {
            assert!(
                !super::should_skip_request_log(
                    "POST",
                    StatusCode::from_u16(err_status).unwrap(),
                    false,
                    Some(raw_probe_openai),
                    Some(upstream_probe_gemini),
                ),
                "状态码 {err_status} 失败的探针请求必须记录并展示报错"
            );
        }

        // 🌟 核心要求：当开启“捕获健康检查”时，成功的探针请求也必须全部记录并落库
        assert!(
            !super::should_skip_request_log(
                "POST",
                StatusCode::OK,
                true,
                Some(raw_probe_openai),
                Some(upstream_probe_gemini),
            ),
            "开启捕获健康检查时必须记录成功的探针"
        );

        // 🌟 防误杀：非探针的正常业务请求绝对不能被过滤
        // 1. 多轮对话
        let multi_turn_req = r#"{
            "model": "gemini-3.8-flash",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "hello"},
                {"role": "user", "content": "how are you"}
            ]
        }"#;
        assert!(
            !super::should_skip_request_log(
                "POST",
                StatusCode::OK,
                false,
                Some(multi_turn_req),
                None
            ),
            "多轮对话绝不可被误杀"
        );

        // 2. 带系统提示词 (system prompt)
        let with_system_req = r#"{
            "model": "gemini-3.8-flash",
            "system": "You are a helpful coding assistant.",
            "messages": [{"role": "user", "content": "hi"}]
        }"#;
        assert!(
            !super::should_skip_request_log(
                "POST",
                StatusCode::OK,
                false,
                Some(with_system_req),
                None
            ),
            "带系统提示词的请求绝不可被误杀"
        );

        // 3. 带工具 (tools)
        let with_tools_req = r#"{
            "model": "gemini-3.8-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "calculator"}}]
        }"#;
        assert!(
            !super::should_skip_request_log(
                "POST",
                StatusCode::OK,
                false,
                Some(with_tools_req),
                None
            ),
            "带工具调用的请求绝不可被误杀"
        );

        // 4. 真实用户问题（即使很简短但非探针词）
        let real_question_req = r#"{
            "model": "gemini-3.8-flash",
            "messages": [{"role": "user", "content": "hi how are you today"}]
        }"#;
        assert!(
            !super::should_skip_request_log(
                "POST",
                StatusCode::OK,
                false,
                Some(real_question_req),
                None
            ),
            "真实用户问答绝不可被误杀"
        );
    }

    #[tokio::test]
    async fn test_prepare_post_request_skips_log_capture_and_preserves_body_when_between_log_and_max_limit(
    ) {
        let payload = br#"{"model":"gemini-3-flash","contents":[{"role":"user","parts":[{"text":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}]}"#;
        let payload_len = payload.len();
        let req = axum::extract::Request::builder()
            .method("POST")
            .header(axum::http::header::CONTENT_LENGTH, payload_len.to_string())
            .body(axum::body::Body::from(payload.to_vec()))
            .unwrap();

        let mut model = None;
        let (passed_req, log_note) = super::prepare_post_request_for_monitor(
            req,
            payload_len + 64,
            32,
            "application/json",
            "/v1beta/models/gemini-3-flash:streamGenerateContent",
            &mut model,
        )
        .await
        .expect("body within max_body_size must pass through");

        assert!(
            log_note
                .as_deref()
                .unwrap_or_default()
                .contains("log capture skipped"),
            "oversized-for-log body should skip string capture"
        );
        let forwarded_bytes = axum::body::to_bytes(passed_req.into_body(), payload_len + 64)
            .await
            .unwrap();
        assert_eq!(forwarded_bytes.as_ref(), payload);
    }

    #[tokio::test]
    async fn test_prepare_post_request_returns_413_when_exceeding_max_body_size() {
        // 1. Declared Content-Length > max_body_size -> immediate 413 JSON response
        let req_with_len = axum::extract::Request::builder()
            .method("POST")
            .header(axum::http::header::CONTENT_LENGTH, "4096")
            .body(axum::body::Body::from("x".repeat(64)))
            .unwrap();
        let mut model = None;
        let resp_err = super::prepare_post_request_for_monitor(
            req_with_len,
            1024,
            512,
            "application/json",
            "/v1beta/models/gemini-3-flash:streamGenerateContent",
            &mut model,
        )
        .await
        .unwrap_err();
        assert_eq!(resp_err.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
        let err_body = axum::body::to_bytes(resp_err.into_body(), 8192)
            .await
            .unwrap();
        let err_json: serde_json::Value = serde_json::from_slice(&err_body).unwrap();
        assert_eq!(err_json["error"]["type"], "payload_too_large");

        // 2. No Content-Length (streaming/chunked) > max_body_size -> 413 JSON response (never Body::empty())
        let req_chunked = axum::extract::Request::builder()
            .method("POST")
            .body(axum::body::Body::from("y".repeat(2048)))
            .unwrap();
        let resp_chunked_err = super::prepare_post_request_for_monitor(
            req_chunked,
            1024,
            512,
            "application/json",
            "/v1beta/models/gemini-3-flash:streamGenerateContent",
            &mut model,
        )
        .await
        .unwrap_err();
        assert_eq!(
            resp_chunked_err.status(),
            axum::http::StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[test]
    fn test_resolve_logged_account_email_falls_back_to_captured_account() {
        assert_eq!(
            super::resolve_logged_account_email(
                Some("hdr@example.com".to_string()),
                Some("cap@example.com".to_string()),
                Some("acc-1"),
                |_| Some("id@example.com".to_string()),
            ),
            Some("hdr@example.com".to_string())
        );

        assert_eq!(
            super::resolve_logged_account_email(
                None,
                Some("cap@example.com".to_string()),
                Some("acc-1"),
                |_| Some("id@example.com".to_string()),
            ),
            Some("cap@example.com".to_string())
        );

        assert_eq!(
            super::resolve_logged_account_email(
                Some("   ".to_string()),
                None,
                Some("acc-42"),
                |id| {
                    assert_eq!(id, "acc-42");
                    Some("resolved@example.com".to_string())
                },
            ),
            Some("resolved@example.com".to_string())
        );
    }
}
