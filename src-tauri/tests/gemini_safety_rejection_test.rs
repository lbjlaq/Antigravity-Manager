//! Gemini 内容安全 / 策略拒绝分类与全协议透传端到端回归测试矩阵
//!
//! 覆盖三协议（Anthropic Claude / OpenAI Chat & Responses / Gemini 原生）× 双路径（Streaming & Non-streaming），
//! 完整校验 12 类核心与回归场景：
//! 1. promptFeedback.blockReason=SAFETY（无 candidates）
//! 2. finishReason=SAFETY（有 candidates 无正文 / 先思考后安全拒绝）
//! 3. finishReason=PROHIBITED_CONTENT
//! 4. finishReason=BLOCKLIST
//! 5. finishReason=RECITATION（及 SPII / IMAGE_SAFETY / IMAGE_PROHIBITED_CONTENT）
//! 6. finishReason=MAX_TOKENS（不回归）
//! 7. 正常 STOP
//! 8. Thinking-only 后异常 EOF（仍必须报错）
//! 9. 完全无内容异常 EOF（仍必须报错）
//! 10. 上游 TCP 连接中断（无内容报错 / 已发内容优雅收尾 / 安全拒绝后断流仍洁净收尾）
//! 11. 明确安全拒绝不触发首包误判与自动重试
//! 12. Thought Signature / Function Calling 回归

use antigravity_tools_lib::proxy::mappers::claude::collector::collect_stream_to_json as collect_claude_stream;
use antigravity_tools_lib::proxy::mappers::claude::create_claude_sse_stream_with_anchor;
use antigravity_tools_lib::proxy::mappers::claude::models::{ContentBlock, GeminiResponse};
use antigravity_tools_lib::proxy::mappers::claude::response::transform_response as transform_claude_non_stream;
use antigravity_tools_lib::proxy::mappers::gemini::collector::collect_stream_to_json as collect_gemini_stream;
use antigravity_tools_lib::proxy::mappers::gemini::streaming::GeminiStreamHandler;
use antigravity_tools_lib::proxy::mappers::openai::collector::collect_stream_to_json as collect_openai_stream;
use antigravity_tools_lib::proxy::mappers::openai::models::OpenAIContent;
use antigravity_tools_lib::proxy::mappers::openai::response::transform_openai_response;
use antigravity_tools_lib::proxy::mappers::openai::streaming::{
    create_codex_sse_stream_with_anchor, create_openai_sse_stream_with_anchor,
};
use antigravity_tools_lib::proxy::pipeline::stream_lifecycle::{
    run_stream_lifecycle, StreamLifecycleConfig,
};
use antigravity_tools_lib::proxy::pipeline::stream_peek::{
    has_anthropic_error_event, has_openai_error_event, is_heartbeat, peek_first_data, PeekOutcome,
    StreamDialect,
};
use antigravity_tools_lib::proxy::thinking_store::{compute_causal_anchor, ThinkingStore};
use bytes::Bytes;
use futures::{stream, Stream, StreamExt};
use serde_json::{json, Value};
use std::pin::Pin;

fn sse_frame(payload: Value) -> Result<Bytes, String> {
    Ok(Bytes::from(format!("data: {}\n\n", payload)))
}

fn make_raw_stream(
    items: Vec<Result<Bytes, String>>,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>> {
    Box::pin(stream::iter(items))
}

fn make_gemini_sse_stream(
    items: Vec<Result<Bytes, String>>,
    session_id: &str,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>> {
    let handler = GeminiStreamHandler::new(
        None,
        session_id.to_string(),
        "gemini-3.5-pro".to_string(),
        1,
        "root".to_string(),
        false,
        None,
        String::new(),
        String::new(),
    );
    let config = StreamLifecycleConfig::new("gemini", "test_gemini_sse", "test".to_string());
    run_stream_lifecycle(make_raw_stream(items), handler, config)
}

fn make_openai_chat_sse_stream(
    items: Vec<Result<Bytes, String>>,
    session_id: &str,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>> {
    create_openai_sse_stream_with_anchor(
        make_raw_stream(items),
        "gemini-3.5-pro".to_string(),
        session_id.to_string(),
        1,
        None,
        true,
        None,
        false,
    )
}

fn make_openai_responses_sse_stream(
    items: Vec<Result<Bytes, String>>,
    session_id: &str,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>> {
    create_codex_sse_stream_with_anchor(
        make_raw_stream(items),
        "gemini-3.5-pro".to_string(),
        session_id.to_string(),
        1,
        0,
        format!("resp_{}", uuid::Uuid::new_v4().simple()),
        None,
        false,
        None,
    )
}

fn make_claude_sse_stream(
    items: Vec<Result<Bytes, String>>,
    session_id: &str,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>> {
    create_claude_sse_stream_with_anchor(
        make_raw_stream(items),
        "trace_safety_test".to_string(),
        "test@example.com".to_string(),
        Some(session_id.to_string()),
        false,
        200_000,
        None,
        1,
        None,
        Vec::new(),
        None,
    )
}

async fn drain_sse_stream(
    mut s: Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>,
) -> (Vec<String>, Vec<String>) {
    let mut chunks = Vec::new();
    let mut errors = Vec::new();
    while let Some(item) = s.next().await {
        match item {
            Ok(b) => chunks.push(String::from_utf8_lossy(&b).to_string()),
            Err(e) => errors.push(e),
        }
    }
    (chunks, errors)
}

fn parse_sse_json_events(chunks: &[String]) -> Vec<Value> {
    let joined = chunks.join("");
    let mut out = Vec::new();
    for line in joined.lines() {
        let trimmed = line.trim();
        if let Some(data) = trimmed.strip_prefix("data:") {
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                out.push(v);
            }
        }
    }
    out
}

fn to_io_stream(
    s: Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>> {
    Box::pin(s.map(|r| r.map_err(|e| std::io::Error::new(std::io::ErrorKind::ConnectionReset, e))))
}

fn prompt_block_payload() -> Value {
    json!({
        "response": {
            "promptFeedback": {
                "blockReason": "SAFETY",
                "blockReasonMessage": "Request blocked by Gemini safety filter",
                "safetyRatings": [
                    {
                        "category": "HARM_CATEGORY_DANGEROUS_CONTENT",
                        "probability": "HIGH",
                        "blocked": true
                    }
                ]
            },
            "usageMetadata": {
                "promptTokenCount": 42,
                "candidatesTokenCount": 0,
                "totalTokenCount": 42
            },
            "modelVersion": "gemini-3.5-pro",
            "responseId": "resp_prompt_block_1"
        }
    })
}

fn candidate_safety_payload(reason: &str, with_thinking: bool) -> Vec<Result<Bytes, String>> {
    let mut frames = Vec::new();
    if with_thinking {
        frames.push(sse_frame(json!({
            "response": {
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{ "text": "Evaluating safety policy...", "thought": true }]
                    }
                }],
                "modelVersion": "gemini-3.5-pro",
                "responseId": format!("resp_{reason}")
            }
        })));
    }
    frames.push(sse_frame(json!({
        "response": {
            "candidates": [{
                "finishReason": reason,
                "finishMessage": format!("Blocked due to {reason}"),
                "safetyRatings": [
                    {
                        "category": "HARM_CATEGORY_HARASSMENT",
                        "probability": "HIGH",
                        "blocked": true
                    }
                ]
            }],
            "usageMetadata": {
                "promptTokenCount": 55,
                "candidatesTokenCount": 7,
                "totalTokenCount": 62
            },
            "modelVersion": "gemini-3.5-pro",
            "responseId": format!("resp_{reason}")
        }
    })));
    frames
}

// ============================================================================
// 场景 1: promptFeedback.blockReason=SAFETY（无 candidates）— 三协议 × 流式/非流式
// ============================================================================
#[tokio::test]
async fn scenario_01_prompt_feedback_safety_without_candidates_all_protocols() {
    let payload = prompt_block_payload();

    // 1. Gemini Streaming
    let (g_chunks, g_errs) = drain_sse_stream(make_gemini_sse_stream(
        vec![sse_frame(payload.clone())],
        "s1-g",
    ))
    .await;
    assert!(
        g_errs.is_empty(),
        "Gemini stream must not error: {g_errs:?}"
    );
    let g_events = parse_sse_json_events(&g_chunks);
    assert!(
        g_events.iter().all(|e| e.get("error").is_none()),
        "Gemini stream must not emit 503 error event: {g_events:?}"
    );
    let g_first = g_events[0].get("response").unwrap_or(&g_events[0]);
    assert_eq!(g_first["promptFeedback"]["blockReason"], "SAFETY");
    assert_eq!(
        g_first["promptFeedback"]["blockReasonMessage"],
        "Request blocked by Gemini safety filter"
    );
    assert!(g_first.get("candidates").is_none());
    assert_eq!(g_first["usageMetadata"]["promptTokenCount"], 42);

    // 2. Gemini Non-streaming (Collector)
    let g_collected =
        collect_gemini_stream(make_raw_stream(vec![sse_frame(payload.clone())]), "s1-g-ns")
            .await
            .expect("Gemini collector must succeed for promptFeedback block");
    let g_inner = g_collected.get("response").unwrap_or(&g_collected);
    assert_eq!(g_inner["promptFeedback"]["blockReason"], "SAFETY");
    assert_eq!(
        g_inner["promptFeedback"]["blockReasonMessage"],
        "Request blocked by Gemini safety filter"
    );
    assert!(g_inner["promptFeedback"]["safetyRatings"].is_array());
    assert!(g_inner.get("candidates").is_none());
    assert_eq!(g_inner["usageMetadata"]["promptTokenCount"], 42);

    // 3. Anthropic Claude Streaming
    let (c_chunks, c_errs) = drain_sse_stream(make_claude_sse_stream(
        vec![sse_frame(payload.clone())],
        "s1-c",
    ))
    .await;
    assert!(
        c_errs.is_empty(),
        "Claude stream must not error: {c_errs:?}"
    );
    let c_events = parse_sse_json_events(&c_chunks);
    assert!(c_events.iter().all(|e| e["type"] != "error"));
    let msg_delta = c_events
        .iter()
        .find(|e| e["type"] == "message_delta")
        .expect("Claude stream must emit message_delta");
    assert_eq!(msg_delta["delta"]["stop_reason"], "refusal");
    assert_eq!(msg_delta["delta"]["stop_details"]["blockReason"], "SAFETY");
    assert_eq!(
        msg_delta["delta"]["stop_details"]["blockReasonMessage"],
        "Request blocked by Gemini safety filter"
    );
    assert!(msg_delta["delta"]["stop_details"]["safetyRatings"].is_array());
    assert_eq!(msg_delta["usage"]["input_tokens"], 42);
    assert!(c_events.iter().any(|e| {
        e["type"] == "content_block_delta"
            && e["delta"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("blockReason: SAFETY"))
    }));

    // 4. Anthropic Claude Non-streaming (Collector + Direct transform_response)
    let c_collected = collect_claude_stream(to_io_stream(make_claude_sse_stream(
        vec![sse_frame(payload.clone())],
        "s1-c-col",
    )))
    .await
    .expect("Claude collector must succeed");
    assert_eq!(c_collected.stop_reason, "refusal");
    assert_eq!(
        c_collected.stop_details.as_ref().unwrap()["blockReason"],
        "SAFETY"
    );
    assert_eq!(c_collected.usage.input_tokens, 42);
    assert!(matches!(
        c_collected.content.first(),
        Some(ContentBlock::Text { text }) if text.contains("blockReason: SAFETY")
    ));

    let gemini_model: GeminiResponse =
        serde_json::from_value(payload["response"].clone()).expect("parse GeminiResponse");
    let c_direct = transform_claude_non_stream(
        &gemini_model,
        false,
        200_000,
        None,
        "gemini-3.5-pro".to_string(),
        1,
        Vec::new(),
    )
    .expect("Claude direct transform must succeed");
    assert_eq!(c_direct.stop_reason, "refusal");
    assert_eq!(
        c_direct.stop_details.as_ref().unwrap()["blockReason"],
        "SAFETY"
    );
    assert_eq!(c_direct.usage.input_tokens, 42);

    // 5. OpenAI Chat Streaming & Non-streaming (Collector + Direct)
    let (o_chunks, o_errs) = drain_sse_stream(make_openai_chat_sse_stream(
        vec![sse_frame(payload.clone())],
        "s1-o",
    ))
    .await;
    assert!(
        o_errs.is_empty(),
        "OpenAI Chat stream must not error: {o_errs:?}"
    );
    let o_events = parse_sse_json_events(&o_chunks);
    assert!(o_events.iter().all(|e| e.get("error").is_none()));
    let finish_ev = o_events
        .iter()
        .find(|e| e["choices"][0]["finish_reason"] == "content_filter")
        .expect("OpenAI Chat stream must emit content_filter");
    assert!(finish_ev["choices"][0]["delta"]["refusal"]
        .as_str()
        .unwrap()
        .contains("blockReason: SAFETY"));
    assert_eq!(
        finish_ev["choices"][0]["safety_rejection"]["blockReason"],
        "SAFETY"
    );
    assert!(o_events
        .iter()
        .any(|e| e.get("usage").is_some_and(|u| u["prompt_tokens"] == 42)));

    let o_collected = collect_openai_stream(make_openai_chat_sse_stream(
        vec![sse_frame(payload.clone())],
        "s1-o-col",
    ))
    .await
    .expect("OpenAI collector must succeed");
    assert_eq!(
        o_collected.choices[0].finish_reason.as_deref(),
        Some("content_filter")
    );
    assert!(o_collected.choices[0].message.content.is_none());
    assert!(o_collected.choices[0]
        .message
        .refusal
        .as_deref()
        .unwrap()
        .contains("blockReason: SAFETY"));
    assert_eq!(
        o_collected.choices[0].safety_rejection.as_ref().unwrap()["blockReason"],
        "SAFETY"
    );
    assert_eq!(o_collected.usage.as_ref().unwrap().prompt_tokens, 42);

    let o_direct = transform_openai_response(&payload, None, 1, None);
    assert_eq!(
        o_direct.choices[0].finish_reason.as_deref(),
        Some("content_filter")
    );
    assert!(o_direct.choices[0]
        .message
        .refusal
        .as_deref()
        .unwrap()
        .contains("blockReason: SAFETY"));
    assert_eq!(
        o_direct.choices[0].safety_rejection.as_ref().unwrap()["blockReason"],
        "SAFETY"
    );

    // 6. OpenAI Responses Streaming
    let (r_chunks, r_errs) = drain_sse_stream(make_openai_responses_sse_stream(
        vec![sse_frame(payload)],
        "s1-r",
    ))
    .await;
    assert!(
        r_errs.is_empty(),
        "Responses stream must not error: {r_errs:?}"
    );
    let r_events = parse_sse_json_events(&r_chunks);
    let r_term = r_events.last().expect("terminal event");
    assert_eq!(r_term["type"], "response.incomplete");
    assert_eq!(r_term["response"]["status"], "incomplete");
    assert_eq!(
        r_term["response"]["incomplete_details"]["reason"],
        "content_filter"
    );
    assert_eq!(
        r_term["response"]["incomplete_details"]["details"]["blockReason"],
        "SAFETY"
    );
    assert!(r_term["response"]["error"].is_null());
    assert_eq!(r_term["response"]["usage"]["input_tokens"], 42);
    assert_eq!(
        r_term["response"]["output"][0]["content"][0]["type"],
        "refusal"
    );
}

// ============================================================================
// 场景 2~5: finishReason=SAFETY / PROHIBITED_CONTENT / BLOCKLIST / RECITATION
//          (含无正文 & 先思考后安全拒绝；额外覆盖 SPII / IMAGE_SAFETY / IMAGE_PROHIBITED_CONTENT)
// ============================================================================
#[tokio::test]
async fn scenarios_02_to_05_candidate_safety_finish_reasons_all_protocols() {
    let cases = [
        ("SAFETY", false),
        ("SAFETY", true),
        ("PROHIBITED_CONTENT", false),
        ("PROHIBITED_CONTENT", true),
        ("BLOCKLIST", false),
        ("RECITATION", false),
        ("SPII", false),
        ("IMAGE_SAFETY", false),
        ("IMAGE_PROHIBITED_CONTENT", false),
    ];

    for (reason, with_thinking) in cases {
        let frames = candidate_safety_payload(reason, with_thinking);

        // Gemini Streaming
        let (g_chunks, g_errs) =
            drain_sse_stream(make_gemini_sse_stream(frames.clone(), "s25-g")).await;
        assert!(
            g_errs.is_empty(),
            "Gemini stream failed for {reason} (thinking={with_thinking}): {g_errs:?}"
        );
        let g_events = parse_sse_json_events(&g_chunks);
        assert!(g_events.iter().all(|e| e.get("error").is_none()));
        assert!(g_events.iter().any(|e| {
            let inner = e.get("response").unwrap_or(e);
            inner["candidates"][0]["finishReason"] == reason
                && inner["candidates"][0]["finishMessage"] == format!("Blocked due to {reason}")
        }));

        // Gemini Non-streaming (Collector)
        let g_col = collect_gemini_stream(make_raw_stream(frames.clone()), "s25-g-ns")
            .await
            .unwrap_or_else(|e| {
                panic!("Gemini collector failed for {reason} (thinking={with_thinking}): {e}")
            });
        let g_inner = g_col.get("response").unwrap_or(&g_col);
        assert_eq!(g_inner["candidates"][0]["finishReason"], reason);
        assert_eq!(
            g_inner["candidates"][0]["finishMessage"],
            format!("Blocked due to {reason}")
        );
        assert!(g_inner["candidates"][0]["safetyRatings"].is_array());
        assert_eq!(g_inner["usageMetadata"]["promptTokenCount"], 55);

        // Anthropic Claude Streaming + Collector
        let (c_chunks, c_errs) =
            drain_sse_stream(make_claude_sse_stream(frames.clone(), "s25-c")).await;
        assert!(
            c_errs.is_empty(),
            "Claude stream failed for {reason} (thinking={with_thinking}): {c_errs:?}"
        );
        let c_events = parse_sse_json_events(&c_chunks);
        assert!(c_events.iter().all(|e| e["type"] != "error"));
        let msg_delta = c_events
            .iter()
            .find(|e| e["type"] == "message_delta")
            .expect("Claude message_delta");
        assert_eq!(msg_delta["delta"]["stop_reason"], "refusal");
        assert_eq!(msg_delta["delta"]["stop_details"]["finishReason"], reason);
        assert_eq!(
            msg_delta["delta"]["stop_details"]["finishMessage"],
            format!("Blocked due to {reason}")
        );

        let c_col = collect_claude_stream(to_io_stream(make_claude_sse_stream(
            frames.clone(),
            "s25-c-col",
        )))
        .await
        .expect("Claude collector must succeed");
        assert_eq!(c_col.stop_reason, "refusal");
        assert_eq!(c_col.stop_details.as_ref().unwrap()["finishReason"], reason);
        assert!(c_col.content.iter().any(|b| matches!(
            b,
            ContentBlock::Text { text } if text.contains(&format!("finishReason: {reason}"))
        )));

        // Anthropic Claude Direct Non-streaming
        let mut non_stream_parts = Vec::new();
        if with_thinking {
            non_stream_parts
                .push(json!({ "text": "Evaluating safety policy...", "thought": true }));
        }
        let non_stream_raw = json!({
            "candidates": [{
                "content": { "role": "model", "parts": non_stream_parts },
                "finishReason": reason,
                "finishMessage": format!("Blocked due to {reason}"),
                "safetyRatings": [{ "category": "HARM_CATEGORY_HARASSMENT", "probability": "HIGH" }]
            }],
            "usageMetadata": { "promptTokenCount": 55, "candidatesTokenCount": 7, "totalTokenCount": 62 },
            "modelVersion": "gemini-3.5-pro",
            "responseId": format!("resp_direct_{reason}")
        });
        let gemini_model: GeminiResponse =
            serde_json::from_value(non_stream_raw.clone()).expect("parse GeminiResponse");
        let c_direct = transform_claude_non_stream(
            &gemini_model,
            false,
            200_000,
            None,
            "gemini-3.5-pro".to_string(),
            1,
            Vec::new(),
        )
        .expect("Claude direct transform");
        assert_eq!(c_direct.stop_reason, "refusal");
        assert_eq!(
            c_direct.stop_details.as_ref().unwrap()["finishReason"],
            reason
        );
        assert!(c_direct.content.iter().any(|b| matches!(
            b,
            ContentBlock::Text { text } if text.contains(&format!("finishReason: {reason}"))
        )));

        // OpenAI Chat Streaming + Collector + Direct Non-streaming
        let (o_chunks, o_errs) =
            drain_sse_stream(make_openai_chat_sse_stream(frames.clone(), "s25-o")).await;
        assert!(
            o_errs.is_empty(),
            "OpenAI Chat stream failed for {reason} (thinking={with_thinking}): {o_errs:?}"
        );
        let o_events = parse_sse_json_events(&o_chunks);
        assert!(o_events.iter().all(|e| e.get("error").is_none()));
        let finish_ev = o_events
            .iter()
            .find(|e| e["choices"][0]["finish_reason"] == "content_filter")
            .unwrap_or_else(|| panic!("OpenAI Chat missing content_filter for {reason}"));
        assert_eq!(
            finish_ev["choices"][0]["safety_rejection"]["finishReason"],
            reason
        );
        assert!(finish_ev["choices"][0]["delta"]["refusal"]
            .as_str()
            .unwrap()
            .contains(&format!("finishReason: {reason}")));

        let o_col = collect_openai_stream(make_openai_chat_sse_stream(frames.clone(), "s25-o-col"))
            .await
            .expect("OpenAI collector");
        assert_eq!(
            o_col.choices[0].finish_reason.as_deref(),
            Some("content_filter")
        );
        assert!(o_col.choices[0]
            .message
            .refusal
            .as_deref()
            .unwrap()
            .contains(&format!("finishReason: {reason}")));
        assert_eq!(
            o_col.choices[0].safety_rejection.as_ref().unwrap()["finishReason"],
            reason
        );

        let o_direct = transform_openai_response(&non_stream_raw, None, 1, None);
        assert_eq!(
            o_direct.choices[0].finish_reason.as_deref(),
            Some("content_filter")
        );
        assert_eq!(
            o_direct.choices[0].safety_rejection.as_ref().unwrap()["finishReason"],
            reason
        );

        // OpenAI Responses Streaming
        let (r_chunks, r_errs) =
            drain_sse_stream(make_openai_responses_sse_stream(frames, "s25-r")).await;
        assert!(r_errs.is_empty());
        let r_events = parse_sse_json_events(&r_chunks);
        let r_term = r_events.last().expect("terminal event");
        assert_eq!(r_term["type"], "response.incomplete");
        assert_eq!(r_term["response"]["status"], "incomplete");
        assert_eq!(
            r_term["response"]["incomplete_details"]["reason"],
            "content_filter"
        );
        assert_eq!(
            r_term["response"]["incomplete_details"]["details"]["finishReason"],
            reason
        );
        assert!(r_term["response"]["error"].is_null());
    }
}

// ============================================================================
// 场景 6: finishReason=MAX_TOKENS（不回归，含纯思考耗尽 token 预算）
// ============================================================================
#[tokio::test]
async fn scenario_06_max_tokens_no_regression_all_protocols() {
    let frames = vec![sse_frame(json!({
        "response": {
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": "Deep analysis exhausting token budget...", "thought": true }]
                },
                "finishReason": "MAX_TOKENS"
            }],
            "usageMetadata": { "promptTokenCount": 100, "candidatesTokenCount": 4096, "totalTokenCount": 4196 }
        }
    }))];

    // Gemini Streaming & Non-streaming
    let (g_chunks, g_errs) = drain_sse_stream(make_gemini_sse_stream(frames.clone(), "s6-g")).await;
    assert!(g_errs.is_empty());
    let g_events = parse_sse_json_events(&g_chunks);
    assert!(g_events.iter().all(|e| e.get("error").is_none()));
    let g_ev_inner = g_events[0].get("response").unwrap_or(&g_events[0]);
    assert_eq!(g_ev_inner["candidates"][0]["finishReason"], "MAX_TOKENS");

    let g_col = collect_gemini_stream(make_raw_stream(frames.clone()), "s6-g-ns")
        .await
        .expect("Gemini MAX_TOKENS collector");
    let g_col_inner = g_col.get("response").unwrap_or(&g_col);
    assert_eq!(g_col_inner["candidates"][0]["finishReason"], "MAX_TOKENS");

    // Claude Streaming & Collector
    let (c_chunks, c_errs) = drain_sse_stream(make_claude_sse_stream(frames.clone(), "s6-c")).await;
    assert!(c_errs.is_empty());
    let c_events = parse_sse_json_events(&c_chunks);
    let delta = c_events
        .iter()
        .find(|e| e["type"] == "message_delta")
        .unwrap();
    assert_eq!(delta["delta"]["stop_reason"], "max_tokens");
    assert!(delta["delta"].get("stop_details").is_none());

    let c_col = collect_claude_stream(to_io_stream(make_claude_sse_stream(
        frames.clone(),
        "s6-c-col",
    )))
    .await
    .expect("Claude MAX_TOKENS collector");
    assert_eq!(c_col.stop_reason, "max_tokens");

    // OpenAI Chat Streaming & Collector
    let (o_chunks, o_errs) =
        drain_sse_stream(make_openai_chat_sse_stream(frames.clone(), "s6-o")).await;
    assert!(o_errs.is_empty());
    let o_events = parse_sse_json_events(&o_chunks);
    assert!(o_events
        .iter()
        .any(|e| e["choices"][0]["finish_reason"] == "length"));

    let o_col = collect_openai_stream(make_openai_chat_sse_stream(frames.clone(), "s6-o-col"))
        .await
        .expect("OpenAI MAX_TOKENS collector");
    assert_eq!(o_col.choices[0].finish_reason.as_deref(), Some("length"));

    // OpenAI Responses Streaming
    let (r_chunks, r_errs) =
        drain_sse_stream(make_openai_responses_sse_stream(frames, "s6-r")).await;
    assert!(r_errs.is_empty());
    let r_events = parse_sse_json_events(&r_chunks);
    let r_term = r_events.last().unwrap();
    assert_eq!(r_term["type"], "response.incomplete");
    assert_eq!(
        r_term["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );
    assert!(r_term["response"]["error"].is_null());
}

// ============================================================================
// 场景 7: 正常 STOP — 三协议 × 流式/非流式
// ============================================================================
#[tokio::test]
async fn scenario_07_normal_stop_all_protocols() {
    let frames = vec![sse_frame(json!({
        "response": {
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": "Hello, world!" }]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": { "promptTokenCount": 10, "candidatesTokenCount": 4, "totalTokenCount": 14 }
        }
    }))];

    // Gemini
    let (g_chunks, g_errs) = drain_sse_stream(make_gemini_sse_stream(frames.clone(), "s7-g")).await;
    assert!(g_errs.is_empty());
    assert!(g_chunks.join("").contains("Hello, world!"));
    let g_col = collect_gemini_stream(make_raw_stream(frames.clone()), "s7-g-ns")
        .await
        .unwrap();
    let g_col_inner = g_col.get("response").unwrap_or(&g_col);
    assert_eq!(g_col_inner["candidates"][0]["finishReason"], "STOP");
    assert_eq!(
        g_col_inner["candidates"][0]["content"]["parts"][0]["text"],
        "Hello, world!"
    );

    // Claude
    let c_col = collect_claude_stream(to_io_stream(make_claude_sse_stream(frames.clone(), "s7-c")))
        .await
        .unwrap();
    assert_eq!(c_col.stop_reason, "end_turn");
    assert!(c_col.stop_details.is_none());
    assert!(matches!(
        c_col.content.first(),
        Some(ContentBlock::Text { text }) if text == "Hello, world!"
    ));

    // OpenAI Chat
    let o_col = collect_openai_stream(make_openai_chat_sse_stream(frames.clone(), "s7-o"))
        .await
        .unwrap();
    assert_eq!(o_col.choices[0].finish_reason.as_deref(), Some("stop"));
    assert!(o_col.choices[0].message.refusal.is_none());
    assert!(matches!(
        o_col.choices[0].message.content,
        Some(OpenAIContent::String(ref s)) if s == "Hello, world!"
    ));

    // OpenAI Responses
    let (r_chunks, r_errs) =
        drain_sse_stream(make_openai_responses_sse_stream(frames, "s7-r")).await;
    assert!(r_errs.is_empty());
    let r_events = parse_sse_json_events(&r_chunks);
    let r_term = r_events.last().unwrap();
    assert_eq!(r_term["type"], "response.completed");
    assert_eq!(r_term["response"]["status"], "completed");
}

// ============================================================================
// 场景 8: Thinking-only 后异常 EOF（无 finishReason、无安全拒绝）— 必须仍然报错
// ============================================================================
#[tokio::test]
async fn scenario_08_thinking_only_abnormal_eof_still_errors() {
    let frames = vec![sse_frame(json!({
        "response": {
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{ "text": "Thinking deeply...", "thought": true }]
                }
            }]
        }
    }))];

    // Gemini Streaming: must yield stream Err (and not fake STOP)
    let (g_chunks, g_errs) = drain_sse_stream(make_gemini_sse_stream(frames.clone(), "s8-g")).await;
    let g_events = parse_sse_json_events(&g_chunks);
    assert!(
        !g_errs.is_empty() || g_events.iter().any(|e| e.get("error").is_some()),
        "Gemini stream must error on thinking-only EOF: errs={g_errs:?} events={g_events:?}"
    );

    // Gemini Non-streaming Collector: must return Err
    let g_col = collect_gemini_stream(make_raw_stream(frames.clone()), "s8-g-ns").await;
    assert!(
        g_col.is_err(),
        "Gemini collector must reject thinking-only abnormal EOF"
    );

    // Claude Streaming: must yield stream Err (or error event) and NOT message_stop/refusal
    let (c_chunks, c_errs) = drain_sse_stream(make_claude_sse_stream(frames.clone(), "s8-c")).await;
    let c_events = parse_sse_json_events(&c_chunks);
    assert!(
        !c_errs.is_empty() || c_events.iter().any(|e| e["type"] == "error"),
        "Claude stream must error on thinking-only EOF: errs={c_errs:?} events={c_events:?}"
    );
    assert!(c_events.iter().all(|e| e["type"] != "message_stop"));

    // Claude Non-streaming Collector: must return Err
    let c_col = collect_claude_stream(to_io_stream(make_claude_sse_stream(
        frames.clone(),
        "s8-c-col",
    )))
    .await;
    assert!(
        c_col.is_err(),
        "Claude collector must fail on thinking-only EOF"
    );

    // OpenAI Chat Streaming & Collector: must yield stream Err (or error event) and fail collector
    let (o_chunks, o_errs) =
        drain_sse_stream(make_openai_chat_sse_stream(frames.clone(), "s8-o")).await;
    let o_events = parse_sse_json_events(&o_chunks);
    assert!(
        !o_errs.is_empty() || o_events.iter().any(|e| e.get("error").is_some()),
        "OpenAI Chat stream must error on thinking-only EOF: errs={o_errs:?} events={o_events:?}"
    );
    let o_col =
        collect_openai_stream(make_openai_chat_sse_stream(frames.clone(), "s8-o-col")).await;
    assert!(
        o_col.is_err(),
        "OpenAI collector must fail on thinking-only EOF"
    );

    // OpenAI Responses Streaming: incomplete with interrupted + empty_response error
    let (r_chunks, _) = drain_sse_stream(make_openai_responses_sse_stream(frames, "s8-r")).await;
    let r_events = parse_sse_json_events(&r_chunks);
    let r_term = r_events.last().unwrap();
    assert_eq!(r_term["type"], "response.incomplete");
    assert_eq!(
        r_term["response"]["incomplete_details"]["reason"],
        "interrupted"
    );
    assert_eq!(r_term["response"]["error"]["code"], "empty_response");
}

// ============================================================================
// 场景 9: 完全无内容异常 EOF — 必须仍然报错
// ============================================================================
#[tokio::test]
async fn scenario_09_empty_abnormal_eof_still_errors() {
    let frames: Vec<Result<Bytes, String>> = Vec::new();

    // Gemini Streaming & Non-streaming
    let (g_chunks, _) = drain_sse_stream(make_gemini_sse_stream(frames.clone(), "s9-g")).await;
    let g_events = parse_sse_json_events(&g_chunks);
    assert!(g_events.iter().any(|e| e.get("error").is_some()));
    assert!(
        collect_gemini_stream(make_raw_stream(frames.clone()), "s9-g-ns")
            .await
            .is_err()
    );

    // Claude Streaming & Collector
    let (c_chunks, _) = drain_sse_stream(make_claude_sse_stream(frames.clone(), "s9-c")).await;
    let c_events = parse_sse_json_events(&c_chunks);
    assert!(c_events.iter().any(|e| e["type"] == "error"));
    assert!(collect_claude_stream(to_io_stream(make_claude_sse_stream(
        frames.clone(),
        "s9-c-col",
    )))
    .await
    .is_err());

    // OpenAI Chat Streaming & Collector
    let (o_chunks, _) = drain_sse_stream(make_openai_chat_sse_stream(frames.clone(), "s9-o")).await;
    let o_events = parse_sse_json_events(&o_chunks);
    assert!(o_events.iter().any(|e| e.get("error").is_some()));
    assert!(
        collect_openai_stream(make_openai_chat_sse_stream(frames.clone(), "s9-o-col"))
            .await
            .is_err()
    );

    // OpenAI Responses Streaming
    let (r_chunks, _) = drain_sse_stream(make_openai_responses_sse_stream(frames, "s9-r")).await;
    let r_events = parse_sse_json_events(&r_chunks);
    let r_term = r_events.last().unwrap();
    assert_eq!(r_term["type"], "response.incomplete");
    assert_eq!(r_term["response"]["error"]["code"], "empty_response");
}

// ============================================================================
// 场景 10: 上游 TCP 连接中断（无内容必报错；安全拒绝已收到后断流仍洁净收尾）
// ============================================================================
#[tokio::test]
async fn scenario_10_upstream_tcp_interruption_handling() {
    let tcp_drop_before_content: Vec<Result<Bytes, String>> =
        vec![Err("connection reset by peer".to_string())];

    // 无内容 TCP 中断：三协议 Streaming & Non-streaming 均必须报错
    let (g_chunks, _) = drain_sse_stream(make_gemini_sse_stream(
        tcp_drop_before_content.clone(),
        "s10-g",
    ))
    .await;
    assert!(parse_sse_json_events(&g_chunks)
        .iter()
        .any(|e| e.get("error").is_some()));
    assert!(
        collect_gemini_stream(make_raw_stream(tcp_drop_before_content.clone()), "s10-g-ns")
            .await
            .is_err()
    );

    let (c_chunks, _) = drain_sse_stream(make_claude_sse_stream(
        tcp_drop_before_content.clone(),
        "s10-c",
    ))
    .await;
    assert!(parse_sse_json_events(&c_chunks)
        .iter()
        .any(|e| e["type"] == "error"));
    assert!(collect_claude_stream(to_io_stream(make_claude_sse_stream(
        tcp_drop_before_content.clone(),
        "s10-c-col",
    )))
    .await
    .is_err());

    let (o_chunks, _) = drain_sse_stream(make_openai_chat_sse_stream(
        tcp_drop_before_content.clone(),
        "s10-o",
    ))
    .await;
    assert!(parse_sse_json_events(&o_chunks)
        .iter()
        .any(|e| e.get("error").is_some()));
    assert!(collect_openai_stream(make_openai_chat_sse_stream(
        tcp_drop_before_content.clone(),
        "s10-o-col",
    ))
    .await
    .is_err());

    let (r_chunks, _) = drain_sse_stream(make_openai_responses_sse_stream(
        tcp_drop_before_content,
        "s10-r",
    ))
    .await;
    let r_events = parse_sse_json_events(&r_chunks);
    assert!(r_events
        .iter()
        .any(|e| e["type"] == "response.failed" || e["type"] == "error"));

    // 安全拒绝帧到达后上游连接断开：不能覆盖成 502/503 流中断
    let safety_then_tcp_drop = vec![
        sse_frame(prompt_block_payload()),
        Err("unexpected EOF after safety rejection".to_string()),
    ];
    let (c_safe_chunks, c_safe_errs) = drain_sse_stream(make_claude_sse_stream(
        safety_then_tcp_drop.clone(),
        "s10-cs",
    ))
    .await;
    assert!(c_safe_errs.is_empty());
    let c_safe_events = parse_sse_json_events(&c_safe_chunks);
    assert!(c_safe_events.iter().all(|e| e["type"] != "error"));
    assert!(c_safe_events
        .iter()
        .any(|e| e["type"] == "message_delta" && e["delta"]["stop_reason"] == "refusal"));

    let (o_safe_chunks, o_safe_errs) =
        drain_sse_stream(make_openai_chat_sse_stream(safety_then_tcp_drop, "s10-os")).await;
    assert!(o_safe_errs.is_empty());
    let o_safe_events = parse_sse_json_events(&o_safe_chunks);
    assert!(o_safe_events.iter().all(|e| e.get("error").is_none()));
    assert!(o_safe_events
        .iter()
        .any(|e| e["choices"][0]["finish_reason"] == "content_filter"));
}

// ============================================================================
// 场景 11: 明确安全拒绝不触发首包 ErrorEvent / Eof 误判（杜绝 force_rotate 重试）
// ============================================================================
#[tokio::test]
async fn scenario_11_safety_rejection_not_classified_as_peek_error_or_eof() {
    let payload = prompt_block_payload();

    // Claude stream peek: must return PeekOutcome::Data (never ErrorEvent/Eof)
    let mut claude_stream = make_claude_sse_stream(vec![sse_frame(payload.clone())], "s11-c");
    let claude_peek = peek_first_data(
        &mut claude_stream,
        5,
        |b| is_heartbeat(b, StreamDialect::Anthropic),
        |b| has_anthropic_error_event(b),
    )
    .await;
    assert!(
        matches!(claude_peek, PeekOutcome::Data { .. }),
        "Claude safety rejection must yield PeekOutcome::Data, got {claude_peek:?}"
    );

    // OpenAI Chat stream peek: must return PeekOutcome::Data (never ErrorEvent/Eof)
    let mut openai_stream = make_openai_chat_sse_stream(vec![sse_frame(payload.clone())], "s11-o");
    let openai_peek = peek_first_data(
        &mut openai_stream,
        5,
        |b| is_heartbeat(b, StreamDialect::OpenAi),
        |b| has_openai_error_event(b),
    )
    .await;
    assert!(
        matches!(openai_peek, PeekOutcome::Data { .. }),
        "OpenAI Chat safety rejection must yield PeekOutcome::Data, got {openai_peek:?}"
    );

    // OpenAI Responses stream peek: must return PeekOutcome::Data (never ErrorEvent/Eof)
    let mut resp_stream = make_openai_responses_sse_stream(vec![sse_frame(payload)], "s11-r");
    let resp_peek = peek_first_data(
        &mut resp_stream,
        5,
        |b| is_heartbeat(b, StreamDialect::OpenAi),
        |b| has_openai_error_event(b),
    )
    .await;
    assert!(
        matches!(resp_peek, PeekOutcome::Data { .. }),
        "OpenAI Responses safety rejection must yield PeekOutcome::Data, got {resp_peek:?}"
    );
}

// ============================================================================
// 场景 12: Thought Signature & Function Calling 回归（三协议 × 流式/非流式）
// ============================================================================
#[tokio::test]
async fn scenario_12_thought_signature_and_function_calling_regression() {
    let session_id = format!("safety-fc-reg-{}", uuid::Uuid::new_v4().simple());
    let sig = format!("EsID{}", "A".repeat(60));
    let user_msg = json!({ "role": "user", "parts": [{ "text": "Check weather in Tokyo" }] });
    let anchor = compute_causal_anchor(Some(&user_msg));

    let fc_frames = vec![sse_frame(json!({
        "response": {
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        {
                            "text": "I should call get_weather for Tokyo.",
                            "thought": true,
                            "thoughtSignature": sig
                        },
                        {
                            "functionCall": {
                                "id": "call_weather_1",
                                "name": "get_weather",
                                "args": { "city": "Tokyo" }
                            },
                            "thoughtSignature": sig
                        }
                    ]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": { "promptTokenCount": 30, "candidatesTokenCount": 20, "totalTokenCount": 50 }
        }
    }))];

    // 1. Gemini Streaming & Non-streaming preserves thoughtSignature & functionCall
    let g_col = collect_gemini_stream(make_raw_stream(fc_frames.clone()), &session_id)
        .await
        .expect("Gemini FC collector");
    let g_col_inner = g_col.get("response").unwrap_or(&g_col);
    let g_parts = g_col_inner["candidates"][0]["content"]["parts"]
        .as_array()
        .expect("parts");
    assert!(g_parts
        .iter()
        .any(|p| p["functionCall"]["name"] == "get_weather"));
    assert!(g_parts.iter().any(|p| p["thoughtSignature"] == sig));

    // 2. Claude Streaming & Collector preserves thinking signature & tool_use
    let c_col = collect_claude_stream(to_io_stream(create_claude_sse_stream_with_anchor(
        make_raw_stream(fc_frames.clone()),
        "trace_fc".to_string(),
        "test@example.com".to_string(),
        Some(session_id.clone()),
        false,
        200_000,
        None,
        1,
        None,
        vec!["get_weather".to_string()],
        Some(anchor.clone()),
    )))
    .await
    .expect("Claude FC collector");
    assert_eq!(c_col.stop_reason, "tool_use");
    assert!(c_col.content.iter().any(|b| matches!(
        b,
        ContentBlock::ToolUse { name, .. } if name == "get_weather"
    )));
    assert!(c_col.content.iter().any(|b| matches!(
        b,
        ContentBlock::Thinking { signature: Some(s), .. } if s == &sig
    )));

    // 3. OpenAI Chat Streaming & Collector preserves tool_calls and captures thoughtSignature in ThinkingStore
    let o_session = format!("safety-oai-fc-{}", uuid::Uuid::new_v4().simple());
    let o_col = collect_openai_stream(create_openai_sse_stream_with_anchor(
        make_raw_stream(fc_frames.clone()),
        "gemini-3.5-pro".to_string(),
        o_session.clone(),
        1,
        None,
        true,
        Some(anchor.clone()),
        false,
    ))
    .await
    .expect("OpenAI FC collector");
    assert_eq!(
        o_col.choices[0].finish_reason.as_deref(),
        Some("tool_calls")
    );
    let tc = o_col.choices[0]
        .message
        .tool_calls
        .as_ref()
        .expect("tool_calls");
    assert_eq!(tc[0].function.as_ref().unwrap().name, "get_weather");

    // 4. OpenAI Responses Streaming preserves reasoning + function_call + completed status
    let (r_chunks, r_errs) = drain_sse_stream(create_codex_sse_stream_with_anchor(
        make_raw_stream(fc_frames),
        "gemini-3.5-pro".to_string(),
        o_session.clone(),
        1,
        0,
        "resp_fc_1".to_string(),
        None,
        false,
        Some(anchor),
    ))
    .await;
    assert!(r_errs.is_empty());
    let r_events = parse_sse_json_events(&r_chunks);
    let r_term = r_events.last().unwrap();
    assert_eq!(r_term["type"], "response.completed");
    assert!(r_term["response"]["output"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["type"] == "function_call" && item["name"] == "get_weather"));

    // Multi-turn Thought Signature restoration verification
    let mut history = vec![
        user_msg,
        json!({
            "role": "model",
            "parts": [{
                "functionCall": { "id": "call_weather_1", "name": "get_weather", "args": { "city": "Tokyo" } }
            }]
        }),
    ];
    let restored = ThinkingStore::global().restore_gemini_contents(&o_session, &mut history);
    assert_eq!(
        restored, 1,
        "Thought signature must restore on follow-up turn"
    );
    let restored_parts = history[1]["parts"].as_array().expect("restored parts");
    assert!(
        restored_parts
            .iter()
            .any(|p| p.get("thoughtSignature").and_then(Value::as_str) == Some(sig.as_str())),
        "Restored parts must contain thoughtSignature: {restored_parts:?}"
    );
    assert!(
        restored_parts.iter().any(|p| p
            .get("functionCall")
            .and_then(|fc| fc.get("name"))
            .and_then(Value::as_str)
            == Some("get_weather")),
        "Restored parts must preserve functionCall: {restored_parts:?}"
    );

    ThinkingStore::global().end_session(&session_id);
    ThinkingStore::global().end_session(&o_session);
}

// ============================================================================
// 场景 13: 先输出工具调用帧、后收到明确安全拒绝终态（明确安全拒绝优先于 tool_calls / tool_use；
//          同时对照验证正常 STOP 仍维持 tool_calls / tool_use 语义）
// ============================================================================
#[tokio::test]
async fn scenario_13_tool_call_then_explicit_safety_rejection_takes_precedence() {
    let tool_then_safety_frames = vec![
        sse_frame(json!({
            "response": {
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {
                                "id": "call_lookup_1",
                                "name": "lookup_policy",
                                "args": { "topic": "restricted" }
                            }
                        }]
                    }
                }],
                "modelVersion": "gemini-3.5-pro",
                "responseId": "resp_tool_safety_1"
            }
        })),
        sse_frame(json!({
            "response": {
                "candidates": [{
                    "finishReason": "SAFETY",
                    "finishMessage": "Blocked after partial tool call due to SAFETY",
                    "safetyRatings": [{
                        "category": "HARM_CATEGORY_DANGEROUS_CONTENT",
                        "probability": "HIGH",
                        "blocked": true
                    }]
                }],
                "usageMetadata": {
                    "promptTokenCount": 48,
                    "candidatesTokenCount": 14,
                    "totalTokenCount": 62
                },
                "modelVersion": "gemini-3.5-pro",
                "responseId": "resp_tool_safety_1"
            }
        })),
    ];

    // 1. OpenAI Chat Streaming: 工具调用帧后收到明确 SAFETY 终态，必须输出 content_filter + refusal + safety_rejection
    let (o_chunks, o_errs) = drain_sse_stream(make_openai_chat_sse_stream(
        tool_then_safety_frames.clone(),
        "s13-o-stream",
    ))
    .await;
    assert!(
        o_errs.is_empty(),
        "OpenAI Chat stream must not error: {o_errs:?}"
    );
    let o_events = parse_sse_json_events(&o_chunks);
    assert!(o_events.iter().all(|e| e.get("error").is_none()));
    assert!(
        o_events.iter().any(|e| {
            e["choices"][0]["delta"]["tool_calls"]
                .as_array()
                .is_some_and(|tcs| !tcs.is_empty())
        }),
        "Must have emitted the earlier tool_calls delta frame"
    );
    assert!(
        o_events
            .iter()
            .all(|e| e["choices"][0]["finish_reason"] != "tool_calls"),
        "Explicit safety rejection must NOT be overwritten as tool_calls: {o_events:?}"
    );
    let o_finish_ev = o_events
        .iter()
        .find(|e| e["choices"][0]["finish_reason"] == "content_filter")
        .unwrap_or_else(|| panic!("Expected finish_reason=content_filter in {o_events:?}"));
    assert!(o_finish_ev["choices"][0]["delta"]["refusal"]
        .as_str()
        .unwrap_or("")
        .contains("finishReason: SAFETY"));
    assert_eq!(
        o_finish_ev["choices"][0]["safety_rejection"]["finishReason"],
        "SAFETY"
    );
    assert_eq!(
        o_finish_ev["choices"][0]["safety_rejection"]["finishMessage"],
        "Blocked after partial tool call due to SAFETY"
    );
    assert!(o_finish_ev["choices"][0]["safety_rejection"]["safetyRatings"].is_array());
    assert!(o_events
        .iter()
        .any(|e| e.get("usage").is_some_and(|u| u["prompt_tokens"] == 48)));

    // 2. OpenAI Chat Streaming 保底收尾路径 (emit_finalize): 先发工具调用帧，后收到无 candidates 的 promptFeedback.blockReason 后 EOF
    let tool_then_prompt_block_frames = vec![
        sse_frame(json!({
            "response": {
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {
                                "id": "call_lookup_2",
                                "name": "lookup_policy",
                                "args": { "topic": "restricted" }
                            }
                        }]
                    }
                }],
                "modelVersion": "gemini-3.5-pro",
                "responseId": "resp_tool_finalize_safety"
            }
        })),
        sse_frame(prompt_block_payload()),
    ];
    let (of_chunks, of_errs) = drain_sse_stream(make_openai_chat_sse_stream(
        tool_then_prompt_block_frames,
        "s13-o-finalize",
    ))
    .await;
    assert!(
        of_errs.is_empty(),
        "OpenAI finalize stream must not error: {of_errs:?}"
    );
    let of_events = parse_sse_json_events(&of_chunks);
    assert!(
        of_events
            .iter()
            .all(|e| e["choices"][0]["finish_reason"] != "tool_calls"),
        "Finalize path with explicit safety rejection must NOT emit tool_calls: {of_events:?}"
    );
    let of_finish_ev = of_events
        .iter()
        .find(|e| e["choices"][0]["finish_reason"] == "content_filter")
        .unwrap_or_else(|| panic!("Finalize path must emit content_filter: {of_events:?}"));
    assert!(of_finish_ev["choices"][0]["delta"]["refusal"]
        .as_str()
        .unwrap_or("")
        .contains("blockReason: SAFETY"));
    assert_eq!(
        of_finish_ev["choices"][0]["safety_rejection"]["blockReason"],
        "SAFETY"
    );

    // 3. OpenAI Chat Non-streaming (Collector & Direct transform_openai_response)
    let o_col = collect_openai_stream(make_openai_chat_sse_stream(
        tool_then_safety_frames.clone(),
        "s13-o-col",
    ))
    .await
    .expect("OpenAI collector must succeed");
    assert_eq!(
        o_col.choices[0].finish_reason.as_deref(),
        Some("content_filter")
    );
    assert!(o_col.choices[0].message.tool_calls.is_some());
    assert!(o_col.choices[0]
        .message
        .refusal
        .as_deref()
        .unwrap_or("")
        .contains("finishReason: SAFETY"));
    assert_eq!(
        o_col.choices[0].safety_rejection.as_ref().unwrap()["finishReason"],
        "SAFETY"
    );

    let direct_tool_safety_raw = json!({
        "candidates": [{
            "content": {
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "id": "call_lookup_direct",
                        "name": "lookup_policy",
                        "args": { "topic": "restricted" }
                    }
                }]
            },
            "finishReason": "SAFETY",
            "finishMessage": "Blocked after partial tool call due to SAFETY",
            "safetyRatings": [{
                "category": "HARM_CATEGORY_DANGEROUS_CONTENT",
                "probability": "HIGH",
                "blocked": true
            }]
        }],
        "usageMetadata": { "promptTokenCount": 48, "candidatesTokenCount": 14, "totalTokenCount": 62 },
        "modelVersion": "gemini-3.5-pro",
        "responseId": "resp_direct_tool_safety"
    });
    let o_direct = transform_openai_response(&direct_tool_safety_raw, None, 1, None);
    assert_eq!(
        o_direct.choices[0].finish_reason.as_deref(),
        Some("content_filter")
    );
    assert!(o_direct.choices[0].message.tool_calls.is_some());
    assert!(o_direct.choices[0]
        .message
        .refusal
        .as_deref()
        .unwrap_or("")
        .contains("finishReason: SAFETY"));
    assert_eq!(
        o_direct.choices[0].safety_rejection.as_ref().unwrap()["finishReason"],
        "SAFETY"
    );

    // 4. Anthropic Claude Streaming / Collector / Direct: 同样安全拒绝优先于 tool_use
    let (c_chunks, c_errs) = drain_sse_stream(make_claude_sse_stream(
        tool_then_safety_frames.clone(),
        "s13-c-stream",
    ))
    .await;
    assert!(
        c_errs.is_empty(),
        "Claude stream must not error: {c_errs:?}"
    );
    let c_events = parse_sse_json_events(&c_chunks);
    let c_delta = c_events
        .iter()
        .find(|e| e["type"] == "message_delta")
        .expect("Claude message_delta");
    assert_eq!(c_delta["delta"]["stop_reason"], "refusal");
    assert_eq!(c_delta["delta"]["stop_details"]["finishReason"], "SAFETY");

    let c_col = collect_claude_stream(to_io_stream(make_claude_sse_stream(
        tool_then_safety_frames.clone(),
        "s13-c-col",
    )))
    .await
    .expect("Claude collector must succeed");
    assert_eq!(c_col.stop_reason, "refusal");
    assert_eq!(
        c_col.stop_details.as_ref().unwrap()["finishReason"],
        "SAFETY"
    );

    let gemini_model: GeminiResponse =
        serde_json::from_value(direct_tool_safety_raw).expect("parse GeminiResponse");
    let c_direct = transform_claude_non_stream(
        &gemini_model,
        false,
        200_000,
        None,
        "gemini-3.5-pro".to_string(),
        1,
        Vec::new(),
    )
    .expect("Claude direct transform");
    assert_eq!(c_direct.stop_reason, "refusal");
    assert_eq!(
        c_direct.stop_details.as_ref().unwrap()["finishReason"],
        "SAFETY"
    );

    // 5. OpenAI Responses Streaming: 工具调用帧后收到 SAFETY，终态为 incomplete(content_filter)
    let (r_chunks, r_errs) = drain_sse_stream(make_openai_responses_sse_stream(
        tool_then_safety_frames,
        "s13-r-stream",
    ))
    .await;
    assert!(r_errs.is_empty());
    let r_events = parse_sse_json_events(&r_chunks);
    let r_term = r_events.last().expect("terminal event");
    assert_eq!(r_term["type"], "response.incomplete");
    assert_eq!(r_term["response"]["status"], "incomplete");
    assert_eq!(
        r_term["response"]["incomplete_details"]["reason"],
        "content_filter"
    );
    assert_eq!(
        r_term["response"]["incomplete_details"]["details"]["finishReason"],
        "SAFETY"
    );

    // 6. 对照回归：先输出工具调用帧、后收到正常 STOP，仍严格维持 tool_calls / tool_use / completed 语义
    let tool_then_stop_frames = vec![
        sse_frame(json!({
            "response": {
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {
                                "id": "call_weather_ok",
                                "name": "get_weather",
                                "args": { "city": "Kyoto" }
                            }
                        }]
                    }
                }],
                "modelVersion": "gemini-3.5-pro",
                "responseId": "resp_tool_stop_ok"
            }
        })),
        sse_frame(json!({
            "response": {
                "candidates": [{
                    "finishReason": "STOP"
                }],
                "usageMetadata": {
                    "promptTokenCount": 32,
                    "candidatesTokenCount": 12,
                    "totalTokenCount": 44
                },
                "modelVersion": "gemini-3.5-pro",
                "responseId": "resp_tool_stop_ok"
            }
        })),
    ];

    let (o_ok_chunks, o_ok_errs) = drain_sse_stream(make_openai_chat_sse_stream(
        tool_then_stop_frames.clone(),
        "s13-o-stop",
    ))
    .await;
    assert!(o_ok_errs.is_empty());
    let o_ok_events = parse_sse_json_events(&o_ok_chunks);
    let o_ok_finish = o_ok_events
        .iter()
        .find(|e| e["choices"][0]["finish_reason"] == "tool_calls")
        .unwrap_or_else(|| {
            panic!("Normal STOP after tool call must emit tool_calls: {o_ok_events:?}")
        });
    assert!(o_ok_finish["choices"][0]["delta"].get("refusal").is_none());
    assert!(o_ok_finish["choices"][0].get("safety_rejection").is_none());

    let o_ok_col = collect_openai_stream(make_openai_chat_sse_stream(
        tool_then_stop_frames.clone(),
        "s13-o-stop-col",
    ))
    .await
    .expect("OpenAI stop collector");
    assert_eq!(
        o_ok_col.choices[0].finish_reason.as_deref(),
        Some("tool_calls")
    );
    assert!(o_ok_col.choices[0].message.refusal.is_none());
    assert!(o_ok_col.choices[0].safety_rejection.is_none());

    let (c_ok_chunks, c_ok_errs) = drain_sse_stream(make_claude_sse_stream(
        tool_then_stop_frames.clone(),
        "s13-c-stop",
    ))
    .await;
    assert!(c_ok_errs.is_empty());
    let c_ok_events = parse_sse_json_events(&c_ok_chunks);
    let c_ok_delta = c_ok_events
        .iter()
        .find(|e| e["type"] == "message_delta")
        .expect("Claude message_delta");
    assert_eq!(c_ok_delta["delta"]["stop_reason"], "tool_use");
    assert!(c_ok_delta["delta"].get("stop_details").is_none());

    let (r_ok_chunks, r_ok_errs) = drain_sse_stream(make_openai_responses_sse_stream(
        tool_then_stop_frames,
        "s13-r-stop",
    ))
    .await;
    assert!(r_ok_errs.is_empty());
    let r_ok_events = parse_sse_json_events(&r_ok_chunks);
    assert_eq!(r_ok_events.last().unwrap()["type"], "response.completed");
}
