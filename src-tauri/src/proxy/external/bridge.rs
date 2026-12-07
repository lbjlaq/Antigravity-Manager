use crate::proxy::external::config::ExternalProtocol;
use axum::body::Body;
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// 判定两种协议之间是否支持转换桥接
///
/// 当前网关已完整实现 Anthropic、Gemini、OpenAI Chat、OpenAI Responses 四种协议之间的双向请求/响应/SSE 互转。
pub fn supports_protocol_bridge(_incoming: ExternalProtocol, _upstream: ExternalProtocol) -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CanonicalRole {
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone)]
enum CanonicalPart {
    Text(String),
    Thinking {
        text: String,
        signature: Option<String>,
    },
    ImageBase64 {
        media_type: String,
        data: String,
    },
    ImageUrl(String),
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolResult {
        tool_use_id: String,
        name: String,
        content: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone)]
struct CanonicalMessage {
    role: CanonicalRole,
    parts: Vec<CanonicalPart>,
}

#[derive(Debug, Clone)]
struct CanonicalTool {
    name: String,
    description: Option<String>,
    parameters: Value,
}

#[derive(Debug, Clone)]
struct CanonicalRequest {
    system_parts: Vec<String>,
    messages: Vec<CanonicalMessage>,
    tools: Vec<CanonicalTool>,
    tool_choice: Option<Value>,
    max_tokens: Option<u32>,
    temperature: Option<f64>,
    top_p: Option<f64>,
    stop_sequences: Vec<String>,
    stream: bool,
    thinking: Option<Value>,
}

#[derive(Debug, Clone)]
struct CanonicalResponse {
    id: String,
    model: String,
    parts: Vec<CanonicalPart>,
    finish_reason: String,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: Option<u64>,
}

/// 将入站请求体转换为上游渠道协议请求体，同时返回是否要求流式响应
pub fn convert_request_body(
    incoming: ExternalProtocol,
    upstream: ExternalProtocol,
    original_body: &Value,
    upstream_model: &str,
    max_tokens_override: Option<u32>,
    gemini_method: Option<&str>,
) -> Result<(Value, bool), String> {
    let mut canonical = match incoming {
        ExternalProtocol::Anthropic => decode_anthropic_request(original_body)?,
        ExternalProtocol::OpenaiChat => decode_openai_chat_request(original_body)?,
        ExternalProtocol::Gemini => decode_gemini_request(original_body, gemini_method)?,
        ExternalProtocol::OpenaiResponses => decode_openai_responses_request(original_body)?,
    };

    if let Some(override_max) = max_tokens_override {
        canonical.max_tokens = Some(override_max);
    }

    let is_stream = canonical.stream;
    let body = match upstream {
        ExternalProtocol::Gemini => encode_gemini_request(&canonical, upstream_model),
        ExternalProtocol::OpenaiChat => encode_openai_chat_request(&canonical, upstream_model),
        ExternalProtocol::Anthropic => encode_anthropic_request(&canonical, upstream_model),
        ExternalProtocol::OpenaiResponses => {
            encode_openai_responses_request(&canonical, upstream_model)
        }
    };

    Ok((body, is_stream))
}

/// 将上游非流式 JSON 响应转换为入站客户端协议的 JSON 响应
pub fn convert_non_stream_response(
    incoming: ExternalProtocol,
    upstream: ExternalProtocol,
    raw_bytes: &[u8],
    client_model: &str,
) -> Result<Vec<u8>, String> {
    let upstream_val: Value = serde_json::from_slice(raw_bytes)
        .map_err(|e| format!("Failed to parse upstream JSON response: {}", e))?;

    let canonical = match upstream {
        ExternalProtocol::Gemini => decode_gemini_response(&upstream_val, client_model),
        ExternalProtocol::OpenaiChat => decode_openai_chat_response(&upstream_val, client_model),
        ExternalProtocol::Anthropic => decode_anthropic_response(&upstream_val, client_model),
        ExternalProtocol::OpenaiResponses => {
            decode_openai_responses_response(&upstream_val, client_model)
        }
    };

    let out_val = match incoming {
        ExternalProtocol::Anthropic => encode_anthropic_response(&canonical),
        ExternalProtocol::OpenaiChat => encode_openai_chat_response(&canonical),
        ExternalProtocol::Gemini => encode_gemini_response(&canonical),
        ExternalProtocol::OpenaiResponses => encode_openai_responses_response(&canonical),
    };

    serde_json::to_vec(&out_val).map_err(|e| format!("Failed to serialize bridged response: {}", e))
}

/// 将上游 SSE 字节流实时转换为入站客户端期望协议的 SSE 流
pub fn convert_sse_stream<S>(
    incoming: ExternalProtocol,
    upstream: ExternalProtocol,
    upstream_stream: S,
    client_model: String,
) -> Body
where
    S: Stream<Item = Result<Bytes, rquest::Error>> + Send + 'static,
{
    let out_stream = async_stream::stream! {
        let mut transcoder = StreamTranscoder::new(incoming, upstream, client_model);
        let mut line_buf = String::new();
        tokio::pin!(upstream_stream);

        while let Some(chunk_res) = upstream_stream.next().await {
            match chunk_res {
                Ok(chunk) => {
                    let text = String::from_utf8_lossy(&chunk);
                    line_buf.push_str(&text);
                    while let Some(pos) = line_buf.find('\n') {
                        let line = line_buf[..pos].trim_end_matches('\r').to_string();
                        line_buf.drain(..=pos);
                        for out in transcoder.process_line(&line) {
                            yield Ok::<Bytes, std::io::Error>(out);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "External cross-protocol stream interrupted");
                    break;
                }
            }
        }

        if !line_buf.trim().is_empty() {
            let tail = line_buf.trim_end_matches('\r').to_string();
            for out in transcoder.process_line(&tail) {
                yield Ok::<Bytes, std::io::Error>(out);
            }
        }

        for out in transcoder.finalize() {
            yield Ok::<Bytes, std::io::Error>(out);
        }
    };

    Body::from_stream(out_stream)
}

// ---------------------------------------------------------------------------
// Helpers: Text / Schema / Stop-Reason Normalization
// ---------------------------------------------------------------------------

fn extract_text_from_value(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                if let Some(s) = item.as_str() {
                    Some(s.to_string())
                } else {
                    item.get("text")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(obj) => obj
            .get("text")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| serde_json::to_string(val).unwrap_or_default()),
        _ => String::new(),
    }
}

fn decode_data_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let media_type = meta.split(';').next().unwrap_or("image/png").trim();
    if media_type.is_empty() {
        return None;
    }
    Some((media_type.to_string(), data.to_string()))
}

fn sanitize_schema_for_gemini(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = Map::new();
            const UNSUPPORTED_KEYS: &[&str] = &[
                "$schema",
                "$id",
                "$defs",
                "definitions",
                "additionalProperties",
                "default",
                "title",
                "examples",
                "propertyNames",
                "const",
                "exclusiveMinimum",
                "exclusiveMaximum",
                "$comment",
            ];

            for (k, v) in map {
                if UNSUPPORTED_KEYS.contains(&k.as_str()) {
                    continue;
                }
                if k == "type" {
                    if let Some(arr) = v.as_array() {
                        if let Some(first_type) = arr
                            .iter()
                            .filter_map(|t| t.as_str())
                            .find(|s| !s.eq_ignore_ascii_case("null"))
                        {
                            out.insert("type".to_string(), Value::String(first_type.to_string()));
                        }
                        continue;
                    }
                }
                if k == "properties" {
                    if let Some(props) = v.as_object() {
                        let mut clean_props = Map::new();
                        for (pk, pv) in props {
                            clean_props.insert(pk.clone(), sanitize_schema_for_gemini(pv));
                        }
                        out.insert("properties".to_string(), Value::Object(clean_props));
                        continue;
                    }
                }
                if k == "items" {
                    out.insert("items".to_string(), sanitize_schema_for_gemini(v));
                    continue;
                }
                if (k == "anyOf" || k == "oneOf") && v.is_array() {
                    let cleaned: Vec<Value> = v
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|item| item.get("type").and_then(|t| t.as_str()) != Some("null"))
                        .map(sanitize_schema_for_gemini)
                        .collect();
                    if !cleaned.is_empty() {
                        out.insert(k.clone(), Value::Array(cleaned));
                    }
                    continue;
                }
                out.insert(k.clone(), sanitize_schema_for_gemini(v));
            }

            if out.is_empty() {
                out.insert("type".to_string(), Value::String("object".to_string()));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_schema_for_gemini).collect()),
        other => other.clone(),
    }
}

fn normalize_finish_reason_from_gemini(raw: Option<&str>, has_tool_call: bool) -> String {
    if has_tool_call {
        return "tool_calls".to_string();
    }
    match raw.unwrap_or("STOP") {
        "MAX_TOKENS" => "length".to_string(),
        "SAFETY" | "RECITATION" => "content_filter".to_string(),
        _ => "stop".to_string(),
    }
}

fn normalize_finish_reason_from_openai(raw: Option<&str>) -> String {
    match raw.unwrap_or("stop") {
        "length" => "length".to_string(),
        "tool_calls" | "function_call" => "tool_calls".to_string(),
        "content_filter" => "content_filter".to_string(),
        _ => "stop".to_string(),
    }
}

fn normalize_finish_reason_from_anthropic(raw: Option<&str>) -> String {
    match raw.unwrap_or("end_turn") {
        "max_tokens" => "length".to_string(),
        "tool_use" => "tool_calls".to_string(),
        "stop_sequence" | "end_turn" => "stop".to_string(),
        _ => "stop".to_string(),
    }
}

fn finish_reason_to_anthropic(reason: &str) -> &'static str {
    match reason {
        "length" => "max_tokens",
        "tool_calls" => "tool_use",
        _ => "end_turn",
    }
}

fn finish_reason_to_openai(reason: &str) -> &'static str {
    match reason {
        "length" => "length",
        "tool_calls" => "tool_calls",
        "content_filter" => "content_filter",
        _ => "stop",
    }
}

fn finish_reason_to_gemini(reason: &str) -> &'static str {
    match reason {
        "length" => "MAX_TOKENS",
        "content_filter" => "SAFETY",
        _ => "STOP",
    }
}

// ---------------------------------------------------------------------------
// Request Decoders
// ---------------------------------------------------------------------------

fn decode_anthropic_request(body: &Value) -> Result<CanonicalRequest, String> {
    let mut system_parts = Vec::new();
    if let Some(sys) = body.get("system") {
        let s = extract_text_from_value(sys);
        if !s.trim().is_empty() {
            system_parts.push(s);
        }
    }

    let mut tool_names_by_id: HashMap<String, String> = HashMap::new();
    let raw_msgs = body
        .get("messages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Anthropic request missing 'messages' array".to_string())?;

    // 第一遍收集 tool_use id -> name，保证随后的 tool_result 在转为 Gemini functionResponse 时拿到准确工具名
    for msg in raw_msgs {
        if let Some(blocks) = msg.get("content").and_then(|v| v.as_array()) {
            for block in blocks {
                if block.get("type").and_then(|v| v.as_str()) == Some("tool_use") {
                    if let (Some(id), Some(name)) = (
                        block.get("id").and_then(|v| v.as_str()),
                        block.get("name").and_then(|v| v.as_str()),
                    ) {
                        tool_names_by_id.insert(id.to_string(), name.to_string());
                    }
                }
            }
        }
    }

    let mut messages = Vec::new();
    for msg in raw_msgs {
        let role_str = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
        let role = if role_str == "assistant" {
            CanonicalRole::Assistant
        } else {
            CanonicalRole::User
        };

        let mut parts = Vec::new();
        match msg.get("content") {
            Some(Value::String(s)) => {
                if !s.is_empty() {
                    parts.push(CanonicalPart::Text(s.clone()));
                }
            }
            Some(Value::Array(blocks)) => {
                for block in blocks {
                    let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match btype {
                        "text" => {
                            if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                                parts.push(CanonicalPart::Text(t.to_string()));
                            }
                        }
                        "thinking" => {
                            if let Some(t) = block.get("thinking").and_then(|v| v.as_str()) {
                                let sig = block
                                    .get("signature")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                                parts.push(CanonicalPart::Thinking {
                                    text: t.to_string(),
                                    signature: sig,
                                });
                            }
                        }
                        "image" => {
                            if let Some(src) = block.get("source") {
                                let stype = src.get("type").and_then(|v| v.as_str()).unwrap_or("");
                                if stype == "base64" {
                                    if let (Some(mt), Some(data)) = (
                                        src.get("media_type").and_then(|v| v.as_str()),
                                        src.get("data").and_then(|v| v.as_str()),
                                    ) {
                                        parts.push(CanonicalPart::ImageBase64 {
                                            media_type: mt.to_string(),
                                            data: data.to_string(),
                                        });
                                    }
                                } else if stype == "url" {
                                    if let Some(url) = src.get("url").and_then(|v| v.as_str()) {
                                        parts.push(CanonicalPart::ImageUrl(url.to_string()));
                                    }
                                }
                            }
                        }
                        "tool_use" => {
                            let id = block
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let name = block
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool")
                                .to_string();
                            let input = block.get("input").cloned().unwrap_or_else(|| json!({}));
                            parts.push(CanonicalPart::ToolCall {
                                id,
                                name,
                                arguments: input,
                            });
                        }
                        "tool_result" => {
                            let tool_use_id = block
                                .get("tool_use_id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let name = tool_names_by_id
                                .get(&tool_use_id)
                                .cloned()
                                .unwrap_or_else(|| "tool".to_string());
                            let content = block
                                .get("content")
                                .map(extract_text_from_value)
                                .unwrap_or_default();
                            let is_error = block
                                .get("is_error")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            parts.push(CanonicalPart::ToolResult {
                                tool_use_id,
                                name,
                                content,
                                is_error,
                            });
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        if !parts.is_empty() {
            messages.push(CanonicalMessage { role, parts });
        }
    }

    let mut tools = Vec::new();
    if let Some(arr) = body.get("tools").and_then(|v| v.as_array()) {
        for tool in arr {
            let Some(name) = tool.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            tools.push(CanonicalTool {
                name: name.to_string(),
                description: tool
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                parameters: tool
                    .get("input_schema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
            });
        }
    }

    let stop_sequences = body
        .get("stop_sequences")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    Ok(CanonicalRequest {
        system_parts,
        messages,
        tools,
        tool_choice: body.get("tool_choice").cloned(),
        max_tokens: body
            .get("max_tokens")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
        temperature: body.get("temperature").and_then(|v| v.as_f64()),
        top_p: body.get("top_p").and_then(|v| v.as_f64()),
        stop_sequences,
        stream: body
            .get("stream")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        thinking: body.get("thinking").cloned(),
    })
}

fn decode_openai_chat_request(body: &Value) -> Result<CanonicalRequest, String> {
    let raw_msgs = body
        .get("messages")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "OpenAI request missing 'messages' array".to_string())?;

    let mut tool_names_by_id: HashMap<String, String> = HashMap::new();
    for msg in raw_msgs {
        if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in tcs {
                if let (Some(id), Some(name)) = (
                    tc.get("id").and_then(|v| v.as_str()),
                    tc.get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|v| v.as_str()),
                ) {
                    tool_names_by_id.insert(id.to_string(), name.to_string());
                }
            }
        }
    }

    let mut system_parts = Vec::new();
    let mut messages = Vec::new();

    for msg in raw_msgs {
        let role_str = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
        if role_str == "system" || role_str == "developer" {
            let txt = msg
                .get("content")
                .map(extract_text_from_value)
                .unwrap_or_default();
            if !txt.trim().is_empty() {
                system_parts.push(txt);
            }
            continue;
        }

        if role_str == "tool" {
            let call_id = msg
                .get("tool_call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = msg
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| tool_names_by_id.get(&call_id).cloned())
                .unwrap_or_else(|| "tool".to_string());
            let content = msg
                .get("content")
                .map(extract_text_from_value)
                .unwrap_or_default();
            messages.push(CanonicalMessage {
                role: CanonicalRole::Tool,
                parts: vec![CanonicalPart::ToolResult {
                    tool_use_id: call_id,
                    name,
                    content,
                    is_error: false,
                }],
            });
            continue;
        }

        let role = if role_str == "assistant" {
            CanonicalRole::Assistant
        } else {
            CanonicalRole::User
        };

        let mut parts = Vec::new();
        match msg.get("content") {
            Some(Value::String(s)) if !s.is_empty() => parts.push(CanonicalPart::Text(s.clone())),
            Some(Value::Array(arr)) => {
                for item in arr {
                    let itype = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match itype {
                        "text" | "input_text" => {
                            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                                parts.push(CanonicalPart::Text(t.to_string()));
                            }
                        }
                        "image_url" => {
                            if let Some(url) = item
                                .get("image_url")
                                .and_then(|u| u.get("url"))
                                .and_then(|v| v.as_str())
                            {
                                if let Some((mt, data)) = decode_data_url(url) {
                                    parts.push(CanonicalPart::ImageBase64 {
                                        media_type: mt,
                                        data,
                                    });
                                } else {
                                    parts.push(CanonicalPart::ImageUrl(url.to_string()));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        if let Some(tcs) = msg.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in tcs {
                let id = tc
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| {
                        format!("call_{}", &Uuid::new_v4().simple().to_string()[..12])
                    });
                let name = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let args_val = tc
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .map(|raw| match raw {
                        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                        other => other.clone(),
                    })
                    .unwrap_or_else(|| json!({}));
                parts.push(CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments: args_val,
                });
            }
        }

        if !parts.is_empty() {
            messages.push(CanonicalMessage { role, parts });
        }
    }

    let mut tools = Vec::new();
    if let Some(arr) = body.get("tools").and_then(|v| v.as_array()) {
        for tool in arr {
            let func = tool.get("function").unwrap_or(tool);
            let Some(name) = func.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            tools.push(CanonicalTool {
                name: name.to_string(),
                description: func
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                parameters: func
                    .get("parameters")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
            });
        }
    }

    let stop_sequences = match body.get("stop") {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect(),
        _ => Vec::new(),
    };

    let max_tokens = body
        .get("max_completion_tokens")
        .or_else(|| body.get("max_tokens"))
        .and_then(|v| v.as_u64())
        .map(|n| n as u32);

    Ok(CanonicalRequest {
        system_parts,
        messages,
        tools,
        tool_choice: body.get("tool_choice").cloned(),
        max_tokens,
        temperature: body.get("temperature").and_then(|v| v.as_f64()),
        top_p: body.get("top_p").and_then(|v| v.as_f64()),
        stop_sequences,
        stream: body
            .get("stream")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        thinking: None,
    })
}

fn decode_gemini_request(
    body: &Value,
    gemini_method: Option<&str>,
) -> Result<CanonicalRequest, String> {
    let mut system_parts = Vec::new();
    if let Some(sys) = body
        .get("systemInstruction")
        .or_else(|| body.get("system_instruction"))
    {
        if let Some(parts) = sys.get("parts").and_then(|v| v.as_array()) {
            let joined = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            if !joined.trim().is_empty() {
                system_parts.push(joined);
            }
        }
    }

    let mut messages = Vec::new();
    let contents = body
        .get("contents")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Gemini request missing 'contents' array".to_string())?;

    for item in contents {
        let role_str = item.get("role").and_then(|v| v.as_str()).unwrap_or("user");
        let mut role = if role_str == "model" || role_str == "assistant" {
            CanonicalRole::Assistant
        } else {
            CanonicalRole::User
        };

        let mut parts = Vec::new();
        if let Some(raw_parts) = item.get("parts").and_then(|v| v.as_array()) {
            for p in raw_parts {
                if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                    if p.get("thought").and_then(|v| v.as_bool()).unwrap_or(false) {
                        parts.push(CanonicalPart::Thinking {
                            text: t.to_string(),
                            signature: p
                                .get("thoughtSignature")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                        });
                    } else {
                        parts.push(CanonicalPart::Text(t.to_string()));
                    }
                } else if let Some(inline) = p.get("inlineData") {
                    if let (Some(mt), Some(data)) = (
                        inline.get("mimeType").and_then(|v| v.as_str()),
                        inline.get("data").and_then(|v| v.as_str()),
                    ) {
                        parts.push(CanonicalPart::ImageBase64 {
                            media_type: mt.to_string(),
                            data: data.to_string(),
                        });
                    }
                } else if let Some(fc) = p.get("functionCall") {
                    let name = fc
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                    let id = format!("call_{}", &Uuid::new_v4().simple().to_string()[..12]);
                    parts.push(CanonicalPart::ToolCall {
                        id,
                        name,
                        arguments: args,
                    });
                } else if let Some(fr) = p.get("functionResponse") {
                    role = CanonicalRole::Tool;
                    let name = fr
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let resp_val = fr.get("response").unwrap_or(&Value::Null);
                    let content = extract_text_from_value(resp_val);
                    parts.push(CanonicalPart::ToolResult {
                        tool_use_id: name.clone(),
                        name,
                        content,
                        is_error: false,
                    });
                }
            }
        }
        if !parts.is_empty() {
            messages.push(CanonicalMessage { role, parts });
        }
    }

    let mut tools = Vec::new();
    if let Some(tool_arr) = body.get("tools").and_then(|v| v.as_array()) {
        for t in tool_arr {
            if let Some(decls) = t.get("functionDeclarations").and_then(|v| v.as_array()) {
                for decl in decls {
                    let Some(name) = decl.get("name").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    tools.push(CanonicalTool {
                        name: name.to_string(),
                        description: decl
                            .get("description")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        parameters: decl
                            .get("parameters")
                            .cloned()
                            .unwrap_or_else(|| json!({"type": "object"})),
                    });
                }
            }
        }
    }

    let gen_cfg = body.get("generationConfig");
    let stop_sequences = gen_cfg
        .and_then(|g| g.get("stopSequences"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    Ok(CanonicalRequest {
        system_parts,
        messages,
        tools,
        tool_choice: None,
        max_tokens: gen_cfg
            .and_then(|g| g.get("maxOutputTokens"))
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
        temperature: gen_cfg
            .and_then(|g| g.get("temperature"))
            .and_then(|v| v.as_f64()),
        top_p: gen_cfg.and_then(|g| g.get("topP")).and_then(|v| v.as_f64()),
        stop_sequences,
        stream: gemini_method == Some("streamGenerateContent"),
        thinking: None,
    })
}

fn push_canonical_part(
    messages: &mut Vec<CanonicalMessage>,
    role: CanonicalRole,
    part: CanonicalPart,
) {
    if let Some(last) = messages.last_mut() {
        if last.role == role {
            last.parts.push(part);
            return;
        }
    }
    messages.push(CanonicalMessage {
        role,
        parts: vec![part],
    });
}

fn decode_openai_responses_request(body: &Value) -> Result<CanonicalRequest, String> {
    let mut system_parts = Vec::new();
    if let Some(inst) = body.get("instructions").and_then(|v| v.as_str()) {
        if !inst.trim().is_empty() {
            system_parts.push(inst.to_string());
        }
    }

    let mut messages: Vec<CanonicalMessage> = Vec::new();
    let mut tool_names_by_id: HashMap<String, String> = HashMap::new();

    if let Some(arr) = body.get("input").and_then(|v| v.as_array()) {
        for item in arr {
            if item.get("type").and_then(|v| v.as_str()) == Some("function_call") {
                if let (Some(cid), Some(name)) = (
                    item.get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(|v| v.as_str()),
                    item.get("name").and_then(|v| v.as_str()),
                ) {
                    tool_names_by_id.insert(cid.to_string(), name.to_string());
                }
            }
        }
    }

    match body.get("input") {
        Some(Value::String(s)) => {
            if !s.is_empty() {
                messages.push(CanonicalMessage {
                    role: CanonicalRole::User,
                    parts: vec![CanonicalPart::Text(s.clone())],
                });
            }
        }
        Some(Value::Array(arr)) => {
            for item in arr {
                let itype = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match itype {
                    "function_call" => {
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool")
                            .to_string();
                        let args = match item.get("arguments") {
                            Some(Value::String(s)) => {
                                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                            }
                            Some(v) if !v.is_null() => v.clone(),
                            _ => json!({}),
                        };
                        push_canonical_part(
                            &mut messages,
                            CanonicalRole::Assistant,
                            CanonicalPart::ToolCall {
                                id: call_id,
                                name,
                                arguments: args,
                            },
                        );
                    }
                    "function_call_output" => {
                        let call_id = item
                            .get("call_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = tool_names_by_id
                            .get(&call_id)
                            .cloned()
                            .unwrap_or_else(|| "tool".to_string());
                        let output_text = item
                            .get("output")
                            .map(extract_text_from_value)
                            .unwrap_or_default();
                        push_canonical_part(
                            &mut messages,
                            CanonicalRole::Tool,
                            CanonicalPart::ToolResult {
                                tool_use_id: call_id,
                                name,
                                content: output_text,
                                is_error: false,
                            },
                        );
                    }
                    "reasoning" => {
                        if let Some(summary) = item.get("summary").and_then(|v| v.as_array()) {
                            let thought = summary
                                .iter()
                                .filter_map(|s| s.get("text").and_then(|t| t.as_str()))
                                .collect::<Vec<_>>()
                                .join("\n");
                            if !thought.is_empty() {
                                push_canonical_part(
                                    &mut messages,
                                    CanonicalRole::Assistant,
                                    CanonicalPart::Thinking {
                                        text: thought,
                                        signature: None,
                                    },
                                );
                            }
                        }
                    }
                    _ => {
                        let role_str = item.get("role").and_then(|v| v.as_str()).unwrap_or("user");
                        if role_str == "system" || role_str == "developer" {
                            let txt = item
                                .get("content")
                                .map(extract_text_from_value)
                                .unwrap_or_default();
                            if !txt.trim().is_empty() {
                                system_parts.push(txt);
                            }
                            continue;
                        }
                        let role = if role_str == "assistant" {
                            CanonicalRole::Assistant
                        } else {
                            CanonicalRole::User
                        };
                        match item.get("content") {
                            Some(Value::String(s)) => {
                                if !s.is_empty() {
                                    push_canonical_part(
                                        &mut messages,
                                        role,
                                        CanonicalPart::Text(s.clone()),
                                    );
                                }
                            }
                            Some(Value::Array(c_arr)) => {
                                for part in c_arr {
                                    let ptype =
                                        part.get("type").and_then(|v| v.as_str()).unwrap_or("");
                                    match ptype {
                                        "input_text" | "output_text" | "text" | "refusal" => {
                                            if let Some(t) =
                                                part.get("text").and_then(|v| v.as_str())
                                            {
                                                if !t.is_empty() {
                                                    push_canonical_part(
                                                        &mut messages,
                                                        role.clone(),
                                                        CanonicalPart::Text(t.to_string()),
                                                    );
                                                }
                                            }
                                        }
                                        "input_image" | "image_url" => {
                                            let url_opt = part.get("image_url").and_then(|u| {
                                                u.as_str().or_else(|| {
                                                    u.get("url").and_then(|x| x.as_str())
                                                })
                                            });
                                            if let Some(url) = url_opt {
                                                if let Some((mt, data)) = decode_data_url(url) {
                                                    push_canonical_part(
                                                        &mut messages,
                                                        role.clone(),
                                                        CanonicalPart::ImageBase64 {
                                                            media_type: mt,
                                                            data,
                                                        },
                                                    );
                                                } else {
                                                    push_canonical_part(
                                                        &mut messages,
                                                        role.clone(),
                                                        CanonicalPart::ImageUrl(url.to_string()),
                                                    );
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        _ => {
            if system_parts.is_empty() {
                return Err("OpenAI Responses request missing 'input'".to_string());
            }
        }
    }

    let mut tools = Vec::new();
    if let Some(raw_tools) = body.get("tools").and_then(|v| v.as_array()) {
        for t in raw_tools {
            let ttype = t.get("type").and_then(|v| v.as_str()).unwrap_or("function");
            if ttype != "function" {
                continue;
            }
            let func_obj = t.get("function").unwrap_or(t);
            let Some(name) = func_obj.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            tools.push(CanonicalTool {
                name: name.to_string(),
                description: func_obj
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                parameters: func_obj
                    .get("parameters")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
            });
        }
    }

    Ok(CanonicalRequest {
        system_parts,
        messages,
        tools,
        tool_choice: body.get("tool_choice").cloned(),
        max_tokens: body
            .get("max_output_tokens")
            .or_else(|| body.get("max_tokens"))
            .and_then(|v| v.as_u64())
            .map(|n| n as u32),
        temperature: body.get("temperature").and_then(|v| v.as_f64()),
        top_p: body.get("top_p").and_then(|v| v.as_f64()),
        stop_sequences: Vec::new(),
        stream: body
            .get("stream")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        thinking: body.get("reasoning").cloned(),
    })
}

// ---------------------------------------------------------------------------
// Request Encoders
// ---------------------------------------------------------------------------

fn encode_gemini_request(req: &CanonicalRequest, upstream_model: &str) -> Value {
    let mut root = Map::new();
    let is_gemma = upstream_model.to_ascii_lowercase().starts_with("gemma");
    let system_text = req.system_parts.join("\n\n").trim().to_string();

    let mut contents: Vec<Value> = Vec::new();
    let mut injected_system_to_first_user = false;

    for msg in &req.messages {
        let gem_role = match msg.role {
            CanonicalRole::Assistant => "model",
            CanonicalRole::User | CanonicalRole::Tool => "user",
        };
        let mut gem_parts: Vec<Value> = Vec::new();

        if is_gemma
            && gem_role == "user"
            && !injected_system_to_first_user
            && !system_text.is_empty()
        {
            gem_parts.push(json!({ "text": format!("{}\n\n", system_text) }));
            injected_system_to_first_user = true;
        }

        for part in &msg.parts {
            match part {
                CanonicalPart::Text(t) => {
                    if !t.is_empty() {
                        gem_parts.push(json!({ "text": t }));
                    }
                }
                CanonicalPart::Thinking { text, signature } => {
                    if !text.is_empty() {
                        let mut p = json!({ "text": text, "thought": true });
                        if let Some(sig) = signature {
                            p["thoughtSignature"] = json!(sig);
                        }
                        gem_parts.push(p);
                    }
                }
                CanonicalPart::ImageBase64 { media_type, data } => {
                    gem_parts.push(json!({
                        "inlineData": {
                            "mimeType": media_type,
                            "data": data,
                        }
                    }));
                }
                CanonicalPart::ImageUrl(url) => {
                    gem_parts.push(json!({ "text": format!("[Image: {}]", url) }));
                }
                CanonicalPart::ToolCall {
                    name, arguments, ..
                } => {
                    gem_parts.push(json!({
                        "functionCall": {
                            "name": name,
                            "args": arguments,
                        }
                    }));
                }
                CanonicalPart::ToolResult {
                    name,
                    content,
                    is_error,
                    ..
                } => {
                    let resp_obj = if *is_error {
                        json!({ "error": content })
                    } else {
                        json!({ "result": content })
                    };
                    gem_parts.push(json!({
                        "functionResponse": {
                            "name": name,
                            "response": resp_obj,
                        }
                    }));
                }
            }
        }

        if !gem_parts.is_empty() {
            contents.push(json!({
                "role": gem_role,
                "parts": gem_parts,
            }));
        }
    }

    if !system_text.is_empty() {
        if is_gemma {
            // Gemma 系列模型在 Google AI Studio 不支持顶层 systemInstruction，合并进首条 user 消息
            if !injected_system_to_first_user {
                contents.insert(
                    0,
                    json!({
                        "role": "user",
                        "parts": [{ "text": system_text }],
                    }),
                );
            }
        } else {
            root.insert(
                "systemInstruction".to_string(),
                json!({ "parts": [{ "text": system_text }] }),
            );
        }
    }

    root.insert("contents".to_string(), Value::Array(contents));

    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut decl = json!({
                    "name": t.name,
                    "parameters": sanitize_schema_for_gemini(&t.parameters),
                });
                if let Some(desc) = &t.description {
                    decl["description"] = json!(desc);
                }
                decl
            })
            .collect();
        root.insert(
            "tools".to_string(),
            json!([{ "functionDeclarations": decls }]),
        );
    }

    let mut gen_cfg = Map::new();
    if let Some(max_tok) = req.max_tokens {
        gen_cfg.insert("maxOutputTokens".to_string(), json!(max_tok));
    }
    if let Some(temp) = req.temperature {
        gen_cfg.insert("temperature".to_string(), json!(temp));
    }
    if let Some(top_p) = req.top_p {
        gen_cfg.insert("topP".to_string(), json!(top_p));
    }
    if !req.stop_sequences.is_empty() {
        gen_cfg.insert("stopSequences".to_string(), json!(req.stop_sequences));
    }
    if !gen_cfg.is_empty() {
        root.insert("generationConfig".to_string(), Value::Object(gen_cfg));
    }

    let mut out = Value::Object(root);
    ensure_gemini_function_call_signatures(&mut out);
    out
}

/// 确保发往 Gemini / Google AI Studio 的请求中每个 `functionCall` part 都带有 `thoughtSignature`。
///
/// 当上游来自无 Gemini 思考签名的协议（OpenAI Chat / Responses / Anthropic）或客户端未回传签名时，
/// 按 Google AI Studio 官方规范自动填充跳过校验哨兵 `skip_thought_signature_validator`，
/// 避免多轮工具调用被上游以 400 `Function call is missing a thought_signature` 拒绝；
/// 已存在非空 `thoughtSignature` 或 `thought_signature` 时保持原值不变。
pub(crate) fn ensure_gemini_function_call_signatures(payload: &mut Value) {
    let Some(contents) = payload.get_mut("contents").and_then(|v| v.as_array_mut()) else {
        return;
    };
    for content in contents {
        let Some(parts) = content.get_mut("parts").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        for part in parts {
            let Some(part_obj) = part.as_object_mut() else {
                continue;
            };
            let has_fc =
                part_obj.contains_key("functionCall") || part_obj.contains_key("function_call");
            if !has_fc {
                continue;
            }
            let has_valid_sig = part_obj
                .get("thoughtSignature")
                .or_else(|| part_obj.get("thought_signature"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_valid_sig {
                part_obj.insert(
                    "thoughtSignature".to_string(),
                    json!(crate::proxy::thinking_store::LEGACY_SENTINEL_SIGNATURE),
                );
            }
        }
    }
}

fn encode_openai_chat_request(req: &CanonicalRequest, upstream_model: &str) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    if !req.system_parts.is_empty() {
        messages.push(json!({
            "role": "system",
            "content": req.system_parts.join("\n\n"),
        }));
    }

    for msg in &req.messages {
        match msg.role {
            CanonicalRole::Tool => {
                for p in &msg.parts {
                    if let CanonicalPart::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } = p
                    {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": tool_use_id,
                            "content": content,
                        }));
                    }
                }
            }
            CanonicalRole::User => {
                // 如果用户消息中混杂了 Anthropic ToolResult 与 Text，分开映射为 tool + user
                let mut text_or_img = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => {
                            messages.push(json!({
                                "role": "tool",
                                "tool_call_id": tool_use_id,
                                "content": content,
                            }));
                        }
                        CanonicalPart::Text(t) => {
                            text_or_img.push(json!({ "type": "text", "text": t }))
                        }
                        CanonicalPart::ImageBase64 { media_type, data } => {
                            text_or_img.push(json!({
                                "type": "image_url",
                                "image_url": { "url": format!("data:{};base64,{}", media_type, data) }
                            }));
                        }
                        CanonicalPart::ImageUrl(url) => {
                            text_or_img.push(json!({
                                "type": "image_url",
                                "image_url": { "url": url }
                            }));
                        }
                        _ => {}
                    }
                }
                if !text_or_img.is_empty() {
                    if text_or_img.len() == 1 && text_or_img[0]["type"] == "text" {
                        messages.push(json!({
                            "role": "user",
                            "content": text_or_img[0]["text"],
                        }));
                    } else {
                        messages.push(json!({
                            "role": "user",
                            "content": text_or_img,
                        }));
                    }
                }
            }
            CanonicalRole::Assistant => {
                let mut text_buf = String::new();
                let mut tool_calls = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => text_buf.push_str(t),
                        CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_string()),
                                }
                            }));
                        }
                        _ => {}
                    }
                }
                let mut obj = Map::new();
                obj.insert("role".to_string(), json!("assistant"));
                if !text_buf.is_empty() || tool_calls.is_empty() {
                    obj.insert("content".to_string(), json!(text_buf));
                } else {
                    obj.insert("content".to_string(), Value::Null);
                }
                if !tool_calls.is_empty() {
                    obj.insert("tool_calls".to_string(), Value::Array(tool_calls));
                }
                messages.push(Value::Object(obj));
            }
        }
    }

    let mut root = Map::new();
    root.insert("model".to_string(), json!(upstream_model));
    root.insert("messages".to_string(), Value::Array(messages));
    root.insert("stream".to_string(), json!(req.stream));
    if req.stream {
        root.insert(
            "stream_options".to_string(),
            json!({ "include_usage": true }),
        );
    }
    if let Some(max_tok) = req.max_tokens {
        root.insert("max_tokens".to_string(), json!(max_tok));
    }
    if let Some(temp) = req.temperature {
        root.insert("temperature".to_string(), json!(temp));
    }
    if let Some(top_p) = req.top_p {
        root.insert("top_p".to_string(), json!(top_p));
    }
    if !req.stop_sequences.is_empty() {
        root.insert("stop".to_string(), json!(req.stop_sequences));
    }
    if !req.tools.is_empty() {
        let oa_tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description.clone().unwrap_or_default(),
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        root.insert("tools".to_string(), Value::Array(oa_tools));
    }
    if let Some(tc) = &req.tool_choice {
        if let Some(s) = tc.as_str() {
            root.insert("tool_choice".to_string(), json!(s));
        } else if let Some(t) = tc.get("type").and_then(|v| v.as_str()) {
            match t {
                "auto" => {
                    root.insert("tool_choice".to_string(), json!("auto"));
                }
                "any" => {
                    root.insert("tool_choice".to_string(), json!("required"));
                }
                "tool" => {
                    if let Some(name) = tc.get("name").and_then(|v| v.as_str()) {
                        root.insert(
                            "tool_choice".to_string(),
                            json!({"type": "function", "function": { "name": name }}),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    Value::Object(root)
}

fn encode_anthropic_request(req: &CanonicalRequest, upstream_model: &str) -> Value {
    let mut root = Map::new();
    root.insert("model".to_string(), json!(upstream_model));
    root.insert(
        "max_tokens".to_string(),
        json!(req.max_tokens.unwrap_or(4096)),
    );
    root.insert("stream".to_string(), json!(req.stream));

    if !req.system_parts.is_empty() {
        root.insert("system".to_string(), json!(req.system_parts.join("\n\n")));
    }

    let mut messages: Vec<Value> = Vec::new();
    for msg in &req.messages {
        let anth_role = match msg.role {
            CanonicalRole::Assistant => "assistant",
            CanonicalRole::User | CanonicalRole::Tool => "user",
        };
        let mut blocks = Vec::new();
        for p in &msg.parts {
            match p {
                CanonicalPart::Text(t) => blocks.push(json!({ "type": "text", "text": t })),
                CanonicalPart::Thinking { text, signature } => {
                    let mut b = json!({ "type": "thinking", "thinking": text });
                    if let Some(sig) = signature {
                        b["signature"] = json!(sig);
                    }
                    blocks.push(b);
                }
                CanonicalPart::ImageBase64 { media_type, data } => {
                    blocks.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": media_type,
                            "data": data,
                        }
                    }));
                }
                CanonicalPart::ImageUrl(url) => {
                    blocks.push(json!({
                        "type": "image",
                        "source": { "type": "url", "url": url }
                    }));
                }
                CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments,
                } => {
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": arguments,
                    }));
                }
                CanonicalPart::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                    ..
                } => {
                    blocks.push(json!({
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "content": content,
                        "is_error": is_error,
                    }));
                }
            }
        }

        if blocks.is_empty() {
            continue;
        }
        // Anthropic 要求 user / assistant 严格交替，合并相邻同角色块
        if let Some(last) = messages.last_mut() {
            if last.get("role").and_then(|v| v.as_str()) == Some(anth_role) {
                if let Some(arr) = last.get_mut("content").and_then(|v| v.as_array_mut()) {
                    arr.extend(blocks);
                    continue;
                }
            }
        }
        messages.push(json!({ "role": anth_role, "content": blocks }));
    }
    root.insert("messages".to_string(), Value::Array(messages));

    if !req.tools.is_empty() {
        let anth_tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description.clone().unwrap_or_default(),
                    "input_schema": t.parameters,
                })
            })
            .collect();
        root.insert("tools".to_string(), Value::Array(anth_tools));
    }
    if let Some(temp) = req.temperature {
        root.insert("temperature".to_string(), json!(temp));
    }
    if let Some(top_p) = req.top_p {
        root.insert("top_p".to_string(), json!(top_p));
    }
    if !req.stop_sequences.is_empty() {
        root.insert("stop_sequences".to_string(), json!(req.stop_sequences));
    }
    if let Some(th) = &req.thinking {
        root.insert("thinking".to_string(), th.clone());
    }

    Value::Object(root)
}

fn encode_openai_responses_request(req: &CanonicalRequest, upstream_model: &str) -> Value {
    let mut input: Vec<Value> = Vec::new();

    for msg in &req.messages {
        match msg.role {
            CanonicalRole::Tool => {
                for p in &msg.parts {
                    if let CanonicalPart::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } = p
                    {
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": tool_use_id,
                            "output": content,
                        }));
                    }
                }
            }
            CanonicalRole::User => {
                let mut content_parts = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => {
                            input.push(json!({
                                "type": "function_call_output",
                                "call_id": tool_use_id,
                                "output": content,
                            }));
                        }
                        CanonicalPart::Text(t) => {
                            content_parts.push(json!({ "type": "input_text", "text": t }));
                        }
                        CanonicalPart::ImageBase64 { media_type, data } => {
                            content_parts.push(json!({
                                "type": "input_image",
                                "image_url": format!("data:{};base64,{}", media_type, data),
                            }));
                        }
                        CanonicalPart::ImageUrl(url) => {
                            content_parts.push(json!({
                                "type": "input_image",
                                "image_url": url,
                            }));
                        }
                        _ => {}
                    }
                }
                if !content_parts.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": content_parts,
                    }));
                }
            }
            CanonicalRole::Assistant => {
                let mut text_buf = String::new();
                let mut tool_calls = Vec::new();
                for p in &msg.parts {
                    match p {
                        CanonicalPart::Text(t) => text_buf.push_str(t),
                        CanonicalPart::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            tool_calls.push(json!({
                                "type": "function_call",
                                "call_id": id,
                                "name": name,
                                "arguments": serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_string()),
                            }));
                        }
                        _ => {}
                    }
                }
                if !text_buf.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": text_buf }],
                    }));
                }
                for tc in tool_calls {
                    input.push(tc);
                }
            }
        }
    }

    let mut root = Map::new();
    root.insert("model".to_string(), json!(upstream_model));
    root.insert("input".to_string(), Value::Array(input));
    root.insert("stream".to_string(), json!(req.stream));

    if !req.system_parts.is_empty() {
        root.insert(
            "instructions".to_string(),
            json!(req.system_parts.join("\n\n")),
        );
    }
    if !req.tools.is_empty() {
        let resp_tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                let mut tool_obj = json!({
                    "type": "function",
                    "name": t.name,
                    "parameters": t.parameters,
                });
                if let Some(desc) = &t.description {
                    tool_obj["description"] = json!(desc);
                }
                tool_obj
            })
            .collect();
        root.insert("tools".to_string(), Value::Array(resp_tools));
    }
    if let Some(tc) = &req.tool_choice {
        root.insert("tool_choice".to_string(), tc.clone());
    }
    if let Some(max_tok) = req.max_tokens {
        root.insert("max_output_tokens".to_string(), json!(max_tok));
    }
    if let Some(temp) = req.temperature {
        root.insert("temperature".to_string(), json!(temp));
    }
    if let Some(top_p) = req.top_p {
        root.insert("top_p".to_string(), json!(top_p));
    }

    Value::Object(root)
}

// ---------------------------------------------------------------------------
// Response Decoders
// ---------------------------------------------------------------------------

fn decode_gemini_response(val: &Value, client_model: &str) -> CanonicalResponse {
    let mut parts = Vec::new();
    let mut has_tool_call = false;
    let cand = val
        .get("candidates")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first());

    if let Some(raw_parts) = cand
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(|v| v.as_array())
    {
        for p in raw_parts {
            if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                if p.get("thought").and_then(|v| v.as_bool()).unwrap_or(false) {
                    parts.push(CanonicalPart::Thinking {
                        text: t.to_string(),
                        signature: p
                            .get("thoughtSignature")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                    });
                } else {
                    parts.push(CanonicalPart::Text(t.to_string()));
                }
            } else if let Some(fc) = p.get("functionCall") {
                has_tool_call = true;
                let name = fc
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                let id = format!("call_{}", &Uuid::new_v4().simple().to_string()[..12]);
                parts.push(CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments: args,
                });
            }
        }
    }

    let raw_finish = cand
        .and_then(|c| c.get("finishReason"))
        .and_then(|v| v.as_str());
    let usage = val.get("usageMetadata");
    let input_tokens = usage
        .and_then(|u| u.get("promptTokenCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|u| u.get("candidatesTokenCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_read = usage
        .and_then(|u| u.get("cachedContentTokenCount"))
        .and_then(|v| v.as_u64());

    CanonicalResponse {
        id: val
            .get("responseId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("msg_{}", &Uuid::new_v4().simple().to_string()[..16])),
        model: client_model.to_string(),
        parts,
        finish_reason: normalize_finish_reason_from_gemini(raw_finish, has_tool_call),
        input_tokens,
        output_tokens,
        cache_read_tokens: cache_read,
    }
}

fn decode_openai_chat_response(val: &Value, client_model: &str) -> CanonicalResponse {
    let mut parts = Vec::new();
    let choice = val
        .get("choices")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first());
    let msg = choice.and_then(|c| c.get("message"));

    if let Some(m) = msg {
        if let Some(reasoning) = m
            .get("reasoning_content")
            .or_else(|| m.get("reasoning"))
            .and_then(|v| v.as_str())
        {
            if !reasoning.is_empty() {
                parts.push(CanonicalPart::Thinking {
                    text: reasoning.to_string(),
                    signature: None,
                });
            }
        }
        if let Some(text) = m.get("content").and_then(|v| v.as_str()) {
            if !text.is_empty() {
                parts.push(CanonicalPart::Text(text.to_string()));
            }
        }
        if let Some(tcs) = m.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in tcs {
                let id = tc
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| {
                        format!("call_{}", &Uuid::new_v4().simple().to_string()[..12])
                    });
                let name = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let args = tc
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .map(|raw| match raw {
                        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
                        other => other.clone(),
                    })
                    .unwrap_or_else(|| json!({}));
                parts.push(CanonicalPart::ToolCall {
                    id,
                    name,
                    arguments: args,
                });
            }
        }
    }

    let raw_finish = choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(|v| v.as_str());
    let usage = val.get("usage");

    CanonicalResponse {
        id: val
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("msg_{}", &Uuid::new_v4().simple().to_string()[..16])),
        model: client_model.to_string(),
        parts,
        finish_reason: normalize_finish_reason_from_openai(raw_finish),
        input_tokens: usage
            .and_then(|u| u.get("prompt_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        output_tokens: usage
            .and_then(|u| u.get("completion_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cache_read_tokens: usage
            .and_then(|u| u.get("prompt_tokens_details"))
            .and_then(|d| d.get("cached_tokens"))
            .and_then(|v| v.as_u64()),
    }
}

fn decode_anthropic_response(val: &Value, client_model: &str) -> CanonicalResponse {
    let mut parts = Vec::new();
    if let Some(content) = val.get("content").and_then(|v| v.as_array()) {
        for block in content {
            match block.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                "thinking" => {
                    if let Some(t) = block.get("thinking").and_then(|v| v.as_str()) {
                        parts.push(CanonicalPart::Thinking {
                            text: t.to_string(),
                            signature: block
                                .get("signature")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                        });
                    }
                }
                "text" => {
                    if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                        parts.push(CanonicalPart::Text(t.to_string()));
                    }
                }
                "tool_use" => {
                    parts.push(CanonicalPart::ToolCall {
                        id: block
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        name: block
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool")
                            .to_string(),
                        arguments: block.get("input").cloned().unwrap_or_else(|| json!({})),
                    });
                }
                _ => {}
            }
        }
    }

    let usage = val.get("usage");
    CanonicalResponse {
        id: val
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("msg_{}", &Uuid::new_v4().simple().to_string()[..16])),
        model: client_model.to_string(),
        parts,
        finish_reason: normalize_finish_reason_from_anthropic(
            val.get("stop_reason").and_then(|v| v.as_str()),
        ),
        input_tokens: usage
            .and_then(|u| u.get("input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        output_tokens: usage
            .and_then(|u| u.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cache_read_tokens: usage
            .and_then(|u| u.get("cache_read_input_tokens"))
            .and_then(|v| v.as_u64()),
    }
}

fn decode_openai_responses_response(val: &Value, client_model: &str) -> CanonicalResponse {
    let mut parts = Vec::new();
    let mut has_tool_call = false;

    if let Some(output) = val.get("output").and_then(|v| v.as_array()) {
        for item in output {
            match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                "reasoning" => {
                    if let Some(summary) = item.get("summary").and_then(|v| v.as_array()) {
                        let thought = summary
                            .iter()
                            .filter_map(|s| s.get("text").and_then(|t| t.as_str()))
                            .collect::<Vec<_>>()
                            .join("\n");
                        if !thought.is_empty() {
                            parts.push(CanonicalPart::Thinking {
                                text: thought,
                                signature: None,
                            });
                        }
                    }
                }
                "message" => {
                    if let Some(content) = item.get("content").and_then(|v| v.as_array()) {
                        for c in content {
                            let ctype = c.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            if ctype == "output_text" || ctype == "text" {
                                if let Some(t) = c.get("text").and_then(|v| v.as_str()) {
                                    parts.push(CanonicalPart::Text(t.to_string()));
                                }
                            }
                        }
                    }
                }
                "function_call" => {
                    has_tool_call = true;
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let arguments = match item.get("arguments") {
                        Some(Value::String(s)) => {
                            serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                        }
                        Some(v) if !v.is_null() => v.clone(),
                        _ => json!({}),
                    };
                    parts.push(CanonicalPart::ToolCall {
                        id: call_id,
                        name,
                        arguments,
                    });
                }
                _ => {}
            }
        }
    }

    if !parts.iter().any(|p| matches!(p, CanonicalPart::Text(_))) {
        if let Some(ot) = val.get("output_text").and_then(|v| v.as_str()) {
            if !ot.is_empty() {
                parts.push(CanonicalPart::Text(ot.to_string()));
            }
        }
    }

    let status_str = val
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("completed");
    let finish_reason = if has_tool_call {
        "tool_calls".to_string()
    } else if status_str == "incomplete" {
        "length".to_string()
    } else {
        "stop".to_string()
    };

    let usage = val.get("usage");
    CanonicalResponse {
        id: val
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("resp_{}", &Uuid::new_v4().simple().to_string()[..16])),
        model: client_model.to_string(),
        parts,
        finish_reason,
        input_tokens: usage
            .and_then(|u| u.get("input_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        output_tokens: usage
            .and_then(|u| u.get("output_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cache_read_tokens: usage
            .and_then(|u| u.get("input_tokens_details"))
            .and_then(|d| d.get("cached_tokens"))
            .and_then(|v| v.as_u64()),
    }
}

// ---------------------------------------------------------------------------
// Response Encoders
// ---------------------------------------------------------------------------

fn encode_anthropic_response(resp: &CanonicalResponse) -> Value {
    let mut content: Vec<Value> = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking { text, signature } => {
                if !text.is_empty() {
                    let mut b = json!({ "type": "thinking", "thinking": text });
                    if let Some(sig) = signature {
                        b["signature"] = json!(sig);
                    }
                    content.push(b);
                }
            }
            CanonicalPart::Text(t) => {
                content.push(json!({ "type": "text", "text": t }));
            }
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
            } => {
                content.push(json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": arguments,
                }));
            }
            _ => {}
        }
    }
    if content.is_empty() {
        content.push(json!({ "type": "text", "text": "" }));
    }

    let mut usage = json!({
        "input_tokens": resp.input_tokens,
        "output_tokens": resp.output_tokens,
    });
    if let Some(cache) = resp.cache_read_tokens {
        usage["cache_read_input_tokens"] = json!(cache);
    }

    json!({
        "id": resp.id,
        "type": "message",
        "role": "assistant",
        "model": resp.model,
        "content": content,
        "stop_reason": finish_reason_to_anthropic(&resp.finish_reason),
        "stop_sequence": Value::Null,
        "usage": usage,
    })
}

fn encode_openai_chat_response(resp: &CanonicalResponse) -> Value {
    let mut text = String::new();
    let mut thinking = String::new();
    let mut tool_calls = Vec::new();

    for p in &resp.parts {
        match p {
            CanonicalPart::Text(t) => text.push_str(t),
            CanonicalPart::Thinking { text: th, .. } => thinking.push_str(th),
            CanonicalPart::ToolCall {
                id,
                name,
                arguments,
            } => {
                tool_calls.push(json!({
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_string()),
                    }
                }));
            }
            _ => {}
        }
    }

    let mut msg = Map::new();
    msg.insert("role".to_string(), json!("assistant"));
    if !text.is_empty() || tool_calls.is_empty() {
        msg.insert("content".to_string(), json!(text));
    } else {
        msg.insert("content".to_string(), Value::Null);
    }
    if !thinking.is_empty() {
        msg.insert("reasoning_content".to_string(), json!(thinking));
    }
    if !tool_calls.is_empty() {
        msg.insert("tool_calls".to_string(), Value::Array(tool_calls));
    }

    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    json!({
        "id": resp.id,
        "object": "chat.completion",
        "created": created,
        "model": resp.model,
        "choices": [{
            "index": 0,
            "message": Value::Object(msg),
            "finish_reason": finish_reason_to_openai(&resp.finish_reason),
        }],
        "usage": {
            "prompt_tokens": resp.input_tokens,
            "completion_tokens": resp.output_tokens,
            "total_tokens": resp.input_tokens + resp.output_tokens,
        }
    })
}

fn encode_gemini_response(resp: &CanonicalResponse) -> Value {
    let mut gem_parts = Vec::new();
    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking { text, signature } => {
                let mut gp = json!({ "text": text, "thought": true });
                if let Some(sig) = signature {
                    gp["thoughtSignature"] = json!(sig);
                }
                gem_parts.push(gp);
            }
            CanonicalPart::Text(t) => {
                gem_parts.push(json!({ "text": t }));
            }
            CanonicalPart::ToolCall {
                name, arguments, ..
            } => {
                gem_parts.push(json!({
                    "functionCall": { "name": name, "args": arguments }
                }));
            }
            _ => {}
        }
    }

    json!({
        "candidates": [{
            "content": { "role": "model", "parts": gem_parts },
            "finishReason": finish_reason_to_gemini(&resp.finish_reason),
            "index": 0,
        }],
        "usageMetadata": {
            "promptTokenCount": resp.input_tokens,
            "candidatesTokenCount": resp.output_tokens,
            "totalTokenCount": resp.input_tokens + resp.output_tokens,
        }
    })
}

fn encode_openai_responses_response(resp: &CanonicalResponse) -> Value {
    let mut output: Vec<Value> = Vec::new();
    let mut reasoning_buf = String::new();
    let mut text_buf = String::new();

    for p in &resp.parts {
        match p {
            CanonicalPart::Thinking { text, .. } => reasoning_buf.push_str(text),
            CanonicalPart::Text(t) => text_buf.push_str(t),
            _ => {}
        }
    }

    if !reasoning_buf.is_empty() {
        output.push(json!({
            "type": "reasoning",
            "id": format!("rs_{}", &Uuid::new_v4().simple().to_string()[..12]),
            "summary": [{ "type": "summary_text", "text": reasoning_buf }],
        }));
    }

    if !text_buf.is_empty()
        || resp
            .parts
            .iter()
            .all(|p| !matches!(p, CanonicalPart::ToolCall { .. }))
    {
        output.push(json!({
            "type": "message",
            "id": format!("msg_{}", &Uuid::new_v4().simple().to_string()[..12]),
            "status": "completed",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": text_buf,
                "annotations": [],
            }],
        }));
    }

    for p in &resp.parts {
        if let CanonicalPart::ToolCall {
            id,
            name,
            arguments,
        } = p
        {
            let call_id = if id.is_empty() {
                format!("call_{}", &Uuid::new_v4().simple().to_string()[..12])
            } else {
                id.clone()
            };
            output.push(json!({
                "type": "function_call",
                "id": format!("fc_{}", &Uuid::new_v4().simple().to_string()[..12]),
                "call_id": call_id,
                "name": name,
                "arguments": serde_json::to_string(arguments).unwrap_or_else(|_| "{}".to_string()),
                "status": "completed",
            }));
        }
    }

    let created_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let resp_id = if resp.id.starts_with("resp_") {
        resp.id.clone()
    } else {
        format!("resp_{}", &Uuid::new_v4().simple().to_string()[..16])
    };
    let status = if resp.finish_reason == "length" {
        "incomplete"
    } else {
        "completed"
    };

    json!({
        "id": resp_id,
        "object": "response",
        "created_at": created_at,
        "status": status,
        "model": resp.model,
        "output": output,
        "output_text": text_buf,
        "usage": {
            "input_tokens": resp.input_tokens,
            "output_tokens": resp.output_tokens,
            "total_tokens": resp.input_tokens + resp.output_tokens,
        }
    })
}

// ---------------------------------------------------------------------------
// Streaming SSE Transcoder
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum StreamDelta {
    Thinking(String),
    Text(String),
    ToolCallComplete {
        id: String,
        name: String,
        arguments: Value,
    },
    ToolCallPartial {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        args_delta: String,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: Option<u64>,
    },
    Finish {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveBlockKind {
    None,
    Thinking,
    Text,
    ToolUse,
}

struct ActiveResponsesTool {
    item_id: String,
    call_id: String,
    name: String,
    args_buf: String,
    output_index: usize,
}

struct StreamTranscoder {
    incoming: ExternalProtocol,
    upstream: ExternalProtocol,
    client_model: String,
    msg_id: String,
    resp_id: String,
    resp_text_item_id: String,
    started: bool,
    finished: bool,
    block_kind: ActiveBlockKind,
    block_index: usize,
    active_tool_index: Option<usize>,
    finish_reason: String,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: Option<u64>,
    saw_tool_call: bool,
    emitted_tool_ids: HashSet<String>,
    resp_text_started: bool,
    resp_text_output_index: usize,
    resp_text_buf: String,
    resp_reasoning_buf: String,
    resp_output_index: usize,
    resp_completed_tools: Vec<Value>,
    resp_active_tool: Option<(usize, ActiveResponsesTool)>,
    resp_upstream_item_indices: HashMap<String, usize>,
}

impl StreamTranscoder {
    fn new(incoming: ExternalProtocol, upstream: ExternalProtocol, client_model: String) -> Self {
        let uid = Uuid::new_v4().simple().to_string();
        Self {
            incoming,
            upstream,
            client_model,
            msg_id: format!("msg_{}", &uid[..16]),
            resp_id: format!("resp_{}", &uid[..16]),
            resp_text_item_id: format!("msg_{}", &uid[16..28]),
            started: false,
            finished: false,
            block_kind: ActiveBlockKind::None,
            block_index: 0,
            active_tool_index: None,
            finish_reason: "stop".to_string(),
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: None,
            saw_tool_call: false,
            emitted_tool_ids: HashSet::new(),
            resp_text_started: false,
            resp_text_output_index: 0,
            resp_text_buf: String::new(),
            resp_reasoning_buf: String::new(),
            resp_output_index: 0,
            resp_completed_tools: Vec::new(),
            resp_active_tool: None,
            resp_upstream_item_indices: HashMap::new(),
        }
    }

    fn process_line(&mut self, line: &str) -> Vec<Bytes> {
        let trimmed = line.trim();
        if !trimmed.starts_with("data:") {
            return Vec::new();
        }
        let payload = trimmed.strip_prefix("data:").unwrap_or("").trim();
        if payload.is_empty() {
            return Vec::new();
        }
        if payload == "[DONE]" {
            return self.finalize();
        }
        let Ok(val) = serde_json::from_str::<Value>(payload) else {
            return Vec::new();
        };

        let deltas = match self.upstream {
            ExternalProtocol::Gemini => self.parse_gemini_sse(&val),
            ExternalProtocol::OpenaiChat => self.parse_openai_sse(&val),
            ExternalProtocol::Anthropic => self.parse_anthropic_sse(&val),
            ExternalProtocol::OpenaiResponses => self.parse_openai_responses_sse(&val),
        };

        let mut out = Vec::new();
        for delta in deltas {
            self.encode_delta(delta, &mut out);
        }
        out
    }

    fn finalize(&mut self) -> Vec<Bytes> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        let mut out = Vec::new();

        match self.incoming {
            ExternalProtocol::Anthropic => {
                if !self.started {
                    self.emit_anthropic_message_start(&mut out);
                }
                self.close_anthropic_block(&mut out);
                let stop_reason = if self.saw_tool_call && self.finish_reason == "stop" {
                    "tool_use"
                } else {
                    finish_reason_to_anthropic(&self.finish_reason)
                };
                out.push(sse_event(
                    "message_delta",
                    &json!({
                        "type": "message_delta",
                        "delta": { "stop_reason": stop_reason, "stop_sequence": Value::Null },
                        "usage": { "output_tokens": self.output_tokens },
                    }),
                ));
                out.push(sse_event(
                    "message_stop",
                    &json!({ "type": "message_stop" }),
                ));
            }
            ExternalProtocol::OpenaiChat => {
                let reason = if self.saw_tool_call && self.finish_reason == "stop" {
                    "tool_calls"
                } else {
                    finish_reason_to_openai(&self.finish_reason)
                };
                out.push(sse_data(&json!({
                    "id": self.msg_id,
                    "object": "chat.completion.chunk",
                    "model": self.client_model,
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": reason,
                    }]
                })));
                out.push(Bytes::from("data: [DONE]\n\n"));
            }
            ExternalProtocol::Gemini => {
                out.push(sse_data(&json!({
                    "candidates": [{
                        "content": { "role": "model", "parts": [] },
                        "finishReason": finish_reason_to_gemini(&self.finish_reason),
                        "index": 0,
                    }]
                })));
            }
            ExternalProtocol::OpenaiResponses => {
                if !self.started {
                    self.emit_responses_start(&mut out);
                }
                self.close_responses_text_item(&mut out);
                self.close_responses_active_tool(&mut out);
                let completed_payload = self.build_responses_completed_payload();
                out.push(sse_event("response.completed", &completed_payload));
            }
        }

        out
    }

    fn parse_gemini_sse(&mut self, val: &Value) -> Vec<StreamDelta> {
        let mut deltas = Vec::new();
        if let Some(usage) = val.get("usageMetadata") {
            let input_tokens = usage
                .get("promptTokenCount")
                .and_then(|v| v.as_u64())
                .unwrap_or(self.input_tokens);
            let output_tokens = usage
                .get("candidatesTokenCount")
                .and_then(|v| v.as_u64())
                .unwrap_or(self.output_tokens);
            let cache_read_tokens = usage
                .get("cachedContentTokenCount")
                .and_then(|v| v.as_u64());
            deltas.push(StreamDelta::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
            });
        }

        if let Some(cand) = val
            .get("candidates")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
        {
            if let Some(parts) = cand
                .get("content")
                .and_then(|c| c.get("parts"))
                .and_then(|v| v.as_array())
            {
                for p in parts {
                    if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                        if !t.is_empty() {
                            if p.get("thought").and_then(|v| v.as_bool()).unwrap_or(false) {
                                deltas.push(StreamDelta::Thinking(t.to_string()));
                            } else {
                                deltas.push(StreamDelta::Text(t.to_string()));
                            }
                        }
                    } else if let Some(fc) = p.get("functionCall") {
                        self.saw_tool_call = true;
                        let name = fc
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("tool")
                            .to_string();
                        let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                        let id = format!("call_{}", &Uuid::new_v4().simple().to_string()[..12]);
                        deltas.push(StreamDelta::ToolCallComplete {
                            id,
                            name,
                            arguments: args,
                        });
                    }
                }
            }

            if let Some(fr) = cand.get("finishReason").and_then(|v| v.as_str()) {
                deltas.push(StreamDelta::Finish {
                    reason: normalize_finish_reason_from_gemini(Some(fr), self.saw_tool_call),
                });
            }
        }
        deltas
    }

    fn parse_openai_sse(&mut self, val: &Value) -> Vec<StreamDelta> {
        let mut deltas = Vec::new();
        if let Some(usage) = val.get("usage").filter(|u| !u.is_null()) {
            deltas.push(StreamDelta::Usage {
                input_tokens: usage
                    .get("prompt_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(self.input_tokens),
                output_tokens: usage
                    .get("completion_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(self.output_tokens),
                cache_read_tokens: None,
            });
        }

        if let Some(choice) = val
            .get("choices")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
        {
            if let Some(delta) = choice.get("delta") {
                if let Some(th) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(|v| v.as_str())
                {
                    if !th.is_empty() {
                        deltas.push(StreamDelta::Thinking(th.to_string()));
                    }
                }
                if let Some(t) = delta.get("content").and_then(|v| v.as_str()) {
                    if !t.is_empty() {
                        deltas.push(StreamDelta::Text(t.to_string()));
                    }
                }
                if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                    self.saw_tool_call = true;
                    for tc in tcs {
                        let index = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                        let id = tc.get("id").and_then(|v| v.as_str()).map(|s| s.to_string());
                        let name = tc
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let args_delta = tc
                            .get("function")
                            .and_then(|f| f.get("arguments"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        deltas.push(StreamDelta::ToolCallPartial {
                            index,
                            id,
                            name,
                            args_delta,
                        });
                    }
                }
            }
            if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                deltas.push(StreamDelta::Finish {
                    reason: normalize_finish_reason_from_openai(Some(fr)),
                });
            }
        }
        deltas
    }

    fn parse_anthropic_sse(&mut self, val: &Value) -> Vec<StreamDelta> {
        let mut deltas = Vec::new();
        let etype = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match etype {
            "message_start" => {
                if let Some(usage) = val.get("message").and_then(|m| m.get("usage")) {
                    deltas.push(StreamDelta::Usage {
                        input_tokens: usage
                            .get("input_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0),
                        output_tokens: usage
                            .get("output_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0),
                        cache_read_tokens: usage
                            .get("cache_read_input_tokens")
                            .and_then(|v| v.as_u64()),
                    });
                }
            }
            "content_block_start" => {
                let index = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                if let Some(cb) = val.get("content_block") {
                    if cb.get("type").and_then(|v| v.as_str()) == Some("tool_use") {
                        self.saw_tool_call = true;
                        deltas.push(StreamDelta::ToolCallPartial {
                            index,
                            id: cb.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()),
                            name: cb
                                .get("name")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                            args_delta: String::new(),
                        });
                    }
                }
            }
            "content_block_delta" => {
                let index = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                if let Some(d) = val.get("delta") {
                    match d.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                        "text_delta" => {
                            if let Some(t) = d.get("text").and_then(|v| v.as_str()) {
                                deltas.push(StreamDelta::Text(t.to_string()));
                            }
                        }
                        "thinking_delta" => {
                            if let Some(t) = d.get("thinking").and_then(|v| v.as_str()) {
                                deltas.push(StreamDelta::Thinking(t.to_string()));
                            }
                        }
                        "input_json_delta" => {
                            if let Some(pj) = d.get("partial_json").and_then(|v| v.as_str()) {
                                deltas.push(StreamDelta::ToolCallPartial {
                                    index,
                                    id: None,
                                    name: None,
                                    args_delta: pj.to_string(),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "message_delta" => {
                if let Some(u) = val.get("usage") {
                    deltas.push(StreamDelta::Usage {
                        input_tokens: self.input_tokens,
                        output_tokens: u
                            .get("output_tokens")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(self.output_tokens),
                        cache_read_tokens: self.cache_read_tokens,
                    });
                }
                if let Some(sr) = val
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(|v| v.as_str())
                {
                    deltas.push(StreamDelta::Finish {
                        reason: normalize_finish_reason_from_anthropic(Some(sr)),
                    });
                }
            }
            "message_stop" => {
                deltas.push(StreamDelta::Finish {
                    reason: self.finish_reason.clone(),
                });
            }
            _ => {}
        }
        deltas
    }

    fn parse_openai_responses_sse(&mut self, val: &Value) -> Vec<StreamDelta> {
        let mut deltas = Vec::new();
        let etype = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match etype {
            "response.output_text.delta" => {
                if let Some(d) = val.get("delta").and_then(|v| v.as_str()) {
                    if !d.is_empty() {
                        deltas.push(StreamDelta::Text(d.to_string()));
                    }
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(d) = val.get("delta").and_then(|v| v.as_str()) {
                    if !d.is_empty() {
                        deltas.push(StreamDelta::Thinking(d.to_string()));
                    }
                }
            }
            "response.output_item.added" => {
                if let Some(item) = val.get("item") {
                    if item.get("type").and_then(|v| v.as_str()) == Some("function_call") {
                        self.saw_tool_call = true;
                        let item_id = item
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let index =
                            if let Some(oi) = val.get("output_index").and_then(|v| v.as_u64()) {
                                oi as usize
                            } else {
                                self.resp_upstream_item_indices.len()
                            };
                        if !item_id.is_empty() {
                            self.resp_upstream_item_indices.insert(item_id, index);
                        }
                        let call_id = item
                            .get("call_id")
                            .or_else(|| item.get("id"))
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let name = item
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        let initial_args = item
                            .get("arguments")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        deltas.push(StreamDelta::ToolCallPartial {
                            index,
                            id: call_id,
                            name,
                            args_delta: initial_args,
                        });
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                self.saw_tool_call = true;
                let item_id = val.get("item_id").and_then(|v| v.as_str()).unwrap_or("");
                let index = val
                    .get("output_index")
                    .and_then(|v| v.as_u64())
                    .map(|n| n as usize)
                    .or_else(|| self.resp_upstream_item_indices.get(item_id).copied())
                    .unwrap_or(0);
                if let Some(d) = val.get("delta").and_then(|v| v.as_str()) {
                    if !d.is_empty() {
                        deltas.push(StreamDelta::ToolCallPartial {
                            index,
                            id: None,
                            name: None,
                            args_delta: d.to_string(),
                        });
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                if let Some(resp) = val.get("response") {
                    if let Some(usage) = resp.get("usage") {
                        deltas.push(StreamDelta::Usage {
                            input_tokens: usage
                                .get("input_tokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(self.input_tokens),
                            output_tokens: usage
                                .get("output_tokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(self.output_tokens),
                            cache_read_tokens: usage
                                .get("input_tokens_details")
                                .and_then(|d| d.get("cached_tokens"))
                                .and_then(|v| v.as_u64()),
                        });
                    }
                }
                let reason = if etype == "response.incomplete" {
                    "length".to_string()
                } else if self.saw_tool_call {
                    "tool_calls".to_string()
                } else {
                    "stop".to_string()
                };
                deltas.push(StreamDelta::Finish { reason });
            }
            _ => {}
        }
        deltas
    }

    fn emit_responses_start(&mut self, out: &mut Vec<Bytes>) {
        if self.started {
            return;
        }
        self.started = true;
        let created = json!({
            "type": "response.created",
            "response": {
                "id": self.resp_id,
                "object": "response",
                "status": "in_progress",
                "model": self.client_model,
                "output": [],
            }
        });
        let in_progress = json!({
            "type": "response.in_progress",
            "response": {
                "id": self.resp_id,
                "object": "response",
                "status": "in_progress",
                "model": self.client_model,
                "output": [],
            }
        });
        out.push(sse_event("response.created", &created));
        out.push(sse_event("response.in_progress", &in_progress));
    }

    fn ensure_responses_text_open(&mut self, out: &mut Vec<Bytes>) {
        if self.resp_text_started {
            return;
        }
        self.close_responses_active_tool(out);
        self.resp_text_started = true;
        self.resp_text_output_index = self.resp_output_index;
        self.resp_output_index += 1;
        out.push(sse_event(
            "response.output_item.added",
            &json!({
                "type": "response.output_item.added",
                "output_index": self.resp_text_output_index,
                "item": {
                    "id": self.resp_text_item_id,
                    "type": "message",
                    "status": "in_progress",
                    "role": "assistant",
                    "content": [],
                }
            }),
        ));
        out.push(sse_event(
            "response.content_part.added",
            &json!({
                "type": "response.content_part.added",
                "item_id": self.resp_text_item_id,
                "output_index": self.resp_text_output_index,
                "content_index": 0,
                "part": { "type": "output_text", "text": "", "annotations": [] }
            }),
        ));
    }

    fn close_responses_text_item(&mut self, out: &mut Vec<Bytes>) {
        if !self.resp_text_started {
            return;
        }
        self.resp_text_started = false;
        let idx = self.resp_text_output_index;
        out.push(sse_event(
            "response.output_text.done",
            &json!({
                "type": "response.output_text.done",
                "item_id": self.resp_text_item_id,
                "output_index": idx,
                "content_index": 0,
                "text": self.resp_text_buf,
            }),
        ));
        out.push(sse_event(
            "response.content_part.done",
            &json!({
                "type": "response.content_part.done",
                "item_id": self.resp_text_item_id,
                "output_index": idx,
                "content_index": 0,
                "part": { "type": "output_text", "text": self.resp_text_buf, "annotations": [] }
            }),
        ));
        out.push(sse_event(
            "response.output_item.done",
            &json!({
                "type": "response.output_item.done",
                "output_index": idx,
                "item": {
                    "id": self.resp_text_item_id,
                    "type": "message",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": self.resp_text_buf, "annotations": [] }],
                }
            }),
        ));
    }

    fn close_responses_active_tool(&mut self, out: &mut Vec<Bytes>) {
        let Some((_key, tool)) = self.resp_active_tool.take() else {
            return;
        };
        let final_args = if tool.args_buf.is_empty() {
            "{}".to_string()
        } else {
            tool.args_buf
        };
        out.push(sse_event(
            "response.function_call_arguments.done",
            &json!({
                "type": "response.function_call_arguments.done",
                "item_id": tool.item_id,
                "output_index": tool.output_index,
                "arguments": final_args,
            }),
        ));
        let done_item = json!({
            "id": tool.item_id,
            "type": "function_call",
            "status": "completed",
            "call_id": tool.call_id,
            "name": tool.name,
            "arguments": final_args,
        });
        out.push(sse_event(
            "response.output_item.done",
            &json!({
                "type": "response.output_item.done",
                "output_index": tool.output_index,
                "item": done_item,
            }),
        ));
        self.resp_completed_tools.push(done_item);
    }

    fn build_responses_completed_payload(&self) -> Value {
        let mut output: Vec<Value> = Vec::new();
        if !self.resp_reasoning_buf.is_empty() {
            output.push(json!({
                "type": "reasoning",
                "id": format!("rs_{}", &self.resp_id[5.min(self.resp_id.len())..]),
                "summary": [{ "type": "summary_text", "text": self.resp_reasoning_buf }],
            }));
        }
        if !self.resp_text_buf.is_empty() || self.resp_completed_tools.is_empty() {
            output.push(json!({
                "id": self.resp_text_item_id,
                "type": "message",
                "status": "completed",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": self.resp_text_buf,
                    "annotations": [],
                }],
            }));
        }
        for tc in &self.resp_completed_tools {
            output.push(tc.clone());
        }
        let status = if self.finish_reason == "length" {
            "incomplete"
        } else {
            "completed"
        };
        json!({
            "type": "response.completed",
            "response": {
                "id": self.resp_id,
                "object": "response",
                "status": status,
                "model": self.client_model,
                "output": output,
                "output_text": self.resp_text_buf,
                "usage": {
                    "input_tokens": self.input_tokens,
                    "output_tokens": self.output_tokens,
                    "total_tokens": self.input_tokens + self.output_tokens,
                }
            }
        })
    }

    fn emit_anthropic_message_start(&mut self, out: &mut Vec<Bytes>) {
        if self.started {
            return;
        }
        self.started = true;
        let mut usage = json!({
            "input_tokens": self.input_tokens,
            "output_tokens": 0,
        });
        if let Some(cache) = self.cache_read_tokens {
            usage["cache_read_input_tokens"] = json!(cache);
        }
        out.push(sse_event(
            "message_start",
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.msg_id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.client_model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": usage,
                }
            }),
        ));
    }

    fn close_anthropic_block(&mut self, out: &mut Vec<Bytes>) {
        if self.block_kind == ActiveBlockKind::None {
            return;
        }
        out.push(sse_event(
            "content_block_stop",
            &json!({
                "type": "content_block_stop",
                "index": self.block_index,
            }),
        ));
        self.block_index += 1;
        self.block_kind = ActiveBlockKind::None;
        self.active_tool_index = None;
    }

    fn encode_delta(&mut self, delta: StreamDelta, out: &mut Vec<Bytes>) {
        match delta {
            StreamDelta::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
            } => {
                self.input_tokens = input_tokens;
                self.output_tokens = output_tokens;
                if cache_read_tokens.is_some() {
                    self.cache_read_tokens = cache_read_tokens;
                }
                return;
            }
            StreamDelta::Finish { reason } => {
                self.finish_reason = reason;
                return;
            }
            _ => {}
        }

        match self.incoming {
            ExternalProtocol::Anthropic => {
                if !self.started {
                    self.emit_anthropic_message_start(out);
                }
                match delta {
                    StreamDelta::Thinking(t) => {
                        if self.block_kind != ActiveBlockKind::Thinking {
                            self.close_anthropic_block(out);
                            self.block_kind = ActiveBlockKind::Thinking;
                            out.push(sse_event(
                                "content_block_start",
                                &json!({
                                    "type": "content_block_start",
                                    "index": self.block_index,
                                    "content_block": { "type": "thinking", "thinking": "" }
                                }),
                            ));
                        }
                        out.push(sse_event(
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": self.block_index,
                                "delta": { "type": "thinking_delta", "thinking": t }
                            }),
                        ));
                    }
                    StreamDelta::Text(t) => {
                        if self.block_kind != ActiveBlockKind::Text {
                            self.close_anthropic_block(out);
                            self.block_kind = ActiveBlockKind::Text;
                            out.push(sse_event(
                                "content_block_start",
                                &json!({
                                    "type": "content_block_start",
                                    "index": self.block_index,
                                    "content_block": { "type": "text", "text": "" }
                                }),
                            ));
                        }
                        out.push(sse_event(
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": self.block_index,
                                "delta": { "type": "text_delta", "text": t }
                            }),
                        ));
                    }
                    StreamDelta::ToolCallComplete {
                        id,
                        name,
                        arguments,
                    } => {
                        self.close_anthropic_block(out);
                        self.block_kind = ActiveBlockKind::ToolUse;
                        out.push(sse_event(
                            "content_block_start",
                            &json!({
                                "type": "content_block_start",
                                "index": self.block_index,
                                "content_block": {
                                    "type": "tool_use",
                                    "id": id,
                                    "name": name,
                                    "input": {}
                                }
                            }),
                        ));
                        let args_str =
                            serde_json::to_string(&arguments).unwrap_or_else(|_| "{}".to_string());
                        out.push(sse_event(
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": self.block_index,
                                "delta": { "type": "input_json_delta", "partial_json": args_str }
                            }),
                        ));
                        self.close_anthropic_block(out);
                    }
                    StreamDelta::ToolCallPartial {
                        index,
                        id,
                        name,
                        args_delta,
                    } => {
                        if self.block_kind != ActiveBlockKind::ToolUse
                            || self.active_tool_index != Some(index)
                        {
                            self.close_anthropic_block(out);
                            self.block_kind = ActiveBlockKind::ToolUse;
                            self.active_tool_index = Some(index);
                            let call_id = id.unwrap_or_else(|| {
                                format!("call_{}", &Uuid::new_v4().simple().to_string()[..12])
                            });
                            let call_name = name.unwrap_or_else(|| "tool".to_string());
                            out.push(sse_event(
                                "content_block_start",
                                &json!({
                                    "type": "content_block_start",
                                    "index": self.block_index,
                                    "content_block": {
                                        "type": "tool_use",
                                        "id": call_id,
                                        "name": call_name,
                                        "input": {}
                                    }
                                }),
                            ));
                        }
                        if !args_delta.is_empty() {
                            out.push(sse_event(
                                "content_block_delta",
                                &json!({
                                    "type": "content_block_delta",
                                    "index": self.block_index,
                                    "delta": { "type": "input_json_delta", "partial_json": args_delta }
                                }),
                            ));
                        }
                    }
                    StreamDelta::Usage { .. } | StreamDelta::Finish { .. } => {}
                }
            }
            ExternalProtocol::OpenaiChat => match delta {
                StreamDelta::Thinking(t) => {
                    out.push(sse_data(&json!({
                        "id": self.msg_id,
                        "object": "chat.completion.chunk",
                        "model": self.client_model,
                        "choices": [{
                            "index": 0,
                            "delta": { "reasoning_content": t },
                            "finish_reason": Value::Null,
                        }]
                    })));
                }
                StreamDelta::Text(t) => {
                    out.push(sse_data(&json!({
                        "id": self.msg_id,
                        "object": "chat.completion.chunk",
                        "model": self.client_model,
                        "choices": [{
                            "index": 0,
                            "delta": { "content": t },
                            "finish_reason": Value::Null,
                        }]
                    })));
                }
                StreamDelta::ToolCallComplete {
                    id,
                    name,
                    arguments,
                } => {
                    let idx = self.emitted_tool_ids.len();
                    self.emitted_tool_ids.insert(id.clone());
                    let args_str =
                        serde_json::to_string(&arguments).unwrap_or_else(|_| "{}".to_string());
                    out.push(sse_data(&json!({
                        "id": self.msg_id,
                        "object": "chat.completion.chunk",
                        "model": self.client_model,
                        "choices": [{
                            "index": 0,
                            "delta": {
                                "tool_calls": [{
                                    "index": idx,
                                    "id": id,
                                    "type": "function",
                                    "function": { "name": name, "arguments": args_str }
                                }]
                            },
                            "finish_reason": Value::Null,
                        }]
                    })));
                }
                StreamDelta::ToolCallPartial {
                    index,
                    id,
                    name,
                    args_delta,
                } => {
                    let mut func = Map::new();
                    if let Some(n) = name {
                        func.insert("name".to_string(), json!(n));
                    }
                    if !args_delta.is_empty() {
                        func.insert("arguments".to_string(), json!(args_delta));
                    }
                    let mut tc = Map::new();
                    tc.insert("index".to_string(), json!(index));
                    if let Some(cid) = id {
                        tc.insert("id".to_string(), json!(cid));
                        tc.insert("type".to_string(), json!("function"));
                    }
                    tc.insert("function".to_string(), Value::Object(func));
                    out.push(sse_data(&json!({
                        "id": self.msg_id,
                        "object": "chat.completion.chunk",
                        "model": self.client_model,
                        "choices": [{
                            "index": 0,
                            "delta": { "tool_calls": [Value::Object(tc)] },
                            "finish_reason": Value::Null,
                        }]
                    })));
                }
                StreamDelta::Usage { .. } | StreamDelta::Finish { .. } => {}
            },
            ExternalProtocol::Gemini => match delta {
                StreamDelta::Thinking(t) => {
                    out.push(sse_data(&json!({
                        "candidates": [{
                            "content": { "role": "model", "parts": [{ "text": t, "thought": true }] },
                            "index": 0,
                        }]
                    })));
                }
                StreamDelta::Text(t) => {
                    out.push(sse_data(&json!({
                        "candidates": [{
                            "content": { "role": "model", "parts": [{ "text": t }] },
                            "index": 0,
                        }]
                    })));
                }
                StreamDelta::ToolCallComplete {
                    name, arguments, ..
                } => {
                    out.push(sse_data(&json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [{ "functionCall": { "name": name, "args": arguments } }]
                            },
                            "index": 0,
                        }]
                    })));
                }
                StreamDelta::ToolCallPartial {
                    name, args_delta, ..
                } => {
                    if let Some(n) = name {
                        let args_val: Value =
                            serde_json::from_str(&args_delta).unwrap_or_else(|_| json!({}));
                        out.push(sse_data(&json!({
                            "candidates": [{
                                "content": {
                                    "role": "model",
                                    "parts": [{ "functionCall": { "name": n, "args": args_val } }]
                                },
                                "index": 0,
                            }]
                        })));
                    }
                }
                StreamDelta::Usage { .. } | StreamDelta::Finish { .. } => {}
            },
            ExternalProtocol::OpenaiResponses => {
                if !self.started {
                    self.emit_responses_start(out);
                }
                match delta {
                    StreamDelta::Thinking(t) => {
                        self.resp_reasoning_buf.push_str(&t);
                        out.push(sse_event(
                            "response.reasoning_summary_text.delta",
                            &json!({
                                "type": "response.reasoning_summary_text.delta",
                                "delta": t,
                            }),
                        ));
                    }
                    StreamDelta::Text(t) => {
                        self.ensure_responses_text_open(out);
                        self.resp_text_buf.push_str(&t);
                        out.push(sse_event(
                            "response.output_text.delta",
                            &json!({
                                "type": "response.output_text.delta",
                                "item_id": self.resp_text_item_id,
                                "output_index": self.resp_text_output_index,
                                "content_index": 0,
                                "delta": t,
                            }),
                        ));
                    }
                    StreamDelta::ToolCallComplete {
                        id,
                        name,
                        arguments,
                    } => {
                        self.close_responses_text_item(out);
                        self.close_responses_active_tool(out);
                        let oi = self.resp_output_index;
                        self.resp_output_index += 1;
                        let item_id = format!("fc_{}", &Uuid::new_v4().simple().to_string()[..12]);
                        let call_id = if id.is_empty() {
                            format!("call_{}", &Uuid::new_v4().simple().to_string()[..12])
                        } else {
                            id
                        };
                        let args_str =
                            serde_json::to_string(&arguments).unwrap_or_else(|_| "{}".to_string());
                        out.push(sse_event(
                            "response.output_item.added",
                            &json!({
                                "type": "response.output_item.added",
                                "output_index": oi,
                                "item": {
                                    "id": item_id,
                                    "type": "function_call",
                                    "status": "in_progress",
                                    "call_id": call_id,
                                    "name": name,
                                    "arguments": "",
                                }
                            }),
                        ));
                        out.push(sse_event(
                            "response.function_call_arguments.delta",
                            &json!({
                                "type": "response.function_call_arguments.delta",
                                "item_id": item_id,
                                "output_index": oi,
                                "delta": args_str,
                            }),
                        ));
                        out.push(sse_event(
                            "response.function_call_arguments.done",
                            &json!({
                                "type": "response.function_call_arguments.done",
                                "item_id": item_id,
                                "output_index": oi,
                                "arguments": args_str,
                            }),
                        ));
                        let done_item = json!({
                            "id": item_id,
                            "type": "function_call",
                            "status": "completed",
                            "call_id": call_id,
                            "name": name,
                            "arguments": args_str,
                        });
                        out.push(sse_event(
                            "response.output_item.done",
                            &json!({
                                "type": "response.output_item.done",
                                "output_index": oi,
                                "item": done_item,
                            }),
                        ));
                        self.resp_completed_tools.push(done_item);
                    }
                    StreamDelta::ToolCallPartial {
                        index,
                        id,
                        name,
                        args_delta,
                    } => {
                        self.close_responses_text_item(out);
                        let same_tool = self
                            .resp_active_tool
                            .as_ref()
                            .map(|(idx, _)| *idx == index)
                            .unwrap_or(false);
                        if !same_tool {
                            self.close_responses_active_tool(out);
                            let oi = self.resp_output_index;
                            self.resp_output_index += 1;
                            let item_id =
                                format!("fc_{}", &Uuid::new_v4().simple().to_string()[..12]);
                            let call_id = id.unwrap_or_else(|| {
                                format!("call_{}", &Uuid::new_v4().simple().to_string()[..12])
                            });
                            let tool_name = name.unwrap_or_else(|| "tool".to_string());
                            out.push(sse_event(
                                "response.output_item.added",
                                &json!({
                                    "type": "response.output_item.added",
                                    "output_index": oi,
                                    "item": {
                                        "id": item_id,
                                        "type": "function_call",
                                        "status": "in_progress",
                                        "call_id": call_id,
                                        "name": tool_name,
                                        "arguments": "",
                                    }
                                }),
                            ));
                            self.resp_active_tool = Some((
                                index,
                                ActiveResponsesTool {
                                    item_id,
                                    call_id,
                                    name: tool_name,
                                    args_buf: String::new(),
                                    output_index: oi,
                                },
                            ));
                        }
                        if !args_delta.is_empty() {
                            if let Some((_, tool)) = self.resp_active_tool.as_mut() {
                                tool.args_buf.push_str(&args_delta);
                                out.push(sse_event(
                                    "response.function_call_arguments.delta",
                                    &json!({
                                        "type": "response.function_call_arguments.delta",
                                        "item_id": tool.item_id,
                                        "output_index": tool.output_index,
                                        "delta": args_delta,
                                    }),
                                ));
                            }
                        }
                    }
                    StreamDelta::Usage { .. } | StreamDelta::Finish { .. } => {}
                }
            }
        }
    }
}

fn sse_event(event_type: &str, data: &Value) -> Bytes {
    let serialized = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
    Bytes::from(format!("event: {}\ndata: {}\n\n", event_type, serialized))
}

fn sse_data(data: &Value) -> Bytes {
    let serialized = serde_json::to_string(data).unwrap_or_else(|_| "{}".to_string());
    Bytes::from(format!("data: {}\n\n", serialized))
}
