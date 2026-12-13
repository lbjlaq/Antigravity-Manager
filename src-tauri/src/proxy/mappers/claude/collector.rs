// Stream 收集器 - 将 SSE 流转换为完整的 JSON 响应
// 用于非 Stream 请求的自动转换

use super::models::*;
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};
use std::io;

/// SSE 事件类型
#[derive(Debug, Clone)]
struct SseEvent {
    event_type: String,
    data: Value,
}

/// 解析 SSE 行
fn parse_sse_line(line: &str) -> Option<(String, String)> {
    if let Some(colon_pos) = line.find(':') {
        let key = line[..colon_pos].trim();
        let value = line[colon_pos + 1..].trim_start();
        Some((key.to_string(), value.to_string()))
    } else {
        None
    }
}

/// 将 SSE Stream 收集为完整的 Claude Response
///
/// 此函数接收一个 SSE 字节流，解析所有事件，并重建完整的 ClaudeResponse 对象。
/// 这使得非 Stream 客户端可以透明地享受 Stream 模式的配额优势。
pub async fn collect_stream_to_json<S>(mut stream: S) -> Result<ClaudeResponse, String>
where
    S: futures::Stream<Item = Result<Bytes, io::Error>> + Unpin,
{
    use bytes::BytesMut;

    let mut events = Vec::new();
    let mut current_event_type = String::new();
    let mut current_data = String::new();
    let mut line_buffer = BytesMut::new();

    // 1. 收集所有 SSE 事件（采用字节级行缓冲，杜绝非 ASCII 字符或大数据包跨 chunk 切割损坏）
    while let Some(chunk_result) = stream.next().await {
        let chunk = chunk_result.map_err(|e| {
            crate::proxy::mappers::error_classifier::report_stream_error(
                "claude-collector",
                "collect_stream_to_json",
                &e,
                "protocol=claude",
            )
            .client_message()
        })?;

        line_buffer.extend_from_slice(&chunk);

        while let Some(pos) = line_buffer.iter().position(|&b| b == b'\n') {
            let line_raw = line_buffer.split_to(pos + 1);
            let line_str = String::from_utf8_lossy(&line_raw);
            let line = line_str.trim_end_matches(&['\r', '\n'][..]);

            if line.is_empty() {
                // 空行表示当前 SSE 事件结束
                if !current_data.is_empty() {
                    if let Ok(data) = serde_json::from_str::<Value>(&current_data) {
                        events.push(SseEvent {
                            event_type: current_event_type.clone(),
                            data,
                        });
                    }
                    current_event_type.clear();
                    current_data.clear();
                }
            } else if let Some((key, value)) = parse_sse_line(line) {
                match key.as_str() {
                    "event" => current_event_type = value,
                    "data" => {
                        if !current_data.is_empty() {
                            current_data.push('\n');
                        }
                        current_data.push_str(&value);
                    }
                    _ => {}
                }
            }
        }
    }

    // 处理流结束时缓冲区剩余数据（若末行缺少换行符）
    if !line_buffer.is_empty() {
        let line_str = String::from_utf8_lossy(&line_buffer);
        let line = line_str.trim_end_matches(&['\r', '\n'][..]);
        if let Some((key, value)) = parse_sse_line(line) {
            match key.as_str() {
                "event" => current_event_type = value,
                "data" => {
                    if !current_data.is_empty() {
                        current_data.push('\n');
                    }
                    current_data.push_str(&value);
                }
                _ => {}
            }
        }
        if !current_data.is_empty() {
            if let Ok(data) = serde_json::from_str::<Value>(&current_data) {
                events.push(SseEvent {
                    event_type: current_event_type,
                    data,
                });
            }
        }
    }

    // 2. 重建 ClaudeResponse
    let mut response = ClaudeResponse {
        id: "msg_unknown".to_string(),
        type_: "message".to_string(),
        role: "assistant".to_string(),
        model: String::new(),
        content: Vec::new(),
        stop_reason: "end_turn".to_string(),
        stop_sequence: None,
        stop_details: None,
        usage: Usage {
            input_tokens: 0,
            output_tokens: 0,
            ..Default::default()
        },
    };

    // 用于累积内容块
    let mut current_text = String::new();
    let mut current_thinking = String::new();
    let mut current_signature: Option<String> = None;
    let mut current_tool_use: Option<Value> = None;
    let mut current_tool_input = String::new();

    for event in events {
        match event.event_type.as_str() {
            "message_start" => {
                // 提取基本信息
                if let Some(message) = event.data.get("message") {
                    if let Some(id) = message.get("id").and_then(|v| v.as_str()) {
                        response.id = id.to_string();
                    }
                    if let Some(model) = message.get("model").and_then(|v| v.as_str()) {
                        response.model = model.to_string();
                    }
                    if let Some(usage) = message.get("usage") {
                        if let Ok(u) = serde_json::from_value::<Usage>(usage.clone()) {
                            response.usage = u;
                        }
                    }
                }
            }

            "content_block_start" => {
                if let Some(content_block) = event.data.get("content_block") {
                    if let Some(block_type) = content_block.get("type").and_then(|v| v.as_str()) {
                        match block_type {
                            "text" => current_text.clear(),
                            "thinking" => {
                                current_thinking.clear();
                                // Extract signature from content_block
                                current_signature = content_block
                                    .get("signature")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                            }
                            "tool_use" => {
                                current_tool_use = Some(content_block.clone());
                                current_tool_input.clear();
                            }
                            _ => {}
                        }
                    }
                }
            }

            "content_block_delta" => {
                if let Some(delta) = event.data.get("delta") {
                    if let Some(delta_type) = delta.get("type").and_then(|v| v.as_str()) {
                        match delta_type {
                            "text_delta" => {
                                if let Some(text) = delta.get("text").and_then(|v| v.as_str()) {
                                    current_text.push_str(text);
                                }
                            }
                            "thinking_delta" => {
                                if let Some(thinking) =
                                    delta.get("thinking").and_then(|v| v.as_str())
                                {
                                    current_thinking.push_str(thinking);
                                }
                                // In case signature comes in thinking_delta
                                if let Some(sig) = delta.get("signature").and_then(|v| v.as_str()) {
                                    current_signature = Some(sig.to_string());
                                }
                            }
                            "signature_delta" => {
                                if let Some(sig) = delta.get("signature").and_then(|v| v.as_str()) {
                                    current_signature = Some(sig.to_string());
                                }
                            }
                            "input_json_delta" => {
                                if let Some(partial_json) =
                                    delta.get("partial_json").and_then(|v| v.as_str())
                                {
                                    current_tool_input.push_str(partial_json);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            "content_block_stop" => {
                // 完成当前块
                if !current_text.is_empty() {
                    response.content.push(ContentBlock::Text {
                        text: current_text.clone(),
                    });
                    current_text.clear();
                } else if !current_thinking.is_empty() || current_signature.is_some() {
                    response.content.push(ContentBlock::Thinking {
                        thinking: current_thinking.clone(),
                        signature: current_signature.take(),
                        cache_control: None,
                    });
                    current_thinking.clear();
                } else if let Some(tool_use) = current_tool_use.take() {
                    // 构建 tool_use 块
                    let id = tool_use
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    let name = tool_use
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("unknown")
                        .to_string();
                    let input = if !current_tool_input.is_empty() {
                        serde_json::from_str(&current_tool_input).unwrap_or(json!({}))
                    } else {
                        json!({})
                    };

                    response.content.push(ContentBlock::ToolUse {
                        id,
                        name,
                        input,
                        signature: None,
                        cache_control: None,
                    });
                    current_tool_input.clear();
                }
            }

            "message_delta" => {
                if let Some(delta) = event.data.get("delta") {
                    if let Some(stop_reason) = delta.get("stop_reason").and_then(|v| v.as_str()) {
                        response.stop_reason = stop_reason.to_string();
                    }
                    if let Some(stop_details) = delta.get("stop_details").filter(|v| !v.is_null()) {
                        response.stop_details = Some(stop_details.clone());
                    }
                }
                if let Some(usage) = event.data.get("usage") {
                    if let Ok(mut u) = serde_json::from_value::<Usage>(usage.clone()) {
                        if u.input_tokens == 0 && response.usage.input_tokens > 0 {
                            u.input_tokens = response.usage.input_tokens;
                        }
                        if u.cache_read_input_tokens.is_none() {
                            u.cache_read_input_tokens = response.usage.cache_read_input_tokens;
                        }
                        if u.cache_creation_input_tokens.is_none() {
                            u.cache_creation_input_tokens =
                                response.usage.cache_creation_input_tokens;
                        }
                        response.usage = u;
                    }
                }
            }

            "message_stop" => {
                // Stream 结束
                break;
            }

            "error" => {
                // 错误事件
                let error_data = event.data.get("error").unwrap_or(&event.data);
                let message = error_data
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown stream error");
                return Err(message.to_string());
            }

            _ => {
                // 忽略未知事件类型
            }
        }
    }

    // [FIX #3359] Guarantee at least one content block if upstream returned empty;
    // for explicit refusal preserve clear safety message instead of masking with "."
    if response.content.is_empty() {
        if response.stop_reason == "refusal" {
            let reason = response
                .stop_details
                .as_ref()
                .and_then(|d| {
                    d.get("blockReason")
                        .or_else(|| d.get("finishReason"))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("SAFETY");
            response.content.push(ContentBlock::Text {
                text: format!(
                    "Content generation was blocked by safety policy (reason: {}).",
                    reason
                ),
            });
        } else {
            response.content.push(ContentBlock::Text {
                text: ".".to_string(),
            });
        }
    }

    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;

    #[tokio::test]
    async fn test_collect_simple_text_response() {
        // 模拟一个简单的文本响应 SSE 流
        let sse_data = vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_123\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-3-5-sonnet\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" World\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ];

        let byte_stream = stream::iter(
            sse_data
                .into_iter()
                .map(|s| Ok::<Bytes, io::Error>(Bytes::from(s))),
        );

        let result = collect_stream_to_json(byte_stream).await;
        assert!(result.is_ok());

        let response = result.unwrap();
        assert_eq!(response.id, "msg_123");
        assert_eq!(response.model, "claude-3-5-sonnet");
        assert_eq!(response.content.len(), 1);

        if let ContentBlock::Text { text } = &response.content[0] {
            assert_eq!(text, "Hello World");
        } else {
            panic!("Expected Text block");
        }
    }

    #[tokio::test]
    async fn test_collect_thinking_response_with_signature() {
        // 模拟一个包含 Thinking Block 和签名的 SSE 流
        let sse_data = vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_think\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-3-7-sonnet\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
            // content_block_start 中包含 signature
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\", \"signature\": \"sig_123456\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"I am \"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"thinking\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":10}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ];

        let byte_stream = stream::iter(
            sse_data
                .into_iter()
                .map(|s| Ok::<Bytes, io::Error>(Bytes::from(s))),
        );

        let result = collect_stream_to_json(byte_stream).await;
        assert!(result.is_ok());

        let response = result.unwrap();

        if let ContentBlock::Thinking {
            thinking,
            signature,
            ..
        } = &response.content[0]
        {
            assert_eq!(thinking, "I am thinking");
            // 验证签名是否被正确提取
            assert_eq!(signature.as_deref(), Some("sig_123456"));
        } else {
            panic!("Expected Thinking block");
        }
    }

    #[tokio::test]
    async fn test_collect_thinking_response_with_signature_delta() {
        // 模拟 Anthropic 官方标准的 signature_delta 独立增量事件流
        let sse_data = vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_think\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-3-7-sonnet\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Detailed thinking...\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_from_signature_delta_123\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":10}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ];

        let byte_stream = stream::iter(
            sse_data
                .into_iter()
                .map(|s| Ok::<Bytes, io::Error>(Bytes::from(s))),
        );

        let result = collect_stream_to_json(byte_stream).await;
        assert!(result.is_ok());

        let response = result.unwrap();
        if let ContentBlock::Thinking {
            thinking,
            signature,
            ..
        } = &response.content[0]
        {
            assert_eq!(thinking, "Detailed thinking...");
            assert_eq!(signature.as_deref(), Some("sig_from_signature_delta_123"));
        } else {
            panic!("Expected Thinking block");
        }
    }

    #[tokio::test]
    async fn test_collect_empty_stream_fallback() {
        // [FIX #3359] 模拟仅包含 message_start 和 message_stop 的空内容流（如单点探测请求）
        let sse_data = vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_empty\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"gemini-3.7-flash\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":0}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ];

        let byte_stream = stream::iter(
            sse_data
                .into_iter()
                .map(|s| Ok::<Bytes, io::Error>(Bytes::from(s))),
        );

        let result = collect_stream_to_json(byte_stream).await;
        assert!(result.is_ok());

        let response = result.unwrap();
        assert_eq!(response.id, "msg_empty");
        assert_eq!(response.content.len(), 1);
        if let ContentBlock::Text { text } = &response.content[0] {
            assert_eq!(text, ".");
        } else {
            panic!("Expected fallback Text block");
        }
    }

    #[tokio::test]
    async fn test_collect_multibyte_chunk_split_with_cyrillic() {
        // [FIX #3593] 模拟俄语等多字节 UTF-8 字符在 TCP chunk 边界被硬生生切成两半的极端场景
        let cyrillic_word = "Привет, мир! 🚀"; // 俄语 + emoji
        let sse_data = vec![
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_cyrillic\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-3-7-sonnet\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":20}}}\n\n".to_string(),
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_string(),
            format!("event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{}\"}}}}\n\n", cyrillic_word),
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_string(),
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":20}}\n\n".to_string(),
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string(),
        ];
        let full_sse = sse_data.join("");
        let bytes = full_sse.into_bytes();
        // 刻意在中间每一个可能切开多字节 UTF-8 的奇怪位置（如每 17 个字节）切一块
        let chunk_size = 17;
        let mut chunks = Vec::new();
        for chunk in bytes.chunks(chunk_size) {
            chunks.push(Ok::<Bytes, io::Error>(Bytes::copy_from_slice(chunk)));
        }

        let byte_stream = stream::iter(chunks);
        let result = collect_stream_to_json(byte_stream).await;
        assert!(
            result.is_ok(),
            "Collector must successfully assemble chopped chunks: {:?}",
            result.err()
        );

        let response = result.unwrap();
        assert_eq!(response.id, "msg_cyrillic");
        assert_eq!(response.content.len(), 1);
        if let ContentBlock::Text { text } = &response.content[0] {
            assert_eq!(text, cyrillic_word);
        } else {
            panic!("Expected text block");
        }
    }
}
