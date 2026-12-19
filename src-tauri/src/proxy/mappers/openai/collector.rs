// OpenAI Stream Collector
// Used for auto-converting streaming responses to JSON for non-streaming requests

use super::models::*;
use bytes::Bytes;
use futures::StreamExt;
use serde_json::Value;
use std::collections::HashMap;

/// Collects an OpenAI SSE stream into a complete OpenAIResponse
pub async fn collect_stream_to_json<S, E>(mut stream: S) -> Result<OpenAIResponse, String>
where
    S: futures::Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    let mut response = OpenAIResponse {
        id: "chatcmpl-unknown".to_string(),
        object: "chat.completion".to_string(),
        created: chrono::Utc::now().timestamp() as u64,
        model: "unknown".to_string(),
        choices: Vec::new(),
        usage: None,
    };

    #[derive(Default)]
    struct CollectorState {
        role: Option<String>,
        content_parts: Vec<String>,
        refusal_parts: Vec<String>,
        reasoning_parts: Vec<String>,
        finish_reason: Option<String>,
        safety_rejection: Option<Value>,
        tool_calls_map: HashMap<u32, (String, String, String, Vec<String>)>,
        stream_error: Option<String>,
    }

    impl CollectorState {
        fn ingest_line(&mut self, line: &str, response: &mut OpenAIResponse) {
            let Some(data) = line.strip_prefix("data:") else {
                return;
            };
            let data_str = data.trim();
            if data_str.is_empty() || data_str == "[DONE]" {
                return;
            }

            let Ok(json) = serde_json::from_str::<Value>(data_str) else {
                return;
            };

            if let Some(err) = json.get("error").filter(|v| !v.is_null()) {
                let msg = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| err.to_string());
                self.stream_error = Some(msg);
                return;
            }

            // Update meta fields
            if let Some(id) = json.get("id").and_then(|v| v.as_str()) {
                response.id = id.to_string();
            }
            if let Some(model) = json.get("model").and_then(|v| v.as_str()) {
                response.model = model.to_string();
            }
            if let Some(created) = json.get("created").and_then(|v| v.as_u64()) {
                response.created = created;
            }

            // Collect Usage
            if let Some(usage) = json.get("usage") {
                if let Ok(u) = serde_json::from_value::<OpenAIUsage>(usage.clone()) {
                    response.usage = Some(u);
                }
            }

            if let Some(sr) = json.get("safety_rejection").filter(|v| !v.is_null()) {
                self.safety_rejection = Some(sr.clone());
            }

            // Collect Choices Delta
            if let Some(choices) = json.get("choices").and_then(|v| v.as_array()) {
                if let Some(choice) = choices.first() {
                    if let Some(sr) = choice.get("safety_rejection").filter(|v| !v.is_null()) {
                        self.safety_rejection = Some(sr.clone());
                    }
                    if let Some(delta) = choice.get("delta") {
                        // Role
                        if let Some(r) = delta.get("role").and_then(|v| v.as_str()) {
                            self.role = Some(r.to_string());
                        }

                        // Content
                        if let Some(c) = delta.get("content").and_then(|v| v.as_str()) {
                            self.content_parts.push(c.to_string());
                        }

                        // Refusal
                        if let Some(refusal) = delta.get("refusal").and_then(|v| v.as_str()) {
                            self.refusal_parts.push(refusal.to_string());
                        }

                        // Reasoning Content
                        if let Some(rc) = delta.get("reasoning_content").and_then(|v| v.as_str()) {
                            self.reasoning_parts.push(rc.to_string());
                        }

                        // Tool Calls aggregation by index
                        if let Some(tcs) = delta.get("tool_calls").and_then(|v| v.as_array()) {
                            for tc in tcs {
                                let raw_index =
                                    tc.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                                let new_id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("");

                                let index = if !new_id.is_empty() {
                                    if let Some(existing) = self.tool_calls_map.get(&raw_index) {
                                        if !existing.0.is_empty() && existing.0 != new_id {
                                            let mut next_idx = raw_index + 1;
                                            while self.tool_calls_map.contains_key(&next_idx) {
                                                next_idx += 1;
                                            }
                                            next_idx
                                        } else {
                                            raw_index
                                        }
                                    } else {
                                        raw_index
                                    }
                                } else {
                                    raw_index
                                };

                                let entry = self.tool_calls_map.entry(index).or_insert_with(|| {
                                    (
                                        String::new(),
                                        String::from("function"),
                                        String::new(),
                                        Vec::new(),
                                    )
                                });

                                if let Some(id) = tc.get("id").and_then(|v| v.as_str()) {
                                    if !id.is_empty() {
                                        entry.0 = id.to_string();
                                    }
                                }

                                if let Some(tc_type) = tc.get("type").and_then(|v| v.as_str()) {
                                    if !tc_type.is_empty() {
                                        entry.1 = tc_type.to_string();
                                    }
                                }

                                if let Some(func) = tc.get("function") {
                                    if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                                        if !name.is_empty() {
                                            entry.2 = name.to_string();
                                        }
                                    }
                                    if let Some(args) =
                                        func.get("arguments").and_then(|v| v.as_str())
                                    {
                                        entry.3.push(args.to_string());
                                    }
                                }
                            }
                        }
                    }

                    if let Some(fr) = choice.get("finish_reason").and_then(|v| v.as_str()) {
                        self.finish_reason = Some(fr.to_string());
                    }
                }
            }
        }
    }

    let mut state = CollectorState::default();
    let mut line_buffer = bytes::BytesMut::new();

    while let Some(chunk_result) = stream.next().await {
        let chunk = chunk_result.map_err(|e| {
            crate::proxy::mappers::error_classifier::report_stream_error(
                "openai-collector",
                "collect_stream_to_json",
                &e,
                format!("model={}", response.model),
            )
            .client_message()
        })?;

        line_buffer.extend_from_slice(&chunk);

        while let Some(pos) = line_buffer.iter().position(|&b| b == b'\n') {
            let line_raw = line_buffer.split_to(pos + 1);
            let line_str = String::from_utf8_lossy(&line_raw);
            state.ingest_line(line_str.trim(), &mut response);
        }
    }

    if !line_buffer.is_empty() {
        let line_str = String::from_utf8_lossy(&line_buffer);
        state.ingest_line(line_str.trim(), &mut response);
    }

    if let Some(err_msg) = state.stream_error {
        return Err(err_msg);
    }

    // A heartbeat, role or usage frame alone must not become a successful empty reply (#3257).
    if state.content_parts.iter().all(String::is_empty)
        && state.refusal_parts.iter().all(String::is_empty)
        && state.reasoning_parts.iter().all(String::is_empty)
        && state.tool_calls_map.is_empty()
        && state.safety_rejection.is_none()
        && matches!(state.finish_reason.as_deref(), None | Some("" | "stop"))
    {
        return Err("OpenAI stream ended without a chat result".to_string());
    }

    // Construct final message
    let full_content = state.content_parts.join("");
    let full_refusal = if state.refusal_parts.is_empty() {
        None
    } else {
        Some(state.refusal_parts.join(""))
    };
    let full_reasoning = if state.reasoning_parts.is_empty() {
        None
    } else {
        Some(state.reasoning_parts.join(""))
    };

    // Build aggregated tool_calls
    let final_tool_calls: Option<Vec<ToolCall>> = if state.tool_calls_map.is_empty() {
        None
    } else {
        let mut calls: Vec<(u32, ToolCall)> = state
            .tool_calls_map
            .into_iter()
            .map(|(index, (id, tc_type, name, args_parts))| {
                (
                    index,
                    ToolCall {
                        id,
                        r#type: tc_type,
                        function: Some(ToolFunction {
                            name,
                            arguments: args_parts.join(""),
                        }),
                        signature: None,
                        status: None,
                        call_id: None,
                        operation: None,
                    },
                )
            })
            .collect();
        calls.sort_by_key(|(index, _)| *index);
        Some(calls.into_iter().map(|(_, tc)| tc).collect())
    };

    let final_finish_reason = if state.finish_reason.as_deref() == Some("content_filter")
        || state.safety_rejection.is_some()
    {
        Some("content_filter".to_string())
    } else if final_tool_calls.is_some() {
        Some("tool_calls".to_string())
    } else {
        state.finish_reason.or(Some("stop".to_string()))
    };

    let message = OpenAIMessage {
        role: state.role.unwrap_or("assistant".to_string()),
        content: if full_content.is_empty()
            && (final_tool_calls.is_some() || full_refusal.is_some())
        {
            None
        } else {
            Some(OpenAIContent::String(full_content))
        },
        reasoning_content: full_reasoning,
        signature: None,
        tool_calls: final_tool_calls,
        tool_call_id: None,
        name: None,
        refusal: full_refusal,
    };

    response.choices.push(Choice {
        index: 0,
        message,
        finish_reason: final_finish_reason,
        safety_rejection: state.safety_rejection,
    });

    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_streams_without_a_chat_result() {
        for body in [
            "",
            ": ping\n\ndata: [DONE]\n\n",
            "data: broken\n\ndata: [DONE]\n\n",
            r#"data: {"choices":[],"usage":{}}"#,
            r#"data: {"choices":[{"delta":{"role":"assistant","content":""}}]}"#,
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        ] {
            let stream =
                futures::stream::iter([Ok::<_, String>(Bytes::from_static(body.as_bytes()))]);
            assert!(collect_stream_to_json(stream).await.is_err(), "{body:?}");
        }
    }

    #[tokio::test]
    async fn preserves_non_text_results_and_upstream_errors() {
        for body in [
            r#"data: {"choices":[{"delta":{"reasoning_content":"thinking"}}]}"#,
            r#"data: {"choices":[{"delta":{"refusal":"declined"}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"c1","function":{"name":"lookup","arguments":"{}"}}]}}]}"#,
            r#"data: {"choices":[{"finish_reason":"length"}]}"#,
            r#"data: {"choices":[{"finish_reason":"content_filter"}]}"#,
        ] {
            let stream =
                futures::stream::iter([Ok::<_, String>(Bytes::from_static(body.as_bytes()))]);
            assert!(collect_stream_to_json(stream).await.is_ok(), "{body:?}");
        }
        let stream = futures::stream::iter([Ok::<_, String>(Bytes::from_static(
            br#"data: {"error":{"message":"upstream failed"}}"#,
        ))]);
        assert_eq!(
            collect_stream_to_json(stream).await.err().as_deref(),
            Some("upstream failed")
        );
    }

    #[tokio::test]
    async fn preserves_compact_data_frames_split_across_chunks() {
        let stream = futures::stream::iter([
            Ok::<_, String>(Bytes::from_static(b"da")),
            Ok(Bytes::from_static(
                br#"ta:{"choices":[{"delta":{"content":"hello"}}]}"#,
            )),
        ]);
        let response = collect_stream_to_json(stream).await.unwrap();
        assert!(matches!(
            &response.choices[0].message.content,
            Some(OpenAIContent::String(text)) if text == "hello"
        ));
    }
}
