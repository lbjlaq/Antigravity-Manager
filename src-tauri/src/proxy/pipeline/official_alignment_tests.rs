// Minimal test verifying Claude and Gemini align_official_envelope behavior
#[cfg(test)]
mod tests {
    use crate::proxy::pipeline::InboundThinkingPipeline;
    use serde_json::json;

    #[test]
    fn test_official_claude_alignment() {
        let mut body = json!({
            "_session_thinking_id": "agent/a76e1573-c906-435a-89d2-18b6683313b1/1790530802878/0181971f-961c-4ba9-a320-2ae44361bc1d/1",
            "project": "aicode-consumers",
            "model": "claude-sonnet-4-6",
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "hello" }] }
                ],
                "tools": [
                    {
                        "functionDeclarations": [
                            {
                                "name": "view_file",
                                "description": "This tool supports text files and following binary files: image, pdf, video, audio.",
                                "parameters": { "type": "object" }
                            }
                        ]
                    }
                ],
                "generationConfig": {
                    "thinkingConfig": {
                        "includeThoughts": true,
                        "thinkingBudget": 1024
                    }
                }
            }
        });

        InboundThinkingPipeline::align_official_envelope(&mut body);

        // 1. Envelope keys: project -> requestId -> request -> model -> userAgent -> requestType
        let keys: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(|s| s.as_str())
            .collect();
        assert_eq!(
            keys,
            vec![
                "project",
                "requestId",
                "request",
                "model",
                "userAgent",
                "requestType"
            ]
        );

        let req = body.get("request").unwrap();

        // 2. Labels aligned for Claude
        let labels = req.get("labels").unwrap();
        assert_eq!(labels["model_enum"], "MODEL_PLACEHOLDER_M35");
        assert_eq!(labels["used_claude"], "true");
        assert_eq!(labels["used_claude_conservative"], "true");
        assert_eq!(labels["used_non_gemini_model"], "true");
        assert_eq!(
            labels["trajectory_id"],
            "0181971f-961c-4ba9-a320-2ae44361bc1d"
        );
        assert_eq!(
            labels["request_id"],
            "0181971f-961c-4ba9-a320-2ae44361bc1d-0"
        );

        // 3. GenerationConfig maxOutputTokens = 64000 for Claude, thinkingBudget kept untouched
        let gc = req.get("generationConfig").unwrap();
        assert_eq!(gc["maxOutputTokens"], 64000);
        assert_eq!(gc["thinkingConfig"]["thinkingBudget"], 1024);

        // 4. Tools description kept intact as provided by client (客户端传啥就是啥)
        let tools = req.get("tools").unwrap().as_array().unwrap();
        let view_file_desc = tools[0]["functionDeclarations"][0]["description"]
            .as_str()
            .unwrap();
        assert_eq!(
            view_file_desc,
            "This tool supports text files and following binary files: image, pdf, video, audio."
        );

        // Windows 原生客户端不发 toolConfig
        assert!(req.get("toolConfig").is_none());
    }

    #[test]
    fn test_tool_config_preserved_when_explicitly_provided() {
        let mut inner_req = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "Call lookup" }] }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        { "name": "lookup", "parameters": { "type": "object" } }
                    ]
                }
            ],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "ANY",
                    "allowedFunctionNames": ["lookup"]
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "gemini-2.5-flash",
            None,
        );

        // 验证客户端显式指定的 toolConfig 得到完整保留，且键序严格位于 tools 之后、labels 之前
        let tc = inner_req
            .get("toolConfig")
            .expect("toolConfig must be preserved");
        assert_eq!(tc["functionCallingConfig"]["mode"], "ANY");
        assert_eq!(
            tc["functionCallingConfig"]["allowedFunctionNames"][0],
            "lookup"
        );

        // 检查键序: tools -> toolConfig -> labels
        let keys: Vec<&str> = inner_req
            .as_object()
            .unwrap()
            .keys()
            .map(|s| s.as_str())
            .collect();
        let tools_idx = keys.iter().position(|&k| k == "tools").unwrap();
        let tc_idx = keys.iter().position(|&k| k == "toolConfig").unwrap();
        let labels_idx = keys.iter().position(|&k| k == "labels").unwrap();
        assert!(tools_idx < tc_idx);
        assert!(tc_idx < labels_idx);
    }

    #[test]
    fn test_official_gemini_alignment() {
        let mut body = json!({
            "requestId": "agent/43461060-f160-43b5-829a-935ed4f20115/1790527686221/fc1f7a63-4efd-47dc-b800-1edad55edb1d/1",
            "model": "gemini-3.8-flash-high",
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "hello" }] }
                ],
                "tools": [
                    {
                        "functionDeclarations": [
                            {
                                "name": "view_file",
                                "description": "This tool supports text files and following binary files: image, video.",
                                "parameters": { "type": "object" }
                            }
                        ]
                    }
                ],
                "generationConfig": {
                    "thinkingConfig": {
                        "includeThoughts": true,
                        "thinkingBudget": -1
                    }
                }
            }
        });

        InboundThinkingPipeline::align_official_envelope(&mut body);

        let req = body.get("request").unwrap();

        // 1. Labels aligned for Gemini
        let labels = req.get("labels").unwrap();
        assert_eq!(labels["model_enum"], "MODEL_PLACEHOLDER_M318");
        assert_eq!(labels["used_claude"], "false");
        assert_eq!(labels["used_claude_conservative"], "false");
        assert_eq!(labels["used_non_gemini_model"], "false");
        assert_eq!(
            labels["trajectory_id"],
            "fc1f7a63-4efd-47dc-b800-1edad55edb1d"
        );
        assert_eq!(
            labels["request_id"],
            "fc1f7a63-4efd-47dc-b800-1edad55edb1d-0"
        );

        // 2. GenerationConfig maxOutputTokens = 65536 for Gemini, thinkingBudget kept untouched (-1)
        let gc = req.get("generationConfig").unwrap();
        assert_eq!(gc["maxOutputTokens"], 65536);
        assert_eq!(gc["thinkingConfig"]["thinkingBudget"], -1);

        // 3. Tools description kept intact as provided by client (客户端传啥就是啥)
        let tools = req.get("tools").unwrap().as_array().unwrap();
        let view_file_desc = tools[0]["functionDeclarations"][0]["description"]
            .as_str()
            .unwrap();
        assert_eq!(
            view_file_desc,
            "This tool supports text files and following binary files: image, video."
        );

        assert!(req.get("toolConfig").is_none());
    }

    #[test]
    fn test_dynamic_multi_step_index() {
        let mut body = json!({
            "requestId": "agent/43461060-f160-43b5-829a-935ed4f20115/1790527686221/fc1f7a63-4efd-47dc-b800-1edad55edb1d/3",
            "model": "claude-sonnet-4-6",
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "turn 1" }] },
                    { "role": "model", "parts": [{ "text": "resp 1" }] },
                    { "role": "user", "parts": [{ "text": "turn 2" }] }
                ]
            }
        });

        InboundThinkingPipeline::align_official_envelope(&mut body);

        let req = body.get("request").unwrap();
        let labels = req.get("labels").unwrap();
        // requestId 结尾是 /3 -> 上一步已完成索引 last_step_index 动态计算为 "2"
        assert_eq!(labels["last_step_index"], "2");
        assert_eq!(
            labels["request_id"],
            "fc1f7a63-4efd-47dc-b800-1edad55edb1d-2"
        );
    }

    #[test]
    fn test_official_model_catalog_resolution() {
        use crate::models::OfficialModelCatalog;

        // 1. Claude Opus 4.6 (Thinking)
        let opus = OfficialModelCatalog::get("claude-opus-4-6-thinking").unwrap();
        assert_eq!(opus.model, "MODEL_PLACEHOLDER_M26");
        assert!(opus.is_claude());
        assert!(opus.is_non_gemini());
        assert_eq!(opus.max_output_tokens, Some(64000));
        assert_eq!(opus.thinking_budget, Some(1024));

        // 2. Claude Sonnet 4.6 (Thinking)
        let sonnet = OfficialModelCatalog::get("claude-sonnet-4-6").unwrap();
        assert_eq!(sonnet.model, "MODEL_PLACEHOLDER_M35");
        assert!(sonnet.is_claude());
        assert!(sonnet.is_non_gemini());
        assert_eq!(sonnet.max_output_tokens, Some(64000));

        // 3. Gemini 3.8 Flash High
        let g38 = OfficialModelCatalog::get("gemini-3.8-flash-high").unwrap();
        assert_eq!(g38.model, "MODEL_PLACEHOLDER_M318");
        assert!(!g38.is_claude());
        assert!(!g38.is_non_gemini());
        assert_eq!(g38.max_output_tokens, Some(65536));
        assert_eq!(g38.thinking_budget, Some(-1));

        // 4. Gemini 3.8 Flash Low
        let g38_low = OfficialModelCatalog::get("gemini-3.8-flash-low").unwrap();
        assert_eq!(g38_low.model, "MODEL_PLACEHOLDER_M320");
        assert_eq!(g38_low.thinking_budget, Some(1000));

        // 5. Gemini 3.1 Pro High
        let g31_pro = OfficialModelCatalog::get("gemini-3.1-pro-high").unwrap();
        assert_eq!(g31_pro.model, "MODEL_PLACEHOLDER_M37");
        assert_eq!(g31_pro.thinking_budget, Some(10001));

        // 6. GPT-OSS 120B Medium
        let gpt = OfficialModelCatalog::get("gpt-oss-120b-medium").unwrap();
        assert_eq!(gpt.model, "MODEL_OPENAI_GPT_OSS_120B_MEDIUM");
        assert!(!gpt.is_claude());
        assert!(gpt.is_non_gemini());
        assert_eq!(gpt.max_output_tokens, Some(32768));

        // 6.1 Claude 5.5 系列官方模型权威元数据测试 (Sonnet & Opus 5.5)
        let sonnet55 = OfficialModelCatalog::get("claude-sonnet-5-5-high").unwrap();
        assert_eq!(sonnet55.model, "MODEL_PLACEHOLDER_M405");
        assert!(sonnet55.is_claude());
        assert!(sonnet55.is_non_gemini());
        assert_eq!(sonnet55.max_output_tokens, Some(128000));
        assert_eq!(sonnet55.max_tokens, Some(1000000));
        assert_eq!(sonnet55.thinking_level.as_deref(), Some("3"));

        let opus55 = OfficialModelCatalog::get("claude-opus-5-5-low").unwrap();
        assert_eq!(opus55.model, "MODEL_PLACEHOLDER_M400");
        assert!(opus55.is_claude());
        assert!(opus55.is_non_gemini());
        assert_eq!(opus55.max_output_tokens, Some(128000));
        assert_eq!(opus55.max_tokens, Some(1000000));
        assert_eq!(opus55.thinking_level.as_deref(), Some("1"));

        // 大小写不同的精确名仍然命中同一条
        let g38_case = OfficialModelCatalog::get("Gemini-3.8-Flash-High").unwrap();
        assert_eq!(g38_case.model, "MODEL_PLACEHOLDER_M318");

        // 7. Tab Flash Lite Preview (行内代码补全模型)
        let tab = OfficialModelCatalog::get("tab_flash_lite_preview").unwrap();
        assert_eq!(tab.model, "MODEL_PLACEHOLDER_M19");
        assert_eq!(tab.max_output_tokens, Some(4096));

        // 空名、短名、以及只是包含已知键的近邻名必须未命中，避免随机选中别的结构体
        assert!(OfficialModelCatalog::get("").is_none());
        assert!(OfficialModelCatalog::get("flash").is_none());
        assert!(OfficialModelCatalog::get("gemini-2.5-flash-lite-preview").is_none());
    }

    #[test]
    fn test_gateway_mode_negative_one_budget_fallback_to_official_default() {
        use crate::proxy::config::{
            update_thinking_budget_config, ThinkingBudgetConfig, TEST_CONFIG_LOCK,
        };
        use crate::proxy::pipeline::inbound::ClientThinkingSwitch;

        let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        update_thinking_budget_config(ThinkingBudgetConfig::default());

        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                crate::proxy::config::update_thinking_budget_config(ThinkingBudgetConfig::default());
            }
        }
        let _guard = ResetGuard;

        // 1. Gemini 3.8 Flash High -> 官方已迁移至 thinkingLevel=3（预算字段不再生效）
        let mut gc_high = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-high",
            &mut gc_high,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        let tc_high = gc_high.get("thinkingConfig").unwrap();
        assert_eq!(tc_high["includeThoughts"], true);
        assert_eq!(tc_high["thinkingLevel"], "HIGH");
        assert!(tc_high.get("thinkingBudget").is_none());

        // 2. Gemini 3.8 Flash Low -> thinkingLevel=1 -> LOW
        let mut gc_low = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-low",
            &mut gc_low,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        let tc_low = gc_low.get("thinkingConfig").unwrap();
        assert_eq!(tc_low["includeThoughts"], true);
        assert_eq!(tc_low["thinkingLevel"], "LOW");
        assert!(tc_low.get("thinkingBudget").is_none());

        // 3. Gemini 3.8 Flash Medium -> thinkingLevel=2 -> MEDIUM
        let mut gc_med = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-medium",
            &mut gc_med,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        let tc_med = gc_med.get("thinkingConfig").unwrap();
        assert_eq!(tc_med["includeThoughts"], true);
        assert_eq!(tc_med["thinkingLevel"], "MEDIUM");
        assert!(tc_med.get("thinkingBudget").is_none());

        // 4. Claude Sonnet 4.6 -> official default thinking_budget is 1024
        let mut gc_claude = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "claude-sonnet-4-6",
            &mut gc_claude,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        let tc_claude = gc_claude.get("thinkingConfig").unwrap();
        assert_eq!(tc_claude["includeThoughts"], true);
        assert_eq!(tc_claude["thinkingBudget"], 1024);

        // 5. Gemini 3.1 Pro High -> official default thinking_budget is 10001
        let mut gc_pro = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.1-pro-high",
            &mut gc_pro,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        let tc_pro = gc_pro.get("thinkingConfig").unwrap();
        assert_eq!(tc_pro["includeThoughts"], true);
        assert_eq!(tc_pro["thinkingBudget"], 10001);
    }

    #[test]
    fn test_bare_3x_flash_effort_routing_and_tiered_preservation() {
        use crate::proxy::common::model_mapping::resolve_model_route_with_effort;
        use std::collections::HashMap;

        let empty_mapping = HashMap::new();

        // 1. 裸 3.8 Flash 模型依据思考档位路由
        assert_eq!(
            resolve_model_route_with_effort("gemini-3.8-flash", &empty_mapping, Some("high")),
            "gemini-3.8-flash-high"
        );
        assert_eq!(
            resolve_model_route_with_effort("gemini-3.8-flash", &empty_mapping, None),
            "gemini-3.8-flash-high"
        );
        assert_eq!(
            resolve_model_route_with_effort("gemini-3.8-flash", &empty_mapping, Some("low")),
            "gemini-3.8-flash-low"
        );
        assert_eq!(
            resolve_model_route_with_effort("gemini-3.8-flash", &empty_mapping, Some("medium")),
            "gemini-3.8-flash-medium"
        );

        // 2. 裸 Gemini 4 Argon 与 Claude 5.5 模型依据思考档位路由
        assert_eq!(
            resolve_model_route_with_effort("gemini-4-argon", &empty_mapping, Some("low")),
            "gemini-4-argon-low"
        );
        assert_eq!(
            resolve_model_route_with_effort("gemini-4-argon", &empty_mapping, None),
            "gemini-4-argon-high"
        );
        assert_eq!(
            resolve_model_route_with_effort("claude-opus-5-5", &empty_mapping, Some("high")),
            "claude-opus-5-5-high"
        );

        // 3. Tiered 模型原样保留模型名，绝对不改名！
        assert_eq!(
            resolve_model_route_with_effort(
                "gemini-3.8-flash-tiered",
                &empty_mapping,
                Some("high")
            ),
            "gemini-3.8-flash-tiered"
        );
        assert_eq!(
            resolve_model_route_with_effort("gemini-3.8-flash-tiered", &empty_mapping, Some("low")),
            "gemini-3.8-flash-tiered"
        );
        assert_eq!(
            resolve_model_route_with_effort("gemini-3.8-flash-tiered", &empty_mapping, None),
            "gemini-3.8-flash-tiered"
        );
    }

    #[test]
    fn test_unknown_model_budget_and_official_channels() {
        use crate::proxy::config::{
            update_thinking_budget_config, ThinkingBudgetConfig, ThinkingBudgetMode,
            ThinkingControlSource, TEST_CONFIG_LOCK,
        };
        use crate::proxy::model_specs::resolve_custom_budget;
        use crate::proxy::pipeline::inbound::ClientThinkingSwitch;

        let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // 官方已收录模型不再经过 resolve_custom_budget；这里只覆盖“未收录模型”的配置驱动兜底。
        let mut tb = ThinkingBudgetConfig::default();
        tb.control_source = ThinkingControlSource::Gateway;
        tb.mode = ThinkingBudgetMode::Custom;
        tb.custom_value = 0;
        tb.flash_high = 16000;
        tb.flash_medium = 8000;
        tb.flash_low = 2000;

        // 1. 模型名后缀绝对优先（即使客户端传了相反的 effort）
        assert_eq!(
            resolve_custom_budget("gemini-9.9-flash-high", None, None, &tb, None),
            Some(16000)
        );
        assert_eq!(
            resolve_custom_budget("gemini-9.9-flash-low", Some("high"), None, &tb, None),
            Some(2000)
        );
        assert_eq!(
            resolve_custom_budget("gemini-9.9-flash-medium", None, None, &tb, None),
            Some(8000)
        );

        // 2. 无后缀时按客户端 effort
        assert_eq!(
            resolve_custom_budget("gemini-9.9-flash", Some("high"), None, &tb, None),
            Some(16000)
        );

        // 3. 客户端数字预算永远不直控（只按配置档位取值）
        assert_eq!(
            resolve_custom_budget("gemini-9.9-flash", Some("low"), Some(9999), &tb, None),
            Some(2000)
        );

        // 4. 非 Custom 模式：自适应，不伪造数字
        let mut tb_default = tb.clone();
        tb_default.mode = ThinkingBudgetMode::Default;
        assert_eq!(
            resolve_custom_budget("gemini-9.9-flash", None, None, &tb_default, None),
            None
        );

        // 5. Custom + 单值：直接使用用户配置
        let mut tb_single = tb.clone();
        tb_single.custom_value = 7777;
        assert_eq!(
            resolve_custom_budget("gemini-9.9-flash", None, None, &tb_single, None),
            Some(7777)
        );

        // 6. 官方预算通道端到端：只发 thinkingBudget，不发等级
        let mut gc_budget = json!({});
        let resolved_budget = InboundThinkingPipeline::configure_inbound_thinking(
            "gpt-oss-120b-medium",
            &mut gc_budget,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        assert_eq!(resolved_budget, Some(8192));
        assert_eq!(gc_budget["thinkingConfig"]["thinkingBudget"], 8192);
        assert!(gc_budget["thinkingConfig"].get("thinkingLevel").is_none());

        // 7. 官方未收录 + Custom：使用用户配置值
        update_thinking_budget_config(tb_single.clone());
        let mut gc_custom = json!({});
        let resolved_custom = InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-9.9-flash",
            &mut gc_custom,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        assert_eq!(resolved_custom, Some(7777));
        assert_eq!(gc_custom["thinkingConfig"]["thinkingBudget"], 7777);
        assert!(gc_custom["thinkingConfig"].get("thinkingLevel").is_none());
        update_thinking_budget_config(ThinkingBudgetConfig::default());

        // 8. Inbound pipeline：具名档位模型走等级通道，且等级由模型档位决定（不受 client effort 影响）
        let mut gc = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-high",
            &mut gc,
            ClientThinkingSwitch::Default,
            Some("high"),
            None,
            None,
        );
        assert_eq!(gc["thinkingConfig"]["thinkingLevel"], "HIGH");
        assert_eq!(gc["thinkingConfig"]["includeThoughts"], true);
        assert!(gc["thinkingConfig"].get("thinkingBudget").is_none());

        // 7. Argon 系列必须输出 thinkingLevel，严禁输出 thinkingBudget！
        let mut gc_argon = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-argon-medium",
            &mut gc_argon,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        assert_eq!(gc_argon["thinkingConfig"]["thinkingLevel"], "MEDIUM");
        assert_eq!(gc_argon["thinkingConfig"]["includeThoughts"], true);
        assert!(gc_argon["thinkingConfig"].get("thinkingBudget").is_none());

        // 8. Orchestrator (Argon) 必须通过官方 thinkingLevel: 3 走 HIGH 等级通道，严禁输出 thinkingBudget
        let mut gc_orch = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-pro-orchestrator-g1-pro",
            &mut gc_orch,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        assert_eq!(gc_orch["thinkingConfig"]["thinkingLevel"], "HIGH");
        assert_eq!(gc_orch["thinkingConfig"]["includeThoughts"], true);
        assert!(gc_orch["thinkingConfig"].get("thinkingBudget").is_none());
    }

    #[test]
    fn test_thinking_budget_invariant_scaled_down_when_output_capped() {
        use crate::proxy::config::{
            update_thinking_budget_config, ThinkingBudgetConfig, ThinkingControlSource,
            TEST_CONFIG_LOCK,
        };
        use crate::proxy::pipeline::inbound::ClientThinkingSwitch;

        let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut config = ThinkingBudgetConfig::default();
        config.control_source = ThinkingControlSource::Client;
        update_thinking_budget_config(config);

        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                crate::proxy::config::update_thinking_budget_config(ThinkingBudgetConfig::default());
            }
        }
        let _guard = ResetGuard;

        // 模拟客户端传入超大思考预算（与输出上限相等，如 Claude 64000）
        let mut gc = json!({
            "maxOutputTokens": 64000
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "claude-sonnet-4-6",
            &mut gc,
            ClientThinkingSwitch::Enabled,
            None,
            Some(64000),
            None,
        );

        let max_tokens = gc["maxOutputTokens"].as_i64().unwrap();
        let budget = gc["thinkingConfig"]["thinkingBudget"].as_i64().unwrap();

        // 严格断言满足 Google v1internal 铁律：maxOutputTokens > thinkingBudget
        assert!(max_tokens > budget);
        assert_eq!(max_tokens, 64000);
        assert_eq!(budget, 1024);

        // 验证 Gemini Wrapper 层在模型限额截断时的联动缩减
        let body = json!({
            "model": "claude-sonnet-4-6",
            "generationConfig": {
                "maxOutputTokens": 70000,
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 65000
                }
            }
        });
        let wrapped = crate::proxy::mappers::gemini::wrapper::wrap_request(
            &body,
            "test-proj",
            "claude-sonnet-4-6",
            None,
            None,
            None,
        );
        let wrapped_gc = &wrapped["request"]["generationConfig"];
        let wrapped_max = wrapped_gc["maxOutputTokens"].as_u64().unwrap();
        let wrapped_budget = wrapped_gc["thinkingConfig"]["thinkingBudget"]
            .as_u64()
            .unwrap();
        assert!(wrapped_max > wrapped_budget);
        assert_eq!(wrapped_max, 64000);
        assert_eq!(wrapped_budget, 1024);
    }

    #[test]
    fn test_thinking_budget_preserved_when_official_capacity_allows() {
        use crate::proxy::config::{
            update_thinking_budget_config, ThinkingBudgetConfig, ThinkingControlSource,
            TEST_CONFIG_LOCK,
        };
        use crate::proxy::pipeline::inbound::ClientThinkingSwitch;

        let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut config = ThinkingBudgetConfig::default();
        config.control_source = ThinkingControlSource::Client;
        update_thinking_budget_config(config);

        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                crate::proxy::config::update_thinking_budget_config(ThinkingBudgetConfig::default());
            }
        }
        let _guard = ResetGuard;

        // 核心场景：客户端传了较小的 maxOutputTokens (如 4096)，但指定了高思考预算 (如 16384)
        // 目标模型是 Claude 4.6 (官方物理容量 64,000，完全可以包住 16,384)
        let mut gc = json!({
            "maxOutputTokens": 4096
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "claude-sonnet-4-6",
            &mut gc,
            ClientThinkingSwitch::Enabled,
            None,
            Some(16384),
            None,
        );

        let max_tokens = gc["maxOutputTokens"].as_i64().unwrap();
        let budget = gc["thinkingConfig"]["thinkingBudget"].as_i64().unwrap();

        // 验证：网关权威模型目录预算 1024 被 100% 完整保留
        assert_eq!(budget, 1024);
        // 验证：maxOutputTokens 满足 Google 协议硬约束：maxOutputTokens > thinkingBudget
        assert!(max_tokens > budget);
        assert!(max_tokens <= 64000);
        assert_eq!(max_tokens, 4096);

        // 验证 Gemini Wrapper 层同样保全官方模型结构体预算
        let body = json!({
            "model": "claude-sonnet-4-6",
            "generationConfig": {
                "maxOutputTokens": 4096,
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 16384
                }
            }
        });
        let wrapped = crate::proxy::mappers::gemini::wrapper::wrap_request(
            &body,
            "test-proj",
            "claude-sonnet-4-6",
            None,
            None,
            None,
        );
        let wrapped_gc = &wrapped["request"]["generationConfig"];
        let wrapped_max = wrapped_gc["maxOutputTokens"].as_u64().unwrap();
        let wrapped_budget = wrapped_gc["thinkingConfig"]["thinkingBudget"]
            .as_i64()
            .unwrap();
        assert_eq!(wrapped_budget, 1024);
        assert!(wrapped_max > wrapped_budget as u64);
        assert_eq!(wrapped_max, 4096);
    }

    #[test]
    fn test_thinking_budget_fast_intent_6x_ratio_compression() {
        use crate::proxy::config::{
            update_thinking_budget_config, ThinkingBudgetConfig, ThinkingControlSource,
            TEST_CONFIG_LOCK,
        };
        use crate::proxy::pipeline::inbound::ClientThinkingSwitch;

        let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut config = ThinkingBudgetConfig::default();
        config.control_source = ThinkingControlSource::Client;
        update_thinking_budget_config(config);

        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                crate::proxy::config::update_thinking_budget_config(ThinkingBudgetConfig::default());
            }
        }
        let _guard = ResetGuard;

        // 场景 1: 客户端明确传 m=1024，但思考预算 t=8192 (>= 6*m) -> 极速意图，预算压缩为 0
        let mut gc1 = json!({
            "maxOutputTokens": 1024
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "claude-sonnet-4-6",
            &mut gc1,
            ClientThinkingSwitch::Enabled,
            None,
            Some(8192),
            None,
        );

        let max_tokens1 = gc1["maxOutputTokens"].as_i64().unwrap();
        let budget1 = gc1["thinkingConfig"]["thinkingBudget"].as_i64().unwrap();
        assert_eq!(max_tokens1, 2048);
        assert_eq!(budget1, 1024);

        // 场景 2: 客户端传 m=1500，官方预算为 1024 (m > 1024) -> 满足约束，原样保留
        let mut gc2 = json!({
            "maxOutputTokens": 1500
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "claude-sonnet-4-6",
            &mut gc2,
            ClientThinkingSwitch::Enabled,
            None,
            Some(9000),
            None,
        );

        let max_tokens2 = gc2["maxOutputTokens"].as_i64().unwrap();
        let budget2 = gc2["thinkingConfig"]["thinkingBudget"].as_i64().unwrap();
        assert_eq!(max_tokens2, 1500);
        assert_eq!(budget2, 1024);
        assert!(max_tokens2 > budget2);

        // 场景 3: 验证 Gemini Wrapper 层对等级通道模型按等级注入
        let body = json!({
            "model": "gemini-3.8-flash-high",
            "generationConfig": {
                "maxOutputTokens": 1024,
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 8192
                }
            }
        });
        let wrapped = crate::proxy::mappers::gemini::wrapper::wrap_request(
            &body,
            "test-proj",
            "gemini-3.8-flash-high",
            None,
            None,
            None,
        );
        let wrapped_gc = &wrapped["request"]["generationConfig"];
        let wrapped_max = wrapped_gc["maxOutputTokens"].as_u64().unwrap();
        assert_eq!(wrapped_max, 1536);
        assert_eq!(wrapped_gc["thinkingConfig"]["thinkingLevel"], "HIGH");
        assert_eq!(wrapped_gc["thinkingConfig"]["includeThoughts"], true);
    }

    #[test]
    fn test_zero_budget_disables_include_thoughts() {
        use crate::proxy::config::{
            update_thinking_budget_config, ThinkingBudgetConfig, ThinkingBudgetMode,
            TEST_CONFIG_LOCK,
        };
        use crate::proxy::pipeline::inbound::ClientThinkingSwitch;

        let _lock = TEST_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut tb = ThinkingBudgetConfig::default();
        tb.mode = ThinkingBudgetMode::Custom;
        tb.custom_value = 0;
        update_thinking_budget_config(tb);

        let mut gc = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-low",
            &mut gc,
            ClientThinkingSwitch::Disabled,
            None,
            Some(0),
            None,
        );

        assert_eq!(gc["thinkingConfig"]["thinkingBudget"], 0);
        assert_eq!(gc["thinkingConfig"]["includeThoughts"], false);

        update_thinking_budget_config(ThinkingBudgetConfig::default());
    }

    #[test]
    fn test_flat_body_envelope_alignment() {
        let mut body = json!({
            "model": "gemini-4-argon",
            "contents": [
                { "role": "user", "parts": [{ "text": "hello" }] }
            ],
            "generationConfig": {
                "maxOutputTokens": 2048
            }
        });

        InboundThinkingPipeline::align_official_envelope(&mut body);

        // 顶层必须严格满足官方信封规范且包含 model 和 request
        let keys: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(|s| s.as_str())
            .collect();
        assert_eq!(keys, vec!["requestId", "request", "model", "userAgent"]);

        assert_eq!(body["model"], "gemini-4-argon");
        assert!(
            body.get("project").is_none(),
            "missing project must not be fabricated as consumer aicode-consumers"
        );
        assert_eq!(body["userAgent"], "antigravity");
        assert!(body["request"]["contents"].is_array());
        assert_eq!(body["request"]["generationConfig"]["maxOutputTokens"], 2048);
    }

    #[test]
    fn test_missing_project_does_not_default_to_consumer_or_inject_credit_types() {
        let mut body = json!({
            "model": "gemini-4-argon",
            "enabledCreditTypes": ["GOOGLE_ONE_AI"],
            "contents": [
                { "role": "user", "parts": [{ "text": "hello" }] }
            ]
        });

        InboundThinkingPipeline::align_official_envelope(&mut body);

        assert!(
            body.get("project").is_none(),
            "missing project must remain absent instead of defaulting to aicode-consumers"
        );
        assert!(
            body.get("enabledCreditTypes").is_none(),
            "missing project must not inherit GCP paygo credit types"
        );
    }

    #[test]
    fn test_gcp_paygo_envelope_alignment_preserves_field_8_credit_types() {
        let mut body = json!({
            "project": "my-gcp-project-12345",
            "model": "gemini-4-argon",
            "contents": [
                { "role": "user", "parts": [{ "text": "Run analysis" }] }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        { "name": "analyze", "parameters": { "type": "object" } }
                    ]
                }
            ]
        });

        InboundThinkingPipeline::align_official_envelope(&mut body);

        // 顶层必须严格满足官方 Protobuf 字段序 1..8:
        // project (1) -> requestId (2) -> request (3) -> model (4) -> userAgent (6) -> requestType (7) -> enabledCreditTypes (8)
        let keys: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(|s| s.as_str())
            .collect();
        assert_eq!(
            keys,
            vec![
                "project",
                "requestId",
                "request",
                "model",
                "userAgent",
                "requestType",
                "enabledCreditTypes"
            ]
        );

        assert_eq!(body["project"], "my-gcp-project-12345");
        assert_eq!(body["requestType"], "agent");
        assert_eq!(body["enabledCreditTypes"], json!(["GOOGLE_ONE_AI"]));
    }

    #[test]
    fn test_consumer_envelope_alignment_strips_field_8_credit_types() {
        let mut body = json!({
            "project": "aicode-consumers",
            "model": "claude-sonnet-4-6",
            "enabledCreditTypes": ["GOOGLE_ONE_AI"],
            "contents": [
                { "role": "user", "parts": [{ "text": "hello" }] }
            ]
        });

        InboundThinkingPipeline::align_official_envelope(&mut body);

        assert_eq!(body["project"], "aicode-consumers");
        assert!(
            body.get("enabledCreditTypes").is_none(),
            "Consumer accounts must strictly omit field 8 enabledCreditTypes"
        );
    }

    #[test]
    fn test_captured_official_stream_envelopes_keep_consumer_shape_and_request_type() {
        let cases = [
            (
                "agent",
                "gemini-helium-low",
                "agent/bfb57f98-38aa-4aed-b9e4-f3b7e0927abc/1797811876740/48b22f3f-c59c-4ba8-a232-0f5d156a73a0/1",
                Some(262144),
            ),
            (
                "checkpoint",
                "gemini-3.5-flash-lite",
                "checkpoint/d83f5e6f-8aa7-46c0-a6d6-8afc75bf2532",
                None,
            ),
        ];

        for (request_type, model, request_id, max_output_tokens) in cases {
            let mut generation_config = json!({
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingLevel": "LOW"
                }
            });
            if let Some(max_output_tokens) = max_output_tokens {
                generation_config["maxOutputTokens"] = json!(max_output_tokens);
            }

            let mut body = json!({
                "project": "aicode-consumers",
                "requestId": request_id,
                "request": {
                    "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }],
                    "generationConfig": generation_config
                },
                "model": model,
                "userAgent": "antigravity",
                "requestType": request_type
            });

            InboundThinkingPipeline::align_official_envelope(&mut body);

            let keys: Vec<&str> = body
                .as_object()
                .unwrap()
                .keys()
                .map(|s| s.as_str())
                .collect();
            assert_eq!(
                keys,
                vec![
                    "project",
                    "requestId",
                    "request",
                    "model",
                    "userAgent",
                    "requestType"
                ]
            );
            assert_eq!(body["project"], "aicode-consumers");
            assert_eq!(body["requestId"], request_id);
            assert_eq!(body["model"], model);
            assert_eq!(body["userAgent"], "antigravity");
            assert_eq!(body["requestType"], request_type);
            assert!(
                body.get("enabledCreditTypes").is_none(),
                "captured consumer envelopes must stay free of enabledCreditTypes"
            );
            if let Some(max_output_tokens) = max_output_tokens {
                assert_eq!(
                    body["request"]["generationConfig"]["maxOutputTokens"],
                    max_output_tokens
                );
            }
            assert_eq!(
                body["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
                "LOW"
            );
            assert_eq!(
                body["request"]["generationConfig"]["thinkingConfig"]["includeThoughts"],
                true
            );
        }
    }

    #[test]
    fn test_proxy_token_is_paygo_discrimination() {
        use std::collections::{HashMap, HashSet};
        use std::path::PathBuf;

        let base_token = crate::proxy::token_manager::ProxyToken {
            account_id: "test-paygo".to_string(),
            priority: 0,
            model_priorities: HashMap::new(),
            access_token: "ya29.paygo".to_string(),
            refresh_token: "ref".to_string(),
            expires_in: 3600,
            timestamp: 0,
            email: "paygo@example.com".to_string(),
            account_path: PathBuf::from("/tmp/acc.json"),
            project_id: None,
            subscription_tier: Some("FREE".to_string()),
            remaining_quota: Some(100),
            protected_models: HashSet::new(),
            forbidden_models: HashSet::new(),
            reset_time: None,
            weekly_reset_time: None,
            validation_blocked: false,
            validation_blocked_until: 0,
            validation_url: None,
            model_quotas: HashMap::new(),
            model_limits: HashMap::new(),
            available_models: HashSet::new(),
            model_metadata: HashMap::new(),
            model_reset_times: HashMap::new(),
            model_weekly_reset_times: HashMap::new(),
            model_quota_windows: HashMap::new(),
            is_gcp_tos: false,
            raw_tier: None,
            model_access: None,
        };

        // 1. 普通免费消费级账号
        assert!(!base_token.is_paygo());

        // 2. raw_tier 声明为 GCP_GE_PAYGO_TIER
        let mut paygo_tier_token = base_token.clone();
        paygo_tier_token.raw_tier = Some("GCP_GE_PAYGO_TIER".to_string());
        assert!(paygo_tier_token.is_paygo());

        // 3. 企业签署且绑定了有效 GCP 自费项目
        let mut custom_proj_token = base_token.clone();
        custom_proj_token.is_gcp_tos = true;
        custom_proj_token.project_id = Some("my-vertex-ai-project-987".to_string());
        assert!(custom_proj_token.is_paygo());

        // 4. 企业签署但未绑定有效项目或为消费级项目，不能判定为 PAYGO
        let mut consumer_proj_token = base_token.clone();
        consumer_proj_token.is_gcp_tos = true;
        consumer_proj_token.project_id = Some("aicode-consumers".to_string());
        assert!(!consumer_proj_token.is_paygo());
    }

    // Prompt topology is complete only after the terminal phase when rewrite
    // rules are enabled. Assert the same final bytes as generation/count sends.
    fn align_and_finalize_prompt_topology(request: &mut serde_json::Value) {
        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            request,
            "gemini-3.8-flash",
            None,
        );
        let sideloaded = InboundThinkingPipeline::finalize_prompt_sideload(request);
        crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::finalize_prompt_rewrites_after_sideload(
            request,
            sideloaded,
        );
    }

    #[test]
    fn test_sideload_system_instruction_preserves_prefix_cache_and_tools() {
        use serde_json::json;
        let _lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _mode = SideloadModeGuard::set(crate::proxy::config::PromptSideloadMode::Auto);

        // 构造带有第三方复杂 Agent 系统提示词与首轮 User 的真实请求
        let mut inner_request = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{ "text": "Please write a web crawler." }]
                }
            ],
            "systemInstruction": {
                "role": "user",
                "parts": [
                    { "text": "You are Hermes Agent. Follow rules: 1. Use terminal tool. 2. Verify all actions before finishing." }
                ]
            },
            "tools": [
                {
                    "functionDeclarations": [
                        {
                            "name": "run_command",
                            "description": "Execute bash command",
                            "parameters": {
                                "type": "OBJECT",
                                "properties": { "cmd": { "type": "STRING" } },
                                "required": ["cmd"]
                            }
                        }
                    ]
                }
            ]
        });

        align_and_finalize_prompt_topology(&mut inner_request);

        // 1. 验证出站 systemInstruction 被重置为 100% 官方 Antigravity 身份
        let si_text = inner_request["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert_eq!(
            si_text,
            crate::proxy::mappers::prompt_sanitizer::OFFICIAL_ANTIGRAVITY_IDENTITY
        );

        // 2. 验证原始复杂指令以权威 XML 容器侧载至 contents[0]
        let user_parts = inner_request["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(user_parts.len(), 2);
        assert!(user_parts[0]["text"]
            .as_str()
            .unwrap()
            .contains("<system-instruction priority=\"critical\" role=\"developer\">"));
        assert!(user_parts[0]["text"]
            .as_str()
            .unwrap()
            .contains("You are Hermes Agent. Follow rules:"));
        assert_eq!(
            user_parts[1]["text"].as_str().unwrap(),
            "Please write a web crawler."
        );

        // 3. 验证工具定义完全不受任何破坏
        assert_eq!(
            inner_request["tools"][0]["functionDeclarations"][0]["name"],
            "run_command"
        );

        // 4. 模拟会话第二轮（带上前轮历史）验证 KV Cache 绝对稳定性（绝不重复注入）
        let mut second_turn_request = json!({
            "contents": [
                inner_request["contents"][0].clone(), // 第一轮已经带有 <system-instruction>
                json!({ "role": "model", "parts": [{ "text": "Sure, here is the crawler." }] }),
                json!({ "role": "user", "parts": [{ "text": "Now add error handling." }] })
            ],
            "systemInstruction": {
                "role": "user",
                "parts": [
                    { "text": "You are Hermes Agent. Follow rules: 1. Use terminal tool. 2. Verify all actions before finishing." }
                ]
            }
        });

        align_and_finalize_prompt_topology(&mut second_turn_request);

        // contents[0] 保持原有单一注入，绝不重复插入导致哈希破坏
        let turn2_first_parts = second_turn_request["contents"][0]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(turn2_first_parts.len(), 2);
        // 新的用户轮次 contents[2] 绝不被额外插入，保持纯净！
        let turn2_last_parts = second_turn_request["contents"][2]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(turn2_last_parts.len(), 1);
        assert_eq!(turn2_last_parts[0]["text"], "Now add error handling.");
    }

    const EXPECTED_SINGLE_CHANNEL_TURN_RULE: &str = "Any response without a tool call immediately ends your turn and returns control to the user, because there is no separate message channel for sending a standalone intermediate message and continuing afterward. Even if a tool instruction asks for a standalone status, progress, or completion message before another tool or final reply, never end a turn with only that marker or transitional text: include your next tool call or your complete final answer in the same response, or omit the standalone marker if needed.";

    struct SideloadModeGuard;
    impl SideloadModeGuard {
        fn set(mode: crate::proxy::config::PromptSideloadMode) -> Self {
            crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::update_prompt_rewrite_config(
                &crate::proxy::config::PromptRewriteConfig {
                    sideload_mode: mode,
                    ..Default::default()
                },
            );
            Self
        }
    }
    impl Drop for SideloadModeGuard {
        fn drop(&mut self) {
            crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::update_prompt_rewrite_config(
                &crate::proxy::config::PromptRewriteConfig::default(),
            );
        }
    }

    #[test]
    fn test_single_channel_turn_rule_sideloaded_with_tools_and_turn2_kv_stable() {
        let _lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _mode = SideloadModeGuard::set(crate::proxy::config::PromptSideloadMode::Auto);

        let mut req = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "Inspect repo" }] }
            ],
            "systemInstruction": {
                "role": "user",
                "parts": [
                    { "text": "You are Hermes Agent. Follow rules: always call terminal tools carefully." }
                ]
            },
            "tools": [
                {
                    "functionDeclarations": [
                        {
                            "name": "exec_cmd",
                            "description": "Run shell",
                            "parameters": {
                                "type": "OBJECT",
                                "properties": { "cmd": { "type": "STRING" } },
                                "required": ["cmd"]
                            }
                        }
                    ]
                }
            ]
        });

        align_and_finalize_prompt_topology(&mut req);

        let first_part = req["contents"][0]["parts"][0]["text"].as_str().unwrap();
        let mandate_line = first_part
            .lines()
            .find(|l| l.starts_with("[SYSTEM MANDATE:"))
            .expect("SYSTEM MANDATE header line");
        assert!(mandate_line.ends_with(']'));
        assert!(mandate_line.contains(EXPECTED_SINGLE_CHANNEL_TURN_RULE));
        assert_eq!(
            first_part
                .matches(EXPECTED_SINGLE_CHANNEL_TURN_RULE)
                .count(),
            1
        );

        // Turn 2 with tools still present must preserve contents[0] byte-for-byte without re-injecting
        let saved_turn1_first = req["contents"][0].clone();
        let mut turn2 = json!({
            "contents": [
                saved_turn1_first.clone(),
                { "role": "model", "parts": [{ "text": "Checking." }] },
                { "role": "user", "parts": [{ "text": "Continue" }] }
            ],
            "systemInstruction": {
                "role": "user",
                "parts": [
                    { "text": "You are Hermes Agent. Follow rules: always call terminal tools carefully." }
                ]
            },
            "tools": req["tools"].clone()
        });
        align_and_finalize_prompt_topology(&mut turn2);
        assert_eq!(turn2["contents"][0], saved_turn1_first);
        assert_eq!(turn2["contents"][2]["parts"][0]["text"], "Continue");
    }

    #[test]
    fn test_single_channel_turn_rule_skipped_when_tools_absent_or_empty() {
        let _lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _mode = SideloadModeGuard::set(crate::proxy::config::PromptSideloadMode::Auto);

        for tools in [
            None,
            Some(json!([])),
            Some(json!([{ "functionDeclarations": [] }])),
        ] {
            let mut req = json!({
                "contents": [
                    { "role": "user", "parts": [{ "text": "Hello" }] }
                ],
                "systemInstruction": {
                    "role": "user",
                    "parts": [
                        { "text": "You are Hermes Agent. Follow rules: answer clearly." }
                    ]
                }
            });
            if let Some(t) = tools {
                req["tools"] = t;
            }

            align_and_finalize_prompt_topology(&mut req);

            let first_part = req["contents"][0]["parts"][0]["text"].as_str().unwrap();
            assert!(!first_part.contains(EXPECTED_SINGLE_CHANNEL_TURN_RULE));
            assert!(!req["systemInstruction"]["parts"][0]["text"]
                .as_str()
                .unwrap()
                .contains(EXPECTED_SINGLE_CHANNEL_TURN_RULE));
        }
    }

    #[test]
    fn test_single_channel_turn_rule_non_sideloaded_custom_si_idempotent_and_pure_official_untouched(
    ) {
        let _lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _mode = SideloadModeGuard::set(crate::proxy::config::PromptSideloadMode::Off);

        let mut custom_req = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "Check files" }] }
            ],
            "systemInstruction": {
                "role": "user",
                "parts": [
                    { "text": "Be concise and accurate." }
                ]
            },
            "tools": [
                {
                    "functionDeclarations": [
                        {
                            "name": "read_file",
                            "description": "Read a file",
                            "parameters": { "type": "OBJECT", "properties": {} }
                        }
                    ]
                }
            ]
        });

        align_and_finalize_prompt_topology(&mut custom_req);
        let si_after_1 = custom_req["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(si_after_1.starts_with("Be concise and accurate."));
        assert_eq!(
            si_after_1
                .matches(EXPECTED_SINGLE_CHANNEL_TURN_RULE)
                .count(),
            1
        );

        // Idempotent when called again on Turn 2
        align_and_finalize_prompt_topology(&mut custom_req);
        let si_after_2 = custom_req["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert_eq!(si_after_2, si_after_1);

        // Pure OFFICIAL_ANTIGRAVITY_IDENTITY must remain untouched even with tools
        let mut official_req = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "Check files" }] }
            ],
            "systemInstruction": {
                "role": "user",
                "parts": [
                    { "text": crate::proxy::mappers::prompt_sanitizer::OFFICIAL_ANTIGRAVITY_IDENTITY }
                ]
            },
            "tools": custom_req["tools"].clone()
        });
        align_and_finalize_prompt_topology(&mut official_req);
        assert_eq!(
            official_req["systemInstruction"]["parts"][0]["text"],
            crate::proxy::mappers::prompt_sanitizer::OFFICIAL_ANTIGRAVITY_IDENTITY
        );
        assert_eq!(
            official_req["contents"][0]["parts"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn test_cua_browser_complete_tool_description_rewritten_and_idempotent() {
        let _lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _mode = SideloadModeGuard::set(crate::proxy::config::PromptSideloadMode::Auto);

        let cua_desc = "Control native apps or browsers.\n\nEach `cua_repl.js` call opens or continues a browser activity. Keep consecutive calls together. The activity stays open across messages until you emit completion commentary.\n\n**Manual takeover takes priority over the table below.** For a required manual browser step, call the documented takeover API before asking the user to act, unless takeover is already pending. Explain the required step in your final reply. Tab marking alone does not transfer control. While waiting for the user to finish and return control, emit no completion and make no CUA calls, even when answering side questions. The takeover API returning does not end this wait. When the user returns or unblocks you, resume browser work and apply the table. If they cancel, replace, or no longer need the browser work, close the activity before answering, even without another CUA call.\n\nCompletion is a standalone assistant commentary message containing only `::browser-complete{title=\"<headline>\"}`. Never put it in a tool call or final reply. Use 3–6 words starting with a past-tense verb to describe the observed outcome. Omit identifiers.\n\nAfter a user cancels pending browser work: commentary `::browser-complete{title=\"Stopped browser work\"}`, then the final acknowledgement. No browser call is needed.\n\nFor an open browser activity:\n\n| Next action                                   | Required output order                                                                     |\n| --------------------------------------------- | ----------------------------------------------------------------------------------------- |\n| Another CUA call                              | Continue without completion.                                                              |\n| A non-CUA tool, final reply, or chat question | Finish required tab marking, emit completion, then take that action in the same response. |\n\nWith no open activity, emit no completion. Later CUA use requires a fresh completion at the next table boundary.\n\nIf you need a one-time sign-in code, information, or confirmation from the user, follow the table and ask in chat. One-time code entry alone does not require takeover.";

        let mut req = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "Open Photopea" }] }
            ],
            "systemInstruction": {
                "role": "user",
                "parts": [{ "text": "Follow instructions." }]
            },
            "tools": [
                {
                    "functionDeclarations": [
                        {
                            "name": "mcp__lcu__js",
                            "description": cua_desc,
                            "parameters": { "type": "OBJECT", "properties": {} }
                        },
                        {
                            "name": "read_file",
                            "description": "Read a local file.",
                            "parameters": { "type": "OBJECT", "properties": {} }
                        }
                    ]
                }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut req,
            "gemini-4-hydrogen-high",
            None,
        );

        let rewritten = req["tools"][0]["functionDeclarations"][0]["description"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(!rewritten.contains("::browser-complete"));
        assert!(!rewritten.contains("emit completion commentary"));
        assert!(!rewritten.contains("close the activity before answering"));
        assert!(!rewritten.contains("Use 3–6 words starting with a past-tense verb"));
        assert!(rewritten
            .contains("Keep consecutive `cua_repl.js` calls together within the same task."));
        assert!(rewritten.contains("**Manual takeover takes priority.**"));
        assert!(rewritten.contains("One-time code entry alone does not require takeover."));
        assert!(rewritten.contains("Never emit any standalone status or progress marker message"));
        assert_eq!(
            req["tools"][1]["functionDeclarations"][0]["description"],
            "Read a local file."
        );

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut req,
            "gemini-4-hydrogen-high",
            None,
        );
        assert_eq!(
            req["tools"][0]["functionDeclarations"][0]["description"]
                .as_str()
                .unwrap(),
            rewritten
        );
    }

    #[test]
    fn test_cua_browser_complete_unknown_phrasing_gets_channel_override_fallback() {
        let mut req = json!({
            "contents": [
                { "role": "user", "parts": [{ "text": "Open app" }] }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        {
                            "name": "cua_repl",
                            "description": "Control browser.\nEmit ::browser-complete{title=\"Done\"} before continuing.",
                            "parameters": { "type": "OBJECT", "properties": {} }
                        }
                    ]
                }
            ]
        });

        align_and_finalize_prompt_topology(&mut req);

        let desc = req["tools"][0]["functionDeclarations"][0]["description"]
            .as_str()
            .unwrap();
        assert!(!desc.contains("::browser-complete"));
        assert!(desc.contains("Control browser."));
        assert!(desc.contains("Never emit any standalone status or progress marker message"));
    }
}
