// OpenAI Handler
use axum::{
    body::Body, extract::Json, extract::State, http::StatusCode, response::IntoResponse,
    response::Response,
};
use base64::Engine as _;
use bytes::Bytes;
use serde_json::{json, Value};
use std::sync::Arc;
use tracing::{debug, error, info}; // Import Engine trait for encode method

use crate::proxy::handlers::common::SafeResponseBuilderExt;
use crate::proxy::mappers::openai::{
    split_namespace_tool_name, transform_openai_request_with_session,
    transform_openai_response_with_anchor, OpenAIContent, OpenAIContentBlock, OpenAIRequest,
    OpenAIResponse,
};
use crate::proxy::pipeline::timing::{TimingBuilderExt, TimingHeaders};
// use crate::proxy::upstream::client::UpstreamClient; // 通过 state 获取
use crate::proxy::debug_logger;
use crate::proxy::pipeline::{
    extract_image_generation_diagnostic, response_has_inline_image_data,
    stream_chunk_has_image_data,
};
use crate::proxy::server::AppState;
use crate::proxy::upstream::client::mask_email;

const MAX_INPUT_IMAGE_BYTES: usize = 20 * 1024 * 1024;
#[cfg(test)]
const MAX_TOTAL_INPUT_IMAGE_BYTES: usize = 32 * 1024 * 1024;
const CODEX_VISIBLE_THOUGHT_MESSAGE_PREFIX: &str = "msg_thought_";
use super::common::{
    apply_retry_strategy, next_rotation_attempt, should_rotate_account, FailureStatusTracker,
    RequestRetryState, RetryStrategy,
};
use crate::modules::account;
use crate::proxy::common::client_adapter::CLIENT_ADAPTERS; // [NEW] Adapter Registry
use crate::proxy::session_manager::SessionManager;
use axum::http::HeaderMap;
use std::io;
use tokio::task::JoinSet;
use tokio::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
struct NormalizedInputImage {
    mime_type: String,
    base64_data: String,
    decoded_len: usize,
}

fn validate_input_image_limits(
    _image_count: usize,
    image_bytes: usize,
    total_bytes: usize,
) -> Result<(), String> {
    if image_bytes > MAX_INPUT_IMAGE_BYTES {
        return Err(format!(
            "Input image is too large: maximum decoded size is {} bytes",
            MAX_INPUT_IMAGE_BYTES
        ));
    }
    let max_total = crate::proxy::config::get_multimodal_config()
        .max_total_image_mb
        .max(1)
        .saturating_mul(1024 * 1024);
    if total_bytes > max_total {
        return Err(format!(
            "Total input image data is too large: maximum decoded size is {} bytes",
            max_total
        ));
    }
    Ok(())
}

fn normalized_image_from_bytes(
    bytes: &[u8],
    mime_type: &str,
    image_count: usize,
    total_bytes: usize,
) -> Result<NormalizedInputImage, String> {
    let next_total = total_bytes.saturating_add(bytes.len());
    validate_input_image_limits(image_count, bytes.len(), next_total)?;
    Ok(NormalizedInputImage {
        mime_type: mime_type.to_string(),
        base64_data: base64::engine::general_purpose::STANDARD.encode(bytes),
        decoded_len: bytes.len(),
    })
}

fn parse_image_data_url(
    data_url: &str,
    image_count: usize,
    total_bytes: usize,
) -> Result<NormalizedInputImage, String> {
    let (mime_type, encoded) = parse_image_data_url_parts(data_url)?;

    let max_encoded_len = MAX_INPUT_IMAGE_BYTES.div_ceil(3).saturating_mul(4);
    if encoded.len() > max_encoded_len {
        return Err(format!(
            "Input image is too large: maximum decoded size is {} bytes",
            MAX_INPUT_IMAGE_BYTES
        ));
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "Input image contains invalid base64 data".to_string())?;
    normalized_image_from_bytes(&decoded, mime_type, image_count, total_bytes)
}

fn parse_image_data_url_parts(data_url: &str) -> Result<(&str, &str), String> {
    let (metadata, encoded) = data_url
        .strip_prefix("data:")
        .and_then(|value| value.split_once(','))
        .ok_or_else(|| "Input image must be a base64 data:image URL".to_string())?;
    let mut metadata_parts = metadata.split(';');
    let mime_type = metadata_parts.next().unwrap_or_default();
    if !mime_type.starts_with("image/") || mime_type.len() <= "image/".len() {
        return Err("Input image data URL must use an image MIME type".to_string());
    }
    if !metadata_parts.any(|part| part.eq_ignore_ascii_case("base64")) {
        return Err("Input image data URL must be base64 encoded".to_string());
    }
    if encoded.is_empty() {
        return Err("Input image data URL is empty".to_string());
    }
    Ok((mime_type, encoded))
}

fn parse_generation_input_images(
    image: Option<&Value>,
) -> Result<Vec<NormalizedInputImage>, String> {
    let Some(image) = image else {
        return Ok(Vec::new());
    };

    let urls: Vec<&str> = match image {
        Value::String(url) => vec![url.as_str()],
        Value::Array(urls) if urls.is_empty() => {
            return Err("Input image array must not be empty".to_string())
        }
        Value::Array(urls) => urls
            .iter()
            .map(|url| {
                url.as_str()
                    .ok_or_else(|| "Every input image must be a base64 data:image URL".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err("Input image must be a string or an array of strings".to_string()),
    };

    validate_input_image_limits(urls.len(), 0, 0)?;
    let mut images = Vec::with_capacity(urls.len());
    let mut total_bytes = 0;
    for url in urls {
        let image = parse_image_data_url(url, images.len() + 1, total_bytes)?;
        total_bytes = total_bytes.saturating_add(image.decoded_len);
        images.push(image);
    }
    Ok(images)
}

fn generation_image_size_param(body: &Value) -> Result<Option<&str>, String> {
    for key in ["image_size", "imageSize"] {
        let Some(value) = body.get(key) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        return value
            .as_str()
            .map(Some)
            .ok_or_else(|| "Invalid image_size: expected one of 1K, 2K, 4K, or auto".to_string());
    }
    Ok(None)
}

fn is_edit_image_field(name: &str) -> bool {
    name == "image"
        || name == "image[]"
        || name.strip_prefix("image").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn edit_size_input<'a>(aspect_ratio: Option<&'a str>, size: Option<&'a str>) -> Option<&'a str> {
    aspect_ratio
        .filter(|value| {
            crate::proxy::mappers::common_utils::image_aspect_ratio_from_size(value).is_some()
        })
        .or_else(|| {
            size.filter(|value| {
                crate::proxy::mappers::common_utils::image_aspect_ratio_from_size(value).is_some()
            })
        })
}

fn image_account_selection_target(model_to_use: &str) -> &str {
    model_to_use
}

fn image_inline_part(image: &NormalizedInputImage) -> Value {
    json!({
        "inlineData": {
            "mimeType": image.mime_type,
            "data": image.base64_data
        }
    })
}

fn build_image_contents(
    prompt: String,
    input_images: &[NormalizedInputImage],
    mask: Option<&NormalizedInputImage>,
) -> Vec<Value> {
    let mut parts = Vec::with_capacity(1 + input_images.len() + usize::from(mask.is_some()));
    parts.push(json!({ "text": prompt }));
    for (index, image) in input_images.iter().enumerate() {
        parts.push(image_inline_part(image));
        if index == 0 {
            if let Some(mask) = mask {
                parts.push(image_inline_part(mask));
            }
        }
    }
    if input_images.is_empty() {
        if let Some(mask) = mask {
            parts.push(image_inline_part(mask));
        }
    }
    parts
}

fn build_image_edit_body(
    project_id: String,
    resolved_model: &str,
    contents_parts: Vec<Value>,
    image_config: Value,
) -> Value {
    json!({
        "project": project_id,
        "requestId": format!("img-edit-{}", uuid::Uuid::new_v4()),
        "model": resolved_model,
        "userAgent": "antigravity",
        "requestType": "image_gen",
        "request": {
            "contents": [{
                "role": "user",
                "parts": contents_parts
            }],
            "generationConfig": {
                "candidateCount": 1,
                "imageConfig": image_config,
                "maxOutputTokens": 8192,
                "stopSequences": [],
                "temperature": 1.0,
                "topP": 0.95,
                "topK": 40
            },
            "safetySettings": [
                { "category": "HARM_CATEGORY_HARASSMENT", "threshold": "OFF" },
                { "category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "OFF" },
                { "category": "HARM_CATEGORY_SEXUALLY_EXPLICIT", "threshold": "OFF" },
                { "category": "HARM_CATEGORY_DANGEROUS_CONTENT", "threshold": "OFF" },
            ]
        }
    })
}

/// Return true only when a streamed chunk contains an actual error event.
///
/// Responses lifecycle envelopes legitimately contain `"error": null`, and
/// assistant text may also mention the word "error". A substring search would
/// misclassify both as failures and rotate otherwise healthy accounts.
fn stream_chunk_has_error_event(bytes: &[u8]) -> bool {
    crate::proxy::pipeline::stream_peek::has_openai_error_event(bytes)
}

fn responses_input_item_type(item: &Value) -> &str {
    item.get("type")
        .and_then(Value::as_str)
        .or_else(|| item.get("role").and_then(Value::as_str).map(|_| "message"))
        .unwrap_or("")
}

fn responses_item_tool_name(item: &Value) -> Option<&str> {
    item.get("name")
        .and_then(Value::as_str)
        .or_else(|| {
            item.get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
        })
        .or_else(|| item.get("tool_name").and_then(Value::as_str))
        .or_else(|| {
            item.get("tool")
                .and_then(|t| t.get("name"))
                .and_then(Value::as_str)
        })
}

fn responses_qualified_tool_name(item: &Value) -> Option<String> {
    let raw_name = responses_item_tool_name(item)?;
    let qualified = match item.get("namespace").and_then(Value::as_str) {
        Some(ns) if !ns.trim().is_empty() => {
            crate::proxy::mappers::openai::request::qualify_namespace_tool_name(ns, raw_name)
        }
        _ => raw_name.to_string(),
    };
    Some(qualified)
}

fn merge_tool_entry(tools: &mut Vec<Value>, new_tool: Value) {
    let new_type = new_tool.get("type").and_then(Value::as_str).unwrap_or("");
    if new_type == "namespace" {
        let new_ns = new_tool
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let new_sub_tools = new_tool
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if !new_ns.is_empty() {
            if let Some(existing_ns) = tools.iter_mut().find(|t| {
                t.get("type").and_then(Value::as_str) == Some("namespace")
                    && t.get("name").and_then(Value::as_str).map(str::trim) == Some(new_ns)
            }) {
                let existing_arr = existing_ns.as_object_mut().and_then(|obj| {
                    obj.entry("tools")
                        .or_insert_with(|| Value::Array(Vec::new()))
                        .as_array_mut()
                });
                if let Some(arr) = existing_arr {
                    for sub in new_sub_tools {
                        merge_tool_entry(arr, sub);
                    }
                    return;
                }
            }
        }
        tools.push(new_tool);
        return;
    }

    let new_name = responses_item_tool_name(&new_tool)
        .or_else(|| (!new_type.is_empty()).then_some(new_type))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(ref target_name) = new_name {
        if let Some(existing) = tools.iter_mut().find(|t| {
            let t_type = t.get("type").and_then(Value::as_str).unwrap_or("");
            t_type != "namespace"
                && responses_item_tool_name(t)
                    .or_else(|| (!t_type.is_empty()).then_some(t_type))
                    .map(str::trim)
                    == Some(target_name.as_str())
        }) {
            *existing = new_tool;
            return;
        }
    }
    tools.push(new_tool);
}

fn merge_additional_tools_from_input(body: &mut Value) {
    let mut extracted = Vec::new();
    if let Some(items) = body.get("input").and_then(Value::as_array) {
        for item in items {
            if responses_input_item_type(item) == "additional_tools" {
                if let Some(arr) = item.get("tools").and_then(Value::as_array) {
                    extracted.extend(arr.iter().cloned());
                }
            }
        }
    }
    if extracted.is_empty() {
        return;
    }
    if let Some(obj) = body.as_object_mut() {
        let mut tools = obj
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for tool in extracted {
            merge_tool_entry(&mut tools, tool);
        }
        obj.insert("tools".to_string(), Value::Array(tools));
    }
}

fn push_responses_content_part(
    mut part: Value,
    text_parts: &mut Vec<String>,
    media_parts: &mut Vec<Value>,
) -> Result<(), Value> {
    let part_type = part
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if let Some(Value::String(text)) = part.as_object_mut().and_then(|obj| obj.remove("text")) {
        text_parts.push(text);
        Ok(())
    } else if part_type == "input_image" {
        if let Some(Value::String(image_url)) =
            part.as_object_mut().and_then(|obj| obj.remove("image_url"))
        {
            media_parts.push(json!({
                "type": "image_url",
                "image_url": { "url": image_url }
            }));
            Ok(())
        } else {
            Err(part)
        }
    } else if part_type == "image_url" {
        if let Some(image_url) = part.as_object_mut().and_then(|obj| obj.remove("image_url")) {
            media_parts.push(json!({
                "type": "image_url",
                "image_url": image_url
            }));
            Ok(())
        } else {
            Err(part)
        }
    } else if matches!(part_type.as_str(), "input_audio" | "audio") {
        if let Some(input_audio) = part
            .as_object_mut()
            .and_then(|obj| obj.remove("input_audio"))
        {
            media_parts.push(json!({
                "type": "input_audio",
                "input_audio": input_audio
            }));
            Ok(())
        } else {
            Err(part)
        }
    } else if part_type == "audio_url" {
        if let Some(audio_url) = part.as_object_mut().and_then(|obj| obj.remove("audio_url")) {
            media_parts.push(json!({
                "type": "audio_url",
                "audio_url": audio_url
            }));
            Ok(())
        } else {
            Err(part)
        }
    } else {
        Err(part)
    }
}

fn responses_content_parts(content: Option<Value>) -> (Vec<String>, Vec<Value>, Vec<Value>) {
    let mut text_parts = Vec::new();
    let mut media_parts = Vec::new();
    let mut unhandled_parts = Vec::new();

    match content {
        Some(Value::String(text)) => text_parts.push(text),
        Some(Value::Array(parts)) => {
            for part in parts {
                if let Err(part) =
                    push_responses_content_part(part, &mut text_parts, &mut media_parts)
                {
                    unhandled_parts.push(part);
                }
            }
        }
        Some(part @ Value::Object(_)) => {
            if let Err(part) = push_responses_content_part(part, &mut text_parts, &mut media_parts)
            {
                unhandled_parts.push(part);
            }
        }
        Some(other) => unhandled_parts.push(other),
        None => {}
    }

    (text_parts, media_parts, unhandled_parts)
}

fn responses_message_parts(item: &mut Value) -> (Vec<String>, Vec<Value>) {
    let content = item.as_object_mut().and_then(|obj| obj.remove("content"));
    let (text, media, _) = responses_content_parts(content);
    (text, media)
}

fn responses_tool_output_parts(item: &mut Value) -> (String, Vec<Value>) {
    let Some(output) = item.as_object_mut().and_then(|obj| obj.remove("output")) else {
        return (String::new(), Vec::new());
    };
    let mut output = output;
    let content = output
        .as_object_mut()
        .and_then(|obj| obj.remove("content"))
        .unwrap_or(output);

    match content {
        Value::String(text) => (text, Vec::new()),
        content @ Value::Array(_) => {
            let (text_parts, media_parts, unhandled) = responses_content_parts(Some(content));
            if text_parts.is_empty() && media_parts.is_empty() {
                (Value::Array(unhandled).to_string(), Vec::new())
            } else {
                (text_parts.join("\n"), media_parts)
            }
        }
        content @ Value::Object(_) if content.get("type").is_some() => {
            let (text_parts, media_parts, unhandled) = responses_content_parts(Some(content));
            if text_parts.is_empty() && media_parts.is_empty() {
                (
                    unhandled
                        .into_iter()
                        .next()
                        .unwrap_or(Value::Null)
                        .to_string(),
                    Vec::new(),
                )
            } else {
                (text_parts.join("\n"), media_parts)
            }
        }
        _ => (content.to_string(), Vec::new()),
    }
}

fn decoded_base64_len(encoded: &str) -> Result<usize, String> {
    let mut decoder = base64::read::DecoderReader::new(
        encoded.as_bytes(),
        &base64::engine::general_purpose::STANDARD,
    );
    let mut sink = io::sink();
    usize::try_from(
        io::copy(&mut decoder, &mut sink)
            .map_err(|_| "Input image contains invalid base64 data".to_string())?,
    )
    .map_err(|_| "Input image is too large".to_string())
}

fn validate_responses_image_data_url(
    data_url: &str,
    image_count: usize,
    total_bytes: usize,
) -> Result<usize, String> {
    let (_, encoded) = parse_image_data_url_parts(data_url)?;
    validate_input_image_limits(image_count, 0, total_bytes)?;
    let max_encoded_len = MAX_INPUT_IMAGE_BYTES.div_ceil(3).saturating_mul(4);
    if encoded.len() > max_encoded_len {
        return Err(format!(
            "Input image is too large: maximum decoded size is {} bytes",
            MAX_INPUT_IMAGE_BYTES
        ));
    }
    let decoded_len = decoded_base64_len(encoded)?;
    validate_input_image_limits(
        image_count,
        decoded_len,
        total_bytes.saturating_add(decoded_len),
    )?;
    Ok(decoded_len)
}

fn validate_responses_input_image_limits(input: Option<&Value>) -> Result<(), String> {
    let sliding_window_enabled =
        crate::proxy::config::get_multimodal_config().enable_sliding_window;
    validate_responses_input_image_limits_with_mode(input, sliding_window_enabled)
}

fn validate_responses_input_image_limits_with_mode(
    input: Option<&Value>,
    sliding_window_enabled: bool,
) -> Result<(), String> {
    fn visit(
        value: &Value,
        count: &mut usize,
        total: &mut usize,
        sliding_window_enabled: bool,
    ) -> Result<(), String> {
        match value {
            Value::Array(values) => {
                for value in values {
                    visit(value, count, total, sliding_window_enabled)?;
                }
            }
            Value::Object(values) => {
                if matches!(
                    values.get("type").and_then(Value::as_str),
                    Some("input_image") | Some("image_url")
                ) {
                    let image_url = values.get("image_url").and_then(|value| {
                        value
                            .as_str()
                            .or_else(|| value.get("url").and_then(Value::as_str))
                    });
                    if let Some(data_url) = image_url {
                        if !data_url.starts_with("data:") {
                            return Ok(());
                        }
                        *count = count.saturating_add(1);
                        // Pipeline First: 当启用多模态保鲜滑窗时，入口仅校验单张图片合法性与单图 20MB 上限，
                        // 累积历史图片总容量交由 InboundThinkingPipeline 滑窗与 LRU 内存兜底统一治理，
                        // 防止长程 Agent 多轮看图历史在进入流水线裁剪前被入口 32MB 门禁提前误杀。
                        let accumulated = if sliding_window_enabled { 0 } else { *total };
                        let decoded_len =
                            validate_responses_image_data_url(data_url, *count, accumulated)?;
                        if !sliding_window_enabled {
                            *total = total.saturating_add(decoded_len);
                        }
                    }
                    return Ok(());
                }
                for value in values.values() {
                    visit(value, count, total, sliding_window_enabled)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    let mut count = 0;
    let mut total = 0;
    if let Some(input) = input {
        visit(input, &mut count, &mut total, sliding_window_enabled)?;
    }
    Ok(())
}

fn historical_media_placeholder(value: &serde_json::Map<String, Value>) -> Option<Value> {
    match value.get("type").and_then(Value::as_str) {
        Some("input_image") | Some("image_url") => Some(json!({
            "type": "input_text",
            "text": "[historical image omitted]"
        })),
        Some("input_audio") | Some("audio") | Some("audio_url") => Some(json!({
            "type": "input_text",
            "text": "[historical audio omitted]"
        })),
        _ => None,
    }
}

fn history_without_inline_media(value: &Value) -> Value {
    fn clone_bounded(value: &Value) -> Option<Value> {
        match value {
            Value::String(text)
                if text.starts_with("data:image/") || text.starts_with("data:audio/") =>
            {
                None
            }
            Value::Array(values) => Some(Value::Array(
                values.iter().filter_map(clone_bounded).collect(),
            )),
            Value::Object(values) => historical_media_placeholder(values).or_else(|| {
                Some(Value::Object(
                    values
                        .iter()
                        .filter_map(|(key, value)| {
                            clone_bounded(value).map(|value| (key.clone(), value))
                        })
                        .collect(),
                ))
            }),
            _ => Some(value.clone()),
        }
    }

    clone_bounded(value).unwrap_or(Value::Null)
}

fn into_history_without_inline_media(value: Value) -> Option<Value> {
    match value {
        Value::String(text)
            if text.starts_with("data:image/") || text.starts_with("data:audio/") =>
        {
            None
        }
        Value::Array(values) => Some(Value::Array(
            values
                .into_iter()
                .filter_map(into_history_without_inline_media)
                .collect(),
        )),
        Value::Object(values) => {
            if let Some(placeholder) = historical_media_placeholder(&values) {
                Some(placeholder)
            } else {
                Some(Value::Object(
                    values
                        .into_iter()
                        .filter_map(|(key, value)| {
                            into_history_without_inline_media(value).map(|value| (key, value))
                        })
                        .collect(),
                ))
            }
        }
        other => Some(other),
    }
}

async fn save_session_unless_response_cancelled<F>(
    mut ack_tx: tokio::sync::oneshot::Sender<()>,
    save: F,
) where
    F: std::future::Future<Output = ()>,
{
    let saved = tokio::select! {
        biased;
        _ = ack_tx.closed() => false,
        _ = save => true,
    };
    if saved {
        let _ = ack_tx.send(());
    }
}

fn build_responses_tool_output_content(text: String, mut media_parts: Vec<Value>) -> Value {
    if media_parts.is_empty() {
        return Value::String(text);
    }

    let mut content = Vec::with_capacity(media_parts.len() + usize::from(!text.is_empty()));
    if !text.is_empty() {
        content.push(json!({ "type": "text", "text": text }));
    }
    content.append(&mut media_parts);
    Value::Array(content)
}

fn debug_value_without_inline_data(value: &Value) -> Value {
    match value {
        Value::String(text)
            if text.starts_with("data:image/") || text.starts_with("data:audio/") =>
        {
            Value::String(format!("[inline data omitted: {} chars]", text.len()))
        }
        Value::Array(values) => {
            Value::Array(values.iter().map(debug_value_without_inline_data).collect())
        }
        Value::Object(values) => {
            let is_inline_data = values.get("mimeType").and_then(Value::as_str).is_some()
                && values.get("data").and_then(Value::as_str).is_some();
            Value::Object(
                values
                    .iter()
                    .map(|(key, value)| {
                        let value = if is_inline_data && key == "data" {
                            Value::String(format!(
                                "[inline data omitted: {} chars]",
                                value.as_str().map(str::len).unwrap_or_default()
                            ))
                        } else {
                            debug_value_without_inline_data(value)
                        };
                        (key.clone(), value)
                    })
                    .collect(),
            )
        }
        _ => value.clone(),
    }
}

#[derive(Default)]
struct JsonByteCounter(usize);

impl std::io::Write for JsonByteCounter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn serialized_json_len(value: &Value) -> usize {
    let mut counter = JsonByteCounter::default();
    serde_json::to_writer(&mut counter, value)
        .map(|_| counter.0)
        .unwrap_or_default()
}

fn rewrite_terminal_assistant_prefill(messages: &mut [Value]) -> bool {
    let Some(last_message) = messages.last_mut() else {
        return false;
    };

    if last_message.get("role").and_then(Value::as_str) != Some("assistant") {
        return false;
    }

    let has_nonempty_plain_text = last_message
        .get("content")
        .and_then(Value::as_str)
        .is_some_and(|content| !content.trim().is_empty());
    if !has_nonempty_plain_text {
        return false;
    }

    let has_tool_calls = match last_message.get("tool_calls") {
        None | Some(Value::Null) => false,
        Some(Value::Array(tool_calls)) => !tool_calls.is_empty(),
        Some(_) => true,
    };
    if has_tool_calls {
        return false;
    }

    let Some(message) = last_message.as_object_mut() else {
        return false;
    };
    message.insert("role".to_string(), Value::String("user".to_string()));
    true
}

fn is_tool_history_message(message: &Value) -> bool {
    match message.get("role").and_then(Value::as_str) {
        Some("tool" | "function") => true,
        Some("assistant") => message
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|tool_calls| !tool_calls.is_empty()),
        _ => false,
    }
}

fn drop_leading_orphan_tool_history(messages: &mut Vec<Value>) -> usize {
    let conversation_start = messages
        .iter()
        .position(|message| message.get("role").and_then(Value::as_str) != Some("system"))
        .unwrap_or(messages.len());
    let orphan_count = messages[conversation_start..]
        .iter()
        .take_while(|message| is_tool_history_message(message))
        .count();

    if orphan_count > 0 {
        messages.drain(conversation_start..conversation_start + orphan_count);
    }
    orphan_count
}

fn openai_content_text(content: &OpenAIContent) -> String {
    match content {
        OpenAIContent::String(text) => text.clone(),
        OpenAIContent::Array(parts) => parts
            .iter()
            .filter_map(|part| match part {
                OpenAIContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect(),
    }
}

fn responses_usage_value(chat_response: &OpenAIResponse) -> Value {
    chat_response
        .usage
        .as_ref()
        .map(|usage| usage.to_responses_usage_value())
        .unwrap_or_else(|| {
            json!({
                "input_tokens": 0,
                "input_tokens_details": { "cached_tokens": 0 },
                "output_tokens": 0,
                "output_tokens_details": { "reasoning_tokens": 0 },
                "total_tokens": 0
            })
        })
}

/// 剥离最外层 Markdown 代码块围栏（如 ```json ... ```），确保客户端原生 json.loads / JSON.parse 正常解析。
/// 严格执行整包匹配（starts_with 与 ends_with），绝不在正文中进行贪婪查找或截断，彻底避免误杀。
pub(crate) fn unwrap_outer_code_fence_if_structured(text: &str) -> String {
    let trimmed = text.trim();
    // 1. 若本身已经是合法 JSON，直接原样返回
    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return trimmed.to_string();
    }

    // 2. 仅当整段输出被 ``` ... ``` 严格包裹时执行整包剥离
    let without_prefix = if let Some(rest) = trimmed.strip_prefix("```json") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("```JSON") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("```") {
        rest
    } else {
        return text.to_string();
    };

    if let Some(inner) = without_prefix.strip_suffix("```") {
        let inner_trimmed = inner.trim();
        if serde_json::from_str::<serde_json::Value>(inner_trimmed).is_ok() {
            return inner_trimmed.to_string();
        }
    }

    // 3. 其余任何情况（包括常规对话文本、内嵌 Markdown 代码块等）均保持原样返回
    text.to_string()
}

#[inline]
pub(crate) fn is_request_structured_output(req: &OpenAIRequest) -> bool {
    req.response_format
        .as_ref()
        .is_some_and(|f| f.r#type() == "json_schema" || f.r#type() == "json_object")
        || req.text.as_ref().and_then(|t| t.get("format")).is_some()
}

#[cfg(test)]
fn convert_chat_response_to_responses(
    chat_response: &OpenAIResponse,
    is_structured_output: bool,
) -> Value {
    convert_chat_response_to_responses_with_custom_tools(
        chat_response,
        is_structured_output,
        &std::collections::HashSet::new(),
    )
}

fn convert_chat_response_to_responses_with_custom_tools(
    chat_response: &OpenAIResponse,
    is_structured_output: bool,
    custom_tool_names: &std::collections::HashSet<String>,
) -> Value {
    let mut output = Vec::new();

    for choice in &chat_response.choices {
        if let Some(reasoning) = choice
            .message
            .reasoning_content
            .as_deref()
            .filter(|reasoning| !reasoning.trim().is_empty())
        {
            output.push(json!({
                "id": format!("rs_{}", uuid::Uuid::new_v4().simple()),
                "type": "reasoning",
                "status": "completed",
                "summary": [{ "type": "summary_text", "text": reasoning }]
            }));
        }

        let raw_text = choice
            .message
            .content
            .as_ref()
            .map(openai_content_text)
            .unwrap_or_default();
        let cleaned_text = if is_structured_output {
            unwrap_outer_code_fence_if_structured(&raw_text)
        } else {
            raw_text
        };
        let refusal = choice
            .message
            .refusal
            .as_deref()
            .filter(|refusal| !refusal.is_empty());
        if !cleaned_text.is_empty() || refusal.is_some() {
            let mut content = Vec::new();
            if !cleaned_text.is_empty() {
                content.push(json!({
                    "type": "output_text",
                    "text": cleaned_text,
                    "annotations": []
                }));
            }
            if let Some(refusal) = refusal {
                content.push(json!({ "type": "refusal", "refusal": refusal }));
            }
            let item_status = if choice.finish_reason.as_deref() == Some("content_filter") {
                "incomplete"
            } else {
                "completed"
            };
            output.push(json!({
                "id": format!("msg_{}", uuid::Uuid::new_v4().simple()),
                "type": "message",
                "role": "assistant",
                "status": item_status,
                "content": content
            }));
        }

        for tool_call in choice.message.tool_calls.iter().flatten() {
            let Some(function) = tool_call.function.as_ref() else {
                tracing::warn!(
                    tool_call_id = %tool_call.id,
                    "[Responses Compat] Skipping tool call without function payload"
                );
                continue;
            };
            let call_id = tool_call.call_id.as_deref().unwrap_or(&tool_call.id);
            let (actual_name, namespace) = split_namespace_tool_name(&function.name);
            let is_custom_tool = crate::proxy::mappers::openai::is_custom_tool_name(
                &function.name,
                &actual_name,
                custom_tool_names,
            );
            let mut item = json!({
                "id": format!("{}_{}", if is_custom_tool { "ctc" } else { "fc" }, uuid::Uuid::new_v4().simple()),
                "type": if is_custom_tool { "custom_tool_call" } else { "function_call" },
                "status": "completed",
                "call_id": call_id,
                "name": actual_name,
            });
            if is_custom_tool {
                item["input"] = json!(crate::proxy::mappers::openai::extract_custom_tool_input(
                    &function.arguments
                ));
            } else {
                item["arguments"] = json!(function.arguments);
            }
            if let Some(namespace) = namespace {
                item["namespace"] = json!(namespace);
            }
            output.push(item);
        }
    }

    let primary_choice = chat_response.choices.first();
    let (status, incomplete_details) = match primary_choice.and_then(|c| c.finish_reason.as_deref())
    {
        Some("content_filter") => {
            let mut details = json!({ "reason": "content_filter" });
            if let Some(sr) = primary_choice.and_then(|c| c.safety_rejection.as_ref()) {
                details["details"] = sr.clone();
            }
            ("incomplete", details)
        }
        Some("length") => ("incomplete", json!({ "reason": "max_output_tokens" })),
        _ => ("completed", Value::Null),
    };

    json!({
        "id": format!("resp_{}", uuid::Uuid::new_v4().simple()),
        "object": "response",
        "type": "response",
        "created_at": chrono::Utc::now().timestamp(),
        "status": status,
        "incomplete_details": incomplete_details,
        "error": null,
        "output": output,
        "model": chat_response.model,
        "usage": responses_usage_value(chat_response)
    })
}

/// 仅识别客户端本地私有展示项（如本地渲染的思考块），绝不误杀伴随工具调用的真实过程进度说明。
/// 只有明确以 `msg_thought_` 为 ID 前缀或历史遗留以 `**Thinking**` 开头的消息才被视为 transcript-only。
/// 真实的 `phase="commentary"` 消息包含正文说明，必须作为上下文历史保留以保证模型少样本进度输出范式。
fn is_codex_transcript_only_assistant_message(item: &Value, text: &str) -> bool {
    if responses_input_item_type(item) != "message"
        || item.get("role").and_then(Value::as_str) != Some("assistant")
    {
        return false;
    }

    item.get("id")
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with(CODEX_VISIBLE_THOUGHT_MESSAGE_PREFIX))
        || text.trim_start().starts_with("**Thinking**")
}

#[cfg(test)]
mod stream_peek_tests {
    use super::build_image_contents;
    use super::build_image_edit_body;
    use super::convert_chat_response_to_responses;
    use super::convert_codex_to_openai_request;
    use super::drop_leading_orphan_tool_history;
    use super::edit_size_input;
    use super::extract_image_generation_diagnostic;
    use super::generation_image_size_param;
    use super::history_without_inline_media;
    use super::image_account_selection_target;
    use super::into_history_without_inline_media;
    use super::is_codex_transcript_only_assistant_message;
    use super::is_edit_image_field;
    use super::is_responses_api_path;
    use super::parse_generation_input_images;
    use super::response_has_inline_image_data;
    use super::responses_input_item_type;
    use super::responses_message_parts;
    use super::responses_routing_session_id;
    use super::rewrite_terminal_assistant_prefill;
    use super::save_session_unless_response_cancelled;
    use super::stream_chunk_has_error_event;
    use super::stream_chunk_has_image_data;
    use super::validate_input_image_limits;
    use super::validate_responses_image_data_url;
    use super::validate_responses_input_image_limits_with_mode;
    use super::{MAX_INPUT_IMAGE_BYTES, MAX_TOTAL_INPUT_IMAGE_BYTES};
    use crate::proxy::mappers::openai::{transform_openai_request, OpenAIRequest};
    use serde_json::{json, Value};

    #[test]
    fn responses_routing_identity_follows_the_response_chain() {
        let first = responses_routing_session_id(None, None, None, "resp-root-a");
        let second = responses_routing_session_id(None, None, None, "resp-root-b");
        assert_eq!(first, "resp-root-a");
        assert_eq!(second, "resp-root-b");
        assert_ne!(first, second);

        let continued =
            responses_routing_session_id(None, Some("resp-parent"), Some(&first), "resp-child");
        let branch =
            responses_routing_session_id(None, Some("resp-parent"), Some(&first), "resp-branch");
        assert_eq!(continued, first);
        assert_eq!(branch, first);
        assert_eq!(
            responses_routing_session_id(
                Some("client-session"),
                Some("resp-parent"),
                Some(&first),
                "resp-child"
            ),
            "client-session"
        );
        assert_eq!(
            responses_routing_session_id(None, Some("resp-missing"), None, "resp-child"),
            "resp-missing"
        );
    }

    #[test]
    fn responses_store_defaults_to_enabled_and_honors_explicit_false() {
        assert!(super::responses_store_enabled(&json!({})));
        assert!(super::responses_store_enabled(&json!({"store": true})));
        assert!(super::responses_store_enabled(&json!({"store": null})));
        assert!(!super::responses_store_enabled(&json!({"store": false})));
    }

    #[test]
    fn responses_api_path_matches_v1_and_root_aliases() {
        assert!(is_responses_api_path("/v1/responses"));
        assert!(is_responses_api_path("/responses"));
        assert!(is_responses_api_path("/responses/compact"));
        assert!(!is_responses_api_path("/v1/chat/completions"));
        assert!(!is_responses_api_path("/v1/completions"));
        assert!(!is_responses_api_path("/v1beta/models"));
    }

    #[test]
    fn responses_created_with_null_error_is_not_an_error_event() {
        let chunk = br#"event: response.created
data: {"type":"response.created","response":{"status":"in_progress","error":null}}

"#;
        assert!(!stream_chunk_has_error_event(chunk));
    }

    #[test]
    fn response_failed_is_an_error_event() {
        let chunk = br#"event: response.failed
data: {"type":"response.failed","response":{"status":"failed","error":{"code":"upstream_error"}}}

"#;
        assert!(stream_chunk_has_error_event(chunk));
    }

    #[test]
    fn legacy_top_level_error_is_an_error_event() {
        let chunk = br#"data: {"error":{"message":"quota exceeded"}}

"#;
        assert!(stream_chunk_has_error_event(chunk));
    }

    #[test]
    fn normal_text_containing_error_is_not_an_error_event() {
        let chunk = br#"data: {"type":"response.output_text.delta","delta":"The JSON key is called \"error\"."}

"#;
        assert!(!stream_chunk_has_error_event(chunk));
    }

    #[test]
    fn task_image_success_requires_nonempty_payload() {
        let empty = json!({
            "response": {"candidates": [{"content": {"parts": [{"inlineData": {"data": ""}}]}}]}
        });
        let image = json!({
            "response": {"candidates": [{"content": {"parts": [{"inlineData": {"data": "AQ=="}}]}}]}
        });
        assert!(!response_has_inline_image_data(&empty));
        assert!(response_has_inline_image_data(&image));

        let empty_chunk =
            br#"data: {"choices":[{"delta":{"content":"![image](data:image/png;base64,)"}}]}

"#;
        let image_chunk =
            br#"data: {"choices":[{"delta":{"content":"![image](data:image/png;base64,AQ==)"}}]}

"#;
        assert!(!stream_chunk_has_image_data(empty_chunk));
        assert!(stream_chunk_has_image_data(image_chunk));
    }

    #[test]
    fn test_extract_image_generation_diagnostic() {
        use reqwest::StatusCode;

        // 1. promptFeedback 安全策略拦截
        let prompt_feedback = json!({
            "promptFeedback": {
                "blockReason": "SAFETY"
            }
        });
        let diag = extract_image_generation_diagnostic(&prompt_feedback);
        assert_eq!(diag.status, StatusCode::BAD_REQUEST);
        assert!(diag.is_safety_or_policy);
        assert!(diag.message.contains("blockReason: SAFETY"));

        // 2. candidate finishReason 安全策略拦截
        let cand_safety = json!({
            "candidates": [{
                "finishReason": "SAFETY"
            }]
        });
        let diag = extract_image_generation_diagnostic(&cand_safety);
        assert_eq!(diag.status, StatusCode::BAD_REQUEST);
        assert!(diag.is_safety_or_policy);
        assert!(diag.message.contains("finishReason: SAFETY"));

        // 3. candidate 文本拒答部件
        let text_refusal = json!({
            "candidates": [{
                "content": {
                    "parts": [{
                        "text": "I cannot create images of real people."
                    }]
                },
                "finishReason": "STOP"
            }]
        });
        let diag = extract_image_generation_diagnostic(&text_refusal);
        assert_eq!(diag.status, StatusCode::BAD_REQUEST);
        assert!(diag.is_safety_or_policy);
        assert!(diag
            .message
            .contains("I cannot create images of real people."));

        // 4. 空候选集
        let empty_cand = json!({
            "candidates": []
        });
        let diag = extract_image_generation_diagnostic(&empty_cand);
        assert_eq!(diag.status, StatusCode::BAD_GATEWAY);
        assert!(!diag.is_safety_or_policy);
        assert!(diag.message.contains("empty candidates array"));

        // 5. 嵌套 upstream error
        let upstream_err = json!({
            "error": {
                "message": "Resource exhausted"
            }
        });
        let diag = extract_image_generation_diagnostic(&upstream_err);
        assert_eq!(diag.status, StatusCode::BAD_GATEWAY);
        assert!(!diag.is_safety_or_policy);
        assert!(diag.message.contains("Resource exhausted"));
    }

    #[test]
    fn responses_compat_accepts_optional_type_and_string_or_array_content() {
        let string_message = json!({
            "role": "system",
            "content": "Follow the system instructions."
        });
        let array_message = json!({
            "role": "user",
            "content": [{"type": "input_text", "text": "Continue planning."}]
        });

        assert_eq!(responses_input_item_type(&string_message), "message");
        assert_eq!(
            responses_message_parts(&mut string_message.clone()).0,
            vec!["Follow the system instructions."]
        );
        assert_eq!(
            responses_message_parts(&mut array_message.clone()).0,
            vec!["Continue planning."]
        );

        let converted = convert_codex_to_openai_request(json!({
            "input": [
                string_message,
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "Previous output."}]
                },
                array_message
            ]
        }));

        assert_eq!(
            converted["messages"],
            json!([
                {"role": "system", "content": "Follow the system instructions."},
                {"role": "assistant", "content": "Previous output."},
                {"role": "user", "content": "Continue planning."}
            ])
        );
    }

    #[test]
    fn chat_responses_compat_preserves_multiturn_roles_in_input_array() {
        let converted = convert_codex_to_openai_request(json!({
            "model": "gemini-2.5-pro",
            "instructions": "Stay in character.",
            "input": [
                {"role": "user", "content": "Who are you?"},
                {"role": "assistant", "content": "I am Character A."},
                {"role": "user", "content": "Describe the room."},
                {"role": "assistant", "content": "There is a table."},
                {"role": "user", "content": "What color is the window?"}
            ]
        }));

        assert_eq!(
            converted["messages"],
            json!([
                {"role": "system", "content": "Stay in character."},
                {"role": "user", "content": "Who are you?"},
                {"role": "assistant", "content": "I am Character A."},
                {"role": "user", "content": "Describe the room."},
                {"role": "assistant", "content": "There is a table."},
                {"role": "user", "content": "What color is the window?"}
            ])
        );
        assert!(converted.get("input").is_none());
        assert!(converted.get("instructions").is_none());

        let request: OpenAIRequest =
            serde_json::from_value(converted).expect("converted Chat request");
        let (upstream, _, _, _) =
            transform_openai_request(&request, "test-project", "gemini-2.5-pro", None);
        let roles = upstream["request"]["contents"]
            .as_array()
            .expect("Gemini contents")
            .iter()
            .map(|content| content["role"].as_str().expect("content role"))
            .collect::<Vec<_>>();
        assert_eq!(roles, ["user", "model", "user", "model", "user"]);
    }

    #[test]
    fn chat_responses_compat_keeps_string_input() {
        let converted = convert_codex_to_openai_request(json!({
            "model": "gemini-2.5-pro",
            "instructions": "Answer briefly.",
            "input": "What is the next step?"
        }));

        assert_eq!(
            converted["messages"],
            json!([
                {"role": "system", "content": "Answer briefly."},
                {"role": "user", "content": "What is the next step?"}
            ])
        );
    }

    #[test]
    fn responses_tool_output_image_is_sent_as_inline_data() {
        let converted = convert_codex_to_openai_request(json!({
            "model": "gemini-3.7-flash-high",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "Generate an image."}]
                },
                {
                    "type": "function_call",
                    "call_id": "call_image",
                    "name": "view_image",
                    "arguments": "{}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_image",
                    "output": [
                        {"type": "input_text", "text": "image generated"},
                        {"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="}
                    ]
                }
            ]
        }));
        assert!(converted.get("input").is_none());
        let request: OpenAIRequest =
            serde_json::from_value(converted).expect("valid OpenAI request");

        let (upstream, _, _, _) =
            transform_openai_request(&request, "project", "gemini-3.7-flash-high", None);
        let parts = upstream["request"]["contents"]
            .as_array()
            .expect("contents")
            .iter()
            .flat_map(|content| content["parts"].as_array().expect("content parts").iter())
            .collect::<Vec<_>>();
        let function_response = parts
            .iter()
            .find(|part| part.get("functionResponse").is_some())
            .expect("function response");
        let inline_data = parts
            .iter()
            .find(|part| part.get("inlineData").is_some())
            .expect("inline image data");

        assert_eq!(
            function_response["functionResponse"]["response"]["output"],
            "image generated"
        );
        assert!(!function_response.to_string().contains("data:image/"));
        assert_eq!(inline_data["inlineData"]["mimeType"], "image/png");
        assert_eq!(inline_data["inlineData"]["data"], "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==");
    }

    #[test]
    fn pure_image_tool_history_keeps_small_placeholder() {
        let history = json!({
            "type": "function_call_output",
            "call_id": "call_image",
            "output": [{
                "type": "input_image",
                "image_url": "data:image/png;base64,AQ=="
            }]
        });
        let expected = json!({
            "type": "function_call_output",
            "call_id": "call_image",
            "output": [{
                "type": "input_text",
                "text": "[historical image omitted]"
            }]
        });

        let borrowed = history_without_inline_media(&history);
        let moved = into_history_without_inline_media(history).expect("bounded history");
        assert_eq!(borrowed, expected);
        assert_eq!(moved, expected);
        assert!(!borrowed.to_string().contains("base64"));
    }

    #[test]
    fn responses_data_url_metadata_and_byte_limits() {
        assert_eq!(
            validate_responses_image_data_url("data:image/png;BASE64,AQ==", 1, 0)
                .expect("uppercase base64 token"),
            1
        );
        let encoded = "AAAA".repeat(MAX_INPUT_IMAGE_BYTES / 3 + 1);
        assert_eq!(
            validate_responses_image_data_url(&format!("data:image/png;BASE64,{encoded}"), 1, 0)
                .unwrap_err(),
            format!(
                "Input image is too large: maximum decoded size is {} bytes",
                MAX_INPUT_IMAGE_BYTES
            )
        );
        assert!(validate_responses_image_data_url(
            "data:image/png;BASE64,AQ==",
            1,
            MAX_TOTAL_INPUT_IMAGE_BYTES
        )
        .unwrap_err()
        .starts_with("Total input image data is too large"));
        assert!(
            validate_input_image_limits(100, 2 * 1024 * 1024, MAX_TOTAL_INPUT_IMAGE_BYTES).is_ok()
        );
        assert!(
            validate_input_image_limits(100, 2 * 1024 * 1024, MAX_TOTAL_INPUT_IMAGE_BYTES + 1)
                .is_err()
        );

        // 当开启多模态保鲜滑窗时，多张合法图片累积超过 32MB 应在入口放行交由 Pipeline 裁剪；
        // 当关闭滑窗时，入口应严格拦截累积超限。
        let chunk_b64 = "AAAA".repeat((12 * 1024 * 1024) / 3); // 单张 12MB (< 20MB 单图上限)
        let data_url = format!("data:image/png;base64,{chunk_b64}");
        let multi_turn_input = json!([
            {
                "type": "function_call_output",
                "call_id": "call_1",
                "output": [{ "type": "input_image", "image_url": data_url.clone() }]
            },
            {
                "type": "function_call_output",
                "call_id": "call_2",
                "output": [{ "type": "input_image", "image_url": data_url.clone() }]
            },
            {
                "type": "function_call_output",
                "call_id": "call_3",
                "output": [{ "type": "input_image", "image_url": data_url }]
            }
        ]);
        assert!(
            validate_responses_input_image_limits_with_mode(Some(&multi_turn_input), true).is_ok(),
            "Sliding window enabled should defer cumulative historical total to InboundThinkingPipeline"
        );
        assert!(
            validate_responses_input_image_limits_with_mode(Some(&multi_turn_input), false)
                .unwrap_err()
                .starts_with("Total input image data is too large"),
            "Sliding window disabled must enforce cumulative limit at ingress"
        );
    }

    #[tokio::test]
    async fn cancelled_response_drops_pending_session_save() {
        let response_id = format!("resp-cancelled-{}", uuid::Uuid::new_v4());
        let save_response_id = response_id.clone();
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let save_task = tokio::spawn(save_session_unless_response_cancelled(ack_tx, async move {
            entered_tx.send(()).expect("save future entered");
            std::future::pending::<()>().await;
            crate::proxy::http_session_store::save_session_delta(
                save_response_id,
                None,
                vec![json!({"id": "cancelled-user"})],
                Vec::new(),
                String::new(),
                "gemini-pro-agent".to_string(),
                "routing-cancelled".to_string(),
            )
            .await;
        }));

        entered_rx.await.expect("save future is waiting");
        drop(ack_rx);
        tokio::time::timeout(std::time::Duration::from_secs(1), save_task)
            .await
            .expect("cancelled save task exits")
            .expect("save task");
        assert!(crate::proxy::http_session_store::get_session(&response_id)
            .await
            .is_none());
    }

    #[test]
    fn responses_compat_rewrites_only_terminal_plain_text_assistant_prefill() {
        let mut plain_text = vec![json!({
            "role": "assistant",
            "content": "Choose the next action."
        })];
        assert!(rewrite_terminal_assistant_prefill(&mut plain_text));
        assert_eq!(plain_text[0]["role"], "user");

        let unchanged_messages = [
            json!({"role": "assistant", "content": "   "}),
            json!({
                "role": "assistant",
                "content": [{
                    "type": "image_url",
                    "image_url": {"url": "data:image/png;base64,AA=="}
                }]
            }),
            json!({
                "role": "assistant",
                "content": "Call a tool.",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "query_memory", "arguments": "{}"}
                }]
            }),
        ];
        for original in unchanged_messages {
            let mut messages = vec![original.clone()];
            assert!(!rewrite_terminal_assistant_prefill(&mut messages));
            assert_eq!(messages[0], original);
        }

        let mut non_terminal = vec![
            json!({"role": "assistant", "content": "Earlier output."}),
            json!({"role": "user", "content": "Latest input."}),
        ];
        assert!(!rewrite_terminal_assistant_prefill(&mut non_terminal));
        assert_eq!(non_terminal[0]["role"], "assistant");

        let converted = convert_codex_to_openai_request(json!({
            "input": [{
                "role": "assistant",
                "content": "Choose the next action."
            }]
        }));
        assert_eq!(
            converted["messages"],
            json!([{"role": "user", "content": "Choose the next action."}])
        );
    }

    #[test]
    fn responses_compat_drops_only_leading_orphan_tool_history() {
        let mut messages = vec![
            json!({"role": "system", "content": "Plan safely."}),
            json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call_orphan",
                    "type": "function",
                    "function": {"name": "reply", "arguments": "{}"}
                }]
            }),
            json!({
                "role": "tool",
                "tool_call_id": "call_orphan",
                "content": "done"
            }),
            json!({"role": "user", "content": "Latest message"}),
            json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call_valid",
                    "type": "function",
                    "function": {"name": "query_memory", "arguments": "{}"}
                }]
            }),
            json!({
                "role": "tool",
                "tool_call_id": "call_valid",
                "content": "result"
            }),
        ];

        assert_eq!(drop_leading_orphan_tool_history(&mut messages), 2);
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[2]["tool_calls"][0]["id"], "call_valid");
        assert_eq!(messages[3]["tool_call_id"], "call_valid");

        let mut ordinary_history = vec![
            json!({"role": "system", "content": "Plan safely."}),
            json!({"role": "assistant", "content": "Earlier answer"}),
            json!({"role": "user", "content": "Latest message"}),
        ];
        let original = ordinary_history.clone();
        assert_eq!(drop_leading_orphan_tool_history(&mut ordinary_history), 0);
        assert_eq!(ordinary_history, original);
    }

    #[test]
    fn responses_compat_emits_standard_text_reasoning_and_function_calls() {
        let chat_response = serde_json::from_value(json!({
            "id": "chatcmpl_test",
            "object": "chat.completion",
            "created": 1,
            "model": "gemini-3.6-flash-high",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Visible answer",
                    "reasoning_content": "Internal analysis",
                    "tool_calls": [{
                        "id": "call_reply",
                        "type": "function",
                        "function": {
                            "name": "reply",
                            "arguments": "{\"msg_id\":\"1\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15
            }
        }))
        .expect("valid OpenAI response fixture");

        let response = convert_chat_response_to_responses(&chat_response, false);
        assert_eq!(response["object"], "response");
        assert_eq!(response["output"][0]["type"], "reasoning");
        assert_eq!(
            response["output"][0]["summary"][0]["text"],
            "Internal analysis"
        );
        assert_eq!(response["output"][1]["type"], "message");
        assert_eq!(response["output"][1]["content"][0]["type"], "output_text");
        assert_eq!(
            response["output"][1]["content"][0]["text"],
            "Visible answer"
        );
        assert_eq!(response["output"][2]["type"], "function_call");
        assert_eq!(response["output"][2]["call_id"], "call_reply");
        assert_eq!(response["output"][2]["name"], "reply");
        assert!(response["output"][1]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| !text.contains("Internal analysis")));
    }

    #[test]
    fn responses_compat_restores_mcp_namespace_fields() {
        let chat_response = serde_json::from_value(json!({
            "id": "chatcmpl_mcp",
            "object": "chat.completion",
            "created": 1,
            "model": "gemini-4-hydrogen-high",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_mcp",
                        "type": "function",
                        "function": {
                            "name": "mcp__node_repl__js",
                            "arguments": "{\"code\":\"1+1\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15
            }
        }))
        .expect("valid OpenAI response fixture");

        let response = convert_chat_response_to_responses(&chat_response, false);
        let function_call = response["output"]
            .as_array()
            .and_then(|output| output.iter().find(|item| item["type"] == "function_call"))
            .expect("function call output");

        assert_eq!(function_call["name"], "js");
        assert_eq!(function_call["namespace"], "mcp__node_repl");
        assert!(!function_call.to_string().contains("mcp__node_repl__js"));
    }

    #[test]
    fn test_unwrap_outer_code_fence_safety() {
        use super::unwrap_outer_code_fence_if_structured;

        // 1. 裸 JSON：安全透传，原样返回
        let bare = r#"{"title": "Bug Fix", "description": "Fixes issue #3710"}"#;
        assert_eq!(unwrap_outer_code_fence_if_structured(bare), bare);

        // 2. 被 ```json ... ``` 严格包裹：整包解壳
        let wrapped_json =
            "```json\n{\"title\": \"Bug Fix\", \"description\": \"Fixes issue #3710\"}\n```";
        assert_eq!(unwrap_outer_code_fence_if_structured(wrapped_json), bare);

        // 3. 被 ``` ... ``` 严格包裹（无语言标识）：整包解壳
        let wrapped_plain =
            "```\n{\"title\": \"Bug Fix\", \"description\": \"Fixes issue #3710\"}\n```";
        assert_eq!(unwrap_outer_code_fence_if_structured(wrapped_plain), bare);

        // 4. 【零误杀保障】常规代码块：非 JSON 代码绝不破坏
        let non_json = "```rust\nfn main() { println!(\"Hello\"); }\n```";
        assert_eq!(unwrap_outer_code_fence_if_structured(non_json), non_json);

        // 5. 【零误杀保障】字段内部包含反引号代码块的合法 JSON：绝不被内部反引号误杀
        let inner_with_backticks = r#"{"title":"Summary","code":"```ts\nconst x = 1;\n```"}"#;
        assert_eq!(
            unwrap_outer_code_fence_if_structured(inner_with_backticks),
            inner_with_backticks
        );

        // 6. 前后带有自然语言说明（非整包围栏包裹）：解壳函数保持原样返回
        let conversational = "Here is the result:\n```json\n{\"a\":1}\n```\nHope it helps!";
        assert_eq!(
            unwrap_outer_code_fence_if_structured(conversational),
            conversational
        );

        // 7. [Issue #3951] 支持 ```JSON 大写与单行紧凑包裹
        let wrapped_uppercase = "```JSON\n{\"status\": \"ok\"}\n```";
        assert_eq!(
            unwrap_outer_code_fence_if_structured(wrapped_uppercase),
            "{\"status\": \"ok\"}"
        );
        let wrapped_compact = "```json{\"status\": \"ok\"}```";
        assert_eq!(
            unwrap_outer_code_fence_if_structured(wrapped_compact),
            "{\"status\": \"ok\"}"
        );
    }

    #[test]
    fn test_is_request_structured_output_supports_both_string_and_object_format_issue_3951() {
        use super::is_request_structured_output;
        use crate::proxy::mappers::openai::models::OpenAIRequest;

        // 1. 对象语法：{"type": "json_object"}
        let req_obj: OpenAIRequest = serde_json::from_value(json!({
            "model": "gemini-3.8-flash-tiered",
            "messages": [{"role": "user", "content": "Return json"}],
            "response_format": {"type": "json_object"}
        }))
        .unwrap();
        assert!(is_request_structured_output(&req_obj));

        // 2. 字符串语法： "json_object"
        let req_str: OpenAIRequest = serde_json::from_value(json!({
            "model": "gemini-3.8-flash-tiered",
            "messages": [{"role": "user", "content": "Return json"}],
            "response_format": "json_object"
        }))
        .unwrap();
        assert!(is_request_structured_output(&req_str));

        // 3. json_schema 语法
        let req_schema: OpenAIRequest = serde_json::from_value(json!({
            "model": "gemini-3.8-flash-tiered",
            "messages": [{"role": "user", "content": "Return schema"}],
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "result",
                    "schema": {"type": "object"}
                }
            }
        }))
        .unwrap();
        assert!(is_request_structured_output(&req_schema));

        // 4. 普通文本：无 response_format
        let req_plain: OpenAIRequest = serde_json::from_value(json!({
            "model": "gemini-3.8-flash-tiered",
            "messages": [{"role": "user", "content": "Hello"}]
        }))
        .unwrap();
        assert!(!is_request_structured_output(&req_plain));
    }

    #[test]
    fn test_convert_chat_response_to_responses_structured_vs_normal() {
        use super::convert_chat_response_to_responses;

        let wrapped_json =
            "```json\n{\"title\": \"Issue 3710\", \"description\": \"Structured outputs\"}\n```";
        let bare_json = "{\"title\": \"Issue 3710\", \"description\": \"Structured outputs\"}";

        let chat_response = serde_json::from_value(json!({
            "id": "chatcmpl_title",
            "object": "chat.completion",
            "created": 1,
            "model": "gemini-3.8-flash-high",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": wrapped_json,
                    "reasoning_content": null
                },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 10, "total_tokens": 15 }
        }))
        .expect("chat response");

        // is_structured_output = true: 剥离整包外层围栏，输出可供客户端原生 JSON.parse 解析的裸 JSON
        let structured_val = convert_chat_response_to_responses(&chat_response, true);
        let out_text = structured_val["output"][0]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert_eq!(out_text, bare_json);
        assert!(serde_json::from_str::<serde_json::Value>(out_text).is_ok());

        // is_structured_output = false (普通聊天会话): 100% 原始呈现，绝不剥离或丢弃
        let normal_val = convert_chat_response_to_responses(&chat_response, false);
        assert_eq!(
            normal_val["output"][0]["content"][0]["text"]
                .as_str()
                .unwrap(),
            wrapped_json
        );
    }

    #[test]
    fn test_convert_chat_response_to_responses_preserves_content_filter_and_refusal() {
        use super::convert_chat_response_to_responses;

        let chat_response = serde_json::from_value(json!({
            "id": "chatcmpl_safety",
            "object": "chat.completion",
            "created": 1,
            "model": "gemini-3.5-pro",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "refusal": "Request was blocked by safety policy (blockReason: SAFETY): Sensitive request"
                },
                "finish_reason": "content_filter",
                "safety_rejection": {
                    "source": "prompt_feedback",
                    "blockReason": "SAFETY",
                    "blockReasonMessage": "Sensitive request",
                    "safetyRatings": [{ "category": "HARM_CATEGORY_DANGEROUS_CONTENT", "probability": "HIGH" }]
                }
            }],
            "usage": { "prompt_tokens": 18, "completion_tokens": 0, "total_tokens": 18 }
        }))
        .expect("chat response");

        let resp = convert_chat_response_to_responses(&chat_response, false);
        assert_eq!(resp["status"], "incomplete");
        assert_eq!(resp["incomplete_details"]["reason"], "content_filter");
        assert_eq!(
            resp["incomplete_details"]["details"]["blockReason"],
            "SAFETY"
        );
        assert_eq!(
            resp["incomplete_details"]["details"]["blockReasonMessage"],
            "Sensitive request"
        );
        assert!(resp["error"].is_null());
        assert_eq!(resp["output"][0]["status"], "incomplete");
        assert_eq!(resp["output"][0]["content"][0]["type"], "refusal");
        assert!(resp["output"][0]["content"][0]["refusal"]
            .as_str()
            .unwrap()
            .contains("blockReason: SAFETY"));
        assert_eq!(resp["usage"]["input_tokens"], 18);
    }

    #[test]
    fn test_responses_api_text_format_and_pipeline_tool_suppression() {
        use super::convert_codex_to_openai_request;
        use crate::proxy::mappers::openai::models::OpenAIRequest;
        use crate::proxy::mappers::openai::request::transform_openai_request_with_session;
        use crate::proxy::pipeline::InboundThinkingPipeline;

        let input = json!({
            "model": "gpt-6-luna",
            "reasoning": { "effort": "low" },
            "text": {
                "format": {
                    "type": "json_schema",
                    "name": "codex_output_schema",
                    "strict": true,
                    "schema": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" },
                            "description": { "type": "string" }
                        },
                        "required": ["title", "description"],
                        "additionalProperties": false
                    }
                }
            },
            "tools": [{
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read file contents",
                    "parameters": { "type": "object" }
                }
            }],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": "Summarize this session."
                }
            ]
        });

        let converted = convert_codex_to_openai_request(input);
        let openai_req: OpenAIRequest =
            serde_json::from_value(converted).expect("deserialize OpenAIRequest");

        let (mut gemini_payload, _, _, _) = transform_openai_request_with_session(
            &openai_req,
            "proj-test",
            "gemini-3.8-flash-high",
            None,
            "sess-test",
            Some("sess-test"),
            true,
            false,
        );

        let inner_req = &mut gemini_payload["request"];

        // 1. 验证适配器层提取 text.format 并映射为 responseMimeType 与 responseSchema
        assert_eq!(
            inner_req["generationConfig"]["responseMimeType"],
            "application/json"
        );
        assert_eq!(
            inner_req["generationConfig"]["responseSchema"]["type"],
            "object"
        );
        // 2. 验证 low effort 将 thinkingBudget 约束为 1024
        assert_eq!(
            inner_req["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            1024
        );

        // 3. 验证 Pipeline 统一拓扑对齐与工具抑制 (Pipeline First)
        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            inner_req,
            "gemini-3.8-flash-high",
            None,
        );
        assert!(
            inner_req.get("tools").is_none(),
            "tools must be suppressed by pipeline when responseSchema is active"
        );
    }

    #[test]
    fn identifies_codex_transcript_only_assistant_messages() {
        let thought = json!({
            "type": "message",
            "id": "msg_thought_abc_0",
            "role": "assistant",
            "phase": "commentary",
            "content": [{"type": "output_text", "text": "thinking"}],
        });
        let normal_commentary = json!({
            "type": "message",
            "role": "assistant",
            "phase": "commentary",
            "content": [{"type": "output_text", "text": "progress"}],
        });
        let contaminated_final = json!({
            "type": "message",
            "role": "assistant",
            "phase": "final_answer",
            "content": [{"type": "output_text", "text": "**Thinking**\n\nlegacy thought"}],
        });
        let clean_final = json!({
            "type": "message",
            "role": "assistant",
            "phase": "final_answer",
            "content": [{"type": "output_text", "text": "done"}],
        });

        assert!(is_codex_transcript_only_assistant_message(
            &thought, "thinking"
        ));
        assert!(!is_codex_transcript_only_assistant_message(
            &normal_commentary,
            "progress"
        ));
        assert!(is_codex_transcript_only_assistant_message(
            &contaminated_final,
            "**Thinking**\n\nlegacy thought"
        ));
        assert!(!is_codex_transcript_only_assistant_message(
            &clean_final,
            "done"
        ));
    }

    #[test]
    fn test_codex_process_commentary_is_retained_in_request_messages() {
        let input = json!({
            "model": "gemini-2.5-pro",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "检查系统故障"}]
                },
                {
                    "type": "message",
                    "id": "msg_thought_123",
                    "role": "assistant",
                    "phase": "commentary",
                    "content": [{"type": "output_text", "text": "private thought"}]
                },
                {
                    "type": "message",
                    "id": "msg_comm_123",
                    "role": "assistant",
                    "phase": "commentary",
                    "content": [{"type": "output_text", "text": "概览显示 HTTP 502，接下来检查网关连接。"}]
                },
                {
                    "type": "function_call",
                    "id": "call_inspect",
                    "name": "inspect_case",
                    "arguments": "{\"case\":\"case_1\"}"
                }
            ]
        });

        let converted = convert_codex_to_openai_request(input);
        let messages = converted["messages"].as_array().expect("messages array");

        // 验证：user 消息存在
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[0]["content"], "检查系统故障");

        // 验证：私有思考 msg_thought_123 被成功过滤，未进入 messages
        assert!(messages
            .iter()
            .all(|m| m.get("content").and_then(Value::as_str) != Some("private thought")));

        // 验证：普通进度 commentary 消息被成功保留
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(
            messages[1]["content"],
            "概览显示 HTTP 502，接下来检查网关连接。"
        );

        // 验证：工具调用正常跟随
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(
            messages[2]["tool_calls"][0]["function"]["name"],
            "inspect_case"
        );
    }

    #[test]
    fn generation_image_extension_adds_single_and_array_images_in_order() {
        let single = json!("data:image/png;base64,AQ==");
        let single_images = parse_generation_input_images(Some(&single)).expect("single data URL");
        let single_parts = build_image_contents("prompt".to_string(), &single_images, None);
        assert_eq!(single_parts.len(), 2);
        assert_eq!(single_parts[1]["inlineData"]["data"], "AQ==");

        let multiple = json!(["data:image/png;base64,AQ==", "data:image/jpeg;base64,Ag=="]);
        let multiple_images =
            parse_generation_input_images(Some(&multiple)).expect("ordered data URL array");
        let multiple_parts = build_image_contents("prompt".to_string(), &multiple_images, None);
        assert_eq!(multiple_parts.len(), 3);
        assert_eq!(multiple_parts[1]["inlineData"]["data"], "AQ==");
        assert_eq!(multiple_parts[2]["inlineData"]["data"], "Ag==");
    }

    #[test]
    fn generation_without_image_remains_text_only() {
        let images =
            parse_generation_input_images(None).expect("absent image is standard text-to-image");
        let parts = build_image_contents("prompt".to_string(), &images, None);
        assert_eq!(parts, vec![json!({"text": "prompt"})]);
    }

    #[test]
    fn generation_image_extension_rejects_invalid_or_remote_inputs() {
        let invalid_inputs = [
            json!("https://example.invalid/image.png"),
            json!("data:text/plain;base64,AQ=="),
            json!("data:image/png;base64,not-base64"),
            json!([]),
            json!(["data:image/png;base64,AQ==", 2]),
        ];
        for input in invalid_inputs {
            assert!(parse_generation_input_images(Some(&input)).is_err());
        }

        let oversized = Value::Array(vec![json!(format!(
            "data:image/png;base64,{}",
            "AAAA".repeat(MAX_INPUT_IMAGE_BYTES / 3 + 1)
        ))]);
        assert!(parse_generation_input_images(Some(&oversized)).is_err());
        assert!(validate_input_image_limits(1, MAX_INPUT_IMAGE_BYTES + 1, 0).is_err());
        assert!(validate_input_image_limits(1, 1, MAX_TOTAL_INPUT_IMAGE_BYTES + 1).is_err());

        assert!(generation_image_size_param(&json!({"imageSize": 4})).is_err());
    }

    #[test]
    fn edit_image_fields_preserve_all_supported_forms_in_arrival_order() {
        let field_names = [
            "image",
            "image",
            "image[]",
            "image[]",
            "image1",
            "image2",
            "imageSize",
            "image_size",
            "imageReference",
        ];
        let accepted: Vec<(usize, &str)> = field_names
            .iter()
            .enumerate()
            .filter(|(_, name)| is_edit_image_field(name))
            .map(|(index, name)| (index, *name))
            .collect();
        assert_eq!(
            accepted,
            vec![
                (0, "image"),
                (1, "image"),
                (2, "image[]"),
                (3, "image[]"),
                (4, "image1"),
                (5, "image2"),
            ]
        );
    }

    #[test]
    fn edit_aspect_ratio_priority_preserves_suffix_without_explicit_size() {
        use crate::proxy::mappers::common_utils::try_parse_image_config_with_params;

        let suffix_input = edit_size_input(None, None);
        let (suffix_config, _) = try_parse_image_config_with_params(
            "gemini-3.1-flash-image-16x9",
            suffix_input,
            None,
            None,
        )
        .expect("model suffix config");
        assert_eq!(suffix_config["aspectRatio"], "16:9");

        let explicit_input = edit_size_input(Some("4:3"), Some("1280x720"));
        let (explicit_config, _) = try_parse_image_config_with_params(
            "gemini-3.1-flash-image-16x9",
            explicit_input,
            None,
            None,
        )
        .expect("explicit aspect ratio config");
        assert_eq!(explicit_config["aspectRatio"], "4:3");
    }

    #[test]
    fn edit_flash_model_is_used_for_account_selection_and_resolved_upstream_body() {
        use crate::proxy::mappers::common_utils::try_parse_image_config_with_params;

        let (image_config, model_to_use) =
            try_parse_image_config_with_params("gemini-3.1-flash-image", None, None, None)
                .expect("flash edit model config");
        assert_eq!(
            image_account_selection_target(&model_to_use),
            "gemini-3.1-flash-image"
        );

        let body = build_image_edit_body(
            "project".to_string(),
            "account-resolved-image-model",
            json!([{"text": "prompt"}])
                .as_array()
                .cloned()
                .expect("parts"),
            image_config,
        );
        assert_eq!(body["model"], "account-resolved-image-model");
    }
}

#[cfg(test)]
mod variant_tests {
    use crate::proxy::common::variant_mapping;
    use crate::proxy::mappers::openai::models::ThinkingConfig;

    #[test]
    fn openai_opus_preserves_client_budget_when_present() {
        let client_budget = Some(32_768);
        let spec = variant_mapping::resolve("claude-opus-4-6-thinking", client_budget)
            .expect("Claude Opus 4.6 thinking must resolve");
        let request_thinking = ThinkingConfig {
            thinking_type: Some("enabled".to_string()),
            budget_tokens: Some(spec.effective_thinking_budget(client_budget) as i64),
            effort: None,
        };

        assert_eq!(
            request_thinking.budget_tokens,
            client_budget.map(|v| v as i64)
        );
    }

    #[test]
    fn openai_opus_falls_back_to_spec_budget_when_client_budget_is_absent() {
        let client_budget = None;
        let spec = variant_mapping::resolve("claude-opus-4-6-thinking", client_budget)
            .expect("Claude Opus 4.6 thinking must resolve");
        let request_thinking = ThinkingConfig {
            thinking_type: Some("enabled".to_string()),
            budget_tokens: Some(spec.effective_thinking_budget(client_budget) as i64),
            effort: None,
        };

        assert_eq!(request_thinking.budget_tokens, Some(1_024));
    }
}

fn codex_ledger_from_body(
    body: &Value,
) -> Option<crate::proxy::mappers::openai::interaction_ledger::InteractionLedger> {
    crate::proxy::mappers::openai::interaction_ledger::build_codex_interaction_ledger(
        body.get("input"),
        body.get("instructions").and_then(|v| v.as_str()),
        body.get("session_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        body.get("previous_response_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    )
}

fn responses_routing_session_id(
    explicit_session_id: Option<&str>,
    previous_response_id: Option<&str>,
    stored_routing_session_id: Option<&str>,
    response_id: &str,
) -> String {
    explicit_session_id
        .filter(|id| !id.is_empty())
        .or(stored_routing_session_id.filter(|id| !id.is_empty()))
        .or(previous_response_id.filter(|id| !id.is_empty()))
        .unwrap_or(response_id)
        .to_string()
}

fn strip_codex_step_markers(content: &str) -> String {
    if !content.contains("[codex-turn:") {
        return content.to_string();
    }
    let had_trailing_newline = content.ends_with('\n');
    let mut cleaned = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("[codex-turn:")
            && trimmed.contains(" step:")
            && trimmed.contains(" type:")
            && trimmed.ends_with(']')
        {
            continue;
        }
        cleaned.push(line);
    }
    let mut res = cleaned.join("\n");
    if had_trailing_newline && !res.ends_with('\n') {
        res.push('\n');
    }
    res
}

pub async fn handle_chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap, // [CHANGED] Extract headers
    upstream_recorder: Option<
        axum::extract::Extension<crate::proxy::monitor::UpstreamRequestBodyHolder>,
    >,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
    Json(mut body): Json<Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let clean_start = std::time::Instant::now();
    // [NEW] Check for Image Model Redirection
    let model_name = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    if let (Some(ctx), Some(identity)) = (
        crate::proxy::pipeline::budget::current(),
        user_identity.as_ref(),
    ) {
        ctx.set_model_access(identity.model_access.clone(), &model_name);
    }
    // [FIX] Only redirect non-native image aliases (dall-e / midjourney) to the
    // images-generations shim. Native Gemini image models (gemini-3-pro-image*) must
    // flow through the normal pipeline (transform_openai_request -> resolve_request_config),
    // which correctly sets requestType=image_gen, imageConfig (size/aspect ratio), sessionId,
    // structured requestId and per-account dynamic model resolution — matching the official
    // Antigravity client. The old shim dropped `size` and built a divergent upstream body,
    // which caused image generation to silently fail for gemini-3-pro-image.
    if (model_name.contains("image")
        || model_name.contains("dall-e")
        || model_name.contains("midjourney"))
        && !model_name.contains("gemini")
    {
        tracing::info!(
            "[ChatRedirection] Redirecting model {} to image generations",
            model_name
        );
        return intercept_chat_to_image(
            state,
            headers,
            user_identity
                .as_ref()
                .map(|identity| identity.token_id.clone()),
            user_identity
                .as_ref()
                .and_then(|id| id.allowed_accounts())
                .cloned(),
            body,
            &model_name,
        )
        .await;
    }

    let allowed_accounts = user_identity
        .as_ref()
        .and_then(|id| id.allowed_accounts())
        .cloned();

    // [MODEL GATE] 入站模型闸门：缺失/不存在 → 404 model not exist；全池无配额 → 502 no quota accounts
    // 门禁已统一完成自定义映射、后台模型与 auto:* 解析；下方直接复用结果，避免二次解析。
    let gated = match crate::proxy::handlers::common::enforce_model_gate_resolved_scoped(
        &state,
        Some(body.get("model").and_then(|v| v.as_str()).unwrap_or("")),
        "openai",
        upstream_recorder.as_ref().map(|recorder| &recorder.0),
        allowed_accounts.as_ref(),
    )
    .await
    {
        Ok(gated) => gated,
        Err(rejection) => return Ok(rejection),
    };
    if let Err(rejection) = crate::proxy::handlers::common::enforce_token_model_access(
        user_identity.as_ref().map(|e| &e.0),
        body.get("model").and_then(|v| v.as_str()).unwrap_or(""),
        Some(&gated.model),
        "openai",
        upstream_recorder.as_ref().map(|recorder| &recorder.0),
    ) {
        return Ok(rejection);
    }

    let debug_cfg = state.debug_logging.read().await.clone();
    let original_body = debug_logger::is_enabled(&debug_cfg).then(|| {
        crate::proxy::payload_audit::reorder_payload_fields(&debug_value_without_inline_data(&body))
    });

    // [FIX] 自动检测并转换 Responses 格式
    // 如果请求包含 instructions 或 input 但没有 messages，则认为是 Responses 格式。
    // 必须复用完整转换器，不能把 input 数组序列化成一条 user 文本，否则会
    // 丢失 system/user/assistant 的角色边界，导致 Gemini 重放整段历史而不是
    // 继续最新一轮对话。
    let is_responses_format = !body.get("messages").is_some()
        && (body.get("instructions").is_some() || body.get("input").is_some());

    if is_responses_format {
        debug!("Detected Responses API format, converting with structured role preservation");
        body = convert_codex_to_openai_request(body);
    }

    let normalized_interaction_ledger = body.get("_interaction_ledger").cloned();
    let session_hint = json!({
        "session_id": body.get("session_id").filter(|v| v.is_string()),
        "sessionId": body.get("sessionId").filter(|v| v.is_string()),
        "conversation_id": body.get("conversation_id").filter(|v| v.is_string()),
        "chat_id": body.get("chat_id").filter(|v| v.is_string()),
        "thread_id": body.get("thread_id").filter(|v| v.is_string()),
        "client_session_id": body.get("client_session_id").filter(|v| v.is_string()),
        "metadata": body.get("metadata").filter(|v| v.is_object()),
    });
    let mut openai_req: OpenAIRequest = serde_json::from_value(body)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Invalid request: {}", e)))?;
    // 保留原始请求名（含 -online 后缀供联网探测与审计），同时无条件复用门禁单次解析结果
    let original_requested_model = openai_req.model.clone();
    openai_req.model = gated.model.clone();

    // Safety: Ensure messages is not empty
    if openai_req.messages.is_empty() {
        debug!("Received request with empty messages, injecting fallback...");
        openai_req
            .messages
            .push(crate::proxy::mappers::openai::OpenAIMessage {
                role: "user".to_string(),
                content: Some(crate::proxy::mappers::openai::OpenAIContent::String(
                    " ".to_string(),
                )),
                reasoning_content: None,
                signature: None,
                tool_calls: None,
                tool_call_id: None,
                name: None,
                refusal: None,
            });
    }

    let clean_ms = clean_start.elapsed().as_micros() as f64 / 1000.0;
    // TTFT 单源口径：仅记录“首个上游数据块”；流式发头时写 -1。
    let mut ttft_ms = crate::proxy::pipeline::stream_peek::TTFT_UNKNOWN_MS;
    let mut headers_ms = 0.0f64;

    let trace_id = format!("req_{}", chrono::Utc::now().timestamp_subsec_millis());
    info!(
        "[{}] OpenAI Chat Request: {} | {} messages | stream: {}",
        trace_id,
        openai_req.model,
        openai_req.messages.len(),
        openai_req.stream
    );
    let mut force_rotate = false;

    if debug_logger::is_enabled(&debug_cfg) {
        if let Some(ledger) = normalized_interaction_ledger {
            let payload = json!({
                "kind": "normalized_interaction_ledger",
                "protocol": "openai",
                "trace_id": trace_id.clone(),
                "original_model": openai_req.model.clone(),
                "interaction_ledger": ledger,
            });
            debug_logger::write_exchange_payload(
                &debug_cfg,
                Some(&trace_id),
                "normalized_interaction_ledger",
                &payload,
            )
            .await;
        }

        // [FIX] 使用原始 body 副本记录日志，确保不丢失任何字段
        let original_payload = json!({
            "kind": "original_request",
            "protocol": "openai",
            "trace_id": trace_id,
            "original_model": openai_req.model,
            "request": original_body.as_ref(),
        });
        debug_logger::write_exchange_payload(
            &debug_cfg,
            Some(&trace_id),
            "original_request",
            &original_payload,
        )
        .await;
    }

    // [NEW] Detect Client Adapter
    let client_adapter = CLIENT_ADAPTERS
        .iter()
        .find(|a| a.matches(&headers))
        .cloned();
    if client_adapter.is_some() {
        debug!("[{}] Client Adapter detected", trace_id);
    }

    // [Variant] Resolve canonical model + variant → real model + real params.
    // Replace the client's model/thinking/max_tokens with verified real values so the
    // forwarded request matches the expected upstream format. OpenCode encodes the variant as
    // thinking.budget_tokens; we infer the tier from its magnitude.
    let model_lower = openai_req.model.to_lowercase();
    let is_v3_or_above = crate::proxy::model_specs::is_gemini_v3_or_above(&openai_req.model);
    let is_explicit_tier_model = model_lower.ends_with("-high")
        || model_lower.ends_with("-medium")
        || model_lower.ends_with("-low")
        || model_lower.ends_with("-extra-low");

    let thinking_inputs = openai_req.extract_thinking_inputs();
    let client_switch = thinking_inputs.client_switch();

    let raw_client_budget = thinking_inputs
        .raw_budget
        .filter(|&b| b > 0)
        .and_then(|b| u32::try_from(b).ok());

    // 客户端直控模式已下线：高世代/显式档位模型一律清理客户端预算，由流水线按官方结构体决定
    let client_budget = if is_v3_or_above || is_explicit_tier_model {
        if let Some(ref mut t) = openai_req.thinking {
            t.budget_tokens = None; // 清理客户端 budget_tokens，防止污染
        }
        if let Some(ref mut r) = openai_req.reasoning {
            r.max_tokens = None;
        }
        None
    } else {
        raw_client_budget
    };
    let effective_budget_hint = if is_explicit_tier_model || is_v3_or_above {
        None
    } else {
        client_budget
    };

    let raw_effort: Option<String> = thinking_inputs.effort.clone();
    let raw_effort_signal = raw_effort.clone().or_else(|| {
        if client_switch.is_disabled() {
            Some("none".to_string())
        } else {
            None
        }
    });
    let thinking_intent =
        crate::proxy::pipeline::resolve_thinking_intent(client_switch, raw_effort.as_deref());
    let effort_hint = thinking_intent.routing_effort.clone();
    let canonical_model = openai_req.model.clone();
    // [ROUTE SINGLE ENTRY] 路由只由 router 决定；variant 仅根据已路由的物理模型解析 spec。
    openai_req.model = crate::proxy::common::model_mapping::finalize_gated_model_route(
        &openai_req.model,
        gated.from_custom_route,
        effort_hint.as_deref(),
    );
    let variant_spec = crate::proxy::common::variant_mapping::resolve_spec_exact(
        &openai_req.model,
        effective_budget_hint,
    );
    if let Some(spec) = variant_spec {
        tracing::info!(
            "[{}] [Variant] canonical='{}' effort={:?} budget_hint={:?} -> real_model='{}' budget={} maxOut={}",
            trace_id,
            canonical_model,
            effort_hint,
            effective_budget_hint,
            spec.id,
            spec.thinking_budget,
            spec.max_output_tokens
        );
        openai_req.model = spec.id.to_string();
        if !spec.supports_thinking() {
            // 仅官方明确声明“不支持思考”的模型才丢掉工具（此前把 budget=0 误判为不支持思考）
            openai_req.thinking = None;
            openai_req.tools = None;
            openai_req.tool_choice = None;
        } else {
            openai_req.thinking = Some(crate::proxy::mappers::openai::models::ThinkingConfig {
                thinking_type: Some("enabled".to_string()),
                budget_tokens: spec.budget_tokens_option(None).map(|b| b as i64),
                // 保留客户端原始 effort/关闭信号，确保下游 configure_inbound_thinking 只做单次映射
                effort: raw_effort_signal.clone(),
            });
        }
        // 尊重客户端显式 max_tokens，只做官方硬顶收敛（不再无条件抬到官方上限）
        if let Some(client_max) = openai_req.max_tokens {
            // 单点硬顶在流水线：`configure_inbound_thinking` 会按官方 max_output_tokens
            // 收敛客户端显式值，这里只负责把客户端值写进统一 IR。
            openai_req.max_tokens = Some(client_max);
        }
    }

    let client_tool_names =
        crate::proxy::mappers::openai::request::extract_client_tool_names(&openai_req.tools);

    // 1. 获取 UpstreamClient (Clone handle)
    let upstream = state.upstream.clone();
    let text_scheduler = state.text_scheduler.clone();
    let mut text_permit: Option<crate::proxy::text_scheduler::TextPermit> = None;
    let image_scheduler = state.image_scheduler.clone();
    let text_scheduler = state.text_scheduler.clone();
    let request_timeout = state.request_timeout;
    let token_manager = state.token_manager;
    let pool_size = token_manager.len();
    // [FIX #3485] 自适应多账号池与单账号退避最大重试次数 (单账号3次，多账号整池两轮)
    let max_attempts = crate::proxy::handlers::common::calculate_max_retry_attempts(pool_size);

    let mut last_error = String::new();
    let mut last_email: Option<String> = None;
    let mut retry_state = RequestRetryState::default();
    let mut retry_credentials: Option<(String, String, String, String, u64)> = None;
    let mut attempted_accounts: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut image_permit = None;
    let mut text_permit: Option<crate::proxy::text_scheduler::TextPermit> = None;
    let mut failure_statuses = FailureStatusTracker::default();
    let mut used_attempts = 0;
    let mut retried_without_thinking = false;
    let mut heal_flags = crate::proxy::pipeline::AutoHealFlags::default();
    let mut degraded_gemini_body: Option<Value> = None;

    // 2. 模型路由解析 (移到循环外以支持在所有路径返回 X-Mapped-Model)
    let mapped_model = crate::proxy::common::model_mapping::finalize_gated_model_route(
        &openai_req.model,
        gated.from_custom_route,
        effort_hint.as_deref(),
    );
    let anchor = SessionManager::openai_content_anchor(&openai_req);
    let session_scope = crate::proxy::thinking_store::SessionScope::resolve(
        &headers,
        Some(&session_hint),
        None,
        anchor,
        user_identity
            .as_ref()
            .map(|identity| identity.token_id.as_str()),
    );
    let store_key = session_scope.store_key.clone();
    let affinity_key = session_scope.affinity_key.clone();
    openai_req.session_id = Some(store_key.clone());
    let client_session_id = session_scope.client_id.clone();

    while let Some(attempt) = next_rotation_attempt(
        &mut used_attempts,
        max_attempts,
        retry_credentials.is_some(),
    ) {
        // [Pipeline Terminal] 全局预算耗尽：统一记终态、补 last_error、直接退出轮换
        if crate::proxy::pipeline::terminal::gate_exhausted(
            "openai",
            attempt + 1,
            &mut failure_statuses,
            &mut last_error,
        ) {
            break;
        }

        let norm_start = std::time::Instant::now();
        // 将 OpenAI 工具转为 Value 数组以便探测联网
        let tools_val: Option<Vec<Value>> = openai_req
            .tools
            .as_ref()
            .map(|list| list.iter().cloned().collect());
        let config = crate::proxy::mappers::common_utils::resolve_request_config(
            &original_requested_model,
            &mapped_model,
            &tools_val,
            None, // size (not used in handler, transform_openai_request handles it)
            None, // quality
            None, // image_size
            None, // body
        );

        // 4. 获取 Token (使用准确的 request_type)
        // 关键：在重试尝试时根据 force_rotate 决定是否轮换账号
        let (access_token, project_id, email, account_id, _wait_ms) = if let Some(credentials) =
            retry_credentials.take()
        {
            if config.request_type != "image_gen" {
                let norm_model =
                    crate::proxy::common::model_mapping::normalize_to_standard_id(&mapped_model)
                        .unwrap_or_else(|| mapped_model.clone());
                if let Err(retry_after) = text_scheduler
                    .acquire_retry_rpm_ticket(
                        &credentials.3,
                        &norm_model,
                        std::time::Duration::from_secs(request_timeout),
                    )
                    .await
                {
                    return Ok(
                        crate::proxy::handlers::common::build_text_scheduler_saturated_response(
                            "openai",
                            mapped_model.as_str(),
                            &format!(
                                "All accounts reached text scheduler concurrency/RPM limit. Retry after {}s.",
                                retry_after
                            ),
                            retry_after,
                        ),
                    );
                }
            }
            credentials
        } else if config.request_type == "image_gen" {
            drop(image_permit.take());
            match token_manager
                .get_image_token_scoped(
                    force_rotate,
                    Some(&affinity_key),
                    &mapped_model,
                    &image_scheduler,
                    request_timeout,
                    allowed_accounts.as_ref(),
                )
                .await
            {
                Ok((access_token, project_id, email, account_id, wait_ms, permit)) => {
                    image_permit = Some(permit);
                    (access_token, project_id, email, account_id, wait_ms)
                }
                Err((status, message)) => {
                    failure_statuses.record(status);
                    last_error = message;
                    break;
                }
            }
        } else {
            drop(text_permit.take());
            match crate::proxy::handlers::common::acquire_text_token_and_permit(
                &token_manager,
                &text_scheduler,
                &config.request_type,
                force_rotate,
                Some(&affinity_key),
                &mapped_model,
                &attempted_accounts,
                allowed_accounts.as_ref(),
                request_timeout,
            )
            .await
            {
                Ok((access_token, project_id, email, account_id, wait_ms, permit)) => {
                    text_permit = Some(permit);
                    (access_token, project_id, email, account_id, wait_ms)
                }
                Err((_status, e, retry_after)) => {
                    if let Some(ra) = retry_after {
                        return Ok(
                            crate::proxy::handlers::common::build_text_scheduler_saturated_response(
                                "openai",
                                mapped_model.as_str(),
                                &e,
                                ra,
                            ),
                        );
                    }
                    if !failure_statuses.is_empty() {
                        tracing::warn!(
                            "[{}] All available accounts attempted or exhausted for this request, breaking retry loop to return upstream error",
                            trace_id
                        );
                        break;
                    }
                    return Ok(crate::proxy::handlers::common::build_token_error_response(
                        "openai",
                        mapped_model.as_str(),
                        None,
                        &e,
                    ));
                }
            }
        };

        let in_flight_guard = Arc::new(token_manager.acquire_in_flight(&account_id));

        // [NEW v4.1.29] 获取完整 Token 对象用于动态规格查询
        let proxy_token = token_manager.get_token_by_id(&account_id);
        let mapped_model = token_manager
            .resolve_dynamic_model_for_account(&account_id, &mapped_model)
            .await;

        last_email = Some(email.clone());
        info!("✓ Using account: {} (type: {})", email, config.request_type);

        // 4. 转换请求 (返回内容包含 session_id, message_count, prefix_hash)
        let tf_start = std::time::Instant::now();
        let (mut gemini_body, _routed_session, message_count, _prefix_hash) =
            if let Some(body) = degraded_gemini_body.take() {
                (body, String::new(), 0, String::new())
            } else {
                let (mut b, s, c, p) = transform_openai_request_with_session(
                    &openai_req,
                    &project_id,
                    &mapped_model,
                    proxy_token.as_ref(),
                    &affinity_key,
                    None,
                    false,
                    retried_without_thinking,
                );
                if heal_flags.retried_with_capacity_promoted {
                    crate::proxy::pipeline::InboundThinkingPipeline::try_promote_to_high_capacity(
                        &mut b,
                    );
                } else if heal_flags.retried_with_budget_degraded {
                    crate::proxy::pipeline::InboundThinkingPipeline::try_degrade_thinking_budget(
                        &mut b,
                    );
                }
                (b, s, c, p)
            };
        if heal_flags.retried_with_thinking_level_clamped {
            crate::proxy::pipeline::InboundThinkingPipeline::try_clamp_thinking_level(
                &mut gemini_body,
            );
        }
        let session_id = store_key.clone();
        // [Signature-Retry] 400 签名错误后的重试：流水线统一去签名
        if retried_without_thinking {
            crate::proxy::pipeline::InboundThinkingPipeline::strip_signatures_for_retry(
                &mut gemini_body,
                Some(session_id.as_str()),
                &mapped_model,
            );
        }
        let tf_micros = tf_start.elapsed().as_micros() as u64;
        let norm_total_micros = norm_start.elapsed().as_micros() as u64;
        let norm_ms = norm_total_micros.saturating_sub(tf_micros) as f64 / 1000.0;
        let think_fill_ms = tf_micros as f64 / 1000.0;
        crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::sanitize_gemini_payload(
            &mut gemini_body,
        );
        crate::proxy::mappers::common_utils::ensure_gemini_payload_ends_with_user(&mut gemini_body);
        let estimated_input_tokens = crate::proxy::pipeline::estimate_tokens(&gemini_body);
        if let Some(ref recorder) = upstream_recorder {
            recorder.set_value(&gemini_body);
        }
        let gemini_body_for_debug = debug_logger::is_enabled(&debug_cfg)
            .then(|| debug_value_without_inline_data(&gemini_body));

        if debug_logger::is_enabled(&debug_cfg) {
            let payload = json!({
                "kind": "v1internal_request",
                "protocol": "openai",
                "trace_id": trace_id,
                "original_model": openai_req.model,
                "mapped_model": mapped_model,
                "request_type": config.request_type,
                "attempt": attempt,
                "v1internal_request": gemini_body_for_debug.as_ref(),
            });
            debug_logger::write_exchange_payload(
                &debug_cfg,
                Some(&trace_id),
                "v1internal_request",
                &payload,
            )
            .await;
        }

        let actual_request_type = gemini_body
            .get("requestType")
            .and_then(|v| v.as_str())
            .unwrap_or("none (standard)");
        info!(
            "[{}] Upstream request ready -> model: {}, requestType: {}",
            trace_id, mapped_model, actual_request_type
        );
        debug!(
            "[OpenAI-Request] Transformed Gemini body: {} bytes",
            serialized_json_len(&gemini_body)
        );

        // 5. 发送请求
        let client_wants_stream = openai_req.stream;
        let force_stream_internally = !client_wants_stream;
        let actual_stream = client_wants_stream || force_stream_internally;

        if force_stream_internally {
            debug!(
                "[{}] 🔄 Auto-converting non-stream request to stream for better quota",
                trace_id
            );
        }

        let method = if actual_stream {
            "streamGenerateContent"
        } else {
            "generateContent"
        };
        let query_string = if actual_stream { Some("alt=sse") } else { None };

        // [FIX #1522] Inject Anthropic Beta Headers for Claude models (OpenAI path)
        let mut extra_headers = std::collections::HashMap::new();
        extra_headers.insert("x-session-id".to_string(), client_session_id.clone());
        if mapped_model.to_lowercase().contains("claude") {
            extra_headers.insert(
                "anthropic-beta".to_string(),
                "claude-code-20250219".to_string(),
            );
            tracing::debug!(
                "[{}] Injected Anthropic beta headers for Claude model (via OpenAI)",
                trace_id
            );
        }

        let preceding_turn_anchor = gemini_body
            .get("request")
            .and_then(|r| r.get("contents"))
            .or_else(|| gemini_body.get("contents"))
            .and_then(|c| c.as_array())
            .and_then(|a| a.last())
            .cloned();
        let causal_anchor =
            crate::proxy::thinking_store::compute_causal_anchor(preceding_turn_anchor.as_ref());

        let upstream_req_start = std::time::Instant::now();
        if let Some(ref mut permit) = text_permit {
            permit.mark_dispatched();
        }
        let call_result = match upstream
            .call_v1_internal_with_headers(
                method,
                &access_token,
                gemini_body.clone(),
                query_string,
                extra_headers.clone(),
                Some(account_id.as_str()),
            )
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_error = e.clone();
                drop(image_permit.take());
                // 终态（首字节 / 上传 / 全局预算 / 重放上限）都不是账号故障：
                // 不冷却、不跨账号重放；判定、状态码与观测统一由 pipeline::terminal 给出。
                if let Some(handling) = crate::proxy::pipeline::terminal::apply_terminal(
                    &e,
                    &mut failure_statuses,
                    "openai",
                    attempt + 1,
                    max_attempts,
                    upstream_req_start.elapsed().as_secs_f64(),
                    |err| token_manager.mark_account_transient_failure(&account_id, 30, err),
                ) {
                    debug!(
                        "OpenAI Request failed on attempt {}/{} (terminal={}): {}",
                        attempt + 1,
                        max_attempts,
                        handling.terminal.as_str(),
                        crate::proxy::upstream::client::strip_internal_markers(&e)
                    );
                    // 终态都不是账号故障：解绑 / 换号 / 原地重放统一由 pipeline 按调度模式裁决。
                    // CacheFirst 下文本请求绝不解绑 / 换号；Balance 下传输层断连先原地重连一次。
                    let terminal_plan = retry_state.plan_terminal(
                        &account_id,
                        handling.disposition,
                        token_manager.get_scheduling_mode().await,
                        config.request_type != "image_gen",
                    );
                    if terminal_plan.abandon_sticky_account {
                        token_manager.abandon_session(&affinity_key, &account_id);
                        tracing::debug!(
                            "Unbound session {} from account {} due to terminal {}",
                            affinity_key,
                            email,
                            handling.terminal.as_str()
                        );
                    }
                    match terminal_plan.next {
                        crate::proxy::pipeline::TerminalNextStep::Stop => break,
                        crate::proxy::pipeline::TerminalNextStep::RetrySameAccount => {
                            tracing::info!(
                                "Upstream terminal {} on account {} (attempt {}/{}): keeping session {} bound and retrying the same account in-place to preserve KV cache",
                                handling.terminal.as_str(),
                                email,
                                attempt + 1,
                                max_attempts,
                                affinity_key
                            );
                            retry_credentials = Some((
                                access_token.clone(),
                                project_id.clone(),
                                email.clone(),
                                account_id.clone(),
                                0,
                            ));
                            continue;
                        }
                        crate::proxy::pipeline::TerminalNextStep::Rotate => {}
                    }
                    crate::proxy::pipeline::rotation::record_attempted_account(
                        &mut attempted_accounts,
                        &account_id,
                        pool_size,
                        &mut force_rotate,
                    );
                    continue;
                }

                // [Gateway Self-Answer Guard] 模型不存在 / 无可用账号：不罚号、不轮换
                if let Some((status, reason)) =
                    crate::proxy::common::model_gate::self_answer_disposition(&e)
                {
                    failure_statuses.record(status);
                    last_error = reason.to_string();
                    break;
                }

                // 非终态（连接失败 / 调度异常）：冷却该账号并继续轮换
                failure_statuses.record(StatusCode::BAD_GATEWAY);
                token_manager.mark_account_transient_failure(&account_id, 30, &e);
                crate::proxy::pipeline::rotation::record_attempted_account(
                    &mut attempted_accounts,
                    &account_id,
                    pool_size,
                    &mut force_rotate,
                );
                debug!(
                    "OpenAI Request failed on attempt {}/{}: {}",
                    attempt + 1,
                    max_attempts,
                    e
                );
                continue;
            }
        };

        let effective_attempt_start = call_result.effective_attempt_start;
        let mut fallback_attempts = call_result.fallback_attempts.clone();
        let fallback_overhead_ms = call_result.fallback_overhead_s() * 1000.0;
        let attempts_b64 =
            crate::proxy::handlers::common::encode_attempts_header(&fallback_attempts);

        // [NEW] 记录端点降级日志到 debug 文件
        if call_result.has_fallback() && debug_logger::is_enabled(&debug_cfg) {
            let fallback_entries: Vec<Value> = call_result
                .fallback_attempts
                .iter()
                .map(|a| {
                    json!({
                        "endpoint_url": a.endpoint_url,
                        "status": a.status,
                        "error": a.error,
                    })
                })
                .collect();
            let payload = json!({
                "kind": "endpoint_fallback",
                "protocol": "openai",
                "trace_id": trace_id,
                "original_model": openai_req.model,
                "mapped_model": mapped_model,
                "attempt": attempt,
                "account": mask_email(&email),
                "fallback_attempts": fallback_entries,
            });
            debug_logger::write_debug_payload(
                &debug_cfg,
                Some(&trace_id),
                "endpoint_fallback",
                &payload,
            )
            .await;
        }

        let response = call_result.response;
        // [NEW] 提取实际请求的上游端点 URL，用于日志记录和排查
        let upstream_url = response.url().to_string();
        let status = response.status();
        if status.is_success() {
            let track_image_success = config.request_type == "image_gen";
            if !track_image_success {
                token_manager.commit_session(&affinity_key, &account_id);
                // [智能限流] 请求成功，重置该账号的连续失败计数
                token_manager.mark_account_success(&account_id);
            }
            // 5. 处理流式 vs 非流式
            if actual_stream {
                use axum::body::Body;
                use axum::response::Response;
                use futures::StreamExt;

                let meta = json!({
                    "protocol": "openai",
                    "trace_id": trace_id,
                    "original_model": openai_req.model,
                    "mapped_model": mapped_model,
                    "request_type": config.request_type,
                    "attempt": attempt,
                    "status": status.as_u16(),
                    "upstream_url": upstream_url,
                });
                let gemini_stream = debug_logger::wrap_stream_with_debug(
                    Box::pin(response.bytes_stream()),
                    debug_cfg.clone(),
                    trace_id.clone(),
                    "upstream_response",
                    meta,
                );

                // [Auto-Heal] 纯思考空回复流式自愈门禁 (Pipeline First)
                let auto_heal_ctx = crate::proxy::pipeline::auto_heal::ThinkingAutoHealContext {
                    upstream: upstream.clone(),
                    method,
                    access_token: access_token.clone(),
                    original_body: gemini_body.clone(),
                    query_string,
                    extra_headers: extra_headers.clone(),
                    account_id: Some(account_id.clone()),
                    trace_id: trace_id.clone(),
                    budget: crate::proxy::pipeline::budget::current(),
                };
                let gemini_stream =
                    crate::proxy::pipeline::auto_heal::wrap_stream_with_empty_thinking_auto_heal(
                        Box::pin(gemini_stream),
                        auto_heal_ctx,
                    );
                let qos_is_thinking = crate::proxy::pipeline::qos::payload_enables_thinking(
                    &gemini_body,
                    Some(&mapped_model),
                ) || effort_hint.is_some()
                    || openai_req.thinking.is_some()
                    || openai_req.reasoning.is_some()
                    || openai_req.reasoning_effort.is_some();
                let qos_tracker =
                    std::sync::Arc::new(crate::proxy::pipeline::qos::QosAttemptTracker::new(
                        token_manager.clone(),
                        account_id.clone(),
                        Some(affinity_key.clone()),
                        qos_is_thinking,
                        Some(estimated_input_tokens),
                    ));
                let gemini_stream = crate::proxy::pipeline::qos::wrap_gemini_stream_with_qos_usage(
                    gemini_stream,
                    qos_tracker.clone(),
                );

                // [P1 FIX] Enhanced Peek logic to handle heartbeats and slow start
                // Pre-read until we find meaningful content, skip heartbeats
                use crate::proxy::mappers::openai::streaming::create_openai_sse_stream_with_anchor;
                let include_usage = openai_req
                    .stream_options
                    .as_ref()
                    .map(|o| o.include_usage)
                    .unwrap_or(false);
                let is_structured = is_request_structured_output(&openai_req);
                let mut openai_stream = create_openai_sse_stream_with_anchor(
                    gemini_stream,
                    openai_req.model.clone(),
                    session_id.clone(),
                    message_count,
                    Some(client_tool_names.clone()),
                    include_usage,
                    Some(causal_anchor),
                    is_structured,
                );

                let mut first_data_chunk = None;

                // [Pipeline StreamPeek] 流式请求不再阻塞等待首包：直接返回响应头，
                // 由 run_stream_lifecycle 的 InitialTtft 负责首字宽限与心跳保活
                // （与 Claude / Gemini 同构，避免长 prefill 期间客户端看护狗先断开）。
                // 仅非流式请求需要在返回前拿到首块。
                headers_ms = effective_attempt_start.elapsed().as_micros() as f64 / 1000.0;
                if !client_wants_stream {
                    let is_thinking = crate::proxy::pipeline::qos::payload_enables_thinking(
                        &gemini_body,
                        Some(&mapped_model),
                    ) || openai_req.thinking.is_some()
                        || openai_req.reasoning.is_some()
                        || openai_req.reasoning_effort.is_some();
                    let peek_timeout_secs = crate::proxy::pipeline::budget::clamp_secs(
                        crate::proxy::pipeline::stream_peek::peek_budget_secs(
                            false,
                            config.request_type == "image_gen",
                            is_thinking,
                            crate::proxy::pipeline::budget::estimated_tokens(),
                        ),
                    );
                    match crate::proxy::pipeline::stream_peek::peek_first_data(
                        &mut openai_stream,
                        peek_timeout_secs,
                        |bytes| {
                            crate::proxy::pipeline::stream_peek::is_heartbeat(
                                bytes,
                                crate::proxy::pipeline::stream_peek::StreamDialect::OpenAi,
                            )
                        },
                        |bytes| stream_chunk_has_error_event(bytes),
                    )
                    .await
                    {
                        crate::proxy::pipeline::stream_peek::PeekOutcome::Data {
                            bytes, ..
                        } => {
                            ttft_ms = effective_attempt_start.elapsed().as_micros() as f64 / 1000.0;
                            qos_tracker.on_first_byte(ttft_ms);
                            if let Some(effective_item) =
                                fallback_attempts.iter_mut().find(|a| a.is_effective)
                            {
                                effective_item.duration_s = ttft_ms / 1000.0;
                            }
                            let _ = crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE.try_with(
                                |holder| {
                                    holder.set_attempts(fallback_attempts.clone());
                                },
                            );
                            first_data_chunk = Some(bytes);
                        }
                        crate::proxy::pipeline::stream_peek::PeekOutcome::Timeout {
                            budget_secs,
                            ..
                        } => {
                            // 首包预算耗尽不是账号故障：不跨账号重放，直接 504
                            last_error = format!("First chunk timeout after {}s", budget_secs);
                            crate::proxy::pipeline::terminal::record_first_byte_timeout(
                                "openai",
                                budget_secs,
                                &mut failure_statuses,
                            );
                            break;
                        }
                        crate::proxy::pipeline::stream_peek::PeekOutcome::ErrorEvent { .. } => {
                            last_error = "Error event during peek".to_string();
                            force_rotate = true;
                            failure_statuses.record(StatusCode::BAD_GATEWAY);
                            continue;
                        }
                        crate::proxy::pipeline::stream_peek::PeekOutcome::StreamError {
                            error,
                            ..
                        } => {
                            last_error = format!("Stream error during peek: {}", error);
                            force_rotate = true;
                            failure_statuses.record(StatusCode::BAD_GATEWAY);
                            continue;
                        }
                        crate::proxy::pipeline::stream_peek::PeekOutcome::Eof { .. } => {
                            last_error = "Empty response stream during peek".to_string();
                            force_rotate = true;
                            failure_statuses.record(StatusCode::BAD_GATEWAY);
                            continue;
                        }
                    }
                } else {
                    // 流式：发头时 TTFT 未知（-1）；真实值由首块探针上报 QoS。
                    ttft_ms = crate::proxy::pipeline::stream_peek::TTFT_UNKNOWN_MS;
                }

                // Combine first chunk with remaining stream (only when peek ran)
                let combined_stream: std::pin::Pin<
                    Box<dyn futures::Stream<Item = Result<Bytes, String>> + Send>,
                > = if let Some(first) = first_data_chunk {
                    Box::pin(
                        futures::stream::once(async move { Ok::<Bytes, String>(first) })
                            .chain(openai_stream),
                    )
                } else {
                    openai_stream
                };

                // [NEW] 针对 OpenAI 流增加 300 秒空闲超时保护
                let image_permit_for_stream = image_permit.take();
                let text_permit_for_stream = text_permit.take();
                let track_image_success = config.request_type == "image_gen";
                let image_success_manager = token_manager.clone();
                let image_success_account = account_id.clone();
                let image_success_model = mapped_model.clone();
                let in_flight_guard_for_stream = Arc::clone(&in_flight_guard);
                let combined_stream = async_stream::stream! {
                    let _in_flight = in_flight_guard_for_stream;
                    let _image_permit = image_permit_for_stream;
                    let _text_permit = &text_permit_for_stream;
                    let mut s = Box::pin(combined_stream);
                    let mut saw_image_data = false;
                    let mut stream_failed = false;

                    loop {
                        match tokio::time::timeout(std::time::Duration::from_secs(300), s.next()).await {
                            Ok(Some(Ok(bytes))) => {
                                if stream_chunk_has_error_event(&bytes) {
                                    stream_failed = true;
                                }
                                if track_image_success && stream_chunk_has_image_data(&bytes) {
                                    saw_image_data = true;
                                }
                                yield Ok::<Bytes, String>(bytes);
                            }
                            Ok(Some(Err(error))) => {
                                stream_failed = true;
                                yield Err::<Bytes, String>(error);
                                break;
                            }
                            Ok(None) => break,
                            Err(_) => {
                                tracing::error!("[OpenAI-SSE] Idle timeout after 300s, terminating stream");
                                stream_failed = true;
                                yield Err::<Bytes, String>("Stream idle timeout after 300s".to_string());
                                break;
                            }
                        }
                    }

                    if track_image_success && saw_image_data && !stream_failed {
                        image_success_manager.mark_account_success(&image_success_account);
                        image_success_manager
                            .clear_persisted_live_limit(
                                &image_success_account,
                                Some(&image_success_model),
                            );
                    }
                };
                // [QoS] 流式：以首个真实数据块上报 TTFT；非流式已由 peek 上报
                let ttft_seen = std::sync::Arc::new(std::sync::OnceLock::<f64>::new());
                let ttft_seen_cb = ttft_seen.clone();
                let combined_stream: std::pin::Pin<
                    Box<dyn futures::Stream<Item = Result<Bytes, String>> + Send>,
                > = if client_wants_stream {
                    let ttft_start = effective_attempt_start;
                    let qos_tracker_cb = qos_tracker.clone();
                    Box::pin(
                        crate::proxy::pipeline::stream_peek::wrap_stream_with_ttft_probe(
                            combined_stream,
                            ttft_start,
                            |bytes: &[u8]| {
                                crate::proxy::pipeline::stream_peek::is_heartbeat(
                                    bytes,
                                    crate::proxy::pipeline::stream_peek::StreamDialect::OpenAi,
                                )
                            },
                            move |ttft| {
                                let _ = ttft_seen_cb.set(ttft);
                                qos_tracker_cb.on_first_byte(ttft);
                            },
                        ),
                    )
                } else {
                    Box::pin(combined_stream)
                };
                let converted_meta = json!({
                    "protocol": "openai",
                    "trace_id": trace_id,
                    "stage": "converted_codex_response",
                    "original_model": openai_req.model,
                    "mapped_model": mapped_model,
                    "request_type": config.request_type,
                    "attempt": attempt,
                    "status": status.as_u16(),
                    "upstream_url": upstream_url,
                });
                let combined_stream = debug_logger::wrap_stream_with_debug(
                    Box::pin(combined_stream),
                    debug_cfg.clone(),
                    trace_id.clone(),
                    "converted_codex_response",
                    converted_meta,
                );

                if client_wants_stream {
                    // [MULTI-TURN] 保存本次对话的 messages 到 session store（/v1/chat/completions）
                    {
                        let save_msgs = openai_req
                            .messages
                            .iter()
                            .map(|m| {
                                let content_str = match &m.content {
                                    Some(crate::proxy::mappers::openai::OpenAIContent::String(
                                        s,
                                    )) => s.clone(),
                                    _ => String::new(),
                                };
                                json!({"role": m.role, "content": content_str})
                            })
                            .collect::<Vec<_>>();
                        let chat_response_id =
                            format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());
                        let entry = crate::proxy::http_session_store::HttpSessionEntry {
                            input_items: save_msgs,
                            instructions: String::new(),
                            model: openai_req.model.clone(),
                            last_accessed: std::time::Instant::now(),
                        };
                        let rid = chat_response_id.clone();
                        tokio::spawn(async move {
                            crate::proxy::http_session_store::save_session(rid, entry).await;
                        });
                    }
                    // 客户端请求流式，返回 SSE
                    let body = Body::from_stream(combined_stream);
                    return Ok(Response::builder()
                        .header("Content-Type", "text/event-stream")
                        .header("Cache-Control", "no-cache")
                        .header("Connection", "keep-alive")
                        .header("X-Accel-Buffering", "no")
                        .safe_header("X-Account-Email", &email)
                        .safe_header("X-Mapped-Model", &mapped_model)
                        .safe_header("X-Upstream-Model", config.final_model.as_str())
                        .safe_header("X-Session-Id", &client_session_id)
                        .safe_header("X-Antigravity-Session-Id", &client_session_id)
                        .timing_stream(
                            &TimingHeaders::new(
                                clean_ms,
                                norm_ms,
                                think_fill_ms,
                                ttft_ms,
                                headers_ms,
                                fallback_overhead_ms,
                                attempts_b64.as_deref().unwrap_or(""),
                            ),
                            crate::proxy::pipeline::timing::StreamTtftCapture(ttft_seen.clone()),
                        )
                        .safe_body(body));
                } else {
                    // 客户端请求非流式，但内部强制转为流式
                    // 收集流数据并聚合为 JSON
                    use crate::proxy::mappers::openai::collector::collect_stream_to_json;

                    match collect_stream_to_json(combined_stream).await {
                        Ok(full_response) => {
                            info!("[{}] ✓ Stream collected and converted to JSON", trace_id);
                            if debug_logger::is_enabled(&debug_cfg) {
                                let converted_response = serde_json::to_value(&full_response)
                                    .unwrap_or_else(
                                        |e| json!({ "serialization_error": e.to_string() }),
                                    );
                                let payload = json!({
                                    "kind": "exchange_summary",
                                    "protocol": "openai",
                                    "trace_id": trace_id,
                                    "original_codex_request": original_body.as_ref(),
                                    "gemini_request": gemini_body_for_debug.as_ref(),
                                    "converted_codex_response": converted_response,
                                    "gemini_raw_response_ref": "see upstream_response file with the same trace_id",
                                });
                                debug_logger::write_exchange_payload(
                                    &debug_cfg,
                                    Some(&trace_id),
                                    "exchange_summary",
                                    &payload,
                                )
                                .await;
                            }
                            return Ok(Response::builder()
                                .status(StatusCode::OK)
                                .header("Content-Type", "application/json")
                                .safe_header("X-Account-Email", email.as_str())
                                .safe_header("X-Mapped-Model", mapped_model.as_str())
                                .safe_header("X-Upstream-Model", full_response.model.as_str())
                                .safe_header("X-Session-Id", client_session_id.as_str())
                                .safe_header("X-Antigravity-Session-Id", client_session_id.as_str())
                                .timing(&TimingHeaders::new(
                                    clean_ms,
                                    norm_ms,
                                    think_fill_ms,
                                    ttft_ms,
                                    headers_ms,
                                    fallback_overhead_ms,
                                    attempts_b64.as_deref().unwrap_or(""),
                                ))
                                .safe_body(Body::from(
                                    serde_json::to_string(&full_response).unwrap_or_default(),
                                )));
                        }
                        Err(e) => {
                            error!("[{}] Stream collection error: {}", trace_id, e);
                            return Ok((
                                StatusCode::INTERNAL_SERVER_ERROR,
                                format!("Stream collection error: {}", e),
                            )
                                .into_response());
                        }
                    }
                }
            }

            // QoS/TTFT 已由 peek 在首个数据块上报；这里不能再用“整条响应完成时间”覆盖
            if let Some(effective_item) = fallback_attempts.iter_mut().find(|a| a.is_effective) {
                effective_item.duration_s = ttft_ms / 1000.0;
            }
            let _ = crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE.try_with(|holder| {
                holder.set_attempts(fallback_attempts.clone());
            });
            let gemini_resp: Value = response
                .json()
                .await
                .map_err(|e| (StatusCode::BAD_GATEWAY, format!("Parse error: {}", e)))?;

            crate::proxy::thinking_store::capture_gemini_response_with_preceding(
                &session_id,
                &gemini_resp,
                preceding_turn_anchor.as_ref(),
            );

            // [CACHE] 从 Gemini 响应中提取缓存信息，关闭反馈循环
            // 兼容两种格式: cachedContentTokenCount (旧), total_cached_tokens (新)
            if let Some(usage) = gemini_resp.get("usageMetadata") {
                let cached = usage
                    .get("total_cached_tokens")
                    .or_else(|| usage.get("cachedContentTokenCount"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                if cached > 0 {
                    tracing::info!(
                        "[Cache-Opt] Implicit cache HIT: prefix_hash={} cached_tokens={}",
                        &_prefix_hash[.._prefix_hash.len().min(16)],
                        cached,
                    );
                }
            }

            let mut openai_response = transform_openai_response_with_anchor(
                &gemini_resp,
                Some(&session_id),
                message_count,
                Some(&client_tool_names),
                Some(&causal_anchor),
            );
            if is_request_structured_output(&openai_req) {
                for choice in &mut openai_response.choices {
                    if let Some(OpenAIContent::String(ref mut text)) = choice.message.content {
                        *text = unwrap_outer_code_fence_if_structured(text);
                    }
                }
            }
            if debug_logger::is_enabled(&debug_cfg) {
                let converted_response = serde_json::to_value(&openai_response)
                    .unwrap_or_else(|e| json!({ "serialization_error": e.to_string() }));
                let payload = json!({
                    "kind": "exchange_summary",
                    "protocol": "openai",
                    "trace_id": trace_id,
                    "original_codex_request": original_body.as_ref(),
                    "gemini_request": gemini_body_for_debug.as_ref(),
                    "gemini_raw_response": gemini_resp,
                    "converted_codex_response": converted_response,
                });
                debug_logger::write_exchange_payload(
                    &debug_cfg,
                    Some(&trace_id),
                    "exchange_summary",
                    &payload,
                )
                .await;
            }
            return Ok(Response::builder()
                .status(StatusCode::OK)
                .header("Content-Type", "application/json")
                .safe_header("X-Account-Email", email.as_str())
                .safe_header("X-Mapped-Model", mapped_model.as_str())
                .safe_header("X-Upstream-Model", config.final_model.as_str())
                .safe_header("X-Session-Id", client_session_id.as_str())
                .safe_header("X-Antigravity-Session-Id", client_session_id.as_str())
                .timing_core(&TimingHeaders::new(
                    clean_ms,
                    norm_ms,
                    think_fill_ms,
                    ttft_ms,
                    headers_ms,
                    0.0,
                    "",
                ))
                .safe_body(Body::from(
                    serde_json::to_string(&openai_response).unwrap_or_default(),
                )));
        }

        // 处理特定错误并重试
        failure_statuses.record(status);
        let status_code = status.as_u16();
        let retry_after = response
            .headers()
            .get("Retry-After")
            .and_then(|h| h.to_str().ok())
            .map(|s| s.to_string());
        let error_text = response
            .text()
            .await
            .unwrap_or_else(|_| format!("HTTP {}", status_code));
        last_error = format!("HTTP {}: {}", status_code, error_text);

        // [New] 打印错误报文日志
        tracing::error!(
            "[OpenAI-Upstream] Error Response {}: {}",
            status_code,
            error_text
        );
        if debug_logger::is_enabled(&debug_cfg) {
            let payload = json!({
                "kind": "upstream_response_error",
                "protocol": "openai",
                "trace_id": trace_id,
                "original_model": openai_req.model,
                "mapped_model": mapped_model,
                "request_type": config.request_type,
                "attempt": attempt,
                "status": status_code,
                "upstream_url": upstream_url,
                "account": mask_email(&email),
                "error_text": error_text,
            });
            debug_logger::write_debug_payload(
                &debug_cfg,
                Some(&trace_id),
                "upstream_response_error",
                &payload,
            )
            .await;
        }

        // [Grace Policy] SchedulingMode 不参与此裁决：429 微间隙 GraceRetry 属于
        // “账号池保护”（Fixes #3329/#3409），单账号等待已由 RequestRetryState 限制为
        // 每账号一次，不存在无界等待。Claude 因历史原因仍按调度模式决定是否原地等待。

        // 确定重试策略：传入当前 attempt 与 pool_size，执行智能自适应裁决
        // 统一流水线决策判定：协议无关的限流与错误判定
        let classification = crate::proxy::pipeline::UpstreamClassification::classify(
            status_code,
            &error_text,
            retry_after.as_deref(),
        );

        // [Pipeline Auto-Heal] 503 过载 / 400 tool_choice 冲突 / 400 损坏图片：
        // 三者均是对已转出的 Gemini 报文的原地修复，统一在同账号重试（换号只会重蹈覆车）。
        if let Some(heal) = crate::proxy::pipeline::try_auto_heal(
            &classification,
            status_code,
            &error_text,
            &mut gemini_body,
            &mut degraded_gemini_body,
            &mut heal_flags,
        ) {
            force_rotate = false;
            retry_credentials = Some((
                access_token.clone(),
                project_id.clone(),
                email.clone(),
                account_id.clone(),
                0,
            ));
            crate::proxy::stage_trace::StageTrace::alert_current(
                "self_heal",
                format!(
                    "protocol=openai kind={} status={} account={}",
                    heal.kind, status_code, email
                ),
            );
            tokio::time::sleep(std::time::Duration::from_millis(heal.delay_ms)).await;
            continue;
        }

        if classification.is_model_not_found() {
            // [Pipeline Policy] UA 门禁短路 + 单模型临时熔断 + 是否换号的决策已下沉
            let custom_ua = state.upstream.get_user_agent_override().await;
            let can_rotate = crate::proxy::pipeline::policy::apply_model_not_found_with_ua(
                &mapped_model,
                status_code,
                &error_text,
                custom_ua.as_deref(),
                attempt,
                pool_size,
                || token_manager.mark_model_unsupported(&account_id, &mapped_model, Some(900)),
            );

            if can_rotate {
                token_manager.abandon_session(&affinity_key, &account_id);
                tracing::warn!(
                    "[{}] 上游报错模型不可用 (HTTP {})，已标记账号 {} 对模型 [{}] 临时熔断，继续换号重试 ({}/{})...",
                    trace_id, status_code, email, mapped_model, attempt, pool_size
                );
                force_rotate = true;
                continue;
            }

            tracing::warn!(
                "[{}] Pipeline: Target model [{}] not found on upstream (HTTP {}). Pool exhausted without account-level lockout.",
                trace_id, mapped_model, status_code
            );
            let dual_err = crate::proxy::handlers::common::build_dual_track_error_with_ua(
                "openai",
                status_code,
                &mapped_model,
                &error_text,
                custom_ua.as_deref(),
            );
            return Ok((
                StatusCode::from_u16(status_code).unwrap_or(StatusCode::NOT_FOUND),
                [
                    ("X-Account-Email", email.as_str()),
                    ("X-Mapped-Model", mapped_model.as_str()),
                ],
                Json(dual_err),
            )
                .into_response());
        }

        if classification.is_thought_signature_error() {
            if !retried_without_thinking {
                retried_without_thinking = true;
                tracing::warn!(
                    "[{}] Pipeline: Thinking signature error detected on upstream (HTTP {}). Surgically purging corrupted signatures and retrying on same account.",
                    trace_id, status_code
                );
                // 1. 精准定向净化 ThinkingStore 中的异构污染签名（保留思考文本与健康签名）
                session_scope.purge_signatures(&mapped_model);
                // 2. 请求体不做特化：重试轮次由流水线统一将思考块降级为正文并清理签名
                // 3. 保持同一账号原地重试
                force_rotate = false;
                continue;
            } else {
                tracing::warn!(
                    "[{}] Pipeline: Thinking signature error persisted after retry without thinking. Terminating retry loop.",
                    trace_id
                );
            }
        }

        let sticky_cfg = token_manager.get_sticky_config().await;
        let allow_grace =
            crate::proxy::pipeline::rotation::scheduling_allows_grace(sticky_cfg.mode, pool_size);
        let http_plan = retry_state.plan_http_retry(
            &account_id,
            status_code,
            &error_text,
            retry_after.as_deref(),
            retried_without_thinking,
            attempt,
            pool_size,
            sticky_cfg.mode,
            config.request_type != "image_gen",
            sticky_cfg.max_wait_seconds,
            allow_grace,
            &classification,
        );

        let should_mark_limited = classification.should_lock_account_on_attempt(
            status_code,
            &error_text,
            retry_after.as_deref(),
            attempt,
        );
        let needs_quota_refresh = if should_mark_limited {
            token_manager
                .mark_rate_limited_fast(
                    &email,
                    status_code,
                    retry_after.as_deref(),
                    &error_text,
                    Some(&mapped_model),
                )
                .await
        } else {
            false
        };
        if !matches!(&http_plan.strategy, RetryStrategy::GraceRetry(_)) {
            drop(image_permit.take());
        }
        if needs_quota_refresh {
            token_manager
                .refresh_quota_lock_after_fast_mark(&email, Some(&mapped_model))
                .await;
        }

        if http_plan.abandon_sticky_account {
            token_manager.abandon_session(&affinity_key, &account_id);
        }

        // [Unified Pipeline 403] 协议无关统一处理非账号 403 / 结构化 VALIDATION_REQUIRED / 账号封禁
        if status_code == 403 {
            let acc_id = token_manager
                .get_account_id_by_email(&email)
                .unwrap_or_else(|| account_id.clone());
            crate::proxy::pipeline::policy::apply_upstream_403(
                &token_manager,
                "OpenAI",
                &acc_id,
                &email,
                status_code,
                &error_text,
                Some(&mapped_model),
                Some(&config.final_model),
            )
            .await;
        }

        // 执行退避
        if apply_retry_strategy(
            http_plan.strategy.clone(),
            attempt,
            max_attempts,
            status_code,
            &trace_id,
        )
        .await
        {
            // [NEW] Apply Client Adapter "let_it_crash" strategy
            if let Some(adapter) = &client_adapter {
                if adapter.let_it_crash() && attempt > 0 {
                    tracing::warn!(
                        "[OpenAI] let_it_crash active: Aborting retries after attempt {}",
                        attempt
                    );
                    break;
                }
            }

            match http_plan.next {
                crate::proxy::pipeline::TerminalNextStep::RetrySameAccount => {
                    debug!(
                        "[{}] Keeping same account {} for status {} (CacheFirst/Grace in-place retry)",
                        trace_id, email, status_code
                    );
                    force_rotate = false;
                    retry_credentials = Some((
                        access_token.clone(),
                        project_id.clone(),
                        email.clone(),
                        account_id.clone(),
                        0,
                    ));
                }
                crate::proxy::pipeline::TerminalNextStep::Rotate => {
                    crate::proxy::pipeline::rotation::record_attempted_account(
                        &mut attempted_accounts,
                        &account_id,
                        pool_size,
                        &mut force_rotate,
                    );
                    tracing::warn!(
                        "OpenAI Upstream {} on {} attempt {}/{}, rotating account",
                        status_code,
                        email,
                        attempt + 1,
                        max_attempts
                    );
                }
                crate::proxy::pipeline::TerminalNextStep::Stop => break,
            }
            continue;
        }

        // [FIX session-1M] 上游按 sessionId 在服务端累计会话输入,长工具循环会把累计推过 1M,
        // 之后该 sessionId 的所有请求都 400 "input token count exceeds ... 1048576"。
        // 给 (账号, 对话) 的 sessionId 升代并在同账号立即重试 1 次：若仍 400 说明单包物理超限，直接退出。
        if crate::proxy::pipeline::UpstreamClassification::is_input_token_limit_exceeded(
            status_code,
            &error_text,
        ) && !heal_flags.retried_session_token_limit_bump
        {
            heal_flags.retried_session_token_limit_bump = true;
            let generation = crate::proxy::common::session::bump_session(&account_id, &store_key);
            tracing::warn!(
                "[OpenAI] Upstream session token accumulation exceeded 1M on account {}. sessionId bumped to generation {}, retrying once on same account.",
                email, generation
            );
            force_rotate = false;
            retry_credentials = Some((
                access_token.clone(),
                project_id.clone(),
                email.clone(),
                account_id.clone(),
                0,
            ));
            continue; // 重试:下一轮 transform 时读取新代数,派生全新 sessionId
        }

        // 404 等由于模型配置或路径错误的 HTTP 异常，直接报错返回双轨制友好报文，不进行无效轮换；
        // 端点级/内部网关型 403 与账号无关，保留现有粘性会话。
        if classification.abandons_sticky_account()
            && !(status_code == 403
                && crate::models::account::is_non_account_endpoint_forbidden(&error_text))
        {
            token_manager.abandon_session(&affinity_key, &account_id);
            tracing::debug!(
                "[OpenAI] Unbound session {} from account {} due to non-retryable error (status {})",
                affinity_key, email, status_code
            );
        }
        error!(
            "OpenAI Upstream non-retryable error {} on account {}: {}",
            status_code, email, error_text
        );
        let dual_err = crate::proxy::handlers::common::build_dual_track_error(
            "openai",
            status_code,
            &mapped_model,
            &error_text,
        );
        return Ok((
            status,
            [
                ("X-Account-Email", email.as_str()),
                ("X-Mapped-Model", mapped_model.as_str()),
            ],
            Json(dual_err),
        )
            .into_response());
    }

    // 所有尝试均失败：仅当全部结构化失败状态均为 429 时返回 429
    let final_status = failure_statuses.final_status();
    let headers = crate::proxy::handlers::common::build_token_error_headers(
        Some(mapped_model.as_str()),
        last_email.as_deref(),
        &last_error,
    );

    let dual_err = crate::proxy::handlers::common::build_dual_track_error(
        "openai",
        final_status.as_u16(),
        &mapped_model,
        &last_error,
    );

    Ok((final_status, headers, Json(dual_err)).into_response())
}

fn responses_store_enabled(body: &Value) -> bool {
    body.get("store").and_then(Value::as_bool) != Some(false)
}

#[inline]
pub(crate) fn is_responses_api_path(path: &str) -> bool {
    path == "/v1/responses" || path == "/responses" || path == "/responses/compact"
}

/// 处理 Legacy Completions API (/v1/completions)
/// 将 Prompt 转换为 Chat Message 格式，复用 handle_chat_completions
pub async fn handle_completions(
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
    State(state): State<AppState>,
    headers: HeaderMap,
    upstream_recorder: Option<
        axum::extract::Extension<crate::proxy::monitor::UpstreamRequestBodyHolder>,
    >,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
    Json(mut body): Json<Value>,
) -> Response {
    let clean_start = std::time::Instant::now();
    debug!(
        "Received /v1/completions or /v1/responses payload: {} bytes",
        serialized_json_len(&body)
    );
    let debug_cfg = state.debug_logging.read().await.clone();
    let original_body = debug_logger::is_enabled(&debug_cfg).then(|| {
        crate::proxy::payload_audit::reorder_payload_fields(&debug_value_without_inline_data(&body))
    });
    let is_responses_api = is_responses_api_path(uri.path());
    let is_codex_style = body.get("input").is_some() || body.get("instructions").is_some();
    let store_response = responses_store_enabled(&body);

    let allowed_accounts = user_identity
        .as_ref()
        .and_then(|id| id.allowed_accounts())
        .cloned();

    // [MODEL GATE] /v1/completions 与 /responses 系列同样必须在选号前完成模型校验：
    // 不存在 → 404 model not exist；全池无配额 → 502 no quota accounts。
    // 两者均为网关自答：直接返回，不罚号、不解绑粘性、不进入上游重试。
    // 未携带 model 的请求不在此处拦截（交由协议自身校验）。
    let gated_model = if let Some(requested_model) = body.get("model").and_then(|v| v.as_str()) {
        let protocol = if is_responses_api {
            "openai_responses"
        } else {
            "openai_completions"
        };
        let gated = match crate::proxy::handlers::common::enforce_model_gate_resolved_scoped(
            &state,
            Some(requested_model),
            protocol,
            upstream_recorder.as_ref().map(|recorder| &recorder.0),
            allowed_accounts.as_ref(),
        )
        .await
        {
            Ok(gated) => gated,
            Err(rejection) => return rejection,
        };
        if let Err(rejection) = crate::proxy::handlers::common::enforce_token_model_access(
            user_identity.as_ref().map(|e| &e.0),
            requested_model,
            Some(&gated.model),
            protocol,
            upstream_recorder.as_ref().map(|recorder| &recorder.0),
        ) {
            return rejection;
        }
        Some(gated)
    } else {
        None
    };

    // [MULTI-TURN] 支持 previous_response_id 链式历史恢复
    // 当客户端通过 HTTP POST /v1/responses 传入 previous_response_id 时，
    // 从服务器端 session store 取出上一轮的历史，合并到本轮的 input 中
    let previous_response_id = body
        .get("previous_response_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let explicit_session_id = headers
        .get("x-session-id")
        .or_else(|| headers.get("session-id"))
        .or_else(|| headers.get("x-claude-code-session-id"))
        .and_then(|h| h.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|id| !id.is_empty())
        .or_else(|| {
            body.get("session_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
        });
    let response_id_for_save = format!("resp-{}", uuid::Uuid::new_v4());
    let http_tool_call_cache: std::collections::HashMap<String, serde_json::Value> =
        std::collections::HashMap::new();
    let mut session_parent = None;
    let mut stored_routing_session_id = None;
    let mut session_delta_input = Vec::new();
    if is_codex_style {
        let existing_input = body
            .as_object_mut()
            .and_then(|obj| obj.remove("input"))
            .and_then(|value| match value {
                Value::Array(items) => Some(items),
                _ => None,
            })
            .unwrap_or_default();

        let merged = if let Some(ref prev_id) = previous_response_id {
            if let Some((session, parent)) =
                crate::proxy::http_session_store::get_session_with_parent(prev_id).await
            {
                stored_routing_session_id = Some(parent.routing_session_id().to_string());
                let prepared = crate::proxy::http_session_store::prepare_session_input_with_storage(
                    session.input_items,
                    existing_input,
                    &http_tool_call_cache,
                    store_response,
                );
                session_delta_input = prepared.delta;
                if store_response && !prepared.reset_parent {
                    session_parent = Some(parent);
                }
                if let Some(obj) = body.as_object_mut() {
                    if !obj.contains_key("instructions") && !session.instructions.is_empty() {
                        obj.insert("instructions".to_string(), json!(session.instructions));
                    }
                    if !obj.contains_key("model") && !session.model.is_empty() {
                        obj.insert("model".to_string(), json!(session.model));
                    }
                }
                tracing::debug!(
                    "[MultiTurn] Restored session from prev_id={}, {} items in history",
                    prev_id,
                    prepared.merged.len()
                );
                prepared.merged
            } else {
                if store_response {
                    session_delta_input = existing_input.clone();
                }
                existing_input
            }
        } else {
            if store_response {
                session_delta_input = existing_input.clone();
            }
            existing_input
        };

        if let Some(obj) = body.as_object_mut() {
            obj.insert("input".to_string(), Value::Array(merged));
        }
        if let Err(message) = validate_responses_input_image_limits(body.get("input")) {
            return (StatusCode::BAD_REQUEST, message).into_response();
        }
    }
    let routing_session_id = responses_routing_session_id(
        explicit_session_id.as_deref(),
        previous_response_id.as_deref(),
        stored_routing_session_id.as_deref(),
        &response_id_for_save,
    );
    let signature_read_key = previous_response_id.clone();

    let mut bounded_session_input = None;

    // 1. Convert Payload to Messages (Shared Chat Format)
    if is_codex_style {
        merge_additional_tools_from_input(&mut body);
        let instructions = body
            .get("instructions")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let interaction_ledger = codex_ledger_from_body(&body);
        let input_items = body
            .as_object_mut()
            .and_then(|obj| obj.remove("input"))
            .and_then(|value| match value {
                Value::Array(items) => Some(items),
                _ => None,
            })
            .unwrap_or_default();
        bounded_session_input = store_response.then(|| {
            session_delta_input
                .drain(..)
                .filter_map(into_history_without_inline_media)
                .filter(|item| !item.is_null())
                .collect()
        });

        let mut messages = Vec::new();

        // System Instructions
        if !instructions.is_empty() {
            messages.push(json!({ "role": "system", "content": instructions }));
        }

        let mut call_id_to_name = std::collections::HashMap::new();
        let mut skipped_incomplete_custom_call_ids = std::collections::HashSet::new();

        // Pass 1: Build Call ID to Name Map
        {
            for item in &input_items {
                let item_type = responses_input_item_type(&item).to_string();
                if item_type == "custom_tool_call"
                    && item.get("status").and_then(|v| v.as_str()) == Some("incomplete")
                {
                    if let Some(call_id) = item
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.get("id").and_then(|v| v.as_str()))
                    {
                        skipped_incomplete_custom_call_ids.insert(call_id.to_string());
                    }
                    continue;
                }
                match item_type.as_str() {
                    "function_call" | "custom_tool_call" | "local_shell_call"
                    | "web_search_call" => {
                        let call_id = item
                            .get("call_id")
                            .and_then(|v| v.as_str())
                            .or_else(|| item.get("id").and_then(|v| v.as_str()))
                            .unwrap_or("unknown");

                        let name = if item_type == "local_shell_call" {
                            "shell".to_string()
                        } else if item_type == "web_search_call" {
                            "google_search".to_string()
                        } else {
                            responses_qualified_tool_name(item)
                                .unwrap_or_else(|| "unknown".to_string())
                        };

                        tracing::debug!("Mapped call_id {} to name {}", call_id, name);
                        call_id_to_name.insert(call_id.to_string(), name);
                    }
                    _ => {}
                }
            }
        }

        // Pass 2: Map durable conversation items to Gemini messages. Visible
        // assistant commentary stays in Codex's local transcript and must not
        // be replayed as model history.
        {
            for mut item in input_items {
                let item_type = responses_input_item_type(&item).to_string();
                if item_type == "custom_tool_call"
                    && item.get("status").and_then(|v| v.as_str()) == Some("incomplete")
                {
                    continue;
                }
                match item_type.as_str() {
                    "message" => {
                        let role = item
                            .get("role")
                            .and_then(Value::as_str)
                            .unwrap_or("user")
                            .to_string();
                        let (text_parts, image_parts) = responses_message_parts(&mut item);
                        let joined_text = text_parts.join("\n");
                        if is_codex_transcript_only_assistant_message(&item, &joined_text) {
                            continue;
                        }

                        let reasoning_content = item
                            .get("reasoning_content")
                            .or_else(|| item.get("thought"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let signature = item
                            .get("thoughtSignature")
                            .or_else(|| item.get("thought_signature"))
                            .or_else(|| item.get("signature"))
                            .and_then(Value::as_str)
                            .map(str::to_string);

                        // 若为 assistant 角色且没有任何实际正文、图像或思考元数据，属于纯空占位消息，予以过滤
                        if role == "assistant"
                            && joined_text.trim().is_empty()
                            && image_parts.is_empty()
                            && reasoning_content.is_none()
                            && signature.is_none()
                        {
                            continue;
                        }

                        // 构造消息内容：如果有图像则使用数组格式
                        let mut message = if image_parts.is_empty() {
                            let content = strip_codex_step_markers(&joined_text);
                            json!({
                                "role": role,
                                "content": content
                            })
                        } else {
                            let mut content_blocks: Vec<Value> = Vec::new();
                            let clean_text = strip_codex_step_markers(&joined_text);
                            if !clean_text.is_empty() {
                                content_blocks.push(json!({
                                    "type": "text",
                                    "text": clean_text
                                }));
                            }
                            content_blocks.extend(image_parts);
                            json!({
                                "role": role,
                                "content": content_blocks
                            })
                        };

                        if let Some(rc) = reasoning_content {
                            if let Some(obj) = message.as_object_mut() {
                                obj.insert("reasoning_content".to_string(), json!(rc));
                            }
                        }
                        if let Some(sig) = signature {
                            if let Some(obj) = message.as_object_mut() {
                                obj.insert("thoughtSignature".to_string(), json!(sig));
                            }
                        }

                        messages.push(message);
                    }
                    "reasoning" => {
                        let mut thought_text = String::new();
                        if let Some(summary_arr) = item.get("summary").and_then(Value::as_array) {
                            for s in summary_arr {
                                if let Some(t) = s.get("text").and_then(Value::as_str) {
                                    thought_text.push_str(t);
                                }
                            }
                        }
                        if thought_text.is_empty() {
                            if let Some(t) = item
                                .get("text")
                                .or_else(|| item.get("thought"))
                                .and_then(Value::as_str)
                            {
                                thought_text.push_str(t);
                            }
                        }
                        let sig = item
                            .get("thoughtSignature")
                            .or_else(|| item.get("thought_signature"))
                            .or_else(|| item.get("signature"))
                            .and_then(Value::as_str)
                            .map(str::to_string);

                        let mut msg_obj = json!({
                            "role": "assistant",
                            "content": "",
                            "reasoning_content": thought_text,
                        });
                        if let Some(s) = sig {
                            msg_obj["thoughtSignature"] = json!(s);
                        }
                        messages.push(msg_obj);
                    }
                    "function_call" | "custom_tool_call" | "local_shell_call"
                    | "web_search_call" => {
                        let mut name = responses_qualified_tool_name(&item)
                            .unwrap_or_else(|| "unknown".to_string());
                        let mut args_str = item
                            .get("arguments")
                            .and_then(|v| v.as_str())
                            .unwrap_or("{}")
                            .to_string();
                        let call_id = item
                            .get("call_id")
                            .and_then(|v| v.as_str())
                            .or_else(|| item.get("id").and_then(|v| v.as_str()))
                            .unwrap_or("unknown");

                        // Handle native shell calls
                        if item_type == "custom_tool_call" {
                            if let Some(input) = item.get("input").and_then(|v| v.as_str()) {
                                args_str = serde_json::to_string(&json!({ "input": input }))
                                    .unwrap_or_else(|_| "{}".to_string());
                            }
                        } else if item_type == "local_shell_call" {
                            name = "shell".to_string();
                            if let Some(action) = item.get("action") {
                                if let Some(exec) = action.get("exec") {
                                    let mut args_obj = serde_json::Map::new();
                                    if let Some(cmd) = exec.get("command") {
                                        let cmd_val = if cmd.is_string() {
                                            json!([cmd])
                                        } else {
                                            cmd.clone()
                                        };
                                        args_obj.insert("command".to_string(), cmd_val);
                                    }
                                    if let Some(wd) =
                                        exec.get("working_directory").or(exec.get("workdir"))
                                    {
                                        args_obj.insert("workdir".to_string(), wd.clone());
                                    }
                                    args_str = serde_json::to_string(&args_obj)
                                        .unwrap_or("{}".to_string());
                                }
                            }
                        } else if item_type == "web_search_call" {
                            name = "google_search".to_string();
                            if let Some(action) = item.get("action") {
                                let mut args_obj = serde_json::Map::new();
                                if let Some(q) = action.get("query") {
                                    args_obj.insert("query".to_string(), q.clone());
                                }
                                args_str =
                                    serde_json::to_string(&args_obj).unwrap_or("{}".to_string());
                            }
                        }

                        let tool_sig = item
                            .get("thoughtSignature")
                            .or_else(|| item.get("thought_signature"))
                            .or_else(|| item.get("signature"))
                            .and_then(Value::as_str)
                            .map(str::to_string);

                        let mut tc_obj = json!({
                            "id": call_id,
                            "type": "function",
                            "function": {
                                "name": name,
                                "arguments": args_str
                            }
                        });
                        if let Some(ref s) = tool_sig {
                            tc_obj["thoughtSignature"] = json!(s);
                        }

                        let mut message = json!({
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [ tc_obj ]
                        });
                        if let Some(ref s) = tool_sig {
                            message["thoughtSignature"] = json!(s);
                        }
                        messages.push(message);
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        let call_id = item
                            .get("call_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        if item_type == "custom_tool_call_output"
                            && skipped_incomplete_custom_call_ids.contains(&call_id)
                        {
                            tracing::warn!(
                                "Skipping output for incomplete custom tool call {}",
                                call_id
                            );
                            continue;
                        }
                        let (mut output_str, output_media) = responses_tool_output_parts(&mut item);

                        let name = if let Some(name) = call_id_to_name.get(&call_id).cloned() {
                            name
                        } else if item_type == "custom_tool_call_output" {
                            tracing::warn!(
                                "Skipping orphan custom_tool_call_output for unknown call_id {}",
                                call_id
                            );
                            continue;
                        } else {
                            tracing::warn!(
                                "Unknown function_call_output tool name for call_id {}, defaulting to 'shell'",
                                call_id
                            );
                            "shell".to_string()
                        };

                        output_str = strip_codex_step_markers(&output_str);
                        let output_content =
                            build_responses_tool_output_content(output_str, output_media);

                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "name": name,
                            "content": output_content
                        }));
                    }
                    _ => {}
                }
            }
        }
        if let Some(obj) = body.as_object_mut() {
            obj.insert("messages".to_string(), Value::Array(messages));
            if let Some(ledger) = interaction_ledger {
                obj.insert("_interaction_ledger".to_string(), json!(ledger));
            }
        }
    } else if let Some(prompt_val) = body.get("prompt") {
        // Legacy OpenAI Style: prompt -> Chat
        let prompt_str = match prompt_val {
            Value::String(s) => s.clone(),
            Value::Array(arr) => arr
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => prompt_val.to_string(),
        };
        let messages = json!([ { "role": "user", "content": prompt_str } ]);
        if let Some(obj) = body.as_object_mut() {
            obj.remove("prompt");
            obj.insert("messages".to_string(), messages);
        }
    }

    // 2. Reuse handle_chat_completions logic (wrapping with custom handler or direct call)
    // Actually, due to SSE handling differences (Codex uses different event format), we replicate the loop here or abstract it.
    // For now, let's replicate the core loop but with Codex specific SSE mapping.

    // [Fix Phase 2] Backport normalization logic from handle_chat_completions
    // Handle "instructions" + "input" (Codex style) -> system + user messages
    // This is critical because `transform_openai_request` expects `messages` to be populated.

    // [FIX] 检查是否已经有 messages (被第一次标准化处理过)
    let has_codex_fields = body.get("instructions").is_some() || body.get("input").is_some();
    let already_normalized = body
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|arr| !arr.is_empty())
        .unwrap_or(false);

    // 只有在未标准化时才进行简单转换
    if has_codex_fields && !already_normalized {
        tracing::debug!("[Codex] Performing simple normalization (messages not yet populated)");

        let mut messages = Vec::new();

        // instructions -> system message
        if let Some(inst) = body.get("instructions").and_then(|v| v.as_str()) {
            if !inst.is_empty() {
                messages.push(json!({
                    "role": "system",
                    "content": inst
                }));
            }
        }

        // input -> user message (支持对象数组形式的对话历史)
        if let Some(input) = body.get("input") {
            if let Some(s) = input.as_str() {
                messages.push(json!({
                    "role": "user",
                    "content": s
                }));
            } else if let Some(arr) = input.as_array() {
                // 判断是消息对象数组还是简单的内容块/字符串数组
                let is_message_array = arr
                    .first()
                    .and_then(|v| v.as_object())
                    .map(|obj| obj.contains_key("role") || obj.contains_key("type"))
                    .unwrap_or(false);

                if is_message_array {
                    // 深度识别：像处理 messages 一样处理 input 数组，并自动映射 Responses API 的工具流
                    for item in arr {
                        if let Some(obj) = item.as_object() {
                            let item_type = responses_input_item_type(item);
                            if !item_type.is_empty() {
                                match item_type {
                                    "message" => {
                                        let role = obj
                                            .get("role")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("user");
                                        let content =
                                            obj.get("content").cloned().unwrap_or(json!(""));
                                        messages.push(json!({ "role": role, "content": content }));
                                    }
                                    "function_call" | "custom_tool_call" => {
                                        let call_id = obj
                                            .get("call_id")
                                            .or_else(|| obj.get("id"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        let name =
                                            responses_qualified_tool_name(item).unwrap_or_default();
                                        let mut arguments = obj
                                            .get("arguments")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        if item_type == "custom_tool_call" {
                                            if let Some(input) =
                                                obj.get("input").and_then(|v| v.as_str())
                                            {
                                                arguments = serde_json::to_string(
                                                    &json!({ "input": input }),
                                                )
                                                .unwrap_or_else(|_| "{}".to_string());
                                            }
                                        }
                                        messages.push(json!({
                                            "role": "assistant",
                                            "content": "",
                                            "tool_calls": [{
                                                "id": if call_id.is_empty() { "call_unknown" } else { call_id },
                                                "type": "function",
                                                "function": { "name": name, "arguments": arguments },
                                            }],
                                        }));
                                    }
                                    "function_call_output" | "custom_tool_call_output" => {
                                        let call_id = obj
                                            .get("call_id")
                                            .or_else(|| obj.get("tool_call_id"))
                                            .or_else(|| obj.get("id"))
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        let output_value =
                                            obj.get("output").cloned().unwrap_or(json!(""));
                                        let output_str = if let Some(s) = output_value.as_str() {
                                            s.to_string()
                                        } else {
                                            output_value.to_string()
                                        };
                                        messages.push(json!({
                                            "role": "tool",
                                            "tool_call_id": call_id,
                                            "content": output_str,
                                        }));
                                    }
                                    "additional_tools" => {}
                                    _ => {
                                        messages.push(item.clone());
                                    }
                                }
                                continue;
                            }
                        }
                        messages.push(item.clone());
                    }
                } else {
                    // 降级处理：传统的字符串或混合内容拼接
                    let content = arr
                        .iter()
                        .map(|v| {
                            if let Some(s) = v.as_str() {
                                s.to_string()
                            } else if v.is_object() {
                                v.to_string()
                            } else {
                                "".to_string()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");

                    if !content.is_empty() {
                        messages.push(json!({
                            "role": "user",
                            "content": content
                        }));
                    }
                }
            } else {
                let content = input.to_string();
                if !content.is_empty() {
                    messages.push(json!({
                        "role": "user",
                        "content": content
                    }));
                }
            };
        }

        if let Some(obj) = body.as_object_mut() {
            tracing::debug!(
                "[Codex] Injecting normalized messages: {} messages",
                messages.len()
            );
            obj.insert("messages".to_string(), Value::Array(messages));
        }
    } else if already_normalized {
        tracing::debug!(
            "[Codex] Skipping normalization (messages already populated by first pass)"
        );
    }

    if is_codex_style {
        if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
            let dropped = drop_leading_orphan_tool_history(messages);
            if dropped > 0 {
                tracing::warn!(
                    dropped_messages = dropped,
                    "[Responses Compat] Dropped leading orphan tool history"
                );
            }
            if rewrite_terminal_assistant_prefill(messages) {
                tracing::debug!(
                    "[Responses Compat] Rewrote terminal assistant text prefill as user input"
                );
            }
        }
    }

    // [FIX] 在 openai_req 反序列化之前，从 body 中捕获原始 input 和 instructions
    // 用于后续 session 保存时，保留完整的工具调用历史（而非从 openai_req.messages 重建丢失信息）
    let normalized_interaction_ledger = body.get("_interaction_ledger").cloned();
    let (session_save_input, session_save_instructions) = if let Some(obj) = body.as_object_mut() {
        let input = bounded_session_input.take().unwrap_or_default();
        obj.remove("input");
        let instructions = obj
            .remove("instructions")
            .and_then(|value| match value {
                Value::String(text) => Some(text),
                _ => None,
            })
            .unwrap_or_default();
        (
            input,
            if store_response {
                instructions
            } else {
                String::new()
            },
        )
    } else {
        (Vec::new(), String::new())
    };

    let mut openai_req: OpenAIRequest = match serde_json::from_value(body) {
        Ok(req) => req,
        Err(e) => {
            return (StatusCode::BAD_REQUEST, format!("Invalid request: {}", e)).into_response();
        }
    };

    // Safety: Inject empty message if needed
    if openai_req.messages.is_empty() {
        openai_req
            .messages
            .push(crate::proxy::mappers::openai::OpenAIMessage {
                role: "user".to_string(),
                content: Some(crate::proxy::mappers::openai::OpenAIContent::String(
                    " ".to_string(),
                )),
                reasoning_content: None,
                signature: None,
                tool_calls: None,
                tool_call_id: None,
                name: None,
                refusal: None,
            });
    }

    // [NEW v4.2.0] Context Management & Reasoning Replay
    let anchor = SessionManager::openai_content_anchor(&openai_req);
    // 粘性身份只用客户端显式会话号。网关生成的 response id 和每轮
    // previous_response_id 只给会话库串历史，不进入 SessionScope。
    let session_hint = match explicit_session_id.as_deref() {
        Some(id) => json!({ "session_id": id }),
        None => json!({}),
    };
    let session_scope = crate::proxy::thinking_store::SessionScope::resolve(
        &headers,
        Some(&session_hint),
        None,
        anchor,
        user_identity
            .as_ref()
            .map(|identity| identity.token_id.as_str()),
    );
    let store_key = session_scope.store_key.clone();
    let affinity_key = session_scope.affinity_key.clone();
    openai_req.session_id = Some(store_key.clone());
    let session_id_str = store_key.clone();
    let client_session_id = session_scope.client_id.clone();
    let signature_session_id_str = session_id_str.clone();

    let client_tool_names =
        crate::proxy::mappers::openai::request::extract_client_tool_names(&openai_req.tools);
    let custom_tool_names =
        crate::proxy::mappers::openai::request::collect_custom_tool_names(&openai_req.tools);

    // Server-authoritative thinking: do NOT prefill messages.reasoning_content from
    // SignatureCache. OpenAI mapping ignores client/cached reasoning text and fills
    // placeholders via ThinkingStore hydrate + finalize instead.

    let thinking_inputs = openai_req.extract_thinking_inputs();
    let effort_hint = thinking_inputs.effort.as_deref();
    let client_switch = thinking_inputs.client_switch();
    let thinking_intent =
        crate::proxy::pipeline::resolve_thinking_intent(client_switch, effort_hint);
    let route_effort = thinking_intent.routing_effort.as_deref();
    let original_requested_model = openai_req.model.clone();
    let mapped_model = if let Some(ref gated) = gated_model {
        openai_req.model = gated.model.clone();
        crate::proxy::common::model_mapping::finalize_gated_model_route(
            &openai_req.model,
            gated.from_custom_route,
            route_effort,
        )
    } else {
        crate::proxy::common::model_mapping::resolve_model_route_with_effort(
            &openai_req.model,
            &*state.custom_mapping.read().await,
            route_effort,
        )
    };
    let trace_id = format!("req_{}", chrono::Utc::now().timestamp_subsec_millis());
    if debug_logger::is_enabled(&debug_cfg) {
        if let Some(ledger) = normalized_interaction_ledger {
            let payload = json!({
                "kind": "normalized_interaction_ledger",
                "protocol": "openai",
                "trace_id": trace_id.clone(),
                "request_path": uri.path(),
                "original_model": openai_req.model.clone(),
                "interaction_ledger": ledger,
            });
            debug_logger::write_exchange_payload(
                &debug_cfg,
                Some(&trace_id),
                "normalized_interaction_ledger",
                &payload,
            )
            .await;
        }
    }
    let token_manager = state.token_manager.clone();

    let assistant_turn_index = openai_req
        .messages
        .iter()
        .filter(|m| m.role == "assistant")
        .count();

    let upstream = state.upstream.clone();
    let text_scheduler = state.text_scheduler.clone();
    let mut text_permit: Option<crate::proxy::text_scheduler::TextPermit> = None;
    let pool_size = token_manager.len();
    // [FIX #3485] 自适应多账号池与单账号退避最大重试次数 (单账号3次，多账号整池两轮)
    let max_attempts = crate::proxy::handlers::common::calculate_max_retry_attempts(pool_size);

    let mut last_error = String::new();
    let mut last_email: Option<String> = None;
    let mut retry_state = RequestRetryState::default();
    let mut retry_credentials: Option<(String, String, String, String, u64)> = None;
    let mut attempted_accounts: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut failure_statuses = FailureStatusTracker::default();
    let mut used_attempts = 0;

    let clean_ms = clean_start.elapsed().as_micros() as f64 / 1000.0;
    // TTFT 单源口径：仅记录“首个上游数据块”；流式发头时写 -1。
    let mut ttft_ms = crate::proxy::pipeline::stream_peek::TTFT_UNKNOWN_MS;

    if debug_logger::is_enabled(&debug_cfg) {
        let payload = json!({
            "kind": "original_request",
            "protocol": "openai",
            "trace_id": trace_id,
            "request_path": uri.path(),
            "request": original_body.as_ref(),
        });
        debug_logger::write_exchange_payload(
            &debug_cfg,
            Some(&trace_id),
            "original_request",
            &payload,
        )
        .await;
    }

    let mut force_rotate = false;
    let mut retried_without_thinking = false;
    let mut heal_flags = crate::proxy::pipeline::AutoHealFlags::default();
    let mut degraded_gemini_body: Option<Value> = None;

    while let Some(attempt) = next_rotation_attempt(
        &mut used_attempts,
        max_attempts,
        retry_credentials.is_some(),
    ) {
        // [Pipeline Terminal] 全局预算耗尽：统一记终态、补 last_error、直接退出轮换
        if crate::proxy::pipeline::terminal::gate_exhausted(
            "openai",
            attempt + 1,
            &mut failure_statuses,
            &mut last_error,
        ) {
            break;
        }

        let norm_start = std::time::Instant::now();
        let headers_ms;
        // 3. 模型配置解析
        // 将 OpenAI 工具转为 Value 数组以便探测联网
        let tools_val: Option<Vec<Value>> = openai_req
            .tools
            .as_ref()
            .map(|list| list.iter().cloned().collect());
        let config = crate::proxy::mappers::common_utils::resolve_request_config(
            &original_requested_model,
            &mapped_model,
            &tools_val,
            None, // size
            None, // quality
            None, // image_size
            None, // body
        );

        let session_id = Some(affinity_key.as_str());

        let (access_token, project_id, email, account_id, _wait_ms) = if let Some(credentials) =
            retry_credentials.take()
        {
            let norm_model =
                crate::proxy::common::model_mapping::normalize_to_standard_id(&mapped_model)
                    .unwrap_or_else(|| mapped_model.clone());
            if let Err(retry_after) = text_scheduler
                .acquire_retry_rpm_ticket(
                    &credentials.3,
                    &norm_model,
                    std::time::Duration::from_secs(state.request_timeout),
                )
                .await
            {
                return crate::proxy::handlers::common::build_text_scheduler_saturated_response(
                    if is_responses_api {
                        "responses"
                    } else {
                        "openai"
                    },
                    mapped_model.as_str(),
                    &format!(
                        "All accounts reached text scheduler concurrency/RPM limit. Retry after {}s.",
                        retry_after
                    ),
                    retry_after,
                );
            }
            credentials
        } else {
            drop(text_permit.take());
            match crate::proxy::handlers::common::acquire_text_token_and_permit(
                &token_manager,
                &text_scheduler,
                &config.request_type,
                force_rotate,
                session_id,
                &mapped_model,
                &attempted_accounts,
                allowed_accounts.as_ref(),
                state.request_timeout,
            )
            .await
            {
                Ok((access_token, project_id, email, account_id, wait_ms, permit)) => {
                    text_permit = Some(permit);
                    (access_token, project_id, email, account_id, wait_ms)
                }
                Err((_status, e, retry_after)) => {
                    let protocol = if is_responses_api {
                        "responses"
                    } else {
                        "openai"
                    };
                    if let Some(ra) = retry_after {
                        return crate::proxy::handlers::common::build_text_scheduler_saturated_response(
                            protocol,
                            mapped_model.as_str(),
                            &e,
                            ra,
                        );
                    }
                    if !failure_statuses.is_empty() {
                        tracing::warn!(
                            "[{}] All available accounts attempted or exhausted for this request, breaking retry loop to return upstream error",
                            trace_id
                        );
                        break;
                    }
                    return crate::proxy::handlers::common::build_token_error_response(
                        protocol,
                        mapped_model.as_str(),
                        None,
                        &e,
                    );
                }
            }
        };

        let in_flight_guard = Arc::new(token_manager.acquire_in_flight(&account_id));

        let mapped_model = token_manager
            .resolve_dynamic_model_for_account(&account_id, &mapped_model)
            .await;

        last_email = Some(email.clone());

        info!("✓ Using account: {} (type: {})", email, config.request_type);

        let proxy_token = token_manager.get_token_by_id(&account_id);
        let tf_start = std::time::Instant::now();
        let (mut gemini_body, _routed_session, message_count, _prefix_hash) =
            if let Some(body) = degraded_gemini_body.take() {
                (body, String::new(), 0, String::new())
            } else {
                let (mut b, r, m, p) = if is_responses_api {
                    transform_openai_request_with_session(
                        &openai_req,
                        &project_id,
                        &mapped_model,
                        proxy_token.as_ref(),
                        &affinity_key,
                        signature_read_key.as_deref(),
                        true, // is_responses_api
                        retried_without_thinking,
                    )
                } else {
                    transform_openai_request_with_session(
                        &openai_req,
                        &project_id,
                        &mapped_model,
                        proxy_token.as_ref(),
                        &affinity_key,
                        None,
                        false,
                        retried_without_thinking,
                    )
                };
                if heal_flags.retried_with_capacity_promoted {
                    crate::proxy::pipeline::InboundThinkingPipeline::try_promote_to_high_capacity(
                        &mut b,
                    );
                } else if heal_flags.retried_with_budget_degraded {
                    crate::proxy::pipeline::InboundThinkingPipeline::try_degrade_thinking_budget(
                        &mut b,
                    );
                }
                (b, r, m, p)
            };
        if heal_flags.retried_with_thinking_level_clamped {
            crate::proxy::pipeline::InboundThinkingPipeline::try_clamp_thinking_level(
                &mut gemini_body,
            );
        }
        let session_id = session_id_str.clone();
        // [Signature-Retry] 400 签名错误后的重试：流水线统一去签名
        if retried_without_thinking {
            crate::proxy::pipeline::InboundThinkingPipeline::strip_signatures_for_retry(
                &mut gemini_body,
                Some(session_id.as_str()),
                &mapped_model,
            );
        }
        let tf_micros = tf_start.elapsed().as_micros() as u64;
        let norm_total_micros = norm_start.elapsed().as_micros() as u64;
        let norm_ms = norm_total_micros.saturating_sub(tf_micros) as f64 / 1000.0;
        let think_fill_ms = tf_micros as f64 / 1000.0;
        crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::sanitize_gemini_payload(
            &mut gemini_body,
        );
        crate::proxy::mappers::common_utils::ensure_gemini_payload_ends_with_user(&mut gemini_body);
        let estimated_input_tokens = crate::proxy::pipeline::estimate_tokens(&gemini_body);
        if let Some(ref recorder) = upstream_recorder {
            recorder.set_value(&gemini_body);
        }
        let gemini_body_for_debug = debug_logger::is_enabled(&debug_cfg)
            .then(|| debug_value_without_inline_data(&gemini_body));
        if debug_logger::is_enabled(&debug_cfg) {
            let payload = json!({
                "kind": "v1internal_request",
                "protocol": "openai",
                "trace_id": trace_id,
                "request_path": uri.path(),
                "original_model": openai_req.model,
                "mapped_model": mapped_model,
                "request_type": config.request_type,
                "attempt": attempt,
                "v1internal_request": gemini_body_for_debug.as_ref(),
            });
            debug_logger::write_exchange_payload(
                &debug_cfg,
                Some(&trace_id),
                "v1internal_request",
                &payload,
            )
            .await;
        }

        // [DEBUG v4.2.0] Detailed size analysis of Gemini request body
        if let Some(contents) = gemini_body.get("contents").and_then(|c| c.as_array()) {
            let mut sizes = Vec::new();
            for (idx, msg) in contents.iter().enumerate() {
                let role = msg
                    .get("role")
                    .and_then(|r| r.as_str())
                    .unwrap_or("unknown");
                sizes.push(format!(
                    "msg_{}[{}]: {} chars",
                    idx,
                    role,
                    serialized_json_len(msg)
                ));
            }

            let system_instruction_len = gemini_body
                .get("request")
                .and_then(|r| r.get("systemInstruction"))
                .map(serialized_json_len)
                .unwrap_or(0);

            let tools_len = gemini_body
                .get("request")
                .and_then(|r| r.get("tools"))
                .map(serialized_json_len)
                .unwrap_or(0);

            tracing::info!(
                "[Codex-Token-Analysis] Total parts: {}. SystemInstruction: {} chars, Tools: {} chars. Content sizes: {:?}",
                contents.len(),
                system_instruction_len,
                tools_len,
                sizes
            );
        }

        // [AUTO-CONVERSION] For Legacy/Codex as well
        let client_wants_stream = openai_req.stream;
        let force_stream_internally = !client_wants_stream;
        let list_response = client_wants_stream || force_stream_internally;
        let method = if list_response {
            "streamGenerateContent"
        } else {
            "generateContent"
        };
        let query_string = if list_response { Some("alt=sse") } else { None };

        let mut extra_headers = std::collections::HashMap::new();
        extra_headers.insert("x-session-id".to_string(), client_session_id.clone());

        let preceding_turn_anchor = gemini_body
            .get("request")
            .and_then(|r| r.get("contents"))
            .or_else(|| gemini_body.get("contents"))
            .and_then(|c| c.as_array())
            .and_then(|a| a.last())
            .cloned();
        let causal_anchor =
            crate::proxy::thinking_store::compute_causal_anchor(preceding_turn_anchor.as_ref());

        let upstream_req_start = std::time::Instant::now();
        if let Some(ref mut permit) = text_permit {
            permit.mark_dispatched();
        }
        let call_result = match upstream
            .call_v1_internal_with_headers(
                method,
                &access_token,
                gemini_body.clone(),
                query_string,
                extra_headers.clone(),
                Some(account_id.as_str()),
            )
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_error = e.clone();
                // 终态（首字节 / 上传 / 全局预算 / 重放上限）都不是账号故障：
                // 不冷却、不跨账号重放；判定、状态码与观测统一由 pipeline::terminal 给出。
                if let Some(handling) = crate::proxy::pipeline::terminal::apply_terminal(
                    &e,
                    &mut failure_statuses,
                    "openai_responses",
                    attempt + 1,
                    max_attempts,
                    upstream_req_start.elapsed().as_secs_f64(),
                    |err| token_manager.mark_account_transient_failure(&account_id, 30, err),
                ) {
                    debug!(
                        "Codex Request failed on attempt {}/{} (terminal={}): {}",
                        attempt + 1,
                        max_attempts,
                        handling.terminal.as_str(),
                        crate::proxy::upstream::client::strip_internal_markers(&e)
                    );
                    // 终态都不是账号故障：解绑 / 换号 / 原地重放统一由 pipeline 按调度模式裁决。
                    // CacheFirst 下文本请求绝不解绑 / 换号；Balance 下传输层断连先原地重连一次。
                    let terminal_plan = retry_state.plan_terminal(
                        &account_id,
                        handling.disposition,
                        token_manager.get_scheduling_mode().await,
                        config.request_type != "image_gen",
                    );
                    if terminal_plan.abandon_sticky_account {
                        token_manager.abandon_session(&affinity_key, &account_id);
                        tracing::debug!(
                            "Unbound session {} from account {} due to terminal {}",
                            affinity_key,
                            email,
                            handling.terminal.as_str()
                        );
                    }
                    match terminal_plan.next {
                        crate::proxy::pipeline::TerminalNextStep::Stop => break,
                        crate::proxy::pipeline::TerminalNextStep::RetrySameAccount => {
                            tracing::info!(
                                "Upstream terminal {} on account {} (attempt {}/{}): keeping session {} bound and retrying the same account in-place to preserve KV cache",
                                handling.terminal.as_str(),
                                email,
                                attempt + 1,
                                max_attempts,
                                affinity_key
                            );
                            retry_credentials = Some((
                                access_token.clone(),
                                project_id.clone(),
                                email.clone(),
                                account_id.clone(),
                                0,
                            ));
                            continue;
                        }
                        crate::proxy::pipeline::TerminalNextStep::Rotate => {}
                    }
                    crate::proxy::pipeline::rotation::record_attempted_account(
                        &mut attempted_accounts,
                        &account_id,
                        pool_size,
                        &mut force_rotate,
                    );
                    continue;
                }

                // [Gateway Self-Answer Guard] 模型不存在 / 无可用账号：不罚号、不轮换
                if let Some((status, reason)) =
                    crate::proxy::common::model_gate::self_answer_disposition(&e)
                {
                    failure_statuses.record(status);
                    last_error = reason.to_string();
                    break;
                }

                // 非终态（连接失败 / 调度异常）：冷却该账号并继续轮换
                failure_statuses.record(StatusCode::BAD_GATEWAY);
                token_manager.mark_account_transient_failure(&account_id, 30, &e);
                crate::proxy::pipeline::rotation::record_attempted_account(
                    &mut attempted_accounts,
                    &account_id,
                    pool_size,
                    &mut force_rotate,
                );
                debug!(
                    "Codex Request failed on attempt {}/{}: {}",
                    attempt + 1,
                    max_attempts,
                    e
                );
                continue;
            }
        };

        let effective_attempt_start = call_result.effective_attempt_start;
        let mut fallback_attempts = call_result.fallback_attempts.clone();
        let fallback_overhead_ms = call_result.fallback_overhead_s() * 1000.0;
        let attempts_b64 =
            crate::proxy::handlers::common::encode_attempts_header(&fallback_attempts);

        let response = call_result.response;
        let upstream_url = response.url().to_string();
        let status = response.status();
        if status.is_success() {
            let track_image_success = config.request_type == "image_gen";
            if !track_image_success {
                token_manager.commit_session(&affinity_key, &account_id);
                // [智能限流] 请求成功，重置该账号的连续失败计数
                token_manager.mark_account_success(&account_id);
            }

            if list_response {
                use axum::body::Body;
                use axum::response::Response;
                use futures::StreamExt;

                let upstream_meta = json!({
                    "protocol": "openai",
                    "trace_id": trace_id,
                    "request_path": uri.path(),
                    "original_model": openai_req.model,
                    "mapped_model": mapped_model,
                    "request_type": config.request_type,
                    "attempt": attempt,
                    "status": status.as_u16(),
                    "upstream_url": upstream_url,
                });
                let gemini_stream = debug_logger::wrap_stream_with_debug(
                    Box::pin(response.bytes_stream()),
                    debug_cfg.clone(),
                    trace_id.clone(),
                    "upstream_response",
                    upstream_meta,
                );

                // [Auto-Heal] 纯思考空回复流式自愈门禁 (Pipeline First)
                let auto_heal_ctx = crate::proxy::pipeline::auto_heal::ThinkingAutoHealContext {
                    upstream: upstream.clone(),
                    method: "streamGenerateContent",
                    access_token: access_token.clone(),
                    original_body: gemini_body.clone(),
                    query_string: Some("alt=sse"),
                    extra_headers: extra_headers.clone(),
                    account_id: Some(account_id.clone()),
                    trace_id: trace_id.clone(),
                    budget: crate::proxy::pipeline::budget::current(),
                };
                let gemini_stream =
                    crate::proxy::pipeline::auto_heal::wrap_stream_with_empty_thinking_auto_heal(
                        Box::pin(gemini_stream),
                        auto_heal_ctx,
                    );
                let qos_is_thinking = crate::proxy::pipeline::qos::payload_enables_thinking(
                    &gemini_body,
                    Some(&mapped_model),
                ) || openai_req.thinking.is_some()
                    || openai_req.reasoning.is_some()
                    || openai_req.reasoning_effort.is_some();
                let qos_tracker =
                    std::sync::Arc::new(crate::proxy::pipeline::qos::QosAttemptTracker::new(
                        token_manager.clone(),
                        account_id.clone(),
                        Some(affinity_key.clone()),
                        qos_is_thinking,
                        Some(estimated_input_tokens),
                    ));
                let gemini_stream = crate::proxy::pipeline::qos::wrap_gemini_stream_with_qos_usage(
                    gemini_stream,
                    qos_tracker.clone(),
                );

                // DECISION: Which stream to create?
                // If client wants stream: give them what they asked (Legacy/Codex SSE).
                // If forced stream: use Chat SSE + Collector, because our collector works on Chat format
                // and we already have logic to convert Chat JSON -> Legacy JSON.

                if client_wants_stream {
                    let mut session_completion_rx = None;
                    let openai_stream = if is_codex_style {
                        use crate::proxy::mappers::openai::streaming::create_codex_sse_stream_with_anchor_and_custom_tools;
                        let completion_tx = if store_response {
                            let (tx, rx) = tokio::sync::oneshot::channel();
                            session_completion_rx = Some(rx);
                            Some(tx)
                        } else {
                            None
                        };
                        create_codex_sse_stream_with_anchor_and_custom_tools(
                            gemini_stream,
                            openai_req.model.clone(),
                            session_id_str.clone(),
                            message_count,
                            assistant_turn_index,
                            response_id_for_save.clone(),
                            completion_tx,
                            store_response,
                            Some(causal_anchor),
                            custom_tool_names.clone(),
                        )
                    } else {
                        use crate::proxy::mappers::openai::streaming::create_legacy_sse_stream_with_anchor;
                        create_legacy_sse_stream_with_anchor(
                            gemini_stream,
                            openai_req.model.clone(),
                            session_id,
                            message_count,
                            Some(causal_anchor),
                        )
                    };

                    // [Pipeline StreamPeek] 流式响应直接返回：由 run_stream_lifecycle 的 InitialTtft
                    // 负责首字宽限与心跳保活，不再阻塞等待首包（与 Claude / Gemini 同构）。
                    headers_ms = effective_attempt_start.elapsed().as_micros() as f64 / 1000.0;
                    ttft_ms = crate::proxy::pipeline::stream_peek::TTFT_UNKNOWN_MS;
                    // [QoS] Responses 流式与 chat 同口径：首个真实数据块触发 Phase 1，流尾 usageMetadata 完成 Phase 2 核销
                    let ttft_seen = std::sync::Arc::new(std::sync::OnceLock::<f64>::new());
                    let ttft_seen_cb = ttft_seen.clone();
                    let ttft_start = effective_attempt_start;
                    let qos_tracker_cb = qos_tracker.clone();
                    let combined_stream =
                        crate::proxy::pipeline::stream_peek::wrap_stream_with_ttft_probe(
                            openai_stream,
                            ttft_start,
                            |bytes: &[u8]| {
                                crate::proxy::pipeline::stream_peek::is_heartbeat(
                                    bytes,
                                    crate::proxy::pipeline::stream_peek::StreamDialect::OpenAi,
                                )
                            },
                            move |ttft| {
                                let _ = ttft_seen_cb.set(ttft);
                                qos_tracker_cb.on_first_byte(ttft);
                            },
                        );
                    let converted_meta = json!({
                        "protocol": "openai",
                        "trace_id": trace_id,
                        "stage": "converted_codex_response",
                        "request_path": uri.path(),
                        "original_model": openai_req.model,
                        "mapped_model": mapped_model,
                        "request_type": config.request_type,
                        "attempt": attempt,
                        "status": status.as_u16(),
                        "upstream_url": upstream_url,
                    });
                    let combined_stream = debug_logger::wrap_stream_with_debug(
                        Box::pin(combined_stream),
                        debug_cfg.clone(),
                        trace_id.clone(),
                        "converted_codex_response",
                        converted_meta,
                    );

                    // 仅当转换器产生 response.completed 时保存本轮增量及必要输出。
                    if let Some(completion_rx) = session_completion_rx {
                        let save_parent = session_parent;
                        let save_input = session_save_input;
                        let save_instructions = session_save_instructions;
                        let save_model = openai_req.model.clone();
                        let rid = response_id_for_save.clone();
                        tokio::spawn(async move {
                            if let Ok((outputs, ack_tx)) = completion_rx.await {
                                let outputs = outputs
                                    .into_iter()
                                    .filter_map(into_history_without_inline_media)
                                    .collect();
                                save_session_unless_response_cancelled(
                                    ack_tx,
                                    crate::proxy::http_session_store::save_session_delta(
                                        rid,
                                        save_parent,
                                        save_input,
                                        outputs,
                                        save_instructions,
                                        save_model,
                                        routing_session_id,
                                    ),
                                )
                                .await;
                            }
                        });
                    }
                    let in_flight_guard_for_stream = Arc::clone(&in_flight_guard);
                    let combined_stream = async_stream::stream! {
                        let _in_flight = in_flight_guard_for_stream;
                        let mut s = Box::pin(combined_stream);
                        while let Some(item) = s.next().await {
                            yield item;
                        }
                    };
                    return Response::builder()
                        .header("Content-Type", "text/event-stream")
                        .header("Cache-Control", "no-cache")
                        .header("Connection", "keep-alive")
                        .safe_header("X-Account-Email", &email)
                        .safe_header("X-Mapped-Model", &mapped_model)
                        .safe_header("X-Upstream-Model", config.final_model.as_str())
                        .safe_header("X-Session-Id", &session_scope.client_id)
                        .safe_header("X-Antigravity-Session-Id", &session_scope.client_id)
                        .timing(&TimingHeaders::new(
                            clean_ms,
                            norm_ms,
                            think_fill_ms,
                            ttft_ms,
                            headers_ms,
                            fallback_overhead_ms,
                            attempts_b64.as_deref().unwrap_or(""),
                        ))
                        .safe_body(Body::from_stream(combined_stream));
                } else {
                    // Forced Stream Internal -> Convert to Legacy JSON
                    // Use CHAT SSE Stream (so Collector can parse it)
                    use crate::proxy::mappers::openai::streaming::create_openai_sse_stream_with_anchor;
                    // Note: We use create_openai_sse_stream regardless of is_codex_style here,
                    // because we just want the content aggregation which chat stream does well.
                    let is_structured = is_request_structured_output(&openai_req);
                    let mut openai_stream = create_openai_sse_stream_with_anchor(
                        gemini_stream,
                        openai_req.model.clone(),
                        if is_responses_api {
                            response_id_for_save.clone()
                        } else {
                            session_id
                        },
                        message_count,
                        Some(client_tool_names.clone()),
                        true,
                        Some(causal_anchor),
                        is_structured,
                    );

                    // [Pipeline StreamPeek] 内部强制流（非流式客户端）：返回前仍需首包，
                    // 统一走 pipeline::stream_peek；超时属于时间问题（不跨账号重放），其余错误仍可换号。
                    headers_ms = effective_attempt_start.elapsed().as_micros() as f64 / 1000.0;
                    let is_thinking = crate::proxy::pipeline::qos::payload_enables_thinking(
                        &gemini_body,
                        Some(&mapped_model),
                    ) || openai_req.thinking.is_some()
                        || openai_req.reasoning.is_some()
                        || openai_req.reasoning_effort.is_some();
                    let peek_timeout_secs = crate::proxy::pipeline::budget::clamp_secs(
                        crate::proxy::pipeline::stream_peek::peek_budget_secs(
                            false,
                            config.request_type == "image_gen",
                            is_thinking,
                            Some(estimated_input_tokens),
                        ),
                    );
                    let first_data_chunk =
                        match crate::proxy::pipeline::stream_peek::peek_first_data(
                            &mut openai_stream,
                            peek_timeout_secs,
                            |bytes| {
                                crate::proxy::pipeline::stream_peek::is_heartbeat(
                                    bytes,
                                    crate::proxy::pipeline::stream_peek::StreamDialect::OpenAi,
                                )
                            },
                            |bytes| stream_chunk_has_error_event(bytes),
                        )
                        .await
                        {
                            crate::proxy::pipeline::stream_peek::PeekOutcome::Data {
                                bytes,
                                ..
                            } => {
                                ttft_ms =
                                    effective_attempt_start.elapsed().as_micros() as f64 / 1000.0;
                                // 非流式 Responses：首块触发 Phase 1，后续收集流尾 usageMetadata 完成 Phase 2 核销
                                qos_tracker.on_first_byte(ttft_ms);
                                if let Some(effective_item) =
                                    fallback_attempts.iter_mut().find(|a| a.is_effective)
                                {
                                    effective_item.duration_s = ttft_ms / 1000.0;
                                }
                                let _ = crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE.try_with(
                                    |holder| {
                                        holder.set_attempts(fallback_attempts.clone());
                                    },
                                );
                                bytes
                            }
                            crate::proxy::pipeline::stream_peek::PeekOutcome::Timeout {
                                budget_secs,
                                ..
                            } => {
                                last_error = format!("Timeout peek internal ({}s)", budget_secs);
                                crate::proxy::pipeline::terminal::record_first_byte_timeout(
                                    "openai_responses",
                                    budget_secs,
                                    &mut failure_statuses,
                                );
                                break;
                            }
                            crate::proxy::pipeline::stream_peek::PeekOutcome::ErrorEvent {
                                ..
                            } => {
                                last_error = "Error event in internal stream".to_string();
                                force_rotate = true;
                                failure_statuses.record(StatusCode::BAD_GATEWAY);
                                continue;
                            }
                            crate::proxy::pipeline::stream_peek::PeekOutcome::StreamError {
                                error,
                                ..
                            } => {
                                last_error = format!("Internal stream error: {}", error);
                                force_rotate = true;
                                failure_statuses.record(StatusCode::BAD_GATEWAY);
                                continue;
                            }
                            crate::proxy::pipeline::stream_peek::PeekOutcome::Eof { .. } => {
                                last_error = "Empty internal stream".to_string();
                                force_rotate = true;
                                failure_statuses.record(StatusCode::BAD_GATEWAY);
                                continue;
                            }
                        };

                    let combined_stream =
                        futures::stream::once(async move { Ok::<Bytes, String>(first_data_chunk) })
                            .chain(openai_stream);
                    let converted_meta = json!({
                        "protocol": "openai",
                        "trace_id": trace_id,
                        "stage": "converted_codex_response",
                        "request_path": uri.path(),
                        "original_model": openai_req.model,
                        "mapped_model": mapped_model,
                        "request_type": config.request_type,
                        "attempt": attempt,
                        "status": status.as_u16(),
                        "upstream_url": upstream_url,
                    });
                    let combined_stream = debug_logger::wrap_stream_with_debug(
                        Box::pin(combined_stream),
                        debug_cfg.clone(),
                        trace_id.clone(),
                        "converted_codex_response",
                        converted_meta,
                    );

                    // Collect
                    use crate::proxy::mappers::openai::collector::collect_stream_to_json;
                    match collect_stream_to_json(combined_stream).await {
                        Ok(chat_resp) => {
                            let is_responses_api = is_responses_api_path(uri.path());

                            if is_responses_api {
                                let is_structured = is_request_structured_output(&openai_req);
                                let mut resp = convert_chat_response_to_responses_with_custom_tools(
                                    &chat_resp,
                                    is_structured,
                                    &custom_tool_names,
                                );
                                resp["id"] = json!(response_id_for_save.clone());
                                let outputs = resp
                                    .get("output")
                                    .and_then(Value::as_array)
                                    .cloned()
                                    .unwrap_or_default()
                                    .into_iter()
                                    .filter_map(into_history_without_inline_media)
                                    .collect();
                                if store_response {
                                    crate::proxy::http_session_store::save_session_delta(
                                        response_id_for_save.clone(),
                                        session_parent,
                                        session_save_input,
                                        outputs,
                                        session_save_instructions,
                                        openai_req.model.clone(),
                                        routing_session_id.clone(),
                                    )
                                    .await;
                                }
                                if debug_logger::is_enabled(&debug_cfg) {
                                    let payload = json!({
                                        "kind": "exchange_summary",
                                        "protocol": "openai",
                                        "trace_id": trace_id,
                                        "request_path": uri.path(),
                                        "original_codex_request": original_body.as_ref(),
                                        "gemini_request": gemini_body_for_debug.as_ref(),
                                        "converted_codex_response": resp.clone(),
                                        "gemini_raw_response_ref": "see upstream_response file with the same trace_id",
                                    });
                                    debug_logger::write_exchange_payload(
                                        &debug_cfg,
                                        Some(&trace_id),
                                        "exchange_summary",
                                        &payload,
                                    )
                                    .await;
                                }

                                return Response::builder()
                                    .status(StatusCode::OK)
                                    .header("Content-Type", "application/json")
                                    .safe_header("X-Account-Email", email.as_str())
                                    .safe_header("X-Mapped-Model", mapped_model.as_str())
                                    .safe_header("X-Upstream-Model", config.final_model.as_str())
                                    .safe_header("X-Session-Id", session_scope.client_id.as_str())
                                    .safe_header(
                                        "X-Antigravity-Session-Id",
                                        session_scope.client_id.as_str(),
                                    )
                                    .timing(&TimingHeaders::new(
                                        clean_ms,
                                        norm_ms,
                                        think_fill_ms,
                                        ttft_ms,
                                        headers_ms,
                                        fallback_overhead_ms,
                                        attempts_b64.as_deref().unwrap_or(""),
                                    ))
                                    .safe_body(Body::from(
                                        serde_json::to_string(&resp).unwrap_or_default(),
                                    ));
                            }

                            // NOW: Convert Chat Response -> Legacy Response (Same logic as below)
                            let choices = chat_resp
                                .choices
                                .iter()
                                .map(|c| {
                                    let mut text = match &c.message.content {
                                        Some(
                                            crate::proxy::mappers::openai::OpenAIContent::String(s),
                                        ) => s.clone(),
                                        _ => "".to_string(),
                                    };
                                    if let Some(ref reasoning) = c.message.reasoning_content {
                                        if !reasoning.is_empty() {
                                            text = format!("{}\n\n{}", reasoning, text);
                                        }
                                    }
                                    json!({
                                        "text": text,
                                        "index": c.index,
                                        "logprobs": null,
                                        "finish_reason": c.finish_reason
                                    })
                                })
                                .collect::<Vec<_>>();

                            let legacy_resp = json!({
                                "id": chat_resp.id,
                                "object": "text_completion",
                                "created": chat_resp.created,
                                "model": chat_resp.model,
                                "choices": choices,
                                "usage": chat_resp.usage
                            });
                            if debug_logger::is_enabled(&debug_cfg) {
                                let payload = json!({
                                    "kind": "exchange_summary",
                                    "protocol": "openai",
                                    "trace_id": trace_id,
                                    "request_path": uri.path(),
                                    "original_codex_request": original_body.as_ref(),
                                    "gemini_request": gemini_body_for_debug.as_ref(),
                                    "converted_codex_response": legacy_resp.clone(),
                                    "gemini_raw_response_ref": "see upstream_response file with the same trace_id",
                                });
                                debug_logger::write_exchange_payload(
                                    &debug_cfg,
                                    Some(&trace_id),
                                    "exchange_summary",
                                    &payload,
                                )
                                .await;
                            }

                            return Response::builder()
                                .status(StatusCode::OK)
                                .header("Content-Type", "application/json")
                                .safe_header("X-Account-Email", email.as_str())
                                .safe_header("X-Mapped-Model", mapped_model.as_str())
                                .safe_header("X-Upstream-Model", config.final_model.as_str())
                                .safe_header("X-Session-Id", session_scope.client_id.as_str())
                                .safe_header(
                                    "X-Antigravity-Session-Id",
                                    session_scope.client_id.as_str(),
                                )
                                .timing(&TimingHeaders::new(
                                    clean_ms,
                                    norm_ms,
                                    think_fill_ms,
                                    ttft_ms,
                                    headers_ms,
                                    fallback_overhead_ms,
                                    attempts_b64.as_deref().unwrap_or(""),
                                ))
                                .safe_body(Body::from(
                                    serde_json::to_string(&legacy_resp).unwrap_or_default(),
                                ));
                        }
                        Err(e) => {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                format!("Stream collection error: {}", e),
                            )
                                .into_response();
                        }
                    }
                }
            }

            headers_ms = effective_attempt_start.elapsed().as_micros() as f64 / 1000.0;
            // 直接 JSON 路径：响应头与 body 同一响应，TTFT 按响应头时间等价记录；
            // 若已有 peek 得到的首块值则保留。
            if ttft_ms < 0.0 {
                ttft_ms = headers_ms;
            }
            if let Some(effective_item) = fallback_attempts.iter_mut().find(|a| a.is_effective) {
                effective_item.duration_s = headers_ms / 1000.0;
            }
            let _ = crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE.try_with(|holder| {
                holder.set_attempts(fallback_attempts.clone());
            });
            let gemini_resp: Value = match response.json().await {
                Ok(json) => json,
                Err(e) => {
                    return (
                        StatusCode::BAD_GATEWAY,
                        [("X-Mapped-Model", mapped_model.as_str())],
                        format!("Parse error: {}", e),
                    )
                        .into_response();
                }
            };

            crate::proxy::thinking_store::capture_gemini_response_with_preceding(
                &session_id_str,
                &gemini_resp,
                preceding_turn_anchor.as_ref(),
            );

            let chat_resp = transform_openai_response_with_anchor(
                &gemini_resp,
                Some(&signature_session_id_str),
                1,
                Some(&client_tool_names),
                Some(&causal_anchor),
            );

            let is_responses_api = is_responses_api_path(uri.path());

            if is_responses_api {
                let is_structured = is_request_structured_output(&openai_req);
                let resp = convert_chat_response_to_responses_with_custom_tools(
                    &chat_resp,
                    is_structured,
                    &custom_tool_names,
                );
                if debug_logger::is_enabled(&debug_cfg) {
                    let payload = json!({
                        "kind": "exchange_summary",
                        "protocol": "openai",
                        "trace_id": trace_id,
                        "request_path": uri.path(),
                        "original_codex_request": original_body.as_ref(),
                        "gemini_request": gemini_body_for_debug.as_ref(),
                        "gemini_raw_response": gemini_resp.clone(),
                        "converted_codex_response": resp.clone(),
                    });
                    debug_logger::write_exchange_payload(
                        &debug_cfg,
                        Some(&trace_id),
                        "exchange_summary",
                        &payload,
                    )
                    .await;
                }

                return Response::builder()
                    .status(StatusCode::OK)
                    .header("Content-Type", "application/json")
                    .safe_header("X-Account-Email", email.as_str())
                    .safe_header("X-Mapped-Model", mapped_model.as_str())
                    .safe_header("X-Upstream-Model", config.final_model.as_str())
                    .safe_header("X-Session-Id", session_scope.client_id.as_str())
                    .safe_header("X-Antigravity-Session-Id", session_scope.client_id.as_str())
                    .timing_core(&TimingHeaders::new(
                        clean_ms,
                        norm_ms,
                        think_fill_ms,
                        ttft_ms,
                        headers_ms,
                        0.0,
                        "",
                    ))
                    .safe_body(Body::from(serde_json::to_string(&resp).unwrap_or_default()));
            }

            // Map Chat Response -> Legacy Completions Response
            let choices = chat_resp.choices.iter().map(|c| {
                json!({
                    "text": match &c.message.content {
                        Some(crate::proxy::mappers::openai::OpenAIContent::String(s)) => s.clone(),
                        _ => "".to_string()
                    },
                    "index": c.index,
                    "logprobs": null,
                    "finish_reason": c.finish_reason
                })
            }).collect::<Vec<_>>();

            let legacy_resp = json!({
                "id": chat_resp.id,
                "object": "text_completion",
                "created": chat_resp.created,
                "model": chat_resp.model,
                "choices": choices,
                "usage": chat_resp.usage
            });
            if debug_logger::is_enabled(&debug_cfg) {
                let payload = json!({
                    "kind": "exchange_summary",
                    "protocol": "openai",
                    "trace_id": trace_id,
                    "request_path": uri.path(),
                    "original_codex_request": original_body.as_ref(),
                    "gemini_request": gemini_body_for_debug.as_ref(),
                    "gemini_raw_response": gemini_resp.clone(),
                    "converted_codex_response": legacy_resp.clone(),
                });
                debug_logger::write_exchange_payload(
                    &debug_cfg,
                    Some(&trace_id),
                    "exchange_summary",
                    &payload,
                )
                .await;
            }

            return Response::builder()
                .status(StatusCode::OK)
                .header("Content-Type", "application/json")
                .safe_header("X-Account-Email", email.as_str())
                .safe_header("X-Mapped-Model", mapped_model.as_str())
                .safe_header("X-Upstream-Model", config.final_model.as_str())
                .safe_header("X-Session-Id", session_scope.client_id.as_str())
                .safe_header("X-Antigravity-Session-Id", session_scope.client_id.as_str())
                .timing_core(&TimingHeaders::new(
                    clean_ms,
                    norm_ms,
                    think_fill_ms,
                    ttft_ms,
                    headers_ms,
                    0.0,
                    "",
                ))
                .safe_body(Body::from(
                    serde_json::to_string(&legacy_resp).unwrap_or_default(),
                ));
        }

        // Handle errors and retry
        failure_statuses.record(status);
        let status_code = status.as_u16();
        let retry_after = response
            .headers()
            .get("Retry-After")
            .and_then(|h| h.to_str().ok())
            .map(|s| s.to_string());
        let error_text = response
            .text()
            .await
            .unwrap_or_else(|_| format!("HTTP {}", status_code));
        last_error = format!("HTTP {}: {}", status_code, error_text);

        tracing::error!(
            "[Codex-Upstream] Error Response {}: {}",
            status_code,
            error_text
        );

        // 3. 统一流水线判定与标记限流状态(用于 UI 显示)
        let classification = crate::proxy::pipeline::UpstreamClassification::classify(
            status_code,
            &error_text,
            retry_after.as_deref(),
        );

        // [Unified Pipeline 403] 协议无关统一处理非账号 403 / 结构化 VALIDATION_REQUIRED / 账号封禁
        if status_code == 403 {
            let protocol_label = if is_responses_api {
                "OpenAI-Responses"
            } else {
                "OpenAI-Completions"
            };
            crate::proxy::pipeline::policy::apply_upstream_403(
                &token_manager,
                protocol_label,
                &account_id,
                &email,
                status_code,
                &error_text,
                Some(&mapped_model),
                Some(&config.final_model),
            )
            .await;
        }

        // [FIX session-1M / #4024] 上游按 sessionId 在服务端累计会话输入，最多升代同账号重试 1 次
        if crate::proxy::pipeline::UpstreamClassification::is_input_token_limit_exceeded(
            status_code,
            &error_text,
        ) && !heal_flags.retried_session_token_limit_bump
        {
            heal_flags.retried_session_token_limit_bump = true;
            let generation = crate::proxy::common::session::bump_session(&account_id, &store_key);
            tracing::warn!(
                "[OpenAI-Responses] Upstream session token accumulation exceeded 1M on account {}. sessionId bumped to generation {}, retrying once on same account.",
                email, generation
            );
            force_rotate = false;
            retry_credentials = Some((
                access_token.clone(),
                project_id.clone(),
                email.clone(),
                account_id.clone(),
                0,
            ));
            continue;
        }

        // [Pipeline Auto-Heal] 503 过载 / 400 tool_choice 冲突 / 400 损坏图片：统一在同一账号原地修复重试
        if let Some(heal) = crate::proxy::pipeline::try_auto_heal(
            &classification,
            status_code,
            &error_text,
            &mut gemini_body,
            &mut degraded_gemini_body,
            &mut heal_flags,
        ) {
            force_rotate = false;
            retry_credentials = Some((
                access_token.clone(),
                project_id.clone(),
                email.clone(),
                account_id.clone(),
                0,
            ));
            crate::proxy::stage_trace::StageTrace::alert_current(
                "self_heal",
                format!(
                    "protocol=openai_responses kind={} status={} account={}",
                    heal.kind, status_code, email
                ),
            );
            tokio::time::sleep(std::time::Duration::from_millis(heal.delay_ms)).await;
            continue;
        }

        // [FIX Signature] 400 思考签名无效：清库 + 流水线去签名，同账号原地重试
        if classification.is_thought_signature_error() {
            if !retried_without_thinking {
                retried_without_thinking = true;
                tracing::warn!(
                    "[{}] Pipeline: Thinking signature error detected on upstream (HTTP {}). Purging corrupted signatures and retrying on same account.",
                    trace_id, status_code
                );
                session_scope.purge_signatures(&mapped_model);
                force_rotate = false;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            } else {
                tracing::warn!(
                    "[{}] Pipeline: Thinking signature error persisted after retry without thinking. Terminating retry loop.",
                    trace_id
                );
            }
        }

        // [FIX Corrupted Image] 已由 `pipeline::auto_heal::try_auto_heal` 统一处理（见上）

        if classification.is_model_not_found() {
            // [Pipeline Policy] UA 门禁短路 + 单模型临时熔断 + 是否换号的决策已下沉（与 chat 路径同构）
            let custom_ua = state.upstream.get_user_agent_override().await;
            let can_rotate = crate::proxy::pipeline::policy::apply_model_not_found_with_ua(
                &mapped_model,
                status_code,
                &error_text,
                custom_ua.as_deref(),
                attempt,
                pool_size,
                || token_manager.mark_model_unsupported(&account_id, &mapped_model, Some(900)),
            );
            if can_rotate {
                token_manager.abandon_session(&affinity_key, &account_id);
                tracing::warn!(
                    "[{}] 上游报错模型不可用 (HTTP {})，已标记账号 {} 对模型 [{}] 临时熔断，继续换号重试 ({}/{})...",
                    trace_id, status_code, email, mapped_model, attempt, pool_size
                );
                force_rotate = true;
                continue;
            }
            tracing::warn!(
                "[{}] Pipeline: Target model [{}] not found on upstream (HTTP {}). Pool exhausted without account-level lockout.",
                trace_id, mapped_model, status_code
            );
            let protocol = if is_responses_api {
                "responses"
            } else {
                "openai"
            };
            let dual_err = crate::proxy::handlers::common::build_dual_track_error_with_ua(
                protocol,
                status_code,
                &mapped_model,
                &error_text,
                custom_ua.as_deref(),
            );
            return Response::builder()
                .status(StatusCode::from_u16(status_code).unwrap_or(StatusCode::NOT_FOUND))
                .safe_header("X-Account-Email", email.as_str())
                .safe_header("X-Mapped-Model", mapped_model.as_str())
                .safe_body(Body::from(
                    serde_json::to_string(&dual_err).unwrap_or_default(),
                ));
        }

        if classification.should_lock_account_on_attempt(
            status_code,
            &error_text,
            retry_after.as_deref(),
            attempt,
        ) {
            let needs_quota_refresh = token_manager
                .mark_rate_limited_fast(
                    &email,
                    status_code,
                    retry_after.as_deref(),
                    &error_text,
                    Some(&mapped_model),
                )
                .await;
            if needs_quota_refresh {
                token_manager
                    .refresh_quota_lock_after_fast_mark(&email, Some(&mapped_model))
                    .await;
            }
        }

        let sticky_cfg = token_manager.get_sticky_config().await;
        let allow_grace =
            crate::proxy::pipeline::rotation::scheduling_allows_grace(sticky_cfg.mode, pool_size);
        let http_plan = retry_state.plan_http_retry(
            &account_id,
            status_code,
            &error_text,
            retry_after.as_deref(),
            retried_without_thinking,
            attempt,
            pool_size,
            sticky_cfg.mode,
            config.request_type != "image_gen",
            sticky_cfg.max_wait_seconds,
            allow_grace,
            &classification,
        );

        if http_plan.abandon_sticky_account {
            token_manager.abandon_session(&affinity_key, &account_id);
        }

        // 执行退避
        if apply_retry_strategy(
            http_plan.strategy.clone(),
            attempt,
            max_attempts,
            status_code,
            &trace_id,
        )
        .await
        {
            match http_plan.next {
                crate::proxy::pipeline::TerminalNextStep::RetrySameAccount => {
                    debug!(
                        "[{}] Keeping same account {} for status {} (CacheFirst/Grace in-place retry)",
                        trace_id, email, status_code
                    );
                    force_rotate = false;
                    retry_credentials = Some((
                        access_token.clone(),
                        project_id.clone(),
                        email.clone(),
                        account_id.clone(),
                        0,
                    ));
                }
                crate::proxy::pipeline::TerminalNextStep::Rotate => {
                    crate::proxy::pipeline::rotation::record_attempted_account(
                        &mut attempted_accounts,
                        &account_id,
                        pool_size,
                        &mut force_rotate,
                    );
                }
                crate::proxy::pipeline::TerminalNextStep::Stop => break,
            }
            continue;
        } else {
            // 不可重试；端点级/内部网关型 403 与账号无关，保留现有粘性会话
            if classification.abandons_sticky_account()
                && !(status_code == 403
                    && crate::models::account::is_non_account_endpoint_forbidden(&error_text))
            {
                token_manager.abandon_session(&affinity_key, &account_id);
                tracing::debug!(
                    "[OpenAI] Unbound session {} from account {} due to non-retryable error (status {})",
                    affinity_key, email, status_code
                );
            }
            let protocol = if is_responses_api {
                "responses"
            } else {
                "openai"
            };
            let dual_err = crate::proxy::handlers::common::build_dual_track_error(
                protocol,
                status_code,
                &mapped_model,
                &error_text,
            );
            return (
                status,
                [
                    ("X-Account-Email", email.as_str()),
                    ("X-Mapped-Model", mapped_model.as_str()),
                ],
                axum::Json(dual_err),
            )
                .into_response();
        }
    }

    // 所有尝试均失败
    let final_status = failure_statuses.final_status();
    let headers = crate::proxy::handlers::common::build_token_error_headers(
        Some(mapped_model.as_str()),
        last_email.as_deref(),
        &last_error,
    );
    let protocol = if is_responses_api {
        "responses"
    } else {
        "openai"
    };
    let dual_err = crate::proxy::handlers::common::build_dual_track_error(
        protocol,
        final_status.as_u16(),
        &mapped_model,
        &last_error,
    );
    (final_status, headers, axum::Json(dual_err)).into_response()
}

/// Helper to resolve token limits (context length and max output tokens) for any model ID.
pub fn resolve_model_token_limits(model_id: &str) -> (i64, i64) {
    if !model_id.is_empty() {
        if let Some(info) = crate::models::official_model::OfficialModelCatalog::get(model_id) {
            let max_tokens = info.max_tokens.unwrap_or(1_048_576);
            let max_output = info.max_output_tokens.unwrap_or(65_536);
            return (max_tokens, max_output);
        }
        let lower = model_id.to_lowercase();
        if lower.contains("claude") {
            if lower.contains("5-5") || lower.contains("5.5") {
                return (1_000_000, 128_000);
            }
            return (200_000, 64_000);
        }
        if lower.contains("gpt") || lower.contains("o1") || lower.contains("o3") {
            return (131_072, 32_768);
        }
    }
    (1_048_576, 65_536)
}

#[derive(Debug, serde::Deserialize, Default)]
pub struct PropsQuery {
    pub model: Option<String>,
}

/// llama.cpp compatible /props and /v1/props endpoint.
/// Hermes Agent and local LLM clients probe this to determine runtime n_ctx.
pub async fn handle_props(
    query: Result<axum::extract::Query<PropsQuery>, axum::extract::rejection::QueryRejection>,
) -> impl IntoResponse {
    let model_id = query.ok().and_then(|q| q.0.model).unwrap_or_default();
    let (n_ctx, n_predict) = resolve_model_token_limits(&model_id);
    let alias = if model_id.is_empty() {
        "default"
    } else {
        model_id.as_str()
    };

    let resp = json!({
        "default_generation_settings": {
            "n_ctx": n_ctx,
            "n_predict": n_predict,
        },
        "total_slots": 1,
        "model_alias": alias
    });

    (StatusCode::OK, Json(resp))
}

/// vLLM compatible /version and /v1/version endpoint.
/// Hermes Agent and vLLM clients probe this to detect server type.
pub async fn handle_version() -> impl IntoResponse {
    let resp = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "app": "antigravity-tools",
        "name": "antigravity-tools"
    });

    (StatusCode::OK, Json(resp))
}

#[cfg(test)]
mod model_probe_compatibility_tests {
    use super::*;

    #[test]
    fn test_resolve_model_token_limits() {
        let (ctx, out) = resolve_model_token_limits("gemini-3.8-flash-high");
        assert!(ctx >= 131_072, "ctx={ctx}");
        assert_eq!(out, 65_536);

        // Aliased model inherits mapped official model limits
        let (ctx_aliased, out_aliased) = resolve_model_token_limits("gpt-4o");
        assert!(ctx_aliased >= 131_072, "ctx_aliased={ctx_aliased}");
        assert_eq!(out_aliased, 32_768);

        // Uncataloged fallbacks
        let (ctx_claude, out_claude) = resolve_model_token_limits("custom-claude-unknown");
        assert_eq!(ctx_claude, 200_000);
        assert_eq!(out_claude, 64_000);

        let (ctx_gpt, out_gpt) = resolve_model_token_limits("unknown-gpt-custom");
        assert_eq!(ctx_gpt, 131_072);
        assert_eq!(out_gpt, 32_768);

        let (ctx_def, out_def) = resolve_model_token_limits("");
        assert_eq!(ctx_def, 1_048_576);
        assert_eq!(out_def, 65_536);
    }

    #[tokio::test]
    async fn test_handle_version() {
        let resp = handle_version().await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_handle_props() {
        let query = Ok(axum::extract::Query(PropsQuery {
            model: Some("gemini-3.8-flash-high".to_string()),
        }));
        let resp = handle_props(query).await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}

pub async fn handle_list_models(
    State(state): State<AppState>,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
) -> impl IntoResponse {
    let entries = crate::proxy::handlers::common::collect_model_list_entries_scoped(
        &state,
        user_identity.as_ref().map(|e| &e.0),
    )
    .await;
    let data = crate::proxy::handlers::common::openai_style_model_objects(entries);

    Json(json!({
        "object": "list",
        "data": data
    }))
}

/// OpenAI Models API: GET /v1/models/{model}
/// 检索指定模型的详细元数据
pub async fn handle_retrieve_model(
    State(state): State<AppState>,
    axum::extract::Path(model): axum::extract::Path<String>,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
) -> impl IntoResponse {
    use crate::proxy::common::model_mapping::{
        find_dynamic_model, get_all_dynamic_models_metadata,
    };

    // [MODEL GATE] GET /v1/models/:model 探测端点同样接入门禁（含已下线模型族 404）
    let gated_model = match crate::proxy::handlers::common::enforce_model_gate_scoped(
        &state,
        Some(model.as_str()),
        "openai",
        None,
        user_identity.as_ref().and_then(|id| id.allowed_accounts()),
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(rejection) => return rejection,
    };
    if let Err(rejection) = crate::proxy::handlers::common::enforce_token_model_access(
        user_identity.as_ref().map(|e| &e.0),
        model.as_str(),
        Some(&gated_model),
        "openai",
        None,
    ) {
        return rejection;
    }

    let only_raw = *state.only_raw_quota_models.read().await;
    let resolved_id = if let Some(matched_id) = find_dynamic_model(
        &state.custom_mapping,
        Some(&state.token_manager),
        only_raw,
        &model,
    )
    .await
    {
        Some(matched_id)
    } else if crate::models::official_model::OfficialModelCatalog::get(&model).is_some() {
        Some(model.clone())
    } else {
        None
    };

    if let Some(matched_id) = resolved_id {
        let (fallback_ctx, fallback_out) = resolve_model_token_limits(&matched_id);
        let metadata_map = get_all_dynamic_models_metadata(
            &state.custom_mapping,
            Some(&state.token_manager),
            only_raw,
        )
        .await;

        let meta = metadata_map
            .get(&matched_id)
            .or_else(|| metadata_map.get(&matched_id.to_lowercase()));
        let ctx_len = meta
            .and_then(|m| m.max_tokens)
            .map(|v| v as i64)
            .unwrap_or(fallback_ctx);
        let out_len = meta
            .and_then(|m| m.max_output_tokens)
            .map(|v| v as i64)
            .unwrap_or(fallback_out);

        let mut obj = json!({
            "id": matched_id,
            "object": "model",
            "created": 1706745600,
            "owned_by": "antigravity",
            "context_length": ctx_len,
            "max_context_length": ctx_len,
            "max_input_tokens": ctx_len,
            "max_model_len": ctx_len,
            "max_tokens": ctx_len,
            "input_token_limit": ctx_len,
            "max_completion_tokens": out_len,
            "max_output_tokens": out_len,
            "output_token_limit": out_len,
        });
        if let Some(m) = meta {
            if let Ok(serde_json::Value::Object(map)) = serde_json::to_value(m) {
                if let Some(target) = obj.as_object_mut() {
                    for (k, v) in map {
                        target.insert(k, v);
                    }
                }
            }
        }

        (StatusCode::OK, Json(obj)).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": {
                    "message": format!("The model '{}' does not exist", model),
                    "type": "invalid_request_error",
                    "param": "model",
                    "code": "model_not_found"
                }
            })),
        )
            .into_response()
    }
}

/// OpenAI Images API: POST /v1/images/generations
/// 处理图像生成请求，转换为 Gemini API 格式
pub async fn handle_chat_redirection(
    State(state): State<AppState>,
    headers: HeaderMap,
    upstream_recorder: Option<
        axum::extract::Extension<crate::proxy::monitor::UpstreamRequestBodyHolder>,
    >,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    handle_chat_completions(State(state), headers, upstream_recorder, None, Json(body)).await
}

async fn intercept_chat_to_image(
    state: AppState,
    headers: HeaderMap,
    tenant_id: Option<String>,
    allowed_accounts: Option<std::collections::HashSet<String>>,
    body: Value,
    model_name: &str,
) -> Result<Response, (StatusCode, String)> {
    // 1. Extract prompt from messages
    let mut prompt = String::new();
    if let Some(messages) = body.get("messages").and_then(|v| v.as_array()) {
        for msg in messages {
            if msg.get("role").and_then(|v| v.as_str()) == Some("user") {
                if let Some(content) = msg.get("content") {
                    if let Some(s) = content.as_str() {
                        prompt = s.to_string();
                    } else if let Some(arr) = content.as_array() {
                        for part in arr {
                            if part.get("type").and_then(|v| v.as_str()) == Some("text") {
                                prompt.push_str(
                                    part.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    if prompt.is_empty() {
        prompt = "A beautiful painting".to_string(); // fallback
    }

    let is_stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    // 2. Call internal image generator
    let img_req = json!({
        "prompt": prompt,
        "model": model_name,
        "n": 1,
        "response_format": "url"
    });

    match handle_images_generations_internal(state, headers, tenant_id, allowed_accounts, img_req)
        .await
    {
        Ok((email, img_res)) => {
            // Extract URL
            let mut img_markdown = String::new();
            if let Some(data) = img_res.get("data").and_then(|v| v.as_array()) {
                for item in data {
                    if let Some(url) = item.get("url").and_then(|v| v.as_str()) {
                        img_markdown.push_str(&format!("![Generated Image]({})\n\n", url));
                    }
                }
            }

            if img_markdown.is_empty() {
                img_markdown = "Failed to extract image URL from generation result.".to_string();
            }

            // 3. Construct Chat Completion Response
            if is_stream {
                use axum::body::Body;

                let chunk = json!({
                    "id": format!("chatcmpl-img-{}", uuid::Uuid::new_v4()),
                    "object": "chat.completion.chunk",
                    "created": chrono::Utc::now().timestamp(),
                    "model": model_name,
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "role": "assistant",
                            "content": img_markdown
                        },
                        "finish_reason": null
                    }]
                });

                let done_chunk = json!({
                    "id": format!("chatcmpl-img-{}", uuid::Uuid::new_v4()),
                    "object": "chat.completion.chunk",
                    "created": chrono::Utc::now().timestamp(),
                    "model": model_name,
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": "stop"
                    }]
                });

                let sse_data = format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    chunk.to_string(),
                    done_chunk.to_string()
                );

                let body = Body::from(sse_data);
                Ok(Response::builder()
                    .header("Content-Type", "text/event-stream")
                    .header("Cache-Control", "no-cache")
                    .header("X-Account-Email", email)
                    .body(body)
                    .unwrap())
            } else {
                let resp = json!({
                    "id": format!("chatcmpl-img-{}", uuid::Uuid::new_v4()),
                    "object": "chat.completion",
                    "created": chrono::Utc::now().timestamp(),
                    "model": model_name,
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": img_markdown
                        },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0 }
                });

                Ok((
                    StatusCode::OK,
                    [("X-Account-Email", email.as_str())],
                    Json(resp),
                )
                    .into_response())
            }
        }
        Err((status, msg, _email)) => Err((status, msg)),
    }
}

pub async fn handle_images_generations(
    State(state): State<AppState>,
    headers: HeaderMap,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    let req_model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("gemini-3.1-flash-image");
    let mapped_model = state.custom_mapping.read().await.get(req_model).cloned();
    if let Err(rejection) = crate::proxy::handlers::common::enforce_token_model_access(
        user_identity.as_ref().map(|e| &e.0),
        req_model,
        mapped_model.as_deref(),
        "openai",
        None,
    ) {
        return Ok(rejection);
    }

    match handle_images_generations_internal(
        state,
        headers,
        user_identity
            .as_ref()
            .map(|identity| identity.token_id.clone()),
        user_identity
            .as_ref()
            .and_then(|id| id.allowed_accounts())
            .cloned(),
        body,
    )
    .await
    {
        Ok((email_header, openai_response)) => Ok((
            StatusCode::OK,
            [("X-Account-Email", email_header.as_str())],
            Json(openai_response),
        )
            .into_response()),
        // Attach the attempted account to error responses too, so the traffic log shows
        // which account the failed (e.g. 502/503) image request used.
        Err((status, msg, email_opt)) => {
            let email = email_opt.unwrap_or_default();
            Ok((status, [("X-Account-Email", email)], msg).into_response())
        }
    }
}

pub async fn handle_images_generations_internal(
    state: AppState,
    headers: HeaderMap,
    tenant_id: Option<String>,
    allowed_accounts: Option<std::collections::HashSet<String>>,
    body: Value,
) -> Result<(String, Value), (StatusCode, String, Option<String>)> {
    // 1. 解析请求参数
    let prompt = body.get("prompt").and_then(|v| v.as_str()).ok_or((
        StatusCode::BAD_REQUEST,
        "Missing 'prompt' field".to_string(),
        None,
    ))?;
    let affinity_key = crate::proxy::thinking_store::SessionScope::resolve(
        &headers,
        Some(&body),
        None,
        prompt,
        tenant_id.as_deref(),
    )
    .affinity_key;

    let model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("gemini-3.1-flash-image");

    // [MODEL GATE] 生图入口做存在性校验（不做整池配额检查，避免与文本配额桶误杀）：
    // 不存在 / 已下线 → 404 model not exist，属于网关自答，不进入选号与账号惩罚。
    if let Some((status, reason)) =
        crate::proxy::common::model_gate::gate_inbound_model_exists_scoped(
            Some(model),
            &state.custom_mapping,
            &state.token_manager,
            allowed_accounts.as_ref(),
        )
        .await
        .rejection()
    {
        return Err((status, reason.to_string(), None));
    }

    let n = body.get("n").and_then(|v| v.as_u64()).unwrap_or(1) as usize;

    let size = body.get("size").and_then(|v| v.as_str());

    let response_format = body
        .get("response_format")
        .and_then(|v| v.as_str())
        .unwrap_or("b64_json");

    let quality = body.get("quality").and_then(|v| v.as_str());

    let image_size = generation_image_size_param(&body)
        .map_err(|message| (StatusCode::BAD_REQUEST, message, None))?;

    let style = body
        .get("style")
        .and_then(|v| v.as_str())
        .unwrap_or("vivid");

    // Canvas compatibility extension: OpenAI's standard generations endpoint does not define
    // this top-level field. Accept only inline data:image URLs and never fetch remote URLs.
    let input_images = parse_generation_input_images(body.get("image"))
        .map_err(|message| (StatusCode::BAD_REQUEST, message, None))?;

    info!(
        model = model,
        image_count = input_images.len(),
        n = n,
        size = size.unwrap_or("auto"),
        quality = quality.unwrap_or("auto"),
        style = style,
        "[Images] Received generation request"
    );

    // 2. 使用 common_utils 解析图片配置（统一逻辑，支持动态计算宽高比和 quality 映射）
    let (image_config, clean_model_name) =
        crate::proxy::mappers::common_utils::try_parse_image_config_with_params(
            model, size, quality, image_size,
        )
        .map_err(|message| (StatusCode::BAD_REQUEST, message, None))?;

    // 3. Prompt Enhancement（保留原有逻辑）
    let mut final_prompt = prompt.to_string();
    if quality == Some("hd") {
        final_prompt.push_str(", (high quality, highly detailed, 4k resolution, hdr)");
    }
    match style {
        "vivid" => final_prompt.push_str(", (vivid colors, dramatic lighting, rich details)"),
        "natural" => final_prompt.push_str(", (natural lighting, realistic, photorealistic)"),
        _ => {}
    }
    let contents_parts = build_image_contents(final_prompt, &input_images, None);

    // 4. 并发发送请求
    // 注意：不再在外部获取 Token，而是移入 Task 内部并在重试时获取
    let upstream = state.upstream.clone();
    let text_scheduler = state.text_scheduler.clone();
    let mut text_permit: Option<crate::proxy::text_scheduler::TextPermit> = None;
    let token_manager = state.token_manager.clone();
    let image_scheduler = state.image_scheduler.clone();
    let text_scheduler = state.text_scheduler.clone();
    let request_timeout = state.request_timeout;
    let max_pool_size = token_manager.len();
    // [FIX #3485] 自适应多账号池与单账号退避最大重试次数 (单账号3次，多账号整池两轮)
    let max_attempts = crate::proxy::handlers::common::calculate_max_retry_attempts(max_pool_size);

    // [Pipeline Budget] JoinSet 子任务不会继承 task_local：在 spawn 前捕获请求上下文，
    // 并在子任务内恢复，否则图片链路既没有 270s 总预算，也不会被大 body 重放护栏计数。
    let request_budget = crate::proxy::pipeline::budget::current();

    let mut tasks = JoinSet::new();

    // Track the last account actually attempted, so error responses (502/503) can be
    // attributed to an account in the traffic log instead of showing "(none)".
    let attempted_account = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));

    for _ in 0..n {
        let upstream = upstream.clone();
        let token_manager = token_manager.clone();
        let request_budget = request_budget.as_ref().map(|ctx| ctx.fork());
        let contents_parts = contents_parts.clone();
        let image_config = image_config.clone(); // 使用解析后的完整配置
        let _response_format = response_format.to_string();

        let model_to_use = clean_model_name.clone();
        let attempted_account = attempted_account.clone();
        let image_scheduler = image_scheduler.clone();
        let affinity_key = affinity_key.clone();
        let allowed_accounts = allowed_accounts.clone();

        tasks.spawn(async move {
            let mut image_permit = None;
    let mut text_permit: Option<crate::proxy::text_scheduler::TextPermit> = None;
            let mut last_error = String::new();
            let mut force_rotate = false;
            let mut retry_state = RequestRetryState::default();
            let mut retry_credentials: Option<(String, String, String, String, u64)> = None;
            let mut failure_statuses = FailureStatusTracker::default();
            let mut used_attempts = 0;

            while let Some(attempt) = next_rotation_attempt(
                &mut used_attempts,
                max_attempts,
                retry_credentials.is_some(),
            ) {
                if crate::proxy::pipeline::terminal::gate_exhausted(
                    "openai_images",
                    attempt + 1,
                    &mut failure_statuses,
                    &mut last_error,
                ) {
                    break;
                }
                let (access_token, project_id, email, account_id, _wait_ms) =
                    if let Some(credentials) = retry_credentials.take() {
                        credentials
                    } else {
                        drop(image_permit.take());
                        match token_manager
                            .get_image_token_scoped(
                                force_rotate,
                                Some(&affinity_key),
                                &model_to_use,
                                &image_scheduler,
                                request_timeout,
                                allowed_accounts.as_ref(),
                            )
                            .await
                        {
                            Ok((
                                access_token,
                                project_id,
                                email,
                                account_id,
                                wait_ms,
                                permit,
                            )) => {
                                image_permit = Some(permit);
                                (access_token, project_id, email, account_id, wait_ms)
                            }
                            Err((status, e)) => {
                                last_error = format!("Token error: {}", e);
                                failure_statuses.record(status);
                                if status == StatusCode::TOO_MANY_REQUESTS {
                                    return Err((status, e));
                                }
                                if attempt < max_attempts - 1 {
                                    tokio::time::sleep(Duration::from_millis(500)).await;
                                    continue;
                                }
                                break;
                            }
                        }
                    };
                if let Ok(mut g) = attempted_account.lock() {
                    *g = Some(email.clone());
                }

                // [FIX] Resolve to the account-specific dynamic image model, exactly like the
                // chat (openai.rs:232) and gemini (gemini.rs:155) handlers do. Sending the static
                // alias (e.g. "gemini-3-pro-image") made upstream return 404 "Requested entity was
                // not found" because each account exposes its own concrete image model id.
                let resolved_model = token_manager
                    .resolve_dynamic_model_for_account(&account_id, &model_to_use)
                    .await;

                let gemini_body = json!({
                    "project": project_id,
                    "requestId": format!("agent-{}", uuid::Uuid::new_v4()),
                    "model": resolved_model,
                    "userAgent": "antigravity",
                    "requestType": "image_gen",
                    "request": {
                        "contents": [{
                            "role": "user",
                            "parts": contents_parts
                        }],
                        "generationConfig": {
                            "candidateCount": 1, // 强制单张
                            "imageConfig": image_config // ✅ 使用完整配置（包含 aspectRatio 和 imageSize）
                        },
                        "safetySettings": [
                            { "category": "HARM_CATEGORY_HARASSMENT", "threshold": "OFF" },
                            { "category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "OFF" },
                            { "category": "HARM_CATEGORY_SEXUALLY_EXPLICIT", "threshold": "OFF" },
                            { "category": "HARM_CATEGORY_DANGEROUS_CONTENT", "threshold": "OFF" },
                        ]
                    }
                });

                let upstream_call = upstream.call_v1_internal(
                    "generateContent",
                    &access_token,
                    gemini_body,
                    None,
                    Some(account_id.as_str()),
                );
                match crate::proxy::pipeline::budget::scope_optional(
                    request_budget.clone(),
                    upstream_call,
                )
                .await
                {
                    Ok(call_result) => {
                        let response = call_result.response;
                        let status = response.status();
                        if !status.is_success() {
                            failure_statuses.record(status);
                            let retry_after = response
                                .headers()
                                .get("Retry-After")
                                .and_then(|header| header.to_str().ok())
                                .map(str::to_string);
                            let err_text = response.text().await.unwrap_or_default();
                            let status_code = status.as_u16();
                            last_error = format!("Upstream error {}: {}", status, err_text);
                            let strategy = (status_code == 429).then(|| {
                                retry_state.determine_strategy(
                                    &account_id,
                                    status_code,
                                    &err_text,
                                    retry_after.as_deref(),
                                    false,
                                )
                            });
                            // 统一流水线限流裁决：500/503等服务异常绝不打入限流
                            let classification = crate::proxy::pipeline::UpstreamClassification::classify(
                                status_code,
                                &err_text,
                                retry_after.as_deref(),
                            );
                            // (Removed premature abandon_session)
                            let should_mark_limited = classification.should_lock_account();
                            let needs_quota_refresh = if should_mark_limited {
                                tracing::warn!(
                                    "[Images] Account {} rate limited/error ({}), rotating...",
                                    email,
                                    status_code
                                );
                                token_manager
                                    .mark_rate_limited_fast(
                                        &email,
                                        status_code,
                                        retry_after.as_deref(),
                                        &err_text,
                                        Some(&resolved_model),
                                    )
                                    .await
                            } else {
                                false
                            };
                            if !matches!(strategy.as_ref(), Some(RetryStrategy::GraceRetry(_))) {
                                drop(image_permit.take());
                            }
                            if needs_quota_refresh {
                                token_manager
                                    .refresh_quota_lock_after_fast_mark(
                                        &email,
                                        Some(&resolved_model),
                                    )
                                    .await;
                            }

                            if let Some(strategy) = strategy {
                                if apply_retry_strategy(
                                    strategy.clone(),
                                    attempt,
                                    max_attempts,
                                    status_code,
                                    "image_generation",
                                )
                                .await
                                {
                                    if matches!(strategy, RetryStrategy::GraceRetry(_)) {
                                        retry_credentials = Some((
                                            access_token.clone(),
                                            project_id.clone(),
                                            email.clone(),
                                            account_id.clone(),
                                            0,
                                        ));
                                    }
                                    force_rotate =
                                        should_rotate_account(status_code, Some(&strategy));
                                    continue;
                                }
                            }

                            if status_code == 503 || status_code == 500 {
                                force_rotate = true;
                                continue; // Retry loop
                            }

                            // [FIX] 403/404 usually mean THIS account lacks the image model or
                            // project access. Rotate to another account instead of failing the
                            // whole request, so an image-capable account can serve it.
                            if (status_code == 403 || status_code == 404)
                                && attempt < max_attempts - 1
                            {
                                // 与文本链路对齐：该账号缺模型/权限时写单模型 900s 熔断，
                                // 避免下一轮再选中同一不可用账号。
                                let _ = crate::proxy::pipeline::policy::apply_model_not_found(
                                    attempt,
                                    max_attempts,
                                    || {
                                        token_manager.mark_model_unsupported(
                                            &account_id,
                                            &resolved_model,
                                            Some(900),
                                        )
                                    },
                                );
                                tracing::warn!(
                                    "[Images] Account {} returned {} for image gen, rotating to another account",
                                    email,
                                    status_code
                                );
                                force_rotate = true;
                                continue;
                            }

                            // Other errors: return
                            return Err((failure_statuses.final_status(), last_error));
                        }
                        match response.json::<Value>().await {
                            Ok(json) => {
                                if response_has_inline_image_data(&json) {
                                    token_manager.commit_session(&affinity_key, &account_id);
                                    token_manager.mark_account_success(&account_id);
                                    token_manager
                                        .clear_persisted_live_limit(
                                            &account_id,
                                            Some(&model_to_use),
                                        );
                                    return Ok((json, email, account_id));
                                }

                                // [Fixes #3756] 上游虽返回 200，但未包含合法图片数据（如安全策略拦截、拒答或空候选集）
                                let diag = extract_image_generation_diagnostic(&json);
                                tracing::warn!(
                                    account = %email,
                                    status = %diag.status,
                                    reason = %diag.message,
                                    "[Images] Upstream returned 200 OK without inline image data"
                                );
                                failure_statuses.record(diag.status);
                                last_error = diag.message.clone();

                                // 若被安全策略拦截（提示词违规或模型拒答），换账号重试相同 Prompt 毫无意义且会白白浪费额度，直接终态返回
                                if diag.is_safety_or_policy {
                                    return Err((diag.status, diag.message));
                                }

                                // 其它情况（如格式漂移或偶发空候选集）标记换号重试
                                force_rotate = true;
                                drop(image_permit.take());
                                continue;
                            }
                            Err(e) => {
                                return Err((
                                    StatusCode::BAD_GATEWAY,
                                    format!("Parse error: {}", e),
                                ))
                            }
                        }
                    }
                    Err(e) => {
                        // 终态（首字节 / 上传 / 全局预算 / 重放上限）都不是账号故障：
                        // 不轮换账号、不重复上传同一份 body（图片同样受预算与重放护栏约束）
                        if let Some(handling) = crate::proxy::pipeline::terminal::apply_terminal(
                            &e,
                            &mut failure_statuses,
                            "openai_images",
                            attempt + 1,
                            max_attempts,
                            0.0,
                            |err| {
                                token_manager.mark_account_transient_failure(&account_id, 30, err)
                            },
                        ) {
                            last_error = format!(
                                "Upstream terminal ({}): {}",
                                handling.terminal.as_str(),
                                crate::proxy::upstream::client::strip_internal_markers(&e)
                            );
                            if handling.disposition.stop_rotation {
                                break;
                            }
                            continue;
                        }
                        // [Gateway Self-Answer Guard] 模型不存在 / 无可用账号：不罚号、不轮换
                        if let Some((status, reason)) =
                            crate::proxy::common::model_gate::self_answer_disposition(&e)
                        {
                            failure_statuses.record(status);
                            last_error = reason.to_string();
                            break;
                        }
                        last_error = format!("Network error: {}", e);
                        failure_statuses.record(StatusCode::BAD_GATEWAY);
                        drop(image_permit.take());
                        continue;
                    }
                }
            }

            // All attempts failed
            Err((
                failure_statuses.final_status(),
                format!("Max retries exhausted. Last error: {}", last_error),
            ))
        });
    }

    // 5. 收集结果
    let mut images: Vec<Value> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut used_email: Option<String> = None;
    let mut used_account_ids: Vec<String> = Vec::new();
    let mut failure_statuses = FailureStatusTracker::default();

    while let Some(task) = tasks.join_next().await {
        match task {
            Ok(result) => match result {
                Ok((gemini_resp, email_used, account_id_used)) => {
                    // Capture the email from the first successful task for logging
                    if used_email.is_none() {
                        used_email = Some(email_used);
                    }
                    if !account_id_used.is_empty() && !used_account_ids.contains(&account_id_used) {
                        used_account_ids.push(account_id_used);
                    }
                    let raw = gemini_resp.get("response").unwrap_or(&gemini_resp);
                    if let Some(parts) = raw
                        .get("candidates")
                        .and_then(|c| c.get(0))
                        .and_then(|cand| cand.get("content"))
                        .and_then(|content| content.get("parts"))
                        .and_then(|p| p.as_array())
                    {
                        for part in parts {
                            if let Some(img) = part.get("inlineData") {
                                let data = img.get("data").and_then(|v| v.as_str()).unwrap_or("");
                                if !data.is_empty() {
                                    if response_format == "url" {
                                        let mime_type = img
                                            .get("mimeType")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("image/png");
                                        images.push(json!({
                                            "url": format!("data:{};base64,{}", mime_type, data)
                                        }));
                                    } else {
                                        images.push(json!({
                                            "b64_json": data
                                        }));
                                    }
                                    tracing::debug!("[Images] Task succeeded");
                                }
                            }
                        }
                    }
                }
                Err((status, e)) => {
                    tracing::error!("[Images] Task failed: {}", e);
                    failure_statuses.record(status);
                    errors.push(e);
                }
            },
            Err(e) => {
                let err_msg = format!("Task join error: {}", e);
                tracing::error!("[Images] Task join error: {}", e);
                failure_statuses.record(StatusCode::BAD_GATEWAY);
                errors.push(err_msg);
            }
        }
    }

    if images.is_empty() {
        let error_msg = if !errors.is_empty() {
            errors.join("; ")
        } else {
            "No images generated".to_string()
        };
        tracing::error!("[Images] All {} requests failed. Errors: {}", n, error_msg);

        let status = failure_statuses.final_status();

        let attempted = used_email
            .clone()
            .or_else(|| attempted_account.lock().ok().and_then(|g| g.clone()));
        return Err((status, error_msg, attempted));
    }

    // 部分成功时记录警告
    if !errors.is_empty() {
        tracing::warn!(
            "[Images] Partial success: {} out of {} requests succeeded. Errors: {}",
            images.len(),
            n,
            errors.join("; ")
        );
    }

    tracing::info!(
        "[Images] Successfully generated {} out of {} requested image(s)",
        images.len(),
        n
    );

    // 6. 构建 OpenAI 格式响应
    let openai_response = json!({
        "created": chrono::Utc::now().timestamp(),
        "data": images
    });

    // [FIX] 图像生成成功后仅刷新实际使用的账号配额 (Issue #1995)
    if !state.token_manager.is_silent_mode() && !used_account_ids.is_empty() {
        tokio::spawn(async move {
            let _ = account::refresh_accounts_quotas_by_ids(&used_account_ids).await;
        });
    }

    let email_header = used_email.unwrap_or_default();
    Ok((email_header, openai_response))
}

pub async fn handle_images_edits(
    State(state): State<AppState>,
    headers: HeaderMap,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
    mut multipart: axum::extract::Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    tracing::info!("[Images] Received edit request");

    let mut input_images: Vec<NormalizedInputImage> = Vec::new();
    let mut mask_data: Option<NormalizedInputImage> = None;
    let mut total_input_image_bytes = 0;
    let mut prompt = String::new();
    let mut n = 1;
    let mut size: Option<String> = None;
    let mut response_format = "b64_json".to_string();
    let mut model = "gemini-3.1-flash-image".to_string();
    let mut aspect_ratio: Option<String> = None;
    let mut image_size_param: Option<String> = None;
    let mut quality: Option<String> = None;
    let mut style: Option<String> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("Multipart error: {}", e)))?
    {
        let name = field.name().unwrap_or("").to_string();

        if is_edit_image_field(&name) {
            let mime_type = field
                .content_type()
                .map(|content_type| content_type.to_string())
                .unwrap_or_else(|| "image/png".to_string());
            let data = field
                .bytes()
                .await
                .map_err(|e| (StatusCode::BAD_REQUEST, format!("Image read error: {}", e)))?;
            let image = normalized_image_from_bytes(
                &data,
                &mime_type,
                input_images.len() + 1,
                total_input_image_bytes,
            )
            .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
            total_input_image_bytes = total_input_image_bytes.saturating_add(image.decoded_len);
            input_images.push(image);
        } else if name == "mask" {
            let mime_type = field
                .content_type()
                .map(|content_type| content_type.to_string())
                .unwrap_or_else(|| "image/png".to_string());
            let data = field
                .bytes()
                .await
                .map_err(|e| (StatusCode::BAD_REQUEST, format!("Mask read error: {}", e)))?;
            let mask = normalized_image_from_bytes(
                &data,
                &mime_type,
                input_images.len(),
                total_input_image_bytes,
            )
            .map_err(|message| (StatusCode::BAD_REQUEST, message))?;
            total_input_image_bytes = total_input_image_bytes.saturating_add(mask.decoded_len);
            mask_data = Some(mask);
        } else if name == "prompt" {
            prompt = field
                .text()
                .await
                .map_err(|e| (StatusCode::BAD_REQUEST, format!("Prompt read error: {}", e)))?;
        } else if name == "n" {
            if let Ok(val) = field.text().await {
                n = val.parse().unwrap_or(1);
            }
        } else if name == "size" {
            let val = field
                .text()
                .await
                .map_err(|e| (StatusCode::BAD_REQUEST, format!("Size read error: {}", e)))?;
            size = Some(val);
        } else if name == "image_size" || name == "imageSize" {
            if let Ok(val) = field.text().await {
                image_size_param = Some(val);
            }
        } else if name == "quality" {
            if let Ok(val) = field.text().await {
                quality = Some(val);
            }
        } else if name == "aspect_ratio" {
            if let Ok(val) = field.text().await {
                aspect_ratio = Some(val);
            }
        } else if name == "style" {
            if let Ok(val) = field.text().await {
                style = Some(val);
            }
        } else if name == "response_format" {
            if let Ok(val) = field.text().await {
                response_format = val;
            }
        } else if name == "model" {
            if let Ok(val) = field.text().await {
                if !val.is_empty() {
                    model = val;
                }
            }
        }
    }

    // Validation: Require either 'image' (standard edit) OR 'prompt' (generation)
    // If reference images are present, we treat it as generation with image context
    if prompt.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Missing prompt".to_string()));
    }

    let allowed_accounts = user_identity
        .as_ref()
        .and_then(|id| id.allowed_accounts())
        .cloned();

    // [MODEL GATE] 生图编辑同样在选号前做存在性校验（网关自答，不罚号）
    let gated_img_model = match crate::proxy::common::model_gate::gate_inbound_model_exists_scoped(
        Some(model.as_str()),
        &state.custom_mapping,
        &state.token_manager,
        allowed_accounts.as_ref(),
    )
    .await
    {
        decision if decision.rejection().is_some() => {
            let (status, reason) = decision.rejection().unwrap();
            return Err((status, reason.to_string()));
        }
        decision => decision.allowed_model().map(str::to_string),
    };
    if user_identity.as_ref().is_some_and(|e| {
        !e.0.allows_model_request(model.as_str(), gated_img_model.as_deref())
    }) {
        return Err((
            StatusCode::FORBIDDEN,
            format!("Model '{}' is not permitted for this API token", model),
        ));
    }
    let affinity_key = crate::proxy::thinking_store::SessionScope::resolve(
        &headers,
        None,
        None,
        prompt.clone(),
        user_identity
            .as_ref()
            .map(|identity| identity.token_id.as_str()),
    )
    .affinity_key;

    tracing::info!(
        model = model,
        n = n,
        size = size.as_deref().unwrap_or("auto"),
        aspect_ratio = aspect_ratio.as_deref().unwrap_or("auto"),
        image_size = image_size_param.as_deref().unwrap_or("auto"),
        quality = quality.as_deref().unwrap_or("auto"),
        style = style.as_deref().unwrap_or("auto"),
        image_count = input_images.len(),
        has_mask = mask_data.is_some(),
        "[Images] Received edit request metadata"
    );

    // 2. Prepare Config (Aspect Ratio / Size)
    // Priority: aspect_ratio param > size param
    // Priority: image_size param > quality param (derived from model suffix or default)

    // We reuse parse_image_config_with_params but need to adapt the inputs
    let size_input = edit_size_input(aspect_ratio.as_deref(), size.as_deref());

    let (image_config, clean_model_name) =
        crate::proxy::mappers::common_utils::try_parse_image_config_with_params(
            &model,
            size_input,
            quality.as_deref(),
            image_size_param.as_deref(),
        )
        .map_err(|message| (StatusCode::BAD_REQUEST, message))?;

    // 3. Construct Contents
    let mut final_prompt = prompt.clone();
    if let Some(s) = style {
        final_prompt.push_str(&format!(", style: {}", s));
    }
    let contents_parts = build_image_contents(final_prompt, &input_images, mask_data.as_ref());

    // 4. 并发发送请求
    // 注意：不再在外部获取 Token，而是移入 Task 内部
    let upstream = state.upstream.clone();
    let text_scheduler = state.text_scheduler.clone();
    let mut text_permit: Option<crate::proxy::text_scheduler::TextPermit> = None;
    let token_manager = state.token_manager.clone();
    let image_scheduler = state.image_scheduler.clone();
    let text_scheduler = state.text_scheduler.clone();
    let request_timeout = state.request_timeout;
    let max_pool_size = token_manager.len();
    // [FIX #3485] 自适应多账号池与单账号退避最大重试次数 (单账号3次，多账号整池两轮)
    let max_attempts = crate::proxy::handlers::common::calculate_max_retry_attempts(max_pool_size);

    let request_budget = crate::proxy::pipeline::budget::current();

    let mut tasks = JoinSet::new();
    for _ in 0..n {
        let upstream = upstream.clone();
        let token_manager = token_manager.clone();
        let request_budget = request_budget.as_ref().map(|ctx| ctx.fork());
        let contents_parts = contents_parts.clone();
        let image_config = image_config.clone();
        let response_format = response_format.clone();
        let model_to_use = clean_model_name.clone();
        let image_scheduler = image_scheduler.clone();
        let affinity_key = affinity_key.clone();
        let allowed_accounts = allowed_accounts.clone();

        tasks.spawn(async move {
            let mut image_permit = None;
    let mut text_permit: Option<crate::proxy::text_scheduler::TextPermit> = None;
            let mut last_error = String::new();
            let mut force_rotate = false;
            let mut retry_state = RequestRetryState::default();
            let mut retry_credentials: Option<(String, String, String, String, u64)> = None;
            let mut failure_statuses = FailureStatusTracker::default();
            let mut used_attempts = 0;

            while let Some(attempt) = next_rotation_attempt(
                &mut used_attempts,
                max_attempts,
                retry_credentials.is_some(),
            ) {
                if crate::proxy::pipeline::terminal::gate_exhausted(
                    "openai_images",
                    attempt + 1,
                    &mut failure_statuses,
                    &mut last_error,
                ) {
                    break;
                }
                // 4.1 获取 Token
                let (access_token, project_id, email, account_id, _wait_ms) =
                    if let Some(credentials) = retry_credentials.take() {
                        credentials
                    } else {
                        drop(image_permit.take());
                        match token_manager
                            .get_image_token_scoped(
                                force_rotate,
                                Some(&affinity_key),
                                image_account_selection_target(&model_to_use),
                                &image_scheduler,
                                request_timeout,
                                allowed_accounts.as_ref(),
                            )
                            .await
                        {
                            Ok((access_token, project_id, email, account_id, wait_ms, permit)) => {
                                image_permit = Some(permit);
                                (access_token, project_id, email, account_id, wait_ms)
                            }
                            Err((status, e)) => {
                                last_error = format!("Token error: {}", e);
                                failure_statuses.record(status);
                                if status == StatusCode::TOO_MANY_REQUESTS {
                                    return Err((status, e));
                                }
                                if attempt < max_attempts - 1 {
                                    tokio::time::sleep(Duration::from_millis(500)).await;
                                    continue;
                                }
                                break;
                            }
                        }
                    };

                let resolved_model = token_manager
                    .resolve_dynamic_model_for_account(&account_id, &model_to_use)
                    .await;

                // 4.2 Construct Request Body (Need project_id and account-resolved model)
                let gemini_body = build_image_edit_body(
                    project_id.clone(),
                    &resolved_model,
                    contents_parts.clone(),
                    image_config.clone(),
                );

                let upstream_call = upstream.call_v1_internal(
                    "generateContent",
                    &access_token,
                    gemini_body,
                    None,
                    Some(account_id.as_str()),
                );
                match crate::proxy::pipeline::budget::scope_optional(
                    request_budget.clone(),
                    upstream_call,
                )
                .await
                {
                    Ok(call_result) => {
                        let response = call_result.response;
                        let status = response.status();
                        if !status.is_success() {
                            failure_statuses.record(status);
                            let retry_after = response
                                .headers()
                                .get("Retry-After")
                                .and_then(|header| header.to_str().ok())
                                .map(str::to_string);
                            let err_text = response.text().await.unwrap_or_default();
                            let status_code = status.as_u16();
                            last_error = format!("Upstream error {}: {}", status, err_text);
                            let strategy = (status_code == 429).then(|| {
                                retry_state.determine_strategy(
                                    &account_id,
                                    status_code,
                                    &err_text,
                                    retry_after.as_deref(),
                                    false,
                                )
                            });
                            // 统一流水线限流裁决：500/503等服务异常绝不打入限流
                            let classification =
                                crate::proxy::pipeline::UpstreamClassification::classify(
                                    status_code,
                                    &err_text,
                                    retry_after.as_deref(),
                                );
                            // (Removed premature abandon_session)
                            let should_mark_limited = classification.should_lock_account();
                            let needs_quota_refresh = if should_mark_limited {
                                tracing::warn!(
                                    "[Images] Account {} rate limited/error ({}), rotating...",
                                    email,
                                    status_code
                                );
                                token_manager
                                    .mark_rate_limited_fast(
                                        &email,
                                        status_code,
                                        retry_after.as_deref(),
                                        &err_text,
                                        Some(&resolved_model),
                                    )
                                    .await
                            } else {
                                false
                            };
                            if !matches!(strategy.as_ref(), Some(RetryStrategy::GraceRetry(_))) {
                                drop(image_permit.take());
                            }
                            if needs_quota_refresh {
                                token_manager
                                    .refresh_quota_lock_after_fast_mark(
                                        &email,
                                        Some(&resolved_model),
                                    )
                                    .await;
                            }

                            if let Some(strategy) = strategy {
                                if apply_retry_strategy(
                                    strategy.clone(),
                                    attempt,
                                    max_attempts,
                                    status_code,
                                    "image_edit",
                                )
                                .await
                                {
                                    if matches!(strategy, RetryStrategy::GraceRetry(_)) {
                                        retry_credentials = Some((
                                            access_token.clone(),
                                            project_id.clone(),
                                            email.clone(),
                                            account_id.clone(),
                                            0,
                                        ));
                                    }
                                    force_rotate =
                                        should_rotate_account(status_code, Some(&strategy));
                                    continue;
                                }
                            }

                            if status_code == 503 || status_code == 500 {
                                continue; // Retry loop
                            }

                            // [FIX] 403/404 usually mean THIS account lacks the image model or
                            // project access. Rotate to another account instead of failing the
                            // whole request (same contract as image generations).
                            if (status_code == 403 || status_code == 404)
                                && attempt < max_attempts - 1
                            {
                                // 与文本链路对齐：该账号缺模型/权限时写单模型 900s 熔断。
                                let _ = crate::proxy::pipeline::policy::apply_model_not_found(
                                    attempt,
                                    max_attempts,
                                    || {
                                        token_manager.mark_model_unsupported(
                                            &account_id,
                                            &resolved_model,
                                            Some(900),
                                        )
                                    },
                                );
                                tracing::warn!(
                                    "[Images] Account {} returned {} for image edit, rotating to another account",
                                    email,
                                    status_code
                                );
                                force_rotate = true;
                                continue;
                            }
                            return Err((failure_statuses.final_status(), last_error));
                        }
                        match response.json::<Value>().await {
                            Ok(json) => {
                                if response_has_inline_image_data(&json) {
                                    token_manager.commit_session(&affinity_key, &account_id);
                                    token_manager.mark_account_success(&account_id);
                                    token_manager.clear_persisted_live_limit(
                                        &account_id,
                                        Some(&model_to_use),
                                    );
                                    return Ok((json, response_format.clone(), email, account_id));
                                }

                                // [Fixes #3756] 上游编辑接口虽返回 200，但未包含合法图片数据
                                let diag = extract_image_generation_diagnostic(&json);
                                tracing::warn!(
                                    account = %email,
                                    status = %diag.status,
                                    reason = %diag.message,
                                    "[Images] Upstream edit returned 200 OK without inline image data"
                                );
                                failure_statuses.record(diag.status);
                                last_error = diag.message.clone();

                                if diag.is_safety_or_policy {
                                    return Err((diag.status, diag.message));
                                }

                                force_rotate = true;
                                drop(image_permit.take());
                                continue;
                            }
                            Err(e) => {
                                return Err((
                                    StatusCode::BAD_GATEWAY,
                                    format!("Parse error: {}", e),
                                ))
                            }
                        }
                    }
                    Err(e) => {
                        // 终态（首字节 / 上传 / 全局预算 / 重放上限）都不是账号故障：
                        // 不轮换账号、不重复上传同一份 body（图片同样受预算与重放护栏约束）
                        if let Some(handling) = crate::proxy::pipeline::terminal::apply_terminal(
                            &e,
                            &mut failure_statuses,
                            "openai_images",
                            attempt + 1,
                            max_attempts,
                            0.0,
                            |err| {
                                token_manager.mark_account_transient_failure(&account_id, 30, err)
                            },
                        ) {
                            last_error = format!(
                                "Upstream terminal ({}): {}",
                                handling.terminal.as_str(),
                                crate::proxy::upstream::client::strip_internal_markers(&e)
                            );
                            if handling.disposition.stop_rotation {
                                break;
                            }
                            continue;
                        }
                        // [Gateway Self-Answer Guard] 模型不存在 / 无可用账号：不罚号、不轮换
                        if let Some((status, reason)) =
                            crate::proxy::common::model_gate::self_answer_disposition(&e)
                        {
                            failure_statuses.record(status);
                            last_error = reason.to_string();
                            break;
                        }
                        last_error = format!("Network error: {}", e);
                        failure_statuses.record(StatusCode::BAD_GATEWAY);
                        drop(image_permit.take());
                        continue;
                    }
                }
            }
            Err((
                failure_statuses.final_status(),
                format!("Max retries exhausted. Last error: {}", last_error),
            ))
        });
    }

    // 5. Collect Results
    let mut images: Vec<Value> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let mut used_email: Option<String> = None;
    let mut used_account_ids: Vec<String> = Vec::new();
    let mut failure_statuses = FailureStatusTracker::default();

    while let Some(task) = tasks.join_next().await {
        match task {
            Ok(result) => match result {
                Ok((gemini_resp, response_format, email_used, account_id_used)) => {
                    if used_email.is_none() {
                        used_email = Some(email_used);
                    }
                    if !account_id_used.is_empty() && !used_account_ids.contains(&account_id_used) {
                        used_account_ids.push(account_id_used);
                    }
                    let raw = gemini_resp.get("response").unwrap_or(&gemini_resp);
                    if let Some(parts) = raw
                        .get("candidates")
                        .and_then(|c| c.get(0))
                        .and_then(|cand| cand.get("content"))
                        .and_then(|content| content.get("parts"))
                        .and_then(|p| p.as_array())
                    {
                        for part in parts {
                            if let Some(img) = part.get("inlineData") {
                                let data = img.get("data").and_then(|v| v.as_str()).unwrap_or("");
                                if !data.is_empty() {
                                    if response_format == "url" {
                                        let mime_type = img
                                            .get("mimeType")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("image/png");
                                        images.push(json!({
                                            "url": format!("data:{};base64,{}", mime_type, data)
                                        }));
                                    } else {
                                        images.push(json!({
                                            "b64_json": data
                                        }));
                                    }
                                    tracing::debug!("[Images] Task succeeded");
                                }
                            }
                        }
                    }
                }
                Err((status, e)) => {
                    tracing::error!("[Images] Task failed: {}", e);
                    failure_statuses.record(status);
                    errors.push(e);
                }
            },
            Err(e) => {
                let err_msg = format!("Task join error: {}", e);
                tracing::error!("[Images] Task join error: {}", e);
                failure_statuses.record(StatusCode::BAD_GATEWAY);
                errors.push(err_msg);
            }
        }
    }

    if images.is_empty() {
        let error_msg = if !errors.is_empty() {
            errors.join("; ")
        } else {
            "No images generated".to_string()
        };
        tracing::error!(
            "[Images] All {} edit requests failed. Errors: {}",
            n,
            error_msg
        );
        let status = failure_statuses.final_status();

        return Err((status, error_msg));
    }

    if !errors.is_empty() {
        tracing::warn!(
            "[Images] Partial success: {} out of {} requests succeeded. Errors: {}",
            images.len(),
            n,
            errors.join("; ")
        );
    }

    tracing::info!(
        "[Images] Successfully generated {} out of {} requested edited image(s)",
        images.len(),
        n
    );

    let openai_response = json!({
        "created": chrono::Utc::now().timestamp(),
        "data": images
    });

    if !state.token_manager.is_silent_mode() && !used_account_ids.is_empty() {
        tokio::spawn(async move {
            let _ = account::refresh_accounts_quotas_by_ids(&used_account_ids).await;
        });
    }

    let email_header = used_email.unwrap_or_default();
    Ok((
        StatusCode::OK,
        [
            ("X-Mapped-Model", clean_model_name.as_str()),
            ("X-Account-Email", email_header.as_str()),
        ],
        Json(openai_response),
    )
        .into_response())
}

// ==========================================
// CODE INTEGRATION: Codex WebSocket Handler
// ==========================================

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use futures::StreamExt;
use uuid::Uuid;

// ==========================================

// CODE INTEGRATION: Global Tool Call Cache

// ==========================================

use std::sync::OnceLock;

use tokio::sync::RwLock as TokioRwLock;

use std::collections::HashMap;

const WEBSOCKET_TOOL_CALL_CACHE_MAX_ENTRIES: usize = 2048;
const WEBSOCKET_TOOL_CALL_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2 * 3600);
const WEBSOCKET_SESSION_TOOL_CACHE_MAX: usize = 512;

static WEBSOCKET_TOOL_CALL_CACHE: OnceLock<
    TokioRwLock<HashMap<String, (Value, std::time::Instant)>>,
> = OnceLock::new();

pub fn websocket_tool_call_cache_len() -> usize {
    WEBSOCKET_TOOL_CALL_CACHE
        .get()
        .and_then(|cache| cache.try_read().ok().map(|g| g.len()))
        .unwrap_or(0)
}

pub fn get_cached_tool_call(call_id: &str) -> Option<Value> {
    if let Some(cache) = WEBSOCKET_TOOL_CALL_CACHE.get() {
        if let Ok(guard) = cache.try_read() {
            return guard
                .get(call_id)
                .filter(|(_, ts)| ts.elapsed() < WEBSOCKET_TOOL_CALL_CACHE_TTL)
                .map(|(v, _)| v.clone());
        }
    }

    None
}

pub fn insert_cached_tool_call(call_id: String, item: Value) {
    if call_id.is_empty() {
        return;
    }

    let cache = WEBSOCKET_TOOL_CALL_CACHE.get_or_init(|| TokioRwLock::new(HashMap::new()));

    if let Ok(mut guard) = cache.try_write() {
        guard.insert(call_id, (item, std::time::Instant::now()));
        if guard.len() > WEBSOCKET_TOOL_CALL_CACHE_MAX_ENTRIES {
            guard.retain(|_, (_, ts)| ts.elapsed() < WEBSOCKET_TOOL_CALL_CACHE_TTL);
            if guard.len() > WEBSOCKET_TOOL_CALL_CACHE_MAX_ENTRIES {
                let target = WEBSOCKET_TOOL_CALL_CACHE_MAX_ENTRIES * 4 / 5;
                let remove_count = guard.len().saturating_sub(target);
                let mut by_age: Vec<(String, std::time::Instant)> =
                    guard.iter().map(|(k, (_, ts))| (k.clone(), *ts)).collect();
                by_age.sort_unstable_by_key(|(_, ts)| *ts);
                for (k, _) in by_age.into_iter().take(remove_count) {
                    guard.remove(&k);
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct WebsocketSessionState {
    last_request: Option<Value>,
    last_response_output: Value,
    last_response_id: String,
    last_response_pending_tool_call_ids: Vec<String>,
    tool_call_cache: std::collections::HashMap<String, Value>,
    tool_call_cache_order: std::collections::VecDeque<String>,
}

impl WebsocketSessionState {
    fn insert_tool_call(&mut self, call_id: String, item: Value) {
        if call_id.is_empty() {
            return;
        }
        let is_new = self.tool_call_cache.insert(call_id.clone(), item).is_none();
        if is_new {
            self.tool_call_cache_order.push_back(call_id);
        }
        while self.tool_call_cache.len() > WEBSOCKET_SESSION_TOOL_CACHE_MAX {
            let Some(oldest) = self.tool_call_cache_order.pop_front() else {
                break;
            };
            self.tool_call_cache.remove(&oldest);
        }
    }
}

fn extract_ws_client_ip(peer_ip: Option<std::net::IpAddr>, headers: &HeaderMap) -> String {
    let trusted_proxy = peer_ip.is_some_and(|ip| match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local()
        }
    });
    if trusted_proxy {
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|raw| raw.split(',').next())
            .map(str::trim)
            .filter(|s| s.parse::<std::net::IpAddr>().is_ok())
        {
            return ip.to_string();
        }
        if let Some(ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| s.parse::<std::net::IpAddr>().is_ok())
        {
            return ip.to_string();
        }
    }
    peer_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

pub async fn handle_responses_websocket(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State(state): State<AppState>,
    connect_info: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
) -> Response {
    let peer_ip = connect_info.map(|ci| ci.0.ip());
    let client_ip = extract_ws_client_ip(peer_ip, &headers);
    ws.on_upgrade(move |socket| {
        handle_websocket_session(socket, headers, state, user_identity, client_ip)
    })
}

async fn handle_websocket_session(
    mut socket: WebSocket,
    headers: HeaderMap,
    state: AppState,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
    client_ip: String,
) {
    tracing::info!("Codex responses websocket: client connected");
    let ws_user_agent = headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let mut session_state = WebsocketSessionState {
        last_request: None,
        last_response_output: json!([]),
        last_response_id: String::new(),
        last_response_pending_tool_call_ids: Vec::new(),
        tool_call_cache: std::collections::HashMap::new(),
        tool_call_cache_order: std::collections::VecDeque::new(),
    };

    while let Some(msg_result) = socket.recv().await {
        let msg = match msg_result {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("responses websocket: read message failed: {:?}", e);
                break;
            }
        };

        let text = match msg {
            Message::Text(t) => t,
            Message::Binary(b) => match String::from_utf8(b) {
                Ok(s) => s,
                Err(_) => continue,
            },
            Message::Close(_) => {
                tracing::info!("responses websocket: client disconnected");
                break;
            }
            _ => continue,
        };

        // 每轮消息重新校验服务运行状态与 UserToken 有效性，防止停服或吊销令牌后长连接继续消费配额
        if !*state.is_running.read().await {
            let error_ev = json!({
                "type": "error",
                "error": {
                    "message": "Proxy service is currently disabled",
                    "type": "server_error",
                    "code": "503"
                }
            });
            let _ = socket.send(Message::Text(error_ev.to_string())).await;
            continue;
        }
        let mut live_user_identity = user_identity.clone();
        if let Some(ref identity) = user_identity {
            match crate::modules::user_token_db::validate_token(&identity.token, &client_ip) {
                Ok((true, _)) => {
                    if let Ok(Some(fresh_token)) =
                        crate::modules::user_token_db::get_token_by_value(&identity.token)
                    {
                        live_user_identity = Some(axum::extract::Extension(
                            crate::proxy::middleware::auth::UserTokenIdentity::from_user_token(
                                fresh_token,
                            ),
                        ));
                    }
                }
                Ok((false, reason)) => {
                    let msg = reason.unwrap_or_else(|| "Access denied".to_string());
                    tracing::warn!(
                        token_id = %identity.token_id,
                        client_ip = %client_ip,
                        "WebSocket turn rejected by UserToken re-validation: {}",
                        msg
                    );
                    let error_ev = json!({
                        "type": "error",
                        "error": {
                            "message": msg,
                            "type": "token_rejected",
                            "code": "403"
                        }
                    });
                    let _ = socket.send(Message::Text(error_ev.to_string())).await;
                    break;
                }
                Err(e) => {
                    tracing::error!("WebSocket UserToken validation error: {}", e);
                    let error_ev = json!({
                        "type": "error",
                        "error": {
                            "message": "Token validation failed",
                            "type": "server_error",
                            "code": "500"
                        }
                    });
                    let _ = socket.send(Message::Text(error_ev.to_string())).await;
                    break;
                }
            }
        }

        let turn_start = std::time::Instant::now();

        let payload: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                let error_ev = json!({
                    "type": "error",
                    "error": {
                        "message": format!("Invalid JSON: {}", e),
                        "type": "invalid_request_error"
                    }
                });
                let _ = socket.send(Message::Text(error_ev.to_string())).await;
                continue;
            }
        };
        drop(text);
        let ws_trace_id = format!("ws_{}", chrono::Utc::now().timestamp_subsec_millis());
        let debug_cfg = state.debug_logging.read().await.clone();
        if debug_logger::is_enabled(&debug_cfg) {
            let payload_log = json!({
                "kind": "codex_websocket_raw_request",
                "protocol": "codex_websocket",
                "trace_id": ws_trace_id,
                "payload": debug_value_without_inline_data(&payload),
            });
            debug_logger::write_exchange_payload(
                &debug_cfg,
                Some(&ws_trace_id),
                "codex_websocket_raw_request",
                &payload_log,
            )
            .await;
        }

        if should_handle_prewarm_locally(&payload, &session_state) {
            let (created, completed) = handle_prewarm_locally(&payload, &mut session_state);
            let _ = socket.send(Message::Text(created.to_string())).await;
            let _ = socket.send(Message::Text(completed.to_string())).await;
            if debug_logger::is_enabled(&debug_cfg) {
                let payload_log = json!({
                    "kind": "codex_websocket_local_response",
                    "protocol": "codex_websocket",
                    "trace_id": ws_trace_id,
                    "events": [created, completed],
                });
                debug_logger::write_exchange_payload(
                    &debug_cfg,
                    Some(&ws_trace_id),
                    "codex_websocket_local_response",
                    &payload_log,
                )
                .await;
            }
            continue;
        }

        let normalized = match normalize_responses_websocket_request(payload, &mut session_state) {
            Ok(n) => n,
            Err(e) => {
                let error_ev = json!({
                    "type": "error",
                    "error": {
                        "message": e,
                        "type": "invalid_request_error"
                    }
                });
                let _ = socket.send(Message::Text(error_ev.to_string())).await;
                continue;
            }
        };

        let openai_body = convert_codex_to_openai_request(normalized);
        let turn_model = openai_body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let custom_tool_names =
            crate::proxy::mappers::openai::request::collect_custom_tool_names_from_value(
                openai_body.get("tools"),
            );
        let request_context = crate::proxy::pipeline::budget::RequestContext::new(
            crate::proxy::pipeline::budget::deadline_now(),
        );
        if let Some(ref identity) = live_user_identity {
            request_context.set_model_access(identity.model_access.clone(), "");
        }
        let response_result = crate::proxy::pipeline::budget::scope(
            request_context.clone(),
            handle_chat_completions(
                State(state.clone()),
                headers.clone(),
                None,
                live_user_identity.clone(),
                Json(openai_body),
            ),
        )
        .await;

        let response = match response_result {
            Ok(res) => res.into_response(),
            Err((status, err_msg)) => {
                if let Some(ref identity) = user_identity {
                    let _ = crate::modules::user_token_db::record_token_usage_and_ip(
                        &identity.token_id,
                        &client_ip,
                        &turn_model,
                        0,
                        0,
                        status.as_u16(),
                        ws_user_agent.clone(),
                    );
                }
                state
                    .monitor
                    .log_request(crate::proxy::monitor::ProxyRequestLog {
                        id: uuid::Uuid::new_v4().to_string(),
                        timestamp: chrono::Utc::now().timestamp(),
                        method: "WS".to_string(),
                        url: "/v1/responses".to_string(),
                        status: status.as_u16(),
                        duration: turn_start.elapsed().as_millis() as u64,
                        model: Some(turn_model.clone()),
                        mapped_model: None,
                        upstream_model: None,
                        account_email: None,
                        client_ip: Some(client_ip.clone()),
                        error: Some(err_msg.clone()),
                        request_body: None,
                        upstream_request_body: None,
                        response_body: None,
                        request_headers: None,
                        upstream_request_headers: None,
                        response_headers: None,
                        input_tokens: None,
                        output_tokens: None,
                        cached_tokens: None,
                        reasoning_tokens: None,
                        protocol: Some("openai".to_string()),
                        username: user_identity.as_ref().map(|id| id.username.clone()),
                        session_id: None,
                    })
                    .await;
                let error_ev = json!({
                    "type": "error",
                    "error": {
                        "message": err_msg,
                        "type": "server_error",
                        "code": status.as_u16().to_string()
                    }
                });
                let _ = socket.send(Message::Text(error_ev.to_string())).await;
                continue;
            }
        };

        let resp_status = response.status();
        let resp_account_email = response
            .headers()
            .get("X-Account-Email")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let resp_mapped_model = response
            .headers()
            .get("X-Mapped-Model")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let resp_upstream_model = response
            .headers()
            .get("X-Upstream-Model")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        if !resp_status.is_success() {
            if let Some(ref identity) = user_identity {
                let _ = crate::modules::user_token_db::record_token_usage_and_ip(
                    &identity.token_id,
                    &client_ip,
                    resp_mapped_model.as_deref().unwrap_or(&turn_model),
                    0,
                    0,
                    resp_status.as_u16(),
                    ws_user_agent.clone(),
                );
            }
            state
                .monitor
                .log_request(crate::proxy::monitor::ProxyRequestLog {
                    id: uuid::Uuid::new_v4().to_string(),
                    timestamp: chrono::Utc::now().timestamp(),
                    method: "WS".to_string(),
                    url: "/v1/responses".to_string(),
                    status: resp_status.as_u16(),
                    duration: turn_start.elapsed().as_millis() as u64,
                    model: Some(turn_model.clone()),
                    mapped_model: resp_mapped_model.clone(),
                    upstream_model: resp_upstream_model.clone(),
                    account_email: resp_account_email.clone(),
                    client_ip: Some(client_ip.clone()),
                    error: Some(format!("HTTP {}", resp_status.as_u16())),
                    request_body: None,
                    upstream_request_body: None,
                    response_body: None,
                    request_headers: None,
                    upstream_request_headers: None,
                    response_headers: None,
                    input_tokens: None,
                    output_tokens: None,
                    cached_tokens: None,
                    reasoning_tokens: None,
                    protocol: Some("openai".to_string()),
                    username: user_identity.as_ref().map(|id| id.username.clone()),
                    session_id: None,
                })
                .await;
            let error_ev = json!({
                "type": "error",
                "error": {
                    "message": format!("Upstream returned status {}", resp_status),
                    "type": "server_error"
                }
            });
            let _ = socket.send(Message::Text(error_ev.to_string())).await;
            continue;
        }

        let body = response.into_body();
        let mut stream = body.into_data_stream();

        let mut turn_input_tokens: i32 = 0;
        let mut turn_output_tokens: i32 = 0;
        let mut turn_cached_tokens: i32 = 0;
        let mut translation_state = TranslationState {
            response_id: format!("resp-{}", &Uuid::new_v4().to_string()[..24]),
            item_id: format!("item-{}", &Uuid::new_v4().to_string()[..16]),
            message_output_index: None,
            next_output_index: 0,
            tool_output_indices: std::collections::HashMap::new(),
            message_item_added: false,
            content_part_added: false,
            accumulated_text: String::new(),
            tool_calls: std::collections::HashMap::new(),
            tool_calls_added: std::collections::HashSet::new(),
            custom_tool_names,
        };

        let created_ev = json!({
            "type": "response.created",
            "response": {
                "id": &translation_state.response_id,
                "object": "response",
                "status": "in_progress",
                "output": []
            }
        });
        let mut outgoing_ws_events = Vec::new();
        send_ws_event(&mut socket, &mut outgoing_ws_events, &created_ev).await;

        let mut buffer = bytes::BytesMut::new();
        while let Some(chunk_res) = stream.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("Stream chunk error: {:?}", e);
                    break;
                }
            };
            buffer.extend_from_slice(&chunk);
            while let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
                let line_raw = buffer.split_to(pos + 1);
                if let Ok(line_str) = std::str::from_utf8(&line_raw) {
                    let line = line_str.trim();
                    if line.is_empty() || !line.starts_with("data: ") {
                        continue;
                    }
                    let json_part = line.trim_start_matches("data: ").trim();
                    if json_part == "[DONE]" {
                        break;
                    }
                    if let Ok(chunk_json) = serde_json::from_str::<Value>(json_part) {
                        if let Some(usage) = chunk_json.get("usage") {
                            if let Some(v) = usage.get("prompt_tokens").and_then(Value::as_i64) {
                                turn_input_tokens = v.clamp(0, i32::MAX as i64) as i32;
                            }
                            if let Some(v) = usage.get("completion_tokens").and_then(Value::as_i64)
                            {
                                turn_output_tokens = v.clamp(0, i32::MAX as i64) as i32;
                            }
                            if let Some(v) = usage
                                .pointer("/prompt_tokens_details/cached_tokens")
                                .and_then(Value::as_i64)
                            {
                                turn_cached_tokens = v.clamp(0, i32::MAX as i64) as i32;
                            }
                        }
                        translate_openai_chunk_to_ws(
                            &chunk_json,
                            &mut translation_state,
                            &mut socket,
                            &mut outgoing_ws_events,
                        )
                        .await;
                    }
                }
            }
        }

        if !buffer.is_empty() {
            if let Ok(line_str) = std::str::from_utf8(&buffer) {
                let line = line_str.trim();
                if line.starts_with("data: ") {
                    let json_part = line.trim_start_matches("data: ").trim();
                    if json_part != "[DONE]" {
                        if let Ok(chunk_json) = serde_json::from_str::<Value>(json_part) {
                            if let Some(usage) = chunk_json.get("usage") {
                                if let Some(v) = usage.get("prompt_tokens").and_then(Value::as_i64)
                                {
                                    turn_input_tokens = v.clamp(0, i32::MAX as i64) as i32;
                                }
                                if let Some(v) =
                                    usage.get("completion_tokens").and_then(Value::as_i64)
                                {
                                    turn_output_tokens = v.clamp(0, i32::MAX as i64) as i32;
                                }
                                if let Some(v) = usage
                                    .pointer("/prompt_tokens_details/cached_tokens")
                                    .and_then(Value::as_i64)
                                {
                                    turn_cached_tokens = v.clamp(0, i32::MAX as i64) as i32;
                                }
                            }
                            translate_openai_chunk_to_ws(
                                &chunk_json,
                                &mut translation_state,
                                &mut socket,
                                &mut outgoing_ws_events,
                            )
                            .await;
                        }
                    }
                }
            }
        }

        // 记录本轮 WebSocket 用量至 UserToken 统计与 ProxyMonitor / TokenStats
        let accounted_model = resp_mapped_model.as_deref().unwrap_or(&turn_model);
        if let Some(ref identity) = user_identity {
            if let Err(e) = crate::modules::user_token_db::record_token_usage_and_ip(
                &identity.token_id,
                &client_ip,
                accounted_model,
                turn_input_tokens,
                turn_output_tokens,
                resp_status.as_u16(),
                ws_user_agent.clone(),
            ) {
                tracing::warn!("Failed to record WebSocket UserToken usage: {}", e);
            }
        }
        let has_token_usage = turn_input_tokens > 0 || turn_output_tokens > 0;
        let ws_log = crate::proxy::monitor::ProxyRequestLog {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp: chrono::Utc::now().timestamp(),
            method: "WS".to_string(),
            url: "/v1/responses".to_string(),
            status: resp_status.as_u16(),
            duration: turn_start.elapsed().as_millis() as u64,
            model: Some(turn_model.clone()),
            mapped_model: resp_mapped_model.clone(),
            upstream_model: resp_upstream_model,
            account_email: resp_account_email,
            client_ip: Some(client_ip.clone()),
            error: None,
            request_body: None,
            upstream_request_body: None,
            response_body: None,
            request_headers: None,
            upstream_request_headers: None,
            response_headers: None,
            input_tokens: has_token_usage.then_some(turn_input_tokens as u32),
            output_tokens: has_token_usage.then_some(turn_output_tokens as u32),
            cached_tokens: (turn_cached_tokens > 0).then_some(turn_cached_tokens as u32),
            reasoning_tokens: None,
            protocol: Some("openai".to_string()),
            username: live_user_identity.as_ref().map(|id| id.username.clone()),
            session_id: Some(translation_state.response_id.clone()),
        };
        let monitor = state.monitor.clone();
        tokio::spawn(async move {
            monitor.log_request(ws_log).await;
        });

        let completed_output = finalize_ws_events(
            &mut translation_state,
            &mut socket,
            &mut session_state,
            &mut outgoing_ws_events,
        )
        .await;
        if debug_logger::is_enabled(&debug_cfg) {
            let payload_log = json!({
                "kind": "codex_websocket_converted_response",
                "protocol": "codex_websocket",
                "trace_id": ws_trace_id,
                "events": debug_value_without_inline_data(&Value::Array(outgoing_ws_events)),
                "completed_output": debug_value_without_inline_data(&completed_output),
            });
            debug_logger::write_exchange_payload(
                &debug_cfg,
                Some(&ws_trace_id),
                "codex_websocket_converted_response",
                &payload_log,
            )
            .await;
        }

        session_state.last_response_output =
            into_history_without_inline_media(completed_output).unwrap_or_else(|| json!([]));
        session_state.last_response_id = translation_state.response_id.clone();
        session_state.last_response_pending_tool_call_ids = translation_state
            .tool_calls
            .values()
            .map(|(_, call_id, _, _)| call_id.clone())
            .collect();
    }
}

fn should_handle_prewarm_locally(payload: &Value, state: &WebsocketSessionState) -> bool {
    if state.last_request.is_some() {
        return false;
    }
    let event_type = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
    if event_type != "response.create" {
        return false;
    }
    if let Some(generate) = payload.get("generate").and_then(|v| v.as_bool()) {
        if !generate {
            return true;
        }
    }
    false
}

fn handle_prewarm_locally(payload: &Value, state: &mut WebsocketSessionState) -> (Value, Value) {
    let response_id = format!("resp_prewarm_{}", Uuid::new_v4());
    let created_at = chrono::Utc::now().timestamp();
    let model = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    let created_ev = json!({
        "type": "response.created",
        "sequence_number": 0,
        "response": {
            "id": &response_id,
            "object": "response",
            "created_at": created_at,
            "status": "in_progress",
            "background": false,
            "error": null,
            "output": [],
            "model": model,
        }
    });

    let completed_ev = json!({
        "type": "response.completed",
        "sequence_number": 1,
        "response": {
            "id": &response_id,
            "object": "response",
            "created_at": created_at,
            "status": "completed",
            "background": false,
            "error": null,
            "output": [],
            "usage": {
                "input_tokens": 0,
                "input_tokens_details": {
                    "cached_tokens": 0
                },
                "output_tokens": 0,
                "output_tokens_details": {
                    "reasoning_tokens": 0
                },
                "total_tokens": 0
            },
            "model": model,
        }
    });

    let mut normalized = history_without_inline_media(payload);
    if let Some(obj) = normalized.as_object_mut() {
        obj.remove("type");
        obj.remove("generate");
    }
    state.last_request = Some(normalized);
    state.last_response_output = json!([]);
    state.last_response_id = response_id;
    state.last_response_pending_tool_call_ids = Vec::new();

    (created_ev, completed_ev)
}

fn normalize_responses_websocket_request(
    mut payload: Value,
    state: &mut WebsocketSessionState,
) -> Result<Value, String> {
    let event_type = payload
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    match event_type.as_str() {
        "response.create" => {
            if state.last_request.is_none() {
                if let Some(obj) = payload.as_object_mut() {
                    obj.remove("type");
                    obj.insert("stream".to_string(), Value::Bool(true));
                    if !obj.contains_key("input") {
                        obj.insert("input".to_string(), json!([]));
                    }
                }
                let model_name = payload.get("model").and_then(|v| v.as_str()).unwrap_or("");
                if model_name.is_empty() {
                    return Err("missing model in response.create request".to_string());
                }
                validate_responses_input_image_limits(payload.get("input"))?;
                state.last_request = Some(history_without_inline_media(&payload));
                Ok(payload)
            } else {
                normalize_response_subsequent_request(payload, state)
            }
        }
        "response.append" => normalize_response_subsequent_request(payload, state),
        _ => Err(format!(
            "unsupported websocket request type: {}",
            event_type
        )),
    }
}

fn normalize_response_subsequent_request(
    mut payload: Value,
    state: &mut WebsocketSessionState,
) -> Result<Value, String> {
    if state.last_request.is_none() {
        return Err("websocket request received before response.create".to_string());
    }
    validate_responses_input_image_limits(payload.get("input"))?;

    // [FIX] 拦截 compaction 和完整历史替换事件
    if should_replace_websocket_transcript(&payload) {
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("type");
            obj.remove("previous_response_id");
            obj.insert("stream".to_string(), Value::Bool(true));
        }
        state.last_request = Some(history_without_inline_media(&payload));
        return Ok(payload);
    }

    // [FIX] 始终走完整的 merge 逻辑，废弃 transcript replacement 分支
    // 旧逻辑在检测到 function_call/assistant 时直接替换整个历史，导致多轮对话历史丢失
    // 正确做法：last_request.input + last_response_output + new payload.input 全部合并
    let mut last_request = state.last_request.take().expect("checked above");
    let mut merged_input = last_request
        .as_object_mut()
        .and_then(|obj| obj.remove("input"))
        .and_then(|value| match value {
            Value::Array(items) => Some(items),
            _ => None,
        })
        .unwrap_or_default();

    // 上一轮请求的 input 已按所有权移入 merged_input。
    // 2. 上一轮 response 的 output items（assistant 回复、工具调用等）
    if let Value::Array(items) = std::mem::take(&mut state.last_response_output) {
        merged_input.extend(items);
    }

    // 3. 本轮新的 input items（用户消息、工具调用结果等）
    let current_input = payload
        .as_object_mut()
        .and_then(|obj| obj.remove("input"))
        .and_then(|value| match value {
            Value::Array(items) => Some(items),
            _ => None,
        })
        .unwrap_or_default();
    for item in current_input {
        let t = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if t == "compaction" || t == "compaction_summary" {
            continue;
        }
        if t == "function_call_output" || t == "custom_tool_call_output" {
            if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                state
                    .last_response_pending_tool_call_ids
                    .retain(|x| x != call_id);
            }
        }
        merged_input.push(item);
    }

    repair_tool_calls(&mut merged_input, &state.tool_call_cache);

    let deduped = dedupe_function_calls_by_call_id(dedupe_input_items_by_id(merged_input));

    if let Some(obj) = payload.as_object_mut() {
        obj.remove("type");
        obj.remove("previous_response_id");
        obj.insert("input".to_string(), Value::Array(deduped));
        if !obj.contains_key("model") {
            if let Some(model) = last_request.get_mut("model").map(Value::take) {
                obj.insert("model".to_string(), model);
            }
        }
        if !obj.contains_key("instructions") {
            if let Some(instructions) = last_request.get_mut("instructions").map(Value::take) {
                obj.insert("instructions".to_string(), instructions);
            }
        }
        if !obj.contains_key("tools") {
            if let Some(tools) = last_request.get_mut("tools").map(Value::take) {
                obj.insert("tools".to_string(), tools);
            }
        }
        if !obj.contains_key("tool_choice") {
            if let Some(tool_choice) = last_request.get_mut("tool_choice").map(Value::take) {
                obj.insert("tool_choice".to_string(), tool_choice);
            }
        }
        obj.insert("stream".to_string(), Value::Bool(true));
    }
    state.last_request = Some(history_without_inline_media(&payload));
    Ok(payload)
}

fn should_replace_websocket_transcript(payload: &Value) -> bool {
    let previous_response_id = payload
        .get("previous_response_id")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !previous_response_id.is_empty() {
        return false;
    }
    if let Some(input_array) = payload.get("input").and_then(|v| v.as_array()) {
        for item in input_array {
            let item_type = responses_input_item_type(&item).to_string();
            if item_type == "function_call" || item_type == "custom_tool_call" {
                return true;
            }
            if item_type == "message" {
                let role = item.get("role").and_then(|v| v.as_str()).unwrap_or("");
                if role == "assistant" {
                    return true;
                }
            }
        }
    }
    false
}

fn dedupe_input_items_by_id(items: Vec<Value>) -> Vec<Value> {
    use std::collections::{HashMap, HashSet};
    let mut referenced_call_ids = HashSet::new();
    for item in &items {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if item_type == "function_call_output" || item_type == "custom_tool_call_output" {
            if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                if !call_id.is_empty() {
                    referenced_call_ids.insert(call_id.to_string());
                }
            }
        }
    }

    let mut keep_map: HashMap<String, (usize, bool)> = HashMap::new();
    for (idx, item) in items.iter().enumerate() {
        let item_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if item_id.is_empty() {
            continue;
        }
        let call_id = item.get("call_id").and_then(|v| v.as_str()).unwrap_or("");
        let is_referenced = !call_id.is_empty() && referenced_call_ids.contains(call_id);
        if let Some(&(_existing_idx, existing_referenced)) = keep_map.get(item_id) {
            if is_referenced || !existing_referenced {
                keep_map.insert(item_id.to_string(), (idx, is_referenced));
            }
        } else {
            keep_map.insert(item_id.to_string(), (idx, is_referenced));
        }
    }

    let mut keep_indices = HashSet::new();
    for (_, (idx, _)) in keep_map {
        keep_indices.insert(idx);
    }

    let mut filtered = Vec::new();
    for (idx, item) in items.into_iter().enumerate() {
        let item_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if !item_id.is_empty() {
            if !keep_indices.contains(&idx) {
                continue;
            }
        }
        filtered.push(item);
    }
    filtered
}

fn dedupe_function_calls_by_call_id(items: Vec<Value>) -> Vec<Value> {
    use std::collections::HashSet;
    let mut seen_call_ids = HashSet::new();
    let mut filtered = Vec::new();
    for item in items {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if item_type == "function_call" || item_type == "custom_tool_call" {
            if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                if !call_id.is_empty() {
                    if seen_call_ids.contains(call_id) {
                        continue;
                    }
                    seen_call_ids.insert(call_id.to_string());
                }
            }
        }
        filtered.push(item);
    }
    filtered
}

fn repair_tool_calls(
    input_items: &mut Vec<Value>,
    tool_call_cache: &std::collections::HashMap<String, Value>,
) {
    let mut call_present = std::collections::HashSet::new();
    for item in input_items.iter() {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if item_type == "function_call" || item_type == "custom_tool_call" {
            if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                call_present.insert(call_id.to_string());
            }
        }
    }

    let mut new_items = Vec::new();
    let mut inserted = std::collections::HashSet::new();
    for item in input_items.drain(..) {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if item_type == "function_call_output" || item_type == "custom_tool_call_output" {
            if let Some(call_id) = item.get("call_id").and_then(|v| v.as_str()) {
                if !call_id.is_empty()
                    && !call_present.contains(call_id)
                    && !inserted.contains(call_id)
                {
                    if let Some(cached_call) = tool_call_cache.get(call_id) {
                        new_items.push(cached_call.clone());
                        inserted.insert(call_id.to_string());
                    }
                }
            }
        }
        new_items.push(item);
    }
    *input_items = new_items;
}

fn convert_codex_to_openai_request(mut body: Value) -> Value {
    merge_additional_tools_from_input(&mut body);
    let instructions = body
        .get("instructions")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let interaction_ledger = codex_ledger_from_body(&body);
    let input_items = body
        .as_object_mut()
        .and_then(|obj| obj.remove("input"))
        .map(|value| match value {
            Value::Array(items) => items,
            Value::String(text) => vec![json!({
                "type": "message",
                "role": "user",
                "content": text
            })],
            other => vec![json!({
                "type": "message",
                "role": "user",
                "content": other
            })],
        })
        .unwrap_or_default();

    let mut messages = Vec::new();
    if !instructions.is_empty() {
        messages.push(json!({ "role": "system", "content": instructions }));
    }

    let mut call_id_to_name = std::collections::HashMap::new();
    let mut skipped_incomplete_custom_call_ids = std::collections::HashSet::new();

    {
        for item in &input_items {
            let item_type = responses_input_item_type(item);
            if item_type == "custom_tool_call"
                && item.get("status").and_then(|v| v.as_str()) == Some("incomplete")
            {
                if let Some(call_id) = item
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("id").and_then(|v| v.as_str()))
                {
                    skipped_incomplete_custom_call_ids.insert(call_id.to_string());
                }
                continue;
            }
            match item_type {
                "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call" => {
                    let call_id = item
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.get("id").and_then(|v| v.as_str()))
                        .unwrap_or("unknown");
                    let name = if item_type == "local_shell_call" {
                        "local_shell_call".to_string()
                    } else if item_type == "web_search_call" {
                        "web_search_call".to_string()
                    } else {
                        responses_qualified_tool_name(item).unwrap_or_else(|| "unknown".to_string())
                    };
                    call_id_to_name.insert(call_id.to_string(), name);
                }
                _ => {}
            }
        }
    }

    {
        for mut item in input_items {
            let item_type = responses_input_item_type(&item).to_string();
            if item_type == "custom_tool_call"
                && item.get("status").and_then(|v| v.as_str()) == Some("incomplete")
            {
                continue;
            }
            match item_type.as_str() {
                "message" => {
                    let role = item
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("user")
                        .to_string();
                    let (text_parts, image_parts) = responses_message_parts(&mut item);
                    let joined_text = text_parts.join("\n");
                    if is_codex_transcript_only_assistant_message(&item, &joined_text) {
                        continue;
                    }

                    if role == "assistant"
                        && joined_text.trim().is_empty()
                        && image_parts.is_empty()
                    {
                        continue;
                    }

                    if image_parts.is_empty() {
                        let content = strip_codex_step_markers(&joined_text);
                        messages.push(json!({ "role": role, "content": content }));
                    } else {
                        let mut content_blocks = Vec::new();
                        let clean_text = strip_codex_step_markers(&joined_text);
                        if !clean_text.is_empty() {
                            content_blocks.push(json!({ "type": "text", "text": clean_text }));
                        }
                        content_blocks.extend(image_parts);
                        messages.push(json!({ "role": role, "content": content_blocks }));
                    }
                }
                "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call" => {
                    let mut name = responses_qualified_tool_name(&item)
                        .unwrap_or_else(|| "unknown".to_string());
                    let mut args_str = item
                        .get("arguments")
                        .and_then(|v| v.as_str())
                        .unwrap_or("{}")
                        .to_string();
                    let call_id = item
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .or_else(|| item.get("id").and_then(|v| v.as_str()))
                        .unwrap_or("unknown");

                    if item_type == "custom_tool_call" {
                        if let Some(input) = item.get("input").and_then(|v| v.as_str()) {
                            args_str = serde_json::to_string(&json!({ "input": input }))
                                .unwrap_or_else(|_| "{}".to_string());
                        }
                    } else if item_type == "local_shell_call" || name == "local_shell_call" {
                        name = "shell".to_string();
                        if let Some(action) = item.get("action") {
                            if let Some(exec) = action.get("exec") {
                                let mut args_obj = serde_json::Map::new();
                                if let Some(cmd) = exec.get("command") {
                                    let cmd_val = if cmd.is_string() {
                                        json!([cmd])
                                    } else {
                                        cmd.clone()
                                    };
                                    args_obj.insert("command".to_string(), cmd_val);
                                }
                                if let Some(wd) =
                                    exec.get("working_directory").or(exec.get("workdir"))
                                {
                                    args_obj.insert("workdir".to_string(), wd.clone());
                                }
                                args_str = serde_json::to_string(&args_obj)
                                    .unwrap_or_else(|_| "{}".to_string());
                            }
                        }
                    } else if item_type == "web_search_call" || name == "web_search_call" {
                        name = "google_search".to_string();
                        if let Some(action) = item.get("action") {
                            let mut args_obj = serde_json::Map::new();
                            if let Some(q) = action.get("query") {
                                args_obj.insert("query".to_string(), q.clone());
                            }
                            args_str = serde_json::to_string(&args_obj)
                                .unwrap_or_else(|_| "{}".to_string());
                        }
                    }

                    messages.push(json!({
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "id": call_id,
                            "type": "function",
                            "function": { "name": name, "arguments": args_str }
                        }]
                    }));
                }
                "function_call_output" | "custom_tool_call_output" => {
                    let call_id = item
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    if item_type == "custom_tool_call_output"
                        && skipped_incomplete_custom_call_ids.contains(&call_id)
                    {
                        tracing::warn!(
                            "Skipping output for incomplete custom tool call {}",
                            call_id
                        );
                        continue;
                    }
                    let (mut output_str, output_media) = responses_tool_output_parts(&mut item);

                    let name = match call_id_to_name.get(&call_id).cloned().or_else(|| {
                        get_cached_tool_call(&call_id)
                            .and_then(|v| responses_qualified_tool_name(&v))
                    }) {
                        Some(name) => name,
                        None if item_type == "custom_tool_call_output" => {
                            tracing::warn!(
                                "Skipping orphan custom_tool_call_output for unknown call_id {}",
                                call_id
                            );
                            continue;
                        }
                        None => "shell".to_string(),
                    };

                    output_str = strip_codex_step_markers(&output_str);
                    let output_content =
                        build_responses_tool_output_content(output_str, output_media);

                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call_id,
                        "name": name,
                        "content": output_content
                    }));
                }
                _ => {}
            }
        }
    }

    let dropped = drop_leading_orphan_tool_history(&mut messages);
    if dropped > 0 {
        tracing::warn!(
            dropped_messages = dropped,
            "[Responses Compat] Dropped leading orphan websocket tool history"
        );
    }
    if rewrite_terminal_assistant_prefill(&mut messages) {
        tracing::debug!(
            "[Responses Compat] Rewrote websocket terminal assistant text prefill as user input"
        );
    }

    if let Some(obj) = body.as_object_mut() {
        obj.insert("messages".to_string(), Value::Array(messages));
        if let Some(ledger) = interaction_ledger {
            obj.insert("_interaction_ledger".to_string(), json!(ledger));
        }
        obj.remove("input");
        obj.remove("instructions");
    }
    body
}

struct TranslationState {
    response_id: String,
    item_id: String,
    message_output_index: Option<u32>,
    next_output_index: u32,
    tool_output_indices: std::collections::HashMap<u32, u32>,
    message_item_added: bool,
    content_part_added: bool,
    accumulated_text: String,
    tool_calls: std::collections::HashMap<u32, (String, String, String, String)>,
    tool_calls_added: std::collections::HashSet<u32>,
    custom_tool_names: std::collections::HashSet<String>,
}

async fn send_ws_event(socket: &mut WebSocket, ws_events: &mut Vec<Value>, event: &Value) {
    ws_events.push(event.clone());
    let _ = socket.send(Message::Text(event.to_string())).await;
}

fn collect_openai_chunk_ws_events(chunk: &Value, state: &mut TranslationState) -> Vec<Value> {
    let mut events = Vec::new();
    if let Some(choices) = chunk.get("choices").and_then(|c| c.as_array()) {
        for choice in choices {
            if let Some(delta) = choice.get("delta") {
                if let Some(reasoning) = delta.get("reasoning_content").and_then(|v| v.as_str()) {
                    if !reasoning.is_empty() {
                        let message_output_index = match state.message_output_index {
                            Some(idx) => idx,
                            None => {
                                let idx = state.next_output_index;
                                state.next_output_index += 1;
                                state.message_output_index = Some(idx);
                                idx
                            }
                        };
                        events.push(json!({
                            "type": "response.reasoning_summary_text.delta",
                            "sequence_number": 0,
                            "item_id": &state.item_id,
                            "output_index": message_output_index,
                            "summary_index": 0,
                            "delta": reasoning
                        }));

                        if !state.message_item_added {
                            events.push(json!({
                                "type": "response.output_item.added",
                                "output_index": message_output_index,
                                "item": {
                                    "id": &state.item_id,
                                    "type": "message",
                                    "role": "assistant",
                                    "phase": "commentary",
                                    "status": "in_progress",
                                    "content": []
                                }
                            }));
                            events.push(json!({
                                "type": "response.content_part.added",
                                "item_id": &state.item_id,
                                "output_index": message_output_index,
                                "content_index": 0,
                                "part": {
                                    "type": "output_text",
                                    "text": ""
                                }
                            }));
                            state.message_item_added = true;
                            state.content_part_added = true;
                        }

                        events.push(json!({
                            "type": "response.output_text.delta",
                            "item_id": &state.item_id,
                            "output_index": message_output_index,
                            "content_index": 0,
                            "delta": reasoning
                        }));
                        state.accumulated_text.push_str(reasoning);
                    }
                }

                if let Some(content) = delta.get("content").and_then(|v| v.as_str()) {
                    if !content.is_empty() {
                        let message_output_index = match state.message_output_index {
                            Some(idx) => idx,
                            None => {
                                let idx = state.next_output_index;
                                state.next_output_index += 1;
                                state.message_output_index = Some(idx);
                                idx
                            }
                        };
                        if !state.message_item_added {
                            events.push(json!({
                                "type": "response.output_item.added",
                                "output_index": message_output_index,
                                "item": {
                                    "id": &state.item_id,
                                    "type": "message",
                                    "role": "assistant",
                                    "phase": "commentary",
                                    "status": "in_progress",
                                    "content": []
                                }
                            }));
                            events.push(json!({
                                "type": "response.content_part.added",
                                "item_id": &state.item_id,
                                "output_index": message_output_index,
                                "content_index": 0,
                                "part": {
                                    "type": "output_text",
                                    "text": ""
                                }
                            }));
                            state.message_item_added = true;
                            state.content_part_added = true;
                        }

                        events.push(json!({
                            "type": "response.output_text.delta",
                            "item_id": &state.item_id,
                            "output_index": message_output_index,
                            "content_index": 0,
                            "delta": content
                        }));
                        state.accumulated_text.push_str(content);
                    }
                }

                if let Some(tool_calls) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                    for tc in tool_calls {
                        let tc_idx = tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                        let tc_id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let tc_name = tc
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        let tc_args = tc
                            .get("function")
                            .and_then(|f| f.get("arguments"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");

                        if !tc_id.is_empty() || !tc_name.is_empty() {
                            let tool_item_id =
                                format!("item-{}", &Uuid::new_v4().to_string()[..16]);
                            let call_id = if tc_id.is_empty() {
                                format!("call_{}", &Uuid::new_v4().to_string()[..16])
                            } else {
                                tc_id.to_string()
                            };
                            state.tool_calls.insert(
                                tc_idx,
                                (
                                    tool_item_id,
                                    call_id.clone(),
                                    tc_name.to_string(),
                                    String::new(),
                                ),
                            );
                            if !tc_name.is_empty() {
                                // 临时插入一个包含 name 的 Value，最终会被 finalize_ws_events 里的完整 Value 覆盖
                                insert_cached_tool_call(call_id, json!({ "name": tc_name }));
                            }
                        }

                        if let Some((tool_item_id, call_id, name, args)) =
                            state.tool_calls.get_mut(&tc_idx)
                        {
                            args.push_str(tc_args);
                            let tool_output_index = match state.tool_output_indices.get(&tc_idx) {
                                Some(idx) => *idx,
                                None => {
                                    let idx = state.next_output_index;
                                    state.next_output_index += 1;
                                    state.tool_output_indices.insert(tc_idx, idx);
                                    idx
                                }
                            };
                            let (actual_name, namespace) = split_namespace_tool_name(name);
                            let is_custom_tool = crate::proxy::mappers::openai::is_custom_tool_name(
                                name,
                                &actual_name,
                                &state.custom_tool_names,
                            );

                            if !state.tool_calls_added.contains(&tc_idx) {
                                let mut item_obj = serde_json::json!({
                                    "id": tool_item_id,
                                    "type": if is_custom_tool { "custom_tool_call" } else { "function_call" },
                                    "status": "in_progress",
                                    "name": actual_name,
                                    "call_id": call_id,
                                });
                                if is_custom_tool {
                                    item_obj["input"] = json!("");
                                } else {
                                    item_obj["arguments"] = json!("");
                                }
                                if let Some(ns) = namespace {
                                    item_obj["namespace"] = json!(ns);
                                }
                                events.push(json!({
                                    "type": "response.output_item.added",
                                    "output_index": tool_output_index,
                                    "item": item_obj
                                }));
                                state.tool_calls_added.insert(tc_idx);
                            }

                            if !is_custom_tool && !tc_args.is_empty() {
                                events.push(json!({
                                    "type": "response.function_call_arguments.delta",
                                    "item_id": tool_item_id,
                                    "output_index": tool_output_index,
                                    "delta": tc_args
                                }));
                            }
                        }
                    }
                }
            }
        }
    }
    events
}

async fn translate_openai_chunk_to_ws(
    chunk: &Value,
    state: &mut TranslationState,
    socket: &mut WebSocket,
    ws_events: &mut Vec<Value>,
) {
    let events = collect_openai_chunk_ws_events(chunk, state);
    for event in &events {
        send_ws_event(socket, ws_events, event).await;
    }
}

fn collect_ws_finalize_events(
    state: &mut TranslationState,
    session_state: &mut WebsocketSessionState,
) -> (Vec<Value>, Value) {
    let mut events = Vec::new();
    let mut output_items = Vec::new();
    let mut tool_keys: Vec<u32> = state.tool_calls.keys().cloned().collect();
    tool_keys.sort();

    for tc_idx in tool_keys {
        if let Some((tool_item_id, call_id, name, args)) = state.tool_calls.get(&tc_idx) {
            let tool_output_index = match state.tool_output_indices.get(&tc_idx) {
                Some(idx) => *idx,
                None => {
                    let idx = state.next_output_index;
                    state.next_output_index += 1;
                    state.tool_output_indices.insert(tc_idx, idx);
                    idx
                }
            };
            let (actual_name, namespace) = split_namespace_tool_name(name);
            let is_custom_tool = crate::proxy::mappers::openai::is_custom_tool_name(
                name,
                &actual_name,
                &state.custom_tool_names,
            );
            let final_payload = if is_custom_tool {
                crate::proxy::mappers::openai::extract_custom_tool_input(args)
            } else {
                args.clone()
            };

            if is_custom_tool {
                if !final_payload.is_empty() {
                    events.push(json!({
                        "type": "response.custom_tool_call_input.delta",
                        "item_id": tool_item_id,
                        "output_index": tool_output_index,
                        "call_id": call_id,
                        "delta": &final_payload
                    }));
                }
                events.push(json!({
                    "type": "response.custom_tool_call_input.done",
                    "item_id": tool_item_id,
                    "output_index": tool_output_index,
                    "call_id": call_id,
                    "input": &final_payload
                }));
            } else {
                events.push(json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": tool_item_id,
                    "output_index": tool_output_index,
                    "arguments": &final_payload
                }));
            }

            let mut item_obj = serde_json::json!({
                "id": tool_item_id,
                "type": if is_custom_tool { "custom_tool_call" } else { "function_call" },
                "status": "completed",
                "name": actual_name,
                "call_id": call_id,
            });
            if is_custom_tool {
                item_obj["input"] = json!(&final_payload);
            } else {
                item_obj["arguments"] = json!(&final_payload);
            }
            if let Some(ns) = namespace {
                item_obj["namespace"] = json!(ns);
            }

            events.push(json!({
                "type": "response.output_item.done",
                "output_index": tool_output_index,
                "item": item_obj
            }));

            let tc_val = item_obj.clone();

            session_state.insert_tool_call(call_id.clone(), tc_val.clone());
            insert_cached_tool_call(call_id.clone(), tc_val.clone());
            output_items.push(tc_val);
        }
    }

    if state.message_item_added {
        let message_output_index = state.message_output_index.unwrap_or(0);
        events.push(json!({
            "type": "response.output_text.done",
            "item_id": &state.item_id,
            "output_index": message_output_index,
            "content_index": 0,
            "text": &state.accumulated_text
        }));
        events.push(json!({
            "type": "response.content_part.done",
            "item_id": &state.item_id,
            "output_index": message_output_index,
            "content_index": 0,
            "part": {
                "type": "output_text",
                "text": &state.accumulated_text
            }
        }));
        events.push(json!({
            "type": "response.output_item.done",
            "output_index": message_output_index,
            "item": {
                "id": &state.item_id,
                "type": "message",
                "role": "assistant",
                "phase": "final_answer",
                "status": "completed",
                "content": [{
                    "type": "output_text",
                    "text": &state.accumulated_text
                }]
            }
        }));

        output_items.push(json!({
            "id": &state.item_id,
            "type": "message",
            "role": "assistant",
            "phase": "final_answer",
            "status": "completed",
            "content": [{
                "type": "output_text",
                "text": &state.accumulated_text
            }]
        }));
    }

    events.push(json!({
        "type": "response.completed",
        "response": {
            "id": &state.response_id,
            "object": "response",
            "status": "completed",
            "output": output_items
        }
    }));

    (events, json!(output_items))
}

async fn finalize_ws_events(
    state: &mut TranslationState,
    socket: &mut WebSocket,
    session_state: &mut WebsocketSessionState,
    ws_events: &mut Vec<Value>,
) -> Value {
    let (events, output_items) = collect_ws_finalize_events(state, session_state);
    for event in &events {
        send_ws_event(socket, ws_events, event).await;
    }
    output_items
}

#[cfg(test)]
mod ws_session_cache_tests {
    use super::*;

    #[test]
    fn websocket_session_tool_call_cache_enforces_fifo_cap() {
        let mut session_state = WebsocketSessionState {
            last_request: None,
            last_response_output: json!([]),
            last_response_id: String::new(),
            last_response_pending_tool_call_ids: Vec::new(),
            tool_call_cache: std::collections::HashMap::new(),
            tool_call_cache_order: std::collections::VecDeque::new(),
        };

        for i in 0..1000 {
            session_state.insert_tool_call(format!("call_{i}"), json!({ "idx": i }));
        }

        assert_eq!(
            session_state.tool_call_cache.len(),
            WEBSOCKET_SESSION_TOOL_CACHE_MAX
        );
        assert!(!session_state.tool_call_cache.contains_key("call_0"));
        assert!(!session_state.tool_call_cache.contains_key("call_487"));
        assert!(session_state.tool_call_cache.contains_key("call_488"));
        assert!(session_state.tool_call_cache.contains_key("call_999"));
    }

    #[test]
    fn codex_namespace_keeps_tools_parameter_out_of_declaration_root() {
        use crate::proxy::mappers::openai::{transform_openai_request, OpenAIRequest};

        // #3157: Gemini rejects a namespace's tools array on a function declaration,
        // but a user-defined parameter named "tools" is part of the function contract.
        let converted = convert_codex_to_openai_request(json!({
            "model": "gemini-2.5-flash",
            "input": [
                { "type": "additional_tools", "tools": [{
                    "type": "namespace", "name": "catalog",
                    "tools": [{
                        "type": "function", "name": "list",
                        "parameters": {
                            "type": "object",
                            "properties": { "tools": { "type": "string" } },
                            "required": ["tools"]
                        }
                    }]
                }] },
                { "type": "message", "role": "user", "content": "List tools" }
            ],
            "tools": [{ "type": "function", "name": "ping" }]
        }));
        let request: OpenAIRequest = serde_json::from_value(converted).unwrap();
        let (payload, _, _, _) =
            transform_openai_request(&request, "test-project", "gemini-2.5-flash", None);
        let declarations: Vec<&Value> = payload["request"]["tools"]
            .as_array()
            .expect("Gemini tool groups")
            .iter()
            .filter_map(|group| group.get("functionDeclarations")?.as_array())
            .flatten()
            .collect();
        assert_eq!(declarations.len(), 2);
        assert!(declarations.iter().all(|decl| decl.get("tools").is_none()));
        assert!(declarations.iter().any(|decl| decl["name"] == "ping"));
        let list = declarations
            .iter()
            .find(|decl| decl["name"] == "catalog__list")
            .expect("qualified namespace child");
        assert_eq!(list["parameters"]["properties"]["tools"]["type"], "STRING");
        assert_eq!(list["parameters"]["required"], json!(["tools"]));
    }

    #[test]
    fn convert_codex_request_merges_additional_tools_and_qualifies_namespace_history() {
        let codex_req = json!({
            "model": "gpt-5.4",
            "instructions": "You are helpful.",
            "tools": [
                {
                    "type": "function",
                    "name": "read_file",
                    "parameters": { "type": "object", "properties": {} }
                },
                {
                    "type": "namespace",
                    "name": "functions",
                    "tools": [
                        { "type": "custom", "name": "exec", "description": "Run cmd" }
                    ]
                }
            ],
            "input": [
                {
                    "type": "additional_tools",
                    "tools": [
                        { "type": "custom", "name": "apply_patch", "description": "Patch" },
                        {
                            "type": "namespace",
                            "name": "functions",
                            "tools": [
                                { "type": "function", "name": "functions_list", "parameters": { "type": "object", "properties": {} } }
                            ]
                        }
                    ]
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "hi" }]
                },
                {
                    "type": "custom_tool_call",
                    "name": "exec",
                    "namespace": "functions",
                    "call_id": "call_ns_1",
                    "input": "pwd"
                },
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_ns_1",
                    "output": "/tmp"
                },
                {
                    "type": "function_call",
                    "name": "js",
                    "namespace": "mcp__node_repl",
                    "call_id": "call_mcp_1",
                    "arguments": "{\"code\":\"1+1\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_mcp_1",
                    "output": "2"
                }
            ]
        });

        let converted = convert_codex_to_openai_request(codex_req);
        let tools = converted["tools"].as_array().expect("tools array");
        let tool_names: Vec<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        assert!(tool_names.contains(&"read_file"));
        assert!(tool_names.contains(&"apply_patch"));

        let functions_ns = tools
            .iter()
            .find(|t| {
                t.get("type").and_then(Value::as_str) == Some("namespace")
                    && t.get("name").and_then(Value::as_str) == Some("functions")
            })
            .expect("functions namespace");
        let ns_tool_names: Vec<&str> = functions_ns["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        assert!(ns_tool_names.contains(&"exec"));
        assert!(ns_tool_names.contains(&"functions_list"));

        let messages = converted["messages"].as_array().expect("messages");
        assert_eq!(
            messages[2]["tool_calls"][0]["function"]["name"],
            "functions__exec"
        );
        assert_eq!(
            messages[2]["tool_calls"][0]["function"]["arguments"],
            "{\"input\":\"pwd\"}"
        );
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["name"], "functions__exec");

        assert_eq!(
            messages[4]["tool_calls"][0]["function"]["name"],
            "mcp__node_repl__js"
        );
        assert_eq!(messages[5]["role"], "tool");
        assert_eq!(messages[5]["name"], "mcp__node_repl__js");
    }

    #[test]
    fn non_streaming_and_ws_responses_handle_custom_exec_vs_regular_exec() {
        let mut custom_names = std::collections::HashSet::new();
        custom_names.insert("functions__exec".to_string());

        let chat_response: OpenAIResponse = serde_json::from_value(json!({
            "id": "chatcmpl_custom",
            "object": "chat.completion",
            "created": 1,
            "model": "gemini-3.8-flash-high",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [
                        {
                            "id": "call_custom_1",
                            "type": "function",
                            "function": {
                                "name": "functions__exec",
                                "arguments": "{\"input\":\"pwd\"}"
                            }
                        },
                        {
                            "id": "call_fn_1",
                            "type": "function",
                            "function": {
                                "name": "exec",
                                "arguments": "{\"input\":\"pwd\"}"
                            }
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("chat response");

        let resp = convert_chat_response_to_responses_with_custom_tools(
            &chat_response,
            false,
            &custom_names,
        );
        let output = resp["output"].as_array().expect("output array");
        assert_eq!(output[0]["type"], "custom_tool_call");
        assert_eq!(output[0]["name"], "exec");
        assert_eq!(output[0]["namespace"], "functions");
        assert_eq!(output[0]["input"], "pwd");

        assert_eq!(output[1]["type"], "function_call");
        assert_eq!(output[1]["name"], "exec");
        assert_eq!(output[1]["arguments"], "{\"input\":\"pwd\"}");

        let mut ws_session = WebsocketSessionState {
            last_request: None,
            last_response_output: json!([]),
            last_response_id: String::new(),
            last_response_pending_tool_call_ids: Vec::new(),
            tool_call_cache: std::collections::HashMap::new(),
            tool_call_cache_order: std::collections::VecDeque::new(),
        };
        let mut state = TranslationState {
            response_id: "resp_ws_1".to_string(),
            item_id: "item_ws_1".to_string(),
            message_output_index: None,
            next_output_index: 0,
            tool_output_indices: std::collections::HashMap::new(),
            message_item_added: false,
            content_part_added: false,
            accumulated_text: String::new(),
            tool_calls: std::collections::HashMap::new(),
            tool_calls_added: std::collections::HashSet::new(),
            custom_tool_names: custom_names,
        };

        let mut ws_events = Vec::new();
        ws_events.extend(collect_openai_chunk_ws_events(
            &json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": "call_ws_custom",
                                "function": { "name": "functions__exec", "arguments": "{\"inp" }
                            },
                            {
                                "index": 1,
                                "id": "call_ws_fn",
                                "function": { "name": "exec", "arguments": "{\"input\":\"ok\"}" }
                            }
                        ]
                    }
                }]
            }),
            &mut state,
        ));
        ws_events.extend(collect_openai_chunk_ws_events(
            &json!({
                "choices": [{
                    "delta": {
                        "tool_calls": [
                            {
                                "index": 0,
                                "function": { "arguments": "ut\":\"ls -la\"}" }
                            }
                        ]
                    }
                }]
            }),
            &mut state,
        ));
        let (final_events, completed_output) =
            collect_ws_finalize_events(&mut state, &mut ws_session);
        ws_events.extend(final_events);

        let custom_delta = ws_events
            .iter()
            .find(|e| e["type"] == "response.custom_tool_call_input.delta")
            .expect("ws custom delta");
        assert_eq!(custom_delta["delta"], "ls -la");

        let custom_done = ws_events
            .iter()
            .find(|e| e["type"] == "response.custom_tool_call_input.done")
            .expect("ws custom done");
        assert_eq!(custom_done["input"], "ls -la");

        let out_arr = completed_output.as_array().expect("completed output");
        assert_eq!(out_arr[0]["type"], "custom_tool_call");
        assert_eq!(out_arr[0]["name"], "exec");
        assert_eq!(out_arr[0]["namespace"], "functions");
        assert_eq!(out_arr[0]["input"], "ls -la");

        assert_eq!(out_arr[1]["type"], "function_call");
        assert_eq!(out_arr[1]["name"], "exec");
        assert_eq!(out_arr[1]["arguments"], "{\"input\":\"ok\"}");
    }
}
