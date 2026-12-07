use crate::proxy::external::config::{
    EgressProxyMode, ExternalApiConfig, ExternalApiKey, ExternalModelEntry, ExternalProtocol,
    ExternalProvider, ModelPriorityRule, ModelRouteTarget,
};
use crate::proxy::external::ExternalRouter;
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

fn make_provider(
    id: &str,
    name: &str,
    protocol: ExternalProtocol,
    base_url: &str,
    priority: i32,
    keys: Vec<&str>,
    models: Vec<ExternalModelEntry>,
) -> ExternalProvider {
    ExternalProvider {
        id: id.to_string(),
        name: name.to_string(),
        enabled: true,
        protocol,
        base_url: base_url.to_string(),
        console_url: None,
        api_keys: keys
            .into_iter()
            .enumerate()
            .map(|(idx, k)| ExternalApiKey {
                id: format!("k{}", idx + 1),
                key: k.to_string(),
                label: None,
                enabled: true,
            })
            .collect(),
        egress_mode: EgressProxyMode::Direct,
        bound_proxy_id: None,
        custom_headers: HashMap::new(),
        timeout_secs: Some(15),
        priority,
        weight: 1,
        model_prefix: None,
        models,
        tags: Vec::new(),
        last_check_at: None,
        last_latency_ms: None,
        last_error: None,
        status: "unknown".to_string(),
    }
}

#[tokio::test]
async fn disabled_module_returns_native_only() {
    let mut cfg = ExternalApiConfig {
        enabled: false,
        ..Default::default()
    };
    cfg.providers.push(make_provider(
        "p1",
        "TestProvider",
        ExternalProtocol::OpenaiChat,
        "http://127.0.0.1:9999/v1",
        200,
        vec!["sk-1"],
        vec![ExternalModelEntry {
            alias: "deepseek-chat".to_string(),
            upstream_model: "deepseek-chat".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    ));

    let router = ExternalRouter::new(cfg);
    let plan = router
        .plan_route("deepseek-chat", ExternalProtocol::OpenaiChat)
        .await;
    assert!(plan.is_native_only());
    assert!(router.collect_exposed_models().await.is_empty());
}

#[tokio::test]
async fn model_priority_rules_split_pre_and_post_native_accurately() {
    let p_a = make_provider(
        "ext_a",
        "ProviderA",
        ExternalProtocol::OpenaiChat,
        "http://127.0.0.1:9001/v1",
        50,
        vec!["sk-a"],
        vec![
            ExternalModelEntry {
                alias: "claude-opus-4-6".to_string(),
                upstream_model: "anthropic/claude-opus-4.6".to_string(),
                enabled: true,
                expose_in_list: true,
                priority_override: None,
                max_tokens_override: None,
                timeout_secs: None,
            },
            ExternalModelEntry {
                alias: "deepseek-*".to_string(),
                upstream_model: "".to_string(),
                enabled: true,
                expose_in_list: false,
                priority_override: None,
                max_tokens_override: None,
                timeout_secs: None,
            },
        ],
    );
    let p_b = make_provider(
        "ext_b",
        "ProviderB",
        ExternalProtocol::OpenaiChat,
        "http://127.0.0.1:9002/v1",
        40,
        vec!["sk-b"],
        vec![ExternalModelEntry {
            alias: "claude-opus-4-6".to_string(),
            upstream_model: "claude-opus-4-6".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );

    let cfg = ExternalApiConfig {
        enabled: true,
        default_native_priority: 100,
        default_fallback_on_error: true,
        providers: vec![p_a, p_b],
        model_priorities: vec![
            // 规则 1：claude-opus-4-6 外部 B (150) > 原生 (100) > 外部 A (60)
            ModelPriorityRule {
                model: "claude-opus-4-6".to_string(),
                targets: vec![
                    ModelRouteTarget {
                        target: "provider:ext_b".to_string(),
                        priority: 150,
                        enabled: true,
                    },
                    ModelRouteTarget {
                        target: "native".to_string(),
                        priority: 100,
                        enabled: true,
                    },
                    ModelRouteTarget {
                        target: "provider:ext_a".to_string(),
                        priority: 60,
                        enabled: true,
                    },
                ],
                fallback_on_error: true,
            },
            // 规则 2：deepseek-* 仅走外部（禁用 native）
            ModelPriorityRule {
                model: "deepseek-*".to_string(),
                targets: vec![
                    ModelRouteTarget {
                        target: "native".to_string(),
                        priority: 0,
                        enabled: false,
                    },
                    ModelRouteTarget {
                        target: "provider:ext_a".to_string(),
                        priority: 120,
                        enabled: true,
                    },
                ],
                fallback_on_error: true,
            },
        ],
    };

    let router = ExternalRouter::new(cfg);

    let plan_opus = router
        .plan_route("claude-opus-4-6", ExternalProtocol::OpenaiChat)
        .await;
    assert!(plan_opus.allow_native);
    assert_eq!(plan_opus.pre_native.len(), 1);
    assert_eq!(plan_opus.pre_native[0].provider.id, "ext_b");
    assert_eq!(plan_opus.post_native.len(), 1);
    assert_eq!(plan_opus.post_native[0].provider.id, "ext_a");
    assert_eq!(
        plan_opus.post_native[0].upstream_model,
        "anthropic/claude-opus-4.6"
    );

    let plan_ds = router
        .plan_route("deepseek-reasoner", ExternalProtocol::OpenaiChat)
        .await;
    assert!(!plan_ds.allow_native);
    assert_eq!(plan_ds.pre_native.len(), 1);
    assert_eq!(plan_ds.pre_native[0].upstream_model, "deepseek-reasoner");
    assert!(plan_ds.post_native.is_empty());
}

#[test]
fn multi_key_cooldown_deprioritizes_cooled_key() {
    let provider = make_provider(
        "p1",
        "MultiKey",
        ExternalProtocol::OpenaiChat,
        "http://127.0.0.1:9000/v1",
        50,
        vec!["sk-first", "sk-second"],
        vec![],
    );
    let router = ExternalRouter::new(ExternalApiConfig::default());
    router.mark_key_cooldown("p1", "k1", 60);
    let ordered = router.select_ordered_keys(&provider);
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0].id, "k2");
    assert_eq!(ordered[1].id, "k1");
}

#[derive(Clone, Default)]
struct MockUpstreamCapture {
    calls: Arc<Mutex<Vec<(String, String, Value)>>>,
}

async fn mock_fail_429() -> impl IntoResponse {
    (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({ "error": { "message": "rate limited" } })),
    )
}

async fn mock_openai_ok(
    AxumState(capture): AxumState<MockUpstreamCapture>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    capture
        .calls
        .lock()
        .unwrap()
        .push(("openai".to_string(), auth, body.clone()));

    let is_stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if is_stream {
        let sse = "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n";
        (
            StatusCode::OK,
            [("Content-Type", "text/event-stream")],
            sse.to_string(),
        )
            .into_response()
    } else {
        Json(json!({
            "id": "chatcmpl-1",
            "model": body.get("model").cloned().unwrap_or(json!("unknown")),
            "choices": [{ "message": { "role": "assistant", "content": "ok-from-mock" } }]
        }))
        .into_response()
    }
}

async fn mock_claude_ok(
    AxumState(capture): AxumState<MockUpstreamCapture>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let api_key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    capture
        .calls
        .lock()
        .unwrap()
        .push(("claude".to_string(), api_key, body.clone()));

    Json(json!({
        "id": "msg_1",
        "type": "message",
        "model": body.get("model").cloned().unwrap_or(json!("unknown")),
        "content": [{ "type": "text", "text": "ok-claude" }]
    }))
}

#[tokio::test]
async fn e2e_external_passthrough_fallback_and_model_list_merge() {
    let capture = MockUpstreamCapture::default();
    let app = Router::new()
        .route("/fail/v1/chat/completions", post(mock_fail_429))
        .route("/ok/v1/chat/completions", post(mock_openai_ok))
        .route("/claude/v1/messages", post(mock_claude_ok))
        .with_state(capture.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let temp_dir =
        std::env::temp_dir().join(format!("ag_ext_test_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let state = crate::proxy::server::admin_parity_tests::build_test_app_state(temp_dir.clone());

    let p_fail = make_provider(
        "p_fail",
        "FailOpenAI",
        ExternalProtocol::OpenaiChat,
        &format!("http://{}/fail/v1", addr),
        120,
        vec!["sk-fail"],
        vec![ExternalModelEntry {
            alias: "custom-gpt".to_string(),
            upstream_model: "gpt-fail".to_string(),
            enabled: true,
            expose_in_list: false,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );

    let p_ok = make_provider(
        "p_ok",
        "OkOpenAI",
        ExternalProtocol::OpenaiChat,
        &format!("http://{}/ok/v1", addr),
        80,
        vec!["sk-ok"],
        vec![
            ExternalModelEntry {
                alias: "custom-gpt".to_string(),
                upstream_model: "gpt-4o-real".to_string(),
                enabled: true,
                expose_in_list: true,
                priority_override: None,
                max_tokens_override: Some(2048),
                timeout_secs: None,
            },
            // 验证原生池失败(0账号)自动降级到 post_native 外部渠道
            ExternalModelEntry {
                alias: "gemini-2.5-pro".to_string(),
                upstream_model: "gemini-2.5-pro-external".to_string(),
                enabled: true,
                expose_in_list: true,
                priority_override: Some(50),
                max_tokens_override: None,
                timeout_secs: None,
            },
        ],
    );

    let p_claude = make_provider(
        "p_claude",
        "OkClaude",
        ExternalProtocol::Anthropic,
        &format!("http://{}/claude/v1", addr),
        120,
        vec!["sk-ant-1"],
        vec![ExternalModelEntry {
            alias: "ext-claude".to_string(),
            upstream_model: "claude-3-7-sonnet".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );

    state
        .external_router
        .update_config(ExternalApiConfig {
            enabled: true,
            default_native_priority: 100,
            default_fallback_on_error: true,
            providers: vec![p_fail, p_ok, p_claude],
            model_priorities: vec![],
        })
        .await;

    // 1. 验证 /v1/models 聚合暴露
    let listed = crate::proxy::handlers::common::collect_model_list_entries(&state).await;
    assert!(listed.iter().any(|m| m.id == "custom-gpt"));
    assert!(listed.iter().any(|m| m.id == "ext-claude"));

    // 2. OpenAI 非流式：p_fail (120) 429 -> 自动降级 p_ok (80)，模型名重写为 gpt-4o-real
    let resp = crate::proxy::handlers::openai::handle_chat_completions(
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "custom-gpt",
            "messages": [{ "role": "user", "content": "hi" }],
            "stream": false
        })),
    )
    .await
    .expect("chat completions response");

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("X-Account-Email")
            .and_then(|v| v.to_str().ok()),
        Some("ext:OkOpenAI")
    );
    let body_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json_body: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(json_body["model"], json!("gpt-4o-real"));

    // 3. 原生优先 (100) -> 0账号原生失败 -> 自动降级外部 (50)
    let fallback_resp = crate::proxy::handlers::openai::handle_chat_completions(
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "gemini-2.5-pro",
            "messages": [{ "role": "user", "content": "hi" }],
            "stream": false
        })),
    )
    .await
    .expect("fallback response");
    assert_eq!(fallback_resp.status(), StatusCode::OK);
    let fb_bytes = axum::body::to_bytes(fallback_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let fb_json: Value = serde_json::from_slice(&fb_bytes).unwrap();
    assert_eq!(fb_json["model"], json!("gemini-2.5-pro-external"));

    // 4. OpenAI 流式 SSE 透传
    let stream_resp = crate::proxy::handlers::openai::handle_chat_completions(
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "custom-gpt",
            "messages": [{ "role": "user", "content": "stream" }],
            "stream": true
        })),
    )
    .await
    .expect("stream response");
    assert_eq!(stream_resp.status(), StatusCode::OK);
    let sse_bytes = axum::body::to_bytes(stream_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let sse_text = String::from_utf8_lossy(&sse_bytes);
    assert!(sse_text.contains("data: [DONE]"));

    // 5. Claude /v1/messages 透传
    let claude_resp = crate::proxy::handlers::claude::handle_messages(
        axum::extract::State(state),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "ext-claude",
            "max_tokens": 128,
            "messages": [{ "role": "user", "content": "hi" }]
        })),
    )
    .await;
    assert_eq!(claude_resp.status(), StatusCode::OK);
    let claude_bytes = axum::body::to_bytes(claude_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let claude_json: Value = serde_json::from_slice(&claude_bytes).unwrap();
    assert_eq!(claude_json["model"], json!("claude-3-7-sonnet"));

    let calls = capture.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].1, "Bearer sk-ok");
    assert_eq!(calls[0].2["max_tokens"], json!(2048));
    assert_eq!(calls[3].1, "sk-ant-1");

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn local_endpoint_allows_empty_api_keys_and_exposes_models() {
    let local_provider = make_provider(
        "local_lm",
        "LM Studio",
        ExternalProtocol::OpenaiChat,
        "http://127.0.0.1:1234/v1",
        120,
        vec![],
        vec![ExternalModelEntry {
            alias: "qwen3-coder-30b".to_string(),
            upstream_model: "qwen3-coder-30b".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );
    assert!(local_provider.is_local_endpoint());
    assert!(local_provider.has_usable_credentials());

    let router = ExternalRouter::new(ExternalApiConfig {
        enabled: true,
        providers: vec![local_provider.clone()],
        ..Default::default()
    });

    let plan = router
        .plan_route("qwen3-coder-30b", ExternalProtocol::OpenaiChat)
        .await;
    assert_eq!(plan.pre_native.len(), 1);
    assert_eq!(plan.pre_native[0].provider.id, "local_lm");

    let keys = router.select_ordered_keys(&local_provider);
    assert_eq!(keys.len(), 1);
    assert!(keys[0].key.is_empty());

    let exposed = router.collect_exposed_models().await;
    assert!(exposed.iter().any(|m| m.id == "qwen3-coder-30b"));
    assert_eq!(
        router
            .find_exposed_model("QWEN3-CODER-30B")
            .await
            .map(|m| m.id),
        Some("qwen3-coder-30b".to_string())
    );
}

#[test]
fn normalize_base_url_adds_http_and_rejects_invalid_scheme() {
    use crate::proxy::external::config::normalize_external_base_url;
    assert_eq!(
        normalize_external_base_url("127.0.0.1:1234/").unwrap(),
        "http://127.0.0.1:1234"
    );
    assert_eq!(
        normalize_external_base_url("https://api.deepseek.com/v1/").unwrap(),
        "https://api.deepseek.com/v1"
    );
    assert!(normalize_external_base_url("ftp://127.0.0.1:1234").is_err());
    assert!(normalize_external_base_url("   ").is_err());
}

#[tokio::test]
async fn equal_priority_providers_respect_weighted_round_robin() {
    let mut p_light = make_provider(
        "p_light",
        "Light",
        ExternalProtocol::OpenaiChat,
        "http://127.0.0.1:9101/v1",
        120,
        vec!["sk-1"],
        vec![ExternalModelEntry {
            alias: "shared-model".to_string(),
            upstream_model: "shared-model".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );
    p_light.weight = 1;

    let mut p_heavy = make_provider(
        "p_heavy",
        "Heavy",
        ExternalProtocol::OpenaiChat,
        "http://127.0.0.1:9102/v1",
        120,
        vec!["sk-2"],
        vec![ExternalModelEntry {
            alias: "shared-model".to_string(),
            upstream_model: "shared-model".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );
    p_heavy.weight = 3;

    let router = ExternalRouter::new(ExternalApiConfig {
        enabled: true,
        providers: vec![p_light, p_heavy],
        ..Default::default()
    });

    let mut light_hits = 0usize;
    let mut heavy_hits = 0usize;
    for _ in 0..4 {
        let plan = router
            .plan_route("shared-model", ExternalProtocol::OpenaiChat)
            .await;
        assert_eq!(plan.pre_native.len(), 2);
        if plan.pre_native[0].provider.id == "p_light" {
            light_hits += 1;
        } else {
            heavy_hits += 1;
        }
    }
    assert_eq!(light_hits, 1);
    assert_eq!(heavy_hits, 3);
}

#[tokio::test]
async fn non_ascii_provider_name_falls_back_to_ascii_header_and_retrieve_model_works() {
    use axum::http::Request;
    use tower::ServiceExt;

    let capture = MockUpstreamCapture::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_openai_ok))
        .with_state(capture);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let temp_dir =
        std::env::temp_dir().join(format!("ag_ext_cn_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let state = crate::proxy::server::admin_parity_tests::build_test_app_state(temp_dir.clone());

    let cn_provider = make_provider(
        "ext_cn_ds",
        "硅基流动中文渠道",
        ExternalProtocol::OpenaiChat,
        &format!("{}", addr),
        120,
        vec!["sk-cn"],
        vec![ExternalModelEntry {
            alias: "cn-local-model".to_string(),
            upstream_model: "cn-local-model".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );

    state
        .external_router
        .update_config(ExternalApiConfig {
            enabled: true,
            providers: vec![cn_provider],
            ..Default::default()
        })
        .await;

    let resp = crate::proxy::handlers::openai::handle_chat_completions(
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "cn-local-model",
            "messages": [{ "role": "user", "content": "hi" }],
            "stream": false
        })),
    )
    .await
    .expect("chat completion");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get("X-Account-Email")
            .and_then(|v| v.to_str().ok()),
        Some("ext:ext_cn_ds")
    );

    let router = Router::new()
        .route(
            "/v1/models/:model",
            axum::routing::get(crate::proxy::handlers::openai::handle_retrieve_model),
        )
        .with_state(state);
    let retrieve_resp = router
        .oneshot(
            Request::builder()
                .uri("/v1/models/cn-local-model")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retrieve_resp.status(), StatusCode::OK);

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn claude_custom_mapping_bridges_to_gemini_gemma_non_stream_and_stream() {
    use axum::extract::Path as AxumPath;
    let captured_bodies: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let cap_handler = captured_bodies.clone();

    let mock_gemini_handler = move |AxumPath(model_action): AxumPath<String>,
                                    headers: HeaderMap,
                                    Json(body): Json<Value>| {
        let cap = cap_handler.clone();
        async move {
            let api_key = headers
                .get("x-goog-api-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            assert_eq!(api_key, "AIza-test-key");
            assert!(model_action.starts_with("gemma-4-31b-it:"));
            if model_action.ends_with(":streamGenerateContent") {
                cap.lock().unwrap().push(("stream".to_string(), body));
                let sse = concat!(
                    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Hello \"}]}}]}\n\n",
                    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Stream\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":12,\"candidatesTokenCount\":5}}\n\n"
                );
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header("Content-Type", "text/event-stream")
                    .body(axum::body::Body::from(sse))
                    .unwrap()
            } else {
                cap.lock().unwrap().push(("non_stream".to_string(), body));
                let payload = json!({
                    "candidates": [{
                        "content": {
                            "role": "model",
                            "parts": [{ "text": "Hello from Gemma 31B via AI Studio!" }]
                        },
                        "finishReason": "STOP"
                    }],
                    "usageMetadata": {
                        "promptTokenCount": 18,
                        "candidatesTokenCount": 9
                    }
                });
                axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .header("Content-Type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::to_vec(&payload).unwrap(),
                    ))
                    .unwrap()
            }
        }
    };

    let app = Router::new().route("/v1beta/models/:model_action", post(mock_gemini_handler));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let temp_dir =
        std::env::temp_dir().join(format!("ag_ext_gemma_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let state = crate::proxy::server::admin_parity_tests::build_test_app_state(temp_dir.clone());

    // 模拟用户在 UI「自定义映射」配置 claude-4-31b-it -> gemma-4-31b-it
    {
        let mut mapping = state.custom_mapping.write().await;
        mapping.insert("claude-4-31b-it".to_string(), "gemma-4-31b-it".to_string());
    }

    // 模拟默认优先级 (50 < 原生 100) 的 Google AI Studio 外部渠道，校验原生不可用时自动降级跨协议转发
    let ai_studio = make_provider(
        "ext_ai_studio",
        "Google AI Studio",
        ExternalProtocol::Gemini,
        &format!("http://{}/v1beta", addr),
        50,
        vec!["AIza-test-key"],
        vec![ExternalModelEntry {
            alias: "gemma-4-31b-it".to_string(),
            upstream_model: "gemma-4-31b-it".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );
    state
        .external_router
        .update_config(ExternalApiConfig {
            enabled: true,
            providers: vec![ai_studio],
            ..Default::default()
        })
        .await;

    let claude_payload = json!({
        "model": "claude-4-31b-it",
        "max_tokens": 1024,
        "system": "You are a concise coding assistant.",
        "messages": [
            { "role": "user", "content": "Say hi" }
        ],
        "tools": [
            {
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "path": { "type": "string", "title": "File Path" }
                    },
                    "required": ["path"]
                }
            }
        ],
        "stream": false
    });

    // 1) 非流式 Anthropic -> Gemini (Gemma)
    let resp = crate::proxy::handlers::claude::handle_messages(
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(claude_payload.clone()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 64)
        .await
        .unwrap();
    let resp_json: Value = serde_json::from_slice(&resp_bytes).unwrap();
    assert_eq!(resp_json["type"], "message");
    assert_eq!(resp_json["model"], "claude-4-31b-it");
    assert_eq!(resp_json["stop_reason"], "end_turn");
    assert_eq!(
        resp_json["content"][0]["text"],
        "Hello from Gemma 31B via AI Studio!"
    );

    // 2) 流式 SSE Anthropic -> Gemini (Gemma)
    let mut stream_payload = claude_payload;
    stream_payload["stream"] = json!(true);
    let stream_resp = crate::proxy::handlers::claude::handle_messages(
        axum::extract::State(state),
        HeaderMap::new(),
        None,
        None,
        Json(stream_payload),
    )
    .await;
    assert_eq!(stream_resp.status(), StatusCode::OK);
    let sse_bytes = axum::body::to_bytes(stream_resp.into_body(), 1024 * 64)
        .await
        .unwrap();
    let sse_text = String::from_utf8_lossy(&sse_bytes);
    assert!(sse_text.contains("event: message_start"));
    assert!(sse_text.contains("Hello "));
    assert!(sse_text.contains("Stream"));
    assert!(sse_text.contains("event: message_stop"));

    // 校验发往 Google AI Studio 的 Gemma 请求：无 systemInstruction，system 折叠至首条 user，schema 已清洗
    let captured = captured_bodies.lock().unwrap();
    assert_eq!(captured.len(), 2);
    let first_gem_req = &captured[0].1;
    assert!(first_gem_req.get("systemInstruction").is_none());
    let first_user_text = first_gem_req["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(first_user_text.contains("You are a concise coding assistant."));
    let tool_schema = &first_gem_req["tools"][0]["functionDeclarations"][0]["parameters"];
    assert!(tool_schema.get("$schema").is_none());
    assert!(tool_schema.get("additionalProperties").is_none());

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn openai_chat_bridges_to_gemini_and_anthropic_bridges_to_openai() {
    let temp_dir =
        std::env::temp_dir().join(format!("ag_ext_bridge_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let state = crate::proxy::server::admin_parity_tests::build_test_app_state(temp_dir.clone());

    let mock_gemini = |_headers: HeaderMap, Json(body): Json<Value>| async move {
        assert!(body["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Sys"));
        Json(json!({
            "candidates": [{
                "content": { "role": "model", "parts": [{ "text": "OA->Gemini OK" }] },
                "finishReason": "STOP"
            }],
            "usageMetadata": { "promptTokenCount": 5, "candidatesTokenCount": 3 }
        }))
    };

    let mock_openai = |_headers: HeaderMap, Json(body): Json<Value>| async move {
        assert_eq!(body["model"], "gpt-4o");
        assert!(body["tools"].is_array());
        Json(json!({
            "id": "chatcmpl-test",
            "object": "chat.completion",
            "model": "gpt-4o",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_123",
                        "type": "function",
                        "function": { "name": "get_weather", "arguments": "{\"city\":\"Beijing\"}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 6 }
        }))
    };

    let app = Router::new()
        .route(
            "/v1beta/models/gemini-2.5-pro:generateContent",
            post(mock_gemini),
        )
        .route("/v1/chat/completions", post(mock_openai));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let gem_provider = make_provider(
        "p_gem",
        "GeminiBridge",
        ExternalProtocol::Gemini,
        &format!("http://{}/v1beta", addr),
        120,
        vec!["sk-gem"],
        vec![ExternalModelEntry {
            alias: "gemini-ext-pro".to_string(),
            upstream_model: "gemini-2.5-pro".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );
    let oa_provider = make_provider(
        "p_oa",
        "OpenAIBridge",
        ExternalProtocol::OpenaiChat,
        &format!("http://{}/v1", addr),
        120,
        vec!["sk-oa"],
        vec![ExternalModelEntry {
            alias: "oa-bridge-4o".to_string(),
            upstream_model: "gpt-4o".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );

    state
        .external_router
        .update_config(ExternalApiConfig {
            enabled: true,
            providers: vec![gem_provider, oa_provider],
            ..Default::default()
        })
        .await;

    // 1) OpenAI Chat -> Gemini
    let oa_resp = crate::proxy::handlers::openai::handle_chat_completions(
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "gemini-ext-pro",
            "messages": [
                { "role": "system", "content": "Sys prompt" },
                { "role": "user", "content": "Hi" }
            ],
            "stream": false
        })),
    )
    .await
    .expect("oa->gemini ok");
    let oa_bytes = axum::body::to_bytes(oa_resp.into_body(), 1024 * 64)
        .await
        .unwrap();
    let oa_json: Value = serde_json::from_slice(&oa_bytes).unwrap();
    assert_eq!(oa_json["choices"][0]["message"]["content"], "OA->Gemini OK");

    // 2) Anthropic -> OpenAI Chat (tool_calls -> tool_use)
    let claude_resp = crate::proxy::handlers::claude::handle_messages(
        axum::extract::State(state),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "oa-bridge-4o",
            "max_tokens": 256,
            "messages": [{ "role": "user", "content": "Check Beijing weather" }],
            "tools": [{
                "name": "get_weather",
                "description": "Get city weather",
                "input_schema": { "type": "object", "properties": { "city": { "type": "string" } } }
            }],
            "stream": false
        })),
    )
    .await;
    assert_eq!(claude_resp.status(), StatusCode::OK);
    let claude_bytes = axum::body::to_bytes(claude_resp.into_body(), 1024 * 64)
        .await
        .unwrap();
    let claude_json: Value = serde_json::from_slice(&claude_bytes).unwrap();
    assert_eq!(claude_json["stop_reason"], "tool_use");
    assert_eq!(claude_json["content"][0]["type"], "tool_use");
    assert_eq!(claude_json["content"][0]["name"], "get_weather");
    assert_eq!(claude_json["content"][0]["input"]["city"], "Beijing");

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn openai_responses_bridges_across_all_protocols_and_injects_thought_signature() {
    let temp_dir =
        std::env::temp_dir().join(format!("ag_ext_resp_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let state = crate::proxy::server::admin_parity_tests::build_test_app_state(temp_dir.clone());

    let mock_gemini = |axum::extract::Path(model_action): axum::extract::Path<String>,
                       Json(body): Json<Value>| async move {
        if model_action.ends_with(":streamGenerateContent") {
            let sse = concat!(
                "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Stream \",\"thought\":true}]}}]}\n\n",
                "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Resp OK\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":9,\"candidatesTokenCount\":4}}\n\n"
            );
            return (
                [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                sse.to_string(),
            )
                .into_response();
        }
        // Gemma 应当将 instructions 折叠到首条 user 消息，且多轮历史中的 functionCall 必须附带 thoughtSignature
        let first_text = body["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap_or("");
        assert!(first_text.contains("RespSys"));
        let fc_part = body["contents"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|c| c["parts"].as_array().into_iter().flatten())
            .find(|p| p.get("functionCall").is_some())
            .expect("expected functionCall part in Gemini contents");
        assert_eq!(
            fc_part["thoughtSignature"],
            crate::proxy::thinking_store::LEGACY_SENTINEL_SIGNATURE
        );
        Json(json!({
            "candidates": [{
                "content": { "role": "model", "parts": [{ "text": "Gemini Resp OK" }] },
                "finishReason": "STOP"
            }],
            "usageMetadata": { "promptTokenCount": 12, "candidatesTokenCount": 5 }
        }))
        .into_response()
    };

    let mock_openai_chat = |_headers: HeaderMap, Json(body): Json<Value>| async move {
        assert_eq!(body["model"], "gpt-4.1");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(body["messages"][2]["role"], "assistant");
        assert_eq!(body["messages"][2]["tool_calls"][0]["id"], "call_r1");
        assert_eq!(body["messages"][3]["role"], "tool");
        assert_eq!(body["messages"][3]["tool_call_id"], "call_r1");
        Json(json!({
            "id": "chatcmpl-resp",
            "object": "chat.completion",
            "model": "gpt-4.1",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Chat->Responses tool roundtrip OK"
                },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 11, "completion_tokens": 7 }
        }))
    };

    let mock_anthropic = |_headers: HeaderMap, Json(body): Json<Value>| async move {
        assert_eq!(body["model"], "claude-sonnet-4-6");
        assert!(body["system"].as_str().unwrap_or("").contains("AnthSys"));
        Json(json!({
            "id": "msg_anth_resp",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-6",
            "content": [{ "type": "text", "text": "Anthropic->Responses OK" }],
            "stop_reason": "end_turn",
            "usage": { "input_tokens": 8, "output_tokens": 6 }
        }))
    };

    let mock_responses_upstream = |_headers: HeaderMap, Json(body): Json<Value>| async move {
        assert_eq!(body["model"], "gpt-5-codex");
        assert!(body["instructions"]
            .as_str()
            .unwrap_or("")
            .contains("RevSys"));
        let is_stream = body["stream"].as_bool().unwrap_or(false);
        if is_stream {
            let sse = concat!(
                "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_up\",\"status\":\"in_progress\"}}\n\n",
                "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"FromResponsesStream\"}\n\n",
                "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_up\",\"status\":\"completed\",\"usage\":{\"input_tokens\":6,\"output_tokens\":3}}}\n\n"
            );
            return (
                [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                sse.to_string(),
            )
                .into_response();
        }
        Json(json!({
            "id": "resp_up_1",
            "object": "response",
            "status": "completed",
            "model": "gpt-5-codex",
            "output": [{
                "type": "message",
                "id": "msg_1",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Reverse Resp OK" }]
            }],
            "output_text": "Reverse Resp OK",
            "usage": { "input_tokens": 10, "output_tokens": 4 }
        }))
        .into_response()
    };

    let app = Router::new()
        .route("/v1beta/models/:model_action", post(mock_gemini))
        .route("/v1/chat/completions", post(mock_openai_chat))
        .route("/v1/messages", post(mock_anthropic))
        .route("/v1/responses", post(mock_responses_upstream));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let gem_provider = make_provider(
        "p_gemma_resp",
        "GemmaResp",
        ExternalProtocol::Gemini,
        &format!("http://{}/v1beta", addr),
        120,
        vec!["sk-gem"],
        vec![ExternalModelEntry {
            alias: "gemma-resp-alias".to_string(),
            upstream_model: "gemma-4-31b-it".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );
    let oa_provider = make_provider(
        "p_oa_resp",
        "OaChatResp",
        ExternalProtocol::OpenaiChat,
        &format!("http://{}/v1", addr),
        120,
        vec!["sk-oa"],
        vec![ExternalModelEntry {
            alias: "oa-resp-alias".to_string(),
            upstream_model: "gpt-4.1".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );
    let anth_provider = make_provider(
        "p_anth_resp",
        "AnthResp",
        ExternalProtocol::Anthropic,
        &format!("http://{}", addr),
        120,
        vec!["sk-anth"],
        vec![ExternalModelEntry {
            alias: "anth-resp-alias".to_string(),
            upstream_model: "claude-sonnet-4-6".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );
    let rev_resp_provider = make_provider(
        "p_rev_resp",
        "RevResp",
        ExternalProtocol::OpenaiResponses,
        &format!("http://{}/v1", addr),
        120,
        vec!["sk-rev"],
        vec![ExternalModelEntry {
            alias: "codex-rev-alias".to_string(),
            upstream_model: "gpt-5-codex".to_string(),
            enabled: true,
            expose_in_list: true,
            priority_override: None,
            max_tokens_override: None,
            timeout_secs: None,
        }],
    );

    state
        .external_router
        .update_config(ExternalApiConfig {
            enabled: true,
            providers: vec![gem_provider, oa_provider, anth_provider, rev_resp_provider],
            ..Default::default()
        })
        .await;

    // 1) OpenaiResponses -> Gemini (non-stream + Gemma + thoughtSignature)
    let r1 = crate::proxy::handlers::openai::handle_completions(
        axum::extract::OriginalUri("/v1/responses".parse().unwrap()),
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "gemma-resp-alias",
            "instructions": "RespSys rule",
            "input": [
                { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "Run code" }] },
                { "type": "function_call", "call_id": "call_g1", "name": "default_api:run_code", "arguments": "{\"x\":1}" },
                { "type": "function_call_output", "call_id": "call_g1", "output": "ok" }
            ],
            "stream": false
        })),
    )
    .await;
    assert_eq!(r1.status(), StatusCode::OK);
    let b1 = axum::body::to_bytes(r1.into_body(), 1024 * 64)
        .await
        .unwrap();
    let j1: Value = serde_json::from_slice(&b1).unwrap();
    assert_eq!(j1["object"], "response");
    assert_eq!(j1["output_text"], "Gemini Resp OK");

    // 2) OpenaiResponses -> Gemini (SSE stream)
    let r1_stream = crate::proxy::handlers::openai::handle_completions(
        axum::extract::OriginalUri("/v1/responses".parse().unwrap()),
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "gemma-resp-alias",
            "input": "Hello stream",
            "stream": true
        })),
    )
    .await;
    assert_eq!(r1_stream.status(), StatusCode::OK);
    let sse_bytes = axum::body::to_bytes(r1_stream.into_body(), 1024 * 64)
        .await
        .unwrap();
    let sse_text = String::from_utf8_lossy(&sse_bytes);
    assert!(sse_text.contains("event: response.created"));
    assert!(sse_text.contains("event: response.output_text.delta"));
    assert!(sse_text.contains("Resp OK"));
    assert!(sse_text.contains("event: response.completed"));

    // 3) OpenaiResponses -> OpenaiChat (tool call roundtrip)
    let r2 = crate::proxy::handlers::openai::handle_completions(
        axum::extract::OriginalUri("/v1/responses".parse().unwrap()),
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "oa-resp-alias",
            "instructions": "Sys",
            "input": [
                { "type": "message", "role": "user", "content": "check" },
                { "type": "function_call", "call_id": "call_r1", "name": "lookup", "arguments": "{\"q\":1}" },
                { "type": "function_call_output", "call_id": "call_r1", "output": "done" }
            ],
            "stream": false
        })),
    )
    .await;
    assert_eq!(r2.status(), StatusCode::OK);
    let b2 = axum::body::to_bytes(r2.into_body(), 1024 * 64)
        .await
        .unwrap();
    let j2: Value = serde_json::from_slice(&b2).unwrap();
    assert_eq!(j2["output_text"], "Chat->Responses tool roundtrip OK");

    // 4) OpenaiResponses -> Anthropic
    let r3 = crate::proxy::handlers::openai::handle_completions(
        axum::extract::OriginalUri("/v1/responses".parse().unwrap()),
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "anth-resp-alias",
            "instructions": "AnthSys",
            "input": "Hi Claude",
            "stream": false
        })),
    )
    .await;
    assert_eq!(r3.status(), StatusCode::OK);
    let b3 = axum::body::to_bytes(r3.into_body(), 1024 * 64)
        .await
        .unwrap();
    let j3: Value = serde_json::from_slice(&b3).unwrap();
    assert_eq!(j3["output_text"], "Anthropic->Responses OK");

    // 5) Reverse bridge: OpenaiChat -> OpenaiResponses (non-stream & SSE)
    let r4 = crate::proxy::handlers::openai::handle_chat_completions(
        axum::extract::State(state.clone()),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "codex-rev-alias",
            "messages": [
                { "role": "system", "content": "RevSys" },
                { "role": "user", "content": "Ping" }
            ],
            "stream": false
        })),
    )
    .await
    .expect("chat->responses ok");
    let b4 = axum::body::to_bytes(r4.into_body(), 1024 * 64)
        .await
        .unwrap();
    let j4: Value = serde_json::from_slice(&b4).unwrap();
    assert_eq!(j4["choices"][0]["message"]["content"], "Reverse Resp OK");

    let r4_stream = crate::proxy::handlers::openai::handle_chat_completions(
        axum::extract::State(state),
        HeaderMap::new(),
        None,
        None,
        Json(json!({
            "model": "codex-rev-alias",
            "messages": [
                { "role": "system", "content": "RevSys" },
                { "role": "user", "content": "Stream ping" }
            ],
            "stream": true
        })),
    )
    .await
    .expect("chat->responses stream ok");
    let b4s = axum::body::to_bytes(r4_stream.into_body(), 1024 * 64)
        .await
        .unwrap();
    let s4 = String::from_utf8_lossy(&b4s);
    assert!(s4.contains("FromResponsesStream"));
    assert!(s4.contains("data: [DONE]"));

    // 6) Helper: ensure_gemini_function_call_signatures preserves existing and fills missing
    let mut gem_payload = json!({
        "contents": [{
            "role": "model",
            "parts": [
                { "functionCall": { "name": "a", "args": {} } },
                { "functionCall": { "name": "b", "args": {} }, "thoughtSignature": "real_sig_123" }
            ]
        }]
    });
    crate::proxy::external::bridge::ensure_gemini_function_call_signatures(&mut gem_payload);
    assert_eq!(
        gem_payload["contents"][0]["parts"][0]["thoughtSignature"],
        crate::proxy::thinking_store::LEGACY_SENTINEL_SIGNATURE
    );
    assert_eq!(
        gem_payload["contents"][0]["parts"][1]["thoughtSignature"],
        "real_sig_123"
    );

    server_handle.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}
