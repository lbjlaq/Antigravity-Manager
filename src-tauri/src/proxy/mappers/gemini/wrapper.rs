// Gemini v1internal 包装/解包
use serde_json::{json, Value};

/// 包装请求体为 v1internal 格式
pub fn wrap_request_v2(
    body: &Value,
    project_id: &str,
    mapped_model: &str,
    account_id: Option<&str>,
    session_id: Option<&str>,
    token: Option<&crate::proxy::token_manager::ProxyToken>, // [NEW] 动态规格注入
    _token_manager: Option<&std::sync::Arc<crate::proxy::TokenManager>>,
    // 内容压缩已不再在网关执行。参数保留，避免改动各协议调用点。
    _upstream: Option<&std::sync::Arc<crate::proxy::upstream::client::UpstreamClient>>,
    upstream_session_id: Option<&str>,
    is_retry: bool,
) -> Value {
    // 优先使用传入的 mapped_model，其次尝试从 body 获取
    let original_model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(mapped_model);

    // 如果 mapped_model 是空的，则使用 original_model
    let final_model_name = if !mapped_model.is_empty() {
        mapped_model
    } else {
        original_model
    };

    // [ADDED v4.1.24] 计算 message_count 供 requestId 使用
    let _message_count = body
        .get("contents")
        .and_then(|c| c.as_array())
        .map(|a| a.len())
        .unwrap_or(1);

    // 复制 body 以便修改；若客户端发送的是已带有 request 包装的报文（如 JeikCode 或直接透传信封），解包出内部 request
    let (mut inner_request, incoming_req_id) = if let Some(req) = body.get("request") {
        if req.is_object() {
            let req_id = body
                .get("requestId")
                .or_else(|| body.get("_session_thinking_id"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            (req.clone(), req_id)
        } else {
            (body.clone(), None)
        }
    } else {
        (body.clone(), None)
    };

    // 深度清理 [undefined] 字符串 (Cherry Studio 等客户端常见注入)
    crate::proxy::mappers::common_utils::deep_clean_undefined(&mut inner_request, 0);

    // [PIPELINE] 统一清洗提示词与风控伪 Header（兼容第三方聚合器如 New API 以 Gemini 原生协议转入时的特征残留）
    crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::sanitize_gemini_payload(
        &mut inner_request,
    );

    // 统一把 snake_case 外层键（generation_config.thinking_config.*）归并到 camelCase，
    // 确保 Gemini 原生 / Python REST / Vertex 客户端写法全部进入同一管线。
    crate::proxy::pipeline::normalize_gemini_snake_case_thinking_config(&mut inner_request);

    // [FIX #1522] Inject dummy IDs for Claude models in Gemini protocol
    let is_target_claude = final_model_name.to_lowercase().contains("claude");

    let lower_model = final_model_name.to_lowercase();

    let _client_budget = inner_request
        .get("generationConfig")
        .and_then(|gc| gc.get("thinkingConfig"))
        .and_then(|tc| {
            tc.get("thinkingBudget")
                .or_else(|| tc.get("thinking_budget"))
                .or_else(|| tc.get("budget_tokens"))
                .or_else(|| tc.get("budgetTokens"))
                .or_else(|| tc.get("max_tokens"))
                .or_else(|| tc.get("maxTokens"))
        })
        .and_then(|b| b.as_i64());
    let _client_level = inner_request
        .get("generationConfig")
        .and_then(|gc| gc.get("thinkingConfig"))
        .and_then(|tc| {
            tc.get("thinkingLevel")
                .or_else(|| tc.get("thinking_level"))
                .or_else(|| tc.get("reasoning_effort"))
                .or_else(|| tc.get("reasoningEffort"))
                .or_else(|| tc.get("effort"))
        })
        .and_then(crate::proxy::pipeline::extract_thinking_level_str);

    let is_under_v3 = crate::proxy::model_specs::is_gemini_under_v3(final_model_name)
        || crate::proxy::model_specs::is_gemini_under_v3(original_model);
    let force_server_thinking = !is_under_v3
        && crate::proxy::thinking_store::any_model_forces_server_thinking(&[
            final_model_name,
            original_model,
        ]);
    let is_preview = lower_model.contains("preview");
    // 客户端直控模式已下线：思考开关仅通过路由层（降档）表达
    let should_inject = !is_under_v3
        && (force_server_thinking
            || lower_model.contains("thinking")
            || (crate::proxy::model_specs::is_gemini_v3_or_above(final_model_name) && !is_preview));

    let has_explicit_thinking = !is_under_v3
        && inner_request
            .get("generationConfig")
            .and_then(|gc| gc.get("thinkingConfig"))
            .map(|tc| {
                let include_thoughts = tc
                    .get("includeThoughts")
                    .or_else(|| tc.get("include_thoughts"))
                    .and_then(|v| v.as_bool());
                let budget = tc
                    .get("thinkingBudget")
                    .or_else(|| tc.get("thinking_budget"))
                    .and_then(|b| b.as_i64());
                let active_level = tc
                    .get("thinkingLevel")
                    .or_else(|| tc.get("thinking_level"))
                    .and_then(crate::proxy::pipeline::extract_thinking_level_str)
                    .is_some_and(|l| {
                        let lower = l.trim().to_ascii_lowercase();
                        !lower.is_empty()
                            && !matches!(
                                lower.as_str(),
                                "none" | "off" | "disabled" | "false" | "0"
                            )
                    });
                let include_disabled = include_thoughts == Some(false) || budget == Some(0);
                !include_disabled
                    && (include_thoughts == Some(true)
                        || budget.is_some_and(|b| b != 0)
                        || active_level)
            })
            .unwrap_or(false);
    let is_thinking_active = should_inject || has_explicit_thinking;

    // [Inbound Pre-filter] 在转换前预清洗客户端自带签名（与 Claude AST 预过滤对齐）：
    // 提前剔除空/过短/异构签名，避免其进入后续映射与 finalize。
    crate::proxy::pipeline::InboundThinkingPipeline::sanitize_inbound_signatures(
        &mut inner_request,
        final_model_name,
    );

    if let Some(contents) = inner_request
        .get_mut("contents")
        .and_then(|c| c.as_array_mut())
    {
        for (_i, content) in contents.iter_mut().enumerate() {
            let role = content.get("role").and_then(|r| r.as_str()).unwrap_or("");
            let is_assistant = role == "model" || role == "assistant";

            let mut name_counters: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();

            if let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut()) {
                // 1. 如果是 assistant/model 轮次，预先扫描提取 turn_signature (对齐 Anthropic)
                let mut turn_signature: Option<String> = None;
                if is_assistant {
                    for part in parts.iter() {
                        if let Some(obj) = part.as_object() {
                            // 铁律：只认 thought: true（详见 thinking_store::is_thought_part）
                            let is_thought = crate::proxy::thinking_store::is_thought_part(part);
                            if is_thought {
                                if let Some(s) = obj
                                    .get("thoughtSignature")
                                    .or(obj.get("thought_signature"))
                                    .and_then(|s| s.as_str())
                                {
                                    if s == crate::proxy::thinking_store::SENTINEL_SIGNATURE
                                        || s.len() >= 50
                                    {
                                        turn_signature = Some(s.to_string());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }

                let mut new_parts = Vec::with_capacity(parts.len());
                let mut saw_non_thinking = false;

                for mut part in parts.drain(..) {
                    // 铁律：只认 thought: true（详见 thinking_store::is_thought_part）
                    let is_thought = crate::proxy::thinking_store::is_thought_part(&part);

                    if is_assistant && is_thought {
                        let text = part.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        let incoming_sig = part
                            .get("thoughtSignature")
                            .or_else(|| part.get("thought_signature"))
                            .and_then(|s| s.as_str())
                            .map(str::to_string);

                        // [2026-09-27] 占位思考块直接丢弃（不写思考块）。
                        // 官方样本（baogao.txt）9/24 轮是「无思考块 + 锚点带签名」，
                        // 空 / "." / "..." / 空格 / "·" 等占位思考无信息量，不出站。
                        let is_placeholder =
                            crate::proxy::thinking_store::is_placeholder_thought(text);
                        if is_placeholder || text.trim().is_empty() {
                            tracing::debug!(
                                "[Gemini-Wrap] Placeholder thinking part dropped (text={:?}).",
                                &text[..text.len().min(20)],
                            );
                            continue;
                        }
                        let final_thought_text = text.trim();

                        // 位置检查：思考块必须是首位部件，若之前已有非思考内容则降级为文本
                        if saw_non_thinking || !new_parts.is_empty() {
                            tracing::warn!("[Gemini-Wrap] Thinking part found at non-zero index. Downgrading to text.");
                            if !final_thought_text.is_empty() {
                                new_parts.push(json!({ "text": final_thought_text }));
                                saw_non_thinking = true;
                            }
                            continue;
                        }

                        // 思考关闭检查 (对齐 Anthropic 降级为普通文本)
                        if !is_thinking_active {
                            tracing::warn!("[Gemini-Wrap] Thinking disabled. Downgrading thinking part to text.");
                            if !final_thought_text.is_empty() {
                                new_parts.push(json!({ "text": final_thought_text }));
                                saw_non_thinking = true;
                            }
                            continue;
                        }

                        // 签名有效性与模型兼容性校验 (对齐 Anthropic)
                        let mut effective_sig = None;
                        if let Some(ref sig) = incoming_sig {
                            if !sig.is_empty() {
                                let cached_family = crate::proxy::SignatureCache::global()
                                    .get_signature_family(sig);
                                match cached_family {
                                    Some(family) => {
                                        if crate::proxy::mappers::common_utils::is_model_compatible(
                                            &family,
                                            final_model_name,
                                        ) {
                                            effective_sig = Some(sig.clone());
                                        } else {
                                            tracing::warn!(
                                                "[Gemini-Wrap] Incompatible thinking signature (Family: {}, Target: {}).",
                                                family, final_model_name
                                            );
                                        }
                                    }
                                    None => {
                                        effective_sig = Some(sig.clone());
                                    }
                                }
                            }
                        }

                        if effective_sig.is_none() {
                            effective_sig = turn_signature.clone();
                        }

                        // 无签名时**绝不发明哨兵**：官方流量里哨兵出现 0/23 次，
                        // 它不属于 Antigravity 协议。Gemini 目标的思考块本就不应携带签名
                        // （铁律 I4），故保留 `thought: true` 结构、仅省略签名字段。
                        if let Some(sig) = effective_sig {
                            new_parts.push(json!({
                                "text": final_thought_text,
                                "thought": true,
                                "thoughtSignature": sig,
                            }));
                        } else {
                            new_parts.push(json!({
                                "text": final_thought_text,
                                "thought": true,
                            }));
                        }
                    } else {
                        // 处理普通部件及 functionCall / functionResponse
                        if let Some(obj) = part.as_object_mut() {
                            // 1. 处理 functionCall (Assistant 请求调用工具)
                            if let Some(fc) = obj.get_mut("functionCall") {
                                if fc.get("id").is_none() && is_target_claude {
                                    let name = fc
                                        .get("name")
                                        .and_then(|n| n.as_str())
                                        .unwrap_or("unknown");
                                    let count = name_counters.entry(name.to_string()).or_insert(0);
                                    let call_id = format!("call_{}_{}", name, count);
                                    *count += 1;

                                    fc.as_object_mut()
                                        .unwrap()
                                        .insert("id".to_string(), json!(call_id));
                                    tracing::debug!("[Gemini-Wrap] Request stage: Injected missing call_id '{}' for Claude model", call_id);
                                }

                                // 处理签名校验与兼容性 (对齐 Anthropic)
                                let _call_id =
                                    fc.get("id").and_then(|v| v.as_str()).map(str::to_string);
                                let incoming_fc_sig = obj
                                    .get("thoughtSignature")
                                    .or_else(|| obj.get("thought_signature"))
                                    .and_then(|s| s.as_str())
                                    .map(str::to_string);

                                // 纯净线缆透传：客户端若自带签名则保持原样，缺失签名全权委托进站流水线统一对齐与回填
                                if let Some(ref sig) = incoming_fc_sig {
                                    obj.insert("thoughtSignature".to_string(), json!(sig));
                                }
                                obj.remove("thought_signature");
                            }

                            // 2. 处理 functionResponse (User 回复工具结果)
                            if obj.contains_key("functionResponse") {
                                obj.remove("thoughtSignature");
                                obj.remove("thought_signature");
                            }
                            if let Some(fr) = obj.get_mut("functionResponse") {
                                if fr.get("id").is_none() && is_target_claude {
                                    let name = fr
                                        .get("name")
                                        .and_then(|n| n.as_str())
                                        .unwrap_or("unknown");
                                    let count = name_counters.entry(name.to_string()).or_insert(0);
                                    let call_id = format!("call_{}_{}", name, count);
                                    *count += 1;

                                    fr.as_object_mut()
                                        .unwrap()
                                        .insert("id".to_string(), json!(call_id));
                                    tracing::debug!("[Gemini-Wrap] Request stage: Injected synced response_id '{}' for Claude model", call_id);
                                }
                            }
                        }
                        saw_non_thinking = true;
                        new_parts.push(part);
                    }
                }
                *parts = new_parts;
            }
        }
        crate::proxy::pipeline::InboundThinkingPipeline::process_contents(
            contents,
            &final_model_name,
            should_inject,
            session_id,
            is_retry,
        );
    }

    // [FIX Issue #1355] Gemini Flash thinking budget capping
    // [CONFIGURABLE] 现在改为遵循全局 Thinking Budget 配置
    // [FIX #1557] Also apply to Pro/Thinking models to ensure budget processing
    // [FIX #1557] Auto-inject thinkingConfig if missing for these models
    let gemini_thinking_fields =
        crate::proxy::pipeline::extract_gemini_thinking_fields(&inner_request);
    let pre_client_switch = gemini_thinking_fields.client_switch();
    let pre_thinking_intent = crate::proxy::pipeline::resolve_thinking_intent(
        pre_client_switch,
        gemini_thinking_fields.level.as_deref(),
    );
    let has_explicit_mode_mapping_override =
        pre_thinking_intent.switch.is_disabled() || pre_thinking_intent.target_effort.is_some();
    let official_info = crate::models::OfficialModelCatalog::get(final_model_name);
    let official_explicitly_no_thinking = official_info
        .as_ref()
        .is_some_and(|info| info.supports_thinking == Some(false));
    let official_supports_thinking = !is_under_v3
        && official_info.as_ref().is_some_and(|info| {
            info.supports_thinking != Some(false)
                && (info.thinking_level.is_some() || info.thinking_budget.is_some())
        });

    if force_server_thinking
        || lower_model.contains("flash")
        || lower_model.contains("pro")
        || lower_model.contains("thinking")
        || lower_model.contains("agent")
        || lower_model.contains("gemini")
        || official_supports_thinking
        || gemini_thinking_fields.has_thinking_config
        || (!is_under_v3 && !official_explicitly_no_thinking && has_explicit_mode_mapping_override)
    {
        // Re-acquire gen_config to satisfy borrow checker and scope requirements for later logic
        let gen_config = inner_request
            .as_object_mut()
            .unwrap()
            .entry("generationConfig")
            .or_insert(json!({}))
            .as_object_mut()
            .unwrap();

        if is_under_v3 {
            gen_config.remove("thinkingConfig");
        }

        // 先读取客户端原始的 includeThoughts 开关，避免被下方的 force_server_thinking 覆盖（与 handlers/gemini.rs 对齐）
        let client_include_thoughts = gen_config
            .get("thinkingConfig")
            .and_then(|t| {
                t.get("includeThoughts")
                    .or_else(|| t.get("include_thoughts"))
            })
            .and_then(|v| v.as_bool());

        if force_server_thinking && client_include_thoughts != Some(false) {
            let thinking_config = gen_config
                .entry("thinkingConfig".to_string())
                .or_insert(json!({}))
                .as_object_mut()
                .unwrap();
            // 只表达“开启思考”；具体预算/等级由流水线按官方模型结构体决定
            thinking_config.insert("includeThoughts".to_string(), json!(true));
            tracing::debug!(
                "[Gemini-Wrap] Forced includeThoughts=true for keyword model {}",
                final_model_name
            );
        }

        // [AUTHORITATIVE RESOLUTION] 全协议统一由进站流水线节点解析思考预算
        let has_thinking_config = gen_config.contains_key("thinkingConfig");
        let client_level = gen_config
            .get("thinkingConfig")
            .and_then(|t| {
                t.get("thinkingLevel")
                    .or_else(|| t.get("thinking_level"))
                    .or_else(|| t.get("reasoning_effort"))
                    .or_else(|| t.get("reasoningEffort"))
                    .or_else(|| t.get("effort"))
            })
            .and_then(crate::proxy::pipeline::extract_thinking_level_str);
        let client_budget = gen_config
            .get("thinkingConfig")
            .and_then(|t| {
                t.get("thinkingBudget")
                    .or_else(|| t.get("thinking_budget"))
                    .or_else(|| t.get("budget_tokens"))
                    .or_else(|| t.get("budgetTokens"))
                    .or_else(|| t.get("max_tokens"))
                    .or_else(|| t.get("maxTokens"))
            })
            .and_then(|v| v.as_i64());

        // Gemini 协议中 thinkingBudget == -1 表示动态/自适应思考开启，只有 0 或 includeThoughts=false 才是显式关闭。
        // 不能用 `b <= 0 => 0`，否则 `-1` 会被误判为 Disabled 并清空上游思考配置（Ref #4012）。
        let client_thinking_type = match (client_include_thoughts, client_budget) {
            (Some(false), _) => Some("disabled"),
            (_, Some(b)) if b < 0 => Some("enabled"),
            (Some(true), _) => Some("enabled"),
            _ => None,
        };
        let client_switch = crate::proxy::pipeline::extract_client_thinking_switch(
            client_thinking_type,
            client_budget.and_then(|b| if b < 0 { None } else { Some(b as u64) }),
            client_level.as_deref(),
        );

        let budget_opt = if should_inject
            || has_thinking_config
            || (!is_under_v3
                && !official_explicitly_no_thinking
                && has_explicit_mode_mapping_override)
        {
            let mut gc_val = serde_json::Value::Object(std::mem::take(gen_config));
            let client_budget_for_pipeline = client_budget.filter(|b| *b > 0).map(|b| b as u64);
            let resolved =
                crate::proxy::pipeline::InboundThinkingPipeline::configure_inbound_thinking(
                    final_model_name,
                    &mut gc_val,
                    client_switch,
                    client_level.as_deref(),
                    client_budget_for_pipeline,
                    token,
                );
            if let serde_json::Value::Object(map) = gc_val {
                *gen_config = map;
            }
            resolved
        } else {
            None
        };

        if let Some(tc) = gen_config
            .get_mut("thinkingConfig")
            .and_then(|v| v.as_object_mut())
        {
            // 官方字段迁移后 thinkingLevel 是主流通道，必须原样保留；
            // 仅当模型确实走预算通道（已携带 thinkingBudget）时才清理等级，避免把唯一通道删空。
            if tc.contains_key("thinkingBudget") {
                tc.remove("thinkingLevel");
            }
            tracing::info!(
                "[Gemini-Wrap] Pipeline thinking config for {} (pipeline_budget={:?}, budget={:?}, level={:?}, client_level={:?})",
                final_model_name,
                budget_opt,
                tc.get("thinkingBudget"),
                tc.get("thinkingLevel"),
                client_level
            );
        }

        // maxOutputTokens 的硬顶与 budget 协商已由 `configure_inbound_thinking` 统一完成，
        // 适配层不再二次改写（历史上四份不同 overhead 会互相覆写）。
        if is_under_v3 {
            gen_config.remove("thinkingConfig");
        }
    }

    // maxOutputTokens 三层限额与 6x intent / 自动扩容 / 物理天花板兜底
    // 已全部收敛到 `pipeline::InboundThinkingPipeline::configure_inbound_thinking`，
    // 四协议共用同一份协商逻辑，此处不再保留第二套实现。

    // This caused upstream to return empty/invalid responses, leading to 'NoneType' object has no attribute 'strip' in Python clients.
    // relying on upstream defaults or user provided values is safer.

    // 提取 tools 列表以进行联网探测 (Gemini 风格可能是嵌套的)
    let tools_val: Option<Vec<Value>> = inner_request
        .get("tools")
        .and_then(|t| t.as_array())
        .map(|arr| arr.clone());

    // [FIX] Extract OpenAI-compatible image parameters from root (for gemini-3-pro-image)
    let size = body.get("size").and_then(|v| v.as_str());
    let quality = body.get("quality").and_then(|v| v.as_str());
    let image_size = body.get("imageSize").and_then(|v| v.as_str()); // [NEW] Direct imageSize support

    // Use shared grounding/config logic
    let config = crate::proxy::mappers::common_utils::resolve_request_config(
        original_model,
        final_model_name,
        &tools_val,
        size,       // [FIX] Pass size parameter
        quality,    // [FIX] Pass quality parameter
        image_size, // [NEW] Pass direct imageSize parameter
        Some(body), // [NEW] Pass request body for imageConfig parsing
    );

    // Clean tool declarations (remove forbidden Schema fields like multipleOf, and remove redundant search decls)
    if let Some(tools) = inner_request.get_mut("tools") {
        if let Some(tools_arr) = tools.as_array_mut() {
            for tool in tools_arr {
                if let Some(decls) = tool.get_mut("functionDeclarations") {
                    if let Some(decls_arr) = decls.as_array_mut() {
                        // 清洗 Schema: 如果存在 parametersJsonSchema，将其标准化为 parameters
                        for decl in decls_arr.iter_mut() {
                            // 检测并转换字段名
                            if let Some(decl_obj) = decl.as_object_mut() {
                                // 如果存在 parametersJsonSchema，将其重命名为 parameters
                                if let Some(params_json_schema) =
                                    decl_obj.remove("parametersJsonSchema")
                                {
                                    let mut params = params_json_schema;
                                    crate::proxy::common::json_schema::clean_json_schema(
                                        &mut params,
                                    );
                                    crate::proxy::mappers::openai::request::enforce_uppercase_types(
                                        &mut params,
                                    );
                                    decl_obj.insert("parameters".to_string(), params);
                                } else if let Some(params) = decl_obj.get_mut("parameters") {
                                    // 标准 parameters 字段
                                    crate::proxy::common::json_schema::clean_json_schema(params);
                                    crate::proxy::mappers::openai::request::enforce_uppercase_types(
                                        params,
                                    );
                                }
                            }
                        }
                        // 保持客户端工具声明原序，不按 name 重排。
                    }
                }
            }
        }
    }

    tracing::debug!(
        "[Debug] Gemini Wrap: original='{}', mapped='{}', final='{}', type='{}'",
        original_model,
        final_model_name,
        config.final_model,
        config.request_type
    );

    // Inject googleSearch tool if needed (stacking alongside existing tools)
    if config.inject_google_search {
        if config.request_type == "web_search" {
            if let Some(obj) = inner_request.as_object_mut() {
                let tools_entry = obj.entry("tools").or_insert_with(|| json!([]));
                if let Some(tools_arr) = tools_entry.as_array_mut() {
                    let has_functions = tools_arr.iter().any(|t| {
                        t.as_object().map_or(false, |o| {
                            o.contains_key("functionDeclarations")
                                || o.contains_key("function_declarations")
                        })
                    });
                    if !has_functions {
                        // 清理已存在的 googleSearch
                        tools_arr.retain(|t| {
                            if let Some(o) = t.as_object() {
                                !(o.contains_key("googleSearch")
                                    || o.contains_key("google_search")
                                    || o.contains_key("googleSearchRetrieval"))
                            } else {
                                true
                            }
                        });
                        tools_arr.push(json!({
                            "googleSearch": {
                                "enhancedContent": {
                                    "imageSearch": {
                                        "maxResultCount": 5
                                    }
                                }
                            }
                        }));
                    }
                }
            }
        } else {
            crate::proxy::mappers::common_utils::inject_google_search_tool(
                &mut inner_request,
                Some(&config.final_model),
            );
        }
    }

    // Inject imageConfig if present (for image generation models)
    if let Some(image_config) = config.image_config {
        if let Some(obj) = inner_request.as_object_mut() {
            // 1. Filter tools: remove tools for image gen
            obj.remove("tools");

            // 2. Remove systemInstruction (image generation does not support system prompts)
            obj.remove("systemInstruction");

            // [FIX] Ensure 'role' field exists for all contents (Native clients might omit it)
            if let Some(contents) = obj.get_mut("contents").and_then(|c| c.as_array_mut()) {
                for content in contents {
                    if let Some(c_obj) = content.as_object_mut() {
                        if !c_obj.contains_key("role") {
                            c_obj.insert("role".to_string(), json!("user"));
                        }
                    }
                }
            }

            // 3. Clean generationConfig (remove responseMimeType, responseModalities etc.)
            let gen_config = obj.entry("generationConfig").or_insert_with(|| json!({}));
            if let Some(gen_obj) = gen_config.as_object_mut() {
                // [NEW] 根据全局配置决定是否保留 thinkingConfig
                let image_thinking_mode = crate::proxy::config::get_image_thinking_mode();
                tracing::debug!("[Gemini-Wrap] Image thinking mode: {}", image_thinking_mode);

                if image_thinking_mode == "disabled" {
                    // [FIX] Explicitly disable thinking instead of just removing the config
                    // Removing it might cause the model to fallback to default (which might be ON)
                    gen_obj.insert(
                        "thinkingConfig".to_string(),
                        json!({
                            "includeThoughts": false
                        }),
                    );
                    tracing::debug!(
                        "[Gemini-Wrap] Image thinking mode disabled: set includeThoughts=false"
                    );
                }

                gen_obj.remove("responseMimeType");
                gen_obj.remove("responseModalities"); // Cherry Studio sends this, might conflict
                gen_obj.insert("imageConfig".to_string(), image_config);
            }
        }
    } else {
        // [FIX] 彻底移除 web_search 等任何预置搜索 Bot 提示词注入，保持客户端原始 prompt 完全纯净透传。
        // 仅在配置了用户自定义全局系统提示词时进行追加注入。
        let global_prompt_config = crate::proxy::config::get_global_system_prompt();

        // 检查是否已有 systemInstruction
        if let Some(system_instruction) = inner_request.get_mut("systemInstruction") {
            // 补全 role: user
            if let Some(obj) = system_instruction.as_object_mut() {
                if !obj.contains_key("role") {
                    obj.insert("role".to_string(), json!("user"));
                }
            }

            if let Some(parts) = system_instruction.get_mut("parts") {
                if let Some(parts_array) = parts.as_array_mut() {
                    // 注入全局系统提示词（去重 + 换行隔离，不夹官方身份）
                    if global_prompt_config.enabled
                        && !global_prompt_config.content.trim().is_empty()
                    {
                        let prompt_content = global_prompt_config.content.trim();
                        let already_has_global = parts_array.iter().any(|p| {
                            p.get("text")
                                .and_then(|t| t.as_str())
                                .map(|s| s.contains(prompt_content))
                                .unwrap_or(false)
                        });

                        if !already_has_global {
                            let formatted = format!("{}\n\n", prompt_content);
                            parts_array.push(json!({"text": formatted}));
                        }
                    }
                }
            }
        } else {
            // 没有 systemInstruction，仅在启用全局提示词时创建
            if global_prompt_config.enabled && !global_prompt_config.content.trim().is_empty() {
                inner_request["systemInstruction"] = json!({
                    "role": "user",
                    "parts": [{"text": format!("{}\n\n", global_prompt_config.content.trim())}]
                });
            }
        }
    }

    // [REMOVED v4.8.2] toolConfig / tool_config 双写已移除：官方 Antigravity 报文不带该字段，
    // 且 camelCase 与 snake_case 双份会写出一对矛盾配置 (VALIDATED)。已在协议无关节点统一移除。

    // [ADDED v4.1.24] 注入基于账号的稳定 sessionId
    // [FIX session-1M] 混入对话指纹与代数,不同对话隔离服务端会话,1M 累计报错后 bump 自愈
    let sid = session_id.or(upstream_session_id).unwrap_or("default");
    if let Some(account_id_str) = account_id {
        crate::proxy::common::session::apply_upstream_session(
            &mut inner_request,
            account_id_str,
            sid,
        );
    }

    // [NEW] 1. requestId：官方 5 段形态，三适配器共用。
    // 含 unixMs 保证幂等隔离（避免重试命中上一次的 429 / 旧缓存），形态也与其他入口一致。
    let step = inner_request
        .get("contents")
        .and_then(|c| c.as_array())
        .map(|a| a.len() as u64)
        .unwrap_or(0);
    let official_request_id = incoming_req_id.unwrap_or_else(|| {
        crate::proxy::mappers::common_utils::build_official_request_id(sid, step)
    });

    // [NEW] 2. 动态 userAgent 仿真 (支持 jetski)
    // 企业 / GCP 账号（非 gmail 邮箱）在官方 Go Worker 中使用 jetski 指纹。
    // 判定由 common_utils 统一提供 —— 三适配器必须共用，否则同一账号指纹漂移。
    let (official_user_agent, official_ide_type) =
        crate::proxy::mappers::common_utils::resolve_official_fingerprint(token);

    // [NEW] 如果是 loadCodeAssist 请求，注入 metadata 字段对齐官方
    if final_model_name == "loadCodeAssist" || inner_request.get("metadata").is_some() {
        let metadata = inner_request
            .as_object_mut()
            .unwrap()
            .entry("metadata")
            .or_insert(json!({}));
        if let Some(m_obj) = metadata.as_object_mut() {
            if m_obj.get("ideType").is_none() {
                m_obj.insert("ideType".to_string(), json!(official_ide_type));
            }
        }
    }

    // [NEW] 3. 动态判断是否需要 agent requestType
    // 对齐官方语言服务原生设计：只有存在工具定义 (tools) 或包含工具调用上下文时才进入 agent 模式。
    // 普通问答、纯文本补全不注入 requestType: "agent"，避开 Google 后端针对 Agent 资源池的过载限流。
    let has_tools = inner_request
        .get("tools")
        .and_then(|t| t.as_array())
        .map(|arr| !arr.is_empty())
        .unwrap_or(false);
    let has_tool_interactions = inner_request
        .get("contents")
        .map(crate::proxy::mappers::common_utils::contents_has_tool_interactions)
        .unwrap_or(false);

    let is_agent_request =
        config.request_type != "image_gen" && (has_tools || has_tool_interactions);

    // [CACHE] 统一委托进站流水线进行前缀拓扑规范化与对齐（Pipeline First 核心归一）
    crate::proxy::pipeline::InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
        &mut inner_request,
        &config.final_model,
        Some(&official_request_id),
    );
    let reordered_inner = inner_request;

    let mut final_request_obj = json!({
        "project": project_id,
        "requestId": official_request_id,
        "request": reordered_inner,
        "model": config.final_model,
        "userAgent": official_user_agent,
    });

    if config.request_type == "image_gen" {
        final_request_obj["requestType"] = json!("image_gen");
    } else if is_agent_request && config.request_type != "none" {
        final_request_obj["requestType"] = json!(&config.request_type);
    }

    if let Some(tok) = token {
        if tok.is_paygo() {
            final_request_obj["enabledCreditTypes"] = json!(["GOOGLE_ONE_AI"]);
        }
    }

    crate::proxy::pipeline::InboundThinkingPipeline::align_official_envelope(
        &mut final_request_obj,
    );

    final_request_obj
}

#[cfg(test)]
mod test_fixes {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_wrap_request_with_signature() {
        let session_id = "test-session-sig";
        let signature = "test-signature-must-be-longer-than-fifty-characters-to-be-cached-by-signature-cache-12345"; // > 50 chars
        crate::proxy::SignatureCache::global().cache_session_signature(
            session_id,
            signature.to_string(),
            1,
        );

        let body = json!({
            "model": "gemini-pro",
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionCall": {
                        "name": "get_weather",
                        "args": {"location": "London"}
                    }
                }]
            }]
        });

        let result = wrap_request(&body, "proj", "gemini-pro", None, Some(session_id), None);
        let injected_sig = result["request"]["contents"][0]["parts"][0]["thoughtSignature"]
            .as_str()
            .unwrap();
        assert!(
            injected_sig == signature
                || injected_sig == crate::proxy::thinking_store::SENTINEL_SIGNATURE
        );
    }

    #[test]
    fn test_wrap_request_with_snake_case_signature() {
        let body = json!({
            "model": "gemini-pro",
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionCall": {
                        "name": "get_weather",
                        "args": {"location": "London"}
                    },
                    "thought_signature": "client-sent-signature-value-12345"
                }]
            }]
        });

        let result = wrap_request(&body, "proj", "gemini-pro", None, None, None);
        let part = &result["request"]["contents"][0]["parts"][0];
        assert_eq!(
            part["thoughtSignature"].as_str(),
            Some("client-sent-signature-value-12345")
        );
        assert!(
            part.get("thought_signature").is_none(),
            "Snake case 'thought_signature' must be stripped when sending to Google"
        );
    }
}

/// 解包响应（提取 response 字段）
pub fn unwrap_response(response: &Value) -> Value {
    response.get("response").unwrap_or(response).clone()
}

/// [NEW v3.3.18] 为 Claude 模型的 Gemini 响应自动注入 Tool ID
///
/// 目点是为了让客户端（如 OpenCode/Vercel AI SDK）能感知到 ID，
/// 并在下一轮对话中原样带回，从而满足 Google v1internal 对 Claude 模型的校验。
pub fn inject_ids_to_response(response: &mut Value, model_name: &str) {
    if !model_name.to_lowercase().contains("claude") {
        return;
    }

    if let Some(candidates) = response
        .get_mut("candidates")
        .and_then(|c| c.as_array_mut())
    {
        for candidate in candidates {
            if let Some(parts) = candidate
                .get_mut("content")
                .and_then(|c| c.get_mut("parts"))
                .and_then(|p| p.as_array_mut())
            {
                let mut name_counters: std::collections::HashMap<String, usize> =
                    std::collections::HashMap::new();
                for part in parts {
                    if let Some(fc) = part.get_mut("functionCall").and_then(|f| f.as_object_mut()) {
                        if fc.get("id").is_none() {
                            let name = fc.get("name").and_then(|n| n.as_str()).unwrap_or("unknown");
                            let count = name_counters.entry(name.to_string()).or_insert(0);
                            let call_id = format!("call_{}_{}", name, count);
                            *count += 1;

                            fc.insert("id".to_string(), json!(call_id));
                            tracing::debug!("[Gemini-Wrap] Response stage: Injected synthetic call_id '{}' for client", call_id);
                        }
                    }
                }
            }
        }
    }
}

pub fn wrap_request(
    body: &Value,
    project_id: &str,
    mapped_model: &str,
    account_id: Option<&str>,
    session_id: Option<&str>,
    token: Option<&crate::proxy::token_manager::ProxyToken>,
) -> Value {
    wrap_request_v2(
        body,
        project_id,
        mapped_model,
        account_id,
        session_id,
        token,
        None, // token_manager：不带 → Layer-3 本就不会触发
        None, // upstream：同上，无需客户端
        None,
        false,
    )
}
#[cfg(test)]
static TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_wrap_request() {
        let body = json!({
            "model": "gemini-2.5-flash",
            "contents": [{"role": "user", "parts": [{"text": "Hi"}]}]
        });

        let result = wrap_request(&body, "test-project", "gemini-2.5-flash", None, None, None);
        assert_eq!(result["project"], "test-project");
        assert_eq!(result["model"], "gemini-2.5-flash");
        assert!(result["requestId"].as_str().unwrap().starts_with("agent/"));
    }

    #[test]
    fn test_wrap_request_normalizes_function_declaration_aliases() {
        let body = json!({
            "model": "gemini-2.5-flash",
            "contents": [{"role": "user", "parts": [{"text": "Hi"}]}],
            "tools": [{
                "functionDeclarations": [{
                    "name": "lookup",
                    "description": "Look up a value",
                    "parameters_json_schema": {
                        "type": "object",
                        "properties": { "q": { "type": "string" } },
                        "required": ["q"]
                    },
                    "response_json_schema": {
                        "type": "object",
                        "properties": { "answer": { "type": "string" } }
                    },
                    "unexpected_root": true
                }, {
                    "name": "canonical_wins",
                    "parametersJsonSchema": {
                        "type": "object",
                        "properties": { "canonical": { "type": "string" } }
                    },
                    "parameters_json_schema": {
                        "type": "object",
                        "properties": { "alias": { "type": "string" } }
                    },
                    "responseJsonSchema": {
                        "type": "object",
                        "properties": { "canonicalResponse": { "type": "string" } }
                    },
                    "response_json_schema": {
                        "type": "object",
                        "properties": { "aliasResponse": { "type": "string" } }
                    }
                }]
            }]
        });

        let result = wrap_request(&body, "test-project", "gemini-2.5-flash", None, None, None);
        let tools = result["request"]["tools"]
            .as_array()
            .expect("tools must be an array");
        let first = tools[0]["functionDeclarations"][0]
            .as_object()
            .expect("first declaration object");
        assert_eq!(first["name"], "lookup");
        assert_eq!(first["parameters"]["required"][0], "q");
        assert_eq!(first["parameters"]["properties"]["q"]["type"], "STRING");
        assert!(first.get("parameters_json_schema").is_none());
        assert!(first.get("parametersJsonSchema").is_none());
        assert!(first.get("response_json_schema").is_none());
        assert_eq!(
            first["responseJsonSchema"]["properties"]["answer"]["type"],
            "string"
        );
        assert!(first.get("unexpected_root").is_none());

        let second = tools[1]["functionDeclarations"][0]
            .as_object()
            .expect("second declaration object");
        assert!(second["parameters"]["properties"]
            .get("canonical")
            .is_some());
        assert!(second["parameters"]["properties"].get("alias").is_none());
        assert!(second["responseJsonSchema"]["properties"]
            .get("canonicalResponse")
            .is_some());
        assert!(second["responseJsonSchema"]["properties"]
            .get("aliasResponse")
            .is_none());
        assert!(second.get("parameters_json_schema").is_none());
        assert!(second.get("response_json_schema").is_none());
    }

    #[test]
    fn test_unwrap_response() {
        let wrapped = json!({
            "response": {
                "candidates": [{"content": {"parts": [{"text": "Hello"}]}}]
            }
        });

        let result = unwrap_response(&wrapped);
        assert!(result.get("candidates").is_some());
        assert!(result.get("response").is_none());
    }

    #[test]
    fn test_antigravity_identity_injection_with_role() {
        let body = json!({
            "model": "gemini-pro",
            "messages": []
        });

        let result = wrap_request(&body, "test-proj", "gemini-pro", None, None, None);

        // 验证没有多余注入的 systemInstruction
        assert!(result
            .get("request")
            .unwrap()
            .get("systemInstruction")
            .is_none());
    }

    #[test]
    fn test_gemini_flash_thinking_budget_capping() {
        // Ensure default config (Auto mode)
        crate::proxy::config::update_thinking_budget_config(
            crate::proxy::config::ThinkingBudgetConfig::default(),
        );

        let body = json!({
            "model": "gemini-2.0-flash-thinking-exp",
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 32000
                }
            }
        });

        let _lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        crate::proxy::config::update_thinking_budget_config(
            crate::proxy::config::ThinkingBudgetConfig::default(),
        );

        // Test with Flash model
        let result = wrap_request(
            &body,
            "test-proj",
            "gemini-2.0-flash-thinking-exp",
            None,
            None,
            None,
        );
        let req = result.get("request").unwrap();
        let gen_config = req.get("generationConfig").unwrap();

        // 新规则：在 Adaptive 模式下，未收录的 Flash exp 模型不再伪造数字预算，交服务端默认
        assert!(
            gen_config["thinkingConfig"].get("thinkingBudget").is_none(),
            "Adaptive 模式下不显式下发 thinkingBudget"
        );

        // Test with Pro model (should NOT cap)
        let body_pro = json!({
            "model": "gemini-2.0-pro-exp",
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 32000
                }
            }
        });
        let result_pro = wrap_request(
            &body_pro,
            "test-proj",
            "gemini-2.0-pro-exp",
            None,
            None,
            None,
        );
        // 新规则：Pro 模型不再显式下发 thinkingBudget（交服务端默认）
        assert!(
            result_pro["request"]["generationConfig"]["thinkingConfig"]
                .get("thinkingBudget")
                .is_none(),
            "Pro 模型不再显式下发 thinkingBudget"
        );
    }

    #[test]
    fn test_image_thinking_mode_disabled() {
        let _test_lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _config_lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // 1. Set global mode to disabled
        crate::proxy::config::update_image_thinking_mode(Some("disabled".to_string()));
        struct ImageResetGuard;
        impl Drop for ImageResetGuard {
            fn drop(&mut self) {
                crate::proxy::config::update_image_thinking_mode(Some("enabled".to_string()));
            }
        }
        let _guard = ImageResetGuard;

        // 2. Create a request for an image model (which triggers the image logic)
        // Note: resolve_request_config needs to return image_config for the logic to trigger
        // So we use a model name that resolves to image_gen
        let body = json!({
            "model": "gemini-3-pro-image-2k",
            "contents": [{"role": "user", "parts": [{"text": "Draw a cat"}]}]
        });

        let result = wrap_request(
            &body,
            "test-proj",
            "gemini-3-pro-image-2k",
            None,
            None,
            None,
        );
        let req = result.get("request").unwrap();
        let gen_config = req.get("generationConfig").unwrap();

        // 3. Verify thinkingConfig has includeThoughts: false
        let thinking_config = gen_config.get("thinkingConfig").unwrap();
        assert_eq!(thinking_config["includeThoughts"], false);
    }

    #[test]
    fn test_user_instruction_preservation() {
        let body = json!({
            "model": "gemini-pro",
            "systemInstruction": {
                "role": "user",
                "parts": [{"text": "User custom prompt"}]
            }
        });

        let result = wrap_request(&body, "test-proj", "gemini-pro", None, None, None);
        let sys = result
            .get("request")
            .unwrap()
            .get("systemInstruction")
            .unwrap();
        let parts = sys.get("parts").unwrap().as_array().unwrap();

        // User custom prompt is preserved without injecting unwanted Antigravity identity
        assert_eq!(parts.len(), 1);
        assert_eq!(
            parts[0].get("text").unwrap().as_str().unwrap(),
            "User custom prompt"
        );
    }

    #[test]
    fn test_duplicate_prevention() {
        let body = json!({
            "model": "gemini-pro",
            "systemInstruction": {
                "parts": [{"text": "You are Antigravity..."}]
            }
        });

        let result = wrap_request(&body, "test-proj", "gemini-pro", None, None, None);
        let sys = result
            .get("request")
            .unwrap()
            .get("systemInstruction")
            .unwrap();
        let parts = sys.get("parts").unwrap().as_array().unwrap();

        // Should NOT inject duplicate, so only 1 part remains
        assert_eq!(parts.len(), 1);
    }

    #[test]
    fn test_image_generation_with_reference_images() {
        // Create 14 reference images + 1 text prompt
        let mut parts = Vec::new();
        parts.push(json!({"text": "Generate a variation"}));

        for _ in 0..14 {
            parts.push(json!({
                "inlineData": {
                    "mimeType": "image/jpeg",
                    "data": "base64data..."
                }
            }));
        }

        let body = json!({
            "model": "gemini-3-pro-image",
            "contents": [{"parts": parts}]
        });

        let result = wrap_request(&body, "test-proj", "gemini-3-pro-image", None, None, None);

        let request = result.get("request").unwrap();
        let contents = request.get("contents").unwrap().as_array().unwrap();
        let result_parts = contents[0].get("parts").unwrap().as_array().unwrap();

        // Verify all 15 parts (1 text + 14 images) are preserved
        assert_eq!(result_parts.len(), 15);
    }

    #[test]
    fn test_gemini_pro_thinking_budget_processing() {
        let _test_lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _config_lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Update global config to Custom mode to verify logic execution
        use crate::proxy::config::{
            update_thinking_budget_config, ThinkingBudgetConfig, ThinkingBudgetMode,
        };

        update_thinking_budget_config(ThinkingBudgetConfig {
            mode: ThinkingBudgetMode::Custom,
            custom_value: 1024, // Distinct value
            effort: None,
            ..Default::default()
        });
        struct GeminiCustomResetGuard;
        impl Drop for GeminiCustomResetGuard {
            fn drop(&mut self) {
                update_thinking_budget_config(ThinkingBudgetConfig::default());
            }
        }
        let _guard = GeminiCustomResetGuard;

        let body = json!({
            "model": "gemini-3-pro-preview",
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 32000
                }
            }
        });

        // Test with Pro model
        let result = wrap_request(&body, "test-proj", "gemini-3-pro-preview", None, None, None);
        let req = result.get("request").unwrap();
        let gen_config = req.get("generationConfig").unwrap();

        let budget = gen_config["thinkingConfig"]["thinkingBudget"]
            .as_u64()
            .unwrap();

        // If logic executes, it sees Custom mode and sets 1024
        // If logic skipped, it keeps 32000
        assert_eq!(
            budget, 1024,
            "Budget should be overridden to 1024 by custom config, proving logic execution"
        );
    }

    #[cfg(test)]
    mod test_v4_fixes {
        use super::*;
        use serde_json::json;

        #[test]
        fn test_claude_no_root_thinking_injection() {
            let _test_lock = super::TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
            let _config_lock = crate::proxy::config::TEST_CONFIG_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // 验证 Claude 模型不会在根目录注入 thinking，而是注入到 generationConfig.thinkingConfig
            // 并且 budget 默认为 16000

            // 使用 Auto 模式避免干扰
            crate::proxy::config::update_thinking_budget_config(
                crate::proxy::config::ThinkingBudgetConfig {
                    mode: crate::proxy::config::ThinkingBudgetMode::Auto,
                    custom_value: 0,
                    effort: None,
                    ..Default::default()
                },
            );

            let body = json!({
                "model": "claude-sonnet-4-6",
                "messages": [{"role": "user", "content": "hi"}]
            });

            let result = wrap_request(&body, "proj", "claude-sonnet-4-6", None, None, None);
            let req = result.get("request").unwrap();

            // 1. 确保根目录没有 thinking
            assert!(
                req.get("thinking").is_none(),
                "Root level 'thinking' should NOT be present"
            );

            // 2. 确保 generationConfig.thinkingConfig 存在
            let gen_config = req
                .get("generationConfig")
                .expect("generationConfig should be present");
            let thinking_config = gen_config
                .get("thinkingConfig")
                .expect("thinkingConfig should be injected");

            // 3. 验证 Claude 预算不低于官方合法下限 1024 (当前官方目录默认 1024)
            let budget = thinking_config["thinkingBudget"]
                .as_u64()
                .expect("thinkingBudget should be a number");
            assert!(
                budget >= 1024,
                "Claude default thinking budget should be at least 1024 (got {})",
                budget
            );
        }

        #[test]
        fn test_gemini_thinking_injection_default() {
            let _test_lock = super::TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
            let _config_lock = crate::proxy::config::TEST_CONFIG_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            crate::proxy::config::update_thinking_budget_config(
                crate::proxy::config::ThinkingBudgetConfig::default(),
            );
            // 验证 Gemini exp 模型在默认自适应模式下开启思考且不硬编码预算数字
            let body = json!({
                "model": "gemini-2.0-flash-thinking-exp",
                "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
            });

            let result = wrap_request(
                &body,
                "proj",
                "gemini-2.0-flash-thinking-exp",
                None,
                None,
                None,
            );
            let req = result.get("request").unwrap();
            let gen_config = req.get("generationConfig").unwrap();
            let thinking_config = gen_config.get("thinkingConfig").unwrap();

            assert_eq!(thinking_config["includeThoughts"], true);
            assert!(
                thinking_config.get("thinkingBudget").is_none(),
                "Adaptive 模式下不显式注入固定数字预算"
            );
        }
    }

    #[test]
    fn test_gemini_pro_auto_inject_thinking() {
        let _test_lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _config_lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Reset thinking budget to auto mode at the start to avoid interference from parallel tests
        crate::proxy::config::update_thinking_budget_config(
            crate::proxy::config::ThinkingBudgetConfig {
                mode: crate::proxy::config::ThinkingBudgetMode::Auto,
                custom_value: 24576,
                effort: None,
                ..Default::default()
            },
        );

        // Request WITHOUT thinkingConfig
        let body = json!({
            "model": "gemini-3-pro-preview",
            // No generationConfig or empty one
            "generationConfig": {}
        });

        // Test with Pro-preview model (should NOT auto-inject to avoid 400)
        let result = wrap_request(&body, "test-proj", "gemini-3-pro-preview", None, None, None);
        let req = result.get("request").unwrap();
        let gen_config = req.get("generationConfig").unwrap();

        // Should NOT have auto-injected thinkingConfig
        assert!(
            gen_config.get("thinkingConfig").is_none(),
            "Should NOT auto-inject thinkingConfig for gemini-3-pro-preview to avoid 400 error"
        );

        // Test with standard gemini-3-pro (non-preview)
        let body_std = json!({
            "model": "gemini-3-pro",
            "generationConfig": {}
        });
        let result_std = wrap_request(&body_std, "test-proj", "gemini-3-pro", None, None, None);
        let gen_config_std = result_std
            .get("request")
            .unwrap()
            .get("generationConfig")
            .unwrap();

        assert!(
            gen_config_std.get("thinkingConfig").is_some(),
            "Should still auto-inject thinkingConfig for standard gemini-3-pro"
        );
    }

    #[test]
    fn test_openai_image_params_support() {
        // Test Case 1: Standard Size + Quality (HD/4K)
        let body_1 = json!({
            "model": "gemini-3-pro-image",
            "size": "1920x1080",
            "quality": "hd",
            "prompt": "Test"
        });

        let result_1 = wrap_request(&body_1, "test-proj", "gemini-3-pro-image", None, None, None);
        let req_1 = result_1.get("request").unwrap();
        let gen_config_1 = req_1.get("generationConfig").unwrap();
        let image_config_1 = gen_config_1.get("imageConfig").unwrap();

        assert_eq!(image_config_1["aspectRatio"], "16:9");
        assert_eq!(image_config_1["imageSize"], "4K");

        // Test Case 2: Aspect Ratio String + Standard Quality
        let body_2 = json!({
            "model": "gemini-3-pro-image",
            "size": "1:1",
            "quality": "standard",
             "prompt": "Test"
        });

        let result_2 = wrap_request(&body_2, "test-proj", "gemini-3-pro-image", None, None, None);
        let req_2 = result_2.get("request").unwrap();
        let image_config_2 = req_2["generationConfig"]["imageConfig"]
            .as_object()
            .unwrap();

        assert_eq!(image_config_2["aspectRatio"], "1:1");
        assert_eq!(image_config_2["imageSize"], "1K");
    }

    #[test]
    fn test_mixed_tools_injection_gemini_native() {
        // 验证 Gemini Native 协议在 Gemini 2.0+ 下支持混合工具
        let body = json!({
            "contents": [{"parts": [{"text": "Hello"}]}],
            "tools": [{"functionDeclarations": [{"name": "get_weather", "parameters": {"type": "OBJECT", "properties": {"location": {"type": "STRING"}}}}]}],
            "generationConfig": {}
        });

        // 模拟 -online 触发的 RequestConfig
        use crate::proxy::mappers::common_utils::resolve_request_config;
        let _config =
            resolve_request_config("-online", "gemini-2.0-flash", &None, None, None, None, None);

        // 实际上 wrap_request 内部会根据 config.inject_google_search 调用 inject_google_search_tool
        // 但 wrap_request 的签名不直接接受 RequestConfig，它内部逻辑如下：
        // if config.inject_google_search { ... }

        // 我们改为直接测试涉及的 wrap_request 逻辑片段。
        // 由于测试 wrap_request 比较复杂（涉及外部 config），
        // 我们可以直接验证 inject_google_search_tool 在 native 格式下的表现。

        let mut inner_request = body.clone();
        crate::proxy::mappers::common_utils::inject_google_search_tool(
            &mut inner_request,
            Some("gemini-2.0-flash"),
        );

        let tools = inner_request["tools"]
            .as_array()
            .expect("Should have tools");
        let has_functions = tools
            .iter()
            .any(|t| t.get("functionDeclarations").is_some());
        let has_google_search = tools.iter().any(|t| t.get("googleSearch").is_some());

        assert!(has_functions, "Should contain functionDeclarations");
        assert!(
            !has_google_search,
            "Should NOT contain googleSearch due to functionDeclarations presence (preventing client tool dispatch conflicts)"
        );
    }

    #[test]
    fn test_gemini_anthropic_alignment_thinking_and_signatures() {
        let valid_sig = "A".repeat(60); // 60 chars valid signature
        let body = json!({
            "contents": [
                {
                    "role": "model",
                    "parts": [
                        {
                            "thought": true,
                            "text": "·", // placeholder thought
                            "thoughtSignature": valid_sig
                        },
                        {
                            "thought": true,
                            "text": "second thought block that should be downgraded",
                            "thoughtSignature": "short"
                        },
                        {
                            "text": "Regular model response"
                        }
                    ]
                }
            ],
            "generationConfig": {
                "thinkingConfig": {
                    "thinkingBudget": 2048
                }
            }
        });

        let wrapped = wrap_request(&body, "test-proj", "gemini-3-pro", None, None, None);
        let contents = wrapped["request"]["contents"].as_array().unwrap();
        let model_msg = &contents[0];
        let parts = model_msg["parts"].as_array().unwrap();

        // 新规则：所有无真实签名的思考块（含占位块）一律丢弃
        assert!(
            parts.iter().all(|p| p.get("thought") != Some(&json!(true))),
            "无签名思考块必须被丢弃"
        );
        assert_eq!(parts[0]["text"], "Regular model response");
    }

    #[test]
    fn test_gemini_thinking_level_authority_resolution() {
        let _lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::proxy::config::update_thinking_budget_config(
            crate::proxy::config::ThinkingBudgetConfig::default(),
        );
        // 1. 启发式模型 gemini-3.7-flash-high（官方声明 thinkingBudget=-1，预算通道）：输出 thinkingBudget=-1
        let req_high = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {
                "thinkingConfig": { "thinkingLevel": "LOW" }
            }
        });
        let wrapped = wrap_request(
            &req_high,
            "test-p",
            "gemini-3.7-flash-high",
            None,
            None,
            None,
        );
        let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["thinkingBudget"], -1);
        assert!(tc.get("thinkingLevel").is_none());

        // 2. 裸模型 Flash 接管客户端 thinkingLevel
        let req_flash_high = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {
                "thinkingConfig": { "thinkingLevel": "HIGH" }
            }
        });
        let wrapped = wrap_request(
            &req_flash_high,
            "test-p",
            "gemini-3-flash",
            None,
            None,
            None,
        );
        let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["thinkingLevel"], "HIGH");
        assert!(tc.get("thinkingBudget").is_none());

        let req_flash_low = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {
                "thinkingConfig": { "thinkingLevel": "LOW" }
            }
        });
        let wrapped = wrap_request(&req_flash_low, "test-p", "gemini-3-flash", None, None, None);
        let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["thinkingLevel"], "LOW");
        assert!(tc.get("thinkingBudget").is_none());

        // 3. 裸模型 Flash 客户端传 NONE：显式关闭思考，下发 includeThoughts=false, thinkingBudget=0
        let req_flash_none = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {
                "thinkingConfig": { "thinkingLevel": "NONE" }
            }
        });
        let wrapped = wrap_request(
            &req_flash_none,
            "test-p",
            "gemini-3-flash",
            None,
            None,
            None,
        );
        let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["includeThoughts"], false);
        assert_eq!(tc["thinkingBudget"], 0);

        // 4. 裸模型 Flash 缺省 thinkingLevel：默认对齐官方 High 旗舰通道
        let req_flash_empty = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
        });
        let wrapped = wrap_request(
            &req_flash_empty,
            "test-p",
            "gemini-3-flash",
            None,
            None,
            None,
        );
        let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["thinkingLevel"], "HIGH");
        assert!(tc.get("thinkingBudget").is_none());

        // 4. 裸模型 Flash 客户端传入自定义 thinkingBudget：彻底被忽略，由服务端权威等级接管
        let req_flash_custom_budget = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {
                "thinkingConfig": { "thinkingBudget": 12345 }
            }
        });
        let wrapped = wrap_request(
            &req_flash_custom_budget,
            "test-p",
            "gemini-3-flash",
            None,
            None,
            None,
        );
        let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["thinkingLevel"], "HIGH");
        assert!(tc.get("thinkingBudget").is_none());

        let req_flash_high_custom_budget = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {
                "thinkingConfig": { "thinkingLevel": "HIGH", "thinkingBudget": 1234 }
            }
        });
        let wrapped = wrap_request(
            &req_flash_high_custom_budget,
            "test-p",
            "gemini-3-flash",
            None,
            None,
            None,
        );
        let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["thinkingLevel"], "HIGH");
        assert!(tc.get("thinkingBudget").is_none());
    }

    #[test]
    fn test_gemini_negative_thinking_budget_preserves_thinking() {
        let _lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::proxy::config::update_thinking_budget_config(
            crate::proxy::config::ThinkingBudgetConfig::default(),
        );

        // 1. Gemini 动态思考哨兵 thinkingBudget=-1（如 agy_cli gemini-api:* 请求）：不得被误判为关闭思考
        let req_dynamic = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": -1
                }
            }
        });
        let wrapped = wrap_request(&req_dynamic, "test-p", "gemini-3-flash", None, None, None);
        let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["includeThoughts"], true);
        assert_eq!(tc["thinkingLevel"], "HIGH");
        assert!(
            tc.get("thinkingBudget").is_none(),
            "thinkingLevel 模型收到 -1 动态思考时不得被写为 thinkingBudget: 0"
        );

        // 2. 仅传 thinkingBudget=-1（未显式传 includeThoughts）：同样视为开启动态思考
        let req_bare_neg1 = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {
                "thinkingConfig": { "thinkingBudget": -1 }
            }
        });
        let wrapped = wrap_request(&req_bare_neg1, "test-p", "gemini-3-flash", None, None, None);
        let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["includeThoughts"], true);
        assert_eq!(tc["thinkingLevel"], "HIGH");
        assert!(tc.get("thinkingBudget").is_none());

        // 3. 显式 thinkingBudget=0（无论是否带 includeThoughts=true）：严格关闭思考
        for req_zero in [
            json!({
                "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                "generationConfig": { "thinkingConfig": { "thinkingBudget": 0 } }
            }),
            json!({
                "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                "generationConfig": { "thinkingConfig": { "includeThoughts": true, "thinkingBudget": 0 } }
            }),
        ] {
            let wrapped = wrap_request(&req_zero, "test-p", "gemini-3-flash", None, None, None);
            let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
            assert_eq!(tc["includeThoughts"], false);
            assert_eq!(tc["thinkingBudget"], 0);
        }

        // 4. 预算通道模型（gemini-3.7-flash-high）收到 thinkingBudget=-1：保持思考开启（thinkingBudget=-1）
        let wrapped_budget_model = wrap_request(
            &req_dynamic,
            "test-p",
            "gemini-3.7-flash-high",
            None,
            None,
            None,
        );
        let tc = &wrapped_budget_model["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["includeThoughts"], true);
        assert_eq!(tc["thinkingBudget"], -1);
        assert!(tc.get("thinkingLevel").is_none());

        // 5. 显式 includeThoughts=false（即使同时携带 thinkingBudget=-1）：严格关闭思考（与 handlers/gemini.rs 对齐）
        for req_false in [
            json!({
                "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                "generationConfig": {
                    "thinkingConfig": { "includeThoughts": false }
                }
            }),
            json!({
                "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                "generationConfig": {
                    "thinkingConfig": { "includeThoughts": false, "thinkingBudget": -1 }
                }
            }),
        ] {
            let wrapped = wrap_request(&req_false, "test-p", "gemini-3-flash", None, None, None);
            let tc = &wrapped["request"]["generationConfig"]["thinkingConfig"];
            assert_eq!(tc["includeThoughts"], false);
            assert_eq!(tc["thinkingBudget"], 0);
        }
    }

    #[test]
    fn test_gemini_snake_case_and_preview_default_mapping_override() {
        let _test_lock = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        let _config_lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                crate::proxy::config::update_thinking_budget_config(
                    crate::proxy::config::ThinkingBudgetConfig::default(),
                );
            }
        }
        let _guard = ResetGuard;

        // 1. snake_case 外层 generation_config.thinking_config 应被规范化并映射到上游 thinkingLevel
        let snake_req = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generation_config": {
                "thinking_config": {
                    "thinking_level": "HIGH",
                    "include_thoughts": true
                }
            }
        });
        let mut cfg = crate::proxy::config::ThinkingBudgetConfig::default();
        cfg.mode_mapping
            .rules
            .insert("high".to_string(), "low".to_string());
        cfg.mode_mapping
            .rules
            .insert("default".to_string(), "medium".to_string());
        crate::proxy::config::update_thinking_budget_config(cfg);

        let wrapped = wrap_request(&snake_req, "test-p", "gemini-3.8-flash", None, None, None);
        let inner = &wrapped["request"];
        assert!(inner.get("generation_config").is_none());
        assert_eq!(
            inner["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "LOW"
        );

        // 2. 当用户显式将 default 映射为非 auto 时，gemini-3-pro-preview 未传 thinkingConfig 也应触发管线注入
        let preview_req = json!({
            "model": "gemini-3-pro-preview",
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {}
        });
        let wrapped_preview = wrap_request(
            &preview_req,
            "test-p",
            "gemini-3-pro-preview",
            None,
            None,
            None,
        );
        let preview_tc = &wrapped_preview["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(preview_tc["includeThoughts"], true);

        // 2b. gemini-3-pro-preview 仅传 thinkingLevel: "LOW" 且带历史 thought:true 时，不应将思考历史降级污染成普通文本
        let preview_thought_history = json!({
            "model": "gemini-3-pro-preview",
            "contents": [
                {"role": "user", "parts": [{"text": "hi"}]},
                {"role": "model", "parts": [{"text": "reasoning", "thought": true}, {"text": "answer"}]},
                {"role": "user", "parts": [{"text": "next"}]}
            ],
            "generationConfig": {
                "thinkingConfig": {
                    "thinkingLevel": "LOW"
                }
            }
        });
        let wrapped_history = wrap_request(
            &preview_thought_history,
            "test-p",
            "gemini-3-pro-preview",
            None,
            None,
            None,
        );
        let history_parts = wrapped_history["request"]["contents"][1]["parts"]
            .as_array()
            .expect("model history parts");
        assert_eq!(history_parts.len(), 1);
        assert_eq!(history_parts[0]["text"], "answer");
        assert_eq!(
            wrapped_history["request"]["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );

        // 3. 非 flash/pro/gemini 关键词但属于官方目录的思考模型（gpt-oss-120b-medium）也应触发并响应 off 规则
        let mut off_cfg = crate::proxy::config::ThinkingBudgetConfig::default();
        off_cfg
            .mode_mapping
            .rules
            .insert("default".to_string(), "off".to_string());
        crate::proxy::config::update_thinking_budget_config(off_cfg);

        let gpt_oss_req = json!({
            "model": "gpt-oss-120b-medium",
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {}
        });
        let wrapped_gpt_oss = wrap_request(
            &gpt_oss_req,
            "test-p",
            "gpt-oss-120b-medium",
            None,
            None,
            None,
        );
        let gpt_oss_tc = &wrapped_gpt_oss["request"]["generationConfig"]["thinkingConfig"];
        assert_eq!(gpt_oss_tc["includeThoughts"], false);
        assert_eq!(gpt_oss_tc["thinkingBudget"], 0);
    }
}
