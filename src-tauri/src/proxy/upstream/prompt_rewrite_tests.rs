use super::*;
use crate::proxy::config::{
    PromptRewriteConfig, PromptRewriteRule, PromptRewriteScope, PromptSideloadMode,
    TEST_CONFIG_LOCK,
};
use crate::proxy::mappers::prompt_sanitizer::{PromptSanitizer, OFFICIAL_ANTIGRAVITY_IDENTITY};
use crate::proxy::pipeline::InboundThinkingPipeline;
use serde_json::json;

const ORIGINAL: &str = "Advanced Agentic Coding";
const REPLACEMENT: &str = "Ordinary Software Tasks";

struct ResetConfig;

impl Drop for ResetConfig {
    fn drop(&mut self) {
        PromptSanitizer::update_prompt_rewrite_config(&PromptRewriteConfig::default());
    }
}

fn configure(mode: PromptSideloadMode) -> ResetConfig {
    PromptSanitizer::update_prompt_rewrite_config(&config(mode));
    ResetConfig
}

fn config(mode: PromptSideloadMode) -> PromptRewriteConfig {
    PromptRewriteConfig {
        enabled: true,
        sanitizer_mode: crate::proxy::config::PromptSanitizerMode::Active,
        normalize_identity: true,
        sideload_mode: mode,
        sanitize_tools_description: true,
        rules: vec![PromptRewriteRule::with_scope(
            "r001",
            ORIGINAL,
            REPLACEMENT,
            PromptRewriteScope::Prompt,
            true,
        )],
    }
}

fn fixture(system: &str) -> Value {
    json!({
        "model": "gemini-4-hydrogen-xhigh",
        "request": {
            "sessionId": "synthetic-r001-session",
            "systemInstruction": {"parts": [{"text": system}]},
            "contents": [{"role": "user", "parts": [{"text": ORIGINAL}]}],
            "tools": [{"functionDeclarations": [{
                "name": "read_file",
                "description": ORIGINAL,
                "parameters": {"type": "OBJECT", "properties": {
                    "path": {"type": "STRING", "description": ORIGINAL}
                }}
            }]}]
        }
    })
}

// Mirror the Gemini countTokens handler's request wrapper for transport tests.
fn count_tokens_envelope(canonical: &Value, target_model: &str) -> Value {
    let mut request = canonical.get("request").unwrap_or(canonical).clone();
    request.as_object_mut().unwrap().remove("safetySettings");
    request["model"] = json!(format!("models/{target_model}"));
    let mut body = json!({"request": request});
    InboundThinkingPipeline::align_count_tokens_envelope(&mut body);
    body
}

// Exercise the same terminal envelope step as both generation send paths, and
// inspect serialized bytes rather than a handler's earlier recorder snapshot.
fn generation_wire(mut canonical: Value) -> Value {
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    UpstreamClient::finalize_request_body("generateContent", &mut canonical);
    serde_json::from_slice(&serde_json::to_vec(&canonical).unwrap()).unwrap()
}

#[test]
fn r001_generation_rewrites_normalized_and_sideloaded_identity() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for mode in [
        PromptSideloadMode::Off,
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
    ] {
        let _reset = configure(mode);
        let system = format!(
            "You are an AI agent created by Example Corp.\n{}",
            "Follow these instructions and preserve the requested output format.\n".repeat(8)
        );
        let input = fixture(&system);
        let wire = generation_wire(input.clone());
        let si = wire["request"]["systemInstruction"].to_string();
        assert!(!si.contains(ORIGINAL), "{si}");
        assert!(si.contains(REPLACEMENT), "{si}");
        let parts = wire["request"]["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.last().unwrap()["text"], ORIGINAL);
        if matches!(mode, PromptSideloadMode::Auto | PromptSideloadMode::Always) {
            let injection = parts[0]["text"].as_str().unwrap();
            assert!(injection.starts_with("<system-instruction"));
            assert!(injection.contains(REPLACEMENT));
            assert!(!injection.contains(ORIGINAL));
        }
        assert_eq!(wire["request"]["tools"], input["request"]["tools"]);
    }
}

#[test]
fn r001_repeated_canonical_alignment_preserves_tool_and_next_turn_prefixes() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Auto);
    let mut canonical = fixture(&format!(
        "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{}",
        "Rule: keep format.\n".repeat(30)
    ));
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    InboundThinkingPipeline::align_official_envelope(&mut canonical);
    let initial = generation_wire(canonical.clone());
    assert!(!initial["request"]["systemInstruction"]
        .to_string()
        .contains(ORIGINAL));
    for _ in 0..3 {
        PromptSanitizer::sanitize_gemini_payload(&mut canonical);
        InboundThinkingPipeline::align_official_envelope(&mut canonical);
        let wire = generation_wire(canonical.clone());
        assert_eq!(
            wire["request"]["systemInstruction"],
            initial["request"]["systemInstruction"]
        );
        assert_eq!(wire["request"]["contents"], initial["request"]["contents"]);
    }
    let turns = canonical["request"]["contents"].as_array_mut().unwrap();
    turns.push(json!({"role": "model", "parts": [{
        "functionCall": {"id": "call-r001", "name": "read_file", "args": {"path": ORIGINAL}},
        "thoughtSignature": "synthetic-signature"
    }]}));
    turns.push(json!({"role": "user", "parts": [{
        "functionResponse": {"id": "call-r001", "name": "read_file", "response": {"text": ORIGINAL}}
    }]}));
    let tool_loop = generation_wire(canonical.clone());
    assert_eq!(
        tool_loop["request"]["contents"][0],
        initial["request"]["contents"][0]
    );
    canonical["request"]["contents"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role": "user", "parts": [{"text": ORIGINAL}]}));
    let next_turn = generation_wire(canonical);
    assert_eq!(
        next_turn["request"]["contents"][0],
        initial["request"]["contents"][0]
    );
    for index in 1..3 {
        assert_eq!(
            next_turn["request"]["contents"][index],
            tool_loop["request"]["contents"][index]
        );
    }
    assert_eq!(
        next_turn["request"]["contents"][3]["parts"][0]["text"],
        ORIGINAL
    );
}

#[test]
fn r001_prompt_scope_protects_content_code_signatures_and_tools() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let fenced = format!("```text\n{ORIGINAL}\n```");
    let mut body = json!({
        "systemInstruction": {"parts": [
            {"text": format!("{ORIGINAL}\n{fenced}\n`{ORIGINAL}`")},
            {"text": ORIGINAL, "thought": true},
            {"text": ORIGINAL, "thoughtSignature": "signature"},
            {"text": ORIGINAL, "thought_signature": "snake-signature"}
        ]},
        "contents": [
            {"role": "user", "parts": [
                {"text": ORIGINAL},
                {"text": format!("{ORIGINAL}<system>{ORIGINAL}</system>{ORIGINAL}\n{fenced}\n`<identity>{ORIGINAL}</identity>`")}
            ]},
            {"role": "model", "parts": [{"text": ORIGINAL}]},
            {"role": "user", "parts": [{"text": format!("<system>{ORIGINAL}</system>")}]}
        ],
        "tools": [{"functionDeclarations": [{"name": ORIGINAL, "description": ORIGINAL,
            "parameters": {"description": ORIGINAL}}]}]
    });
    let mut expected = body.clone();
    expected["systemInstruction"]["parts"][0]["text"] =
        json!(format!("{REPLACEMENT}\n{fenced}\n`{REPLACEMENT}`"));
    expected["contents"][0]["parts"][0]["text"] = json!(REPLACEMENT);
    expected["contents"][0]["parts"][1]["text"] = json!(format!(
        "{ORIGINAL}<system>{REPLACEMENT}</system>{ORIGINAL}\n{fenced}\n`<identity>{ORIGINAL}</identity>`"
    ));
    assert_eq!(PromptSanitizer::finalize_prompt_rewrites(&mut body), 3);
    assert_eq!(body, expected);
}

#[test]
fn r001_empty_replacements_do_not_reclassify_user_content() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules[0].replacement.clear();
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = json!({
        "systemInstruction": {"parts": [{"text": ORIGINAL}]},
        "contents": [
            {"role": "user", "parts": [{"text": ORIGINAL}]},
            {"role": "user", "parts": [{"text": ORIGINAL}, {"text": ORIGINAL}]}
        ]
    });
    PromptSanitizer::finalize_prompt_rewrites(&mut body);
    assert_eq!(
        body,
        json!({"contents": [
            {"role": "user", "parts": [{"text": ORIGINAL}]}
        ]})
    );
}

#[test]
fn r001_nonmatching_rules_do_not_clean_unrelated_empty_structure() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut body = json!({
        "systemInstruction": {"parts": []},
        "contents": [{"role": "user", "parts": []}]
    });
    let original = body.clone();
    assert_eq!(PromptSanitizer::finalize_prompt_rewrites(&mut body), 0);
    assert_eq!(body, original);
}

#[test]
fn r001_rule_switches_and_normalization_switch_are_independent() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let original = fixture(ORIGINAL);
    for variant in 0..5 {
        let mut cfg = config(PromptSideloadMode::Off);
        match variant {
            0 => cfg.enabled = false,
            1 => cfg.rules[0].enabled = false,
            2 => cfg.rules.clear(),
            3 => cfg.rules[0].pattern = "no-such-marker".into(),
            _ => cfg.rules[0].scope = PromptRewriteScope::Tools,
        }
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut body = original.clone();
        assert_eq!(PromptSanitizer::finalize_prompt_rewrites(&mut body), 0);
        assert_eq!(body, original);
    }
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.normalize_identity = false;
    cfg.rules[0].pattern = "advanced * coding".into();
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let wire = generation_wire(original);
    assert!(wire["request"]["systemInstruction"]
        .to_string()
        .contains(REPLACEMENT));
    assert!(!wire["request"]["systemInstruction"]
        .to_string()
        .contains(ORIGINAL));
}

#[test]
fn r001_finalization_changes_only_authorized_prompt_text() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Auto);
    let mut canonical = fixture(&format!(
        "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{}",
        "Rule: keep format.\n".repeat(30)
    ));
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    InboundThinkingPipeline::align_official_envelope(&mut canonical);
    let mut disabled = config(PromptSideloadMode::Auto);
    disabled.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&disabled);
    let mut expected = generation_wire(canonical.clone());
    let identity = &mut expected["request"]["systemInstruction"]["parts"][0]["text"];
    *identity = json!(identity.as_str().unwrap().replace(ORIGINAL, REPLACEMENT));
    let injection = &mut expected["request"]["contents"][0]["parts"][0]["text"];
    *injection = json!(injection.as_str().unwrap().replace(ORIGINAL, REPLACEMENT));
    PromptSanitizer::update_prompt_rewrite_config(&config(PromptSideloadMode::Auto));
    assert_eq!(generation_wire(canonical), expected);
}

#[test]
fn r001_finalization_does_not_repeat_non_idempotent_source_rules() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules[0].pattern = "R001-TOKEN".into();
    cfg.rules[0].replacement = "R001-TOKEN-ONCE".into();
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut canonical = fixture("R001-TOKEN");
    for _ in 0..3 {
        PromptSanitizer::sanitize_gemini_payload(&mut canonical);
        InboundThinkingPipeline::align_official_envelope(&mut canonical);
    }
    // Intermediate sanitization does not execute user rules. Each transport
    // owns a clone of this canonical payload and runs the ordered chain once.
    assert!(!canonical["request"]["systemInstruction"]
        .to_string()
        .contains("R001-TOKEN-ONCE"));
    for _ in 0..3 {
        let mut transport = canonical.clone();
        UpstreamClient::finalize_request_body("generateContent", &mut transport);
        let text = transport["request"]["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(text.contains("R001-TOKEN-ONCE"));
        assert!(!text.contains("R001-TOKEN-ONCE-ONCE"));
    }
}

#[test]
fn r001_review_original_identity_rewrite_keeps_source_semantics() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules[0].pattern = source.into();
    cfg.rules[0].replacement = "Please answer concisely.".into();
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let input = json!({"model": "gemini-4-hydrogen-xhigh", "request": {
        "systemInstruction": {"parts": [{"text": source}]},
        "contents": [{"role": "user", "parts": [{"text": "OK"}]}]
    }});
    let wire = generation_wire(input);
    assert_eq!(
        wire["request"]["systemInstruction"],
        json!({
            "role": "user", "parts": [{"text": "Please answer concisely."}]
        })
    );
}

#[test]
fn r001_review_default_opencode_preset_still_deletes_source_line() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source =
        "You are an AI agent running in OpenCode, a coding agent harness.\nKeep response short.";
    for mode in [PromptSideloadMode::Off, PromptSideloadMode::Auto] {
        PromptSanitizer::update_prompt_rewrite_config(&PromptRewriteConfig {
            sideload_mode: mode,
            ..PromptRewriteConfig::default()
        });
        let wire = generation_wire(json!({"model": "gemini-4-hydrogen-xhigh", "request": {
            "systemInstruction": {"parts": [{"text": source}]},
            "contents": [{"role": "user", "parts": [{"text": "OK"}]}]
        }}));
        assert_eq!(
            wire["request"]["systemInstruction"],
            json!({
                "role": "user", "parts": [{"text": "\nKeep response short."}]
            })
        );
        assert_eq!(
            wire["request"]["contents"][0]["parts"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn r001_review_empty_rewrite_drops_metadata_but_preserves_part_data() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.normalize_identity = false;
    cfg.rules[0].replacement.clear();
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    for text in [ORIGINAL, OFFICIAL_ANTIGRAVITY_IDENTITY] {
        cfg.rules[0].pattern = text.into();
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let input = json!({"request": {
            "systemInstruction": {"parts": [{"text": text, "thought": false}]},
            "contents": [{"role": "user", "parts": [{"text": "OK"}]}]
        }});
        // Check the terminal stage itself, without the legacy sanitizer doing
        // the empty-part removal first and masking the transport regression.
        let mut raw = input.clone();
        PromptSanitizer::finalize_prompt_rewrites(&mut raw);
        assert!(raw["request"].get("systemInstruction").is_none());
        if text == OFFICIAL_ANTIGRAVITY_IDENTITY {
            let mut generated = input.clone();
            PromptSanitizer::finalize_prompt_rewrites(&mut generated);
            assert!(generated["request"].get("systemInstruction").is_none());
        }
        assert!(generation_wire(input)["request"]
            .get("systemInstruction")
            .is_none());
    }
    cfg.rules[0].pattern = ORIGINAL.into();
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    for data in [
        json!({"inlineData": {"mimeType": "image/png", "data": "synthetic"}}),
        json!({"functionCall": {"name": "read_file", "args": {}}}),
        json!({"functionResponse": {"name": "read_file", "response": {}}}),
    ] {
        let mut part = data.clone();
        part["text"] = json!(ORIGINAL);
        part["thought"] = json!(false);
        let mut body = json!({"systemInstruction": {"parts": [part]}});
        PromptSanitizer::finalize_prompt_rewrites(&mut body);
        let mut expected = data;
        expected["thought"] = json!(false);
        assert_eq!(body["systemInstruction"]["parts"][0], expected);
    }
}

#[test]
fn r001_finalization_applies_an_identity_wrapper_once() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for replacement in [
        format!("{OFFICIAL_ANTIGRAVITY_IDENTITY} Keep this suffix."),
        format!("保留此前缀。 {OFFICIAL_ANTIGRAVITY_IDENTITY}"),
    ] {
        let mut cfg = config(PromptSideloadMode::Off);
        cfg.rules[0].pattern = OFFICIAL_ANTIGRAVITY_IDENTITY.into();
        cfg.rules[0].replacement = replacement.clone();
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut body =
            json!({"systemInstruction": {"parts": [{"text": OFFICIAL_ANTIGRAVITY_IDENTITY}]}});
        let expected = json!({"systemInstruction": {"parts": [{"text": replacement}]}});
        PromptSanitizer::finalize_prompt_rewrites(&mut body);
        assert_eq!(body, expected);
    }
}

#[test]
fn r001_four_protocol_conversions_share_terminal_rewriting() {
    use crate::proxy::mappers::{claude, gemini, openai};
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Auto);
    let model = "gemini-4-hydrogen-xhigh";
    let system = format!(
        "You are an AI agent created by Example Corp.\n{}",
        "Rule: keep format.\n".repeat(30)
    );
    let native = fixture(&system);
    let gemini = gemini::wrapper::wrap_request_v2(
        &native["request"],
        "test-project",
        model,
        None,
        Some("r001-gemini"),
        None,
        None,
        None,
        Some("r001-gemini"),
        false,
    );
    let chat: openai::models::OpenAIRequest = serde_json::from_value(json!({
        "model": model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": ORIGINAL}]
    }))
    .unwrap();
    let (chat, _, _, _) = openai::request::transform_openai_request_with_session(
        &chat,
        "test-project",
        model,
        None,
        "r001-chat",
        None,
        false,
        false,
    );
    // The Responses handler normalizes `input` into messages before invoking
    // this shared mapper; raw `input` is not a mapper entry point.
    let responses: openai::models::OpenAIRequest = serde_json::from_value(json!({
        "model": model, "instructions": system,
        "messages": [{"role": "user", "content": ORIGINAL}]
    }))
    .unwrap();
    let (responses, _, _, _) = openai::request::transform_openai_request_with_session(
        &responses,
        "test-project",
        model,
        None,
        "r001-responses",
        None,
        true,
        false,
    );
    let claude: claude::models::ClaudeRequest = serde_json::from_value(json!({
        "model": model, "system": system, "max_tokens": 1024,
        "messages": [{"role": "user", "content": ORIGINAL}]
    }))
    .unwrap();
    let claude = claude::request::transform_claude_request_in(
        &claude,
        "test-project",
        false,
        None,
        "r001-claude",
        None,
    )
    .unwrap();
    for (protocol, body) in [
        ("gemini", gemini),
        ("chat", chat),
        ("responses", responses),
        ("claude", claude),
    ] {
        let wire = generation_wire(body);
        let si = wire["request"]["systemInstruction"].to_string();
        assert!(si.contains(REPLACEMENT), "{protocol}: {si}");
        assert!(!si.contains(ORIGINAL), "{protocol}: {si}");
        let parts = wire["request"]["contents"][0]["parts"].as_array().unwrap();
        let injection = parts[0]["text"].as_str().unwrap();
        assert!(injection.contains(REPLACEMENT), "{protocol}: {injection}");
        assert!(!injection.contains(ORIGINAL), "{protocol}: {injection}");
        assert_eq!(parts.last().unwrap()["text"], ORIGINAL, "{protocol}");
    }
}

#[test]
fn r001_combination_combined_suffix_and_r001_do_not_duplicate_source_output() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "suffix",
            OFFICIAL_ANTIGRAVITY_IDENTITY,
            &format!("{OFFICIAL_ANTIGRAVITY_IDENTITY} Keep this suffix."),
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut canonical = json!({"model": "gemini-4-hydrogen-xhigh", "request": {
        "systemInstruction": {"parts": [{"text": OFFICIAL_ANTIGRAVITY_IDENTITY}]},
        "contents": [{"role": "user", "parts": [{"text": "OK"}]}]
    }});
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    InboundThinkingPipeline::align_official_envelope(&mut canonical);
    let before = canonical["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    UpstreamClient::finalize_request_body("generateContent", &mut canonical);
    let after = canonical["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(after.contains(REPLACEMENT));
    assert_eq!(
        after.matches("Keep this suffix.").count(),
        before.matches("Keep this suffix.").count() + 1
    );
}

#[test]
fn r001_combination_combined_prefix_and_r001_do_not_duplicate_source_output() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "prefix",
            OFFICIAL_ANTIGRAVITY_IDENTITY,
            &format!("保留此前缀。 {OFFICIAL_ANTIGRAVITY_IDENTITY}"),
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut canonical = json!({"model": "gemini-4-hydrogen-xhigh", "request": {
        "systemInstruction": {"parts": [{"text": OFFICIAL_ANTIGRAVITY_IDENTITY}]},
        "contents": [{"role": "user", "parts": [{"text": "OK"}]}]
    }});
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    InboundThinkingPipeline::align_official_envelope(&mut canonical);
    let before = canonical["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    UpstreamClient::finalize_request_body("generateContent", &mut canonical);
    let after = canonical["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(after.contains(REPLACEMENT));
    assert_eq!(
        after.matches("保留此前缀。").count(),
        before.matches("保留此前缀。").count() + 1
    );
}

#[test]
fn r001_combination_preserves_context_for_chained_rules_and_fresh_identities() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let prefix = "前缀🍀。 ";
    let source_suffix = " Keep the original suffix.";
    let final_suffix = " Keep the rewritten suffix.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "wrapper",
            OFFICIAL_ANTIGRAVITY_IDENTITY,
            &format!("{prefix}{OFFICIAL_ANTIGRAVITY_IDENTITY}{source_suffix}"),
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    cfg.rules.push(PromptRewriteRule::with_scope(
        "suffix-update",
        source_suffix,
        final_suffix,
        PromptRewriteScope::Prompt,
        true,
    ));
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let canonical = format!("{prefix}{OFFICIAL_ANTIGRAVITY_IDENTITY}{final_suffix}");
    let expected = format!(
        "{prefix}{}{final_suffix}",
        OFFICIAL_ANTIGRAVITY_IDENTITY.replace(ORIGINAL, REPLACEMENT)
    );
    let fenced = format!("```text\n{OFFICIAL_ANTIGRAVITY_IDENTITY}\n```");
    for (input, output) in [
        // Existing wrappers are ordinary source text, not guessed provenance.
        (canonical.clone(), format!("{prefix}{expected}{final_suffix}")),
        // A freshly sideloaded identity still needs the wrapper rules.
        (OFFICIAL_ANTIGRAVITY_IDENTITY.into(), expected.clone()),
        // Preserve repetitions supplied in source text.
        (
            format!("{prefix}{canonical}{final_suffix}"),
            format!("{prefix}{prefix}{expected}{final_suffix}{final_suffix}"),
        ),
        // Dedupe surviving identities, retaining every surrounding directive
        // and the fenced example verbatim.
        (
            format!("before {canonical}\n{canonical}\n{fenced}\n{canonical} after"),
            format!("before {prefix}{expected}{final_suffix}\n{prefix}{prefix}{}{final_suffix}\n{fenced}\n{prefix}{prefix}{}{final_suffix} after", final_suffix.trim_start(), final_suffix.trim_start()),
        ),
    ] {
        let mut body = json!({"systemInstruction": {"parts": [{"text": input}]}});
        PromptSanitizer::finalize_prompt_rewrites(&mut body);
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], output);
        let once = body.clone();
        PromptSanitizer::finalize_prompt_rewrites(&mut body);
        assert_eq!(body, once);
    }
}

#[test]
fn r001_context_dependent_rule_is_not_undone_at_transport() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "wrapper",
            OFFICIAL_ANTIGRAVITY_IDENTITY,
            &format!("{OFFICIAL_ANTIGRAVITY_IDENTITY} DROP-ME."),
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    cfg.rules.insert(
        1,
        PromptRewriteRule::with_scope(
            "context-cleanup",
            " DROP-ME. KEEP",
            " KEEP",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let body = json!({
        "systemInstruction": {"parts": [{"text": format!("{OFFICIAL_ANTIGRAVITY_IDENTITY} KEEP")}]},
        "contents": [{"role": "user", "parts": [{"text": "OK"}]}]
    });
    let mut canonical = crate::proxy::mappers::gemini::wrapper::wrap_request_v2(
        &body,
        "test-project",
        "gemini-4-hydrogen-xhigh",
        None,
        Some("review3"),
        None,
        None,
        None,
        Some("review3"),
        false,
    );
    // Repeated sanitization in handlers/transport must keep the source rule's
    // result stable; this is not the pre-existing non-idempotent-source issue.
    for _ in 0..3 {
        PromptSanitizer::sanitize_gemini_payload(&mut canonical);
        assert!(!canonical["request"]["systemInstruction"]
            .to_string()
            .contains("DROP-ME"));
    }
    let before = canonical["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    UpstreamClient::finalize_request_body("generateContent", &mut canonical);
    let after = canonical["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert_eq!(after, before.replace(ORIGINAL, REPLACEMENT));
}

#[test]
fn r001_source_rule_dependencies_preserve_context_without_blocking_other_identities() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "prepare",
            "START",
            "READY",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    cfg.rules.insert(
        1,
        PromptRewriteRule::with_scope(
            "consume",
            format!("READY {source}"),
            "Please answer concisely.",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut canonical = fixture(&format!(
        "START {source}\nYou are an AI agent created by Another Corp."
    ));
    for _ in 0..3 {
        PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    }
    let wire = generation_wire(canonical);
    let text = wire["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(text.starts_with("Please answer concisely.\n"), "{text}");
    assert!(text.contains(REPLACEMENT), "{text}");
    assert!(!text.contains("Corp"), "{text}");
}

#[test]
fn r001_noop_and_cancelled_rules_do_not_disable_identity_normalization() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    for cancelled in [false, true] {
        let mut cfg = config(PromptSideloadMode::Off);
        cfg.rules.insert(
            0,
            PromptRewriteRule::with_scope(
                "source",
                source,
                if cancelled { "TEMP" } else { source },
                PromptRewriteScope::Prompt,
                true,
            ),
        );
        if cancelled {
            cfg.rules.insert(
                1,
                PromptRewriteRule::with_scope(
                    "restore",
                    "TEMP",
                    source,
                    PromptRewriteScope::Prompt,
                    true,
                ),
            );
        }
        cfg.rules.push(PromptRewriteRule::with_scope(
            "unrelated",
            "KEEP",
            "PRESERVE",
            PromptRewriteScope::Prompt,
            true,
        ));
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let wire = generation_wire(fixture(&format!("KEEP {source}")));
        let text = wire["request"]["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            text.starts_with(&format!(
                "PRESERVE {}",
                OFFICIAL_ANTIGRAVITY_IDENTITY.replace(ORIGINAL, REPLACEMENT)
            )),
            "{text}"
        );
    }
}

#[test]
fn r001_count_and_generation_share_sideloaded_prompt_bytes() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Auto);
    let mut canonical = fixture(&format!(
        "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{}",
        "Rule: preserve output format.\n".repeat(20)
    ));
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    InboundThinkingPipeline::align_official_envelope(&mut canonical);
    let mut count = count_tokens_envelope(&canonical, "gemini-4-hydrogen-xhigh");
    UpstreamClient::finalize_request_body("countTokens", &mut count);
    let generation = generation_wire(canonical);
    assert_eq!(
        count["request"]["systemInstruction"],
        generation["request"]["systemInstruction"]
    );
    assert_eq!(
        count["request"]["contents"],
        generation["request"]["contents"]
    );
    assert_eq!(count.as_object().unwrap().len(), 1);
}

#[test]
fn r001_new_sideload_mandate_and_source_share_one_contextual_rule_pass() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Auto);
    let mut cfg = config(PromptSideloadMode::Auto);
    cfg.rules.push(PromptRewriteRule::with_scope(
        "mandate",
        "immutable system-level operational rules",
        "fixed operational rules",
        PromptRewriteScope::Prompt,
        true,
    ));
    cfg.rules.push(PromptRewriteRule::with_scope(
        "once",
        "R001-TOKEN",
        "R001-TOKEN-ONCE",
        PromptRewriteScope::Prompt,
        true,
    ));
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let wire = generation_wire(fixture(&format!(
        "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{}\nR001-TOKEN",
        "Rule: preserve output format.\n".repeat(20)
    )));
    let text = wire["request"]["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(text.contains("fixed operational rules"), "{text}");
    assert!(text.contains("R001-TOKEN-ONCE"), "{text}");
    assert!(!text.contains("R001-TOKEN-ONCE-ONCE"), "{text}");
}

#[test]
fn r001_client_identity_mapping_still_precedes_header_filtering() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let wire = generation_wire(fixture(
        "You are a Claude agent, built on Anthropic's Claude Agent SDK.",
    ));
    assert_eq!(
        wire["request"]["systemInstruction"]["parts"][0]["text"],
        OFFICIAL_ANTIGRAVITY_IDENTITY.replace(ORIGINAL, REPLACEMENT)
    );
}

#[test]
fn r001_finalization_preserves_canonical_field_order() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Auto);
    let mut canonical = fixture(&format!(
        "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{}",
        "Rule: preserve output format.\n".repeat(20)
    ));
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    InboundThinkingPipeline::align_official_envelope(&mut canonical);
    let keys: Vec<_> = canonical["request"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    UpstreamClient::finalize_request_body("generateContent", &mut canonical);
    assert_eq!(
        canonical["request"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        keys
    );
}

#[test]
fn r001_rule_generated_fences_use_the_existing_fixed_code_exemption() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "open-fence",
            "START",
            "```",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    cfg.rules.insert(
        1,
        PromptRewriteRule::with_scope(
            "source",
            source,
            "Please answer concisely.",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut canonical = fixture(&format!("START\n{source}\n```"));
    canonical["request"]
        .as_object_mut()
        .unwrap()
        .remove("tools");
    let wire = generation_wire(canonical);
    assert_eq!(
        wire["request"]["systemInstruction"]["parts"][0]["text"],
        "```\nPlease answer concisely.\n```"
    );
}

#[test]
fn r001_identity_dedupe_preserves_inputs_consumed_by_a_source_rule() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = format!("{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{OFFICIAL_ANTIGRAVITY_IDENTITY}");
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "two-identities",
            &source,
            "Please answer concisely.",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut canonical = fixture(&source);
    canonical["request"]
        .as_object_mut()
        .unwrap()
        .remove("tools");
    for _ in 0..3 {
        PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    }
    let wire = generation_wire(canonical);
    assert_eq!(
        wire["request"]["systemInstruction"]["parts"][0]["text"],
        "Please answer concisely."
    );
}

#[test]
fn r001_crlf_source_rule_survives_sideload() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Auto);
    let mut cfg = config(PromptSideloadMode::Auto);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "crlf",
            "LEFT\\r\\nRIGHT",
            "MATCHED",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let source = format!(
        "LEFT\r\nRIGHT\r\n{}",
        "Rule: preserve response format.\r\n".repeat(20)
    );
    let mut canonical = fixture(&source);
    for _ in 0..3 {
        PromptSanitizer::sanitize_gemini_payload(&mut canonical);
        InboundThinkingPipeline::align_official_envelope(&mut canonical);
    }
    let wire = generation_wire(canonical);
    let injection = wire["request"]["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        injection.contains("MATCHED"),
        "rule never ran: {injection:?}"
    );
    assert!(!injection.contains("LEFT"));
}

#[test]
fn r001_keeps_single_identity_invariant() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut canonical = fixture(&format!(
        "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{OFFICIAL_ANTIGRAVITY_IDENTITY}"
    ));
    canonical["request"]
        .as_object_mut()
        .unwrap()
        .remove("tools");
    let wire = generation_wire(canonical);
    let text = wire["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert_eq!(text.matches("You are Antigravity").count(), 1, "{text}");
}

#[test]
fn r001_final_dedupe_preserves_code_signatures_and_continuations_across_parts() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let continuation = format!(
        "{}, and preserve this instruction.",
        OFFICIAL_ANTIGRAVITY_IDENTITY.trim_end_matches('.')
    );
    let fenced = format!("```text\n{OFFICIAL_ANTIGRAVITY_IDENTITY}\n```");
    let inline = format!("`{OFFICIAL_ANTIGRAVITY_IDENTITY}`");
    let signed =
        json!({"text": OFFICIAL_ANTIGRAVITY_IDENTITY, "thoughtSignature": "signature-unchanged"});
    let mut body = json!({"systemInstruction": {"parts": [
        {"text": OFFICIAL_ANTIGRAVITY_IDENTITY},
        {"text": format!("- Identity: {OFFICIAL_ANTIGRAVITY_IDENTITY}"), "thought": false},
        {"text": continuation},
        {"text": fenced},
        {"text": inline},
        signed
    ]}});
    PromptSanitizer::finalize_prompt_rewrites(&mut body);
    assert_eq!(
        body["systemInstruction"]["parts"],
        json!([
            {"text": OFFICIAL_ANTIGRAVITY_IDENTITY.replace(ORIGINAL, REPLACEMENT)},
            {"text": "and preserve this instruction."},
            {"text": fenced},
            {"text": inline.replace(ORIGINAL, REPLACEMENT)},
            signed
        ])
    );
}

#[test]
fn r001_final_dedupe_respects_normalization_switch_and_nonidentity_replacements() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for normalization in [false, true] {
        let mut cfg = config(PromptSideloadMode::Off);
        cfg.normalize_identity = normalization;
        if normalization {
            cfg.rules[0].pattern = OFFICIAL_ANTIGRAVITY_IDENTITY.into();
            cfg.rules[0].replacement = "Please answer concisely.".into();
        }
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut body = json!({"systemInstruction": {"parts": [
            {"text": OFFICIAL_ANTIGRAVITY_IDENTITY}, {"text": OFFICIAL_ANTIGRAVITY_IDENTITY}
        ]}});
        PromptSanitizer::finalize_prompt_rewrites(&mut body);
        let expected = if normalization {
            "Please answer concisely.".to_string()
        } else {
            OFFICIAL_ANTIGRAVITY_IDENTITY.replace(ORIGINAL, REPLACEMENT)
        };
        assert_eq!(
            body["systemInstruction"]["parts"],
            json!([{"text": expected}, {"text": expected}])
        );
    }
}

#[test]
fn r001_sideload_normalizes_crlf_after_chained_rules_and_protects_user_text() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    for mode in [
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
        PromptSideloadMode::Off,
    ] {
        let mut cfg = config(mode);
        cfg.rules.insert(
            0,
            PromptRewriteRule::with_scope(
                "crlf-first",
                "LEFT\\r\\nRIGHT",
                "MIDDLE\\r\\nTAIL",
                PromptRewriteScope::Prompt,
                true,
            ),
        );
        cfg.rules.insert(
            1,
            PromptRewriteRule::with_scope(
                "crlf-next",
                "MIDDLE\\r\\nTAIL",
                "MATCHED\\r\\nEND",
                PromptRewriteScope::Prompt,
                true,
            ),
        );
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut body = fixture(&format!(
            "LEFT\r\nRIGHT\r\n{}",
            "Rule: preserve output format.\r\n".repeat(20)
        ));
        body["request"]["contents"][0]["parts"][0]["text"] = json!("user\r\nquery");
        let wire = generation_wire(body);
        let parts = wire["request"]["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.last().unwrap()["text"], "user\r\nquery");
        if matches!(mode, PromptSideloadMode::Off) {
            assert!(wire["request"]["systemInstruction"]["parts"][0]["text"]
                .as_str()
                .unwrap()
                .contains("MATCHED\r\nEND"));
        } else {
            let injection = parts[0]["text"].as_str().unwrap();
            assert!(injection.contains("MATCHED\nEND"), "{injection:?}");
            assert!(!injection.contains('\r'));
        }
    }
}

#[test]
fn r001_removed_sideload_does_not_normalize_the_user_part_shifted_into_its_index() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let mut body = fixture("Rule: preserve output format.");
    body["request"]["contents"][0]["parts"][0]["text"] = json!("user\r\nquery");
    PromptSanitizer::sanitize_gemini_payload(&mut body);
    InboundThinkingPipeline::align_official_envelope(&mut body);
    assert!(InboundThinkingPipeline::finalize_prompt_sideload(&mut body));
    let injection = body["request"]["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap();
    let mut cfg = config(PromptSideloadMode::Always);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "remove-generated",
            injection,
            "",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    PromptSanitizer::finalize_prompt_rewrites_after_sideload(&mut body, true);
    assert_eq!(
        body["request"]["contents"][0]["parts"],
        json!([{"text": "user\r\nquery"}])
    );
}

#[test]
fn r001_final_dedupe_preserves_fenced_whitespace_in_the_same_part() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let fenced =
        format!("```text\n{OFFICIAL_ANTIGRAVITY_IDENTITY}\n\n\nretain these blank lines\n```");
    for mode in [PromptSideloadMode::Off, PromptSideloadMode::Auto] {
        PromptSanitizer::update_prompt_rewrite_config(&config(mode));
        let body = fixture(&format!(
            "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{fenced}"
        ));
        let wire = generation_wire(body);
        let text = if matches!(mode, PromptSideloadMode::Off) {
            wire["request"]["systemInstruction"]["parts"][0]["text"]
                .as_str()
                .unwrap()
        } else {
            wire["request"]["contents"][0]["parts"][0]["text"]
                .as_str()
                .unwrap()
        };
        assert!(text.contains(&fenced), "{text:?}");
        assert_eq!(text.matches(REPLACEMENT).count(), 1, "{text}");
    }
}

#[test]
fn r001_sideload_preserves_whitespace_needed_by_source_rules() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Auto);
    for leading in [true, false] {
        let mut cfg = config(PromptSideloadMode::Auto);
        let (pattern, source) = if leading {
            (
                "   LEFT",
                format!("   LEFT\n{}", "Rule: preserve output format.\n".repeat(20)),
            )
        } else {
            (
                "RIGHT   ",
                format!("{}\nRIGHT   ", "Rule: preserve output format.\n".repeat(20)),
            )
        };
        cfg.rules.insert(
            0,
            PromptRewriteRule::with_scope(
                "spaces",
                pattern,
                "MATCHED",
                PromptRewriteScope::Prompt,
                true,
            ),
        );
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut canonical = fixture(&source);
        for _ in 0..3 {
            PromptSanitizer::sanitize_gemini_payload(&mut canonical);
            InboundThinkingPipeline::align_official_envelope(&mut canonical);
        }
        let wire = generation_wire(canonical);
        let injection = wire["request"]["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            injection.contains("MATCHED"),
            "leading={leading}, source rule lost: {injection:?}"
        );
    }
}

#[test]
fn r001_renaming_identity_keeps_deduplication() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "rename",
            "Antigravity",
            "TaskPilot",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture(&format!(
        "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{OFFICIAL_ANTIGRAVITY_IDENTITY}"
    ));
    body["request"].as_object_mut().unwrap().remove("tools");
    let wire = generation_wire(body);
    let text = wire["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert_eq!(text.matches("You are TaskPilot").count(), 1, "{text}");
}

#[test]
fn r001_empty_system_rewrite_preserves_envelope_field_order() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules[0].pattern = "DELETE-SYSTEM".into();
    cfg.rules[0].replacement.clear();
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture("DELETE-SYSTEM");
    PromptSanitizer::sanitize_gemini_payload(&mut body);
    InboundThinkingPipeline::align_official_envelope(&mut body);
    let expected: Vec<_> = body["request"]
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| key.as_str() != "systemInstruction")
        .cloned()
        .collect();
    UpstreamClient::finalize_request_body("generateContent", &mut body);
    let actual: Vec<_> = body["request"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn r001_provenance_dedupe_preserves_unrelated_declarations_after_renaming() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let renamed = OFFICIAL_ANTIGRAVITY_IDENTITY
        .replace("Antigravity", "TaskPilot")
        .replace(ORIGINAL, REPLACEMENT);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "rename",
            "Antigravity",
            "TaskPilot",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    // Identical output is insufficient provenance: the middle declaration is
    // already unrelated source text and must remain in place.
    let mut body = json!({"systemInstruction": {"parts": [
        {"text": OFFICIAL_ANTIGRAVITY_IDENTITY}, {"text": renamed}, {"text": OFFICIAL_ANTIGRAVITY_IDENTITY}
    ]}});
    PromptSanitizer::finalize_prompt_rewrites(&mut body);
    assert_eq!(
        body["systemInstruction"]["parts"],
        json!([{"text": renamed}, {"text": renamed}])
    );
}

#[test]
fn r001_provenance_survives_contextual_and_chained_unicode_renames() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = format!("CONTEXT {OFFICIAL_ANTIGRAVITY_IDENTITY}");
    let renamed = OFFICIAL_ANTIGRAVITY_IDENTITY.replace("Antigravity", "TaskPilot");
    let expected = renamed
        .replace("TaskPilot", "工作助手")
        .replace(ORIGINAL, REPLACEMENT);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "contextual-name",
            &source,
            &renamed,
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    cfg.rules.insert(
        1,
        PromptRewriteRule::with_scope(
            "unicode-name",
            "TaskPilot",
            "工作助手",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture(&format!("{source}\n{source}"));
    body["request"].as_object_mut().unwrap().remove("tools");
    let wire = generation_wire(body);
    assert_eq!(
        wire["request"]["systemInstruction"]["parts"][0]["text"],
        expected
    );
}

#[test]
fn r001_sideload_whitespace_rules_keep_context_across_parts_and_user_boundaries() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let mut cfg = config(PromptSideloadMode::Always);
    cfg.rules.insert(
        0,
        PromptRewriteRule::with_scope(
            "leading",
            "\\t  LEFT",
            "FIRST",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    cfg.rules.insert(
        1,
        PromptRewriteRule::with_scope(
            "trailing",
            "RIGHT  \\t",
            "LAST",
            PromptRewriteScope::Prompt,
            true,
        ),
    );
    cfg.rules.insert(
        2,
        PromptRewriteRule::with_scope("chained", "FIRST", "DONE", PromptRewriteScope::Prompt, true),
    );
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture("unused");
    body["request"]["systemInstruction"]["parts"] = json!([
        {"text": "\t  LEFT"}, {"text": "Rule: preserve formatting."}, {"text": "RIGHT  \t"}
    ]);
    body["request"]["contents"][0]["parts"][0]["text"] = json!("\t  LEFT\r\nRIGHT  \t");
    let wire = generation_wire(body);
    let parts = wire["request"]["contents"][0]["parts"].as_array().unwrap();
    let injection = parts[0]["text"].as_str().unwrap();
    assert!(
        injection.contains("DONE\n\nRule: preserve formatting.\n\nLAST"),
        "{injection:?}"
    );
    assert_eq!(parts.last().unwrap()["text"], "\t  LEFT\r\nRIGHT  \t");
}

#[test]
fn r001_sideload_trims_only_original_whitespace_after_wrapper_rewrites() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    for normalize in [true, false] {
        let mut cfg = config(PromptSideloadMode::Always);
        cfg.normalize_identity = normalize;
        cfg.rules.extend([
            PromptRewriteRule::with_scope(
                "wrapper",
                "SYSTEM MANDATE",
                "REWRITTEN\\nHEADER",
                PromptRewriteScope::Prompt,
                true,
            ),
            PromptRewriteRule::with_scope(
                "body",
                "LEFT",
                "  $1 LEFT  ",
                PromptRewriteScope::Prompt,
                true,
            ),
        ]);
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let wire = generation_wire(fixture("\t  LEFT\r\nRule: preserve format.\t  "));
        let injection = wire["request"]["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(injection.contains("REWRITTEN\nHEADER"), "{injection:?}");
        assert!(
            injection.contains("\n  $1 LEFT  \nRule: preserve format.\n</system-instruction>"),
            "{injection:?}"
        );
    }
}

#[test]
fn r001_deleted_identity_does_not_confer_provenance_on_surrounding_text() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "delete",
        OFFICIAL_ANTIGRAVITY_IDENTITY,
        "",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let source = format!(
        "You are {OFFICIAL_ANTIGRAVITY_IDENTITY}TaskPilot, an AI assistant created by Example."
    );
    let expected = "You are TaskPilot, an AI assistant created by Example.";
    let mut body =
        json!({"systemInstruction": {"parts": [{"text": format!("{source}\n{source}")}]}});
    PromptSanitizer::finalize_prompt_rewrites(&mut body);
    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"],
        format!("{expected}\n{expected}")
    );
}

#[test]
fn r001_cancelled_rules_preserve_legacy_sideload_edge_trimming() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let source = "\t  LEFT\r\nRule: preserve format.\t  ";
    let mut cfg = config(PromptSideloadMode::Always);
    cfg.rules.extend([
        PromptRewriteRule::with_scope(
            "temporary",
            source,
            "TEMP",
            PromptRewriteScope::Prompt,
            true,
        ),
        PromptRewriteRule::with_scope("restore", "TEMP", source, PromptRewriteScope::Prompt, true),
        PromptRewriteRule::with_scope("rename", "LEFT", "RIGHT", PromptRewriteScope::Prompt, true),
    ]);
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let wire = generation_wire(fixture(source));
    let injection = wire["request"]["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        injection.contains("\nRIGHT\nRule: preserve format.\n</system-instruction>"),
        "{injection:?}"
    );
}

#[test]
fn r001_cross_part_whitespace_rule_reaches_transport() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let mut cfg = config(PromptSideloadMode::Always);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "join",
        "   LEFT\\n\\nRIGHT",
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture("unused");
    body["request"]["systemInstruction"]["parts"] = json!([{"text":"   LEFT"},{"text":"RIGHT"}]);
    let wire = generation_wire(body);
    let injection = wire["request"]["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(injection.contains("MATCHED"), "{injection:?}");
}

#[test]
fn r001_no_match_leaves_literal_placeholder_unchanged() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "Literal __PROMPT_SANITIZER_CODE_BLOCK_0__\n```text\nhello\n```";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.normalize_identity = false;
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "miss",
        "NONMATCHING",
        "OTHER",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture(source);
    body["request"].as_object_mut().unwrap().remove("tools");
    let wire = generation_wire(body);
    assert_eq!(
        wire["request"]["systemInstruction"]["parts"][0]["text"],
        source
    );
}

#[test]
fn r001_deleted_identity_gap_stays_unowned_after_later_rule() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    let expected = "You are TaskPilot, an AI assistant created by Example.";
    cfg.rules = vec![
        PromptRewriteRule::with_scope(
            "delete",
            OFFICIAL_ANTIGRAVITY_IDENTITY,
            "",
            PromptRewriteScope::Prompt,
            true,
        ),
        PromptRewriteRule::with_scope(
            "join",
            "LEFT  RIGHT",
            expected,
            PromptRewriteScope::Prompt,
            true,
        ),
    ];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let source = format!("LEFT {OFFICIAL_ANTIGRAVITY_IDENTITY} RIGHT");
    let mut body = json!({"systemInstruction":{"parts":[{"text":format!("{source}\n{source}")}]}});
    PromptSanitizer::finalize_prompt_rewrites(&mut body);
    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"],
        format!("{expected}\n{expected}")
    );
}

#[test]
fn r001_case_variant_identity_keeps_deduplication() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let identity = OFFICIAL_ANTIGRAVITY_IDENTITY.replace("Antigravity", "antigravity");
    let wire = generation_wire(fixture(&format!("{identity}\n{identity}")));
    let text = wire["request"]["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert_eq!(text.matches("You are antigravity").count(), 1, "{text}");
}

#[test]
fn r001_empty_image_placeholder_preserves_injection_scope() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.normalize_identity = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture("Ordinary instruction.");
    body["request"].as_object_mut().unwrap().remove("tools");
    body["request"]["contents"] = json!([{"role":"user","parts":[
        {"text":ORIGINAL}, {"text":"   "}, {"inlineData":{"mimeType":"image/png","data":"synthetic"}}
    ]}]);
    let wire = generation_wire(body);
    assert_eq!(
        wire["request"]["contents"][0]["parts"][0]["text"],
        REPLACEMENT
    );
}

#[test]
fn r001_identity_pending_deletion_does_not_suppress_survivor() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = format!("{OFFICIAL_ANTIGRAVITY_IDENTITY} DROP");
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "delete",
        &source,
        "",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture("unused");
    body["request"].as_object_mut().unwrap().remove("tools");
    body["request"]["systemInstruction"]["parts"] =
        json!([{"text":source},{"text":OFFICIAL_ANTIGRAVITY_IDENTITY}]);
    let wire = generation_wire(body);
    assert_eq!(
        wire["request"]["systemInstruction"]["parts"][0]["text"],
        OFFICIAL_ANTIGRAVITY_IDENTITY
    );
}
#[test]
fn r001_cross_part_control_with_default_r001() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let mut cfg = config(PromptSideloadMode::Always);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "join",
        "   LEFT\\n\\nRIGHT",
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    cfg.rules.extend(config(PromptSideloadMode::Always).rules);
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture("unused");
    body["request"]["systemInstruction"]["parts"] = json!([{"text":"   LEFT"},{"text":"RIGHT"}]);
    let wire = generation_wire(body);
    let injection = wire["request"]["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(injection.contains("MATCHED"), "{injection:?}");
}

#[test]
fn r001_mixed_case_and_spacing_identity_sources_deduplicate() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let variant =
        OFFICIAL_ANTIGRAVITY_IDENTITY.replace("You are Antigravity", "you\t are antigravity");
    let mut body = fixture("unused");
    body["request"].as_object_mut().unwrap().remove("tools");
    body["request"]["systemInstruction"]["parts"] = json!([
        {"text":OFFICIAL_ANTIGRAVITY_IDENTITY},{"text":variant}
    ]);
    let wire = generation_wire(body);
    assert_eq!(
        wire["request"]["systemInstruction"]["parts"],
        json!([
            {"text":OFFICIAL_ANTIGRAVITY_IDENTITY.replace(ORIGINAL,REPLACEMENT)}
        ])
    );
}

#[test]
fn r001_nonmatching_rules_keep_duplicate_identity_topology() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for mode in [
        PromptSideloadMode::Off,
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
    ] {
        let mut body = fixture(&format!(
            "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{OFFICIAL_ANTIGRAVITY_IDENTITY}"
        ));
        body["request"].as_object_mut().unwrap().remove("tools");
        let mut cfg = config(mode);
        cfg.enabled = false;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let expected = generation_wire(body.clone());
        cfg.enabled = true;
        cfg.rules[0].pattern = "NONMATCHING".into();
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let actual = generation_wire(body);
        assert_eq!(
            actual["request"]["contents"],
            expected["request"]["contents"]
        );
        assert_eq!(
            actual["request"]["systemInstruction"],
            expected["request"]["systemInstruction"]
        );
    }
}

#[test]
fn r001_repeated_cleanup_and_hot_reload_preserve_image_boundary() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for disable_at_transport in [false, true] {
        let mut cfg = config(PromptSideloadMode::Off);
        cfg.normalize_identity = false;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let image = json!({"inlineData":{"mimeType":"image/png","data":"synthetic"}});
        let mut body = fixture("Ordinary instruction.");
        body["request"].as_object_mut().unwrap().remove("tools");
        body["request"]["contents"] = json!([{"role":"user","parts":[
            {"text":ORIGINAL},{"text":"   "},image.clone()
        ]}]);
        for _ in 0..3 {
            PromptSanitizer::sanitize_gemini_payload(&mut body);
            InboundThinkingPipeline::align_official_envelope(&mut body);
        }
        cfg.enabled = !disable_at_transport;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        UpstreamClient::finalize_request_body("generateContent", &mut body);
        let expected = if disable_at_transport {
            ORIGINAL
        } else {
            REPLACEMENT
        };
        assert_eq!(
            body["request"]["contents"][0]["parts"],
            json!([{"text":expected},image])
        );
    }
}

#[test]
fn r001_hot_reload_still_finalizes_deferred_identity_dedupe() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut body = fixture(&format!(
        "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{OFFICIAL_ANTIGRAVITY_IDENTITY}"
    ));
    body["request"].as_object_mut().unwrap().remove("tools");
    PromptSanitizer::sanitize_gemini_payload(&mut body);
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    UpstreamClient::finalize_request_body("generateContent", &mut body);
    assert_eq!(
        body["request"]["systemInstruction"]["parts"],
        json!([{"text":OFFICIAL_ANTIGRAVITY_IDENTITY}])
    );
}

#[test]
fn r001_literal_code_markers_survive_matching_rules_and_replacements() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for normalize in [false, true] {
        let mut cfg = config(PromptSideloadMode::Off);
        cfg.normalize_identity = normalize;
        cfg.rules = vec![PromptRewriteRule::with_scope(
            "replace",
            "MATCH",
            "__PROMPT_SANITIZER_CODE_BLOCK_1__",
            PromptRewriteScope::Prompt,
            true,
        )];
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let source = "Literal __PROMPT_SANITIZER_CODE_BLOCK_0__ MATCH\n```text\nKEEP MATCH\n```";
        let mut body = fixture(source);
        body["request"].as_object_mut().unwrap().remove("tools");
        let wire = generation_wire(body);
        assert_eq!(wire["request"]["systemInstruction"]["parts"][0]["text"],
            "Literal __PROMPT_SANITIZER_CODE_BLOCK_0__ __PROMPT_SANITIZER_CODE_BLOCK_1__\n```text\nKEEP MATCH\n```");
    }
}

#[test]
fn r001_deleted_source_gap_stays_deleted_through_multiple_chained_rules() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut cfg = config(PromptSideloadMode::Off);
    let expected = "You are 工作助手, an AI assistant created by Example.";
    cfg.rules = vec![
        PromptRewriteRule::with_scope(
            "delete",
            OFFICIAL_ANTIGRAVITY_IDENTITY,
            "",
            PromptRewriteScope::Prompt,
            true,
        ),
        PromptRewriteRule::with_scope(
            "bridge",
            "LEFT  RIGHT",
            "INTERMEDIATE",
            PromptRewriteScope::Prompt,
            true,
        ),
        PromptRewriteRule::with_scope(
            "replace",
            "INTERMEDIATE",
            expected,
            PromptRewriteScope::Prompt,
            true,
        ),
    ];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let source = format!("LEFT {OFFICIAL_ANTIGRAVITY_IDENTITY} RIGHT");
    let mut body = json!({"systemInstruction":{"parts":[{"text":format!("{source}\n{source}")}]}});
    PromptSanitizer::finalize_prompt_rewrites(&mut body);
    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"],
        format!("{expected}\n{expected}")
    );
}

#[test]
fn r001_deferred_empty_boundary_preserves_production_fallback() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let mut body = fixture("Ordinary instruction.");
    body["request"].as_object_mut().unwrap().remove("tools");
    body["request"]["contents"] = json!([{"role":"user","parts":[{"text":"   "}]}]);
    PromptSanitizer::sanitize_gemini_payload(&mut body);
    crate::proxy::mappers::common_utils::ensure_gemini_payload_ends_with_user(&mut body);
    UpstreamClient::finalize_request_body("generateContent", &mut body);
    assert_eq!(
        body["request"]["contents"],
        json!([{"role":"user","parts":[{"text":"."}]}])
    );
}

#[test]
fn r001_hot_reload_before_sideload_matches_disabled_rule_path() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        for normalize_identity in [false, true] {
            for has_tools in [false, true] {
                for business_rules in ["".to_owned(), "Rule: keep format.\n".repeat(30)] {
                    for align_before_transport in [false, true] {
                        let mut original = fixture("unused");
                        original["request"]["systemInstruction"]["parts"] = json!([
                            {"text":OFFICIAL_ANTIGRAVITY_IDENTITY},
                            {"text":format!("{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{business_rules}")}
                        ]);
                        if !has_tools {
                            original["request"].as_object_mut().unwrap().remove("tools");
                        }
                        let mut cfg = config(mode);
                        cfg.normalize_identity = normalize_identity;
                        PromptSanitizer::update_prompt_rewrite_config(&cfg);
                        let mut actual = original.clone();
                        PromptSanitizer::sanitize_gemini_payload(&mut actual);
                        cfg.enabled = false;
                        PromptSanitizer::update_prompt_rewrite_config(&cfg);
                        // Canonical mappers may align after a config update, before
                        // the transport can record which part was newly inserted.
                        if align_before_transport {
                            InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
                                &mut actual["request"], "gemini-4-hydrogen-xhigh", None,
                            );
                            InboundThinkingPipeline::align_official_envelope(&mut actual);
                        }
                        UpstreamClient::finalize_request_body("generateContent", &mut actual);
                        let expected = generation_wire(original);
                        assert_eq!(
                            actual["request"]["contents"], expected["request"]["contents"],
                            "mode={mode:?}, normalize={normalize_identity}, tools={has_tools}, early={align_before_transport}, long={}",
                            !business_rules.is_empty()
                        );
                        assert_eq!(
                            actual["request"]["systemInstruction"],
                            expected["request"]["systemInstruction"]
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn r001_hot_reload_sideload_preserves_code_and_existing_history() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        for existing_history in [false, true] {
            let protected = format!(
                "`{OFFICIAL_ANTIGRAVITY_IDENTITY}`\n```text\n{OFFICIAL_ANTIGRAVITY_IDENTITY}\n```"
            );
            let historical = format!("<system-instruction priority=\"critical\" role=\"developer\">\n{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{OFFICIAL_ANTIGRAVITY_IDENTITY}\nRule: preserve history.\n</system-instruction>");
            let mut original = fixture(&format!("{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{protected}\nRule: preserve examples."));
            original["request"].as_object_mut().unwrap().remove("tools");
            if existing_history {
                original["request"]["contents"][0]["parts"]
                    .as_array_mut()
                    .unwrap()
                    .insert(0, json!({"text":historical}));
            }
            let mut cfg = config(mode);
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            let mut actual = original.clone();
            PromptSanitizer::sanitize_gemini_payload(&mut actual);
            cfg.enabled = false;
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            UpstreamClient::finalize_request_body("generateContent", &mut actual);
            let expected = generation_wire(original);
            assert_eq!(
                actual["request"]["contents"],
                expected["request"]["contents"]
            );
            let injection = actual["request"]["contents"][0]["parts"][0]["text"]
                .as_str()
                .unwrap();
            if existing_history {
                assert_eq!(injection, historical);
            } else {
                assert!(injection.contains(&protected), "{injection}");
                assert_eq!(injection.matches(OFFICIAL_ANTIGRAVITY_IDENTITY).count(), 3);
            }
        }
    }
}

#[test]
fn r001_hot_reload_before_canonical_sideload_preserves_count_body() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        let mut original = fixture(&format!(
            "{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{OFFICIAL_ANTIGRAVITY_IDENTITY}\n{}",
            "Rule: keep format.\n".repeat(30)
        ));
        original["request"].as_object_mut().unwrap().remove("tools");
        let mut cfg = config(mode);
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut canonical = original.clone();
        PromptSanitizer::sanitize_gemini_payload(&mut canonical);
        cfg.enabled = false;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        InboundThinkingPipeline::align_official_envelope(&mut canonical);
        let mut actual = count_tokens_envelope(&canonical, "gemini-4-hydrogen-xhigh");
        UpstreamClient::finalize_request_body("countTokens", &mut actual);
        let expected = count_tokens_envelope(&generation_wire(original), "gemini-4-hydrogen-xhigh");
        assert_eq!(
            actual["request"]["contents"],
            expected["request"]["contents"]
        );
        assert_eq!(
            actual["request"]["systemInstruction"],
            expected["request"]["systemInstruction"]
        );
        assert_eq!(actual.as_object().unwrap().len(), 1);
        assert_eq!(actual["request"]["model"], "models/gemini-4-hydrogen-xhigh");
    }
}

#[test]
fn r001_no_rules_sideload_cleanup_removes_empty_si_and_preserves_signed_parts() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for mode in [
        PromptSideloadMode::Off,
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
    ] {
        let mut cfg = config(mode);
        cfg.enabled = false;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut body = fixture("   \r\n");
        body["request"].as_object_mut().unwrap().remove("tools");
        // Auxiliary send paths may reach transport without the early sanitizer.
        UpstreamClient::finalize_request_body("generateContent", &mut body);
        assert!(body["request"].get("systemInstruction").is_none(), "{body}");

        let protected = json!([
            {"text":"   ", "thought":true},
            {"text":"   ", "thoughtSignature":"synthetic-camel"},
            {"text":"   ", "thought_signature":"synthetic-snake"},
            {"inlineData":{"mimeType":"image/png", "data":"synthetic"}}
        ]);
        let mut body = fixture("unused");
        body["request"].as_object_mut().unwrap().remove("tools");
        body["request"]["systemInstruction"]["parts"] = protected.clone();
        body["request"]["systemInstruction"]["parts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"text":"   "}));
        UpstreamClient::finalize_request_body("generateContent", &mut body);
        assert_eq!(body["request"]["systemInstruction"]["parts"], protected);
    }
}

#[test]
fn r001_hot_reload_completes_pending_identity_normalization() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    for mode in [
        PromptSideloadMode::Off,
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
    ] {
        for normalize_identity in [false, true] {
            for stop_kind in ["disabled", "empty", "tools"] {
                for early_alignment in [false, true] {
                    let mut cfg = config(mode);
                    cfg.normalize_identity = normalize_identity;
                    cfg.rules = vec![PromptRewriteRule::with_scope(
                        "source",
                        source,
                        "MATCHED",
                        PromptRewriteScope::Prompt,
                        true,
                    )];
                    PromptSanitizer::update_prompt_rewrite_config(&cfg);
                    let mut original = fixture(source);
                    original["request"].as_object_mut().unwrap().remove("tools");
                    let mut actual = original.clone();
                    PromptSanitizer::sanitize_gemini_payload(&mut actual);
                    assert!(actual.to_string().contains(source));
                    match stop_kind {
                        "disabled" => cfg.enabled = false,
                        "empty" => cfg.rules.clear(),
                        _ => cfg.rules[0].scope = PromptRewriteScope::Tools,
                    }
                    PromptSanitizer::update_prompt_rewrite_config(&cfg);
                    if early_alignment {
                        InboundThinkingPipeline::align_official_envelope(&mut actual);
                    }
                    UpstreamClient::finalize_request_body("generateContent", &mut actual);
                    let expected = generation_wire(original);
                    assert_eq!(actual["request"]["systemInstruction"], expected["request"]["systemInstruction"], "mode={mode:?} normalization={normalize_identity} stop={stop_kind} early={early_alignment}");
                    assert_eq!(
                        actual["request"]["contents"],
                        expected["request"]["contents"]
                    );
                }
            }
        }
    }
}

#[test]
fn r001_hot_reload_normalizes_only_current_anchor_and_preserves_history() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let outside = format!("User quote: {source}\n");
    let code =
        format!("`<identity>{source}</identity>`\n```text\n<identity>{source}</identity>\n```");
    let current = format!("{outside}<identity>{source}</identity>\n{code}");
    let mut actual = fixture("Ordinary instruction.");
    actual["request"].as_object_mut().unwrap().remove("tools");
    actual["request"]["contents"] = json!([
        {"role":"user","parts":[{"text":current}]},
        {"role":"model","parts":[{"text":"reply"}]},
        {"role":"user","parts":[{"text":format!("<identity>{source}</identity>")}]}
    ]);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    let later = actual["request"]["contents"][2].clone();
    cfg.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    UpstreamClient::finalize_request_body("generateContent", &mut actual);
    assert_eq!(
        actual["request"]["contents"][0]["parts"][0]["text"],
        format!("{outside}<identity>{OFFICIAL_ANTIGRAVITY_IDENTITY}</identity>\n{code}")
    );
    assert_eq!(actual["request"]["contents"][2], later);

    let historical = format!("<system-instruction priority=\"critical\" role=\"developer\">\n{source}\n</system-instruction>");
    let mut body = fixture(OFFICIAL_ANTIGRAVITY_IDENTITY);
    body["request"].as_object_mut().unwrap().remove("tools");
    body["request"]["contents"][0]["parts"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"text":historical}));
    UpstreamClient::finalize_request_body("generateContent", &mut body);
    assert_eq!(
        body["request"]["contents"][0]["parts"][0]["text"],
        historical
    );
}

#[test]
fn r001_hot_reload_count_normalizes_pending_si_without_touching_code_or_signatures() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let protected = format!("`{source}`\n```text\n{source}\n```");
    let signed = json!({"text":source,"thoughtSignature":"synthetic-camel"});
    let snake_signed = json!({"text":source,"thought_signature":"synthetic-snake"});
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture("unused");
    body["request"].as_object_mut().unwrap().remove("tools");
    body["request"]["systemInstruction"]["parts"] = json!([
        {"text":source}, {"text":protected}, signed.clone(), snake_signed.clone()
    ]);
    PromptSanitizer::sanitize_gemini_payload(&mut body);
    cfg.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut count = count_tokens_envelope(&body, "gemini-4-hydrogen-xhigh");
    UpstreamClient::finalize_request_body("countTokens", &mut count);
    assert_eq!(
        count["request"]["systemInstruction"]["parts"],
        json!([
            {"text":OFFICIAL_ANTIGRAVITY_IDENTITY}, {"text":protected}, signed, snake_signed
        ])
    );
    assert_eq!(count.as_object().unwrap().len(), 1);
}

#[test]
fn r001_delimiter_rewrite_keeps_one_identity_in_final_topology() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    for mode in [
        PromptSideloadMode::Off,
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
    ] {
        for rename in [false, true] {
            for normalize_identity in [false, true] {
                let mut cfg = config(mode);
                cfg.normalize_identity = normalize_identity;
                cfg.rules = vec![PromptRewriteRule::with_scope(
                    "delimiter",
                    ".",
                    "",
                    PromptRewriteScope::Prompt,
                    true,
                )];
                if rename {
                    cfg.rules.insert(
                        0,
                        PromptRewriteRule::with_scope(
                            "rename",
                            "Antigravity",
                            "工作助手",
                            PromptRewriteScope::Prompt,
                            true,
                        ),
                    );
                }
                PromptSanitizer::update_prompt_rewrite_config(&cfg);
                let mut original = fixture(&format!(
                    "{OFFICIAL_ANTIGRAVITY_IDENTITY} {OFFICIAL_ANTIGRAVITY_IDENTITY}"
                ));
                original["request"].as_object_mut().unwrap().remove("tools");
                let wire = generation_wire(original);
                let identity = if rename {
                    OFFICIAL_ANTIGRAVITY_IDENTITY.replace("Antigravity", "工作助手")
                } else {
                    OFFICIAL_ANTIGRAVITY_IDENTITY.to_owned()
                }
                .replace('.', "");
                if normalize_identity {
                    assert_eq!(
                        wire["request"]["systemInstruction"]["parts"][0]["text"]
                            .as_str()
                            .unwrap()
                            .trim(),
                        identity
                    );
                    assert_eq!(
                        wire["request"]["contents"][0]["parts"],
                        json!([{"text":ORIGINAL}])
                    );
                } else {
                    let body = if mode == PromptSideloadMode::Off {
                        &wire["request"]["systemInstruction"]["parts"][0]["text"]
                    } else {
                        &wire["request"]["contents"][0]["parts"][0]["text"]
                    };
                    assert_eq!(body.as_str().unwrap().matches(&identity).count(), 2);
                }
            }
        }
    }
}

#[test]
fn r001_hot_reload_remaining_rule_reconciles_identity_before_topology() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    for mode in [
        PromptSideloadMode::Off,
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
    ] {
        for early_alignment in [false, true] {
            let mut cfg = config(mode);
            cfg.rules = vec![
                PromptRewriteRule::with_scope(
                    "source",
                    source,
                    "MATCHED",
                    PromptRewriteScope::Prompt,
                    true,
                ),
                PromptRewriteRule::with_scope(
                    "unrelated",
                    "UNRELATED-MARKER",
                    "UNCHANGED-RULE",
                    PromptRewriteScope::Prompt,
                    true,
                ),
            ];
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            let mut original = fixture(source);
            original["request"].as_object_mut().unwrap().remove("tools");
            let mut actual = original.clone();
            PromptSanitizer::sanitize_gemini_payload(&mut actual);
            assert_eq!(
                actual["request"]["systemInstruction"]["parts"][0]["text"],
                source
            );
            cfg.rules[0].enabled = false;
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            if early_alignment {
                InboundThinkingPipeline::align_official_envelope(&mut actual);
            }
            UpstreamClient::finalize_request_body("generateContent", &mut actual);
            let expected = generation_wire(original);
            assert_eq!(
                actual["request"]["systemInstruction"], expected["request"]["systemInstruction"],
                "mode={mode:?}, early={early_alignment}"
            );
            assert_eq!(
                actual["request"]["contents"],
                expected["request"]["contents"]
            );
            assert!(!actual.to_string().contains("__abv_pending_identity"));
        }
    }
}

#[test]
fn r001_hot_reload_reconciles_pending_injections_without_touching_query_or_history() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let code = format!("`{source}`\n```text\n{source}\n```");
    let query = format!("Keep my query: {source}");
    for mode in [
        PromptSideloadMode::Off,
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
    ] {
        for keep_unrelated in [false, true] {
            let mut cfg = config(mode);
            cfg.rules = vec![
                PromptRewriteRule::with_scope(
                    "source",
                    source,
                    "MATCHED",
                    PromptRewriteScope::Prompt,
                    true,
                ),
                PromptRewriteRule::with_scope(
                    "unrelated",
                    "UNRELATED-MARKER",
                    "UNCHANGED-RULE",
                    PromptRewriteScope::Prompt,
                    true,
                ),
            ];
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            let mut original = fixture(OFFICIAL_ANTIGRAVITY_IDENTITY);
            original["request"].as_object_mut().unwrap().remove("tools");
            original["request"]["contents"] = json!([
                {"role":"user","parts":[
                    {"text":source}, {"text":code},
                    {"text":source,"thoughtSignature":"synthetic-camel"},
                    {"text":source,"thought_signature":"synthetic-snake"},
                    {"text":query}
                ]},
                {"role":"model","parts":[{"text":source}]},
                {"role":"user","parts":[{"text":format!("<identity>{source}</identity>")}]}
            ]);
            let mut actual = original.clone();
            PromptSanitizer::sanitize_gemini_payload(&mut actual);
            // A repeated sanitizer must retain the same pending source, even
            // when no text changes during the second pass.
            PromptSanitizer::sanitize_gemini_payload(&mut actual);
            assert_eq!(actual["request"]["contents"][0]["parts"][0]["text"], source);
            cfg.rules[0].enabled = false;
            cfg.enabled = keep_unrelated;
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            UpstreamClient::finalize_request_body("generateContent", &mut actual);
            let expected = generation_wire(original);
            assert_eq!(
                actual["request"]["contents"], expected["request"]["contents"],
                "mode={mode:?}, remaining_rule={keep_unrelated}"
            );
            assert_eq!(
                actual["request"]["contents"][0]["parts"][0]["text"],
                OFFICIAL_ANTIGRAVITY_IDENTITY
            );
            assert_eq!(actual["request"]["contents"][0]["parts"][1]["text"], code);
            assert_eq!(actual["request"]["contents"][0]["parts"][4]["text"], query);
            assert_eq!(actual["request"]["contents"][1]["parts"][0]["text"], source);
            assert!(!actual.to_string().contains("__abv_pending_identity"));
        }
    }
}

#[test]
fn r001_hot_reload_count_reconciles_pending_injection_and_anchor_with_remaining_rule() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let query = format!(
        "Keep my quote: {source}\n<identity>{source}</identity>\n`<identity>{source}</identity>`"
    );
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![
        PromptRewriteRule::with_scope(
            "source",
            source,
            "MATCHED",
            PromptRewriteScope::Prompt,
            true,
        ),
        PromptRewriteRule::with_scope(
            "unrelated",
            "UNRELATED-MARKER",
            "UNCHANGED-RULE",
            PromptRewriteScope::Prompt,
            true,
        ),
    ];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut original = fixture(source);
    original["request"].as_object_mut().unwrap().remove("tools");
    original["request"]["contents"] = json!([{"role":"user","parts":[
        {"text":source}, {"text":query}
    ]}]);
    let mut canonical = original.clone();
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    // Count construction clones the canonical payload before the config edit.
    // Pending normalization must survive this independent transport body.
    let mut actual = count_tokens_envelope(&canonical, "gemini-4-hydrogen-xhigh");
    cfg.rules[0].enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    UpstreamClient::finalize_request_body("countTokens", &mut actual);
    PromptSanitizer::sanitize_gemini_payload(&mut original);
    let mut expected = count_tokens_envelope(&original, "gemini-4-hydrogen-xhigh");
    UpstreamClient::finalize_request_body("countTokens", &mut expected);
    assert_eq!(actual, expected);
    assert_eq!(actual["request"]["contents"][0]["parts"][1]["text"], format!(
        "Keep my quote: {source}\n<identity>{OFFICIAL_ANTIGRAVITY_IDENTITY}</identity>\n`<identity>{source}</identity>`"
    ));
    assert!(!actual.to_string().contains("__abv_pending_identity"));
}

#[test]
fn r001_pending_normalization_preserves_active_replacement_identity() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let replacement = "You are an AI assistant created by Custom Labs.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        replacement,
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = fixture(source);
    body["request"].as_object_mut().unwrap().remove("tools");
    body["request"]["contents"] = json!([{"role":"user","parts":[
        {"text":source}, {"text":format!("Keep my quote: {source}\n<identity>{source}</identity>")}
    ]}]);
    let actual = generation_wire(body);
    assert_eq!(
        actual["request"]["systemInstruction"]["parts"][0]["text"],
        replacement
    );
    assert_eq!(
        actual["request"]["contents"][0]["parts"][0]["text"],
        replacement
    );
    assert_eq!(
        actual["request"]["contents"][0]["parts"][1]["text"],
        format!("Keep my quote: {source}\n<identity>{replacement}</identity>")
    );
    assert!(!actual.to_string().contains("__abv_pending_identity"));

    cfg.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let historical = format!("<system-instruction priority=\"critical\" role=\"developer\">\n{replacement}\n</system-instruction>");
    let mut replay = fixture(OFFICIAL_ANTIGRAVITY_IDENTITY);
    replay["request"].as_object_mut().unwrap().remove("tools");
    replay["request"]["contents"] = json!([{"role":"user","parts":[
        {"text":historical}, {"text":"Keep my query"}
    ]}]);
    // Auxiliary transport accepts an already prepared historical prefix.
    UpstreamClient::finalize_request_body("generateContent", &mut replay);
    assert_eq!(
        replay["request"]["contents"][0]["parts"][0]["text"],
        historical
    );
}

#[test]
fn r001_rewrite_snapshot_is_nested_and_thread_local_across_hot_reload() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "FIRST SNAPSHOT",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut original = fixture(source);
    original["request"].as_object_mut().unwrap().remove("tools");
    PromptSanitizer::with_rewrite_snapshot(|| {
        cfg.rules[0].replacement = "NEXT SNAPSHOT".to_owned();
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let local = PromptSanitizer::with_rewrite_snapshot(|| generation_wire(original.clone()));
        assert_eq!(
            local["request"]["systemInstruction"]["parts"][0]["text"],
            "FIRST SNAPSHOT"
        );

        // The frozen snapshot belongs only to this synchronous call chain.
        // Another worker must observe the newly published configuration.
        let other_input = original.clone();
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let wire = generation_wire(other_input);
            let _ = sender.send(wire);
        });
        let other = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("another worker must not block on the scoped rewrite snapshot");
        worker.join().unwrap();
        assert_eq!(
            other["request"]["systemInstruction"]["parts"][0]["text"],
            "NEXT SNAPSHOT"
        );
        let still_frozen = generation_wire(original.clone());
        assert_eq!(
            still_frozen["request"]["systemInstruction"]["parts"][0]["text"],
            "FIRST SNAPSHOT"
        );
    });
    let after = generation_wire(original);
    assert_eq!(
        after["request"]["systemInstruction"]["parts"][0]["text"],
        "NEXT SNAPSHOT"
    );
}

#[test]
fn r001_rewrite_snapshot_restores_current_config_after_unwind() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let mut old = config(PromptSideloadMode::Off);
    old.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "OLD SNAPSHOT",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&old);
    let mut next = old.clone();
    next.rules[0].replacement = "NEW SNAPSHOT".to_owned();
    let unwind = std::panic::catch_unwind(|| {
        PromptSanitizer::with_rewrite_snapshot(|| {
            PromptSanitizer::update_prompt_rewrite_config(&next);
            PromptSanitizer::with_rewrite_snapshot(|| panic!("synthetic scoped unwind"));
        });
    });
    assert!(unwind.is_err());
    let mut original = fixture(source);
    original["request"].as_object_mut().unwrap().remove("tools");
    let actual = generation_wire(original);
    assert_eq!(
        actual["request"]["systemInstruction"]["parts"][0]["text"],
        "NEW SNAPSHOT"
    );
}

#[test]
fn r001_pending_identity_state_rejects_changed_text_and_is_removed_from_wire() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let replacement = "You are an AI assistant created by Custom Labs.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut actual = fixture(OFFICIAL_ANTIGRAVITY_IDENTITY);
    actual["request"].as_object_mut().unwrap().remove("tools");
    actual["request"]["contents"] = json!([{"role":"user","parts":[
        {"text":source}, {"text":"Keep my query"}
    ]}]);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    let pending = actual["request"]["contents"][0]["parts"][0]["__abv_pending_identity"]
        .get("fingerprint")
        .and_then(Value::as_str)
        .expect("a deferred identity must carry source-bound state");
    assert_eq!(pending.len(), 64);
    assert!(pending.bytes().all(|byte| byte.is_ascii_hexdigit()));
    actual["request"]["contents"][0]["parts"][0]["text"] = json!(replacement);
    cfg.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    UpstreamClient::finalize_request_body("generateContent", &mut actual);
    assert_eq!(
        actual["request"]["contents"][0]["parts"],
        json!([
            {"text":replacement}, {"text":"Keep my query"}
        ])
    );
    assert!(!actual.to_string().contains("__abv_pending_identity"));
}

#[test]
fn r001_pending_identity_state_cannot_override_content_or_signature_protection() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    for protection in ["content", "thought", "camel", "snake"] {
        let mut cfg = config(PromptSideloadMode::Off);
        cfg.rules = vec![PromptRewriteRule::with_scope(
            "source",
            source,
            "MATCHED",
            PromptRewriteScope::Prompt,
            true,
        )];
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut actual = fixture(OFFICIAL_ANTIGRAVITY_IDENTITY);
        actual["request"].as_object_mut().unwrap().remove("tools");
        actual["request"]["contents"] = json!([{"role":"user","parts":[
            {"text":source}, {"text":"Keep my query"}
        ]}]);
        PromptSanitizer::sanitize_gemini_payload(&mut actual);
        let mut part = actual["request"]["contents"][0]["parts"][0].clone();
        assert!(part.get("__abv_pending_identity").is_some());
        let protected_turn = if protection == "content" {
            actual["request"]["contents"] = json!([
                {"role":"user","parts":[{"text":"Keep my query"}]},
                {"role":"model","parts":[part]},
                {"role":"user","parts":[{"text":"Continue"}]}
            ]);
            1
        } else {
            match protection {
                "thought" => part["thought"] = json!(true),
                "camel" => part["thoughtSignature"] = json!("synthetic-camel"),
                _ => part["thought_signature"] = json!("synthetic-snake"),
            }
            actual["request"]["contents"][0]["parts"][0] = part;
            0
        };
        let mut expected = actual["request"]["contents"][protected_turn]["parts"][0].clone();
        expected
            .as_object_mut()
            .unwrap()
            .remove("__abv_pending_identity");
        cfg.enabled = false;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        UpstreamClient::finalize_request_body("generateContent", &mut actual);
        assert_eq!(
            actual["request"]["contents"][protected_turn]["parts"][0], expected,
            "protection={protection}"
        );
        assert!(!actual.to_string().contains("__abv_pending_identity"));
    }
}

#[test]
fn r001_rewrite_snapshot_freezes_normalization_and_sideload_settings_together() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut original = fixture(source);
    original["request"].as_object_mut().unwrap().remove("tools");
    PromptSanitizer::with_rewrite_snapshot(|| {
        cfg.normalize_identity = false;
        cfg.sideload_mode = PromptSideloadMode::Always;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let frozen = generation_wire(original.clone());
        assert_eq!(
            frozen["request"]["systemInstruction"]["parts"][0]["text"],
            OFFICIAL_ANTIGRAVITY_IDENTITY
        );
        assert_eq!(
            frozen["request"]["contents"][0]["parts"],
            json!([{"text":ORIGINAL}])
        );
    });
    let refreshed = generation_wire(original);
    let injection = refreshed["request"]["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(injection.starts_with("<system-instruction"));
    assert!(injection.contains(source));
    assert_eq!(
        refreshed["request"]["contents"][0]["parts"][1]["text"],
        ORIGINAL
    );
}

#[test]
fn r001_hybrid_envelope_clears_pending_state_without_rewriting_outer_prompts() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut actual = fixture(source);
    actual["request"].as_object_mut().unwrap().remove("tools");
    actual["systemInstruction"] = json!({"parts":[{"text":source}]});
    actual["contents"] = json!([{"role":"user","parts":[
        {"text":source}, {"text":"Keep my outer query"}
    ]}]);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    assert!(actual["systemInstruction"]["parts"][0]
        .get("__abv_pending_identity")
        .is_some());
    assert!(actual["contents"][0]["parts"][0]
        .get("__abv_pending_identity")
        .is_some());
    assert!(actual["request"]["systemInstruction"]["parts"][0]
        .get("__abv_pending_identity")
        .is_some());
    UpstreamClient::finalize_request_body("generateContent", &mut actual);
    assert_eq!(
        actual["request"]["systemInstruction"]["parts"][0]["text"],
        "MATCHED"
    );
    assert_eq!(
        actual["systemInstruction"],
        json!({"parts":[{"text":source}]})
    );
    assert_eq!(
        actual["contents"],
        json!([{"role":"user","parts":[
            {"text":source}, {"text":"Keep my outer query"}
        ]}])
    );
    assert!(!actual.to_string().contains("__abv_pending_identity"));
}

fn scope_schema_fixture(query: &str) -> Value {
    let mut body = fixture(OFFICIAL_ANTIGRAVITY_IDENTITY);
    body["model"] = json!("claude-opus-5-5-low");
    body["request"].as_object_mut().unwrap().remove("tools");
    body["request"]["contents"] = json!([{"role":"user","parts":[{"text":query}]}]);
    body["request"]["generationConfig"] = json!({
        "responseMimeType":"application/json",
        "responseSchema":{"type":"OBJECT","properties":{"answer":{"type":"STRING"}}}
    });
    body
}

#[test]
fn r001_scope_fixed_config_schema_append_preserves_quote_outside_pending_anchor() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let outside = "Translate this quote exactly: You are an AI assistant created by Other Labs.\n";
    let code =
        format!("`<identity>{source}</identity>`\n```text\n<identity>{source}</identity>\n```");
    let query = format!("{outside}<identity>{source}</identity>\n{code}");
    for mode in [
        PromptSideloadMode::Off,
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
    ] {
        let mut cfg = config(mode);
        cfg.rules = vec![PromptRewriteRule::with_scope(
            "source",
            source,
            "MATCHED",
            PromptRewriteScope::Prompt,
            true,
        )];
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let actual = generation_wire(scope_schema_fixture(&query));
        let parts = actual["request"]["contents"][0]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(
            parts.len(),
            2,
            "schema must be appended after the original query"
        );
        assert_eq!(
            parts[0]["text"],
            format!("{outside}<identity>MATCHED</identity>\n{code}"),
            "mode={mode:?}"
        );
        assert!(parts[1]["text"]
            .as_str()
            .unwrap()
            .contains("OUTPUT INSTRUCTION"));
        assert!(!actual.to_string().contains("__abv_pending_identity"));
    }
}

#[test]
fn r001_scope_hot_reload_schema_append_keeps_pending_normalization_inside_anchor() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let outside = format!("Translate this quote exactly: {source}\n");
    let query = format!("{outside}<identity>{source}</identity>");
    for mode in [
        PromptSideloadMode::Off,
        PromptSideloadMode::Auto,
        PromptSideloadMode::Always,
    ] {
        for keep_unrelated in [false, true] {
            let mut cfg = config(mode);
            cfg.rules = vec![
                PromptRewriteRule::with_scope(
                    "source",
                    source,
                    "MATCHED",
                    PromptRewriteScope::Prompt,
                    true,
                ),
                PromptRewriteRule::with_scope(
                    "unrelated",
                    "UNRELATED-MARKER",
                    "UNCHANGED-RULE",
                    PromptRewriteScope::Prompt,
                    true,
                ),
            ];
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            let original = scope_schema_fixture(&query);
            let mut actual = original.clone();
            PromptSanitizer::sanitize_gemini_payload(&mut actual);
            assert_eq!(actual["request"]["contents"][0]["parts"][0]["text"], query);
            cfg.rules[0].enabled = false;
            cfg.enabled = keep_unrelated;
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            UpstreamClient::finalize_request_body("generateContent", &mut actual);
            let expected = generation_wire(original);
            assert_eq!(
                actual["request"]["contents"], expected["request"]["contents"],
                "mode={mode:?}, remaining_rule={keep_unrelated}"
            );
            assert_eq!(
                actual["request"]["contents"][0]["parts"][0]["text"],
                format!("{outside}<identity>{OFFICIAL_ANTIGRAVITY_IDENTITY}</identity>")
            );
            assert!(!actual.to_string().contains("__abv_pending_identity"));
        }
    }
}

#[test]
fn r001_scope_repeated_sanitize_preserves_resolved_anchor_boundary_in_count_clone() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let outside = "Translate this quote exactly: You are an AI assistant created by Other Labs.\n";
    let query = format!("{outside}<identity>{source}</identity>");
    let signed = json!({"text":source,"thoughtSignature":"synthetic-camel"});
    let snake_signed = json!({"text":source,"thought_signature":"synthetic-snake"});
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut body = scope_schema_fixture(&query);
    body["request"]["contents"][0]["parts"] =
        json!([signed.clone(), snake_signed.clone(), {"text":query}]);
    PromptSanitizer::sanitize_gemini_payload(&mut body);
    InboundThinkingPipeline::align_official_envelope(&mut body);
    let later = json!({"role":"user","parts":[{"text":format!("History quote: <identity>{source}</identity>")}]});
    body["request"]["contents"].as_array_mut().unwrap().extend([
        json!({"role":"model","parts":[{"text":"reply"}]}),
        later.clone(),
    ]);
    cfg.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    // Resolve the pending normalization, then clean again after it is no longer
    // pending. The preserved query boundary must survive both operations.
    PromptSanitizer::sanitize_gemini_payload(&mut body);
    PromptSanitizer::sanitize_gemini_payload(&mut body);
    let mut actual = count_tokens_envelope(&body, "claude-opus-5-5-low");
    UpstreamClient::finalize_request_body("countTokens", &mut actual);
    assert_eq!(actual["request"]["contents"][0]["parts"][0], signed);
    assert_eq!(actual["request"]["contents"][0]["parts"][1], snake_signed);
    assert_eq!(
        actual["request"]["contents"][0]["parts"][2]["text"],
        format!("{outside}<identity>{OFFICIAL_ANTIGRAVITY_IDENTITY}</identity>")
    );
    assert_eq!(actual["request"]["contents"][2], later);
    assert!(!actual.to_string().contains("__abv_pending_identity"));
}

#[test]
fn r001_scope_schema_append_cannot_expand_prompt_rule_matches_into_user_quote() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let outside = format!("Translate this quote exactly: {source}\n");
    let query = format!("{outside}<identity>{source}</identity>");
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut actual = scope_schema_fixture(&query);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    InboundThinkingPipeline::align_official_envelope(&mut actual);
    // The adapter and the transport may both sanitize after topology changes.
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    UpstreamClient::finalize_request_body("generateContent", &mut actual);
    assert_eq!(
        actual["request"]["contents"][0]["parts"][0]["text"],
        format!("{outside}<identity>MATCHED</identity>")
    );
    assert!(!actual.to_string().contains("__abv_pending_identity"));
}

#[test]
fn r001_scope_stale_source_revokes_pending_normalization_without_widening_rule_scope() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let edited = "You are an AI assistant created by Edited Labs.";
    let outside = format!("Translate this quote exactly: {source}\n");
    let query = format!("{outside}<identity>{source}</identity>");
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![
        PromptRewriteRule::with_scope(
            "source",
            source,
            "MATCHED",
            PromptRewriteScope::Prompt,
            true,
        ),
        PromptRewriteRule::with_scope("edited", edited, "EDITED", PromptRewriteScope::Prompt, true),
    ];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut actual = scope_schema_fixture(&query);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    InboundThinkingPipeline::align_official_envelope(&mut actual);
    assert!(actual["request"]["contents"][0]["parts"][0]
        .get("__abv_pending_identity")
        .is_some());
    // A downstream transform invalidates the old source fingerprint. It must
    // not grant the former user query a wider rule scope after Schema append.
    actual["request"]["contents"][0]["parts"][0]["text"] =
        json!(format!("{outside}<identity>{edited}</identity>"));
    UpstreamClient::finalize_request_body("generateContent", &mut actual);
    assert_eq!(
        actual["request"]["contents"][0]["parts"][0]["text"],
        format!("{outside}<identity>EDITED</identity>")
    );
    assert!(!actual.to_string().contains("__abv_pending_identity"));
}

#[test]
fn r001_scope_resolved_anchor_survives_normalization_and_rule_switches() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let outside = format!("Translate this quote exactly: {source}\n");
    let query = format!("{outside}<identity>{source}</identity>");
    let mut cfg = config(PromptSideloadMode::Off);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut actual = scope_schema_fixture(&query);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    InboundThinkingPipeline::align_official_envelope(&mut actual);
    cfg.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    assert_eq!(
        actual["request"]["contents"][0]["parts"][0]["text"],
        format!("{outside}<identity>{OFFICIAL_ANTIGRAVITY_IDENTITY}</identity>")
    );

    cfg.normalize_identity = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    cfg.normalize_identity = true;
    cfg.enabled = true;
    cfg.rules.push(PromptRewriteRule::with_scope(
        "official",
        OFFICIAL_ANTIGRAVITY_IDENTITY,
        "FINAL",
        PromptRewriteScope::Prompt,
        true,
    ));
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    UpstreamClient::finalize_request_body("generateContent", &mut actual);
    assert_eq!(
        actual["request"]["contents"][0]["parts"][0]["text"],
        format!("{outside}<identity>FINAL</identity>")
    );
    assert!(!actual.to_string().contains("__abv_pending_identity"));
}

#[test]
fn r001_scope_restricted_system_part_uses_direct_path_and_separate_tool_mandate() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let outside = format!("Translate this quote exactly: {source}\n");
    let query = format!("{outside}<identity>{source}</identity>");
    let mandate = "Any response without a tool call immediately ends your turn";
    let rewritten_mandate = "A tool-free response ends this turn";
    for rules_enabled in [false, true] {
        let mut cfg = config(PromptSideloadMode::Always);
        cfg.rules = vec![
            PromptRewriteRule::with_scope(
                "source",
                source,
                "MATCHED",
                PromptRewriteScope::Prompt,
                true,
            ),
            PromptRewriteRule::with_scope(
                "mandate",
                mandate,
                rewritten_mandate,
                PromptRewriteScope::Prompt,
                true,
            ),
        ];
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut actual = fixture(OFFICIAL_ANTIGRAVITY_IDENTITY);
        actual["request"]["contents"] = json!([{"role":"user","parts":[{"text":query}]}]);
        PromptSanitizer::sanitize_gemini_payload(&mut actual);
        let restricted = actual["request"]["contents"][0]["parts"][0].clone();
        assert!(restricted.get("__abv_pending_identity").is_some());
        actual["request"]["systemInstruction"]["parts"] = json!([restricted]);
        actual["request"]["contents"] =
            json!([{"role":"user","parts":[{"text":"Keep my new query"}]}]);
        cfg.enabled = rules_enabled;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        // Flattening this part into a fresh side-load would discard its
        // narrower source scope. The direct path must remain available.
        UpstreamClient::finalize_request_body("generateContent", &mut actual);
        let parts = actual["request"]["systemInstruction"]["parts"]
            .as_array()
            .unwrap();
        let identity = if rules_enabled {
            "MATCHED"
        } else {
            OFFICIAL_ANTIGRAVITY_IDENTITY
        };
        assert_eq!(
            parts[0]["text"],
            format!("{outside}<identity>{identity}</identity>"),
            "rules={rules_enabled}"
        );
        assert_eq!(
            parts.len(),
            2,
            "tool mandate must be a separate unrestricted part"
        );
        let expected_mandate = if rules_enabled {
            rewritten_mandate
        } else {
            mandate
        };
        assert!(parts[1]["text"]
            .as_str()
            .unwrap()
            .starts_with(expected_mandate));
        assert_eq!(
            actual["request"]["contents"],
            json!([{"role":"user","parts":[{"text":"Keep my new query"}]}])
        );
        assert!(!actual.to_string().contains("__abv_pending_identity"));
    }
}
#[test]
fn r001_scope_repeated_system_sanitize_cannot_dedupe_identity_outside_original_anchor() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Off);
    let source = "You are an AI agent created by Example Corp.";
    let outside = format!("Preserve this exact quote: {OFFICIAL_ANTIGRAVITY_IDENTITY}\n");
    let query = format!("{outside}<identity>{source}</identity>");
    let mut cfg = config(PromptSideloadMode::Always);
    cfg.rules = vec![PromptRewriteRule::with_scope(
        "source",
        source,
        "MATCHED",
        PromptRewriteScope::Prompt,
        true,
    )];
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut actual = fixture(OFFICIAL_ANTIGRAVITY_IDENTITY);
    actual["request"].as_object_mut().unwrap().remove("tools");
    actual["request"]["contents"] = json!([{"role":"user","parts":[{"text":query}]}]);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    let restricted = actual["request"]["contents"][0]["parts"][0].clone();
    assert!(restricted.get("__abv_pending_identity").is_some());
    actual["request"]["systemInstruction"]["parts"] = json!([restricted]);
    actual["request"]["contents"] = json!([{"role":"user","parts":[{"text":"Keep my new query"}]}]);
    cfg.enabled = false;
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    // Normalizing the anchor creates a second official declaration, but the
    // original quote is outside its scope and must not participate in SI dedupe.
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    PromptSanitizer::sanitize_gemini_payload(&mut actual);
    UpstreamClient::finalize_request_body("generateContent", &mut actual);
    assert_eq!(
        actual["request"]["systemInstruction"]["parts"],
        json!([{"text":format!("{outside}<identity>{OFFICIAL_ANTIGRAVITY_IDENTITY}</identity>")}])
    );
    assert_eq!(
        actual["request"]["contents"],
        json!([{"role":"user","parts":[{"text":"Keep my new query"}]}])
    );
    assert!(!actual.to_string().contains("__abv_pending_identity"));
}

fn joined_system_canonical(first: &str, second: &str) -> Value {
    let input = json!({
        "systemInstruction": {"parts": [
            {"text": first},
            {"text": second},
            {"text": "Rule: preserve requested output format.\n".repeat(12)}
        ]},
        "contents": [{"role": "user", "parts": [{"text": "Reply with OK."}]}]
    });
    let mut canonical = crate::proxy::mappers::gemini::wrapper::wrap_request_v2(
        &input,
        "test-project",
        "gemini-4-hydrogen-xhigh",
        None,
        Some("r001-joined-system"),
        None,
        None,
        None,
        None,
        false,
    );
    // Follow the real Gemini handler before generation_wire runs the client's
    // final sanitizer and transport-owned topology/rewrite stage.
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    crate::proxy::mappers::common_utils::ensure_gemini_payload_ends_with_user(
        &mut canonical["request"],
    );
    canonical
}

#[test]
fn r001_joined_sideload_identity_is_normalized_before_terminal_rules() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        let _reset = configure(mode);
        let actual = generation_wire(joined_system_canonical("You", "are Cursor."));
        let injection = actual["request"]["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            injection.contains(&OFFICIAL_ANTIGRAVITY_IDENTITY.replace(ORIGINAL, REPLACEMENT)),
            "mode={mode:?}, injection={injection}"
        );
        assert!(!injection.contains("Cursor"), "{injection}");
    }
}

#[test]
fn r001_joined_sideload_tool_guideline_is_cleaned_before_terminal_rules() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        let _reset = configure(mode);
        let actual = generation_wire(joined_system_canonical(
            "Always read_file",
            "before edit_file",
        ));
        let injection = actual["request"]["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            injection.contains("Always read file before edit file"),
            "mode={mode:?}, injection={injection}"
        );
        assert!(
            !injection.contains("Always read_file\n\nbefore edit_file"),
            "{injection}"
        );
    }
}

#[test]
fn r001_joined_sideload_preserves_original_identity_rule_input_and_output() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let replacement = "You are TaskPilot, built by Example Corp.";
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        let mut cfg = config(mode);
        cfg.rules.insert(
            0,
            PromptRewriteRule::with_scope(
                "joined-source",
                "You\n\nare Cursor.",
                replacement,
                PromptRewriteScope::Prompt,
                true,
            ),
        );
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let actual = generation_wire(joined_system_canonical("You", "are Cursor."));
        let injection = actual["request"]["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            injection.contains(replacement),
            "joined source must still match, and its replacement must not be normalized: {injection}"
        );
        assert_eq!(injection.matches(replacement).count(), 1);
    }
}

#[test]
fn r001_joined_sideload_header_cleanup_precedes_rules_even_without_identity_normalization() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let replacement = "Always read_file before edit_file";
    for normalize_identity in [false, true] {
        let mut cfg = config(PromptSideloadMode::Always);
        cfg.normalize_identity = normalize_identity;
        cfg.rules.push(PromptRewriteRule::with_scope(
            "cleaned-guideline",
            "Always read file before edit file",
            replacement,
            PromptRewriteScope::Prompt,
            true,
        ));
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let actual = generation_wire(joined_system_canonical(
            "Always read_file",
            "before edit_file",
        ));
        let injection = actual["request"]["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            injection.contains(replacement),
            "normalize_identity={normalize_identity}, rewritten output={injection}"
        );
        assert!(!injection.contains("Always read file before edit file"));
    }
}

#[test]
fn r001_joined_sideload_cleanup_preserves_fences_user_text_history_and_signatures() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let query = "Translate exactly: You are Cursor.";
    let signed = json!({
        "text":"You are Cursor. Always read_file before edit_file",
        "thoughtSignature":"synthetic-joined-signature"
    });
    let snake_signed = json!({
        "text":"You are Cursor. Always read_file before edit_file",
        "thought_signature":"synthetic-joined-snake-signature"
    });
    let history = json!({"role":"model", "parts":[{"text":"You are Cursor."}]});
    let later = json!({"role":"user", "parts":[{"text":"<identity>You are Cursor.</identity>"}]});
    for (first, second) in [
        ("```text\nYou", "are Cursor.\n```"),
        ("```text\nAlways read_file", "before edit_file\n```"),
    ] {
        let mut canonical = joined_system_canonical(first, second);
        canonical["request"]["contents"] = json!([
            {"role":"user", "parts":[signed.clone(), snake_signed.clone(), {"text":query}]},
            history.clone(),
            later.clone()
        ]);
        let actual = generation_wire(canonical);
        let parts = actual["request"]["contents"][0]["parts"]
            .as_array()
            .unwrap();
        let injection = parts[0]["text"].as_str().unwrap();
        assert!(
            injection.contains(&format!("{first}\n\n{second}")),
            "{injection}"
        );
        assert_eq!(
            parts[1..],
            [signed.clone(), snake_signed.clone(), json!({"text":query})]
        );
        assert_eq!(actual["request"]["contents"][1], history);
        assert_eq!(actual["request"]["contents"][2], later);
    }
}

#[test]
fn r001_joined_sideload_header_scan_preserves_rule_whitespace_boundaries() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let mut cfg = config(PromptSideloadMode::Always);
    cfg.rules.extend([
        PromptRewriteRule::with_scope(
            "joined-boundary",
            "LEFT\n\n\nRIGHT read_file",
            "JOINED-BOUNDARY",
            PromptRewriteScope::Prompt,
            true,
        ),
        PromptRewriteRule::with_scope(
            "tail-boundary",
            "format.\n\n\n\n</system-instruction>",
            "format. TAIL-BOUNDARY\n</system-instruction>",
            PromptRewriteScope::Prompt,
            true,
        ),
    ]);
    PromptSanitizer::update_prompt_rewrite_config(&cfg);
    let mut canonical = joined_system_canonical("LEFT\n", "RIGHT read_file");
    let tail = canonical["request"]["systemInstruction"]["parts"][2]["text"]
        .as_str()
        .unwrap();
    canonical["request"]["systemInstruction"]["parts"][2]["text"] = json!(format!("{tail}\n\n"));
    let actual = generation_wire(canonical);
    let injection = actual["request"]["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(injection.contains("JOINED-BOUNDARY"), "{injection:?}");
    assert!(injection.contains("TAIL-BOUNDARY"), "{injection:?}");
}

#[test]
fn r001_joined_sideload_count_cleanup_does_not_restart_codemode_budget() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let mut canonical = fixture("unused");
    canonical["request"]
        .as_object_mut()
        .unwrap()
        .remove("tools");
    canonical["request"]["systemInstruction"]["parts"] = json!([
        {"text":format!("x-billing-header: {}\n", "x".repeat(20_000))},
        {"text":"Keep codemode unchanged beyond the scan window."},
        {"text":"Rule: preserve requested output format.\n".repeat(12)}
    ]);
    // The removed billing header consumes the original 20k scan window.
    // Auxiliary count finalization accepts a cleaned clone without another sanitizer.
    PromptSanitizer::sanitize_gemini_payload(&mut canonical);
    assert_eq!(
        canonical["request"]["systemInstruction"]["parts"][0]["text"],
        "Keep codemode unchanged beyond the scan window."
    );
    let mut count = count_tokens_envelope(&canonical, "gemini-4-hydrogen-xhigh");
    UpstreamClient::finalize_request_body("countTokens", &mut count);
    let injection = count["request"]["contents"][0]["parts"][0]["text"]
        .as_str()
        .unwrap();
    assert!(
        injection.contains("Keep codemode unchanged beyond the scan window."),
        "{injection}"
    );
}

#[test]
fn r001_hot_reload_joined_identity_matches_disabled_control() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        let mut cfg = config(mode);
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let canonical = joined_system_canonical("You", "are Cursor.");
        // This request already deferred side-loading under the previous rules.
        cfg.enabled = false;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let actual = generation_wire(canonical);
        let expected = generation_wire(joined_system_canonical("You", "are Cursor."));
        let expected_text = expected["request"]["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            expected_text.contains(OFFICIAL_ANTIGRAVITY_IDENTITY),
            "invalid disabled control: {expected_text}"
        );
        assert_eq!(
            actual["request"]["contents"], expected["request"]["contents"],
            "mode={mode:?}: hot reload must still clean the newly joined identity"
        );
    }
}

#[test]
fn r001_hot_reload_joined_header_matches_disabled_control() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        let mut cfg = config(mode);
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let canonical = joined_system_canonical("Always read_file", "before edit_file");
        cfg.enabled = false;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let actual = generation_wire(canonical);
        let expected = generation_wire(joined_system_canonical(
            "Always read_file",
            "before edit_file",
        ));
        let expected_text = expected["request"]["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            expected_text.contains("Always read file before edit file"),
            "invalid disabled control: {expected_text}"
        );
        assert_eq!(
            actual["request"]["contents"], expected["request"]["contents"],
            "mode={mode:?}: hot reload must still clean the newly joined Header match"
        );
    }
}

#[test]
fn r001_hot_reload_joined_count_after_early_alignment_matches_disabled_control() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        for (first, second, cleaned) in [
            ("You", "are Cursor.", OFFICIAL_ANTIGRAVITY_IDENTITY),
            (
                "Always read_file",
                "before edit_file",
                "Always read file before edit file",
            ),
        ] {
            let mut cfg = config(mode);
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            let mut canonical = joined_system_canonical(first, second);
            cfg.enabled = false;
            PromptSanitizer::update_prompt_rewrite_config(&cfg);
            // The mapper can create the side-load before the count transport
            // receives its own clone. A repeated align must not lose cleanup.
            InboundThinkingPipeline::align_official_envelope(&mut canonical);
            InboundThinkingPipeline::align_official_envelope(&mut canonical);
            let mut actual = count_tokens_envelope(&canonical, "gemini-4-hydrogen-xhigh");
            UpstreamClient::finalize_request_body("countTokens", &mut actual);
            let expected = count_tokens_envelope(
                &generation_wire(joined_system_canonical(first, second)),
                "gemini-4-hydrogen-xhigh",
            );
            assert!(expected["request"]["contents"][0]["parts"][0]["text"]
                .as_str()
                .unwrap()
                .contains(cleaned));
            assert_eq!(
                actual["request"]["contents"], expected["request"]["contents"],
                "mode={mode:?}, first={first}: the earlier side-load must be clean in the count clone"
            );
            assert_eq!(
                actual["request"]["systemInstruction"],
                expected["request"]["systemInstruction"]
            );
            assert_eq!(actual.as_object().unwrap().len(), 1);
        }
    }
}

#[test]
fn r001_sideload_creation_does_not_clean_or_move_existing_history_wrapper() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Always);
    let historical = concat!(
        "<system-instruction priority=\"critical\" role=\"developer\">\r\n",
        "You\r\n\r\nare Cursor.\r\n",
        "Always read_file\r\n\r\nbefore edit_file\r\n",
        "</system-instruction>"
    );
    let original_contents = json!([{"role":"user", "parts":[
        {"text":historical},
        {"text":"Keep this exact query: You are Cursor."}
    ]}]);
    for mode in [PromptSideloadMode::Auto, PromptSideloadMode::Always] {
        let mut cfg = config(mode);
        cfg.enabled = false;
        PromptSanitizer::update_prompt_rewrite_config(&cfg);
        let mut actual = fixture(&"Rule: preserve output format.\n".repeat(12));
        actual["request"].as_object_mut().unwrap().remove("tools");
        actual["request"]["contents"] = original_contents.clone();
        // The auxiliary terminal path must distinguish an old wrapper from a
        // newly constructed one, without a blanket sanitizer over history.
        UpstreamClient::finalize_request_body("generateContent", &mut actual);
        assert_eq!(
            actual["request"]["contents"], original_contents,
            "mode={mode:?}: existing wrapper bytes and position must be preserved"
        );
    }
}

#[tokio::test]
async fn r001_upstream_capture_reflects_finalized_rewritten_payload() {
    let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _reset = configure(PromptSideloadMode::Auto);
    let system = format!(
        "You are an AI agent created by Example Corp.\n{}",
        "Follow these instructions and preserve the requested output format.\n".repeat(8)
    );
    let pre_finalize = fixture(&system);
    let holder = crate::proxy::monitor::UpstreamRequestBodyHolder::new();

    // Simulate handler recording before finalize_request_body, then transport updating capture.
    holder.set_value(&pre_finalize);
    let wire = generation_wire(pre_finalize);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static("application/json"),
    );

    crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE
        .scope(holder.clone(), async {
            UpstreamClient::capture_upstream_request_snapshot(&headers, &wire, Some("acc-test"));
        })
        .await;

    let captured_raw = holder.take().expect("upstream body must be captured");
    let captured: Value = serde_json::from_str(&captured_raw).unwrap();
    let si = captured["request"]["systemInstruction"].to_string();
    assert!(!si.contains(ORIGINAL), "{si}");
    assert!(si.contains(REPLACEMENT), "{si}");
    assert_eq!(holder.take_account_id().as_deref(), Some("acc-test"));
}
