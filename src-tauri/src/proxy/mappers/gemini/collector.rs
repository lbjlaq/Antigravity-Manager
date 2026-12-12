// Gemini Stream Collector
// Used for auto-converting streaming responses to JSON for non-streaming requests

use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};
use tracing::debug;

use crate::proxy::SignatureCache; // Assuming this is available at crate root or re-exported

/// Collects a Gemini SSE stream into a complete Gemini Response Value
/// ALSO performs signature caching side-effect
pub async fn collect_stream_to_json<S, E>(stream: S, session_id: &str) -> Result<Value, String>
where
    S: futures::Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    collect_stream_to_json_with_anchor_and_count(stream, session_id, None, 1).await
}

pub async fn collect_stream_to_json_with_anchor<S, E>(
    stream: S,
    session_id: &str,
    anchor: Option<&str>,
) -> Result<Value, String>
where
    S: futures::Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    collect_stream_to_json_with_anchor_and_count(stream, session_id, anchor, 1).await
}

pub async fn collect_stream_to_json_with_anchor_and_count<S, E>(
    mut stream: S,
    session_id: &str,
    anchor: Option<&str>,
    message_count: usize,
) -> Result<Value, String>
where
    S: futures::Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    #[derive(Default)]
    struct CollectorState {
        content_parts: Vec<Value>,
        usage_metadata: Option<Value>,
        prompt_feedback: Option<Value>,
        finish_reason: Option<String>,
        finish_message: Option<String>,
        safety_ratings: Option<Value>,
        grounding_metadata: Option<Value>,
        citation_metadata: Option<Value>,
        model_version: Option<String>,
        response_id: Option<String>,
        saw_candidate: bool,
        saw_non_thought_content: bool,
        saw_thought: bool,
        saw_safety_rejection: bool,
        stream_error: Option<Value>,
    }

    impl CollectorState {
        fn ingest_line(&mut self, line: &str, session_id: &str, message_count: usize) {
            if !line.starts_with("data: ") {
                return;
            }
            let json_part = line.trim_start_matches("data: ").trim();
            if json_part.is_empty() || json_part == "[DONE]" {
                return;
            }

            let Ok(mut json) = serde_json::from_str::<Value>(json_part) else {
                return;
            };

            // Unwrap v1internal response wrapper similar to handler
            let actual_data = if let Some(inner) = json.get_mut("response").map(|v| v.take()) {
                inner
            } else {
                json
            };

            // Check for error payload (e.g. 504 Deadline Exceeded, 503 Overloaded, 429)
            if let Some(err) = actual_data.get("error") {
                let err_val = if actual_data.as_object().is_some_and(|m| m.len() == 1) {
                    actual_data
                } else {
                    json!({ "error": err })
                };
                self.stream_error = Some(err_val);
                return;
            }

            if crate::proxy::pipeline::GeminiSafetyRejection::extract_from_gemini_payload(
                &actual_data,
            )
            .is_some()
            {
                self.saw_safety_rejection = true;
            }

            if let Some(pf) = actual_data
                .get("promptFeedback")
                .or_else(|| actual_data.get("prompt_feedback"))
            {
                if !pf.is_null() {
                    self.prompt_feedback = Some(pf.clone());
                }
            }

            if let Some(mv) = actual_data.get("modelVersion").and_then(|v| v.as_str()) {
                self.model_version = Some(mv.to_string());
            }
            if let Some(rid) = actual_data.get("responseId").and_then(|v| v.as_str()) {
                self.response_id = Some(rid.to_string());
            }

            // 1. Capture Usage
            if let Some(usage) = actual_data.get("usageMetadata") {
                self.usage_metadata = Some(usage.clone());
            }

            // 2. Capture Content, Signature & Candidate Diagnostics
            if let Some(candidates) = actual_data.get("candidates").and_then(|c| c.as_array()) {
                if let Some(candidate) = candidates.first() {
                    self.saw_candidate = true;
                    if let Some(fr) = candidate
                        .get("finishReason")
                        .or_else(|| candidate.get("finish_reason"))
                        .and_then(|v| v.as_str())
                    {
                        self.finish_reason = Some(fr.to_string());
                    }
                    if let Some(fm) = candidate
                        .get("finishMessage")
                        .or_else(|| candidate.get("finish_message"))
                        .and_then(|v| v.as_str())
                    {
                        self.finish_message = Some(fm.to_string());
                    }
                    if let Some(sr) = candidate
                        .get("safetyRatings")
                        .or_else(|| candidate.get("safety_ratings"))
                    {
                        if !sr.is_null() {
                            self.safety_ratings = Some(sr.clone());
                        }
                    }
                    if let Some(gm) = candidate.get("groundingMetadata") {
                        if !gm.is_null() {
                            self.grounding_metadata = Some(gm.clone());
                        }
                    }
                    if let Some(cm) = candidate.get("citationMetadata") {
                        if !cm.is_null() {
                            self.citation_metadata = Some(cm.clone());
                        }
                    }

                    if let Some(parts) = candidate
                        .get("content")
                        .and_then(|c| c.get("parts"))
                        .and_then(|p| p.as_array())
                    {
                        for part in parts {
                            // Signature Caching
                            if let Some(sig) = part.get("thoughtSignature").and_then(|s| s.as_str())
                            {
                                SignatureCache::global().cache_session_signature(
                                    session_id,
                                    sig.to_string(),
                                    message_count.max(1),
                                );
                                debug!(
                                    "[Gemini-AutoConverter] Cached signature (len: {}) for session: {} at count {}",
                                    sig.len(),
                                    session_id,
                                    message_count.max(1)
                                );
                            }

                            let is_part_thought = part
                                .get("thought")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            if is_part_thought {
                                self.saw_thought = true;
                            } else if part.get("text").is_some()
                                || part.get("functionCall").is_some()
                                || part.get("inlineData").is_some()
                                || part.get("inline_data").is_some()
                            {
                                self.saw_non_thought_content = true;
                            }

                            // Collect part
                            if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                                if let Some(last) = self.content_parts.last_mut() {
                                    let is_last_thought = last
                                        .get("thought")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false);

                                    if !is_part_thought
                                        && !is_last_thought
                                        && last.get("text").is_some()
                                    {
                                        // Merge regular text in-place (O(N) instead of O(N^2) format!)
                                        if let Some(Value::String(existing_text)) =
                                            last.as_object_mut().and_then(|obj| obj.get_mut("text"))
                                        {
                                            existing_text.push_str(text);
                                            continue;
                                        }
                                    } else if is_part_thought
                                        && is_last_thought
                                        && last.get("text").is_some()
                                    {
                                        // Merge thinking text in-place [FIX #3697, #4054]
                                        if let Some(obj) = last.as_object_mut() {
                                            if let Some(Value::String(existing_text)) =
                                                obj.get_mut("text")
                                            {
                                                existing_text.push_str(text);
                                                if let Some(sig) = part.get("thoughtSignature") {
                                                    obj.insert(
                                                        "thoughtSignature".to_string(),
                                                        sig.clone(),
                                                    );
                                                }
                                                continue;
                                            }
                                        }
                                    }
                                }
                                self.content_parts.push(part.clone());
                            } else {
                                // Other parts (images, thoughts without text, function calls), just push
                                self.content_parts.push(part.clone());
                            }
                        }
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
                "gemini-collector",
                "collect_stream_to_json_with_anchor",
                &e,
                format!("session={}", session_id),
            )
            .client_message()
        })?;

        line_buffer.extend_from_slice(&chunk);

        while let Some(pos) = line_buffer.iter().position(|&b| b == b'\n') {
            let line_raw = line_buffer.split_to(pos + 1);
            let line_str = String::from_utf8_lossy(&line_raw);
            state.ingest_line(line_str.trim(), session_id, message_count);
            if state.stream_error.is_some() {
                break;
            }
        }

        if state.stream_error.is_some() {
            break;
        }
    }

    // Flush leftover buffer if any (including final JSON frame without trailing newline)
    if state.stream_error.is_none() && !line_buffer.is_empty() {
        let line_str = String::from_utf8_lossy(&line_buffer);
        state.ingest_line(line_str.trim(), session_id, message_count);
    }

    // If stream contained an error event/payload, return it directly without polluting state
    if let Some(err_val) = state.stream_error {
        return Ok(err_val);
    }

    // Stream finished without actionable content, finish reason, or explicit safety rejection -> premature interruption
    if !state.saw_non_thought_content
        && state.finish_reason.is_none()
        && !state.saw_safety_rejection
    {
        let reason = if state.saw_thought {
            "upstream stream ended after thinking without content"
        } else {
            "stream terminated prematurely without content or finish reason"
        };
        return Err(
            crate::proxy::mappers::error_classifier::report_stream_error(
                "gemini-collector",
                "collect_stream_to_json_with_anchor",
                &reason,
                format!("session={}", session_id),
            )
            .client_message(),
        );
    }

    if !state.content_parts.is_empty() {
        let anchor_str = anchor.unwrap_or("root");
        crate::proxy::thinking_store::capture_gemini_parts_with_anchor(
            session_id,
            &state.content_parts,
            anchor_str,
        );
    }

    // Construct final response preserving promptFeedback / safetyRatings / finishMessage / usageMetadata
    let mut collected_map = serde_json::Map::new();
    if state.saw_candidate || !state.content_parts.is_empty() || state.finish_reason.is_some() {
        let mut candidate_obj = serde_json::Map::new();
        if !state.content_parts.is_empty() || !state.saw_safety_rejection {
            candidate_obj.insert(
                "content".to_string(),
                json!({
                    "parts": state.content_parts,
                    "role": "model"
                }),
            );
        }
        candidate_obj.insert(
            "finishReason".to_string(),
            json!(state.finish_reason.unwrap_or_else(|| "STOP".to_string())),
        );
        if let Some(fm) = state.finish_message {
            candidate_obj.insert("finishMessage".to_string(), json!(fm));
        }
        if let Some(sr) = state.safety_ratings {
            candidate_obj.insert("safetyRatings".to_string(), sr);
        }
        if let Some(gm) = state.grounding_metadata {
            candidate_obj.insert("groundingMetadata".to_string(), gm);
        }
        if let Some(cm) = state.citation_metadata {
            candidate_obj.insert("citationMetadata".to_string(), cm);
        }
        candidate_obj.insert("index".to_string(), json!(0));
        collected_map.insert(
            "candidates".to_string(),
            Value::Array(vec![Value::Object(candidate_obj)]),
        );
    }
    if let Some(pf) = state.prompt_feedback {
        collected_map.insert("promptFeedback".to_string(), pf);
    }
    if let Some(usage) = state.usage_metadata {
        collected_map.insert("usageMetadata".to_string(), usage);
    }
    if let Some(mv) = state.model_version {
        collected_map.insert("modelVersion".to_string(), json!(mv));
    }
    if let Some(rid) = state.response_id {
        collected_map.insert("responseId".to_string(), json!(rid));
    }

    Ok(Value::Object(collected_map))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use std::io;

    #[tokio::test]
    async fn test_collect_simple_text_response() {
        let sse_data = vec![
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello\"}],\"role\":\"model\"},\"index\":0}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" world!\"}],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"totalTokenCount\":10}}\n\n",
            "data: [DONE]\n\n",
        ];

        let byte_stream = stream::iter(
            sse_data
                .into_iter()
                .map(|s| Ok::<Bytes, io::Error>(Bytes::from(s))),
        );

        let result = collect_stream_to_json(byte_stream, "test_session").await;
        assert!(result.is_ok());

        let resp = result.unwrap();
        let parts = resp["candidates"][0]["content"]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["text"], "Hello world!");
        assert_eq!(resp["candidates"][0]["finishReason"], "STOP");
        assert_eq!(resp["usageMetadata"]["totalTokenCount"], 10);
    }

    #[tokio::test]
    async fn test_collect_thought_and_text_in_place_merge_preserves_signature() {
        let sse_data = vec![
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"thought\":true,\"text\":\"Step 1. \"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"thought\":true,\"text\":\"Step 2.\",\"thoughtSignature\":\"sig_12345678901234567890123456789012\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Final \"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"answer!\"}],\"role\":\"model\"},\"finishReason\":\"STOP\"}]}\n\n",
            "data: [DONE]\n\n",
        ];

        let byte_stream = stream::iter(
            sse_data
                .into_iter()
                .map(|s| Ok::<Bytes, io::Error>(Bytes::from(s))),
        );

        let resp = collect_stream_to_json(byte_stream, "test_session_4054_merge")
            .await
            .expect("should merge thought and text in place");
        let parts = resp["candidates"][0]["content"]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["thought"], true);
        assert_eq!(parts[0]["text"], "Step 1. Step 2.");
        assert_eq!(
            parts[0]["thoughtSignature"],
            "sig_12345678901234567890123456789012"
        );
        assert_eq!(parts[1]["text"], "Final answer!");
    }

    #[tokio::test]
    async fn test_collect_error_payload_propagation_504() {
        let sse_data = vec![
            "data: {\"error\":{\"code\":504,\"message\":\"stream idle timeout\",\"status\":\"DEADLINE_EXCEEDED\"}}\n\n",
            "data: [DONE]\n\n",
        ];

        let byte_stream = stream::iter(
            sse_data
                .into_iter()
                .map(|s| Ok::<Bytes, io::Error>(Bytes::from(s))),
        );

        let result = collect_stream_to_json(byte_stream, "test_session_504").await;
        assert!(result.is_ok());

        let resp = result.unwrap();
        assert!(resp.get("error").is_some());
        assert_eq!(resp["error"]["code"], 504);
        assert_eq!(resp["error"]["status"], "DEADLINE_EXCEEDED");
    }

    #[tokio::test]
    async fn test_collect_error_payload_with_v1internal_wrapper() {
        let sse_data = vec![
            "data: {\"response\":{\"error\":{\"code\":503,\"message\":\"model overloaded\",\"status\":\"UNAVAILABLE\"}}}\n\n",
            "data: [DONE]\n\n",
        ];

        let byte_stream = stream::iter(
            sse_data
                .into_iter()
                .map(|s| Ok::<Bytes, io::Error>(Bytes::from(s))),
        );

        let result = collect_stream_to_json(byte_stream, "test_session_503").await;
        assert!(result.is_ok());

        let resp = result.unwrap();
        assert!(resp.get("error").is_some());
        assert_eq!(resp["error"]["code"], 503);
        assert_eq!(resp["error"]["status"], "UNAVAILABLE");
    }

    #[tokio::test]
    async fn test_collect_premature_empty_stream_fails() {
        let sse_data = vec!["data: [DONE]\n\n"];

        let byte_stream = stream::iter(
            sse_data
                .into_iter()
                .map(|s| Ok::<Bytes, io::Error>(Bytes::from(s))),
        );

        let result = collect_stream_to_json(byte_stream, "test_session_empty").await;
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .contains("stream terminated prematurely"));
    }

    #[tokio::test]
    async fn test_collect_multibyte_chunk_split() {
        let cyrillic_word = "Привет, мир! 🚀";
        let chunk_data = format!(
            "data: {{\"candidates\":[{{\"content\":{{\"parts\":[{{\"text\":\"{}\"}}],\"role\":\"model\"}},\"finishReason\":\"STOP\",\"index\":0}}]}}\n\ndata: [DONE]\n\n",
            cyrillic_word
        );

        let bytes = chunk_data.into_bytes();
        let chunk_size = 13;
        let mut chunks = Vec::new();
        for chunk in bytes.chunks(chunk_size) {
            chunks.push(Ok::<Bytes, io::Error>(Bytes::copy_from_slice(chunk)));
        }

        let byte_stream = stream::iter(chunks);
        let result = collect_stream_to_json(byte_stream, "test_session_multibyte").await;
        assert!(result.is_ok());

        let resp = result.unwrap();
        let parts = resp["candidates"][0]["content"]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts[0]["text"], cyrillic_word);
    }

    #[tokio::test]
    async fn test_collect_thinking_chunks_merged() {
        let chunk1 = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Thinking part 1. \",\"thought\":true}],\"role\":\"model\"},\"index\":0}]}\n\n";
        let chunk2 = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Thinking part 2.\",\"thought\":true,\"thoughtSignature\":\"sig_valid_1234567890\"}],\"role\":\"model\"},\"index\":0}]}\n\n";
        let chunk3 = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Final answer.\"}],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}]}\n\n";

        let chunks = vec![
            Ok::<Bytes, io::Error>(Bytes::from(chunk1)),
            Ok::<Bytes, io::Error>(Bytes::from(chunk2)),
            Ok::<Bytes, io::Error>(Bytes::from(chunk3)),
        ];

        let byte_stream = stream::iter(chunks);
        let result = collect_stream_to_json(byte_stream, "test_session_thinking_merge").await;
        assert!(result.is_ok());

        let resp = result.unwrap();
        let parts = resp["candidates"][0]["content"]["parts"]
            .as_array()
            .unwrap();

        assert_eq!(
            parts.len(),
            2,
            "Expected 2 parts: 1 merged thinking part and 1 answer part, got: {:?}",
            parts
        );
        assert_eq!(parts[0]["text"], "Thinking part 1. Thinking part 2.");
        assert_eq!(parts[0]["thought"], true);
        assert_eq!(parts[0]["thoughtSignature"], "sig_valid_1234567890");
        assert_eq!(parts[1]["text"], "Final answer.");
    }
}
