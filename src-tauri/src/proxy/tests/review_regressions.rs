//! Offline regressions for the upstream beta.8 review. All identities are synthetic.
use crate::models::account::{ModelAccessMode, ModelAccessRule};
use crate::proxy::{
    pipeline::{budget, terminal},
    server::admin_parity_tests::build_test_app_state,
};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::post,
    Router,
};
use serde_json::json;
use std::{collections::HashSet, time::Duration};
use tower::ServiceExt;

fn seed_account(dir: &std::path::Path, id: &str, models: &[&str]) {
    let now = chrono::Utc::now().timestamp();
    let accounts = dir.join("accounts");
    std::fs::create_dir_all(&accounts).unwrap();
    let models: Vec<_> = models
        .iter()
        .map(|name| {
            json!({
                "name": name, "percentage": 80,
                "reset_time": chrono::DateTime::from_timestamp(now + 3600, 0).unwrap().to_rfc3339()
            })
        })
        .collect();
    std::fs::write(accounts.join(format!("{id}.json")), json!({
        "id": id, "email": format!("{id}@example.invalid"), "proxy_disabled": false,
        "token": {"access_token": "synthetic-access", "refresh_token": "synthetic-refresh",
            "expires_in": 86400, "expiry_timestamp": now + 86400, "project_id": "synthetic-project"},
        "quota": {"last_updated": now, "subscription_tier": "ULTRA", "models": models}
    }).to_string()).unwrap();
}

#[tokio::test]
async fn review_regressions_scoped_opus_aliases_use_only_authorized_quota() {
    let guard = crate::modules::config::TestDataDirGuard::new("review_scoped_opus");
    seed_account(&guard.dir, "allowed", &["claude-opus-4-6-thinking"]);
    seed_account(
        &guard.dir,
        "other",
        &["claude-opus-5-5-high", "claude-opus-4-7"],
    );
    let tm = crate::proxy::TokenManager::new(guard.dir.clone());
    tokio::time::timeout(Duration::from_secs(5), tm.load_accounts())
        .await
        .unwrap()
        .unwrap();
    let allowed = HashSet::from(["allowed".to_string()]);
    for target in ["auto:claude-opus", "auto:claude-opus-4-7"] {
        let mapping = tokio::sync::RwLock::new(std::collections::HashMap::from([(
            "review-alias".to_string(),
            target.to_string(),
        )]));
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            crate::proxy::common::model_gate::gate_inbound_model_scoped(
                Some("review-alias"),
                &mapping,
                &tm,
                Some(&allowed),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            result,
            crate::proxy::common::model_gate::ModelGate::Allow("claude-opus-4-6-thinking".into())
        );
        let empty = HashSet::new();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            crate::proxy::common::model_gate::gate_inbound_model_scoped(
                Some("review-alias"),
                &mapping,
                &tm,
                Some(&empty),
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            result,
            crate::proxy::common::model_gate::ModelGate::NoAvailableAccounts
        );
    }
}

#[tokio::test]
async fn review_regressions_real_protocol_entries_deny_final_model() {
    let guard = crate::modules::config::TestDataDirGuard::new("review_final_acl");
    crate::proxy::update_thinking_budget_config(Default::default());
    seed_account(
        &guard.dir,
        "allowed",
        &[
            "claude-opus-5-5-high",
            "claude-opus-5-5-medium",
            "gemini-3.1-flash-image",
        ],
    );
    let state = build_test_app_state(guard.dir.clone());
    state.security.write().await.auth_mode = crate::proxy::ProxyAuthMode::Strict;
    state
        .token_manager
        .register_image_scheduler(&state.image_scheduler);
    state.token_manager.load_accounts().await.unwrap();
    crate::modules::user_token_db::init_db().unwrap();
    let user = crate::modules::user_token_db::create_token(
        "review".into(),
        "never".into(),
        None,
        0,
        None,
        None,
        None,
        None,
        Some(ModelAccessRule {
            mode: ModelAccessMode::Deny,
            patterns: vec![
                "claude-opus-5-5-high".into(),
                "gemini-3.1-flash-image".into(),
            ],
        }),
    )
    .unwrap();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(crate::proxy::handlers::openai::handle_chat_completions),
        )
        .route(
            "/v1/responses",
            post(crate::proxy::handlers::openai::handle_completions),
        )
        .route(
            "/v1/messages",
            post(crate::proxy::handlers::claude::handle_messages),
        )
        .route(
            "/v1beta/models/:model",
            post(crate::proxy::handlers::gemini::handle_generate),
        )
        .route(
            "/v1/images/generations",
            post(crate::proxy::handlers::openai::handle_images_generations),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.security.clone(),
            crate::proxy::middleware::auth::auth_middleware,
        ))
        .layer(axum::middleware::from_fn(
            crate::proxy::stage_trace::stage_trace_middleware,
        ))
        .with_state(state.clone());
    let cases = [
        (
            "/v1/chat/completions",
            json!({"model":"claude-opus-5-5", "reasoning_effort":"high", "messages":[{"role":"user","content":"hello"}]}),
        ),
        (
            "/v1/responses",
            json!({"model":"claude-opus-5-5", "reasoning":{"effort":"high"}, "input":"hello"}),
        ),
        (
            "/v1/messages",
            json!({"model":"claude-opus-5-5", "max_tokens":128, "thinking":{"type":"adaptive"}, "output_config":{"effort":"high"}, "messages":[{"role":"user","content":"hello"}]}),
        ),
        (
            "/v1beta/models/claude-opus-5-5:generateContent",
            json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}],"generationConfig":{"thinkingConfig":{"thinkingLevel":"HIGH"}}}),
        ),
        (
            "/v1/images/generations",
            json!({"model":"gemini-3.1-flash-image-4k", "prompt":"hello"}),
        ),
    ];
    for (uri, body) in cases {
        let response = tokio::time::timeout(
            Duration::from_secs(5),
            app.clone().oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {}", user.token))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{uri}: authorization must finish without network or deadlock"))
        .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{uri}: {}",
            String::from_utf8_lossy(&bytes)
        );
        assert!(!state.token_manager.is_rate_limited("allowed", None).await);
    }
}

#[tokio::test]
async fn review_regressions_upstream_guard_survives_forks_and_blocks_counting() {
    let guard = crate::modules::config::TestDataDirGuard::new("review_transport_acl");
    let state = build_test_app_state(guard.dir.clone());
    let ctx = budget::RequestContext::new(budget::deadline_now());
    ctx.set_model_access(
        Some(ModelAccessRule {
            mode: ModelAccessMode::Deny,
            patterns: vec!["*high".into()],
        }),
        "bare-alias",
    );
    // This is the actual transport entry; denied calls must return before resolving a client.
    for (method, body) in [
        (
            "generateContent",
            json!({"model":"claude-opus-5-5-high","request":{}}),
        ),
        (
            "streamGenerateContent",
            json!({"model":"claude-opus-5-5-high","request":{}}),
        ),
        (
            "countTokens",
            json!({"request":{"model":"models/claude-opus-5-5-high"}}),
        ),
    ] {
        let upstream = state.upstream.clone();
        let child = ctx.fork();
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::spawn(async move {
                budget::scope(
                    child,
                    upstream.call_v1_internal(method, "synthetic", body, None, None),
                )
                .await
                .err()
                .unwrap()
            }),
        )
        .await
        .unwrap()
        .unwrap();
        let terminal = terminal::classify(&error).unwrap();
        assert_eq!(terminal, terminal::UpstreamTerminal::ModelAccess);
        let policy = terminal.disposition();
        assert_eq!(policy.status, StatusCode::FORBIDDEN);
        assert!(!policy.penalize_account && !policy.abandon_sticky_account && policy.stop_rotation);
    }
}
