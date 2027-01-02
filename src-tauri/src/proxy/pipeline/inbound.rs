use serde_json::{json, Value};

/// 客户端思考控制开关（三态枚举）
/// 遵循最高指令：思考开关（一票否决权） > 思考等级 > 思考预算
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientThinkingSwitch {
    /// 显式关闭（最高准则，一票否决：disabled / 0 / none / off）
    Disabled,
    /// 显式开启（enabled / on / 具体档位 / 具体预算）
    Enabled,
    /// 缺省（未传任何思考参数，或值为 default；业务铁律：缺省就是默认开）
    Default,
}

impl ClientThinkingSwitch {
    /// 是否允许开启思考（缺省即开，关则一票否决）
    pub fn is_allowed(self) -> bool {
        matches!(self, Self::Enabled | Self::Default)
    }

    /// 是否显式关闭
    pub fn is_disabled(self) -> bool {
        matches!(self, Self::Disabled)
    }
}

/// 四协议统一抽象：把“显式关闭思考”归一为路由用的 `"none"`。
///
/// 各协议只需给出**本协议自己的关闭布尔**（Gemini: includeThoughts=false 或 budget=0；
/// Claude: thinking.type=disabled 或 budget_tokens=0；OpenAI/Codex: effort=none 等），
/// 具体降档幅度完全由路由层根据官方档位数组推导（裸模型降为最低档，具名档位不受影响）。
pub fn routing_effort<'a>(explicit_disable: bool, effort: Option<&'a str>) -> Option<&'a str> {
    if explicit_disable {
        Some("none")
    } else {
        effort
    }
}

/// 经「思考模式映射」单次求值后的统一思考意图。
///
/// **单次映射不变量 (Single-Pass Mapping Invariant)**：
/// - 协议处理器仅读取 `routing_effort` 传递给模型路由，同时保留请求结构体上的客户端原始 `effort` / 开关；
/// - 统一进站管线 `configure_inbound_thinking` 对同一原始参数再做一次 `resolve_thinking_intent`，
///   从而彻底杜绝 `low -> medium -> high` 之类的二次叠加映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedThinkingIntent {
    /// 映射后的思考开关状态
    pub switch: ClientThinkingSwitch,
    /// 用于模型分档路由的思考强度（关闭为 `Some("none")`，跟随默认/auto 为 `None`）
    pub routing_effort: Option<String>,
    /// 用于 thinkingLevel / thinkingBudget 解析的目标思考强度（auto/off 时为 `None`）
    pub target_effort: Option<String>,
    /// 命中映射表的源模式键（`default` / `off` / `minimal` / `low` / `medium` / `high` / `xhigh` / `max`）
    pub source_key: &'static str,
}

pub fn resolve_thinking_intent(
    client_switch: ClientThinkingSwitch,
    client_effort: Option<&str>,
) -> ResolvedThinkingIntent {
    let tb_config = crate::proxy::config::get_thinking_budget_config();
    resolve_thinking_intent_with_config(client_switch, client_effort, &tb_config)
}

pub fn resolve_thinking_intent_with_config(
    client_switch: ClientThinkingSwitch,
    client_effort: Option<&str>,
    tb_config: &crate::proxy::config::ThinkingBudgetConfig,
) -> ResolvedThinkingIntent {
    use crate::proxy::config::ThinkingModeMappingConfig;

    let trimmed = client_effort.map(str::trim).filter(|s| !s.is_empty());

    if !tb_config.mode_mapping.enabled {
        if client_switch.is_disabled() {
            return ResolvedThinkingIntent {
                switch: ClientThinkingSwitch::Disabled,
                routing_effort: Some("none".to_string()),
                target_effort: None,
                source_key: "off",
            };
        }
        let eff = trimmed.map(str::to_string);
        let source_key = trimmed
            .and_then(ThinkingModeMappingConfig::normalize_source_key)
            .unwrap_or("default");
        return ResolvedThinkingIntent {
            switch: client_switch,
            routing_effort: eff.clone(),
            target_effort: eff,
            source_key,
        };
    }

    let source_key = if client_switch.is_disabled() {
        Some("off")
    } else if let Some(raw) = trimmed {
        ThinkingModeMappingConfig::normalize_source_key(raw)
    } else {
        Some("default")
    };

    let Some(key) = source_key else {
        // 未收录的扩展自定义字面值：不强行截断，原样透传给下游
        let eff = trimmed.map(str::to_string);
        return ResolvedThinkingIntent {
            switch: client_switch,
            routing_effort: eff.clone(),
            target_effort: eff,
            source_key: "default",
        };
    };

    let target = tb_config.mode_mapping.resolve_target(key).unwrap_or("auto");
    match target {
        "off" => ResolvedThinkingIntent {
            switch: ClientThinkingSwitch::Disabled,
            routing_effort: Some("none".to_string()),
            target_effort: None,
            source_key: key,
        },
        "auto" => ResolvedThinkingIntent {
            switch: ClientThinkingSwitch::Default,
            routing_effort: None,
            target_effort: None,
            source_key: key,
        },
        _ => ResolvedThinkingIntent {
            switch: ClientThinkingSwitch::Enabled,
            routing_effort: Some(target.to_string()),
            target_effort: Some(target.to_string()),
            source_key: key,
        },
    }
}

/// 从 JSON 值提取思考等级文本（同时兼容 `"LOW"/"HIGH"` 字符串与 `1/2/3/100` 整数）
pub fn extract_thinking_level_str(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        return None;
    }
    val.as_i64()
        .or_else(|| val.as_u64().and_then(|u| i64::try_from(u).ok()))
        .map(|n| n.to_string())
}

/// 将官方目录/请求中的 `thinkingLevel` 原值转换为上游出站 JSON 值：
/// - `min / minimal` -> `"MINIMAL"`
/// - `1 / low` -> `"LOW"`
/// - `2 / medium` -> `"MEDIUM"`
/// - `3 / high` -> `"HIGH"`
/// - `xhigh / x-high` -> `100`（对齐官方实抓 THINKING_LEVEL_XHIGH 整数值）
/// - `4`（历史未同步占位值）-> `"HIGH"` 兼容兜底
/// - `> 4` 的扩展整数（如官方实抓 `100`）-> 原样保留整数 JSON 值
fn parse_official_thinking_level_value(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().replace('_', "-").as_str() {
        "min" | "minimal" => Some(json!("MINIMAL")),
        "1" | "low" => Some(json!("LOW")),
        "2" | "medium" => Some(json!("MEDIUM")),
        "3" | "4" | "high" => Some(json!("HIGH")),
        "xhigh" | "x-high" => Some(json!(100)),
        _ => trimmed
            .parse::<i64>()
            .ok()
            .filter(|&n| n > 4)
            .map(|n| json!(n)),
    }
}

/// 统一归一化提取客户端思考开关状态（适用于 OpenAI / Claude / Gemini / Codex 等所有协议）
pub fn extract_client_thinking_switch(
    thinking_type: Option<&str>,
    budget: Option<u64>,
    effort: Option<&str>,
) -> ClientThinkingSwitch {
    let t_type = thinking_type.map(|s| s.trim().to_lowercase());
    let eff = effort.map(|s| s.trim().to_lowercase());

    // 1. 显式关闭判定（最高优先级，一票否决）
    if matches!(
        t_type.as_deref(),
        Some("disabled") | Some("off") | Some("false") | Some("0")
    ) || budget == Some(0)
        || matches!(
            eff.as_deref(),
            Some("none") | Some("off") | Some("false") | Some("0") | Some("disabled")
        )
    {
        return ClientThinkingSwitch::Disabled;
    }

    // 2. 显式开启判定（只要客户端带了有效开启标记、具体预算，或任何非空/非关闭的思考等级）
    // 注意：Anthropic 的 `thinking.type = "adaptive"`（Claude Opus 4.5+ / 5.5 自适应思考）
    // 明确属于“开启”，由模型自行决定深度，不得归为缺省或关闭。
    if matches!(
        t_type.as_deref(),
        Some("enabled") | Some("on") | Some("true") | Some("adaptive")
    ) || budget.map_or(false, |b| b > 0)
        || eff.as_deref().map_or(false, |e| {
            !e.is_empty()
                && e != "none"
                && e != "off"
                && e != "false"
                && e != "0"
                && e != "disabled"
                && e != "default"
        })
    {
        return ClientThinkingSwitch::Enabled;
    }

    // 3. 缺省（全未传，或仅为 "default"；铁律：缺省就是默认开）
    ClientThinkingSwitch::Default
}

/// 从 Gemini 原生请求（支持 `generationConfig.thinkingConfig` 与 `generation_config.thinking_config`）
/// 统一提取思考相关字段，供路由层与请求包装层共用。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GeminiThinkingFields {
    pub has_thinking_config: bool,
    pub level: Option<String>,
    pub budget: Option<i64>,
    pub include_thoughts: Option<bool>,
}

impl GeminiThinkingFields {
    pub fn client_switch(&self) -> ClientThinkingSwitch {
        let client_thinking_type = match (self.include_thoughts, self.budget) {
            (Some(false), _) => Some("disabled"),
            (_, Some(b)) if b < 0 => Some("enabled"),
            (Some(true), _) => Some("enabled"),
            _ => None,
        };
        let budget_u64 = self
            .budget
            .and_then(|b| if b < 0 { None } else { Some(b as u64) });
        extract_client_thinking_switch(client_thinking_type, budget_u64, self.level.as_deref())
    }
}

pub fn extract_gemini_thinking_fields(body_or_inner: &Value) -> GeminiThinkingFields {
    let inner = body_or_inner.get("request").unwrap_or(body_or_inner);
    let gen_config = inner
        .get("generationConfig")
        .or_else(|| inner.get("generation_config"));
    let thinking_cfg = gen_config.and_then(|gc| {
        gc.get("thinkingConfig")
            .or_else(|| gc.get("thinking_config"))
    });

    let Some(tc) = thinking_cfg else {
        return GeminiThinkingFields::default();
    };

    let level = tc
        .get("thinkingLevel")
        .or_else(|| tc.get("thinking_level"))
        .or_else(|| tc.get("reasoning_effort"))
        .or_else(|| tc.get("reasoningEffort"))
        .or_else(|| tc.get("effort"))
        .and_then(extract_thinking_level_str);
    let budget = tc
        .get("thinkingBudget")
        .or_else(|| tc.get("thinking_budget"))
        .or_else(|| tc.get("budget_tokens"))
        .or_else(|| tc.get("budgetTokens"))
        .or_else(|| tc.get("max_tokens"))
        .or_else(|| tc.get("maxTokens"))
        .and_then(|v| v.as_i64());
    let include_thoughts = tc
        .get("includeThoughts")
        .or_else(|| tc.get("include_thoughts"))
        .and_then(|v| v.as_bool());

    GeminiThinkingFields {
        has_thinking_config: true,
        level,
        budget,
        include_thoughts,
    }
}

pub fn extract_gemini_thinking_intent(
    body_or_inner: &Value,
) -> (GeminiThinkingFields, ResolvedThinkingIntent) {
    let fields = extract_gemini_thinking_fields(body_or_inner);
    let switch = fields.client_switch();
    let intent = resolve_thinking_intent(switch, fields.level.as_deref());
    (fields, intent)
}

/// 将 Gemini 请求中常见的 `snake_case` 外层/思考配置键（`generation_config` / `thinking_config` /
/// `thinking_level` / `thinking_budget` / `include_thoughts`）原地归并到标准 `camelCase` 键，
/// 避免上下游同时出现重复键或因外层键名为 `snake_case` 而漏读。
pub fn normalize_gemini_snake_case_thinking_config(inner_request: &mut Value) {
    let Some(root_obj) = inner_request.as_object_mut() else {
        return;
    };

    if let Some(snake_gc) = root_obj.remove("generation_config") {
        match root_obj.get_mut("generationConfig") {
            Some(Value::Object(camel_gc)) => {
                if let Value::Object(snake_map) = snake_gc {
                    for (k, v) in snake_map {
                        camel_gc.entry(k).or_insert(v);
                    }
                }
            }
            None => {
                root_obj.insert("generationConfig".to_string(), snake_gc);
            }
            _ => {}
        }
    }

    let Some(gc_obj) = root_obj
        .get_mut("generationConfig")
        .and_then(|v| v.as_object_mut())
    else {
        return;
    };

    if let Some(snake_tc) = gc_obj.remove("thinking_config") {
        match gc_obj.get_mut("thinkingConfig") {
            Some(Value::Object(camel_tc)) => {
                if let Value::Object(snake_map) = snake_tc {
                    for (k, v) in snake_map {
                        camel_tc.entry(k).or_insert(v);
                    }
                }
            }
            None => {
                gc_obj.insert("thinkingConfig".to_string(), snake_tc);
            }
            _ => {}
        }
    }

    let Some(tc_obj) = gc_obj
        .get_mut("thinkingConfig")
        .and_then(|v| v.as_object_mut())
    else {
        return;
    };

    for (snake_key, camel_key) in [
        ("thinking_level", "thinkingLevel"),
        ("thinking_budget", "thinkingBudget"),
        ("include_thoughts", "includeThoughts"),
        ("reasoning_effort", "thinkingLevel"),
        ("reasoningEffort", "thinkingLevel"),
    ] {
        if let Some(val) = tc_obj.remove(snake_key) {
            tc_obj.entry(camel_key).or_insert(val);
        }
    }
}

/// 统一进站思考管线（InboundThinkingPipeline）
/// 接收任何协议转译成的 Google contents 统一报文，单向流转执行：
/// 1. 签名校验只看目标模型与签名本身，四个协议同一规则
/// 2. 思考块首位强制排序与占位符规范化
/// 3. 状态机历史思维链无损复活 (Hydration)
/// 4. 终审脱敏与前缀缓存格式规范化 (Finalize)
pub struct InboundThinkingPipeline;

impl InboundThinkingPipeline {
    /// 执行统一进站处理
    pub fn process_contents(
        contents: &mut Vec<Value>,
        target_model: &str,
        is_thinking_enabled: bool,
        session_id: Option<&str>,
        is_retry: bool,
    ) {
        let is_claude = target_model.to_lowercase().contains("claude");

        // 0. 工具调用 ID 统一归一化治理（Pipeline First）：
        // 彻底解决不同客户端在 tool call ID 格式上不一致（如缺少下划线 `call573077` vs `call_573077`）的问题，
        // 将 `functionCall.id` 与 `functionResponse.id` 统一对齐为带 `_` 的标准形态 (`call_...`)。
        Self::normalize_tool_call_ids(contents);

        // 0.05 工具名称双向自愈与非法回执降级防护（Pipeline First 统一治理，Fixes #3679）：
        Self::repair_and_sanitize_tool_names(contents);

        // 0.1 连续工具调用轮次合并（Pipeline First 统一治理）：
        // 当客户端将并行工具调用拆散为多个连续的 assistant/model 轮次时，
        // 必须将其合并为一个单一的 model content 轮次。
        // 遵循 Google v1internal 规则：一个 model 轮次内仅首个部件需带签名，后续部件可不带签名；
        // 若拆为多个 model 轮次，后续轮次将因缺失独立签名被直接拒收 400。
        Self::merge_consecutive_function_call_turns(contents);

        // 0.15 工具调用与回执相邻性对齐（Pipeline First 统一治理）：
        // 把夹在 functionCall 轮与 functionResponse 轮之间的纯文本 model 轮折回调用轮：
        // - Claude 目标：避免把夹层正文当作末尾 assistant prefill 拒收 400；
        // - Gemini 目标：避免独立夹层 model 轮在紧随其后的那一轮因处于 last_model_idx 被挂上会话签名、
        //   下一轮不再是末轮又丢失签名，从而造成历史前缀跳变与上下文缓存失效。
        Self::fold_commentary_between_call_and_response(contents);

        // 0.2 统一上下文结构对齐（Pipeline First 统一治理）：
        // 将连续的 user 消息直到下一个 model，统一合并为一个 user 轮次的多个 block (parts)，保持严格顺序。
        // 这彻底消除了 Adapter 层各自为政导致的轮次错位，使得四大协议进入流水线后结构 100% 同构！
        // 连续 user 轮**保持独立**（对齐官方形态）。
        //
        // 历史实现会把连续 user 轮的 parts 合并进前一个 content，理由是
        // "Gemini 强制要求 user/model 交替"。但官方 Antigravity 报文里连续 user 轮
        // 是常态（`f81eae5c` 的 contents[11] 用户消息紧接 contents[12] SYSTEM_MESSAGE，
        // 两者独立），v1internal 上游并不要求严格交替。
        //
        // 实测（2026-09-26，`gemini-3.8-flash-tiered` @ daily）：
        //   两个独立 user content     → 200，上下文理解正确
        //   合并为单个 user content   → 200，上下文理解正确
        // 两者都成立，故按官方形态保留独立，以获得跨协议一致的前缀字节。

        // 预先计算每一轮的前置因果锚点 (causal anchor)，以便无 ID 的 Gemini 原生工具调用也能无损合成确定性 ID
        let anchors: Vec<String> = (0..contents.len())
            .map(|i| {
                let preceding = if i > 0 { contents.get(i - 1) } else { None };
                crate::proxy::thinking_store::compute_causal_anchor(preceding)
            })
            .collect();

        // 1. 协议策略清洗与位置规范化
        for (msg_idx, content) in contents.iter_mut().enumerate() {
            let _anchor = &anchors[msg_idx];
            let is_model = matches!(
                content.get("role").and_then(|r| r.as_str()),
                Some("model") | Some("assistant")
            ) || content
                .get("parts")
                .and_then(|p| p.as_array())
                .map_or(false, |parts| {
                    parts.iter().any(|p| p.get("functionCall").is_some())
                });

            if let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut()) {
                if is_model {
                    let mut thinking_part = None;
                    let mut extra_thinking_parts = Vec::new();
                    let mut other_parts = Vec::new();
                    // [2026-09-27] 占位思考块被丢弃时，若其携带真实签名则暂存于此，
                    // 组装阶段转挂到该轮第一个非思考 part（锚点）。
                    let mut placeholder_sig: Option<String> = None;

                    for mut part in parts.drain(..) {
                        // 铁律：只认 thought: true。真机报文的正文 part 同样携带签名，
                        // 绝不能凭"有签名"判定思考块 —— 否则可见回答会被改写成内部思考，
                        // 并静默丢弃该轮唯一的签名。
                        let is_thought = crate::proxy::thinking_store::is_thought_part(&part);

                        if is_thought {
                            let text = part.get("text").and_then(|v| v.as_str()).unwrap_or("");
                            let is_placeholder =
                                crate::proxy::thinking_store::is_placeholder_thought(text);

                            // 校验客户端签名有效性与模型兼容性
                            let mut effective_sig = None;
                            if let Some(sig) = part
                                .get("thoughtSignature")
                                .or_else(|| part.get("thought_signature"))
                                .or_else(|| part.get("signature"))
                                .and_then(|s| s.as_str())
                            {
                                if sig == crate::proxy::thinking_store::SENTINEL_SIGNATURE {
                                    // Claude 模型绝不接受 Gemini 哨兵签名，避免触发 400 Invalid signature
                                    if !is_claude {
                                        effective_sig = Some(sig.to_string());
                                    }
                                } else if sig.len() >= 50 {
                                    let cached_family = crate::proxy::SignatureCache::global()
                                        .get_signature_family(sig);
                                    let compatible = match cached_family {
                                        Some(family) => {
                                            crate::proxy::mappers::common_utils::is_model_compatible(
                                                &family,
                                                target_model,
                                            ) || (is_claude
                                                && family.to_lowercase().contains("claude"))
                                        }
                                        None => {
                                            if target_model.to_lowercase().contains("gemini") {
                                                crate::proxy::thinking_store::is_likely_gemini_signature(sig)
                                            } else if is_claude {
                                                crate::proxy::thinking_store::is_claude_signature(
                                                    sig,
                                                )
                                            } else {
                                                true
                                            }
                                        }
                                    };
                                    if compatible {
                                        let final_sig = if is_claude {
                                            crate::proxy::thinking_store::ensure_google_claude_thought_signature(sig)
                                        } else {
                                            sig.to_string()
                                        };
                                        effective_sig = Some(final_sig);
                                    } else if target_model.to_lowercase().contains("gemini") {
                                        tracing::warn!(
                                            "[InboundPipeline] Stripping foreign signature (len: {}) from thought block for Gemini model {}",
                                            sig.len(), target_model
                                        );
                                        effective_sig = None;
                                    } else if is_claude {
                                        tracing::warn!(
                                            "[InboundPipeline] Stripping foreign signature (len: {}) from thought block for Claude model {}",
                                            sig.len(), target_model
                                        );
                                        effective_sig = None;
                                    }
                                }
                            }

                            // [2026-09-27] 占位思考块直接丢弃（不写思考块），签名照常落锚点。
                            //
                            // 官方样本（baogao.txt 24 轮）：9 轮无思考块但首非思考 part 带签名，
                            // 「无思考块 + 锚点带签名」是官方标准形态。占位思考块（空 /
                            // "." / "..." / 空格 / "·" 等）无信息量，不该出现在出站报文中：
                            // 它曾是网关"防御性占位"的产物（FIX #3382 / Layer-2 压缩已移除）。
                            //
                            // 若占位块本身携带真实签名（客户端把签名误挂在思考块上），
                            // 签名不随思考块丢弃 —— 摘出后挂到第一个非思考 part（锚点），
                            // finalize 的 place_turn_signature 会按锚点规则最终归位。
                            let text_trimmed = text.trim();
                            if is_placeholder || text_trimmed.is_empty() {
                                if let Some(ref sig) = effective_sig {
                                    // 占位思考块携带的签名：转移给该轮锚点（首个非思考 part）
                                    placeholder_sig = Some(sig.clone());
                                    tracing::debug!(
                                        "[InboundPipeline] Placeholder thought block dropped; its signature (len: {}) kept for anchor backfill.",
                                        sig.len(),
                                    );
                                } else {
                                    tracing::debug!(
                                        "[InboundPipeline] Placeholder thought block dropped (text={:?}).",
                                        text_trimmed,
                                    );
                                }
                                continue;
                            }

                            let final_thought_text = text;

                            let thought_obj = json!({
                                "text": final_thought_text,
                                "thought": true,
                            });
                            // 思考块本身不挂签名。签名落到该轮第一个非思考 part。
                            if let Some(sig) = effective_sig {
                                if placeholder_sig.is_none() {
                                    placeholder_sig = Some(sig);
                                }
                            }

                            // Gemini 历史不回传思考正文（Mac IDE 0 次回传，桌面端回传也能通）。
                            // Claude 两边都回传思考正文，保留。
                            if is_claude {
                                if thinking_part.is_none() {
                                    thinking_part = Some(thought_obj);
                                } else if !final_thought_text.is_empty() {
                                    extra_thinking_parts
                                        .push(json!({ "text": final_thought_text }));
                                }
                            }
                        } else {
                            if let Some(obj) = part.as_object_mut() {
                                // 规范化字段：若客户端携带蛇形 thought_signature 且无驼峰字段，平滑重命名为标准 thoughtSignature 保留
                                if let Some(sig) = obj.remove("thought_signature") {
                                    if !obj.contains_key("thoughtSignature") {
                                        obj.insert("thoughtSignature".to_string(), sig);
                                    }
                                }
                                let sig_owned = obj
                                    .get("thoughtSignature")
                                    .and_then(|s| s.as_str())
                                    .map(|s| s.to_string());
                                if let Some(sig_str) = sig_owned.as_deref() {
                                    if is_claude {
                                        // 黄金法则（官方抓包对齐）：Claude 模型严禁携带 Gemini 签名或哨兵，只保留合法的 Claude 签名
                                        if !crate::proxy::thinking_store::is_sentinel_signature(
                                            sig_str,
                                        ) && crate::proxy::thinking_store::is_real_signature(
                                            sig_str,
                                        ) && crate::proxy::thinking_store::is_claude_signature(
                                            sig_str,
                                        ) {
                                            let final_sig = crate::proxy::thinking_store::ensure_google_claude_thought_signature(sig_str);
                                            obj.insert(
                                                "thoughtSignature".to_string(),
                                                json!(final_sig),
                                            );
                                            if let Some(fc) = obj.get("functionCall") {
                                                if let Some(id) =
                                                    fc.get("id").and_then(|v| v.as_str())
                                                {
                                                    if let Some(sid) = session_id {
                                                        crate::proxy::SignatureCache::global()
                                                            .cache_tool_signature(
                                                                sid,
                                                                id,
                                                                sig_str.to_string(),
                                                            );
                                                    }
                                                }
                                            }
                                            if let Some(sid) = session_id {
                                                crate::proxy::SignatureCache::global()
                                                    .cache_session_signature(
                                                        sid,
                                                        sig_str.to_string(),
                                                        msg_idx,
                                                    );
                                            }
                                        } else {
                                            // 异构签名（如从 Gemini 切到 Claude 时遗留的短签名或哨兵）：全量清理剥除，对齐官方形态！
                                            obj.remove("thoughtSignature");
                                        }
                                    } else if target_model.to_lowercase().contains("gemini") {
                                        if crate::proxy::thinking_store::is_sentinel_signature(sig_str) {
                                            // 官方跳过验签哨兵 (Base64 或历史明文)：客户端自带的合法哨兵，予以保留
                                        } else if crate::proxy::thinking_store::is_real_signature(sig_str)
                                            && crate::proxy::thinking_store::is_likely_gemini_signature(sig_str)
                                        {
                                            if let Some(fc) = obj.get("functionCall") {
                                                if let Some(id) = fc.get("id").and_then(|v| v.as_str()) {
                                                    if let Some(sid) = session_id {
                                                        crate::proxy::SignatureCache::global()
                                                            .cache_tool_signature(
                                                                sid,
                                                                id,
                                                                sig_str.to_string(),
                                                            );
                                                    }
                                                }
                                            }
                                            if let Some(sid) = session_id {
                                                crate::proxy::SignatureCache::global()
                                                    .cache_session_signature(sid, sig_str.to_string(), msg_idx);
                                            }
                                        } else {
                                            obj.remove("thoughtSignature");
                                        }
                                    }
                                }
                            }
                            // 非思考部件：可能是普通正文/过程进度说明（commentary），也可能是 functionCall 等
                            // Claude 桌面端把 thoughtSignature 挂在该轮第一个非思考 part 上，这里不剥。
                            let is_plain_text = part.get("text").is_some()
                                && part.get("functionCall").is_none()
                                && part.get("functionResponse").is_none();

                            if is_plain_text {
                                let raw_text =
                                    part.get("text").and_then(|v| v.as_str()).unwrap_or("");
                                if raw_text.trim().is_empty() {
                                    // 丢弃纯空白文本部件，避免触发 Gemini 400 校验或破坏前缀缓存哈希稳定性
                                    continue;
                                }

                                // 丢弃占位文本部件（如 "..."、"·" 等无意义客户端脏数据）：
                                // 若携带有真实签名，先将签名暂存至 placeholder_sig，防止有效凭证随占位文本丢弃
                                if crate::proxy::thinking_store::is_placeholder_thought(raw_text) {
                                    if placeholder_sig.is_none() {
                                        if let Some(sig) = part
                                            .get("thoughtSignature")
                                            .or_else(|| part.get("thought_signature"))
                                            .and_then(|s| s.as_str())
                                            .filter(|s| {
                                                crate::proxy::thinking_store::is_real_signature(s)
                                                    && crate::proxy::thinking_store::is_likely_gemini_signature(s)
                                            })
                                        {
                                            placeholder_sig = Some(sig.to_string());
                                        }
                                    }
                                    tracing::debug!(
                                        "[InboundPipeline] Dropped placeholder text part (text={:?})",
                                        raw_text
                                    );
                                    continue;
                                }

                                // 跨家族协议自愈：检查是否夹带 <think> 标签包裹的思考内容（如从 Claude 跨切回 Gemini）
                                if let Some((extracted_thought, clean_visible)) =
                                    crate::proxy::thinking_store::extract_think_tags(raw_text)
                                {
                                    if thinking_part.is_none() && is_thinking_enabled {
                                        if crate::proxy::thinking_store::is_meaningful_thought(
                                            &extracted_thought,
                                        ) {
                                            // 铁律 I4：思考块绝不携带签名
                                            // （官方报文里 thought:true 的 part 没有 thoughtSignature）
                                            let t_obj = json!({
                                                "text": extracted_thought.as_str(),
                                                "thought": true,
                                            });
                                            thinking_part = Some(t_obj);
                                        }
                                    }
                                    if !clean_visible.is_empty() {
                                        other_parts.push(json!({ "text": clean_visible }));
                                    }
                                    continue;
                                }

                                // 协议无关自愈：检查是否夹带旧版遗留思考前缀 (如 **Thinking**)
                                if raw_text.trim_start().starts_with("**Thinking**") {
                                    let clean_thought = Self::strip_thinking_prefix(raw_text);
                                    if thinking_part.is_none() && is_thinking_enabled {
                                        if crate::proxy::thinking_store::is_meaningful_thought(
                                            &clean_thought,
                                        ) {
                                            // 铁律 I4：思考块绝不携带签名
                                            let t_obj = json!({
                                                "text": clean_thought,
                                                "thought": true,
                                            });
                                            thinking_part = Some(t_obj);
                                        }
                                    }
                                    // 若已有思考块，该遗留思考块作为陈旧副本剥离，防止二次污染正文
                                    continue;
                                }

                                other_parts.push(part);
                            } else {
                                other_parts.push(part);
                            }
                        }
                    }

                    // [Claude 目标模型防 400 校验 (Ref #3718, #3733)]:
                    // Anthropic 验签引擎约束：若存在 thought: true 部件，该轮必须具有合法真实签名；
                    // 若该轮没有任何合法的 Claude 真实签名（例如从 Gemini 跨模型切过来，或无签名的历史思考）：
                    // 严禁组装出无签名的 thought: true 部件。有其他部件时直接丢弃思考块；无其他部件时降级为纯文本。
                    if is_claude {
                        let claude_has_sig = placeholder_sig.as_deref().is_some_and(|s| {
                            crate::proxy::thinking_store::is_real_signature(s)
                                && crate::proxy::thinking_store::is_claude_signature(s)
                        }) || other_parts.iter().any(|p| {
                            crate::proxy::thinking_store::extract_part_signature(p, true).is_some()
                        });

                        if !claude_has_sig {
                            if other_parts.is_empty() {
                                if let Some(ref tp) = thinking_part {
                                    if let Some(txt) = tp.get("text").and_then(Value::as_str) {
                                        if !txt.is_empty() {
                                            other_parts.push(json!({ "text": txt }));
                                        }
                                    }
                                }
                            }
                            thinking_part = None;
                            extra_thinking_parts.clear();
                        }
                    }

                    // 核心前缀保序：首位强制存在且仅存在一个 thinking_part，其余正文与工具调用紧随其后
                    let mut new_parts = Vec::with_capacity(parts.len() + 1);
                    if let Some(tp) = thinking_part {
                        new_parts.push(tp);
                    }
                    new_parts.extend(extra_thinking_parts);
                    new_parts.extend(other_parts);

                    // [2026-09-27] 占位思考块/占位文本被丢弃时的签名转移：
                    // Gemini：有工具调用时落到第一个 functionCall。Claude：落到第一个非思考 part。
                    if let Some(sig) = placeholder_sig.take() {
                        let anchor_idx = crate::proxy::thinking_store::find_turn_anchor_with(
                            &new_parts, !is_claude,
                        );
                        let anchor = anchor_idx.and_then(|idx| new_parts.get_mut(idx));
                        if let Some(anchor) = anchor {
                            if let Some(obj) = anchor.as_object_mut() {
                                obj.insert("thoughtSignature".to_string(), json!(sig));
                            }
                        }
                    }

                    *parts = new_parts;
                }

                // 全协议通用工具回执与多模态解构治理（无论当前外层 role 是 user 还是 model）：
                // 1. 若客户端回传的 functionCall.args 为 JSON 字符串，尝试反序列化为 Object，防上游 400
                // 2. 若客户端回传的 functionResponse.response 为非 Object，自动包装为 {"output": response}
                // 3. 多模态工具响应深度解构：确保全协议 (OpenAI / Claude / Gemini / Responses) 的工具结果中夹带的图片均被提升为独立的 inlineData 视觉感知输入
                let mut extra_inline_parts = Vec::new();
                for part in parts.iter_mut() {
                    if let Some(fc) = part.get_mut("functionCall") {
                        if let Some(args_val) = fc.get_mut("args") {
                            if let Some(args_str) = args_val.as_str() {
                                if let Ok(parsed_obj) = serde_json::from_str::<Value>(args_str) {
                                    if parsed_obj.is_object() {
                                        *args_val = parsed_obj;
                                    }
                                }
                            }
                        }
                    }
                    if let Some(fr) = part.get_mut("functionResponse") {
                        // 不按工具名豁免。名字会随协议改写（local_shell_call → shell）。
                        // 日志里的 data:image 由 extract_multimodal_from_tool_text 按形态拒绝。
                        if let Some(resp) = fr.get_mut("response") {
                            if !resp.is_object() {
                                *resp = json!({ "output": resp.clone() });
                            } else if let Some(resp_obj) = resp.as_object_mut() {
                                // [Pipeline First] 对齐原生 Antigravity 铁律：工具回执必须使用 "output" 字段，消除 "result" 等方言差异
                                if !resp_obj.contains_key("output")
                                    && resp_obj.contains_key("result")
                                {
                                    if let Some(res_val) = resp_obj.remove("result") {
                                        resp_obj.insert("output".to_string(), res_val);
                                    }
                                }
                            }
                            for key in ["result", "output"] {
                                if let Some(v) = resp.get_mut(key) {
                                    if let Some(s) = v.as_str() {
                                        if s.contains("data:image/") {
                                            let clean_s = crate::proxy::mappers::common_utils::extract_multimodal_from_tool_text(s, &mut extra_inline_parts);
                                            *v = json!(clean_s);
                                        }
                                    }
                                }
                            }
                            // [Pipeline First] 空输出防幻觉统一兜底：避免空字符串导致模型幻觉或 Gemini 400 校验异常
                            if let Some(resp_obj) = resp.as_object_mut() {
                                if let Some(v) = resp_obj.get_mut("output") {
                                    if let Some(s) = v.as_str() {
                                        if s.trim().is_empty() {
                                            *v = json!("Command executed successfully.");
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                parts.extend(extra_inline_parts);
            }
        }

        // 2. 状态机无损复活 (Hydration)
        // 开思考时全局复活；关思考时若包含工具调用，亦执行复活以取回历史工具防伪签名
        let has_function_call = contents.iter().any(|c| {
            c.get("parts")
                .and_then(|p| p.as_array())
                .map_or(false, |parts| {
                    parts.iter().any(|p| p.get("functionCall").is_some())
                })
        });
        if (is_thinking_enabled || has_function_call) && !is_retry {
            if let Some(s_id) = session_id {
                crate::proxy::thinking_store::hydrate_gemini_contents_with_model(
                    s_id,
                    contents,
                    Some(target_model),
                );
            }
        }

        // 3. 终审把关与脱敏规范化 (Finalize)
        crate::proxy::thinking_store::finalize_gemini_contents_thinking_with_options(
            contents,
            is_thinking_enabled,
            Some(target_model),
            session_id,
            is_retry,
        );

        // 4. 工具回执 role 归一化（对齐官方 Antigravity 形态，Gemini -> model, Claude -> user）。
        //    必须放在**末位**：若前置，回执轮会进入上面的 `is_model` 分支，
        //    从而跳过 `role == "user"` 分支里的多模态解构（图片提升为 inlineData）。
        Self::normalize_function_response_roles(contents, target_model);

        // 5. 全协议多模态保鲜滑动窗口与累积容量治理（Pipeline First）：
        let multimodal_cfg = crate::proxy::config::get_multimodal_config();
        Self::apply_multimodal_sliding_window_and_limits(contents, &multimodal_cfg);
    }

    /// [Signature-Retry] 流水线统一处理签名（协议无关）。
    ///
    /// 收到上游 400 签名错误后、同账号重试前调用：
    /// 1. 思考块降级为普通正文（保留推理连续性，不再丢弃）；
    /// 2. 移除所有 `thoughtSignature` / `thought_signature`，保留正文与工具调用；
    /// 3. Gemini 目标的工具调用回填/保留官方哨兵；
    /// 4. 让该会话的 ThinkingStore / SignatureCache 签名全部失效。
    ///
    /// 不依赖具体协议 AST，任何协议只要最终落到 Gemini 载荷都适用。
    pub fn strip_signatures_for_retry(
        body: &mut Value,
        session_id: Option<&str>,
        target_model: &str,
    ) -> usize {
        let root = if body.get("request").is_some() {
            body.get_mut("request").unwrap()
        } else {
            body
        };

        let is_claude_target = target_model.to_lowercase().contains("claude");
        let mut stripped = 0usize;
        let mut degraded_thoughts = 0usize;
        let mut strip_parts = |parts: &mut Vec<Value>| {
            // 思考块降级为普通正文：无签名时 Claude 目标会 400，Gemini 目标也无需保留
            // thought 语义；但思考内容本身是有效上下文，降级为 text 可保留推理连续性。
            for part in parts.iter_mut() {
                if part.get("thought").and_then(|v| v.as_bool()) == Some(true) {
                    if let Some(obj) = part.as_object_mut() {
                        for key in ["thoughtSignature", "thought_signature"] {
                            if obj.remove(key).is_some() {
                                stripped += 1;
                            }
                        }
                        obj.remove("thought");
                        degraded_thoughts += 1;
                    }
                }
            }
            for part in parts.iter_mut() {
                if let Some(obj) = part.as_object_mut() {
                    for key in ["thoughtSignature", "thought_signature"] {
                        // 官方哨兵不是真实签名，是让上游跳过验签的合法占位，重试时必须保留
                        let keep = obj
                            .get(key)
                            .and_then(|v| v.as_str())
                            .map(crate::proxy::thinking_store::is_sentinel_signature)
                            .unwrap_or(false);
                        if !keep && obj.remove(key).is_some() {
                            stripped += 1;
                        }
                    }
                    // Gemini 目标的工具调用失去真实签名后，回填官方哨兵，避免重试再次 400
                    if !is_claude_target
                        && obj.contains_key("functionCall")
                        && !obj.contains_key("thoughtSignature")
                        && !obj.contains_key("thought_signature")
                    {
                        obj.insert(
                            "thoughtSignature".to_string(),
                            serde_json::json!(crate::proxy::thinking_store::SENTINEL_SIGNATURE),
                        );
                    }
                }
            }
            // 去除降级后可能留下的空部件
            parts.retain(|p| p.as_object().map_or(true, |o| !o.is_empty()));
        };

        if let Some(contents) = root.get_mut("contents").and_then(Value::as_array_mut) {
            for content in contents.iter_mut() {
                if let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) {
                    strip_parts(parts);
                }
            }
            // 降级/清理后可能留下空轮，空 parts 会触发上游 400
            contents.retain(|c| {
                c.get("parts")
                    .and_then(Value::as_array)
                    .map_or(true, |p| !p.is_empty())
            });
        }

        let sys_key = if root.get("systemInstruction").is_some() {
            "systemInstruction"
        } else {
            "system_instruction"
        };
        if let Some(parts) = root
            .get_mut(sys_key)
            .and_then(|s| s.get_mut("parts"))
            .and_then(Value::as_array_mut)
        {
            strip_parts(parts);
        }

        if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
            let cleared = crate::proxy::thinking_store::ThinkingStore::global()
                .invalidate_session_signatures(sid);
            crate::proxy::SignatureCache::global().delete_session_signature(sid);
            tracing::warn!(
                "[Signature-Retry] target={} stripped {} signature field(s), degraded {} thought block(s) to text, invalidated {} stored signature(s) for session {}",
                target_model,
                stripped,
                degraded_thoughts,
                cleared,
                sid
            );
        } else if stripped > 0 || degraded_thoughts > 0 {
            tracing::warn!(
                "[Signature-Retry] target={} stripped {} signature field(s), degraded {} thought block(s) to text",
                target_model,
                stripped,
                degraded_thoughts
            );
        }

        stripped
    }

    /// [Inbound Pre-filter] 在协议转换前预清洗 Gemini 载荷签名（与 Claude AST 预过滤对齐）。
    ///
    /// 只处理 `contents` 中 part 的签名字段：
    /// - 保留目标家族合法签名 / Gemini 官方哨兵；
    /// - 删除空、过短、异构签名；
    /// - 思考文本、工具调用、functionResponse 一律保留；
    /// - 蛇形 `thought_signature` 统一归一为 `thoughtSignature`。
    pub fn sanitize_inbound_signatures(request: &mut Value, target_model: &str) -> usize {
        let root = if request.get("request").is_some() {
            request.get_mut("request").unwrap()
        } else {
            request
        };
        let is_claude_target = target_model.to_lowercase().contains("claude");
        let mut stripped = 0usize;

        let Some(contents) = root.get_mut("contents").and_then(Value::as_array_mut) else {
            return 0;
        };
        let mut sanitize_parts = |parts: &mut Vec<Value>| {
            for part in parts.iter_mut() {
                let Some(obj) = part.as_object_mut() else {
                    continue;
                };
                let sig = obj
                    .get("thoughtSignature")
                    .or_else(|| obj.get("thought_signature"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let Some(sig) = sig else {
                    obj.remove("thoughtSignature");
                    obj.remove("thought_signature");
                    continue;
                };

                let keep = if is_claude_target {
                    crate::proxy::thinking_store::is_claude_signature(&sig)
                } else {
                    crate::proxy::thinking_store::is_sentinel_signature(&sig)
                        || crate::proxy::thinking_store::is_likely_gemini_signature(&sig)
                };

                if keep {
                    obj.insert("thoughtSignature".to_string(), json!(sig));
                    obj.remove("thought_signature");
                } else {
                    obj.remove("thoughtSignature");
                    obj.remove("thought_signature");
                    stripped += 1;
                }
            }
        };
        for content in contents.iter_mut() {
            if let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) {
                sanitize_parts(parts);
            }
        }
        let sys_key = if root.get("systemInstruction").is_some() {
            "systemInstruction"
        } else {
            "system_instruction"
        };
        if let Some(parts) = root
            .get_mut(sys_key)
            .and_then(|s| s.get_mut("parts"))
            .and_then(Value::as_array_mut)
        {
            sanitize_parts(parts);
        }

        if stripped > 0 {
            tracing::warn!(
                "[Signature-Prefilter] target={} stripped {} invalid/foreign signature(s) from inbound payload",
                target_model,
                stripped
            );
        }
        stripped
    }

    fn is_managed_multimodal_mime(mime: &str) -> bool {
        let lower = mime.trim().to_ascii_lowercase();
        lower.is_empty()
            || lower.starts_with("image/")
            || lower == "application/pdf"
            || lower.starts_with("audio/")
            || lower.starts_with("video/")
    }

    fn multimodal_label_for_mime(mime: &str) -> &'static str {
        let lower = mime.trim().to_ascii_lowercase();
        if lower.is_empty() || lower.starts_with("image/") {
            "Image"
        } else if lower == "application/pdf" {
            "PDF"
        } else if lower.starts_with("audio/") {
            "Audio"
        } else if lower.starts_with("video/") {
            "Video"
        } else {
            "Media"
        }
    }

    fn format_pruned_multimodal_notice(
        seq: usize,
        is_remote: bool,
        mime: &str,
        strategy: &str,
        max_total_mb: usize,
    ) -> String {
        let label = Self::multimodal_label_for_mime(mime);
        if is_remote {
            if strategy.eq_ignore_ascii_case("memory") {
                format!(
                    "[Historical Remote {} #{}: omitted due to memory budget]",
                    label, seq
                )
            } else {
                format!(
                    "[Historical Remote {} #{}: omitted to preserve context]",
                    label, seq
                )
            }
        } else if strategy.eq_ignore_ascii_case("memory") {
            format!(
                "[Historical {} #{}: omitted due to memory budget ({}, {} MB max)]",
                label, seq, mime, max_total_mb
            )
        } else {
            format!(
                "[Historical {} #{}: omitted to preserve context ({})]",
                label, seq, mime
            )
        }
    }

    /// 全协议多模态历史保鲜滑动窗口与累积容量治理（Pipeline First）：
    /// 1. 扫描所有 contents 中的多模态 parts（含 `image/*`、`application/pdf`、`audio/*`、`video/*` 的 `inlineData` 与 `fileData` 远程直链），
    ///    同时覆盖顶层 `contents[i].parts` 与嵌套在工具回执内的 `functionResponse.parts`；
    /// 2. 若启用了保鲜滑动窗口（enable_sliding_window=true 且 max_fresh_images > 0）：
    ///    - 逆序保鲜最近的 N 个多模态部件（从最新轮次往前计数），保留其完整数据；
    ///    - 对超出保鲜窗口的早期历史条目：
    ///      * 顶层 inlineData/fileData：剥离并替换为结构化文本占位符 `[Historical <Media> #k: ...]`；
    ///      * 嵌套于 `functionResponse.parts` 内的条目：安全移除该 `FunctionResponsePart`（若 `parts` 清空则移除键），
    ///        并将省略说明写入 `functionResponse.response._omitted_multimodal_parts`（绝不在 `FunctionResponsePart` 内塞入 `{"text": ...}` 触发上游 400）；
    /// 3. 内存防爆与累积容量兜底（strategy = "memory", max_total_image_mb）：
    ///    - 逆序统计累计解码字节大小，始终力保当前最新一条多模态输入完好无损。
    pub fn apply_multimodal_sliding_window_and_limits(
        contents: &mut [Value],
        config: &crate::proxy::config::MultimodalConfig,
    ) -> usize {
        // 总开关未开启：100% 原始透传，绝对保真
        if !config.enable_sliding_window {
            return 0;
        }

        #[derive(Clone)]
        enum MultimodalLocation {
            TopLevel {
                content_idx: usize,
                part_idx: usize,
            },
            FunctionResponsePart {
                content_idx: usize,
                part_idx: usize,
                fr_key: &'static str,
                fr_part_idx: usize,
            },
        }

        struct MultimodalEntry {
            location: MultimodalLocation,
            is_remote: bool,
            mime: String,
            approx_bytes: usize,
        }

        let mut media_locations: Vec<MultimodalEntry> = Vec::new();

        let classify_part = |part: &Value| -> Option<(bool, String, usize)> {
            let inline_obj = part.get("inlineData").or_else(|| part.get("inline_data"));
            if let Some(obj) = inline_obj {
                let mime = obj
                    .get("mimeType")
                    .or_else(|| obj.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or("image/png");
                if Self::is_managed_multimodal_mime(mime) {
                    let b64_len = obj
                        .get("data")
                        .and_then(Value::as_str)
                        .map_or(0, |s| s.len());
                    let approx_bytes = b64_len.saturating_mul(3) / 4;
                    return Some((false, mime.to_string(), approx_bytes));
                }
                return None;
            }

            let file_obj = part.get("fileData").or_else(|| part.get("file_data"));
            if let Some(obj) = file_obj {
                let uri = obj
                    .get("fileUri")
                    .or_else(|| obj.get("file_uri"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mime = obj
                    .get("mimeType")
                    .or_else(|| obj.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or("image/jpeg");
                if (uri.starts_with("http://") || uri.starts_with("https://"))
                    && Self::is_managed_multimodal_mime(mime)
                {
                    return Some((true, mime.to_string(), uri.len()));
                }
            }

            None
        };

        for (c_idx, content) in contents.iter().enumerate() {
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for (p_idx, part) in parts.iter().enumerate() {
                    if let Some((is_remote, mime, approx_bytes)) = classify_part(part) {
                        media_locations.push(MultimodalEntry {
                            location: MultimodalLocation::TopLevel {
                                content_idx: c_idx,
                                part_idx: p_idx,
                            },
                            is_remote,
                            mime,
                            approx_bytes,
                        });
                        continue;
                    }

                    for fr_key in ["functionResponse", "function_response"] {
                        if let Some(fr_parts) = part
                            .get(fr_key)
                            .and_then(|fr| fr.get("parts"))
                            .and_then(Value::as_array)
                        {
                            for (fr_p_idx, fr_part) in fr_parts.iter().enumerate() {
                                if let Some((is_remote, mime, approx_bytes)) =
                                    classify_part(fr_part)
                                {
                                    media_locations.push(MultimodalEntry {
                                        location: MultimodalLocation::FunctionResponsePart {
                                            content_idx: c_idx,
                                            part_idx: p_idx,
                                            fr_key,
                                            fr_part_idx: fr_p_idx,
                                        },
                                        is_remote,
                                        mime,
                                        approx_bytes,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        let total_items = media_locations.len();
        if total_items == 0 {
            return 0;
        }

        let prune_limit = if config.strategy.eq_ignore_ascii_case("memory") {
            let budget_bytes = config.max_total_image_mb.max(1).saturating_mul(1024 * 1024);
            let mut accumulated_bytes = 0usize;
            let mut keep_from_idx = 0usize;

            for (i, entry) in media_locations.iter().enumerate().rev() {
                if !entry.is_remote {
                    // 最新一条多媒体始终保留；其余条目在预算内保留
                    if accumulated_bytes.saturating_add(entry.approx_bytes) <= budget_bytes
                        || i == total_items - 1
                    {
                        accumulated_bytes = accumulated_bytes.saturating_add(entry.approx_bytes);
                    } else {
                        keep_from_idx = i + 1;
                        break;
                    }
                }
            }
            keep_from_idx
        } else if config.max_fresh_images > 0 && total_items > config.max_fresh_images {
            total_items.saturating_sub(config.max_fresh_images)
        } else {
            0
        };

        if prune_limit == 0 {
            return 0;
        }

        let mut pruned_count = 0usize;
        let mut fr_removals: std::collections::BTreeMap<
            (usize, usize, &'static str),
            Vec<(usize, String)>,
        > = std::collections::BTreeMap::new();

        for (i, entry) in media_locations.iter().take(prune_limit).enumerate() {
            if entry.is_remote && !config.strip_remote_urls {
                continue;
            }
            let notice = Self::format_pruned_multimodal_notice(
                i + 1,
                entry.is_remote,
                &entry.mime,
                &config.strategy,
                config.max_total_image_mb,
            );
            match &entry.location {
                MultimodalLocation::TopLevel {
                    content_idx,
                    part_idx,
                } => {
                    if let Some(parts) = contents[*content_idx]
                        .get_mut("parts")
                        .and_then(Value::as_array_mut)
                    {
                        parts[*part_idx] = json!({ "text": notice });
                        pruned_count += 1;
                    }
                }
                MultimodalLocation::FunctionResponsePart {
                    content_idx,
                    part_idx,
                    fr_key,
                    fr_part_idx,
                } => {
                    fr_removals
                        .entry((*content_idx, *part_idx, *fr_key))
                        .or_default()
                        .push((*fr_part_idx, notice));
                }
            }
        }

        // 先按倒序安全移除 functionResponse.parts 中的历史内联文件，避免索引漂移，
        // 并将省略提示写入 functionResponse.response._omitted_multimodal_parts
        for ((content_idx, part_idx, fr_key), mut items) in fr_removals {
            let notices: Vec<String> = items.iter().map(|(_, n)| n.clone()).collect();
            items.sort_by(|a, b| b.0.cmp(&a.0));

            let Some(parts) = contents[content_idx]
                .get_mut("parts")
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            let Some(fr_obj) = parts[part_idx]
                .get_mut(fr_key)
                .and_then(Value::as_object_mut)
            else {
                continue;
            };

            let mut removed_for_fr = 0usize;
            if let Some(fr_parts) = fr_obj.get_mut("parts").and_then(Value::as_array_mut) {
                for (fr_part_idx, _) in items {
                    if fr_part_idx < fr_parts.len() {
                        fr_parts.remove(fr_part_idx);
                        removed_for_fr += 1;
                    }
                }
                if fr_parts.is_empty() {
                    fr_obj.remove("parts");
                }
            }

            if removed_for_fr > 0 {
                pruned_count += removed_for_fr;
                let existing_resp = fr_obj.remove("response");
                let mut resp_map = match existing_resp {
                    Some(Value::Object(map)) => map,
                    Some(other) => {
                        let mut map = serde_json::Map::new();
                        map.insert("output".to_string(), other);
                        map
                    }
                    None => serde_json::Map::new(),
                };
                let existing_notes = resp_map
                    .entry("_omitted_multimodal_parts".to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Some(arr) = existing_notes.as_array_mut() {
                    for notice in notices {
                        arr.push(Value::String(notice));
                    }
                } else {
                    *existing_notes =
                        Value::Array(notices.into_iter().map(Value::String).collect());
                }
                fr_obj.insert("response".to_string(), Value::Object(resp_map));
            }
        }

        if pruned_count > 0 {
            tracing::info!(
                "[Multimodal-Pipeline] Pruned {} historical multimodal part(s) via strategy '{}' (total: {}, fresh_limit: {}, max_mb: {})",
                pruned_count,
                config.strategy,
                total_items,
                config.max_fresh_images,
                config.max_total_image_mb,
            );
        }

        pruned_count
    }

    /// 工具调用 ID 统一规范化治理（Pipeline First）：
    /// 规范化 contents 中所有的 `functionCall` 与 `functionResponse` 的 `id`，
    /// 统一对齐为带下划线的标准形态 (`call_...`)，杜绝客户端格式漂移导致的签名与思考回填脱落。
    ///
    /// 返回被规范化的 ID 数量。
    pub fn normalize_tool_call_ids(contents: &mut [Value]) -> usize {
        let mut normalized_count = 0usize;
        for content in contents.iter_mut() {
            if let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut()) {
                for part in parts.iter_mut() {
                    if let Some(fc) = part.get_mut("functionCall") {
                        if let Some(id_val) = fc.get("id").and_then(|v| v.as_str()) {
                            let norm = crate::proxy::common::utils::normalize_tool_id(id_val);
                            if norm.as_ref() != id_val {
                                fc["id"] = serde_json::json!(norm.as_ref());
                                normalized_count += 1;
                            }
                        }
                    }
                    if let Some(fr) = part.get_mut("functionResponse") {
                        if let Some(id_val) = fr.get("id").and_then(|v| v.as_str()) {
                            let norm = crate::proxy::common::utils::normalize_tool_id(id_val);
                            if norm.as_ref() != id_val {
                                fr["id"] = serde_json::json!(norm.as_ref());
                                normalized_count += 1;
                            }
                        }
                    }
                }
            }
        }
        if normalized_count > 0 {
            tracing::debug!(
                "[InboundPipeline] Normalized {} tool call/response ID(s) to canonical 'call_...' format",
                normalized_count
            );
        }
        normalized_count
    }

    /// 工具名称双向自愈与非法回执降级防护（Pipeline First 统一治理，Fixes #3679）：
    /// 彻底解决由于客户端格式差异、上下文窗口裁剪或 Adapter 转换中未能识别出的 "unknown" 工具名，
    /// 杜绝未经声明的 "unknown" 工具回执发送给上游导致 400 Bad Request 异常中断会话。
    ///
    /// 1. 扫描所有 `functionCall` 与 `functionResponse`，在 ID 规范化后建立健全的 `id -> name` 拓扑映射；
    /// 2. 遍历修正所有 `name == "unknown"` 或空的 `functionResponse`：
    ///    - 优先根据已规范化的 `id` 反查对应的合法工具名进行修复；
    ///    - 其次若前置紧邻轮次有唯一对应的 `functionCall`，继承其工具名；
    /// 3. 反向自愈：若 `functionCall` 的 `name == "unknown"`，亦可通过其 `id` 从回执中自愈；
    /// 4. 兜底降级防护：
    ///    若经过自愈后仍有 `functionResponse` 的名称为 "unknown" 或为空（例如上下文彻底被截断的孤儿回执），
    ///    将其平滑降级为普通的文本内容部件（保持输出结果可供模型阅读），
    ///    彻底消除上游因未声明工具名称直接抛出 400 崩溃的隐患。
    pub fn repair_and_sanitize_tool_names(contents: &mut [Value]) -> usize {
        let mut repaired_count = 0usize;
        let mut id_to_name: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        // Pass 1: 扫描全会话中已知的合法工具调用与回执名称
        for content in contents.iter() {
            if let Some(parts) = content.get("parts").and_then(|p| p.as_array()) {
                for part in parts {
                    if let Some(fc) = part.get("functionCall") {
                        if let Some(name) = fc.get("name").and_then(|v| v.as_str()) {
                            if !name.is_empty() && name != "unknown" {
                                if let Some(id) = fc.get("id").and_then(|v| v.as_str()) {
                                    id_to_name.insert(id.to_string(), name.to_string());
                                }
                            }
                        }
                    }
                    if let Some(fr) = part.get("functionResponse") {
                        if let Some(name) = fr.get("name").and_then(|v| v.as_str()) {
                            if !name.is_empty() && name != "unknown" {
                                if let Some(id) = fr.get("id").and_then(|v| v.as_str()) {
                                    id_to_name
                                        .entry(id.to_string())
                                        .or_insert_with(|| name.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }

        // Pass 2: 双向自愈与拓扑推断
        let mut last_valid_fc_name: Option<String> = None;
        for content in contents.iter_mut() {
            if let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut()) {
                for part in parts.iter_mut() {
                    // 自愈 functionCall
                    if let Some(fc) = part.get_mut("functionCall").and_then(|v| v.as_object_mut()) {
                        let name_is_invalid = fc
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map_or(true, |n| n.is_empty() || n == "unknown");
                        if name_is_invalid {
                            if let Some(id) = fc.get("id").and_then(|v| v.as_str()) {
                                if let Some(repaired_name) = id_to_name.get(id) {
                                    fc.insert("name".to_string(), serde_json::json!(repaired_name));
                                    repaired_count += 1;
                                }
                            }
                        }
                        if let Some(valid_name) = fc.get("name").and_then(|v| v.as_str()) {
                            if !valid_name.is_empty() && valid_name != "unknown" {
                                last_valid_fc_name = Some(valid_name.to_string());
                            }
                        }
                    }

                    // 自愈 functionResponse
                    if let Some(fr) = part
                        .get_mut("functionResponse")
                        .and_then(|v| v.as_object_mut())
                    {
                        let name_is_invalid = fr
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map_or(true, |n| n.is_empty() || n == "unknown");
                        if name_is_invalid {
                            let mut repaired = false;
                            if let Some(id) = fr.get("id").and_then(|v| v.as_str()) {
                                if let Some(repaired_name) = id_to_name.get(id) {
                                    fr.insert("name".to_string(), serde_json::json!(repaired_name));
                                    repaired_count += 1;
                                    repaired = true;
                                }
                            }
                            if !repaired {
                                if let Some(ref fallback_name) = last_valid_fc_name {
                                    fr.insert("name".to_string(), serde_json::json!(fallback_name));
                                    repaired_count += 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        // Pass 3: 孤儿且无法自愈的非法 functionResponse 降级防护
        for content in contents.iter_mut() {
            if let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut()) {
                for part in parts.iter_mut() {
                    let should_degrade = if let Some(fr) = part.get("functionResponse") {
                        fr.get("name")
                            .and_then(|v| v.as_str())
                            .map_or(true, |n| n.is_empty() || n == "unknown")
                    } else {
                        false
                    };

                    if should_degrade {
                        if let Some(fr) = part.get("functionResponse") {
                            let output_text = if let Some(resp) = fr.get("response") {
                                if let Some(out) = resp.get("output").and_then(|o| o.as_str()) {
                                    out.to_string()
                                } else if let Some(out_str) = resp.as_str() {
                                    out_str.to_string()
                                } else {
                                    serde_json::to_string(resp).unwrap_or_default()
                                }
                            } else {
                                String::new()
                            };

                            let degraded_text = if output_text.trim().is_empty() {
                                "[Tool execution finished with empty output]".to_string()
                            } else {
                                format!("[Tool Output]:\n{}", output_text)
                            };

                            tracing::warn!(
                                "[InboundPipeline] Degraded orphan 'unknown' functionResponse to plain text to prevent upstream 400 error"
                            );
                            *part = serde_json::json!({
                                "text": degraded_text
                            });
                            repaired_count += 1;
                        }
                    }
                }
            }
        }

        if repaired_count > 0 {
            tracing::info!(
                "[InboundPipeline] Repaired or sanitized {} tool call/response(s)",
                repaired_count
            );
        }
        repaired_count
    }

    /// 连续工具调用轮次合并（Pipeline First 统一治理）：
    /// 当客户端将并行工具调用拆为多个连续的 assistant/model 轮次时，
    /// 统一合并为一个单一的 model content 轮次。
    /// 遵循 Google v1internal 规则：一个 model 轮次内仅首个部件需带签名，后续部件可不带签名；
    /// 若拆为多个 model 轮次，后续轮次将因缺失独立签名被直接拒收 400。
    pub fn merge_consecutive_function_call_turns(contents: &mut Vec<Value>) -> usize {
        fn is_pure_tool_call_turn(content: &Value) -> bool {
            let role = content.get("role").and_then(|r| r.as_str());
            if !matches!(role, Some("model") | Some("assistant")) {
                return false;
            }
            let parts = match content.get("parts").and_then(|p| p.as_array()) {
                Some(p) if !p.is_empty() => p,
                _ => return false,
            };
            let has_fc = parts.iter().any(|p| p.get("functionCall").is_some());
            let has_plain_text = parts.iter().any(|p| {
                p.get("functionCall").is_none()
                    && p.get("functionResponse").is_none()
                    && !crate::proxy::thinking_store::is_thought_part(p)
                    && p.get("text").and_then(|t| t.as_str()).map_or(false, |s| {
                        !crate::proxy::thinking_store::is_placeholder_thought(s)
                            && !s.trim().is_empty()
                    })
            });
            has_fc && !has_plain_text
        }

        let mut merged: Vec<Value> = Vec::with_capacity(contents.len());
        let mut merged_count = 0;

        for content in contents.drain(..) {
            if is_pure_tool_call_turn(&content) {
                if let Some(prev) = merged.last_mut() {
                    if is_pure_tool_call_turn(prev) {
                        if let (Some(prev_parts), Some(curr_parts)) = (
                            prev.get_mut("parts").and_then(|p| p.as_array_mut()),
                            content.get("parts").and_then(|p| p.as_array()),
                        ) {
                            for part in curr_parts {
                                if !crate::proxy::thinking_store::is_thought_part(part) {
                                    prev_parts.push(part.clone());
                                }
                            }
                            merged_count += 1;
                            continue;
                        }
                    }
                }
            }
            merged.push(content);
        }
        *contents = merged;
        merged_count
    }

    /// 工具调用与回执相邻性对齐（Pipeline First 统一治理）。
    ///
    /// 部分客户端会把同一次响应里的过程说明文本落在 functionCall 之后、functionResponse 之前
    /// （例如 Codex 按 `response.output_item.done` 的到达顺序记录历史，而 message 项在流末尾才闭合），
    /// 重放时形成 `model[functionCall] → model[text] → user[functionResponse]`。
    /// Gemini 目标对此宽容；Claude 目标要求 tool_result 紧跟携带 tool_use 的 assistant 轮，
    /// 夹层正文会让上游判定会话以 assistant 收尾并 400
    /// （"This model does not support assistant message prefill"）。
    ///
    /// 处理方式：把这些夹层纯文本 model 轮的 parts 折回调用轮、插在首个 functionCall 之前，
    /// 还原模型原始输出顺序 `[thought?, text, functionCall]`。
    /// 检测宽、动作窄：仅当调用轮之后连续若干纯文本 model 轮、且其后紧跟回执轮时才折叠；
    /// 含思考、媒体、调用或回执的轮次一律原样保留。
    ///
    /// 返回被折叠的 content 数。
    pub fn fold_commentary_between_call_and_response(contents: &mut Vec<Value>) -> usize {
        fn is_model(content: &Value) -> bool {
            matches!(
                content.get("role").and_then(|r| r.as_str()),
                Some("model") | Some("assistant")
            )
        }
        fn parts_any(content: &Value, key: &str) -> bool {
            content
                .get("parts")
                .and_then(|p| p.as_array())
                .is_some_and(|parts| parts.iter().any(|p| p.get(key).is_some()))
        }
        fn is_plain_commentary_turn(content: &Value) -> bool {
            if !is_model(content) {
                return false;
            }
            let Some(parts) = content.get("parts").and_then(|p| p.as_array()) else {
                return false;
            };
            !parts.is_empty()
                && parts.iter().all(|p| {
                    p.get("text").is_some_and(Value::is_string)
                        && !crate::proxy::thinking_store::is_thought_part(p)
                        && [
                            "functionCall",
                            "functionResponse",
                            "inlineData",
                            "inline_data",
                            "fileData",
                        ]
                        .iter()
                        .all(|key| p.get(*key).is_none())
                })
        }

        let mut folded = 0usize;
        let mut i = 0usize;
        while i < contents.len() {
            if !(is_model(&contents[i]) && parts_any(&contents[i], "functionCall")) {
                i += 1;
                continue;
            }

            let mut j = i + 1;
            while j < contents.len() && is_plain_commentary_turn(&contents[j]) {
                j += 1;
            }
            let wedged = j - i - 1;
            if wedged == 0 || j >= contents.len() || !parts_any(&contents[j], "functionResponse") {
                i = j.max(i + 1);
                continue;
            }

            let moved: Vec<Value> = contents
                .drain(i + 1..j)
                .flat_map(
                    |mut content| match content.get_mut("parts").map(Value::take) {
                        Some(Value::Array(parts)) => parts,
                        _ => Vec::new(),
                    },
                )
                .collect();
            if let Some(parts) = contents[i].get_mut("parts").and_then(|p| p.as_array_mut()) {
                let insert_at = parts
                    .iter()
                    .position(|p| p.get("functionCall").is_some())
                    .unwrap_or(parts.len());
                parts.splice(insert_at..insert_at, moved);
            }
            folded += wedged;
            i += 1;
        }

        if folded > 0 {
            tracing::debug!(
                "[InboundPipeline] Folded {} commentary turn(s) wedged between functionCall and functionResponse",
                folded
            );
        }
        folded
    }

    /// 把工具回执（`functionResponse`）轮的 role 归一化为官方 Antigravity 形态，并将连续回执合并打包。
    ///
    /// **官方形态**（实测与 flows(6) 26,695 次工具抓包逐字核对）：
    /// - **Gemini 目标**：`functionResponse` 恒位于 `role: "model"` 的 content 中，紧跟同 role 的 `functionCall` content 之后。
    /// - **Claude 目标**：`functionResponse` 恒位于 `role: "user"` 的 content 中，对齐 Anthropic 协议规范。
    /// - **跨模型多轮切换**：原生客户端会根据当前目标模型，将整个历史对话中的 `functionResponse` 统一转换为该目标模型要求的形态。
    /// 当上一轮为并行工具调用时，所有的工具回执无条件封装在**同一个单一的 target_role content 块中**。
    ///
    /// **核心签名校验机理**：
    /// Google v1internal 强制要求：一个 model 轮次内仅首个部件需带签名，后续部件可不带签名；
    /// 但若分拆为多个独立 content 块，上游会判定每一个独立的 model 轮次都必须携带签名！
    /// 回执部件本身绝不携带签名，故多个分散的回执 content 块必然触发 400 校验终止。
    /// 将连续回执无条件聚合在同一个 content 块内，不仅与官方报文 100% 结构同构，而且彻底消除了签名报错根源！
    ///
    /// 返回被改写与合并的 content 数。
    pub fn normalize_function_response_roles(
        contents: &mut Vec<Value>,
        target_model: &str,
    ) -> usize {
        let is_claude = crate::models::OfficialModelCatalog::get(target_model).map_or_else(
            || target_model.to_lowercase().contains("claude"),
            |m| m.is_claude(),
        );
        let target_role = if is_claude { "user" } else { "model" };

        /// part 是否携带工具回执本体。
        fn has_fr(p: &Value) -> bool {
            p.get("functionResponse").is_some()
        }
        /// part 是否仅为随行媒体（无文本、无回执、无调用）。
        fn is_media(p: &Value) -> bool {
            (p.get("inlineData").is_some() || p.get("inline_data").is_some())
                && p.get("text").is_none()
                && !has_fr(p)
                && p.get("functionCall").is_none()
        }
        /// part 是否为系统注入的提醒文本（如 Claude Code 的 <system-reminder>）
        fn is_system_reminder(p: &Value) -> bool {
            p.get("text").and_then(|t| t.as_str()).is_some_and(|s| {
                s.contains("<system-reminder>")
                    || s.contains("<system-instruction>")
                    || s.contains("<environment_details>")
            })
        }

        let mut rewritten = 0usize;
        let mut out: Vec<Value> = Vec::with_capacity(contents.len());

        for content in contents.drain(..) {
            let role = content
                .get("role")
                .and_then(|r| r.as_str())
                .unwrap_or("user")
                .to_string();

            let parts = match content.get("parts").and_then(|p| p.as_array()) {
                Some(p) if !p.is_empty() => p.clone(),
                _ => {
                    out.push(content);
                    continue;
                }
            };

            // 不含回执本体的轮次原样放行
            if !parts.iter().any(has_fr) {
                out.push(content);
                continue;
            }

            // [FIX #3634 Gemini 工具链闭环保全]
            // 当目标协议为 Gemini (target_role == "model") 时：
            // 若回执轮伴随有系统注入的提醒文本（如 Claude Code CLI 附带的 <system-reminder>），
            // 绝不可将该提醒拆分为悬挂在末尾的独立 role: "user" 轮次！
            // 悬挂的末尾 user 轮次会直接打断 Gemini 的工具调用状态机，导致模型误判为用户新一轮对话而吐出极短字符后草率终止。
            // 统一将伴随的系统提醒文本无缝折叠入最后一个 functionResponse 的 response.output 中，
            // 既完整保留上下文感知与 KV Cache 稳定性，又维持纯净的 role: "model" 回执收尾，确保工具链持续驱动。
            let mut parts = parts;
            if target_role == "model" && parts.iter().any(is_system_reminder) {
                let mut reminders = Vec::new();
                parts.retain(|p| {
                    if is_system_reminder(p) {
                        if let Some(t) = p.get("text").and_then(|t| t.as_str()) {
                            reminders.push(t.to_string());
                        }
                        false
                    } else {
                        true
                    }
                });

                if !reminders.is_empty() {
                    let combined = reminders.join("\n\n");
                    if let Some(fr) = parts.iter_mut().rev().find(|p| has_fr(p)) {
                        if let Some(fr_obj) = fr
                            .get_mut("functionResponse")
                            .and_then(|f| f.as_object_mut())
                        {
                            let resp = fr_obj.entry("response").or_insert_with(|| json!({}));
                            if let Some(resp_obj) = resp.as_object_mut() {
                                if let Some(out_val) = resp_obj.get_mut("output") {
                                    if let Some(out_str) = out_val.as_str() {
                                        *out_val = json!(format!("{}\n\n{}", out_str, combined));
                                    } else {
                                        resp_obj
                                            .insert("system_reminder".to_string(), json!(combined));
                                    }
                                } else {
                                    resp_obj.insert("output".to_string(), json!(combined));
                                }
                            }
                        }
                    }
                    rewritten += 1;
                }
            }

            let all_response = parts.iter().all(|p| has_fr(p) || is_media(p));

            // 已经是目标角色且为纯回执轮，无需改写，直接流入聚合阶段
            if role == target_role && all_response {
                let mut c = content;
                c["parts"] = json!(parts);
                out.push(c);
                continue;
            }

            // 纯回执轮：改写 role 为 target_role
            if all_response {
                if target_role == "model" && out.is_empty() {
                    let mut c = content;
                    c["parts"] = json!(parts);
                    out.push(c);
                    continue;
                }
                let mut c = content;
                c["role"] = json!(target_role);
                c["parts"] = json!(parts);
                out.push(c);
                rewritten += 1;
                continue;
            }

            // 混合轮：按「回执族 / 非回执族」切段，保持 parts 相对顺序
            let mut segments: Vec<(bool, Vec<Value>)> = Vec::new();
            for part in parts {
                let flag = if has_fr(&part) {
                    true
                } else if is_media(&part) {
                    // 随行媒体跟随前驱族群；无前驱则视为普通内容
                    segments.last().map(|(f, _)| *f).unwrap_or(false)
                } else {
                    false
                };
                match segments.last_mut() {
                    Some((f, seg)) if *f == flag => seg.push(part),
                    _ => segments.push((flag, vec![part])),
                }
            }

            if segments.len() <= 1 {
                let mut c = content;
                if role != target_role {
                    c["role"] = json!(target_role);
                    rewritten += 1;
                }
                out.push(c);
                continue;
            }

            // 首段若为回执族且前面没有已产出的 content，且目标为 model 时会破坏「以 user 开头」
            let mut first = true;
            for (flag, seg) in segments {
                let seg_role = if flag {
                    if target_role == "model" && first && out.is_empty() {
                        role.as_str()
                    } else {
                        target_role
                    }
                } else {
                    role.as_str()
                };
                out.push(json!({ "role": seg_role, "parts": seg }));
                first = false;
            }
            rewritten += 1;
        }

        // 连续纯回执轮统一聚合（对齐官方形态 + 消除多 content 独立校验签名报错）：
        // 在官方 Antigravity 报文以及 Google v1internal 规范中，并行调用的所有工具回执必须封装在同一个单一 content 块中（Gemini 为 role:"model"，Claude 为 role:"user"）。
        // 将连续的纯工具回执轮（含随行媒体）全部合并进首个回执轮的 parts 中。
        let mut merged: Vec<Value> = Vec::with_capacity(out.len());
        for content in out {
            let role = content
                .get("role")
                .and_then(|r| r.as_str())
                .unwrap_or("user");
            let is_pure_response = role == target_role
                && content
                    .get("parts")
                    .and_then(|p| p.as_array())
                    .map_or(false, |parts| {
                        parts.iter().any(has_fr) && parts.iter().all(|p| has_fr(p) || is_media(p))
                    });

            if is_pure_response {
                if let Some(prev) = merged.last_mut() {
                    let prev_role = prev.get("role").and_then(|r| r.as_str()).unwrap_or("user");
                    let prev_is_pure_response = prev_role == target_role
                        && prev
                            .get("parts")
                            .and_then(|p| p.as_array())
                            .map_or(false, |parts| {
                                parts.iter().any(has_fr)
                                    && parts.iter().all(|p| has_fr(p) || is_media(p))
                            });

                    if prev_is_pure_response {
                        if let (Some(prev_parts), Some(curr_parts)) = (
                            prev.get_mut("parts").and_then(|p| p.as_array_mut()),
                            content.get("parts").and_then(|p| p.as_array()),
                        ) {
                            prev_parts.extend(curr_parts.clone());
                            rewritten += 1;
                            continue;
                        }
                    }
                }
            }
            merged.push(content);
        }

        // [Pipeline First] 回执轮部件稳定双阶段分区（Stable Partition）：
        // 彻底根除并发多模态（带图）工具回执中媒体插队破坏 functionResponse 连续性的问题 (Fixes #3560, #3094)。
        // 严格遵循上游工具回执状态机规范：同一轮次中，所有的 functionResponse 必须紧凑连续置顶在前，
        // 所有的随行多模态数据（inlineData 等）与辅助说明统一稳定延后追加在末尾。
        for content in merged.iter_mut() {
            let has_any_fr = content
                .get("parts")
                .and_then(|p| p.as_array())
                .map_or(false, |parts| parts.iter().any(has_fr));
            if has_any_fr {
                if let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut()) {
                    let mut fr_parts = Vec::new();
                    let mut other_parts = Vec::new();
                    for part in parts.drain(..) {
                        if has_fr(&part) {
                            fr_parts.push(part);
                        } else {
                            other_parts.push(part);
                        }
                    }
                    parts.extend(fr_parts);
                    parts.extend(other_parts);
                }
            }
        }

        // [zwx-patch] 回执轮随行媒体拆出为紧随其后的 user 轮：
        // 上游不接受以携带 inlineData 的 model 轮结尾（400 "Requests ending with a model turn are not supported."），
        // 典型触发为 Codex 的 view_image 工具回执。无论是否处于末尾都拆分，保证多轮历史形态一致。
        // 仅在 Gemini 协议（target_role == "model"）下生效。
        if target_role == "model" {
            let mut split: Vec<Value> = Vec::with_capacity(merged.len());
            let mut just_split_user_media = false;
            for mut content in merged {
                let is_model_response = content.get("role").and_then(|r| r.as_str())
                    == Some("model")
                    && content
                        .get("parts")
                        .and_then(|p| p.as_array())
                        .map_or(false, |parts| {
                            parts.iter().any(has_fr) && parts.iter().any(is_media)
                        });
                if !is_model_response {
                    // [Gemini 角色轮替契约守卫]
                    // 若前一轮为刚刚拆分出的 user(media) 轮，且当前紧随其后的亦为 user 轮（用户后续追问），
                    // 必须原子合入同一轮 user 的 parts 中，消除相邻连续 user 轮次，
                    // 彻底杜绝 Google 400 "Please ensure that multiturn requests alternate between user and model roles"
                    if just_split_user_media
                        && content.get("role").and_then(|r| r.as_str()) == Some("user")
                    {
                        if let Some(prev) = split.last_mut() {
                            if prev.get("role").and_then(|r| r.as_str()) == Some("user") {
                                if let (Some(prev_parts), Some(curr_parts)) = (
                                    prev.get_mut("parts").and_then(|p| p.as_array_mut()),
                                    content.get("parts").and_then(|p| p.as_array()),
                                ) {
                                    prev_parts.extend(curr_parts.clone());
                                    just_split_user_media = false;
                                    continue;
                                }
                            }
                        }
                    }
                    just_split_user_media = false;
                    split.push(content);
                    continue;
                }
                let parts = content
                    .get_mut("parts")
                    .and_then(|p| p.as_array_mut())
                    .map(std::mem::take)
                    .unwrap_or_default();
                let (media, rest): (Vec<Value>, Vec<Value>) = parts.into_iter().partition(is_media);
                content["parts"] = json!(rest);
                split.push(content);
                split.push(json!({ "role": "user", "parts": media }));
                just_split_user_media = true;
                rewritten += 1;
            }
            *contents = split;
        } else {
            *contents = merged;
        }

        rewritten
    }

    /// 统一进站思考配置与参数治理（流水线节点）：
    /// 保证四大协议（OpenAI, Claude, Gemini, Codex）的协议无关性。
    /// 1. 自动识别目标模型（包括 Tiered 自适应模型与具名模型）
    /// 2. 传输通道（level / budget）严格由官方模型结构体决定，不再接受客户端数字 budget 直控
    /// 3. 思考等级按「模型后缀 > 客户端 effort > 官方等级 > 配置 effort > MEDIUM」解析
    /// 4. 组装并规范化 generationConfig 中的 thinkingConfig 与 maxOutputTokens
    pub fn configure_inbound_thinking(
        target_model: &str,
        generation_config: &mut Value,
        client_switch: ClientThinkingSwitch,
        client_effort: Option<&str>,
        client_budget: Option<u64>,
        token: Option<&crate::proxy::token_manager::ProxyToken>,
    ) -> Option<i64> {
        let is_under_v3 = crate::proxy::model_specs::is_gemini_under_v3(target_model);
        if is_under_v3 {
            // Gemini < 3 非思考模型严禁注入 thinkingConfig
            if let Some(obj) = generation_config.as_object_mut() {
                obj.remove("thinkingConfig");
                obj.remove("thinking_config");
            }
            return None;
        }

        // 统一从官方模型结构体中读取权威默认值
        let official_info = crate::models::OfficialModelCatalog::get(target_model);
        let tb_config = crate::proxy::config::get_thinking_budget_config();
        let intent = resolve_thinking_intent_with_config(client_switch, client_effort, &tb_config);
        let effective_effort = intent.target_effort.as_deref();

        if intent.switch.is_disabled() {
            if let Some(ref info) = official_info {
                if info.supports_thinking == Some(false) {
                    if let Some(obj) = generation_config.as_object_mut() {
                        obj.remove("thinkingConfig");
                        obj.remove("thinking_config");
                    }
                    return None;
                }
                // 纯 thinkingLevel 模型（如 Gemini 4 / 3.8 Flash / 3.5 Flash Lite）关闭思考时不混入 thinkingBudget: 0
                if info.thinking_level.is_some() && info.thinking_budget.is_none() {
                    let lower_target = target_model.to_lowercase();
                    let disabled_level =
                        if lower_target.contains("flash") || lower_target.contains("lite") {
                            "MINIMAL"
                        } else {
                            "LOW"
                        };
                    generation_config["thinkingConfig"] = json!({
                        "includeThoughts": false,
                        "thinkingLevel": disabled_level
                    });
                    return Some(0);
                }
            }
            generation_config["thinkingConfig"] = json!({
                "includeThoughts": false,
                "thinkingBudget": 0
            });
            return Some(0);
        }

        // 如果官方模型结构体明确不支持思考（如纯图片生成模型），则不注入 thinkingConfig
        if let Some(ref info) = official_info {
            if info.supports_thinking == Some(false) {
                if let Some(obj) = generation_config.as_object_mut() {
                    obj.remove("thinkingConfig");
                    obj.remove("thinking_config");
                }
                return None;
            }
        }

        // ════════════════════════════════════════════════════════════════════
        // 传输通道判定（完全以官方模型结构体为准）
        // 1. 官方声明了 thinkingLevel  → 等级通道（即使同时声明了 budget，也以等级为准）；
        // 2. 否则声明了 thinkingBudget → 预算通道；
        // 3. 两者皆无                 → 不写 thinkingConfig（图像/内部模型等）。
        // 不再依据模型名或版本号猜测通道，避免官方换字段后整条链路静默失效。
        // ════════════════════════════════════════════════════════════════════
        let official_level = official_info
            .as_ref()
            .and_then(|info| info.thinking_level.as_deref());
        let official_budget = official_info.as_ref().and_then(|info| info.thinking_budget);
        let is_thinking_level_model = official_level.is_some();

        // 等级取值优先级：
        // ① 具名档位后缀（模型名即档位：-low → "LOW"；-xhigh 若官方声明扩展数值如 100 则发整数 100）
        // ② 无后缀 / 自适应模型 → 客户端 effort
        // ③ 官方结构体声明的等级数值（如 tiered=3 → "HIGH"、hydrogen-xhigh=100 → 100）
        // ④ 网关配置 effort → ⑤ "MEDIUM" 兜底
        let resolve_level_for_model = |raw_effort: Option<&str>| -> Value {
            let lower = target_model.to_lowercase();
            let official_level_value = official_level.and_then(parse_official_thinking_level_value);

            if lower.ends_with("-minimal") {
                return json!("MINIMAL");
            }
            if lower.ends_with("-low") || lower.ends_with("-extra-low") || lower.ends_with("-lite")
            {
                return json!("LOW");
            }
            if lower.ends_with("-xhigh") {
                return official_level_value.unwrap_or_else(|| json!(100));
            }
            if lower.ends_with("-high") || lower.ends_with("-max") || lower.ends_with("-extreme") {
                return json!("HIGH");
            }
            if lower.ends_with("-medium")
                || lower.ends_with("-default")
                || lower.ends_with("-normal")
            {
                return json!("MEDIUM");
            }

            // 自适应/裸模型：客户端显式档位优先
            // 若客户端请求 xhigh / 100：
            // - 若官方模型支持扩展数字档（如 100）→ 发 100
            // - 若官方模型仅在标准 1/2/3 三档内（如 3.8-flash-tiered）→ 钳制到 "HIGH"
            // - 否则按官方 wire 格式发送 100，不发非标准字符串
            if let Some(raw) = raw_effort {
                let norm = raw.trim().to_ascii_lowercase().replace('_', "-");
                if norm == "minimal" || norm == "min" {
                    return json!("MINIMAL");
                }
                let wants_extended =
                    norm == "xhigh" || norm == "x-high" || norm.parse::<i64>().is_ok_and(|n| n > 4);
                if wants_extended {
                    if let Some(val) = official_level_value.as_ref().filter(|v| v.is_number()) {
                        return val.clone();
                    }
                    if official_level
                        .and_then(|l| l.trim().parse::<i64>().ok())
                        .is_some_and(|n| (1..=3).contains(&n))
                    {
                        return json!("HIGH");
                    }
                    return json!(100);
                }
                if let Some(eff) = crate::proxy::model_specs::normalize_client_thinking_level(raw) {
                    return json!(eff);
                }
            }

            // 官方结构体声明的等级（1/2/3 → LOW/MEDIUM/HIGH，100 等扩展数值 → 原样整数）
            if let Some(val) = official_level_value {
                return val;
            }

            if let Some(eff) = tb_config
                .effort
                .as_deref()
                .and_then(crate::proxy::model_specs::normalize_client_thinking_level)
            {
                if eff == "XHIGH" {
                    if official_level
                        .and_then(|l| l.trim().parse::<i64>().ok())
                        .is_some_and(|n| (1..=3).contains(&n))
                    {
                        return json!("HIGH");
                    }
                    return json!(100);
                }
                return json!(eff);
            }
            json!("MEDIUM")
        };

        // ════════════════════════════════════════════════════════════════════
        // 网关权威控制（唯一模式）
        //
        // 客户端直控模式已下线：传输通道与档位一律由官方模型结构体 + 路由层决定，
        // 避免客户端 budget 污染与“双向控制”导致的双字段冲突。
        // ════════════════════════════════════════════════════════════════════
        if is_thinking_level_model {
            // 等级通道：官方声明了 thinkingLevel 的模型
            // （3.8 Flash / 4 Argon / Claude 5.5 / 2.5 Flash / 3-flash 等）。
            // 官方场上 thinkingLevel 与 thinkingBudget 只会生效其一，这里严格只发等级。
            let level = resolve_level_for_model(effective_effort);
            generation_config["thinkingConfig"] = json!({
                "includeThoughts": true,
                "thinkingLevel": level
            });
        } else if let Some(budget) = official_budget {
            // 预算通道：官方结构体明确声明 thinkingBudget 的模型
            // （今日仅 gemini-2.5-pro=1024、gpt-oss-120b=8192，以及部分未升级账号的 claude-4.6=1024）。
            let effective_budget = if tb_config.control_source
                == crate::proxy::config::ThinkingControlSource::Client
            {
                client_budget.map(|b| b as i64).unwrap_or(budget)
            } else {
                budget
            };
            generation_config["thinkingConfig"] = if effective_budget == 0 {
                json!({ "includeThoughts": false, "thinkingBudget": 0 })
            } else {
                json!({ "includeThoughts": true, "thinkingBudget": effective_budget })
            };
        } else if official_info.is_none() {
            // 官方目录未收录的模型（如历史 *-thinking-exp 实验模型）：
            // 保留旧的预算解析作为兼容兜底，避免静默丢掉现有的思考能力。
            match crate::proxy::model_specs::resolve_custom_budget(
                target_model,
                effective_effort,
                client_budget,
                &tb_config,
                token,
            ) {
                Some(0) => {
                    generation_config["thinkingConfig"] = json!({
                        "includeThoughts": false,
                        "thinkingBudget": 0
                    });
                }
                Some(budget) => {
                    generation_config["thinkingConfig"] = json!({
                        "includeThoughts": true,
                        "thinkingBudget": budget
                    });
                }
                None => {
                    // 目录未收录且无预算可解析：保持与历史一致的 includeThoughts，不脑补数字
                    generation_config["thinkingConfig"] = json!({
                        "includeThoughts": true
                    });
                }
            }
        } else {
            // 官方已收录、但既无等级也无预算（图像/内部模型等）：不注入思考配置，保持报文纯净
            if let Some(obj) = generation_config.as_object_mut() {
                obj.remove("thinkingConfig");
                obj.remove("thinking_config");
            }
        }

        // 终审上限保护与不变量协调状态机：
        // 1. 优先采信当前选中账号动态拉取的 model_limits，再回退官方模型结构体物理上限，最后兜底 65536
        let lower_target = target_model.trim().to_lowercase();
        let base_target = crate::proxy::common::model_mapping::strip_tier_suffix(&lower_target);
        let std_target =
            crate::proxy::common::model_mapping::normalize_to_standard_id(target_model);
        let token_limit = token.and_then(|t| {
            t.model_limits
                .get(target_model)
                .or_else(|| t.model_limits.get(&lower_target))
                .or_else(|| t.model_limits.get(&base_target))
                .or_else(|| {
                    std_target
                        .as_deref()
                        .and_then(|sid| t.model_limits.get(sid))
                })
                .copied()
                .filter(|&v| v > 0)
                .map(|v| v.max(8192) as i64)
        });
        let safe_limit = token_limit
            .or_else(|| {
                official_info
                    .as_ref()
                    .and_then(|info| info.max_output_tokens)
            })
            .unwrap_or(65536);

        // 客户端/用户当前传入的 maxOutputTokens（若缺省则默认按官方 safe_limit 填齐）
        let user_provided_max = generation_config
            .get("maxOutputTokens")
            .and_then(Value::as_i64);
        let mut current_max = user_provided_max.unwrap_or(safe_limit);

        // 如果用户传入的 max 越过了官方物理硬顶，先收敛到 safe_limit
        if current_max > safe_limit {
            current_max = safe_limit;
            generation_config["maxOutputTokens"] = json!(safe_limit);
        }

        // 2. 检查 Google 协议硬约束：maxOutputTokens > thinkingBudget
        let raw_budget = generation_config
            .get("thinkingConfig")
            .and_then(|tc| tc.get("thinkingBudget"))
            .and_then(Value::as_i64);

        if let Some(budget) = raw_budget {
            if budget > 0 {
                // 仅针对客户端/用户传了明确思考预算 (> 0) 的情况进行科学意图协商：
                let mut final_budget = budget;
                let mut final_max = current_max;

                // 【分支 1: 6 倍反差极速意图识别】
                // 如果用户提供了明确的总输出预算 m，且思考预算 t >= 6 * m（例如 m=1024, t=8192）：
                // 证明用户/客户端强烈希望短平快直接回答，不希望被高思考拖慢！
                // 此时压缩思考预算为 max(0, m - 1024)。若 m <= 1024 则预算为 0！
                if let Some(user_m) = user_provided_max {
                    if budget >= 6 * user_m {
                        let fast_budget = if user_m > 1024 { user_m - 1024 } else { 0 };
                        final_budget = fast_budget;
                        tracing::info!(
                            "[Pipeline-Inbound] 6x Intent detected (budget={} >= 6*max={}): compressed thinkingBudget to {} for fast response",
                            budget, user_m, fast_budget
                        );
                    }
                }

                // 如果未触发 6 倍极速压缩 (或者极速压缩后仍然有非零思考预算)：
                if final_budget > 0 {
                    // 【分支 2: 常规深度推理 - 官方容量能包住时优先自动扩充 m】
                    // 如果 final_budget + 1024 <= safe_limit：
                    if final_budget + 1024 <= safe_limit {
                        if final_max <= final_budget {
                            final_max = final_budget + 1024;
                            tracing::info!(
                                "[Pipeline-Inbound] Auto-expanded maxOutputTokens from {} to {} to preserve thinkingBudget ({}) within official safe_limit ({})",
                                current_max, final_max, final_budget, safe_limit
                            );
                        }
                    } else {
                        // 【分支 3: 官方物理天花板硬顶兜底】
                        // 思考预算实在太大，连官方物理天花板都撑爆了 (final_budget + 1024 > safe_limit)：
                        final_max = safe_limit;
                        final_budget = if safe_limit > 1024 {
                            safe_limit - 1024
                        } else if safe_limit > 1 {
                            safe_limit - 1
                        } else {
                            0
                        };
                        tracing::info!(
                            "[Pipeline-Inbound] Budget exceeded official ceiling: clamped maxOutputTokens to {} and thinkingBudget to {}",
                            final_max, final_budget
                        );
                    }
                }

                // 写回协商后的确定结果
                generation_config["maxOutputTokens"] = json!(final_max);
                if let Some(tc) = generation_config
                    .get_mut("thinkingConfig")
                    .and_then(Value::as_object_mut)
                {
                    tc.insert("thinkingBudget".to_string(), json!(final_budget));
                    if final_budget == 0 {
                        tc.insert("includeThoughts".to_string(), json!(false));
                    }
                }
            }
        } else if let Some(level_val) = generation_config
            .get("thinkingConfig")
            .and_then(|tc| tc.get("thinkingLevel"))
        {
            // [Issue #4019 BUG-04] thinkingLevel 模型内容安全余量保护：
            // 官方 thinkingLevel 模型无数字 thinkingBudget 字段，但思考过程同样在 maxOutputTokens 总额内扣除。
            // 当客户端传入较小的 maxOutputTokens（或开启了结构化 JSON 输出）时，
            // 若总额不足以容纳高思考与正文，将导致 upstream MAX_TOKENS 截断并破坏 JSON 语法结构。
            let include_thoughts = generation_config
                .get("thinkingConfig")
                .and_then(|tc| tc.get("includeThoughts"))
                .and_then(Value::as_bool)
                .unwrap_or(true);

            if include_thoughts {
                let level_owned = extract_thinking_level_str(level_val);
                let level_str = level_owned.as_deref().unwrap_or("MEDIUM");
                let thinking_reserve: i64 = match level_str {
                    "XHIGH" | "100" => 2048,
                    "HIGH" | "3" => 1024,
                    "LOW" | "1" => 128,
                    "MINIMAL" => 64,
                    _ => 512,
                };

                let is_structured = generation_config
                    .get("responseMimeType")
                    .and_then(Value::as_str)
                    == Some("application/json")
                    || generation_config.get("responseSchema").is_some();

                let min_content: i64 = if is_structured {
                    user_provided_max.unwrap_or(512).clamp(256, 512)
                } else if let Some(user_m) = user_provided_max {
                    user_m.min(512)
                } else {
                    512
                };

                let required = (thinking_reserve + min_content).min(safe_limit);
                if current_max < required {
                    tracing::info!(
                        "[Pipeline-Inbound] Auto-expanded maxOutputTokens from {} to {} for thinkingLevel ({}) (is_structured={}) within safe_limit ({})",
                        current_max, required, level_str, is_structured, safe_limit
                    );
                    current_max = required;
                    generation_config["maxOutputTokens"] = json!(current_max);
                }
            }
        }

        generation_config
            .get("thinkingConfig")
            .and_then(|t| t.get("thinkingBudget"))
            .and_then(Value::as_i64)
    }

    /// [FIX #3713] 503/过载自愈：尝试降级请求载荷中的思维链预算（协议无关流水线能力）
    ///
    /// 适用场景：
    /// 当 Gemini 上游返回 503 / 529 (The model is overloaded) 时，
    /// 通常是因为思考预算处于无上限自适应 (-1) 或超高算力档位 (> 4000)，被上游调度至高算力集群产生并发排队与熔断。
    ///
    /// 执行策略：
    /// 1. 若当前 thinkingBudget 为 -1 (无上限) 或 > 4000，降级为稳妥的 4000 (Medium 档位)；
    /// 2. 若当前 thinkingLevel 为 "HIGH"，降级为 "MEDIUM"；
    /// 3. 若仅开启 includeThoughts: true 而无具体预算，注入 4000 避免无上限超载；
    /// 4. 若模型名显式带有 -high 后缀，替换为 -medium。
    ///
    /// 返回值：
    /// - `true`: 成功执行降级操作（可以在当前账号原地重试以保留 Prefix Cache）；
    /// - `false`: 请求本身无需降级或已处于低档位/无思考，无需原地重试。
    ///
    /// [Unified Pipeline] 直接复用 `try_degrade_thinking_step(body, false)`，
    /// 确保不会为不存在 `-medium` 档位的官方模型（如 `gemini-3.1-pro-high`）凭空拼出 404 模型名，
    /// 并在合法改写模型名后同步更新同层级 `labels.model_enum`。
    pub fn try_degrade_thinking_budget(body: &mut Value) -> bool {
        Self::try_degrade_thinking_step(body, false)
    }

    /// [FIX #4055] 渐进式思考降级 + `labels.model_enum` 同步（供 503/529 过载与早退空流 / signature-only EOF 自愈调用）：
    ///
    /// - 当 `allow_low == false` 时，与 `try_degrade_thinking_budget` 对齐（`100/XHIGH -> HIGH -> MEDIUM`，`budget > 4000 -> 4000`）；
    /// - 当 `allow_low == true` 时，支持继续从 `MEDIUM -> LOW`、`budget > 1024 -> 1024`，并按 `-xhigh -> -high -> -medium -> -low` 步进模型后缀；
    /// - 仅在官方目录存在目标后缀模型（或原模型不在官方目录）时改写 `model` 字段，避免凭空拼出无效模型名，
    ///   并在改写后同步更新同层级的 `labels.model_enum`。
    pub fn try_degrade_thinking_step(body: &mut Value, allow_low: bool) -> bool {
        let mut degraded = false;

        let degrade_tc = |tc: &mut Value| -> bool {
            let mut changed = false;
            if let Some(obj) = tc.as_object_mut() {
                let has_level = obj.contains_key("thinkingLevel");
                let has_budget = obj.contains_key("thinkingBudget");

                if let Some(budget_val) = obj.get("thinkingBudget") {
                    if let Some(budget) = budget_val.as_i64() {
                        if budget == -1 || budget > 4000 {
                            obj.insert("thinkingBudget".to_string(), json!(4000));
                            changed = true;
                        } else if allow_low && budget > 1024 {
                            obj.insert("thinkingBudget".to_string(), json!(1024));
                            changed = true;
                        }
                    }
                } else if !has_level
                    && obj.get("includeThoughts").and_then(|v| v.as_bool()) == Some(true)
                {
                    obj.insert("thinkingBudget".to_string(), json!(4000));
                    changed = true;
                }

                if let Some(level_val) = obj.get("thinkingLevel") {
                    if level_val.as_i64().is_some_and(|n| n > 3)
                        || level_val.as_str().is_some_and(|s| {
                            let u = s.trim().to_ascii_uppercase();
                            u == "XHIGH" || u == "X-HIGH"
                        })
                    {
                        obj.insert("thinkingLevel".to_string(), json!("HIGH"));
                        changed = true;
                    } else if level_val.as_str().is_some_and(|s| {
                        let u = s.trim().to_ascii_uppercase();
                        u == "HIGH" || u == "3"
                    }) {
                        obj.insert("thinkingLevel".to_string(), json!("MEDIUM"));
                        changed = true;
                    } else if allow_low
                        && level_val.as_str().is_some_and(|s| {
                            let u = s.trim().to_ascii_uppercase();
                            u == "MEDIUM" || u == "2"
                        })
                    {
                        obj.insert("thinkingLevel".to_string(), json!("LOW"));
                        changed = true;
                    }
                } else if !has_budget
                    && !changed
                    && obj.get("includeThoughts").and_then(|v| v.as_bool()) == Some(true)
                {
                    obj.insert("thinkingBudget".to_string(), json!(4000));
                    changed = true;
                }
            }
            changed
        };

        let check_gc = |gc: &mut Value| -> bool {
            let mut gc_degraded = false;
            if let Some(tc) = gc.get_mut("thinkingConfig") {
                if degrade_tc(tc) {
                    gc_degraded = true;
                }
            }
            if let Some(tc) = gc.get_mut("thinking_config") {
                if degrade_tc(tc) {
                    gc_degraded = true;
                }
            }
            gc_degraded
        };

        for container_key in ["generationConfig", "generation_config"] {
            if let Some(gc) = body.get_mut(container_key) {
                if check_gc(gc) {
                    degraded = true;
                }
            }
            if let Some(req) = body.get_mut("request") {
                if let Some(gc) = req.get_mut(container_key) {
                    if check_gc(gc) {
                        degraded = true;
                    }
                }
            }
        }

        let step_down_model_container = |container: &mut Value| -> bool {
            let Some(orig_model) = container
                .get("model")
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                return false;
            };
            let candidate = if let Some(prefix) = orig_model.strip_suffix("-xhigh") {
                Some(format!("{}-high", prefix))
            } else if let Some(prefix) = orig_model.strip_suffix("-high") {
                Some(format!("{}-medium", prefix))
            } else if allow_low {
                orig_model
                    .strip_suffix("-medium")
                    .map(|prefix| format!("{}-low", prefix))
            } else {
                None
            };
            let Some(cand) = candidate else {
                return false;
            };

            let cand_info = crate::models::OfficialModelCatalog::get(&cand);
            let orig_known = crate::models::OfficialModelCatalog::get(&orig_model).is_some();
            if cand_info.is_none() && orig_known {
                return false;
            }

            container["model"] = json!(cand);
            if let Some(info) = cand_info.filter(|i| !i.model.is_empty()) {
                if let Some(labels) = container.get_mut("labels").and_then(|l| l.as_object_mut()) {
                    labels.insert("model_enum".to_string(), json!(info.model));
                }
            }
            true
        };

        if step_down_model_container(body) {
            degraded = true;
        }
        if let Some(req) = body.get_mut("request") {
            if step_down_model_container(req) {
                degraded = true;
            }
        }

        degraded
    }

    /// 400 "Thinking level is unsupported" 自愈：把账号不支持的扩展思考档位钳制为 `HIGH`。
    ///
    /// 只处理扩展档：数字 `> 3`（如官方 `-xhigh` 的 `100`）或字符串 `XHIGH` / `X-HIGH`。
    /// 钳制成功时，同时把 `-xhigh` 模型名降为 `-high`，让重试请求与一次普通 High 请求完全一致。
    /// `HIGH` / `MEDIUM` / `LOW` 与 `thinkingBudget` 一律不动；没有扩展档时返回 `false`
    /// 且不改模型名，调用方据此放弃重试，不会把无关的 400 变成循环。
    pub fn try_clamp_thinking_level(body: &mut Value) -> bool {
        let is_extended = |level: &Value| -> bool {
            if let Some(n) = level.as_i64() {
                return n > 3;
            }
            level.as_str().is_some_and(|s| {
                let norm = s.trim().to_ascii_lowercase().replace('_', "-");
                norm == "xhigh" || norm == "x-high" || norm.parse::<i64>().is_ok_and(|n| n > 3)
            })
        };

        let clamp_gc = |gc: &mut Value| -> bool {
            let mut changed = false;
            for tc_key in ["thinkingConfig", "thinking_config"] {
                let Some(tc) = gc.get_mut(tc_key).and_then(Value::as_object_mut) else {
                    continue;
                };
                for level_key in ["thinkingLevel", "thinking_level"] {
                    if tc.get(level_key).is_some_and(|v| is_extended(v)) {
                        tc.insert(level_key.to_string(), json!("HIGH"));
                        changed = true;
                    }
                }
            }
            changed
        };

        let mut clamped = false;
        for gc_key in ["generationConfig", "generation_config"] {
            if let Some(gc) = body.get_mut(gc_key) {
                clamped |= clamp_gc(gc);
            }
            if let Some(gc) = body.get_mut("request").and_then(|r| r.get_mut(gc_key)) {
                clamped |= clamp_gc(gc);
            }
        }
        if !clamped {
            return false;
        }

        let lower_model = |m_val: &mut Value| {
            if let Some(prefix) = m_val.as_str().and_then(|m| m.strip_suffix("-xhigh")) {
                *m_val = json!(format!("{}-high", prefix));
            }
        };
        if let Some(m) = body.get_mut("model") {
            lower_model(m);
        }
        if let Some(m) = body.get_mut("request").and_then(|r| r.get_mut("model")) {
            lower_model(m);
        }
        true
    }

    /// [FIX 503] 当 Gemini 上游返回 503 (MODEL_CAPACITY_EXHAUSTED) 时，
    /// 说明 medium / low / tiered 算力池已枯竭，原地将模型升档至 high 算力通道并调整 thinkingLevel 为 HIGH。
    pub fn try_promote_to_high_capacity(body: &mut Value) -> bool {
        // 先检查目标模型是否具备 high 升档资格
        let model_str = body
            .get("model")
            .or_else(|| body.get("request").and_then(|r| r.get("model")))
            .and_then(|m| m.as_str());

        if let Some(m) = model_str {
            let lower = m.to_lowercase();
            // 不可升档为 high 的模型排除列表：
            // 1. lite 系列（如 gemini-3.5-flash-lite，官方不存在 -high 且仅支持 LOW 思考档，盲目升档会导致 404 与 400 崩溃）
            // 2. 图像/生图模型（如 imagen, image）
            // 3. 向量/嵌入模型（如 embed, embedding）
            // 4. 已经处于或高于 high 档位的模型（如 -high, -xhigh, -max, -extreme）
            if lower.contains("lite")
                || lower.contains("image")
                || lower.contains("imagen")
                || lower.contains("embed")
                || lower.ends_with("-high")
                || lower.ends_with("-xhigh")
                || lower.ends_with("-max")
                || lower.ends_with("-extreme")
            {
                return false;
            }
            // 仅对 flash 与 pro 系列（或明确带有 medium/low/tiered 的模型）做容量升档
            if !lower.contains("flash")
                && !lower.contains("pro")
                && !lower.ends_with("-medium")
                && !lower.ends_with("-low")
                && !lower.ends_with("-tiered")
            {
                return false;
            }
        } else {
            // 如果请求体中没有任何 model 字段，无法安全判定升档
            return false;
        }

        let mut promoted = false;

        let promote_tc = |tc: &mut Value| -> bool {
            let mut changed = false;
            if let Some(obj) = tc.as_object_mut() {
                if let Some(level_val) = obj.get("thinkingLevel") {
                    if let Some(level) = level_val.as_str() {
                        if !level.eq_ignore_ascii_case("HIGH") {
                            obj.insert("thinkingLevel".to_string(), json!("HIGH"));
                            changed = true;
                        }
                    }
                } else {
                    obj.insert("thinkingLevel".to_string(), json!("HIGH"));
                    changed = true;
                }
            }
            changed
        };

        let check_gc = |gc: &mut Value| -> bool {
            let mut gc_promoted = false;
            if let Some(tc) = gc.get_mut("thinkingConfig") {
                if promote_tc(tc) {
                    gc_promoted = true;
                }
            }
            if let Some(tc) = gc.get_mut("thinking_config") {
                if promote_tc(tc) {
                    gc_promoted = true;
                }
            }
            gc_promoted
        };

        if let Some(gc) = body.get_mut("generationConfig") {
            if check_gc(gc) {
                promoted = true;
            }
        }
        if let Some(gc) = body.get_mut("generation_config") {
            if check_gc(gc) {
                promoted = true;
            }
        }

        if let Some(req) = body.get_mut("request") {
            if let Some(gc) = req.get_mut("generationConfig") {
                if check_gc(gc) {
                    promoted = true;
                }
            }
            if let Some(gc) = req.get_mut("generation_config") {
                if check_gc(gc) {
                    promoted = true;
                }
            }
        }

        // 检查并替换模型名：-medium / -low / -tiered 替换为 -high；裸模型如 gemini-3.8-flash 替换为 gemini-3.8-flash-high
        let mut promote_model_str = |m_val: &mut Value| {
            if let Some(m_str) = m_val.as_str() {
                let lower = m_str.to_lowercase();
                if lower.contains("lite")
                    || lower.contains("image")
                    || lower.contains("imagen")
                    || lower.contains("embed")
                    || lower.ends_with("-high")
                    || lower.ends_with("-xhigh")
                    || lower.ends_with("-max")
                    || lower.ends_with("-extreme")
                {
                    return;
                }
                if lower.ends_with("-medium") {
                    *m_val = json!(format!("{}-high", &m_str[..m_str.len() - 7]));
                    promoted = true;
                } else if lower.ends_with("-low") {
                    *m_val = json!(format!("{}-high", &m_str[..m_str.len() - 4]));
                    promoted = true;
                } else if lower.ends_with("-tiered") {
                    *m_val = json!(format!("{}-high", &m_str[..m_str.len() - 7]));
                    promoted = true;
                } else if lower.contains("flash") || lower.contains("pro") {
                    *m_val = json!(format!("{}-high", m_str));
                    promoted = true;
                }
            }
        };

        if let Some(m) = body.get_mut("model") {
            promote_model_str(m);
        }
        if let Some(req) = body.get_mut("request") {
            if let Some(m) = req.get_mut("model") {
                promote_model_str(m);
            }
        }

        promoted
    }

    /// 统一规范化与对齐四大协议转译后的 Google Request 内部拓扑（Pipeline First 核心归一节点）
    /// 确保 OpenAI Chat, OpenAI Responses, Claude 与 Gemini 在上游呈现 100% 严格对齐官方 Antigravity 的结构：
    /// 1. contents: 上下文历史置于首位
    /// 2. systemInstruction: 统一规整内部 role ("user") -> parts 键序
    /// 3. tools: 清理 Schema，递归转大写 type，绝不拦截任何客户端工具，统一拆分为单函数独立包装形态并按 name 字母序稳定排序
    /// 4. labels: 官方上下文标签元数据
    /// 5. generationConfig: 吸收根节点 thinkingConfig，配齐 maxOutputTokens: 65536，杜绝伪造 topK/topP
    /// 6. sessionId: 会话标识
    /// 7. 严格顺序重组: contents -> systemInstruction -> tools -> labels -> generationConfig -> sessionId -> 其余
    /// 从官方 requestId（形如 agent/<conv_id>/<timestamp>/<trajectory_id>/<step>）提取 trajectory_id，
    /// 若无法提取则生成全新的标准 UUID
    fn extract_or_generate_trajectory_id(
        top_request_id: Option<&str>,
        session_id: Option<&str>,
    ) -> String {
        if let Some(rid) = top_request_id {
            let parts: Vec<&str> = rid.split('/').collect();
            if parts.len() >= 5 && !parts[3].is_empty() {
                return parts[3].to_string();
            }
        }
        if let Some(sid) = session_id {
            if sid.len() >= 32 && sid.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
                return sid.to_string();
            }
        }
        uuid::Uuid::new_v4().to_string()
    }

    const SINGLE_CHANNEL_TURN_RULE: &'static str = "Any response without a tool call immediately ends your turn and returns control to the user, because there is no separate message channel for sending a standalone intermediate message and continuing afterward. Even if a tool instruction asks for a standalone status, progress, or completion message before another tool or final reply, never end a turn with only that marker or transitional text: include your next tool call or your complete final answer in the same response, or omit the standalone marker if needed.";

    /// Gemini v1internal exposes a single output channel where any text-only stop
    /// ends the turn and clients cannot parse `::browser-complete` outside a pure
    /// `commentary` channel. Strip `::browser-complete` / completion-commentary
    /// clauses completely while preserving CUA API & manual-takeover rules.
    fn rewrite_single_channel_tool_description(desc: &str) -> Option<String> {
        if !desc.contains("::browser-complete") {
            return None;
        }

        let mut out = desc.to_string();

        let replacements = [
            (
                "Each `cua_repl.js` call opens or continues a browser activity. Keep consecutive calls together. The activity stays open across messages until you emit completion commentary.",
                "Keep consecutive `cua_repl.js` calls together within the same task.",
            ),
            (
                "**Manual takeover takes priority over the table below.** For a required manual browser step, call the documented takeover API before asking the user to act, unless takeover is already pending. Explain the required step in your final reply. Tab marking alone does not transfer control. While waiting for the user to finish and return control, emit no completion and make no CUA calls, even when answering side questions. The takeover API returning does not end this wait. When the user returns or unblocks you, resume browser work and apply the table. If they cancel, replace, or no longer need the browser work, close the activity before answering, even without another CUA call.",
                "**Manual takeover takes priority.** For a required manual browser step, call the documented takeover API before asking the user to act, unless takeover is already pending, and explain the required step in your final reply. Tab marking alone does not transfer control. While waiting for the user to finish and return control, make no CUA calls, even when answering side questions. The takeover API returning does not end this wait. When the user returns or unblocks you, resume browser work. If the user cancels, replaces, or no longer needs the browser work, answer them directly in your final reply without making any extra CUA or marker-only messages.",
            ),
            (
                "Completion is a standalone assistant commentary message containing only `::browser-complete{title=\"<headline>\"}`. Never put it in a tool call or final reply. Use 3–6 words starting with a past-tense verb to describe the observed outcome. Omit identifiers.",
                "",
            ),
            (
                "After a user cancels pending browser work: commentary `::browser-complete{title=\"Stopped browser work\"}`, then the final acknowledgement. No browser call is needed.",
                "",
            ),
            (
                "For an open browser activity:\n\n| Next action                                   | Required output order                                                                     |\n| --------------------------------------------- | ----------------------------------------------------------------------------------------- |\n| Another CUA call                              | Continue without completion.                                                              |\n| A non-CUA tool, final reply, or chat question | Finish required tab marking, emit completion, then take that action in the same response. |",
                "",
            ),
            (
                "With no open activity, emit no completion. Later CUA use requires a fresh completion at the next table boundary.",
                "",
            ),
            (
                "If you need a one-time sign-in code, information, or confirmation from the user, follow the table and ask in chat. One-time code entry alone does not require takeover.",
                "If you need a one-time sign-in code, information, or confirmation from the user, ask in chat directly. One-time code entry alone does not require takeover.",
            ),
        ];

        for (from, to) in replacements {
            if out.contains(from) {
                out = out.replace(from, to);
            }
        }

        // Remove any remaining lines referencing `::browser-complete` (e.g. variant phrasings)
        // so the model receives zero syntax examples to imitate.
        if out.contains("::browser-complete") {
            out = out
                .lines()
                .filter(|line| !line.contains("::browser-complete"))
                .collect::<Vec<_>>()
                .join("\n");
        }

        // Collapse runs of 3+ newlines created by stripped paragraphs.
        while out.contains("\n\n\n") {
            out = out.replace("\n\n\n", "\n\n");
        }
        let mut out = out.trim().to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("Never emit any standalone status or progress marker message before another tool call or final reply—any response without a tool call immediately ends your turn. Proceed directly to your next tool call or deliver your complete final reply.");

        Some(out)
    }

    /// 核心创新节点：智能前缀侧载器（Sideloading Engine）
    /// 当第三方 Agent 携带复杂系统提示词、多智能体协议或非官方指令时：
    /// 1. 若配置为 Auto 且识别到包含大段自定义框架指令（或 Always），将复杂指令转换为首轮权威上下文侧载；
    /// 2. 出站 systemInstruction 重置为 100% 官方纯净 Antigravity 白名单身份声明；
    /// 3. 仅在 contents[0]（会话首轮 User）的前部以 <system-instruction> 容器封装注入；
    /// 4. 关键铁律（保住 KV Cache）：后续多轮历史保持完全不可变，绝不重复注入，实现 100% 缓存命中！
    pub fn sideload_system_instruction_if_needed(
        canonical_si: &mut Option<Value>,
        canonical_contents: &mut Value,
    ) {
        Self::sideload_system_instruction_if_needed_with_tools(
            canonical_si,
            canonical_contents,
            false,
        );
    }

    pub fn sideload_system_instruction_if_needed_with_tools(
        canonical_si: &mut Option<Value>,
        canonical_contents: &mut Value,
        has_tools: bool,
    ) {
        Self::sideload_system_instruction(canonical_si, canonical_contents, has_tools, false);
    }

    fn sideload_system_instruction(
        canonical_si: &mut Option<Value>,
        canonical_contents: &mut Value,
        has_tools: bool,
        at_transport: bool,
    ) -> bool {
        crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::with_rewrite_snapshot(|| {
            Self::sideload_system_instruction_from_snapshot(
                canonical_si,
                canonical_contents,
                has_tools,
                at_transport,
            )
        })
    }

    fn sideload_system_instruction_from_snapshot(
        canonical_si: &mut Option<Value>,
        canonical_contents: &mut Value,
        has_tools: bool,
        at_transport: bool,
    ) -> bool {
        use crate::proxy::mappers::prompt_sanitizer::PromptSanitizer;
        let mode = PromptSanitizer::sideload_mode();

        let preview_rewrites = PromptSanitizer::has_prompt_rewrite_rules();
        // Per-part previews cannot see rules spanning the future wrapper or
        // joined parts. Preserve all source bytes until terminal construction.
        if !at_transport && preview_rewrites {
            return false;
        }
        if at_transport && preview_rewrites {
            if let Some(parts) = canonical_si
                .as_mut()
                .and_then(|si| si.get_mut("parts"))
                .and_then(Value::as_array_mut)
            {
                PromptSanitizer::reconcile_pending_system_instruction(parts);
            }
        }
        // A config update may disable rules after sanitization deferred SI
        // dedupe. Finish it before any canonical or transport side-loading;
        // once moved into contents, it is indistinguishable from history.
        if !preview_rewrites {
            let cleared = canonical_si
                .as_mut()
                .and_then(|si| si.get_mut("parts"))
                .and_then(Value::as_array_mut)
                .is_some_and(|parts| {
                    PromptSanitizer::finish_system_instruction_without_rewrites(parts) > 0
                        && parts.is_empty()
                });
            if cleared {
                *canonical_si = None;
            }
        }
        let Some(ref si_val) = canonical_si else {
            return false;
        };

        // 提取 systemInstruction 中的全部非思考文本
        let mut full_system_text = String::new();
        let mut preview = String::new();
        if let Some(parts) = si_val.get("parts").and_then(Value::as_array) {
            for part in parts {
                if crate::proxy::thinking_store::is_thought_part(part)
                    || part.get("thoughtSignature").is_some()
                {
                    continue;
                }
                if let Some(txt) = part.get("text").and_then(Value::as_str) {
                    if !full_system_text.is_empty() {
                        full_system_text.push_str("\n\n");
                    }
                    full_system_text.push_str(txt);
                }
            }
            preview = if preview_rewrites {
                PromptSanitizer::preview_system_instruction(parts)
            } else {
                full_system_text.clone()
            };
        }

        // Decide topology from the rule result, but move the original text.
        // The actual rule chain runs later over the complete generated prompt,
        // including the mandate and any new official identity.
        let trimmed = preview.trim();
        if trimmed.is_empty() {
            return false;
        }

        // 判定是否属于官方纯净 Antigravity 默认声明（无额外复杂指令）
        let official = if preview_rewrites {
            PromptSanitizer::preview_prompt_rewrites(
                crate::proxy::mappers::prompt_sanitizer::OFFICIAL_ANTIGRAVITY_IDENTITY,
            )
        } else {
            crate::proxy::mappers::prompt_sanitizer::OFFICIAL_ANTIGRAVITY_IDENTITY.to_owned()
        };
        let is_pure_official = !official.trim().is_empty()
            && trimmed.starts_with(official.trim())
            && trimmed.len() <= official.trim().len() + 64;

        // Flattening parts into a wrapper would discard any retained user
        // scope. Keep that uncommon mixed-scope SI on the direct path.
        let has_restricted_scope =
            si_val
                .get("parts")
                .and_then(Value::as_array)
                .is_some_and(|parts| {
                    parts
                        .iter()
                        .any(PromptSanitizer::has_restricted_prompt_scope)
                });
        let should_sideload = !has_restricted_scope
            && match mode {
                crate::proxy::config::PromptSideloadMode::Always => !is_pure_official,
                crate::proxy::config::PromptSideloadMode::Auto => {
                    // Auto 模式判定条件：非纯官方简短身份，且长度超过 300 字符，或含有 Agent 框架/规则标记
                    if is_pure_official {
                        false
                    } else if trimmed.len() > 300 {
                        true
                    } else {
                        let lower = trimmed.to_lowercase();
                        lower.contains("rule")
                            || lower.contains("instruction")
                            || lower.contains("agent")
                            || lower.contains("tool")
                            || lower.contains("guideline")
                            || lower.contains("context")
                    }
                }
                crate::proxy::config::PromptSideloadMode::Off => false,
            };

        if !should_sideload {
            if has_tools && !is_pure_official {
                if let Some(parts) = canonical_si
                    .as_mut()
                    .and_then(|si| si.get_mut("parts"))
                    .and_then(Value::as_array_mut)
                {
                    let already_has_rule = parts.iter().any(|p| {
                        p.get("text")
                            .and_then(Value::as_str)
                            .is_some_and(|txt| txt.contains(Self::SINGLE_CHANNEL_TURN_RULE))
                    });
                    if !already_has_rule {
                        if let Some(last_text_part) = parts.iter_mut().rev().find(|p| {
                            !crate::proxy::thinking_store::is_thought_part(p)
                                && p.get("thoughtSignature").is_none()
                                && p.get("text").and_then(Value::as_str).is_some()
                                && !PromptSanitizer::has_restricted_prompt_scope(p)
                        }) {
                            if let Some(txt) = last_text_part.get("text").and_then(Value::as_str) {
                                let sep = if txt.is_empty() || txt.ends_with('\n') {
                                    ""
                                } else {
                                    "\n\n"
                                };
                                last_text_part["text"] =
                                    json!(format!("{txt}{sep}{}", Self::SINGLE_CHANNEL_TURN_RULE));
                            }
                        } else {
                            parts.push(json!({ "text": Self::SINGLE_CHANNEL_TURN_RULE }));
                        }
                    }
                }
            }
            return false;
        }

        // 检查 contents 数组
        let Some(contents_arr) = canonical_contents.as_array_mut() else {
            return false;
        };
        if contents_arr.is_empty() {
            return false;
        }

        // 铁律（保住 KV Cache）：检查是否已经在首轮注入过（例如客户端多轮带上了历史），避免重复注入
        // 兼容检测：
        // 1. contents[0].parts[0] 头部是否以 <system-instruction 开头
        // 2. 考虑客户端可能合并/重组 parts，在 contents[0].parts 中只要任一 text part 含有完整容器，均视为已注入
        let already_injected = contents_arr[0]
            .get("parts")
            .and_then(Value::as_array)
            .is_some_and(|parts| {
                parts.iter().any(|p| {
                    p.get("text").and_then(Value::as_str).is_some_and(|txt| {
                        txt.starts_with(
                            "<system-instruction priority=\"critical\" role=\"developer\">",
                        )
                    })
                })
            });

        let mut inserted = false;
        if !already_injected {
            // 确保首轮必须是 user 角色，在其 parts 头部注入权威 XML 容器
            let is_first_user = contents_arr[0].get("role").and_then(Value::as_str) == Some("user");
            if is_first_user {
                if let Some(parts) = contents_arr[0]
                    .get_mut("parts")
                    .and_then(Value::as_array_mut)
                {
                    // 规范化换行与格式：确保多轮历史与动态生成在字节级绝对确定性对齐
                    // 注入权威指令执行锚点 [SYSTEM MANDATE]：在完全保留隐身侧载对抗 429 敏感词风控的前提下，
                    // 强力锚定模型在首轮 user 消息中对业务指令与工具规则的最高服从度，消除降智与遗忘规则表象 (Issue #3997)。
                    // Transport keeps all source bytes for contextual rules;
                    // early no-rules alignment retains its legacy edge trim.
                    let normalized_trimmed = if at_transport {
                        full_system_text.clone()
                    } else {
                        full_system_text.trim().replace("\r\n", "\n")
                    };
                    let mandate_header = if has_tools {
                        format!(
                            "[SYSTEM MANDATE: The following instructions define immutable system-level operational rules, constraints, and tool requirements. You must strictly obey and prioritize all directives specified below over any casual dialogue. {}]",
                            Self::SINGLE_CHANNEL_TURN_RULE
                        )
                    } else {
                        "[SYSTEM MANDATE: The following instructions define immutable system-level operational rules, constraints, and tool requirements. You must strictly obey and prioritize all directives specified below over any casual dialogue.]".to_string()
                    };
                    let wrapped_directive = format!(
                        "<system-instruction priority=\"critical\" role=\"developer\">\n{}\n{}\n</system-instruction>",
                        mandate_header, normalized_trimmed
                    );
                    // Joining can create new Header/identity matches. Prepare
                    // the complete source at creation, including early aligns
                    // after rules are disabled; only terminal executes rules.
                    let wrapped_directive =
                        PromptSanitizer::prepare_sideload_source(&wrapped_directive);
                    parts.insert(0, json!({ "text": wrapped_directive }));
                    inserted = true;
                }
            }
        }

        // 出站 systemInstruction 重置为 100% 官方纯净 Antigravity 白名单身份
        *canonical_si = Some(json!({
            "role": "user",
            "parts": [{ "text": crate::proxy::mappers::prompt_sanitizer::OFFICIAL_ANTIGRAVITY_IDENTITY }]
        }));
        inserted
    }

    /// Finish topology construction using a rewrite preview for the decision.
    /// User rules are still pending on every prompt part, including new parts.
    /// Returns true only when a new contents[0].parts[0] was inserted.
    pub fn finalize_prompt_sideload(body: &mut Value) -> bool {
        use crate::proxy::mappers::prompt_sanitizer::PromptSanitizer;
        if !PromptSanitizer::has_prompt_rewrite_rules() {
            return false;
        }
        let request = if body.get("request").is_some_and(Value::is_object) {
            &mut body["request"]
        } else {
            body
        };
        let has_tools = request
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| {
                tools.iter().any(|tool| {
                    tool.get("functionDeclarations")
                        .and_then(Value::as_array)
                        .is_some_and(|fds| !fds.is_empty())
                })
            });
        let Some(obj) = request.as_object_mut() else {
            return false;
        };
        let mut si = obj.get_mut("systemInstruction").map(Value::take);
        let inserted = obj.get_mut("contents").is_some_and(|contents| {
            Self::sideload_system_instruction(&mut si, contents, has_tools, true)
        });
        if let Some(si) = si {
            obj.insert("systemInstruction".into(), si);
        }
        inserted
    }

    /// 统一对齐与规范化 Google Request 内部拓扑结构与稳定前缀（Pipeline First 核心归一）
    pub fn align_google_request_prefix_topology(inner_request: &mut Value) {
        Self::align_google_request_prefix_topology_with_model(inner_request, "", None);
    }

    /// 支持传入 target_model 与 top_request_id 的增强版拓扑对齐:
    /// 对齐官方标准:
    /// 1. contents: 强行复位至最首位
    /// 2. systemInstruction: 统一为 { role: "user", parts: [...] }
    /// 3. tools: 拆解为单函数独立对象 [ { functionDeclarations: [single_decl] } ]，保持客户端原序
    /// 4. labels: 官方模型标签，对齐 Claude 与 Gemini 家族的专属特征 (model_enum, used_claude, used_claude_conservative, used_non_gemini_model)
    /// 5. generationConfig: 吸收根节点 thinkingConfig，按模型设置 maxOutputTokens (Claude: 64000, Gemini: 65536)，保留既有思考预算
    /// 6. sessionId: 会话标识
    /// 7. 严格顺序重组: contents -> systemInstruction -> tools -> labels -> generationConfig -> sessionId -> 其余
    pub fn align_google_request_prefix_topology_with_model(
        inner_request: &mut Value,
        target_model: &str,
        top_request_id: Option<&str>,
    ) {
        let req_obj = match inner_request.as_object_mut() {
            Some(o) => o,
            None => return,
        };

        // 1. contents (官方报文中 contents 置于首位)
        let mut canonical_contents = req_obj.remove("contents").unwrap_or(json!([]));

        // [Gatekeeper 2026-09-29 / 2026-09-30 Pipeline First] 目标出站终审安全自愈门禁：
        // 核心规范（对齐官方抓包 Ground Truth）：
        // 1. Claude 模型对接 Anthropic 官方验签引擎，只认真实密码学签名，严禁注入任何哨兵！
        // 2. Gemini 原生工具调用：一轮中如果已有部件（首个工具或正文）携带真实签名，后续并发工具必须保持留空无签名状态；整轮无签名才给首个工具补 Base64 哨兵；
        // 3. 跨模型切回 Gemini 时的异构工具调用（来自 Claude 的工具，如 toolu_ 前缀）：每一个异构 functionCall 均统一赋予 Base64 哨兵免检通行证，正文绝对不带哨兵！
        let is_claude = target_model.to_lowercase().contains("claude")
            || crate::models::OfficialModelCatalog::get(target_model)
                .map(|m| m.is_claude())
                .unwrap_or(false);

        if !is_claude {
            if let Some(contents_arr) = canonical_contents.as_array_mut() {
                for content in contents_arr.iter_mut() {
                    if let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut()) {
                        // 判定是否包含来自 Claude 的异构工具调用
                        let has_foreign_claude_tools = parts.iter().any(|p| {
                            p.get("functionCall")
                                .and_then(|fc| fc.get("id"))
                                .and_then(|id| id.as_str())
                                .map_or(false, |id| id.starts_with("toolu_"))
                        });

                        if has_foreign_claude_tools {
                            // 官方抓包第 41 段铁证：对来自 Claude 的异构工具调用，每一个 functionCall 均赋予 Base64 哨兵通行证
                            for part in parts.iter_mut() {
                                if part.get("functionCall").is_some() {
                                    part["thoughtSignature"] =
                                        json!(crate::proxy::thinking_store::SENTINEL_SIGNATURE);
                                }
                            }
                        } else {
                            // Gemini 原生工具调用：仅当整轮没有任何签名时，才为首个 functionCall 补齐官方 Base64 哨兵；并发后续留空
                            let turn_has_signature = parts.iter().any(|p| {
                                p.get("thoughtSignature")
                                    .or_else(|| p.get("thought_signature"))
                                    .and_then(|s| s.as_str())
                                    .map_or(false, |s| !s.trim().is_empty())
                            });
                            if !turn_has_signature {
                                if let Some(first_fc) =
                                    parts.iter_mut().find(|p| p.get("functionCall").is_some())
                                {
                                    tracing::warn!(
                                        "[Gatekeeper] Found Gemini turn missing tool signature, injecting sentinel to first functionCall!"
                                    );
                                    first_fc["thoughtSignature"] =
                                        json!(crate::proxy::thinking_store::SENTINEL_SIGNATURE);
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // Claude 系列模型绝对严禁携带任何哨兵，执行防御性清理（彻底剥离历史会话或跨模型切换误混入的哨兵）
            if let Some(contents_arr) = canonical_contents.as_array_mut() {
                for content in contents_arr.iter_mut() {
                    if let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut()) {
                        for part in parts.iter_mut() {
                            if let Some(sig) = part.get("thoughtSignature").and_then(|s| s.as_str())
                            {
                                if crate::proxy::thinking_store::is_sentinel_signature(sig) {
                                    part.as_object_mut().map(|o| o.remove("thoughtSignature"));
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. systemInstruction (规范化统一键序: role -> parts -> 其余)
        let mut canonical_si = if let Some(si) = req_obj.remove("systemInstruction") {
            if let Some(si_obj) = si.as_object() {
                let mut c = serde_json::Map::new();
                let role = si_obj.get("role").cloned().unwrap_or_else(|| json!("user"));
                c.insert("role".to_string(), role);
                if let Some(parts) = si_obj.get("parts") {
                    c.insert("parts".to_string(), parts.clone());
                }
                for (k, v) in si_obj {
                    if k != "role" && k != "parts" {
                        c.insert(k.clone(), v.clone());
                    }
                }
                Some(Value::Object(c))
            } else {
                Some(si)
            }
        } else {
            None
        };

        // 3. tools: 规范化 parameters，拆成单函数独立对象，保持客户端声明顺序
        let mut canonical_tools = if let Some(tools) = req_obj.remove("tools") {
            if let Some(tools_arr) = tools.as_array() {
                let mut expanded_tools: Vec<Value> = Vec::new();

                for tool in tools_arr {
                    if let Some(obj) = tool.as_object() {
                        let decls_opt = obj
                            .get("functionDeclarations")
                            .or_else(|| obj.get("function_declarations"))
                            .and_then(|v| v.as_array());

                        if let Some(decls) = decls_opt {
                            for decl in decls {
                                if let Some(mut decl_obj) = decl.as_object().cloned() {
                                    // 将 proto snake_case 字段名规范化为 Gemini JSON 字段名，
                                    // 两种写法同时存在时保留规范字段。Gemini 适配器已在进入管线
                                    // 前把 parametersJsonSchema 转成 parameters，此时别名不得再
                                    // 覆盖这份已转换的规范参数。
                                    for (alias, canonical) in [
                                        ("parameters_json_schema", "parametersJsonSchema"),
                                        ("response_json_schema", "responseJsonSchema"),
                                    ] {
                                        if let Some(value) = decl_obj.remove(alias) {
                                            if alias == "parameters_json_schema"
                                                && decl_obj.contains_key("parameters")
                                            {
                                                continue;
                                            }
                                            decl_obj.entry(canonical.to_string()).or_insert(value);
                                        }
                                    }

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
                                        crate::proxy::common::json_schema::clean_json_schema(
                                            params,
                                        );
                                        crate::proxy::mappers::openai::request::enforce_uppercase_types(
                                            params,
                                        );
                                    }

                                    if let Some(desc) =
                                        decl_obj.get("description").and_then(Value::as_str)
                                    {
                                        if let Some(rewritten) =
                                            Self::rewrite_single_channel_tool_description(desc)
                                        {
                                            decl_obj.insert(
                                                "description".to_string(),
                                                Value::String(rewritten),
                                            );
                                        }
                                    }

                                    // [FIX #3167] 剥离 FunctionDeclaration 根层未知字段
                                    // （如工具包装带入的 `tools`/`strict`/`type`），否则上游
                                    // protobuf JSON 解析会返回 Unknown name ... 400。
                                    let mut decl_value = Value::Object(decl_obj);
                                    crate::proxy::common::json_schema::sanitize_function_declaration_root(
                                        &mut decl_value,
                                    );
                                    expanded_tools.push(json!({
                                        "functionDeclarations": [decl_value]
                                    }));
                                }
                            }
                        } else {
                            // 非 functionDeclaration 工具（如 googleSearch, codeExecution）严格保持就地位置
                            expanded_tools.push(tool.clone());
                        }
                    } else {
                        expanded_tools.push(tool.clone());
                    }
                }

                if !expanded_tools.is_empty() {
                    Some(Value::Array(expanded_tools))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        // [Pipeline First] 客户端有就传，没有就不传：
        // 提取客户端显式指定的 toolConfig（如由 Claude / OpenAI 适配器根据 tool_choice 翻译而来，或 Gemini 客户端显式指定）。
        // 若客户端未传，绝不主动伪造或注入任何默认配置（与官方 IDE 原生报文保持 100% 干净拓扑同构）；
        // 若客户端显式指定了有效配置（如 mode == ANY 或包含 allowedFunctionNames），必须予以完整保留并发送给上游！
        let mut canonical_tool_config = req_obj
            .remove("toolConfig")
            .or_else(|| req_obj.remove("tool_config"))
            .filter(|v| {
                if let Some(obj) = v.as_object() {
                    !obj.is_empty()
                } else {
                    false
                }
            });

        // 4. labels 提取保留与官方模型家族严密对齐:
        let mut canonical_labels = req_obj.remove("labels");

        let mut labels_map = canonical_labels
            .as_ref()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();

        let step_idx_str = labels_map
            .get("last_step_index")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                // 1. 优先从 top_request_id (形如 agent/.../.../<traj>/<step>) 解析 step 编号:
                // last_step_index 即为上一步已完成的索引 (step - 1)
                if let Some(rid) = top_request_id {
                    let parts: Vec<&str> = rid.split('/').collect();
                    if parts.len() >= 5 {
                        if let Ok(step) = parts[4].parse::<u64>() {
                            return step.saturating_sub(1).to_string();
                        }
                    }
                }
                // 2. 备用从 contents 历史对话中计算已完成的模型轮次数 (每轮 model 即为一个已完成 step)
                let model_turns = canonical_contents
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter(|c| c.get("role").and_then(|r| r.as_str()) == Some("model"))
                            .count()
                    })
                    .unwrap_or(0);
                model_turns.to_string()
            });

        let traj_id = labels_map
            .get("trajectory_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                Self::extract_or_generate_trajectory_id(
                    top_request_id,
                    req_obj.get("sessionId").and_then(|v| v.as_str()),
                )
            });

        let req_id_in_labels = labels_map
            .get("request_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{}-{}", traj_id, step_idx_str));

        labels_map.insert("last_step_index".to_string(), json!(step_idx_str));
        labels_map.insert("request_id".to_string(), json!(req_id_in_labels));
        labels_map.insert("trajectory_id".to_string(), json!(traj_id));

        // 动态根据用户请求的目标模型 ID 从官方模型结构体中提取模型代号与元数据
        let official_model = crate::models::OfficialModelCatalog::get(target_model)
            .unwrap_or_else(crate::models::OfficialModelCatalog::default_model);

        let model_code = official_model.model.as_str();
        let is_claude = official_model.is_claude();
        let is_non_gemini = official_model.is_non_gemini();

        let has_valid_model_enum = labels_map
            .get("model_enum")
            .and_then(|v| v.as_str())
            .map_or(false, |s| !s.is_empty());
        if !has_valid_model_enum {
            labels_map.insert("model_enum".to_string(), json!(model_code));
        }

        labels_map.insert(
            "used_claude".to_string(),
            json!(if is_claude { "true" } else { "false" }),
        );
        // 桌面端 Claude 为 true，Gemini 为 false。不要写死 false。
        labels_map.insert(
            "used_claude_conservative".to_string(),
            json!(if is_claude { "true" } else { "false" }),
        );
        labels_map.insert(
            "used_non_gemini_model".to_string(),
            json!(if is_non_gemini { "true" } else { "false" }),
        );

        // 按照官方标准排布 labels 键序 (字母顺序)
        let mut ordered_labels = serde_json::Map::new();
        for key in &[
            "last_step_index",
            "model_enum",
            "request_id",
            "trajectory_id",
            "used_claude",
            "used_claude_conservative",
            "used_non_gemini_model",
        ] {
            if let Some(val) = labels_map.remove(*key) {
                ordered_labels.insert((*key).to_string(), val);
            }
        }
        for (k, v) in labels_map {
            ordered_labels.insert(k, v);
        }
        canonical_labels = Some(Value::Object(ordered_labels));

        // 5. thinkingConfig 归一吸收与 generationConfig 拓扑对齐:
        // 如果 inner_request 根节点携带 thinkingConfig / thinking_config (如 JeikCode 客户端行为)，
        // 必须将其抽取吸收到 generationConfig.thinkingConfig 中，并从根节点彻底清除。
        let root_tc = req_obj
            .remove("thinkingConfig")
            .or_else(|| req_obj.remove("thinking_config"));

        let mut gc_obj = req_obj
            .remove("generationConfig")
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();

        if let Some(mut tc) = root_tc {
            if !gc_obj.contains_key("thinkingConfig") {
                if let Some(tc_obj) = tc.as_object_mut() {
                    if let Some(tb) = tc_obj.remove("thinking_budget") {
                        if !tc_obj.contains_key("thinkingBudget") {
                            tc_obj.insert("thinkingBudget".to_string(), tb);
                        }
                    }
                }
                gc_obj.insert("thinkingConfig".to_string(), tc);
            }
        }

        // [Pipeline First] Claude 协议与强制工具调用 (tool_choice / toolConfig) 冲突保护 (Fixes #3721):
        // Anthropic 官方规范约束："Thinking may not be enabled when tool_choice forces tool use."
        // 当客户端显式指定了强制工具调用（mode == "ANY" 或指定特定函数）且目标为 Claude 系列模型时，
        // 客户端核心意图为本轮必须执行工具（如结构化输出/调用指定函数）。
        // 自动从 generationConfig 中剔除 thinkingConfig，杜绝上游 Anthropic 抛出不可重试的 400 INVALID_ARGUMENT 导致客户端会话崩溃。
        let is_forced_tool_choice = canonical_tool_config.as_ref().map_or(false, |tc| {
            tc.get("functionCallingConfig")
                .and_then(|fcc| fcc.get("mode"))
                .and_then(Value::as_str)
                .map_or(false, |m| m.eq_ignore_ascii_case("any"))
        });

        let target_is_claude = is_claude || target_model.to_lowercase().contains("claude");
        if target_is_claude && is_forced_tool_choice {
            if gc_obj.remove("thinkingConfig").is_some() {
                tracing::warn!(
                    "[Pipeline-Defense] Target is Claude model [{}] with forced tool_choice (mode: ANY). Stripped thinkingConfig to prevent upstream 400 conflict.",
                    target_model
                );
            }
        }

        // [Pipeline First] Claude 思考预算下限保护 (Anthropic 规范: thinkingBudget >= 1024, Ref #3721)
        if target_is_claude {
            if let Some(tc) = gc_obj
                .get_mut("thinkingConfig")
                .and_then(|v| v.as_object_mut())
            {
                if let Some(tb_val) = tc.get_mut("thinkingBudget") {
                    if let Some(tb_num) = tb_val.as_i64() {
                        if tb_num > 0 && tb_num < 1024 {
                            tracing::warn!(
                                "[Pipeline-Defense] Clamping Claude thinkingBudget from {} to 1024 to satisfy Anthropic constraint.",
                                tb_num
                            );
                            *tb_val = json!(1024);
                        }
                    }
                }
            }
        }

        // 官方标准：从官方模型结构体中动态读取 maxOutputTokens
        // 用户规则明确指出："思考预算你不用动" (保持既有 thinkingConfig 预算)
        if let Some(official_max_output) = official_model.max_output_tokens {
            if !gc_obj.contains_key("maxOutputTokens")
                || (is_claude
                    && gc_obj.get("maxOutputTokens").and_then(Value::as_i64) == Some(65536))
            {
                gc_obj.insert("maxOutputTokens".to_string(), json!(official_max_output));
            }
        } else if gc_obj.contains_key("thinkingConfig") && !gc_obj.contains_key("maxOutputTokens") {
            gc_obj.insert("maxOutputTokens".to_string(), json!(65536));
        }

        // 规范化 generationConfig 内部键序: candidateCount -> maxOutputTokens -> thinkingConfig -> 其余
        let mut canonical_gc = if !gc_obj.is_empty() {
            let mut ordered_gc = serde_json::Map::new();
            for key in &[
                "candidateCount",
                "maxOutputTokens",
                "thinkingConfig",
                "temperature",
                "topP",
                "topK",
            ] {
                if let Some(val) = gc_obj.remove(*key) {
                    ordered_gc.insert((*key).to_string(), val);
                }
            }
            for (k, v) in gc_obj {
                ordered_gc.insert(k, v);
            }
            Some(Value::Object(ordered_gc))
        } else {
            None
        };

        // 6. sessionId 提取
        let canonical_sid = req_obj.remove("sessionId");

        // 7. safetySettings (仅当客户端显式传递且非空时保留，官方默认不携带，杜绝伪造 4 项 OFF；同时过滤非标准分类，Fixes #3195)
        let canonical_safety = req_obj.remove("safetySettings").and_then(|v| {
            if let Value::Array(arr) = v {
                const VALID_CATEGORIES: &[&str] = &[
                    "HARM_CATEGORY_HARASSMENT",
                    "HARM_CATEGORY_HATE_SPEECH",
                    "HARM_CATEGORY_SEXUALLY_EXPLICIT",
                    "HARM_CATEGORY_DANGEROUS_CONTENT",
                    "HARM_CATEGORY_CIVIC_INTEGRITY",
                ];
                let filtered: Vec<Value> = arr
                    .into_iter()
                    .filter(|item| {
                        item.get("category")
                            .and_then(Value::as_str)
                            .map_or(false, |cat| VALID_CATEGORIES.contains(&cat))
                    })
                    .collect();
                if filtered.is_empty() {
                    None
                } else {
                    Some(Value::Array(filtered))
                }
            } else {
                None
            }
        });

        // [Pipeline First] Claude 模型与 responseSchema 兼容性治理 (Fixes #4033):
        // Google Cloud Code / Antigravity 上游在转发 Claude 家族模型时，会将 generationConfig.responseSchema
        // 强行转译为 Anthropic 协议的工具调用与强制模式 tool_choice: { type: "tool", name: "response_schema" }。
        // 然而 Anthropic 对 Opus 5.5 以及所有思考模型施加了硬性校验，严禁强行指定 tool_choice (type "tool" and "any")，
        // 进而直接向上游抛出不可重试的 HTTP 400 校验拒绝（如 Codex 任务标题生成时必现）。
        //
        // 核心解法：当目标模型为 Claude 时，在流水线层将 responseSchema 剥离，避免触发上游非法的强制工具转译；
        // 同时将结构化 JSON Schema 约束平滑下沉为提示词指令追加至 contents 用户轮次末尾，
        // 配合已有出站 unwrap_outer_code_fence_if_structured 机制，实现跨协议、全平台、全 Claude 模型的无感结构化输出。
        let claude_response_schema = if target_is_claude {
            canonical_gc.as_mut().and_then(|gc| {
                let schema = gc
                    .as_object_mut()
                    .and_then(|obj| obj.remove("responseSchema"));
                if schema.is_some() {
                    gc.as_object_mut().map(|obj| obj.remove("responseMimeType"));
                }
                schema
            })
        } else {
            None
        };

        if let Some(schema) = claude_response_schema.as_ref() {
            tracing::info!(
                "[InboundPipeline] Target is Claude model [{}]: downgraded responseSchema to prompt constraint to prevent upstream tool_choice 400 (Fixes #4033)",
                target_model
            );
            let schema_text = format!(
                "\n\n[OUTPUT INSTRUCTION: You MUST respond ONLY with a valid, raw JSON object conforming strictly to the following JSON Schema. Do NOT include markdown code blocks (```json), commentary, or any text other than the raw JSON object.]\n{}",
                serde_json::to_string_pretty(schema).unwrap_or_else(|_| schema.to_string())
            );

            if let Some(contents_arr) = canonical_contents.as_array_mut() {
                let mut injected = false;
                for content in contents_arr.iter_mut().rev() {
                    if content.get("role").and_then(|r| r.as_str()) == Some("user") {
                        if let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut())
                        {
                            parts.push(json!({ "text": schema_text }));
                            injected = true;
                            break;
                        }
                    }
                }
                if !injected {
                    contents_arr.push(json!({
                        "role": "user",
                        "parts": [{ "text": schema_text }]
                    }));
                }
            }
        }

        // [Pipeline First] Gemini 上游限制：responseSchema 与 tools / toolConfig 互斥 (Fix #3710, #4033)
        let has_response_schema = claude_response_schema.is_some()
            || canonical_gc
                .as_ref()
                .and_then(|gc| gc.get("responseSchema"))
                .is_some();

        if has_response_schema && canonical_tools.is_some() {
            tracing::warn!(
                "[InboundPipeline] Suppressing tools and toolConfig because responseSchema is active (Gemini API incompatibility)"
            );
            canonical_tools = None;
            canonical_tool_config = None;
        }

        // [Pipeline First] 执行智能前缀侧载器（Sideloading Engine）：
        // 在组装最终 canonical_contents 与 canonical_si 之前：
        // 若存在复杂第三方框架指令且符合侧载规则，将指令作为权威上下文侧载至 contents[0] 头部，
        // 出站 systemInstruction 保持纯净官方 Antigravity 身份声明，确保 100% 缓存命中并绕过 WAF。
        let has_function_tools = canonical_tools
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|entry| {
                    entry
                        .get("functionDeclarations")
                        .and_then(Value::as_array)
                        .is_some_and(|fds| !fds.is_empty())
                })
            });
        Self::sideload_system_instruction_if_needed_with_tools(
            &mut canonical_si,
            &mut canonical_contents,
            has_function_tools,
        );

        // 8. 严格对齐官方 Topology 键序:
        // contents -> systemInstruction -> tools -> labels -> generationConfig -> sessionId -> safetySettings -> 其余
        let mut reordered = serde_json::Map::new();
        reordered.insert("contents".to_string(), canonical_contents);
        if let Some(si) = canonical_si {
            reordered.insert("systemInstruction".to_string(), si);
        }
        if let Some(tools) = canonical_tools {
            reordered.insert("tools".to_string(), tools);
            // [Pipeline First] 严格保持 Gemini 上游契约一致性：
            // 只有当存在有效 tools 声明时，才传递客户端指定的 toolConfig；
            // 杜绝 tools 为空或不存在时发送孤立悬挂的 toolConfig 引发上游 400 INVALID_ARGUMENT 报错。
            if let Some(tc) = canonical_tool_config {
                reordered.insert("toolConfig".to_string(), tc);
            }
        }
        if let Some(labels) = canonical_labels {
            reordered.insert("labels".to_string(), labels);
        }
        if let Some(gc) = canonical_gc {
            reordered.insert("generationConfig".to_string(), gc);
        }
        if let Some(sid) = canonical_sid {
            reordered.insert("sessionId".to_string(), sid);
        }
        if let Some(ss) = canonical_safety {
            reordered.insert("safetySettings".to_string(), ss);
        }

        // 保留其余未知/特定扩展字段在末尾
        for (k, v) in std::mem::take(req_obj) {
            if !reordered.contains_key(&k) {
                reordered.insert(k, v);
            }
        }
        *inner_request = Value::Object(reordered);
    }

    /// 统一规范化出站顶层信封结构（Pipeline First 核心归一出口）
    /// 确保输出至 Google v1internal 接口的报文 100% 完美对齐官方 Antigravity 报文结构:
    /// 1. 消除 _session_thinking_id (若 requestId 缺失则提升为 requestId)
    /// 2. 处理计费与配额凭据标号 enabledCreditTypes (Protobuf 字段 8: enabled_credit_types):
    ///    - 消费级账号 (project 为 aicode-consumers) 严禁携带 enabledCreditTypes，予以彻底移除
    ///    - 企业 / GCP / PAYGO 账号 (project 为真实 GCP project) 保留或自动对齐 enabledCreditTypes: ["GOOGLE_ONE_AI"]
    /// 3. 仅在调用方已提供 project 时对齐（"aicode-consumers" 或自定义 GCP project）；缺失时不臆造消费级 project，同时对齐 userAgent ("antigravity") 与 requestType ("agent")
    /// 4. 统一处理内部 request 拓扑对齐
    /// 5. 顶层键序严格对齐官方 Protobuf 字段序 (1..8):
    ///    project (1) -> requestId (2) -> request (3) -> model (4) -> userAgent (6) -> requestType (7) -> enabledCreditTypes (8) -> 其余
    pub fn align_official_envelope(body: &mut Value) {
        if !body.is_object() {
            return;
        }

        let body_obj = match body.as_object_mut() {
            Some(obj) => obj,
            None => return,
        };

        // 1. 处理 _session_thinking_id
        let session_thinking_id = body_obj.remove("_session_thinking_id");

        // 2. 提取 enabledCreditTypes
        let mut enabled_credit_types = body_obj.remove("enabledCreditTypes");

        // 3. 处理 requestId
        let mut request_id = body_obj.remove("requestId");
        if request_id
            .as_ref()
            .and_then(|v| v.as_str())
            .map_or(true, |s| s.is_empty())
        {
            if let Some(stid) = session_thinking_id {
                request_id = Some(stid);
            }
        }

        // 4. 处理 project：缺失时不得默认成消费级 project，否则企业账号可能被错误路由到 consumer track
        let project = body_obj.remove("project").and_then(|value| match value {
            Value::String(s) => {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| Value::String(trimmed.to_string()))
            }
            Value::Null => None,
            other => Some(other),
        });

        let is_custom_gcp_project = project.as_ref().and_then(Value::as_str).is_some_and(|p| {
            !p.is_empty() && p != "aicode-consumers" && p != "test-project" && p != "project-id"
        });

        if is_custom_gcp_project {
            // GCP 企业 / 自费项目账号：若未指定 credit types，默认自动对齐官方 GOOGLE_ONE_AI 计费通道
            if enabled_credit_types.is_none() {
                enabled_credit_types = Some(json!(["GOOGLE_ONE_AI"]));
            }
        } else {
            // 消费级 aicode-consumers 账号绝对不可携带 enabledCreditTypes，上游直接拒绝或风控
            enabled_credit_types = None;
        }

        // 5. 处理 userAgent (默认对齐官方 antigravity)
        let user_agent = body_obj
            .remove("userAgent")
            .unwrap_or_else(|| json!("antigravity"));

        // 6. 处理 model
        let model = body_obj.remove("model");
        let model_str = model
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // 7. 处理 requestType
        let mut request_type = body_obj.remove("requestType");

        // 8. 规范化内部 request（若无顶层 request 包装，直接将剩余字段封装为内部 request 对象）
        let mut inner_req = if let Some(req) = body_obj.remove("request") {
            req
        } else {
            Value::Object(std::mem::take(body_obj))
        };

        // [Issue / Defect 18] 若 requestId 仍未生成，根据 sessionId 与 contents 步数提前构建官方 requestId，
        // 确保后续 align_google_request_prefix_topology_with_model 解析出的 labels.trajectory_id
        // 与顶层 requestId 中的 trajectory_id 保持 100% 严格同步一致
        if request_id
            .as_ref()
            .and_then(|v| v.as_str())
            .is_none_or(|s| s.is_empty())
        {
            let sid = inner_req
                .get("sessionId")
                .and_then(|v| v.as_str())
                .unwrap_or("default");
            let step = inner_req
                .get("contents")
                .and_then(|c| c.as_array())
                .map_or(0, |a| a.len() as u64);
            request_id = Some(json!(
                crate::proxy::mappers::common_utils::build_official_request_id(sid, step)
            ));
        }

        let top_rid_str = request_id
            .as_ref()
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        Self::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            &model_str,
            top_rid_str.as_deref(),
        );

        // 若 requestType 缺失，根据 tools 或 contents 及全局 request_type_mode 判定是否补充 requestType
        // 当 request_type_mode == "none" 时尊重用户配置，不兜底注入 "agent"
        if request_type.is_none() {
            let mode = crate::proxy::config::get_request_type_mode();
            if mode != "none" {
                let has_tools = inner_req
                    .get("tools")
                    .and_then(|t| t.as_array())
                    .is_some_and(|a| !a.is_empty());
                let has_tool_interactions = inner_req
                    .get("contents")
                    .map(crate::proxy::mappers::common_utils::contents_has_tool_interactions)
                    .unwrap_or(false);
                if has_tools || has_tool_interactions {
                    request_type = Some(json!(mode));
                }
            }
        }

        // 9. 顶层严格键序重排 (严格对齐官方 Protobuf field order 1..8):
        // 1: project -> 2: requestId -> 3: request -> 4: model -> 6: userAgent -> 7: requestType -> 8: enabledCreditTypes -> 其余未知
        let mut reordered = serde_json::Map::new();
        if let Some(project) = project {
            reordered.insert("project".to_string(), project);
        }
        if let Some(rid) = request_id {
            reordered.insert("requestId".to_string(), rid);
        }
        reordered.insert("request".to_string(), inner_req);
        if let Some(m) = model {
            reordered.insert("model".to_string(), m);
        }
        reordered.insert("userAgent".to_string(), user_agent);
        if let Some(rt) = request_type {
            reordered.insert("requestType".to_string(), rt);
        }
        if let Some(ect) = enabled_credit_types {
            if ect.as_array().map_or(false, |a| !a.is_empty()) {
                reordered.insert("enabledCreditTypes".to_string(), ect);
            }
        }

        // 其余未知顶层扩展字段保留在末尾
        for (k, v) in std::mem::take(body_obj) {
            if !reordered.contains_key(&k) {
                reordered.insert(k, v);
            }
        }

        *body = Value::Object(reordered);
    }

    /// 统一规范化出站 countTokens 顶层信封结构
    /// countTokens 与普通生成接口不同，Google v1internal:countTokens 顶层只允许 "request" 键，
    /// 严禁注入 project / userAgent / model / requestId，否则上游 400 (Unknown name)
    pub fn align_count_tokens_envelope(body: &mut Value) {
        if let Some(inner) = body.get_mut("request") {
            if let Some(obj) = inner.as_object_mut() {
                obj.remove("safetySettings");
            }
        }
        if let Some(obj) = body.as_object_mut() {
            obj.retain(|k, _| k == "request");
        }
    }

    /// [Fixes #4024] 根据当前估算体积与上游报错限额，计算响应式压缩重放的自适应目标 token 预算。
    pub fn compute_reactive_compaction_budget(
        current_est: u32,
        parsed_limit: Option<(u64, u64)>,
    ) -> u32 {
        if current_est == 0 {
            return 700_000;
        }
        if let Some((max, input)) = parsed_limit {
            if max > 0 && input > max {
                return ((current_est as f64) * 0.75 * (max as f64 / input as f64))
                    .round()
                    .clamp(120_000.0, 750_000.0) as u32;
            }
        }
        (current_est.saturating_mul(70) / 100).clamp(120_000, 750_000)
    }

    /// [Fixes #4024] 为超出上下文硬上限的 `/compact` 压缩摘要请求做渐进式载荷裁剪（Protocol-Agnostic Canonical IR）。
    ///
    /// 按破坏性从小到大分阶段削减：
    /// 1. 剥离历史 `thought` / `thoughtSignature`（Gemini 目标保留 `functionCall` 哨兵签名，合并相邻同角色轮次；
    ///    仅当实际剥离了思考块时同步移除 `thinkingConfig`）；
    /// 2. 剥离非末尾轮次残余的 `inlineData` 媒体与 `functionResponse.parts`（只写 metadata 注释，不插非法 `text` part）；
    /// 3. 按安全 `user` 轮次边界（不拆断 `functionCall` <-> `functionResponse` 配对）从头部淘汰最旧对话；
    /// 4. 极端兜底：对仍超标的超长单条文本 / 工具输出执行首尾保留的 UTF-8 安全中间截断。
    ///
    /// 若载荷体积未超出 `target_tokens` 或无法继续压缩，返回 `false`；成功缩减体积返回 `true`。
    pub fn compact_gemini_payload_to_budget(body: &mut Value, target_tokens: u32) -> bool {
        let initial_tokens = crate::proxy::pipeline::estimate_tokens(body);
        if initial_tokens <= target_tokens {
            return false;
        }

        let target_tokens = target_tokens.max(4_000);
        let is_claude_target = body
            .get("model")
            .and_then(Value::as_str)
            .map_or(false, |m| m.to_ascii_lowercase().contains("claude"));

        // Stage 1: 剥离历史思考块与签名（摘要无需历史 CoT）
        {
            let root = if body.get("request").is_some() {
                body.get_mut("request").unwrap()
            } else {
                &mut *body
            };
            let mut stripped = 0usize;
            if let Some(contents) = root.get_mut("contents").and_then(Value::as_array_mut) {
                for content in contents.iter_mut() {
                    if let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) {
                        let before_parts = parts.len();
                        parts.retain(|p| p.get("thought").and_then(Value::as_bool) != Some(true));
                        stripped += before_parts.saturating_sub(parts.len());
                        for part in parts.iter_mut() {
                            if let Some(obj) = part.as_object_mut() {
                                let has_fc = obj.contains_key("functionCall")
                                    || obj.contains_key("function_call");
                                for key in ["thoughtSignature", "thought_signature"] {
                                    let is_sentinel = obj
                                        .get(key)
                                        .and_then(Value::as_str)
                                        .map(crate::proxy::thinking_store::is_sentinel_signature)
                                        .unwrap_or(false);
                                    if !is_sentinel && obj.remove(key).is_some() {
                                        stripped += 1;
                                    }
                                }
                                if !is_claude_target
                                    && has_fc
                                    && !obj.contains_key("thoughtSignature")
                                    && !obj.contains_key("thought_signature")
                                {
                                    obj.insert(
                                        "thoughtSignature".to_string(),
                                        json!(crate::proxy::thinking_store::SENTINEL_SIGNATURE),
                                    );
                                }
                            }
                        }
                    }
                }
                let last_idx = contents.len().saturating_sub(1);
                let mut idx = 0usize;
                contents.retain(|c| {
                    let keep = idx == last_idx
                        || c.get("parts")
                            .and_then(Value::as_array)
                            .map_or(true, |p| !p.is_empty());
                    idx += 1;
                    keep
                });

                // 删除空 model 轮次后，合并可能产生的相邻同角色轮次，保持 Gemini 角色交替合法
                let mut merged: Vec<Value> = Vec::with_capacity(contents.len());
                for mut turn in contents.drain(..) {
                    let cur_role = turn
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let prev_same = merged
                        .last()
                        .and_then(|p| p.get("role"))
                        .and_then(Value::as_str)
                        == Some(cur_role.as_str())
                        && !cur_role.is_empty();
                    if prev_same {
                        if let Some(new_parts) = turn.get_mut("parts").and_then(Value::as_array_mut)
                        {
                            if let Some(prev_parts) = merged
                                .last_mut()
                                .and_then(|p| p.get_mut("parts"))
                                .and_then(Value::as_array_mut)
                            {
                                prev_parts.append(new_parts);
                            }
                        }
                    } else {
                        merged.push(turn);
                    }
                }
                *contents = merged;
            }
            if let Some(contents) = root.get("contents").and_then(Value::as_array) {
                if stripped > 0
                    || contents.iter().any(|c| {
                        c.get("role").and_then(Value::as_str) == Some("model")
                            && c.get("parts").and_then(Value::as_array).map_or(false, |p| {
                                !p.iter().any(|pt| {
                                    pt.get("thought").and_then(Value::as_bool) == Some(true)
                                })
                            })
                    })
                {
                    if let Some(gc) = root
                        .get_mut("generationConfig")
                        .and_then(Value::as_object_mut)
                    {
                        gc.remove("thinkingConfig");
                    }
                }
            }
        }

        if crate::proxy::pipeline::estimate_tokens(body) <= target_tokens {
            return crate::proxy::pipeline::estimate_tokens(body) < initial_tokens;
        }

        // Stage 2: 清理历史非末尾轮次的内联媒体 (`inlineData` / `functionResponse.parts`)
        {
            let root = if body.get("request").is_some() {
                body.get_mut("request").unwrap()
            } else {
                &mut *body
            };
            if let Some(contents) = root.get_mut("contents").and_then(Value::as_array_mut) {
                let cutoff = contents.len().saturating_sub(1);
                for (idx, content) in contents.iter_mut().enumerate() {
                    if let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) {
                        for part in parts.iter_mut() {
                            if idx < cutoff
                                && (part.get("inlineData").is_some()
                                    || part.get("inline_data").is_some())
                            {
                                *part = json!({
                                    "text": "[omitted inline media during context compaction]"
                                });
                                continue;
                            }
                            for fr_key in ["functionResponse", "function_response"] {
                                if let Some(fr_obj) =
                                    part.get_mut(fr_key).and_then(Value::as_object_mut)
                                {
                                    let removed_count = fr_obj
                                        .get_mut("parts")
                                        .and_then(Value::as_array_mut)
                                        .map(|fr_parts| {
                                            let before = fr_parts.len();
                                            fr_parts.retain(|fp| {
                                                fp.get("inlineData").is_none()
                                                    && fp.get("inline_data").is_none()
                                            });
                                            before.saturating_sub(fr_parts.len())
                                        })
                                        .unwrap_or(0);
                                    if fr_obj
                                        .get("parts")
                                        .and_then(Value::as_array)
                                        .is_some_and(|a| a.is_empty())
                                    {
                                        fr_obj.remove("parts");
                                    }
                                    if removed_count > 0 {
                                        let existing_resp = fr_obj.remove("response");
                                        let mut resp_map = match existing_resp {
                                            Some(Value::Object(map)) => map,
                                            Some(other) => {
                                                let mut map = serde_json::Map::new();
                                                map.insert("output".to_string(), other);
                                                map
                                            }
                                            None => serde_json::Map::new(),
                                        };
                                        resp_map.insert(
                                            "_omitted_multimodal_parts".to_string(),
                                            json!(removed_count),
                                        );
                                        fr_obj.insert(
                                            "response".to_string(),
                                            Value::Object(resp_map),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let after_media_tokens = crate::proxy::pipeline::estimate_tokens(body);
        if after_media_tokens <= target_tokens {
            return after_media_tokens < initial_tokens;
        }

        // Stage 3: 按安全 user 边界裁剪最旧对话轮次（始终保留末尾摘要指令轮次与有效函数配对）
        {
            let non_contents_overhead = {
                let root = body.get("request").unwrap_or(body);
                let mut shell = root.clone();
                if let Some(obj) = shell.as_object_mut() {
                    obj.remove("contents");
                }
                crate::proxy::pipeline::estimate_tokens(&shell)
            };

            let root = if body.get("request").is_some() {
                body.get_mut("request").unwrap()
            } else {
                &mut *body
            };
            if let Some(contents) = root.get_mut("contents").and_then(Value::as_array_mut) {
                if contents.len() > 1 {
                    let turn_tokens: Vec<u32> = contents
                        .iter()
                        .map(crate::proxy::pipeline::PipelineTokenEstimator::estimate_gemini_content_tokens)
                        .collect();

                    let turn_is_clean_user = |c: &Value| -> bool {
                        let role = c.get("role").and_then(Value::as_str).unwrap_or("");
                        if role != "user" {
                            return false;
                        }
                        !c.get("parts")
                            .and_then(Value::as_array)
                            .map_or(false, |parts| {
                                parts.iter().any(|p| {
                                    p.get("functionResponse").is_some()
                                        || p.get("function_response").is_some()
                                })
                            })
                    };

                    // 所有安全的切分起点（含 index 0 和最后一个安全边界）
                    let mut suffix_remaining: u32 = turn_tokens.iter().sum();
                    let total_with_overhead =
                        non_contents_overhead.saturating_add(suffix_remaining);
                    if total_with_overhead > target_tokens {
                        let mut drop_until: Option<usize> = None;
                        let mut running_remaining = suffix_remaining;
                        for (idx, t_cost) in turn_tokens.iter().enumerate() {
                            if idx > 0 && turn_is_clean_user(&contents[idx]) {
                                if non_contents_overhead.saturating_add(running_remaining)
                                    <= target_tokens
                                {
                                    drop_until = Some(idx);
                                    break;
                                }
                                // 即便还未低于 target_tokens，也记录最后一个安全边界以便至少卸下历史前段
                                drop_until = Some(idx);
                            }
                            running_remaining = running_remaining.saturating_sub(*t_cost);
                            if idx + 1 >= contents.len() {
                                break;
                            }
                        }

                        if let Some(cut) = drop_until.filter(|&c| c > 0 && c < contents.len()) {
                            contents.drain(0..cut);
                            if let Some(parts) =
                                contents[0].get_mut("parts").and_then(Value::as_array_mut)
                            {
                                const TRUNCATION_NOTE: &str =
                                    "[Note: Earlier conversation turns were truncated to fit within the context compaction limit.]";
                                if let Some(first_text) = parts
                                    .first()
                                    .and_then(|p| p.get("text"))
                                    .and_then(Value::as_str)
                                    .map(|s| s.to_string())
                                {
                                    parts[0]["text"] = Value::String(format!(
                                        "{}\n\n{}",
                                        TRUNCATION_NOTE, first_text
                                    ));
                                } else {
                                    parts.insert(0, json!({ "text": TRUNCATION_NOTE }));
                                }
                            }
                            suffix_remaining = turn_tokens[cut..].iter().sum();
                            let _ = suffix_remaining;
                        }
                    }
                }
            }
        }

        if crate::proxy::pipeline::estimate_tokens(body) <= target_tokens {
            return crate::proxy::pipeline::estimate_tokens(body) < initial_tokens;
        }

        // Stage 4: 极端兜底（单轮或末尾超大工具输出/转录块导致仍超标）：
        // 先裁剪较早轮次大文本，若仍超标再对最后轮次超大文本做首尾保留的中间截断。
        for max_chars in [48_000usize, 16_000, 6_000, 2_000] {
            if crate::proxy::pipeline::estimate_tokens(body) <= target_tokens {
                break;
            }
            // 第一小轮仅截断非末尾轮次，第二小轮才截断末尾轮次
            for include_last in [false, true] {
                {
                    let root = if body.get("request").is_some() {
                        body.get_mut("request").unwrap()
                    } else {
                        &mut *body
                    };
                    if let Some(contents) = root.get_mut("contents").and_then(Value::as_array_mut) {
                        let len = contents.len();
                        let limit = if include_last {
                            len
                        } else {
                            len.saturating_sub(1)
                        };
                        for content in contents.iter_mut().take(limit) {
                            Self::truncate_oversized_strings_in_turn(content, max_chars);
                        }
                    }
                }
                if crate::proxy::pipeline::estimate_tokens(body) <= target_tokens {
                    break;
                }
            }
        }

        crate::proxy::pipeline::estimate_tokens(body) < initial_tokens
    }

    fn middle_truncate_text_utf8(s: &str, max_chars: usize) -> String {
        let total_chars = s.chars().count();
        if total_chars <= max_chars || max_chars < 64 {
            return s.to_string();
        }
        let marker = "\n\n... [truncated during context compaction to fit token limit] ...\n\n";
        let budget = max_chars.saturating_sub(marker.len());
        let head_chars = (budget * 2) / 5;
        let tail_chars = budget.saturating_sub(head_chars);

        let head: String = s.chars().take(head_chars).collect();
        let tail: String = s
            .chars()
            .skip(total_chars.saturating_sub(tail_chars))
            .collect();
        format!("{}{}{}", head, marker, tail)
    }

    fn truncate_oversized_strings_in_turn(turn: &mut Value, max_chars: usize) {
        let Some(parts) = turn.get_mut("parts").and_then(Value::as_array_mut) else {
            return;
        };
        for part in parts.iter_mut() {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if text.chars().count() > max_chars {
                    part["text"] = Value::String(Self::middle_truncate_text_utf8(text, max_chars));
                }
            }
            for fr_key in ["functionResponse", "function_response"] {
                if let Some(resp) = part
                    .get_mut(fr_key)
                    .and_then(|fr| fr.get_mut("response"))
                    .and_then(Value::as_object_mut)
                {
                    for (_, val) in resp.iter_mut() {
                        if let Some(s) = val.as_str() {
                            if s.chars().count() > max_chars {
                                *val = Value::String(Self::middle_truncate_text_utf8(s, max_chars));
                            }
                        }
                    }
                }
            }
        }
    }

    /// 剥离遗留思考块的前缀标记 (**Thinking**)
    fn strip_thinking_prefix(text: &str) -> String {
        let trimmed = text.trim_start();
        if let Some(rest) = trimmed.strip_prefix("**Thinking**") {
            let rest = rest.trim_start_matches(':');
            rest.trim_start_matches(|c| c == '\r' || c == '\n' || c == ' ' || c == '\t')
                .to_string()
        } else {
            text.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_try_degrade_thinking_budget() {
        // Case 1: thinkingBudget == -1 in request envelope -> 降级为 4000
        let mut body1 = json!({
            "model": "gemini-3.8-flash",
            "request": {
                "generationConfig": {
                    "thinkingConfig": {
                        "includeThoughts": true,
                        "thinkingBudget": -1
                    }
                }
            }
        });
        assert!(InboundThinkingPipeline::try_degrade_thinking_budget(
            &mut body1
        ));
        assert_eq!(
            body1["request"]["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            4000
        );

        // Case 2: thinkingBudget > 4000 (例如 10000) -> 降级为 4000
        let mut body2 = json!({
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 10000
                }
            }
        });
        assert!(InboundThinkingPipeline::try_degrade_thinking_budget(
            &mut body2
        ));
        assert_eq!(
            body2["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            4000
        );

        // Case 3: thinkingBudget <= 4000 (例如 2048) -> 不变，返回 false
        let mut body3 = json!({
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 2048
                }
            }
        });
        assert!(!InboundThinkingPipeline::try_degrade_thinking_budget(
            &mut body3
        ));
        assert_eq!(
            body3["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            2048
        );

        // Case 4: 仅 includeThoughts: true，无具体预算约束 -> 注入 4000
        let mut body4 = json!({
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true
                }
            }
        });
        assert!(InboundThinkingPipeline::try_degrade_thinking_budget(
            &mut body4
        ));
        assert_eq!(
            body4["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            4000
        );

        // Case 5: thinkingLevel == "HIGH" -> 降级为 "MEDIUM"
        let mut body5 = json!({
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingLevel": "HIGH"
                }
            }
        });
        assert!(InboundThinkingPipeline::try_degrade_thinking_budget(
            &mut body5
        ));
        assert_eq!(
            body5["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MEDIUM"
        );

        // Case 6: 模型名含 -high -> 降级为 -medium
        let mut body6 = json!({
            "model": "gemini-3.8-flash-high",
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 4000
                }
            }
        });
        assert!(InboundThinkingPipeline::try_degrade_thinking_budget(
            &mut body6
        ));
        assert_eq!(body6["model"], "gemini-3.8-flash-medium");

        // Case 7: thinkingLevel == 100 / "XHIGH" 且 -xhigh 模型 -> 降级为 "HIGH" 与 -high
        let mut body7 = json!({
            "model": "gemini-4-hydrogen-xhigh",
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingLevel": 100
                }
            }
        });
        assert!(InboundThinkingPipeline::try_degrade_thinking_budget(
            &mut body7
        ));
        assert_eq!(body7["model"], "gemini-4-hydrogen-high");
        assert_eq!(
            body7["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
    }

    #[test]
    fn test_try_clamp_thinking_level() {
        // 1. 官方 -xhigh 扩展档 100 -> "HIGH"，模型降为 -high（与普通 High 请求一致）
        let mut body = json!({
            "model": "gemini-4-hydrogen-xhigh",
            "generationConfig": {
                "maxOutputTokens": 65536,
                "thinkingConfig": { "includeThoughts": true, "thinkingLevel": 100 }
            }
        });
        assert!(InboundThinkingPipeline::try_clamp_thinking_level(&mut body));
        assert_eq!(body["model"], "gemini-4-hydrogen-high");
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 65536);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );

        // 2. 字符串 "XHIGH" + request 嵌套 + tiered 变体
        let mut nested = json!({
            "request": {
                "model": "gemini-4-hydrogen-tiered-xhigh",
                "generationConfig": { "thinkingConfig": { "thinkingLevel": "XHIGH" } }
            }
        });
        assert!(InboundThinkingPipeline::try_clamp_thinking_level(
            &mut nested
        ));
        assert_eq!(nested["request"]["model"], "gemini-4-hydrogen-tiered-high");
        assert_eq!(
            nested["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );

        // 3. 已是 HIGH：不是扩展档，返回 false 且模型名不动（不会把无关 400 变成重试循环）
        let mut high = json!({
            "model": "gemini-4-hydrogen-xhigh",
            "generationConfig": { "thinkingConfig": { "thinkingLevel": "HIGH" } }
        });
        assert!(!InboundThinkingPipeline::try_clamp_thinking_level(
            &mut high
        ));
        assert_eq!(high["model"], "gemini-4-hydrogen-xhigh");
        assert_eq!(
            high["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );

        // 4. 标准档 3 / 预算通道均不动
        let mut three = json!({
            "generationConfig": { "thinkingConfig": { "thinkingLevel": 3 } }
        });
        assert!(!InboundThinkingPipeline::try_clamp_thinking_level(
            &mut three
        ));
        assert_eq!(
            three["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            3
        );
        let mut budget = json!({
            "generationConfig": { "thinkingConfig": { "thinkingBudget": 24576 } }
        });
        assert!(!InboundThinkingPipeline::try_clamp_thinking_level(
            &mut budget
        ));
        assert_eq!(
            budget["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            24576
        );

        // 5. 幂等：钳制后再调用返回 false
        assert!(!InboundThinkingPipeline::try_clamp_thinking_level(
            &mut body
        ));
    }

    #[test]
    fn test_preserves_process_commentary_alongside_tool_call() {
        let mut contents = vec![json!({
            "role": "model",
            "parts": [
                { "text": "正在检查网关与后端的连接配置。" },
                {
                    "functionCall": {
                        "name": "inspect_case",
                        "args": { "case": "case_1" }
                    }
                }
            ]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "gemini-2.5-pro",
            true,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        // 官方 HAR 确认：Gemini model 轮绝不凭空注入占位思考块，
        // 普通进度文本（过程注释）与工具调用均完整保留，顺序不变。
        // thought × functionCall 在官方报文中共现 0 次，不该注入哨兵。
        assert_eq!(
            parts.len(),
            2,
            "commentary + functionCall, no injected thought block"
        );
        assert_eq!(parts[0]["text"], "正在检查网关与后端的连接配置。");
        assert!(parts[1].get("functionCall").is_some());
    }

    #[test]
    fn test_preserves_multiple_plain_text_parts_intact() {
        let mut contents = vec![json!({
            "role": "model",
            "parts": [
                { "text": "第一阶段：检查概览。" },
                { "text": "第二阶段：深入诊断。" },
                {
                    "functionCall": {
                        "name": "run_check",
                        "args": {}
                    }
                }
            ]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "gemini-2.5-pro",
            false,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0]["text"], "第一阶段：检查概览。");
        assert_eq!(parts[1]["text"], "第二阶段：深入诊断。");
        assert!(parts[2].get("functionCall").is_some());
    }

    #[test]
    fn test_heals_legacy_thinking_prefix_without_corrupting_prose() {
        let mut contents = vec![json!({
            "role": "model",
            "parts": [
                { "text": "**Thinking**\n\n分析了案例数据，准备调用工具。" },
                { "text": "正在执行检查。" },
                {
                    "functionCall": {
                        "name": "inspect",
                        "args": {}
                    }
                }
            ]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "claude-sonnet-4-6",
            true,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        // 新规则：无签名思考块被丢弃，仅保留可见正文与工具调用
        assert!(parts.iter().all(|p| p.get("thought").is_none()));
        assert_eq!(parts[0]["text"], "正在执行检查。");
        assert!(parts[1].get("functionCall").is_some());
    }

    #[test]
    fn test_claude_model_packages_signature_for_google_vertex() {
        let raw_claude_sig = "Eu8CCpIBCBIQAhgCKkAtARbmpPNxYxc/Yz+mpbWJOqMo9c9RF4ESxACD0e/d6SZTpwmbrf9gPP/XMGZ9+kBkTMBfdK7ICuVonHJuu1AcMg9jbGF1ZGUtb3B1cy00LTY4AEIIdGhpbmtpbmdaDDg4NDM1NDkxOTA1MnIQLmWKBlED8AVhXRwj5Lb+PogBAagBosG91QawAQISDFXhwclEQyYNjsDteRoMuuu1Y/dUbn7sPe5OIjBoGvxrSlIgU78kwl701wfF0Rj0BCaCpE6a+KRGaB5pO2vL3ox4+yqum5a8o7mQ8+kqiQFDBTvaDITieiRVrkA8EKBUrpV0rLDyEcL7iQnAMsdQOk31ZKDeBddhEVX+Tb7Qs9mNWXNW9cbrs82iea09O+j2IMs0ibbWXPHB20IlkhVc5q9MmKBYgeQSTzKz+8Tgf7EDd78lkYieVk6GHqQaNiWD1Sl+RO0mIDGwURmOON6Fyw6WkCh/WSF+ORgB";
        let expected_google_vertex_sig = "RXU4Q0NwSUJDQklRQWhnQ0trQXRBUmJtcFBOeFl4Yy9ZeittcGJXSk9xTW85YzlSRjRFU3hBQ0QwZS9kNlNaVHB3bWJyZjlnUFAvWE1HWjkra0JrVE1CZmRLN0lDdVZvbkhKdXUxQWNNZzlqYkdGMVpHVXRiM0IxY3kwMExUWTRBRUlJZEdocGJtdHBibWRhRERnNE5ETTFORGt4T1RBMU1uSVFMbVdLQmxFRDhBVmhYUndqNUxiK1BvZ0JBYWdCb3NHOTFRYXdBUUlTREZYaHdjbEVReVlOanNEdGVSb011dXUxWS9kVWJuN3NQZTVPSWpCb0d2eHJTbElnVTc4a3dsNzAxd2ZGMFJqMEJDYUNwRTZhK0tSR2FCNXBPMnZMM294NCt5cXVtNWE4bzdtUTgra3FpUUZEQlR2YURJVGllaVJWcmtBOEVLQlVycFYwckxEeUVjTDdpUW5BTXNkUU9rMzFaS0RlQmRkaEVWWCtUYjdRczltTldYTlc5Y2JyczgyaWVhMDlPK2oySU1zMGliYldYUEhCMjBJbGtoVmM1cTlNbUtCWWdlUVNUekt6KzhUZ2Y3RURkNzhsa1lpZVZrNkdIcVFhTmlXRDFTbCtSTzBtSURHd1VSbU9PTjZGeXc2V2tDaC9XU0YrT1JnQg==";

        let mut contents = vec![json!({
            "role": "model",
            "parts": [
                {
                    "text": "Let me think about this.",
                    "thought": true,
                    "thoughtSignature": raw_claude_sig
                },
                {
                    "text": "Here is the response."
                }
            ]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "claude-opus-4-6-thinking",
            true,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["thought"], true);
        assert!(parts[0].get("thoughtSignature").is_none());
        assert_eq!(parts[1]["text"], "Here is the response.");
        assert_eq!(parts[1]["thoughtSignature"], expected_google_vertex_sig);
    }

    #[test]
    fn test_claude_model_from_openai_protocol_packages_signature() {
        let raw_claude_sig = "Eu8CCpIBCBIQAhgCKkAtARbmpPNxYxc/Yz+mpbWJOqMo9c9RF4ESxACD0e/d6SZTpwmbrf9gPP/XMGZ9+kBkTMBfdK7ICuVonHJuu1AcMg9jbGF1ZGUtb3B1cy00LTY4AEIIdGhpbmtpbmdaDDg4NDM1NDkxOTA1MnIQLmWKBlED8AVhXRwj5Lb+PogBAagBosG91QawAQISDFXhwclEQyYNjsDteRoMuuu1Y/dUbn7sPe5OIjBoGvxrSlIgU78kwl701wfF0Rj0BCaCpE6a+KRGaB5pO2vL3ox4+yqum5a8o7mQ8+kqiQFDBTvaDITieiRVrkA8EKBUrpV0rLDyEcL7iQnAMsdQOk31ZKDeBddhEVX+Tb7Qs9mNWXNW9cbrs82iea09O+j2IMs0ibbWXPHB20IlkhVc5q9MmKBYgeQSTzKz+8Tgf7EDd78lkYieVk6GHqQaNiWD1Sl+RO0mIDGwURmOON6Fyw6WkCh/WSF+ORgB";
        let expected_google_vertex_sig = "RXU4Q0NwSUJDQklRQWhnQ0trQXRBUmJtcFBOeFl4Yy9ZeittcGJXSk9xTW85YzlSRjRFU3hBQ0QwZS9kNlNaVHB3bWJyZjlnUFAvWE1HWjkra0JrVE1CZmRLN0lDdVZvbkhKdXUxQWNNZzlqYkdGMVpHVXRiM0IxY3kwMExUWTRBRUlJZEdocGJtdHBibWRhRERnNE5ETTFORGt4T1RBMU1uSVFMbVdLQmxFRDhBVmhYUndqNUxiK1BvZ0JBYWdCb3NHOTFRYXdBUUlTREZYaHdjbEVReVlOanNEdGVSb011dXUxWS9kVWJuN3NQZTVPSWpCb0d2eHJTbElnVTc4a3dsNzAxd2ZGMFJqMEJDYUNwRTZhK0tSR2FCNXBPMnZMM294NCt5cXVtNWE4bzdtUTgra3FpUUZEQlR2YURJVGllaVJWcmtBOEVLQlVycFYwckxEeUVjTDdpUW5BTXNkUU9rMzFaS0RlQmRkaEVWWCtUYjdRczltTldYTlc5Y2JyczgyaWVhMDlPK2oySU1zMGliYldYUEhCMjBJbGtoVmM1cTlNbUtCWWdlUVNUekt6KzhUZ2Y3RURkNzhsa1lpZVZrNkdIcVFhTmlXRDFTbCtSTzBtSURHd1VSbU9PTjZGeXc2V2tDaC9XU0YrT1JnQg==";

        let mut contents = vec![json!({
            "role": "model",
            "parts": [
                {
                    "text": "Thinking process",
                    "thought": true,
                    "thoughtSignature": raw_claude_sig
                },
                {
                    "text": "Answer from OpenAI gateway"
                }
            ]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "claude-sonnet-4-6",
            true,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["thought"], true);
        assert!(parts[0].get("thoughtSignature").is_none());
        assert_eq!(parts[1]["text"], "Answer from OpenAI gateway");
        assert_eq!(parts[1]["thoughtSignature"], expected_google_vertex_sig);
    }

    #[test]
    fn test_gemini_native_signature_preserved_without_double_encoding() {
        let gemini_sig = "EudDCuRDAWkUfRO9pMXsHitwdfey4TDAgCv1WzzMfBXVamvaqJ01BJPawr58";

        let mut contents = vec![json!({
            "role": "model",
            "parts": [
                {
                    "text": "Gemini thinking",
                    "thought": true,
                },
                {
                    "thoughtSignature": gemini_sig,
                    "functionCall": {
                        "name": "bash",
                        "args": { "command": "ls" }
                    }
                }
            ]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "gemini-3.8-flash-high",
            true,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        assert_eq!(parts.len(), 1);
        assert!(parts[0].get("functionCall").is_some());
        assert!(parts[0].get("thought").is_none());
        assert_eq!(parts[0]["thoughtSignature"], gemini_sig);
    }

    #[test]
    fn test_inbound_pipeline_intercepts_foreign_claude_signature_for_gemini() {
        let foreign_claude_sig = "3mgp11XmVXq9InniGA4VAKd7c97NqFw+dWZt79Uz/w9znho88gSM76jv2bZmir7wI86Ixpha7eWdGuznAot4PNbe3+V9bgMTIEyUarn4MLAiiFVb830ZlM+H5ukQwXdD2Zv8nUSmmZTYinpLPGha8TORZAfpU1FJEvwyECel5+W7kc9kpTWrd8DqRNBTOz5EDtvoatiZgKv5SqInhGXK74SJ+PRIC6fNXvYG082HR6TsVxvVYaerz8A40rloIVTxRNK43h3Ecs1boxY4PZqBT8Yhl2qn/iZ+4Xt7FNkI0DAuS9iK0HYKMC4yw0OqKx/LeU+WFZlyc6hGm1BkzLY6yG97MH7kmJ0OPlBWgWFaTeL/uXuGJX6QkKObXN+phoq+kkF2vdFt/mdJMbdgfmSCVQ9037hGBhOHm0zN50KLkp1SxuAY1oWc+lDcI4ufWoyn";

        let mut contents = vec![json!({
            "role": "model",
            "parts": [
                {
                    "text": "Cross-model thinking from Claude",
                    "thought": true,
                    "thoughtSignature": foreign_claude_sig
                },
                {
                    "thoughtSignature": foreign_claude_sig,
                    "functionCall": {
                        "name": "bash",
                        "args": { "command": "ls" }
                    }
                }
            ]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "gemini-3.7-flash-high",
            true,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        assert_eq!(parts.len(), 1);
        assert!(parts[0].get("functionCall").is_some());
        assert!(parts[0].get("thought").is_none());
        assert_eq!(
            parts[0]["thoughtSignature"],
            crate::proxy::thinking_store::SENTINEL_SIGNATURE,
            "Foreign Claude signature stripped, gatekeeper injects sentinel signature for Gemini"
        );
    }

    #[test]
    fn test_inbound_pipeline_intercepts_foreign_gemini_signature_for_claude() {
        // 模拟 Gemini 原生签名
        let foreign_gemini_sig =
            "Ep4KCpsKAWkUfRMa5ZYMDdlPjxrQTLzVZ6MZeopI88888888888888888888888888888888";

        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{ "text": "hello" }]
            }),
            json!({
                "role": "model",
                "parts": [
                    {
                        "text": "The input is a Chinese greeting...",
                        "thought": true,
                        "thoughtSignature": foreign_gemini_sig
                    },
                    {
                        "text": "Hello! How can I help you today?"
                    }
                ]
            }),
            json!({
                "role": "user",
                "parts": [{ "text": "continue" }]
            }),
        ];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "claude-opus-4-6-thinking",
            true,
            None,
            false,
        );

        let model_parts = contents[1]["parts"].as_array().expect("parts array");
        // 新规则：无签名思考块在出站前丢弃，只保留可见正文
        assert!(
            model_parts
                .iter()
                .all(|p| p.get("thought").and_then(|v| v.as_bool()) != Some(true)),
            "无签名思考块必须被丢弃"
        );
        let has_gemini_sig = model_parts.iter().any(|p| {
            p.get("thoughtSignature").and_then(|v| v.as_str()) == Some(foreign_gemini_sig)
                || p.get("thought_signature").and_then(|v| v.as_str()) == Some(foreign_gemini_sig)
        });
        assert!(
            !has_gemini_sig,
            "Foreign Gemini signature must not stay on a Claude turn"
        );
    }

    #[test]
    fn test_inbound_pipeline_lifts_multimodal_images_from_function_response() {
        let fake_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let mut contents = vec![json!({
            "role": "user",
            "parts": [{
                "functionResponse": {
                    "name": "take_screenshot",
                    "response": {
                        "output": format!("Screenshot result: ![view](data:image/png;base64,{}) done.", fake_b64)
                    }
                }
            }]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "gemini-2.5-flash",
            false,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        assert_eq!(
            parts.len(),
            2,
            "Should have functionResponse and lifted inlineData"
        );
        assert!(parts[0].get("functionResponse").is_some());
        assert!(parts[1].get("inlineData").is_some());

        assert_eq!(parts[1]["inlineData"]["mimeType"], "image/png");
        assert_eq!(parts[1]["inlineData"]["data"], fake_b64);

        let output_text = parts[0]["functionResponse"]["response"]["output"]
            .as_str()
            .unwrap();
        assert!(!output_text.contains(fake_b64));
        assert!(output_text.contains("[Image: forwarded to visual input (image/png)]"));
    }

    #[test]
    fn test_inbound_pipeline_never_lifts_images_from_terminal_tools() {
        let fake_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let mut contents = vec![json!({
            "role": "user",
            "parts": [{
                "functionResponse": {
                    "name": "run_command",
                    "response": {
                        "output": format!("image_url prefix: data:image/png;base64,{} len: 100", fake_b64)
                    }
                }
            }]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "gemini-2.5-flash",
            false,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        assert_eq!(
            parts.len(),
            1,
            "Terminal command output must remain 100% text without lifting inlineData"
        );
        assert!(parts[0].get("functionResponse").is_some());
        let output_text = parts[0]["functionResponse"]["response"]["output"]
            .as_str()
            .unwrap();
        assert!(
            output_text.contains(fake_b64),
            "Terminal command output must be 100% transparent and untainted"
        );
    }

    #[test]
    fn test_inbound_pipeline_empty_tool_result_sanitizes_to_default_output() {
        let mut contents = vec![json!({
            "role": "user",
            "parts": [{
                "functionResponse": {
                    "name": "edit_file",
                    "response": {
                        "output": "   "
                    }
                }
            }]
        })];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "claude-sonnet-4-6",
            false,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        let output_text = parts[0]["functionResponse"]["response"]["output"]
            .as_str()
            .unwrap();
        assert_eq!(output_text, "Command executed successfully.");
    }

    #[test]
    fn test_extract_client_thinking_switch_coverage() {
        // 1. 显式关闭 (一票否决)
        assert_eq!(
            extract_client_thinking_switch(Some("disabled"), None, None),
            ClientThinkingSwitch::Disabled
        );
        assert_eq!(
            extract_client_thinking_switch(Some("off"), None, None),
            ClientThinkingSwitch::Disabled
        );
        assert_eq!(
            extract_client_thinking_switch(None, Some(0), None),
            ClientThinkingSwitch::Disabled
        );
        assert_eq!(
            extract_client_thinking_switch(None, None, Some("none")),
            ClientThinkingSwitch::Disabled
        );
        assert_eq!(
            extract_client_thinking_switch(None, None, Some("off")),
            ClientThinkingSwitch::Disabled
        );

        // 2. 显式开启
        assert_eq!(
            extract_client_thinking_switch(Some("enabled"), None, None),
            ClientThinkingSwitch::Enabled
        );
        // Anthropic 自适应思考：adaptive 视同开启（而非缺省）
        assert_eq!(
            extract_client_thinking_switch(Some("adaptive"), None, None),
            ClientThinkingSwitch::Enabled
        );
        assert_eq!(
            extract_client_thinking_switch(Some("ADAPTIVE"), None, Some("high")),
            ClientThinkingSwitch::Enabled
        );
        assert_eq!(
            extract_client_thinking_switch(None, Some(1024), None),
            ClientThinkingSwitch::Enabled
        );
        assert_eq!(
            extract_client_thinking_switch(None, None, Some("low")),
            ClientThinkingSwitch::Enabled
        );
        assert_eq!(
            extract_client_thinking_switch(None, None, Some("high")),
            ClientThinkingSwitch::Enabled
        );

        // 3. 缺省（开关缺省就是默认开）
        assert_eq!(
            extract_client_thinking_switch(None, None, None),
            ClientThinkingSwitch::Default
        );
        assert_eq!(
            extract_client_thinking_switch(Some("default"), None, None),
            ClientThinkingSwitch::Default
        );
        assert_eq!(
            extract_client_thinking_switch(None, None, Some("default")),
            ClientThinkingSwitch::Default
        );
    }

    #[test]
    fn test_configure_inbound_thinking_gateway_level_routing() {
        use crate::proxy::config::{
            update_thinking_budget_config, ThinkingBudgetConfig, ThinkingControlSource,
        };

        // 客户端直控模式已下线：无论 client_switch 传入什么，传输通道与等级
        // 都只能由官方模型结构体 + 路由层决定。
        let mut config = ThinkingBudgetConfig::default();
        config.control_source = ThinkingControlSource::Gateway;
        update_thinking_budget_config(config);

        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                crate::proxy::config::update_thinking_budget_config(ThinkingBudgetConfig::default());
            }
        }
        let _guard = ResetGuard;

        // 1. 缺省：官方 tiered=3 → thinkingLevel HIGH，绝无 thinkingBudget
        let mut gc2 = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-tiered",
            &mut gc2,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        let tc2 = gc2.get("thinkingConfig").unwrap().as_object().unwrap();
        assert_eq!(tc2.get("includeThoughts"), Some(&json!(true)));
        assert_eq!(tc2.get("thinkingLevel"), Some(&json!("HIGH")));
        assert!(tc2.get("thinkingBudget").is_none());

        // 2. 显式等级：thinkingLevel=LOW，绝无 thinkingBudget，必须带上 includeThoughts: true
        let mut gc3 = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-tiered",
            &mut gc3,
            ClientThinkingSwitch::Default,
            Some("low"),
            None,
            None,
        );
        let tc3 = gc3.get("thinkingConfig").unwrap().as_object().unwrap();
        assert_eq!(tc3.get("includeThoughts"), Some(&json!(true)));
        assert_eq!(tc3.get("thinkingLevel"), Some(&json!("LOW")));
        assert!(tc3.get("thinkingBudget").is_none());

        // 2.1 非标准 effort 不再原样透传：等级以官方结构体为准（tiered=3 → HIGH）
        let mut gc3_custom = json!({});
        let budget_custom_res = InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-tiered",
            &mut gc3_custom,
            ClientThinkingSwitch::Default,
            Some("custom_ultra_level"),
            None,
            None,
        );
        let tc3_custom = gc3_custom
            .get("thinkingConfig")
            .unwrap()
            .as_object()
            .unwrap();
        assert_eq!(tc3_custom.get("includeThoughts"), Some(&json!(true)));
        assert_eq!(tc3_custom.get("thinkingLevel"), Some(&json!("HIGH")));
        assert!(
            tc3_custom.get("thinkingBudget").is_none(),
            "等级通道模型必须严格不携带 thinkingBudget"
        );
        assert!(budget_custom_res.is_none());

        // 3. 等级通道模型：客户端预算被忽略（等级优先），仍发官方等级
        let mut gc4 = json!({});
        let budget_res = InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-tiered",
            &mut gc4,
            ClientThinkingSwitch::Enabled,
            None,
            Some(8192),
            None,
        );
        let tc4 = gc4.get("thinkingConfig").unwrap().as_object().unwrap();
        assert_eq!(tc4.get("includeThoughts"), Some(&json!(true)));
        assert_eq!(tc4.get("thinkingLevel"), Some(&json!("HIGH")));
        assert!(
            tc4.get("thinkingBudget").is_none(),
            "官方声明了 thinkingLevel 时，thinkingBudget 必须被忽略"
        );
        assert!(budget_res.is_none());
    }

    #[test]
    fn test_cross_family_think_tag_extraction_and_elevation_for_gemini() {
        let thought_text = "Analyzing user code structure and determining route.";
        let visible_answer = "The issue has been identified and isolated.";
        let wrapped_text = format!("<think>\n{}\n</think>\n\n{}", thought_text, visible_answer);

        let mut contents = vec![json!({
            "role": "model",
            "parts": [
                { "text": wrapped_text }
            ]
        })];

        // 1. 测试 Claude 目标：成功提升为 thought: true 思考块并保留正文回答
        let mut claude_contents = contents.clone();
        InboundThinkingPipeline::process_contents(
            &mut claude_contents,
            "claude-sonnet-4-6",
            true,
            None,
            false,
        );
        let c_parts = claude_contents[0]["parts"].as_array().expect("parts array");
        // 新规则：思考块被丢弃，仅保留可见正文（具体文本随协议归一化而变）
        assert!(c_parts.iter().all(|p| p.get("thought").is_none()));
        assert!(!c_parts.is_empty());

        // 2. 测试 Gemini 目标：历史模型轮次存在可见正文时依规剥离思考块，保留纯净回答
        InboundThinkingPipeline::process_contents(
            &mut contents,
            "gemini-3.8-flash-tiered",
            true,
            None,
            false,
        );

        let parts = contents[0]["parts"].as_array().expect("parts array");
        // 新规则：思考块被剥离，但可见正文必须保留（位置随归一化而变）
        assert!(
            parts
                .iter()
                .any(|p| p["text"].as_str() == Some(visible_answer)),
            "可见正文必须保留"
        );
        assert!(parts.iter().all(|p| p.get("thought").is_none()));
    }

    // ============ 工具回执（functionResponse）role 归一化 ============
    //
    // 目标：与官方 Antigravity 形态一比一 —— `functionResponse` 位于 `role: "model"` 的
    // content 中。实测（gemini-3.8-flash-tiered @ daily）表明上游对 user / model 两种
    // role **完全宽容**，故本归一化是「对齐官方形态 + 稳定前缀字节」，
    // 并天然**向下兼容**两种入站形态。

    fn fr_part(id: &str, name: &str) -> Value {
        json!({"functionResponse": {"id": id, "name": name, "response": {"output": "ok"}}})
    }

    fn fc_part(id: &str, name: &str) -> Value {
        json!({"functionCall": {"id": id, "name": name, "args": {}}})
    }

    // ============ 工具调用与回执相邻性对齐 ============

    /// Codex 形态：过程说明文本落在 functionCall 之后、functionResponse 之前，
    /// 必须折回调用轮的首个 functionCall 之前，使回执紧跟调用轮。
    #[test]
    fn test_fold_commentary_wedged_between_call_and_response() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [{"text": "plan", "thought": true}]}),
            json!({"role": "model", "parts": [fc_part("c1", "exec_command")]}),
            json!({"role": "model", "parts": [{"text": "Next I'll create the branch."}]}),
            json!({"role": "user", "parts": [fr_part("c1", "exec_command")]}),
        ];
        let n = InboundThinkingPipeline::fold_commentary_between_call_and_response(&mut contents);
        assert_eq!(n, 1);
        assert_eq!(contents.len(), 4);
        assert_eq!(
            contents[1]["parts"][0]["thought"], true,
            "独立思考轮保持不动"
        );
        let call_parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(call_parts.len(), 2);
        assert_eq!(call_parts[0]["text"], "Next I'll create the branch.");
        assert!(call_parts[1].get("functionCall").is_some());
        assert!(contents[3]["parts"][0].get("functionResponse").is_some());
    }

    /// 并行调用：多条连续调用轮先被合并，再折叠夹层文本；多段夹层文本保持原有顺序。
    #[test]
    fn test_fold_commentary_with_parallel_calls_keeps_text_order() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "a")]}),
            json!({"role": "model", "parts": [fc_part("c2", "b")]}),
            json!({"role": "model", "parts": [{"text": "first"}]}),
            json!({"role": "model", "parts": [{"text": "second"}]}),
            json!({"role": "user", "parts": [fr_part("c1", "a")]}),
            json!({"role": "user", "parts": [fr_part("c2", "b")]}),
        ];
        InboundThinkingPipeline::merge_consecutive_function_call_turns(&mut contents);
        let n = InboundThinkingPipeline::fold_commentary_between_call_and_response(&mut contents);
        assert_eq!(n, 2);
        let call_parts = contents[1]["parts"].as_array().unwrap();
        assert_eq!(call_parts[0]["text"], "first");
        assert_eq!(call_parts[1]["text"], "second");
        assert_eq!(call_parts[2]["functionCall"]["id"], "c1");
        assert_eq!(call_parts[3]["functionCall"]["id"], "c2");
        assert!(contents[2]["parts"][0].get("functionResponse").is_some());
    }

    /// 动作窄：调用轮之后不是回执（如工具调用尚未回执、或夹层含思考/媒体）时一律不动。
    #[test]
    fn test_fold_commentary_leaves_other_shapes_untouched() {
        let shapes = vec![
            // 纯文本收尾，没有后续回执
            vec![
                json!({"role": "user", "parts": [{"text": "go"}]}),
                json!({"role": "model", "parts": [fc_part("c1", "a")]}),
                json!({"role": "model", "parts": [{"text": "done"}]}),
            ],
            // 夹层带思考块
            vec![
                json!({"role": "user", "parts": [{"text": "go"}]}),
                json!({"role": "model", "parts": [fc_part("c1", "a")]}),
                json!({"role": "model", "parts": [{"text": "hm", "thought": true}]}),
                json!({"role": "user", "parts": [fr_part("c1", "a")]}),
            ],
            // 已是原生顺序
            vec![
                json!({"role": "user", "parts": [{"text": "go"}]}),
                json!({"role": "model", "parts": [{"text": "plan"}, fc_part("c1", "a")]}),
                json!({"role": "user", "parts": [fr_part("c1", "a")]}),
            ],
        ];
        for mut contents in shapes {
            let snapshot = contents.clone();
            let n =
                InboundThinkingPipeline::fold_commentary_between_call_and_response(&mut contents);
            assert_eq!(n, 0);
            assert_eq!(contents, snapshot);
        }
    }

    /// 端到端：Claude 目标经完整流水线后，回执轮紧跟调用轮，且末轮为 user。
    #[test]
    fn test_claude_pipeline_keeps_tool_result_adjacent_to_tool_use() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("call_1", "exec_command")]}),
            json!({"role": "model", "parts": [{"text": "Creating the branch now."}]}),
            json!({"role": "user", "parts": [fr_part("call_1", "exec_command")]}),
        ];
        InboundThinkingPipeline::process_contents(
            &mut contents,
            "claude-opus-5-5-high",
            false,
            None,
            false,
        );
        let last = contents.last().unwrap();
        assert_eq!(last["role"], "user");
        assert!(last["parts"][0].get("functionResponse").is_some());
        let call_turn = &contents[contents.len() - 2];
        assert_eq!(call_turn["role"], "model");
        let call_parts = call_turn["parts"].as_array().unwrap();
        assert_eq!(call_parts[0]["text"], "Creating the branch now.");
        assert!(call_parts.iter().any(|p| p.get("functionCall").is_some()));
    }

    /// 端到端：Gemini 目标同样折叠夹层正文，消除夹层轮在相邻两轮之间签名闪烁导致的前缀缓存失效。
    #[test]
    fn test_gemini_pipeline_folds_commentary_and_keeps_prefix_stable() {
        let sid = "test-gemini-fold-commentary-prefix-stability";
        let sig = "E".repeat(64);
        crate::proxy::SignatureCache::global().cache_tool_signature(sid, "call_1", sig.clone());
        crate::proxy::SignatureCache::global().cache_session_signature(sid, sig.clone(), 1);

        // 第 N 轮（工具刚执行完回传）
        let mut turn_n = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("call_1", "exec_command")]}),
            json!({"role": "model", "parts": [{"text": "Creating the branch now."}]}),
            json!({"role": "user", "parts": [fr_part("call_1", "exec_command")]}),
        ];
        InboundThinkingPipeline::process_contents(
            &mut turn_n,
            "gemini-3.8-flash-low",
            true,
            Some(sid),
            false,
        );

        // 第 N+1 轮（后续轮次继续推进，该工具轮进入历史前缀）
        let mut turn_n_plus_1 = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("call_1", "exec_command")]}),
            json!({"role": "model", "parts": [{"text": "Creating the branch now."}]}),
            json!({"role": "user", "parts": [fr_part("call_1", "exec_command")]}),
            json!({"role": "model", "parts": [{"text": "Branch created.", "thoughtSignature": sig}]}),
            json!({"role": "user", "parts": [{"text": "next"}]}),
        ];
        InboundThinkingPipeline::process_contents(
            &mut turn_n_plus_1,
            "gemini-3.8-flash-low",
            true,
            Some(sid),
            false,
        );

        assert_eq!(
            &turn_n[..],
            &turn_n_plus_1[..turn_n.len()],
            "Gemini 目标在工具回传轮与后续轮次中的历史前缀必须逐字节一致"
        );
    }

    /// 官方形态（回执已在 `role:"model"`）→ 必须完全幂等。
    #[test]
    fn test_fr_role_official_shape_is_idempotent() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "view_file")]}),
            json!({"role": "model", "parts": [fr_part("c1", "view_file")]}),
            json!({"role": "user", "parts": [{"text": "next"}]}),
        ];
        let snapshot = contents.clone();
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(n, 0, "官方形态应零改动");
        assert_eq!(contents, snapshot);
    }

    /// 入站形态：回执在 `role:"user"` → 归一到官方形态（`role:"model"`）。
    #[test]
    fn test_fr_role_user_response_is_mapped_to_model() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "view_file")]}),
            json!({"role": "user", "parts": [fr_part("c1", "view_file")]}),
            json!({"role": "user", "parts": [{"text": "next"}]}),
        ];
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(n, 1);
        assert_eq!(contents.len(), 4, "纯回执轮只改 role，不增删 content");
        assert_eq!(contents[2]["role"], "model");
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["name"],
            "view_file"
        );
        // 相邻轮次不受影响
        assert_eq!(contents[3]["role"], "user");
    }

    /// 并发回执：一轮多个回执整体迁移，**内部顺序原样保持**。
    #[test]
    fn test_fr_role_parallel_responses_kept_in_order() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "list_dir"), fc_part("c2", "run_command")]}),
            json!({"role": "user", "parts": [fr_part("c1", "list_dir"), fr_part("c2", "run_command")]}),
        ];
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(n, 1);
        assert_eq!(contents[2]["role"], "model");
        let parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionResponse"]["name"], "list_dir");
        assert_eq!(parts[1]["functionResponse"]["name"], "run_command");
    }

    /// 混合轮：`user [text, fr]` → `user[text]` + `model[fr]`，顺序保持。
    #[test]
    fn test_fr_role_mixed_turn_is_split_preserving_order() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "view_file")]}),
            json!({"role": "user", "parts": [{"text": "顺便说明"}, fr_part("c1", "view_file")]}),
        ];
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(n, 1);
        assert_eq!(contents.len(), 4);
        assert_eq!(contents[2]["role"], "user");
        assert_eq!(contents[2]["parts"][0]["text"], "顺便说明");
        assert_eq!(contents[3]["role"], "model");
        assert!(contents[3]["parts"][0].get("functionResponse").is_some());
    }

    #[test]
    fn test_fr_role_with_trailing_system_reminder_folds_into_response_without_dangling_user_turn() {
        let reminder_text = "<system-reminder>\nBefore the user's request for this turn, the system provides the following reminder for your awareness:\n<total_tokens>14999685 tokens left</total_tokens>\n</system-reminder>";
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "check process"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "Bash")]}),
            json!({
                "role": "user",
                "parts": [
                    fr_part("c1", "Bash"),
                    {"text": reminder_text}
                ]
            }),
        ];
        InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        // 核心契约：工具回执伴随的系统提示绝不可拆为悬挂在末尾的独立 user 轮次！
        // 整个会话必须以包含 functionResponse 的 model 轮次收尾，以维持 Gemini 工具链闭环。
        assert_eq!(
            contents.len(),
            3,
            "应折叠为 3 轮，杜绝产生悬挂的第 4 轮 user 消息"
        );
        assert_eq!(contents[2]["role"], "model");
        let fr = &contents[2]["parts"][0]["functionResponse"];
        let output = fr["response"]["output"].as_str().expect("output string");
        assert!(
            output.contains(reminder_text),
            "系统提醒内容必须完整保留在工具回执 output 内部"
        );
    }

    /// 回执附带图片：`user [fr, inlineData]` → `model [fr]` + `user [inlineData]`，
    /// 避免请求以携带 inlineData 的 model 轮结尾（上游 400）。
    #[test]
    fn test_fr_role_response_with_inline_data_splits_media_to_user() {
        let img = json!({"inlineData": {"mimeType": "image/png", "data": "AAA"}});
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "view_image")]}),
            json!({"role": "user", "parts": [fr_part("c1", "view_image"), img.clone()]}),
        ];
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(n, 2);
        assert_eq!(contents.len(), 4);
        assert_eq!(contents[2]["role"], "model");
        assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 1);
        assert!(contents[2]["parts"][0].get("functionResponse").is_some());
        assert_eq!(contents[3]["role"], "user");
        assert_eq!(contents[3]["parts"], json!([img]));
    }

    /// [FIX #3560, #3094] Claude 目标并发多图回执：
    /// 原始交替穿插 `[fr1, img1, fr2, img2]` 必须归一化重排为稳定的双阶段结构 `[fr1, fr2, img1, img2]`，
    /// 确保所有工具回执绝对连续排在最前面，防止破坏 Claude 逆向转译器状态机导致 400。
    #[test]
    fn test_fr_role_parallel_responses_with_images_topology_claude() {
        let img1 = json!({"inlineData": {"mimeType": "image/png", "data": "AAA"}});
        let img2 = json!({"inlineData": {"mimeType": "image/jpeg", "data": "BBB"}});
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "read two pictures"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "read_file"), fc_part("c2", "read_file")]}),
            json!({
                "role": "user",
                "parts": [
                    fr_part("c1", "read_file"),
                    img1.clone(), // 致命插队！
                    fr_part("c2", "read_file"),
                    img2.clone()
                ]
            }),
        ];

        InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "claude-sonnet-4-6",
        );

        assert_eq!(contents.len(), 3);
        assert_eq!(contents[2]["role"], "user");
        let parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 4);
        // 关键断言：前两个部件必须连续为 functionResponse，且保持原本相对顺序
        assert!(parts[0].get("functionResponse").is_some());
        assert_eq!(parts[0]["functionResponse"]["id"], "c1");
        assert!(parts[1].get("functionResponse").is_some());
        assert_eq!(parts[1]["functionResponse"]["id"], "c2");
        // 关键断言：后两个部件必须为随行媒体，且保持原本相对顺序
        assert_eq!(parts[2]["inlineData"]["data"], "AAA");
        assert_eq!(parts[3]["inlineData"]["data"], "BBB");
    }

    /// [FIX #3560, #3094] Gemini 目标并发多图回执：
    /// 原始交替穿插 `[fr1, img1, fr2, img2]` 经 Stable Partition 后，
    /// 随行媒体被整洁拆分入紧随其后的 user 轮，model 轮保持连续回执 `[fr1, fr2]`。
    #[test]
    fn test_fr_role_parallel_responses_with_images_topology_gemini() {
        let img1 = json!({"inlineData": {"mimeType": "image/png", "data": "AAA"}});
        let img2 = json!({"inlineData": {"mimeType": "image/jpeg", "data": "BBB"}});
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "read two pictures"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "read_file"), fc_part("c2", "read_file")]}),
            json!({
                "role": "user",
                "parts": [
                    fr_part("c1", "read_file"),
                    img1.clone(),
                    fr_part("c2", "read_file"),
                    img2.clone()
                ]
            }),
        ];

        InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );

        // 拆分为：user(q) -> model(fc) -> model(fr1, fr2) -> user(img1, img2)
        assert_eq!(contents.len(), 4);
        assert_eq!(contents[2]["role"], "model");
        let model_parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(model_parts.len(), 2);
        assert_eq!(model_parts[0]["functionResponse"]["id"], "c1");
        assert_eq!(model_parts[1]["functionResponse"]["id"], "c2");

        assert_eq!(contents[3]["role"], "user");
        let user_parts = contents[3]["parts"].as_array().unwrap();
        assert_eq!(user_parts.len(), 2);
        assert_eq!(user_parts[0]["inlineData"]["data"], "AAA");
        assert_eq!(user_parts[1]["inlineData"]["data"], "BBB");
    }

    /// 已是 model 形态的媒体回执（历史轮）同样拆分，且再次处理幂等。
    #[test]
    fn test_fr_role_model_response_with_inline_data_split_is_idempotent() {
        let img = json!({"inlineData": {"mimeType": "image/png", "data": "AAA"}});
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "view_image")]}),
            json!({"role": "model", "parts": [fr_part("c1", "view_image"), img.clone()]}),
            json!({"role": "model", "parts": [{"text": "done"}]}),
            json!({"role": "user", "parts": [{"text": "next"}]}),
        ];
        InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(contents[2]["role"], "model");
        assert_eq!(contents[3], json!({"role": "user", "parts": [img]}));
        let snapshot = contents.clone();
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(n, 0);
        assert_eq!(contents, snapshot);
    }

    /// [Gemini 角色轮替契约测试] 当随行媒体被拆出为 user 轮次，且紧随其后就是 user 提问轮次时，
    /// 必须原子合入同一 user 轮次，严格消除相邻连续 user 轮次，杜绝 Google 400
    #[test]
    fn test_fr_role_model_response_with_inline_data_split_merges_with_subsequent_user_turn() {
        let img = json!({"inlineData": {"mimeType": "image/png", "data": "AAA"}});
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "show me the picture"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "view_image")]}),
            json!({"role": "user", "parts": [fr_part("c1", "view_image"), img.clone()]}),
            json!({"role": "user", "parts": [{"text": "what is in this picture?"}]}),
        ];

        InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );

        // 期望序列：user -> model -> model(fr) -> user(img + question)，绝对不可产生连续两个 user
        assert_eq!(contents.len(), 4);
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(contents[2]["role"], "model");
        assert_eq!(contents[3]["role"], "user");

        let user_parts = contents[3]["parts"].as_array().unwrap();
        assert_eq!(user_parts.len(), 2);
        assert_eq!(user_parts[0]["inlineData"]["data"], "AAA");
        assert_eq!(user_parts[1]["text"], "what is in this picture?");
    }

    /// 用户发图提问 `user [inlineData, text]` **不得**被误判为回执轮。
    #[test]
    fn test_fr_role_user_image_question_is_untouched() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [{"text": "ok"}]}),
            json!({"role": "user", "parts": [
                {"inlineData": {"mimeType": "image/png", "data": "AAA"}},
                {"text": "这张图是什么"}
            ]}),
        ];
        let snapshot = contents.clone();
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(n, 0, "无 functionResponse 的轮次绝不改写");
        assert_eq!(contents, snapshot);
    }

    /// 工具调用轮（`model [fc, fc]`）不受影响。
    #[test]
    fn test_fr_role_function_call_turns_untouched() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "a"), fc_part("c2", "b")]}),
        ];
        let snapshot = contents.clone();
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(n, 0);
        assert_eq!(contents, snapshot);
    }

    /// 防御：首条 content 不得被改成 `model`（Gemini 要求对话以 user 开头）。
    #[test]
    fn test_fr_role_leading_response_stays_user() {
        let mut contents = vec![
            json!({"role": "user", "parts": [fr_part("c1", "view_file")]}),
            json!({"role": "user", "parts": [{"text": "hi"}]}),
        ];
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(n, 0);
        assert_eq!(contents[0]["role"], "user");
    }

    /// 连续纯回执轮合并：来自 OpenAI 等客户端的分离回执消息统一合并为单一 model content 块。
    #[test]
    fn test_fr_role_consecutive_responses_merged_into_single_model_turn() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "run both"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "list_dir"), fc_part("c2", "run_command")]}),
            json!({"role": "user", "parts": [fr_part("c1", "list_dir")]}),
            json!({"role": "user", "parts": [fr_part("c2", "run_command")]}),
            json!({"role": "model", "parts": [{"text": "all done"}]}),
        ];
        let _ = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(contents.len(), 4, "连续的 2 个回执应合并为 1 个 model 轮次");
        assert_eq!(contents[2]["role"], "model");
        let parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionResponse"]["name"], "list_dir");
        assert_eq!(parts[1]["functionResponse"]["name"], "run_command");
        assert_eq!(contents[3]["role"], "model");
        assert_eq!(contents[3]["parts"][0]["text"], "all done");
    }

    /// 已在 model 轮次内的连续回执亦必须合并为一个 content 块。
    #[test]
    fn test_fr_role_consecutive_model_responses_merged_into_single_turn() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "view_file")]}),
            json!({"role": "model", "parts": [fr_part("c1", "view_file")]}),
            json!({"role": "model", "parts": [fr_part("c2", "run_command")]}),
        ];
        let _ = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "gemini-3.8-flash-low",
        );
        assert_eq!(contents.len(), 3, "2 个连续 model 回执轮应合并为 1 个");
        assert_eq!(contents[2]["role"], "model");
        let parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionResponse"]["name"], "view_file");
        assert_eq!(parts[1]["functionResponse"]["name"], "run_command");
    }

    /// Claude 目标测试：回执必须在 `role:"user"` 中（对齐 Anthropic 官方规范与 flows(6) 846 次实测抓包）
    #[test]
    fn test_fr_role_claude_response_is_mapped_to_user() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "go"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "view_file")]}),
            json!({"role": "model", "parts": [fr_part("c1", "view_file")]}),
            json!({"role": "user", "parts": [{"text": "next"}]}),
        ];
        let n = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "claude-sonnet-4-6",
        );
        assert_eq!(n, 1);
        assert_eq!(contents[2]["role"], "user");
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["name"],
            "view_file"
        );
        assert_eq!(contents[3]["role"], "user");
    }

    /// Claude 目标测试：并发工具调用的回执统一封装在单个 `role:"user"` 轮次中
    #[test]
    fn test_fr_role_claude_parallel_responses_merged_into_single_user_turn() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "run both"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "list_dir"), fc_part("c2", "run_command")]}),
            json!({"role": "user", "parts": [fr_part("c1", "list_dir")]}),
            json!({"role": "user", "parts": [fr_part("c2", "run_command")]}),
            json!({"role": "model", "parts": [{"text": "all done"}]}),
        ];
        let _ = InboundThinkingPipeline::normalize_function_response_roles(
            &mut contents,
            "claude-sonnet-4-6",
        );
        assert_eq!(contents.len(), 4, "连续的 2 个回执应合并为 1 个 user 轮次");
        assert_eq!(contents[2]["role"], "user");
        let parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionResponse"]["name"], "list_dir");
        assert_eq!(parts[1]["functionResponse"]["name"], "run_command");
        assert_eq!(contents[3]["role"], "model");
    }

    /// 连续工具调用轮次合并测试：多个独立的 model 工具调用轮合并为单个 model 轮次
    #[test]
    fn test_fc_role_consecutive_tool_call_turns_merged() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "parallel tools"}]}),
            json!({"role": "model", "parts": [fc_part("c1", "tool_a")]}),
            json!({"role": "model", "parts": [fc_part("c2", "tool_b")]}),
            json!({"role": "user", "parts": [fr_part("c1", "tool_a"), fr_part("c2", "tool_b")]}),
        ];
        let n = InboundThinkingPipeline::merge_consecutive_function_call_turns(&mut contents);
        assert_eq!(n, 1);
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[1]["role"], "model");
        let parts = contents[1]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionCall"]["name"], "tool_a");
        assert_eq!(parts[1]["functionCall"]["name"], "tool_b");
    }

    /// 测试工具调用与回执 ID 统一归一化为 call_ 规范形态
    #[test]
    fn test_normalize_tool_call_ids() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "read file"}]}),
            json!({
                "role": "model",
                "parts": [
                    {
                        "functionCall": {
                            "name": "read",
                            "id": "call573077",
                            "args": {"path": "USER.md"}
                        }
                    }
                ]
            }),
            json!({
                "role": "user",
                "parts": [
                    {
                        "functionResponse": {
                            "name": "read",
                            "id": "call573077",
                            "response": {"result": "hello"}
                        }
                    }
                ]
            }),
            json!({
                "role": "model",
                "parts": [
                    {
                        "functionCall": {
                            "name": "exec",
                            "id": "call_1542346", // 已带下划线，保持原样
                            "args": {"command": "ls"}
                        }
                    }
                ]
            }),
        ];

        let count = InboundThinkingPipeline::normalize_tool_call_ids(&mut contents);
        assert_eq!(count, 2, "应归一化 2 个丢失下划线的 tool call/response ID");

        // functionCall 验证
        assert_eq!(contents[1]["parts"][0]["functionCall"]["id"], "call_573077");
        // functionResponse 验证
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["id"],
            "call_573077"
        );
        // 原生已带下划线不受影响
        assert_eq!(
            contents[3]["parts"][0]["functionCall"]["id"],
            "call_1542346"
        );
    }

    /// 测试不正常工具函数与回执的自愈清洗：
    /// 1. functionCall.args 为 JSON 字符串时自动反序列化为 Object
    /// 2. functionResponse.response 为非 Object (纯文本/数字/数组) 时自动包装为 {"output": ...}
    #[test]
    fn test_abnormal_tool_call_and_response_sanitization() {
        let mut contents = vec![
            json!({"role": "user", "parts": [{"text": "run"}]}),
            json!({
                "role": "model",
                "parts": [
                    {
                        "functionCall": {
                            "name": "shell",
                            "id": "call_12345",
                            "args": "{\"cmd\": \"echo hi\", \"timeout\": 10}"
                        }
                    }
                ]
            }),
            json!({
                "role": "user",
                "parts": [
                    {
                        "functionResponse": {
                            "name": "shell",
                            "id": "call_12345",
                            "response": "raw string output from shell"
                        }
                    }
                ]
            }),
        ];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "gemini-3.8-flash-high",
            false,
            None,
            false,
        );

        // 1. functionCall.args 被正确转换为 Object
        let fc = &contents[1]["parts"][0]["functionCall"];
        assert!(fc["args"].is_object());
        assert_eq!(fc["args"]["cmd"], "echo hi");
        assert_eq!(fc["args"]["timeout"], 10);

        // 2. functionResponse.response 被包装为 Object {"output": ...}
        // 同时根据官方形态，回执 role 归一为 model
        assert_eq!(contents[2]["role"], "model");
        let fr = &contents[2]["parts"][0]["functionResponse"];
        assert!(fr["response"].is_object());
        assert_eq!(fr["response"]["output"], "raw string output from shell");
    }

    #[test]
    fn test_multimodal_sliding_window_disabled_by_default() {
        let fake_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "image/png", "data": fake_b64}}]
            }),
            json!({
                "role": "model",
                "parts": [{"text": "Seen image 1"}]
            }),
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "image/png", "data": fake_b64}}]
            }),
        ];

        let config = crate::proxy::config::MultimodalConfig {
            enable_sliding_window: false,
            strategy: "count".to_string(),
            max_fresh_images: 1,
            strip_remote_urls: false,
            max_total_image_mb: 32,
        };

        let pruned = InboundThinkingPipeline::apply_multimodal_sliding_window_and_limits(
            &mut contents,
            &config,
        );
        assert_eq!(
            pruned, 0,
            "When sliding window is disabled, 0 images should be pruned"
        );
        assert!(contents[0]["parts"][0].get("inlineData").is_some());
        assert!(contents[2]["parts"][0].get("inlineData").is_some());
    }

    #[test]
    fn test_multimodal_sliding_window_prunes_older_images_and_protects_latest() {
        let fake_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "image/png", "data": fake_b64}}]
            }),
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "image/png", "data": fake_b64}}]
            }),
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "image/png", "data": fake_b64}}]
            }),
        ];

        // 保鲜最近 1 张，前 2 张应被修剪
        let config = crate::proxy::config::MultimodalConfig {
            enable_sliding_window: true,
            strategy: "count".to_string(),
            max_fresh_images: 1,
            strip_remote_urls: false,
            max_total_image_mb: 32,
        };

        let pruned = InboundThinkingPipeline::apply_multimodal_sliding_window_and_limits(
            &mut contents,
            &config,
        );
        assert_eq!(pruned, 2);

        // 前 2 张转换为占位符文本
        assert_eq!(
            contents[0]["parts"][0]["text"].as_str().unwrap(),
            "[Historical Image #1: omitted to preserve context (image/png)]"
        );
        assert_eq!(
            contents[1]["parts"][0]["text"].as_str().unwrap(),
            "[Historical Image #2: omitted to preserve context (image/png)]"
        );
        // 最新 1 张完整保留
        assert!(contents[2]["parts"][0].get("inlineData").is_some());
    }

    #[test]
    fn test_multimodal_sliding_window_remote_urls_option() {
        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{"fileData": {"fileUri": "https://oss.example.com/test1.png", "mimeType": "image/png"}}]
            }),
            json!({
                "role": "user",
                "parts": [{"fileData": {"fileUri": "https://oss.example.com/test2.png", "mimeType": "image/png"}}]
            }),
        ];

        // 1. strip_remote_urls = false: 远程直链保留
        let config_keep = crate::proxy::config::MultimodalConfig {
            enable_sliding_window: true,
            strategy: "count".to_string(),
            max_fresh_images: 1,
            strip_remote_urls: false,
            max_total_image_mb: 32,
        };
        let pruned_keep = InboundThinkingPipeline::apply_multimodal_sliding_window_and_limits(
            &mut contents,
            &config_keep,
        );
        assert_eq!(
            pruned_keep, 0,
            "Remote URL should not be pruned when strip_remote_urls is false"
        );
        assert!(contents[0]["parts"][0].get("fileData").is_some());

        // 2. strip_remote_urls = true: 远程直链被剥离
        let config_strip = crate::proxy::config::MultimodalConfig {
            enable_sliding_window: true,
            strategy: "count".to_string(),
            max_fresh_images: 1,
            strip_remote_urls: true,
            max_total_image_mb: 32,
        };
        let pruned_strip = InboundThinkingPipeline::apply_multimodal_sliding_window_and_limits(
            &mut contents,
            &config_strip,
        );
        assert_eq!(pruned_strip, 1);
        assert_eq!(
            contents[0]["parts"][0]["text"].as_str().unwrap(),
            "[Historical Remote Image #1: omitted to preserve context]"
        );
        assert!(contents[1]["parts"][0].get("fileData").is_some());
    }

    #[test]
    fn test_multimodal_sliding_window_memory_strategy() {
        let fake_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "image/png", "data": fake_b64}}]
            }),
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "image/png", "data": fake_b64}}]
            }),
        ];

        // 内存策略：设定容量极小 (1MB)，而 2 张图都在 1MB 内，因此全部保留
        let config_fits = crate::proxy::config::MultimodalConfig {
            enable_sliding_window: true,
            strategy: "memory".to_string(),
            max_fresh_images: 10,
            strip_remote_urls: false,
            max_total_image_mb: 1,
        };

        let pruned_fits = InboundThinkingPipeline::apply_multimodal_sliding_window_and_limits(
            &mut contents,
            &config_fits,
        );
        assert_eq!(
            pruned_fits, 0,
            "Images fitting in memory budget should all be preserved"
        );
        assert!(contents[0]["parts"][0].get("inlineData").is_some());
        assert!(contents[1]["parts"][0].get("inlineData").is_some());
    }

    #[test]
    fn test_multimodal_sliding_window_prunes_historical_pdfs_and_media_under_memory_strategy() {
        // ~1.5 MB decoded PDF / audio payloads each (2 MB base64 -> ~1.5 MB decoded)
        let big_b64 = "A".repeat(2 * 1024 * 1024);
        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "application/pdf", "data": big_b64}}]
            }),
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "audio/mp3", "data": big_b64}}]
            }),
            json!({
                "role": "user",
                "parts": [{"inlineData": {"mimeType": "application/pdf", "data": big_b64}}]
            }),
        ];

        // 2 MB budget: only the newest PDF (~1.5 MB) fits; older PDF & audio must be evicted
        let config = crate::proxy::config::MultimodalConfig {
            enable_sliding_window: true,
            strategy: "memory".to_string(),
            max_fresh_images: 10,
            strip_remote_urls: false,
            max_total_image_mb: 2,
        };

        let pruned = InboundThinkingPipeline::apply_multimodal_sliding_window_and_limits(
            &mut contents,
            &config,
        );
        assert_eq!(pruned, 2);
        assert!(contents[0]["parts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Historical PDF #1"));
        assert!(contents[1]["parts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Historical Audio #2"));
        assert!(contents[2]["parts"][0].get("inlineData").is_some());
    }

    #[test]
    fn test_multimodal_sliding_window_prunes_function_response_inline_pdfs_without_invalid_text_parts(
    ) {
        let big_b64 = "A".repeat(2 * 1024 * 1024);
        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "call_read_1",
                        "name": "read_file",
                        "response": {"status": "ok"},
                        "parts": [
                            {"inlineData": {"mimeType": "application/pdf", "data": big_b64}},
                            {"inlineData": {"mimeType": "application/pdf", "data": big_b64}}
                        ]
                    }
                }]
            }),
            json!({
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "call_read_2",
                        "name": "read_file",
                        "response": {"status": "ok"},
                        "parts": [
                            {"inlineData": {"mimeType": "application/pdf", "data": big_b64}}
                        ]
                    }
                }]
            }),
        ];

        let config = crate::proxy::config::MultimodalConfig {
            enable_sliding_window: true,
            strategy: "memory".to_string(),
            max_fresh_images: 10,
            strip_remote_urls: false,
            max_total_image_mb: 2,
        };

        let pruned = InboundThinkingPipeline::apply_multimodal_sliding_window_and_limits(
            &mut contents,
            &config,
        );
        assert_eq!(pruned, 2);

        // Older functionResponse.parts had all items evicted -> "parts" key removed (never {"text": ...}!)
        let fr0 = &contents[0]["parts"][0]["functionResponse"];
        assert!(fr0.get("parts").is_none());
        let omitted = fr0["response"]["_omitted_multimodal_parts"]
            .as_array()
            .expect("omitted notices should be recorded inside response object");
        assert_eq!(omitted.len(), 2);
        assert!(omitted[0].as_str().unwrap().contains("Historical PDF #1"));
        assert!(omitted[1].as_str().unwrap().contains("Historical PDF #2"));

        // Newest functionResponse.parts PDF must stay intact
        let fr1 = &contents[1]["parts"][0]["functionResponse"];
        assert!(fr1["parts"][0].get("inlineData").is_some());
    }

    #[test]
    fn test_inbound_preserves_sentinel_signature() {
        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{"text": "run command"}]
            }),
            json!({
                "role": "model",
                "parts": [{
                    "thoughtSignature": crate::proxy::thinking_store::SENTINEL_SIGNATURE,
                    "functionCall": {
                        "name": "Write",
                        "id": "Write-76",
                        "args": {"path": "test.txt"}
                    }
                }]
            }),
            json!({
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "name": "Write",
                        "id": "Write-76",
                        "response": {"result": "ok"}
                    }
                }]
            }),
        ];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "gemini-3.8-flash-high",
            true,
            None,
            false,
        );

        let fc_part = &contents[1]["parts"][0];
        assert_eq!(
            fc_part.get("thoughtSignature").and_then(|v| v.as_str()),
            Some(crate::proxy::thinking_store::SENTINEL_SIGNATURE),
            "客户端自带的官方合法哨兵必须保留，绝不能被进站剥离"
        );
    }

    #[test]
    fn test_gatekeeper_auto_heals_missing_signature_in_active_turn() {
        let mut inner_request = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "historical question"}]
                },
                {
                    "role": "model",
                    "parts": [{"text": "historical answer"}]
                },
                {
                    "role": "user",
                    "parts": [{"text": "current question"}]
                },
                {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "name": "Write",
                            "id": "Write-76",
                            "args": {"file": "output.txt"}
                        }
                    }]
                }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_request,
            "gemini-3.8-flash-high",
            Some("agent/test/123/abc/4"),
        );

        let contents = inner_request["contents"]
            .as_array()
            .expect("contents array");
        let active_model_part = &contents[3]["parts"][0];
        assert_eq!(
            active_model_part
                .get("thoughtSignature")
                .and_then(|v| v.as_str()),
            Some(crate::proxy::thinking_store::SENTINEL_SIGNATURE),
            "活跃 Turn 内缺失签名的工具调用出站时必须被安全门禁自动补齐哨兵签名"
        );
    }

    #[test]
    fn test_gatekeeper_auto_heals_missing_signature_in_deep_history() {
        // [Pipeline First Gatekeeper] 验证远古历史轮次（处于最后真实 user 轮次之前）中的工具调用，
        // 若因客户端协议转换或缓存丢失而缺少 thoughtSignature，出站门禁必须全量自愈并补齐哨兵，杜绝 Google 400 校验拦截！
        let mut inner_request = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "first question"}]
                },
                {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "name": "read_file",
                            "id": "call_1104323",
                            "args": {"path": "app.py"}
                        }
                    }]
                },
                {
                    "role": "user",
                    "parts": [{
                        "functionResponse": {
                            "name": "read_file",
                            "id": "call_1104323",
                            "response": {"output": "print('hello')"}
                        }
                    }]
                },
                {
                    "role": "user",
                    "parts": [{"text": "second question (latest user turn)"}]
                },
                {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "name": "edit",
                            "id": "call_684458",
                            "args": {"path": "app.py"}
                        }
                    }]
                }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_request,
            "gemini-3.8-flash-high",
            Some("agent/test/456/deep/1"),
        );

        let contents = inner_request["contents"]
            .as_array()
            .expect("contents array");
        // 远古历史中的 tool call (contents[1]) 必须补上哨兵
        let historical_fc = &contents[1]["parts"][0];
        assert_eq!(
            historical_fc
                .get("thoughtSignature")
                .and_then(|v| v.as_str()),
            Some(crate::proxy::thinking_store::SENTINEL_SIGNATURE),
            "历史深处的工具调用若缺少签名，安全门禁必须全量补齐哨兵签名"
        );
        // 当前活跃的 tool call (contents[4]) 同样必须补上哨兵
        let active_fc = &contents[4]["parts"][0];
        assert_eq!(
            active_fc.get("thoughtSignature").and_then(|v| v.as_str()),
            Some(crate::proxy::thinking_store::SENTINEL_SIGNATURE),
            "活跃轮次的工具调用若缺少签名，安全门禁必须补齐哨兵签名"
        );
    }

    #[test]
    fn test_non_native_tool_id_matches_via_synthetic_id_or_falls_back_to_sentinel() {
        use crate::proxy::thinking_store::*;
        // 1. 模拟一个包含非原生 ID 的 contents (如 Write-76)
        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{"text": "create file"}]
            }),
            json!({
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "name": "Write",
                        "id": "Write-76",
                        "args": {"path": "main.py"}
                    }
                }]
            }),
        ];

        // 2. 先计算出该轮次的前置因果锚点与对应的 ID 无关伪哈希 ID
        let anchor = compute_causal_anchor(contents.get(0));
        let synthetic_id = synthesize_tool_id(
            "Write",
            contents[1]["parts"][0]["functionCall"].get("args"),
            &anchor,
            0,
        );

        // 3. 初始化并存入签名 (以 synthetic_id 为 key，同时写入内存缓存与 SQLite)
        let _ = crate::modules::proxy_db::init_db();
        let real_test_sig = "test-signature-real-valid-mock-length-32-chars-long";
        crate::proxy::SignatureCache::global().cache_tool_signature(
            "test_session_non_native",
            &synthetic_id,
            real_test_sig.to_string(),
        );

        // 4. 执行 finalize
        finalize_gemini_contents_thinking_with_session(
            &mut contents,
            true,
            Some("gemini-3.8-flash-high"),
            Some("test_session_non_native"),
        );

        // 5. 校验：非原生 ID 成功通过伪哈希 ID 命中并回填了真实签名！
        let fc_part = &contents[1]["parts"][0];
        assert_eq!(
            fc_part.get("thoughtSignature").and_then(|v| v.as_str()),
            Some(real_test_sig),
            "非原生 ID 缓存未命中时，必须通过伪哈希 ID 从 SQLite 成功匹配并回填真实签名"
        );

        // 6. 验证：回填不了时，自动带哨兵 (SENTINEL_SIGNATURE)
        let mut contents_not_found = vec![
            json!({
                "role": "user",
                "parts": [{"text": "unknown command"}]
            }),
            json!({
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "name": "CustomTool",
                        "id": "CustomTool-999",
                        "args": {"cmd": "random"}
                    }
                }]
            }),
        ];
        finalize_gemini_contents_thinking_with_session(
            &mut contents_not_found,
            true,
            Some("gemini-3.8-flash-high"),
            Some("test_session_not_found"),
        );
        let fc_part_not_found = &contents_not_found[1]["parts"][0];
        assert_eq!(
            fc_part_not_found
                .get("thoughtSignature")
                .and_then(|v| v.as_str()),
            Some(SENTINEL_SIGNATURE),
            "伪哈希 ID 在 SQLite 仍未命中时，必须兜底回填官方哨兵"
        );
    }

    #[test]
    fn test_align_google_request_prefix_topology_drops_orphaned_tool_config_when_tools_empty() {
        // 当客户端请求传入了 toolConfig，但 tools 为空或未注册时：
        // 门禁必须安全丢弃孤立悬挂的 toolConfig，杜绝上游 400 INVALID_ARGUMENT 报错 (Issue #3586)
        let mut inner_request = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "hello without tools"}]
                }
            ],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "ANY"
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_request,
            "gemini-2.5-flash",
            None,
        );

        assert!(
            inner_request.get("toolConfig").is_none(),
            "当 tools 为空或不存在时，孤立的 toolConfig 必须被完全剔除"
        );
        assert!(
            inner_request.get("tools").is_none(),
            "tools 必须保持为 None"
        );

        // 反向验证：当存在有效 tools 时，toolConfig 必须完整保留
        let mut request_with_tools = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "hello with tools"}]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        {
                            "name": "search",
                            "description": "search tool"
                        }
                    ]
                }
            ],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "ANY"
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut request_with_tools,
            "gemini-2.5-flash",
            None,
        );

        assert!(request_with_tools.get("tools").is_some(), "tools 必须存在");
        assert!(
            request_with_tools.get("toolConfig").is_some(),
            "当 tools 存在时，toolConfig 必须被完整保留"
        );
    }

    #[test]
    fn test_align_google_request_prefix_topology_preserves_interleaved_tool_order() {
        let mut request = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "search and edit"}]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        { "name": "func_a", "description": "tool a" }
                    ]
                },
                {
                    "googleSearch": {}
                },
                {
                    "functionDeclarations": [
                        { "name": "func_b", "description": "tool b" }
                    ]
                }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut request,
            "gemini-2.5-flash",
            None,
        );

        let tools = request["tools"].as_array().expect("tools must be array");
        assert_eq!(tools.len(), 3, "工具数量必须保持一致");
        assert!(
            tools[0].get("functionDeclarations").is_some(),
            "首位必须为 func_a"
        );
        assert_eq!(tools[0]["functionDeclarations"][0]["name"], "func_a");
        assert!(
            tools[1].get("googleSearch").is_some(),
            "中间必须为 googleSearch，顺序不可颠倒"
        );
        assert!(
            tools[2].get("functionDeclarations").is_some(),
            "末位必须为 func_b"
        );
        assert_eq!(tools[2]["functionDeclarations"][0]["name"], "func_b");
    }

    #[test]
    fn test_align_google_request_prefix_topology_strips_unknown_function_declaration_fields() {
        let mut request = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "hello"}]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        {
                            "name": "view_file",
                            "description": "Read a file",
                            "parameters": {
                                "type": "OBJECT",
                                "properties": { "tools": { "type": "STRING" } }
                            },
                            "tools": [{ "name": "nested" }],
                            "strict": true,
                            "type": "function"
                        },
                        {
                            "name": "search",
                            "description": "search tool",
                            "parametersJsonSchema": {
                                "type": "object",
                                "properties": { "query": { "type": "string" } }
                            },
                            "extra_root": "drop-me"
                        }
                    ]
                },
                { "googleSearch": {} }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut request,
            "gemini-3.8-flash-high",
            None,
        );

        let tools = request["tools"].as_array().expect("tools must be array");
        assert_eq!(
            tools.len(),
            3,
            "two declarations split into single-function objects plus googleSearch"
        );

        let first = tools[0]["functionDeclarations"][0]
            .as_object()
            .expect("first declaration object");
        assert_eq!(
            first.get("name").and_then(|v| v.as_str()),
            Some("view_file")
        );
        assert!(first.contains_key("description"));
        assert!(first.contains_key("parameters"));
        assert!(
            !first.contains_key("tools"),
            "unknown root field 'tools' must be stripped from functionDeclarations"
        );
        assert!(!first.contains_key("strict"));
        assert!(!first.contains_key("type"));
        assert_eq!(
            first["parameters"]["properties"]["tools"]["type"], "STRING",
            "property named tools inside parameters must stay intact"
        );

        let second = tools[1]["functionDeclarations"][0]
            .as_object()
            .expect("second declaration object");
        assert_eq!(second.get("name").and_then(|v| v.as_str()), Some("search"));
        assert!(
            second.contains_key("parameters"),
            "parametersJsonSchema must be normalized to parameters"
        );
        assert!(!second.contains_key("parametersJsonSchema"));
        assert!(!second.contains_key("extra_root"));

        assert!(tools[2].get("googleSearch").is_some());

        // Snake_case `function_declarations` follows the same sanitization path.
        let mut snake_case = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "hello snake"}]
                }
            ],
            "tools": [{
                "function_declarations": [{
                    "name": "snake_tool",
                    "description": "snake case declaration",
                    "tools": [{ "name": "nested" }],
                    "strict": true
                }]
            }]
        });
        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut snake_case,
            "gemini-3.8-flash-high",
            None,
        );
        let snake_decl = snake_case["tools"][0]["functionDeclarations"][0]
            .as_object()
            .expect("snake_case declaration object");
        assert_eq!(
            snake_decl.get("name").and_then(|v| v.as_str()),
            Some("snake_tool")
        );
        assert!(
            !snake_decl.contains_key("tools"),
            "unknown root field 'tools' must be stripped from snake_case declarations"
        );
        assert!(!snake_decl.contains_key("strict"));
    }

    #[test]
    fn test_align_google_request_prefix_topology_keeps_parameters_over_schema_alias() {
        let mut request = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "hello"}]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        {
                            "name": "canonical_wins",
                            "description": "already converted by adapter",
                            "parameters": {
                                "type": "OBJECT",
                                "properties": { "canonical": { "type": "STRING" } }
                            },
                            "parameters_json_schema": {
                                "type": "object",
                                "properties": { "alias": { "type": "string" } }
                            }
                        }
                    ]
                }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut request,
            "gemini-3.8-flash-high",
            None,
        );

        let decl = request["tools"][0]["functionDeclarations"][0]
            .as_object()
            .expect("declaration object");
        assert!(decl["parameters"]["properties"].get("canonical").is_some());
        assert!(decl["parameters"]["properties"].get("alias").is_none());
        assert!(!decl.contains_key("parameters_json_schema"));
        assert!(!decl.contains_key("parametersJsonSchema"));
    }

    #[test]
    fn test_trajectory_id_and_top_request_id_synchronized() {
        let mut body = json!({
            "project": "test-project",
            "model": "gemini-3.1-pro-high",
            "request": {
                "sessionId": "test-session-uuid-12345",
                "contents": [
                    {
                        "role": "user",
                        "parts": [{"text": "hello"}]
                    }
                ]
            }
        });

        InboundThinkingPipeline::align_official_envelope(&mut body);

        let req_id = body
            .get("requestId")
            .and_then(|v| v.as_str())
            .expect("requestId must exist");
        let parts: Vec<&str> = req_id.split('/').collect();
        assert!(
            parts.len() >= 5,
            "requestId must be official shape: {}",
            req_id
        );
        let top_traj_uuid = parts[3];

        let inner_traj_uuid = body["request"]["labels"]["trajectory_id"]
            .as_str()
            .expect("labels.trajectory_id must exist");

        assert_eq!(
            top_traj_uuid, inner_traj_uuid,
            "Top-level requestId trajectory UUID must match labels.trajectory_id perfectly (Defect 18)"
        );
    }

    #[test]
    fn test_gatekeeper_sentinel_injected_for_custom_non_claude_model() {
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "model",
                    "parts": [
                        {
                            "functionCall": {
                                "name": "custom_tool",
                                "args": {}
                            }
                        }
                    ]
                }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "custom-unknown-model",
            None,
        );

        let fc_part = &inner_req["contents"][0]["parts"][0];
        assert_eq!(
            fc_part.get("thoughtSignature").and_then(|v| v.as_str()),
            Some(crate::proxy::thinking_store::SENTINEL_SIGNATURE),
            "Gatekeeper must inject sentinel signature for non-Claude models (Defect 10)"
        );
    }

    #[test]
    fn test_gatekeeper_sentinel_exempt_for_claude_and_concurrent_tools() {
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "model",
                    "parts": [
                        {
                            "functionCall": {
                                "name": "default_api:Bash",
                                "args": {"command": "git status"}
                            }
                        },
                        {
                            "functionCall": {
                                "name": "default_api:Bash",
                                "args": {"command": "echo test"}
                            }
                        }
                    ]
                }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "claude-sonnet-4-6",
            None,
        );

        let parts = &inner_req["contents"][0]["parts"].as_array().unwrap();
        // 官方抓包铁证：Claude 模型绝不注入哨兵，所有并发工具保持留空无签名状态！
        assert!(
            parts[0].get("thoughtSignature").is_none(),
            "Claude 模型的工具调用绝不能被注入假哨兵签名"
        );
        assert!(
            parts[1].get("thoughtSignature").is_none(),
            "Claude 模型的并发工具调用绝不能被注入假哨兵签名"
        );
    }

    #[test]
    fn test_gatekeeper_foreign_claude_tools_switched_to_gemini_get_base64_sentinel() {
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "model",
                    "parts": [
                        {
                            "text": "好的，我来并发调用两个工具！"
                        },
                        {
                            "functionCall": {
                                "id": "toolu_vrtx_014tSGoyFo117aJ1JWhpumRx",
                                "name": "run_command",
                                "args": {"command": "echo 1"}
                            }
                        },
                        {
                            "functionCall": {
                                "id": "toolu_vrtx_01RmbEqaEAmEtzU3z8JCxmAX",
                                "name": "run_command",
                                "args": {"command": "echo 2"}
                            }
                        }
                    ]
                }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "gemini-3.8-flash-low",
            None,
        );

        let parts = &inner_req["contents"][0]["parts"].as_array().unwrap();
        // 官方抓包第 41 段铁证：
        // 1. 正文文本绝对不带签名、绝对不带哨兵！
        assert!(
            parts[0].get("thoughtSignature").is_none(),
            "正文文本绝对不应该携带哨兵或签名"
        );
        // 2. 所有来自 Claude 的异构工具（toolu_ 开头），全部被赋予 Base64 哨兵通行证！
        assert_eq!(
            parts[1].get("thoughtSignature").and_then(|v| v.as_str()),
            Some(crate::proxy::thinking_store::SENTINEL_SIGNATURE),
            "来自 Claude 的异构工具 1 必须获得 Base64 哨兵通行证以让 Gemini 免检放行"
        );
        assert_eq!(
            parts[2].get("thoughtSignature").and_then(|v| v.as_str()),
            Some(crate::proxy::thinking_store::SENTINEL_SIGNATURE),
            "来自 Claude 的异构工具 2 必须获得 Base64 哨兵通行证以让 Gemini 免检放行"
        );
    }

    #[test]
    fn test_gatekeeper_filters_unsupported_safety_categories_issue_3195() {
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "hello"}]
                }
            ],
            "safetySettings": [
                { "category": "HARM_CATEGORY_HARASSMENT", "threshold": "BLOCK_NONE" },
                { "category": "HARM_CATEGORY_HATE_SPEECH", "threshold": "BLOCK_NONE" },
                { "category": "HARM_CATEGORY_INVALID_DEPRECATED_CUSTOM", "threshold": "BLOCK_NONE" }
            ]
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "gemini-3.1-pro-high",
            None,
        );

        let safety = inner_req["safetySettings"].as_array().unwrap();
        assert_eq!(safety.len(), 2, "不支持的分类必须被过滤");
        assert_eq!(safety[0]["category"], "HARM_CATEGORY_HARASSMENT");
        assert_eq!(safety[1]["category"], "HARM_CATEGORY_HATE_SPEECH");
    }

    #[test]
    fn test_repair_and_sanitize_tool_names_repairs_unknown_from_matching_id_issue_3679() {
        let mut contents = vec![
            json!({
                "role": "model",
                "parts": [
                    {
                        "functionCall": {
                            "id": "call_abc123",
                            "name": "run_command",
                            "args": { "command": "cargo test" }
                        }
                    }
                ]
            }),
            json!({
                "role": "user",
                "parts": [
                    {
                        "functionResponse": {
                            "id": "call_abc123",
                            "name": "unknown",
                            "response": { "output": "ok" }
                        }
                    }
                ]
            }),
        ];

        let repaired = InboundThinkingPipeline::repair_and_sanitize_tool_names(&mut contents);
        assert_eq!(repaired, 1);
        assert_eq!(
            contents[1]["parts"][0]["functionResponse"]["name"], "run_command",
            "具有匹配 ID 的 'unknown' functionResponse 必须被自动自愈为正确的工具名 (Fixes #3679)"
        );
    }

    #[test]
    fn test_repair_and_sanitize_tool_names_degrades_orphan_unknown_response_issue_3679() {
        let mut contents = vec![json!({
            "role": "user",
            "parts": [
                {
                    "functionResponse": {
                        "id": "call_orphan",
                        "name": "unknown",
                        "response": { "output": "something happened" }
                    }
                }
            ]
        })];

        let count = InboundThinkingPipeline::repair_and_sanitize_tool_names(&mut contents);
        assert_eq!(count, 1);
        let part = &contents[0]["parts"][0];
        assert!(
            part.get("functionResponse").is_none(),
            "无法自愈的孤儿 'unknown' 工具回执必须被降级，彻底杜绝上游 400 校验异常"
        );
        let text = part["text"].as_str().expect("必须降级为文本 part");
        assert!(text.contains("something happened"));
    }

    #[test]
    fn test_align_count_tokens_envelope() {
        let mut body = json!({
            "project": "aicode-consumers",
            "userAgent": "antigravity",
            "model": "gemini-3.8-flash-high",
            "requestId": "req_12345",
            "requestType": "agent",
            "request": {
                "contents": [
                    {
                        "role": "user",
                        "parts": [{"text": "count tokens please"}]
                    }
                ],
                "safetySettings": [
                    { "category": "HARM_CATEGORY_HARASSMENT", "threshold": "BLOCK_NONE" }
                ]
            }
        });

        InboundThinkingPipeline::align_count_tokens_envelope(&mut body);

        // 顶层必须仅保留 "request"，严禁携带 project / userAgent / model / requestId
        let keys: Vec<&str> = body
            .as_object()
            .unwrap()
            .keys()
            .map(|k| k.as_str())
            .collect();
        assert_eq!(keys, vec!["request"]);

        // 内部 request 必须剔除 safetySettings
        let inner = body.get("request").unwrap();
        assert!(inner.get("safetySettings").is_none());
        assert!(inner.get("contents").is_some());
    }

    #[test]
    fn test_claude_forced_tool_choice_strips_thinking_config_issue_3721() {
        // [FIX #3721] 当目标模型为 Claude 家族且客户端指定 forced tool_choice (mode: ANY) 时，
        // 门禁必须自动剔除 thinkingConfig，防止触发 Anthropic 400 报错：
        // "Thinking may not be enabled when tool_choice forces tool use."
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "call required function"}]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        { "name": "lookup_user", "description": "Lookup user details" }
                    ]
                }
            ],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "ANY",
                    "allowedFunctionNames": ["lookup_user"]
                }
            },
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 4096
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "claude-sonnet-4-6",
            None,
        );

        assert!(
            inner_req.get("toolConfig").is_some(),
            "toolConfig 必须保留 mode: ANY 供上游强制调用"
        );
        let gc = inner_req.get("generationConfig").expect("generationConfig");
        assert!(
            gc.get("thinkingConfig").is_none(),
            "Claude 目标模型与强制工具调用并存时，thinkingConfig 必须被剔除以避免 400 冲突 (Fixes #3721)"
        );
    }

    #[test]
    fn test_gemini_forced_tool_choice_preserves_thinking_config_issue_3721() {
        // 针对 Gemini 原生模型，Google 支持在 mode: ANY 下使用思考模型，必须完整保留 thinkingConfig
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "call required function"}]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        { "name": "lookup_user", "description": "Lookup user details" }
                    ]
                }
            ],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "ANY"
                }
            },
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 4000
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "gemini-3.8-flash-high",
            None,
        );

        assert!(inner_req.get("toolConfig").is_some());
        let gc = inner_req.get("generationConfig").expect("generationConfig");
        assert!(
            gc.get("thinkingConfig").is_some(),
            "Gemini 原生模型支持 mode: ANY 与思考共存，thinkingConfig 必须保留"
        );
    }

    #[test]
    fn test_claude_auto_tool_choice_preserves_thinking_config_issue_3721() {
        // 针对 Claude 模型，如果 toolConfig 为 AUTO（非强制工具调用），thinkingConfig 必须正常保留
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "solve problem with optional tools"}]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        { "name": "search", "description": "Search web" }
                    ]
                }
            ],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "AUTO"
                }
            },
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 4096
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "claude-sonnet-4-6",
            None,
        );

        assert!(inner_req.get("toolConfig").is_some());
        let gc = inner_req.get("generationConfig").expect("generationConfig");
        assert!(
            gc.get("thinkingConfig").is_some(),
            "Claude 目标模型当 toolConfig 为 AUTO 时，thinkingConfig 必须正常保留"
        );
    }

    #[test]
    fn test_claude_response_schema_degrades_to_prompt_and_suppresses_tools_issue_4033() {
        // [Fixes #4033] 针对 Claude 族模型 (如 claude-opus-5-5-low)，generationConfig.responseSchema 会被上游
        // 错误转译为 Anthropic 非法的 tool_choice: { type: "tool" } 并抛出 400。
        // 流水线必须将其剥离并下沉为提示词约束，同时抑制 tools 和 toolConfig。
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "Return a short title and description for 2 + 2."}]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        { "name": "get_example_label", "description": "Return an example label." }
                    ]
                }
            ],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "AUTO"
                }
            },
            "generationConfig": {
                "responseMimeType": "application/json",
                "responseSchema": {
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "description": { "type": "string" }
                    },
                    "required": ["title", "description"]
                },
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 1024
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "claude-opus-5-5-low",
            None,
        );

        // 1. tools 与 toolConfig 必须被清空
        assert!(
            inner_req.get("tools").is_none(),
            "tools must be suppressed when structured response is requested"
        );
        assert!(
            inner_req.get("toolConfig").is_none(),
            "toolConfig must be suppressed when structured response is requested"
        );

        // 2. 出站 generationConfig 中的 responseSchema 与 responseMimeType 必须被移除，杜绝上游非法工具注入
        let gc = inner_req.get("generationConfig").expect("generationConfig");
        assert!(
            gc.get("responseSchema").is_none(),
            "responseSchema must be stripped for Claude to prevent upstream tool_choice 400"
        );
        assert!(
            gc.get("responseMimeType").is_none(),
            "responseMimeType must be stripped for Claude"
        );
        // thinkingConfig 与思考预算必须完整保全
        assert_eq!(
            gc["thinkingConfig"]["thinkingBudget"], 1024,
            "thinkingConfig must be preserved"
        );

        // 3. Schema 约束必须被平滑下沉至 contents 的用户消息末尾
        let parts = inner_req["contents"][0]["parts"].as_array().expect("parts");
        assert_eq!(parts.len(), 2);
        let injected_instruction = parts[1]["text"].as_str().expect("text");
        assert!(injected_instruction.contains("[OUTPUT INSTRUCTION:"));
        assert!(injected_instruction.contains("\"title\""));
        assert!(injected_instruction.contains("\"description\""));
    }

    #[test]
    fn test_gemini_response_schema_strictly_retained_issue_4033() {
        // [Fixes #4033] 针对 Gemini 原生模型，必须保持原生支持，完整保留 generationConfig 中的 responseSchema 与 responseMimeType
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "Return a structured object"}]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [
                        { "name": "search", "description": "search tool" }
                    ]
                }
            ],
            "generationConfig": {
                "responseMimeType": "application/json",
                "responseSchema": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" }
                    }
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "gemini-3.8-flash-high",
            None,
        );

        // 1. tools 互斥清除
        assert!(inner_req.get("tools").is_none());

        // 2. Gemini 原生模型必须严格保留 responseSchema 与 responseMimeType
        let gc = inner_req.get("generationConfig").expect("generationConfig");
        assert!(gc.get("responseSchema").is_some());
        assert_eq!(gc["responseMimeType"], "application/json");

        // 3. contents 不应注入多余提示词
        let parts = inner_req["contents"][0]["parts"].as_array().expect("parts");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["text"], "Return a structured object");
    }

    #[test]
    fn test_claude_model_without_signature_pure_text_degrades_issue_3718() {
        // 当模型为 Claude 时，若该轮只有思考内容而无其他部件且无签名，
        // 必须降级为普通正文，不可带 thought: true
        let mut contents = vec![
            json!({
                "role": "user",
                "parts": [{"text": "query"}]
            }),
            json!({
                "role": "model",
                "parts": [
                    {
                        "text": "thinking without sig",
                        "thought": true
                    }
                ]
            }),
        ];

        InboundThinkingPipeline::process_contents(
            &mut contents,
            "claude-sonnet-4-6",
            true,
            None,
            false,
        );

        let model_parts = contents[1]["parts"].as_array().expect("parts array");
        assert_eq!(model_parts.len(), 1);
        assert_eq!(model_parts[0]["text"], "thinking without sig");
        assert!(
            model_parts[0].get("thought").is_none(),
            "纯思考且无签名时必须降级为普通文本，不可带 thought: true"
        );
    }

    #[test]
    fn test_claude_thinking_budget_clamped_to_1024() {
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "hi"}]
                }
            ],
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 512
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "claude-sonnet-4-6",
            None,
        );

        let gc = inner_req.get("generationConfig").expect("generationConfig");
        let tc = gc.get("thinkingConfig").expect("thinkingConfig");
        assert_eq!(
            tc["thinkingBudget"], 1024,
            "Claude 目标模型思考预算低于 1024 时必须自动提升至 1024"
        );
    }

    #[test]
    fn test_gemini_thinking_budget_preserves_lower_value() {
        let mut inner_req = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [{"text": "hi"}]
                }
            ],
            "generationConfig": {
                "thinkingConfig": {
                    "includeThoughts": true,
                    "thinkingBudget": 1000
                }
            }
        });

        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut inner_req,
            "gemini-3.8-flash-low",
            None,
        );

        let gc = inner_req.get("generationConfig").expect("generationConfig");
        let tc = gc.get("thinkingConfig").expect("thinkingConfig");
        assert_eq!(
            tc["thinkingBudget"], 1000,
            "Gemini 模型思考预算允许 1000，不得强制改写为 1024"
        );
    }

    #[test]
    fn test_strip_signatures_for_retry_removes_known_keys_only() {
        let mut body = json!({
            "request": {
                "contents": [
                    {
                        "role": "model",
                        "parts": [
                            { "text": "think", "thought": true, "thoughtSignature": "sig_a" },
                            { "functionCall": { "name": "f", "args": {} }, "thoughtSignature": "sig_b" },
                            { "text": "hi", "thought_signature": "sig_c" },
                            { "functionResponse": { "name": "f", "response": { "signature": "business_data" } } },
                            { "functionCall": { "name": "g", "args": {} }, "thoughtSignature": "c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I=" }
                        ]
                    },
                    { "role": "user", "parts": [{ "text": "go" }] }
                ],
                "systemInstruction": {
                    "parts": [{ "text": "sys", "thoughtSignature": "sig_d" }]
                }
            }
        });

        let stripped =
            InboundThinkingPipeline::strip_signatures_for_retry(&mut body, None, "gemini-3.0-pro");
        assert_eq!(
            stripped, 4,
            "should strip thought + tool + system signatures"
        );

        let serialized = body.to_string();
        assert!(!serialized.contains("sig_a"));
        assert!(!serialized.contains("sig_b"));
        assert!(!serialized.contains("sig_c"));
        assert!(!serialized.contains("sig_d"));
        // 官方哨兵必须保留，且失去真实签名的工具调用应回填哨兵
        assert!(serialized.contains("c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I="));
        assert_eq!(
            serialized
                .matches("c2tpcF90aG91Z2h0X3NpZ25hdHVyZV92YWxpZGF0b3I=")
                .count(),
            2,
            "real tool signature must be replaced by sentinel; existing sentinel must be preserved"
        );
        // 思考块降级为普通正文：保留内容，但去掉 thought 标记与签名
        assert!(!serialized.contains("\"thought\":true"));
        assert!(serialized.contains("\"text\":\"think\""));
        assert!(serialized.contains("business_data"));

        // 幂等：二次清洗不应再计数
        assert_eq!(
            InboundThinkingPipeline::strip_signatures_for_retry(&mut body, None, "gemini-3.0-pro",),
            0
        );
    }

    #[test]
    fn test_strip_signatures_for_retry_degrades_thought_for_claude_target() {
        let mut body = json!({
            "request": {
                "contents": [
                    {
                        "role": "model",
                        "parts": [
                            { "text": "thinking", "thought": true, "thoughtSignature": "sig_t" },
                            { "text": "answer", "thoughtSignature": "sig_a" }
                        ]
                    },
                    {
                        "role": "model",
                        "parts": [
                            { "text": "pure thought", "thought": true, "thoughtSignature": "sig_p" }
                        ]
                    },
                    { "role": "user", "parts": [{ "text": "next" }] }
                ]
            }
        });

        let stripped = InboundThinkingPipeline::strip_signatures_for_retry(
            &mut body,
            None,
            "claude-sonnet-4-6",
        );
        assert_eq!(stripped, 3);

        let contents = body["request"]["contents"].as_array().unwrap();
        // 思考块降级为正文，不再删除整轮
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[0]["parts"].as_array().unwrap().len(), 2);
        assert_eq!(contents[0]["parts"][0]["text"], "thinking");
        assert_eq!(contents[0]["parts"][1]["text"], "answer");
        assert!(contents[0]["parts"][0].get("thought").is_none());
        assert!(contents[0]["parts"][0].get("thoughtSignature").is_none());
        assert_eq!(contents[1]["parts"][0]["text"], "pure thought");
        assert!(contents[1]["parts"][0].get("thought").is_none());
        assert!(contents[2]["parts"][0].get("thought").is_none());
    }

    #[test]
    fn test_sanitize_inbound_signatures_prefilters_by_target_family() {
        use crate::proxy::thinking_store::SENTINEL_SIGNATURE;
        let gemini_sig = "Ep4MCpsMARFNMg9NDlK9RXXz5Mzq9mniX9KSQBBzbUx3k85w/qDgtcE+28NH+1EvPeULAprqUquvYXGMzUXGy1xJoMnqdkC4vqebuhyd2Xhs0oz+OhqcOTwLhGYOG0KBKQ87Hfw4q/sMCSgf2gz4vFMa6V6kKMJepYlPXKFJJF4ok+W6lUt3PfYln8K9Dh7wB/40iHiZ2BnJd++6hfUwu9Bz1n795S50l0yCj84EaSCDDF334Erxq7Fo";
        let claude_sig = "Y2xhdWRl"; // base64("claude")

        let mut body = json!({"contents":[{"role":"model","parts":[
            {"text":"t1","thought":true,"thoughtSignature":gemini_sig},
            {"text":"t2","thought":true,"thoughtSignature":claude_sig},
            {"text":"a","thoughtSignature":"short"},
            {"functionCall":{"name":"f"},"thoughtSignature":gemini_sig},
            {"functionCall":{"name":"g"},"thoughtSignature":claude_sig},
            {"functionCall":{"name":"h"},"thoughtSignature":SENTINEL_SIGNATURE}
        ]}]});

        // Gemini 目标：保留 Gemini 签名 + 哨兵，剔除 Claude/过短签名
        let stripped =
            InboundThinkingPipeline::sanitize_inbound_signatures(&mut body, "gemini-3.0-pro");
        assert_eq!(stripped, 3);
        let parts = body["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["thoughtSignature"], gemini_sig);
        assert!(parts[1].get("thoughtSignature").is_none());
        assert!(parts[2].get("thoughtSignature").is_none());
        assert_eq!(parts[3]["thoughtSignature"], gemini_sig);
        assert!(parts[4].get("thoughtSignature").is_none());
        assert_eq!(parts[5]["thoughtSignature"], SENTINEL_SIGNATURE);
        // 思考文本保留
        assert_eq!(parts[0]["text"], "t1");
        // 幂等：第二次预过滤不应再产生任何剥离
        let stripped_again =
            InboundThinkingPipeline::sanitize_inbound_signatures(&mut body, "gemini-3.0-pro");
        assert_eq!(stripped_again, 0);

        // Claude 目标：只保留 Claude 签名，剔除 Gemini/哨兵/过短签名
        let mut body2 = json!({"contents":[{"role":"model","parts":[
            {"text":"t","thought":true,"thoughtSignature":gemini_sig},
            {"text":"u","thought":true,"thoughtSignature":claude_sig},
            {"functionCall":{"name":"f"},"thoughtSignature":gemini_sig},
            {"functionCall":{"name":"g"},"thoughtSignature":claude_sig},
            {"functionCall":{"name":"h"},"thoughtSignature":SENTINEL_SIGNATURE}
        ]}]});
        let stripped2 =
            InboundThinkingPipeline::sanitize_inbound_signatures(&mut body2, "claude-sonnet-4-6");
        assert_eq!(stripped2, 3);
        let stripped2_again =
            InboundThinkingPipeline::sanitize_inbound_signatures(&mut body2, "claude-sonnet-4-6");
        assert_eq!(stripped2_again, 0);
        let parts2 = body2["contents"][0]["parts"].as_array().unwrap();
        assert!(parts2[0].get("thoughtSignature").is_none());
        assert_eq!(parts2[1]["thoughtSignature"], claude_sig);
        assert!(parts2[2].get("thoughtSignature").is_none());
        assert_eq!(parts2[3]["thoughtSignature"], claude_sig);
        assert!(parts2[4].get("thoughtSignature").is_none());
    }

    #[test]
    fn test_configure_inbound_thinking_preserves_token_model_limit_and_xhigh_level() {
        let mut token = crate::proxy::token_manager::ProxyToken {
            account_id: "g4_limit_test".to_string(),
            priority: crate::models::account::default_priority(),
            model_priorities: std::collections::HashMap::new(),
            access_token: "atk".to_string(),
            refresh_token: "rtk".to_string(),
            expires_in: 3600,
            timestamp: chrono::Utc::now().timestamp() + 3600,
            email: "g4@test.com".to_string(),
            account_path: std::path::PathBuf::from("/tmp/g4"),
            project_id: None,
            subscription_tier: Some("PRO".to_string()),
            remaining_quota: Some(100),
            protected_models: std::collections::HashSet::new(),
            forbidden_models: std::collections::HashSet::new(),
            reset_time: None,
            weekly_reset_time: None,
            validation_blocked: false,
            validation_blocked_until: 0,
            validation_url: None,
            model_quotas: std::collections::HashMap::new(),
            model_limits: std::collections::HashMap::from([(
                "gemini-4-helium-xhigh".to_string(),
                262144u64,
            )]),
            available_models: std::collections::HashSet::new(),
            model_metadata: std::collections::HashMap::new(),
            model_reset_times: std::collections::HashMap::new(),
            model_weekly_reset_times: std::collections::HashMap::new(),
            model_quota_windows: std::collections::HashMap::new(),
            is_gcp_tos: false,
            raw_tier: None,
            model_access: None,
        };

        let mut gen_cfg = json!({"maxOutputTokens": 200000});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-helium-xhigh",
            &mut gen_cfg,
            ClientThinkingSwitch::Default,
            None,
            None,
            Some(&token),
        );
        // Must preserve upstream 262144 ceiling rather than clamping down to default 65536
        assert_eq!(gen_cfg["maxOutputTokens"], 200000);

        // Bare model without catalog entry falls back cleanly via base limit in token.model_limits
        token
            .model_limits
            .insert("gemini-4-helium".to_string(), 262144u64);
        let mut bare_cfg = json!({"maxOutputTokens": 300000});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-helium",
            &mut bare_cfg,
            ClientThinkingSwitch::Default,
            Some("xhigh"),
            None,
            Some(&token),
        );
        assert_eq!(bare_cfg["maxOutputTokens"], 262144);

        // Cataloged -xhigh model (official thinkingLevel=100) emits numeric 100 and respects token.model_limits
        token
            .model_limits
            .insert("gemini-4-hydrogen-xhigh".to_string(), 262144u64);
        let mut xhigh_cfg = json!({"maxOutputTokens": 262144});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-hydrogen-xhigh",
            &mut xhigh_cfg,
            ClientThinkingSwitch::Default,
            None,
            None,
            Some(&token),
        );
        assert_eq!(xhigh_cfg["maxOutputTokens"], 262144);
        assert_eq!(xhigh_cfg["thinkingConfig"]["thinkingLevel"], json!(100));

        // Cataloged 1/2/3 Hydrogen variants map to LOW / MEDIUM / HIGH
        for (model_id, expected_level) in [
            ("gemini-4-hydrogen-low", "LOW"),
            ("gemini-4-hydrogen-medium", "MEDIUM"),
            ("gemini-4-hydrogen-high", "HIGH"),
        ] {
            let mut tier_cfg = json!({"maxOutputTokens": 262144});
            InboundThinkingPipeline::configure_inbound_thinking(
                model_id,
                &mut tier_cfg,
                ClientThinkingSwitch::Default,
                None,
                None,
                Some(&token),
            );
            assert_eq!(
                tier_cfg["thinkingConfig"]["thinkingLevel"],
                json!(expected_level)
            );
        }

        // Dynamic catalog entry with numeric thinkingLevel=100 (live upstream xhigh format) resolves bare model to 100
        let mut helium_info = crate::models::OfficialModelCatalog::default_model();
        helium_info.display_name = Some("Gemini 4 Helium (XHigh)".to_string());
        helium_info.model = "MODEL_HELIUM".to_string();
        helium_info.max_output_tokens = Some(262144);
        helium_info.thinking_level = Some("100".to_string());
        crate::models::OfficialModelCatalog::update(std::collections::HashMap::from([(
            "gemini-4-helium-xhigh".to_string(),
            helium_info,
        )]));
        let mut live_xhigh_bare_cfg = json!({"maxOutputTokens": 300000});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-helium",
            &mut live_xhigh_bare_cfg,
            ClientThinkingSwitch::Default,
            Some("100"),
            None,
            Some(&token),
        );
        assert_eq!(live_xhigh_bare_cfg["maxOutputTokens"], 262144);
        assert_eq!(
            live_xhigh_bare_cfg["thinkingConfig"]["thinkingLevel"],
            json!(100)
        );

        // Numeric & string extraction helper handles both wire formats cleanly
        assert_eq!(
            extract_thinking_level_str(&json!(100)).as_deref(),
            Some("100")
        );
        assert_eq!(
            extract_thinking_level_str(&json!("XHIGH")).as_deref(),
            Some("XHIGH")
        );

        // Explicit "xhigh" catalog/client field preserves "XHIGH" instead of merging into "HIGH",
        // while 3-tier capped models (e.g. gemini-3.8-flash-tiered = "3") stay safely at "HIGH".
        let mut future_xhigh = crate::models::OfficialModelCatalog::default_model();
        future_xhigh.model = "MODEL_FUTURE_XHIGH".to_string();
        future_xhigh.thinking_level = Some("XHIGH".to_string());
        crate::models::OfficialModelCatalog::update(std::collections::HashMap::from([(
            "gemini-5-test-xhigh".to_string(),
            future_xhigh,
        )]));
        let mut future_cfg = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-5-test-xhigh",
            &mut future_cfg,
            ClientThinkingSwitch::Default,
            Some("xhigh"),
            None,
            None,
        );
        assert_eq!(future_cfg["thinkingConfig"]["thinkingLevel"], json!(100));
    }

    #[test]
    fn test_pure_text_turns_after_function_responses_keep_distinct_signatures_on_gemini() {
        let session_id = format!("t:inbound-fr-plaintext-{}", uuid::Uuid::new_v4());
        let _ = crate::modules::proxy_db::delete_thinking_records_for_session(&session_id);

        let tool_sig_1 = format!("EsID{}", "a".repeat(56));
        let text_sig_1 = format!("EtgD{}", "b".repeat(56));
        let tool_sig_2 = format!("EuID{}", "c".repeat(56));
        let text_sig_2 = format!("EvID{}", "d".repeat(56));

        // Cycle 1: tool call -> tool response #1 -> outbound pure-text allow #1
        let mut req1_contents = vec![
            json!({ "role": "user", "parts": [{ "text": "Check cmd 1" }] }),
            json!({
                "role": "model",
                "parts": [
                    { "functionCall": { "id": "call_1", "name": "bash", "args": { "cmd": "ls" } }, "thoughtSignature": tool_sig_1 }
                ]
            }),
            json!({
                "role": "user",
                "parts": [{ "functionResponse": { "id": "call_1", "name": "bash", "response": { "output": "file1" } } }]
            }),
        ];
        InboundThinkingPipeline::process_contents(
            &mut req1_contents,
            "gemini-4-hydrogen-low",
            true,
            Some(&session_id),
            false,
        );
        // Gemini normalizes functionResponse role from "user" to "model"
        assert_eq!(req1_contents[2]["role"], "model");
        crate::proxy::thinking_store::capture_gemini_response_with_preceding(
            &session_id,
            &json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "text": r#"{"outcome":"allow"}"#, "thoughtSignature": text_sig_1 }]
                    }
                }]
            }),
            req1_contents.last(),
        );

        // Cycle 2: tool call -> tool response #2 -> outbound pure-text allow #2
        let mut req2_contents = vec![
            json!({ "role": "user", "parts": [{ "text": "Check cmd 1" }] }),
            json!({
                "role": "model",
                "parts": [{ "functionCall": { "id": "call_1", "name": "bash", "args": { "cmd": "ls" } } }]
            }),
            json!({
                "role": "user",
                "parts": [{ "functionResponse": { "id": "call_1", "name": "bash", "response": { "output": "file1" } } }]
            }),
            json!({
                "role": "model",
                "parts": [{ "text": r#"{"outcome":"allow"}"# }]
            }),
            json!({ "role": "user", "parts": [{ "text": "Check cmd 2" }] }),
            json!({
                "role": "model",
                "parts": [
                    { "functionCall": { "id": "call_2", "name": "bash", "args": { "cmd": "pwd" } }, "thoughtSignature": tool_sig_2 }
                ]
            }),
            json!({
                "role": "user",
                "parts": [{ "functionResponse": { "id": "call_2", "name": "bash", "response": { "output": "/tmp" } } }]
            }),
        ];
        InboundThinkingPipeline::process_contents(
            &mut req2_contents,
            "gemini-4-hydrogen-low",
            true,
            Some(&session_id),
            false,
        );
        assert_eq!(req2_contents[3]["parts"][0]["thoughtSignature"], text_sig_1);
        assert_eq!(req2_contents[6]["role"], "model");
        crate::proxy::thinking_store::capture_gemini_response_with_preceding(
            &session_id,
            &json!({
                "candidates": [{
                    "content": {
                        "parts": [{ "text": r#"{"outcome":"allow"}"#, "thoughtSignature": text_sig_2 }]
                    }
                }]
            }),
            req2_contents.last(),
        );

        // Cycle 3: both pure-text turns following distinct functionResponses must restore their own signatures
        let mut req3_contents = vec![
            json!({ "role": "user", "parts": [{ "text": "Check cmd 1" }] }),
            json!({
                "role": "model",
                "parts": [{ "functionCall": { "id": "call_1", "name": "bash", "args": { "cmd": "ls" } } }]
            }),
            json!({
                "role": "user",
                "parts": [{ "functionResponse": { "id": "call_1", "name": "bash", "response": { "output": "file1" } } }]
            }),
            json!({
                "role": "model",
                "parts": [{ "text": r#"{"outcome":"allow"}"# }]
            }),
            json!({ "role": "user", "parts": [{ "text": "Check cmd 2" }] }),
            json!({
                "role": "model",
                "parts": [{ "functionCall": { "id": "call_2", "name": "bash", "args": { "cmd": "pwd" } } }]
            }),
            json!({
                "role": "user",
                "parts": [{ "functionResponse": { "id": "call_2", "name": "bash", "response": { "output": "/tmp" } } }]
            }),
            json!({
                "role": "model",
                "parts": [{ "text": r#"{"outcome":"allow"}"# }]
            }),
            json!({ "role": "user", "parts": [{ "text": "Next" }] }),
        ];
        InboundThinkingPipeline::process_contents(
            &mut req3_contents,
            "gemini-4-hydrogen-low",
            true,
            Some(&session_id),
            false,
        );
        assert_eq!(req3_contents[3]["parts"][0]["thoughtSignature"], text_sig_1);
        assert_eq!(req3_contents[7]["parts"][0]["thoughtSignature"], text_sig_2);

        let _ = crate::modules::proxy_db::delete_thinking_records_for_session(&session_id);
        crate::proxy::thinking_store::ThinkingStore::global().end_session(&session_id);
    }

    #[test]
    fn test_try_promote_to_high_capacity_issue_4006() {
        // Case 1: flash-lite 不支持 -high 档位且仅支持 LOW 思考档，禁止升档
        let mut lite_body = json!({
            "model": "gemini-3.5-flash-lite",
            "generationConfig": {
                "thinkingConfig": { "thinkingLevel": "LOW" }
            }
        });
        assert!(!InboundThinkingPipeline::try_promote_to_high_capacity(
            &mut lite_body
        ));
        assert_eq!(lite_body["model"], "gemini-3.5-flash-lite");
        assert_eq!(
            lite_body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "LOW"
        );

        // Case 2: 已是 high / xhigh / max / extreme 档位的模型，禁止再次升档
        let mut xhigh_body = json!({
            "model": "gemini-3.8-pro-xhigh",
            "generationConfig": {
                "thinkingConfig": { "thinkingLevel": "XHIGH" }
            }
        });
        assert!(!InboundThinkingPipeline::try_promote_to_high_capacity(
            &mut xhigh_body
        ));
        assert_eq!(xhigh_body["model"], "gemini-3.8-pro-xhigh");

        // Case 3: 图像与嵌入模型，禁止升档
        let mut imagen_body = json!({ "model": "imagen-3.0-generate-002" });
        assert!(!InboundThinkingPipeline::try_promote_to_high_capacity(
            &mut imagen_body
        ));

        let mut embed_body = json!({ "model": "text-embedding-004" });
        assert!(!InboundThinkingPipeline::try_promote_to_high_capacity(
            &mut embed_body
        ));

        // Case 4: 标准 flash / pro 或带 medium/low/tiered 后缀的模型，正常升档为 -high 并设置 thinkingLevel 为 HIGH
        let mut flash_body = json!({
            "model": "gemini-3.0-flash",
            "generationConfig": {
                "thinkingConfig": { "thinkingLevel": "MEDIUM" }
            }
        });
        assert!(InboundThinkingPipeline::try_promote_to_high_capacity(
            &mut flash_body
        ));
        assert_eq!(flash_body["model"], "gemini-3.0-flash-high");
        assert_eq!(
            flash_body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );

        let mut pro_medium_body = json!({
            "model": "gemini-3.8-pro-medium",
            "generationConfig": {
                "thinkingConfig": { "thinkingLevel": "MEDIUM" }
            }
        });
        assert!(InboundThinkingPipeline::try_promote_to_high_capacity(
            &mut pro_medium_body
        ));
        assert_eq!(pro_medium_body["model"], "gemini-3.8-pro-high");
        assert_eq!(
            pro_medium_body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
    }

    #[test]
    fn test_issue_4019_bug04_thinking_level_structured_output_content_headroom() {
        // [Issue #4019 BUG-04]
        // 验证 gemini-3.8-flash-high (thinkingLevel=HIGH) 在小 max_tokens (512) 配合结构化 JSON 输出时，
        // 自动扩充 maxOutputTokens 为正文保留充足余量，防止思维链耗尽预算导致 JSON 截断破损。
        let mut cfg = json!({
            "maxOutputTokens": 512,
            "responseMimeType": "application/json"
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-high",
            &mut cfg,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        assert_eq!(
            cfg["thinkingConfig"]["thinkingLevel"], "HIGH",
            "thinkingLevel 应正确保持 HIGH"
        );
        // 1024 (HIGH 思考储备) + 512 (用户期望正文) = 1536
        assert_eq!(
            cfg["maxOutputTokens"], 1536,
            "maxOutputTokens 应从 512 自动扩充为 1536 以保障 JSON 正文预算"
        );

        // 验证极小 max_tokens (20) 场景：正文至少保底 256 tokens 满足基础 JSON 闭合
        let mut cfg_tiny = json!({
            "maxOutputTokens": 20,
            "responseMimeType": "application/json"
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-high",
            &mut cfg_tiny,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        // 1024 + 256 = 1280
        assert_eq!(
            cfg_tiny["maxOutputTokens"], 1280,
            "极小 max_tokens 下结构化输出应保底 1280 tokens"
        );

        // 验证已具备充足预算场景 (8192 > 1024+512) 不做不必要修改
        let mut cfg_large = json!({
            "maxOutputTokens": 8192,
            "responseMimeType": "application/json"
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-high",
            &mut cfg_large,
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        assert_eq!(cfg_large["maxOutputTokens"], 8192);
    }

    #[test]
    fn test_gemini4_har_thinking_level_256k_and_disabled_channel() {
        // 1. gemini-4-neon-xhigh & gemini-pro-orchestrator-neon: integer 100 thinkingLevel, no thinkingBudget, 262144 maxOutputTokens
        let mut neon_xhigh_body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }],
            "generationConfig": {}
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-neon-xhigh",
            neon_xhigh_body.get_mut("generationConfig").unwrap(),
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut neon_xhigh_body,
            "gemini-4-neon-xhigh",
            Some("agent/test/1/t/1"),
        );
        assert_eq!(
            neon_xhigh_body["generationConfig"]["thinkingConfig"],
            json!({ "includeThoughts": true, "thinkingLevel": 100 })
        );
        assert_eq!(
            neon_xhigh_body["generationConfig"]["maxOutputTokens"],
            262144
        );
        assert_eq!(
            neon_xhigh_body["labels"]["model_enum"],
            "MODEL_PLACEHOLDER_M535"
        );

        let mut orch_neon_body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "plan" }] }],
            "generationConfig": {}
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-pro-orchestrator-neon",
            orch_neon_body.get_mut("generationConfig").unwrap(),
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut orch_neon_body,
            "gemini-pro-orchestrator-neon",
            Some("agent/test/1/t/1"),
        );
        assert_eq!(
            orch_neon_body["generationConfig"]["thinkingConfig"],
            json!({ "includeThoughts": true, "thinkingLevel": 100 })
        );
        assert_eq!(
            orch_neon_body["generationConfig"]["maxOutputTokens"],
            262144
        );
        assert_eq!(
            orch_neon_body["labels"]["model_enum"],
            "MODEL_PLACEHOLDER_M537"
        );

        // 2. gemini-4-neon-high & gemini-4-hydrogen-medium: string HIGH / MEDIUM, 262144 maxOutputTokens
        let mut neon_high_body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": {}
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-neon-high",
            neon_high_body.get_mut("generationConfig").unwrap(),
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut neon_high_body,
            "gemini-4-neon-high",
            Some("agent/test/1/t/2"),
        );
        assert_eq!(
            neon_high_body["generationConfig"]["thinkingConfig"],
            json!({ "includeThoughts": true, "thinkingLevel": "HIGH" })
        );
        assert_eq!(
            neon_high_body["generationConfig"]["maxOutputTokens"],
            262144
        );

        let mut hy_med_body = json!({
            "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
            "generationConfig": {}
        });
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-hydrogen-medium",
            hy_med_body.get_mut("generationConfig").unwrap(),
            ClientThinkingSwitch::Default,
            None,
            None,
            None,
        );
        InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
            &mut hy_med_body,
            "gemini-4-hydrogen-medium",
            Some("agent/test/1/t/3"),
        );
        assert_eq!(
            hy_med_body["generationConfig"]["thinkingConfig"],
            json!({ "includeThoughts": true, "thinkingLevel": "MEDIUM" })
        );
        assert_eq!(hy_med_body["generationConfig"]["maxOutputTokens"], 262144);

        // 3. ClientThinkingSwitch::Disabled preserves channel purity:
        //    - thinkingLevel-only models emit includeThoughts:false + thinkingLevel (never thinkingBudget: 0)
        //    - budget-channel models (Claude 4.6) still emit thinkingBudget: 0
        let mut disabled_neon_gc = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-neon-high",
            &mut disabled_neon_gc,
            ClientThinkingSwitch::Disabled,
            Some("none"),
            None,
            None,
        );
        assert_eq!(
            disabled_neon_gc["thinkingConfig"],
            json!({ "includeThoughts": false, "thinkingLevel": "LOW" })
        );
        assert!(disabled_neon_gc["thinkingConfig"]
            .get("thinkingBudget")
            .is_none());

        let mut disabled_flash_lite_gc = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.5-flash-lite",
            &mut disabled_flash_lite_gc,
            ClientThinkingSwitch::Disabled,
            Some("none"),
            None,
            None,
        );
        assert_eq!(
            disabled_flash_lite_gc["thinkingConfig"],
            json!({ "includeThoughts": false, "thinkingLevel": "MINIMAL" })
        );
        assert!(disabled_flash_lite_gc["thinkingConfig"]
            .get("thinkingBudget")
            .is_none());

        let mut disabled_claude_gc = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "claude-opus-4-6-thinking",
            &mut disabled_claude_gc,
            ClientThinkingSwitch::Disabled,
            None,
            Some(0),
            None,
        );
        assert_eq!(
            disabled_claude_gc["thinkingConfig"],
            json!({ "includeThoughts": false, "thinkingBudget": 0 })
        );

        // 4. Explicit client effort "minimal" on bare/adaptive level model maps to "MINIMAL"
        let mut minimal_gc = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-3.8-flash-tiered",
            &mut minimal_gc,
            ClientThinkingSwitch::Enabled,
            Some("minimal"),
            None,
            None,
        );
        assert_eq!(
            minimal_gc["thinkingConfig"],
            json!({ "includeThoughts": true, "thinkingLevel": "MINIMAL" })
        );
    }

    #[test]
    fn test_try_degrade_thinking_step_progressive_and_model_enum_sync() {
        // 1. Progressive degradation on gemini-4-hydrogen-high:
        //    step 1: high -> medium (M526), step 2: medium -> low (M527), step 3: no-op (false)
        let mut body = json!({
            "model": "gemini-4-hydrogen-high",
            "labels": { "model_enum": "MODEL_PLACEHOLDER_M525" },
            "request": {
                "generationConfig": {
                    "thinkingConfig": {
                        "includeThoughts": true,
                        "thinkingLevel": "HIGH"
                    }
                }
            }
        });

        assert!(InboundThinkingPipeline::try_degrade_thinking_step(
            &mut body, true
        ));
        assert_eq!(body["model"], "gemini-4-hydrogen-medium");
        assert_eq!(body["labels"]["model_enum"], "MODEL_PLACEHOLDER_M526");
        assert_eq!(
            body["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MEDIUM"
        );

        assert!(InboundThinkingPipeline::try_degrade_thinking_step(
            &mut body, true
        ));
        assert_eq!(body["model"], "gemini-4-hydrogen-low");
        assert_eq!(body["labels"]["model_enum"], "MODEL_PLACEHOLDER_M527");
        assert_eq!(
            body["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "LOW"
        );

        // Already at LOW & -low: no further step-down
        assert!(!InboundThinkingPipeline::try_degrade_thinking_step(
            &mut body, true
        ));

        // 2. Non-suffixed model (gemini-pro-orchestrator-neon) preserves model name while stepping thinkingLevel
        let mut orch_body = json!({
            "model": "gemini-pro-orchestrator-neon",
            "labels": { "model_enum": "MODEL_PLACEHOLDER_M537" },
            "request": {
                "generationConfig": {
                    "thinkingConfig": {
                        "includeThoughts": true,
                        "thinkingLevel": 100
                    }
                }
            }
        });
        assert!(InboundThinkingPipeline::try_degrade_thinking_step(
            &mut orch_body,
            true
        ));
        assert_eq!(orch_body["model"], "gemini-pro-orchestrator-neon");
        assert_eq!(orch_body["labels"]["model_enum"], "MODEL_PLACEHOLDER_M537");
        assert_eq!(
            orch_body["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
        assert!(InboundThinkingPipeline::try_degrade_thinking_step(
            &mut orch_body,
            true
        ));
        assert_eq!(
            orch_body["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "MEDIUM"
        );
        assert!(InboundThinkingPipeline::try_degrade_thinking_step(
            &mut orch_body,
            true
        ));
        assert_eq!(
            orch_body["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "LOW"
        );
    }

    #[test]
    fn test_compact_gemini_payload_to_budget_stages() {
        // 1. No-op when already under target budget
        let mut small = json!({
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "compact this short chat" }] }
                ]
            }
        });
        assert!(!InboundThinkingPipeline::compact_gemini_payload_to_budget(
            &mut small, 50_000
        ));

        // 2. Stage 1 strips historical thoughts + signatures without dropping conversation turns
        let huge_thought = "t".repeat(40_000); // ~10k tokens
        let huge_sig = "s".repeat(20_000); // ~5k tokens
        let mut stage1_body = json!({
            "request": {
                "generationConfig": {
                    "thinkingConfig": { "includeThoughts": true, "thinkingBudget": 16000 },
                    "maxOutputTokens": 8192
                },
                "contents": [
                    { "role": "user", "parts": [{ "text": "hello" }] },
                    { "role": "model", "parts": [
                        { "thought": true, "text": huge_thought, "thoughtSignature": huge_sig },
                        { "text": "world" }
                    ]},
                    { "role": "user", "parts": [{ "text": "please summarize the conversation" }] }
                ]
            }
        });
        assert!(InboundThinkingPipeline::compact_gemini_payload_to_budget(
            &mut stage1_body,
            5_000
        ));
        let contents1 = stage1_body["request"]["contents"].as_array().unwrap();
        assert_eq!(contents1.len(), 3, "Stage 1 must keep all turns");
        assert!(stage1_body["request"]["generationConfig"]
            .get("thinkingConfig")
            .is_none());
        assert_eq!(contents1[1]["parts"].as_array().unwrap().len(), 1);
        assert_eq!(contents1[1]["parts"][0]["text"], "world");

        // 3. Stage 3 drops oldest safe user boundaries while keeping tool pairing & tail prompt intact
        let big_turn = "x".repeat(40_000); // ~10k tokens per chunk
        let mut stage3_body = json!({
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": big_turn }] },
                    { "role": "model", "parts": [{ "functionCall": { "name": "read", "args": {} } }] },
                    { "role": "user", "parts": [{ "functionResponse": { "name": "read", "response": { "output": big_turn } } }] },
                    { "role": "model", "parts": [{ "text": "read finished" }] },
                    { "role": "user", "parts": [{ "text": "recent user context kept" }] },
                    { "role": "model", "parts": [{ "text": "recent assistant answer" }] },
                    { "role": "user", "parts": [{ "text": "Your task is to create a detailed summary of the conversation so far." }] }
                ]
            }
        });
        assert!(InboundThinkingPipeline::compact_gemini_payload_to_budget(
            &mut stage3_body,
            2_000
        ));
        let contents3 = stage3_body["request"]["contents"].as_array().unwrap();
        assert_eq!(contents3.len(), 3);
        assert_eq!(contents3[0]["role"], "user");
        let kept_first = contents3[0]["parts"][0]["text"].as_str().unwrap();
        assert!(kept_first.contains("Earlier conversation turns were truncated"));
        assert!(kept_first.contains("recent user context kept"));
        // Must not orphan functionResponse at front
        assert!(contents3[0]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p.get("functionResponse").is_none()));
        assert!(contents3.last().unwrap()["parts"][0]["text"]
            .as_str()
            .unwrap()
            .contains("detailed summary"));

        // 4. Stage 4 UTF-8-safe middle truncation when a single gigantic turn exceeds budget
        let cjk_giant = "这是一段超长的中文工具日志输出。".repeat(2_000);
        let mut stage4_body = json!({
            "request": {
                "contents": [
                    {
                        "role": "user",
                        "parts": [
                            { "text": format!("HEAD_KEEP\n{}\nTAIL_COMPACT_INSTRUCTION", cjk_giant) }
                        ]
                    }
                ]
            }
        });
        assert!(InboundThinkingPipeline::compact_gemini_payload_to_budget(
            &mut stage4_body,
            4_500
        ));
        let final_text = stage4_body["request"]["contents"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        assert!(final_text.starts_with("HEAD_KEEP"));
        assert!(final_text.contains("truncated during context compaction"));
        assert!(final_text.ends_with("TAIL_COMPACT_INSTRUCTION"));

        // 5. Gemini target preserves SENTINEL_SIGNATURE on functionCall, merges adjacent turns,
        //    and strips functionResponse.parts media cleanly without inserting text parts.
        let gemini_sig = "G".repeat(16_000);
        let huge_pdf = "A".repeat(40_000);
        let mut gemini_stage = json!({
            "model": "gemini-4-hydrogen",
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "read pdf" }] },
                    { "role": "model", "parts": [{ "thought": true, "text": "t".repeat(12_000) }] },
                    { "role": "user", "parts": [{ "text": "continue" }] },
                    { "role": "model", "parts": [
                        { "functionCall": { "name": "read", "args": {} }, "thoughtSignature": gemini_sig }
                    ]},
                    { "role": "user", "parts": [
                        {
                            "functionResponse": {
                                "name": "read",
                                "response": { "status": "ok" },
                                "parts": [
                                    { "inlineData": { "mimeType": "application/pdf", "data": huge_pdf } }
                                ]
                            }
                        }
                    ]},
                    { "role": "user", "parts": [{ "text": "summarize now" }] }
                ]
            }
        });
        assert!(InboundThinkingPipeline::compact_gemini_payload_to_budget(
            &mut gemini_stage,
            6_000
        ));
        let g_contents = gemini_stage["request"]["contents"].as_array().unwrap();
        // After dropping empty thought-only model turn, the two "user" turns ("read pdf" + "continue") merge cleanly!
        assert_eq!(g_contents[0]["role"], "user");
        assert_ne!(g_contents[1]["role"], "user");
        assert_eq!(
            g_contents[1]["parts"][0]["thoughtSignature"],
            crate::proxy::thinking_store::SENTINEL_SIGNATURE
        );
        let fr = &g_contents[2]["parts"][0]["functionResponse"];
        assert!(fr.get("parts").is_none());
        assert_eq!(fr["response"]["_omitted_multimodal_parts"], 1);

        // 6. Reactive budget helper scales cleanly inside [120k, 750k]
        assert_eq!(
            InboundThinkingPipeline::compute_reactive_compaction_budget(
                980_000,
                Some((1_048_576, 1_055_000))
            ),
            730_525
        );
    }

    #[test]
    fn test_thinking_mode_mapping_single_pass_and_overrides() {
        let _lock = crate::proxy::config::TEST_CONFIG_LOCK.lock().unwrap();
        let prev = crate::proxy::config::get_thinking_budget_config();
        struct ResetGuard(crate::proxy::config::ThinkingBudgetConfig);
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                crate::proxy::config::update_thinking_budget_config(self.0.clone());
            }
        }
        let _guard = ResetGuard(prev);

        // 1. Default config maps "max" -> "xhigh" (level 100 on gemini-4-hydrogen-xhigh)
        crate::proxy::config::update_thinking_budget_config(
            crate::proxy::config::ThinkingBudgetConfig::default(),
        );
        let default_max = resolve_thinking_intent(ClientThinkingSwitch::Enabled, Some("max"));
        assert_eq!(default_max.source_key, "max");
        assert_eq!(default_max.routing_effort.as_deref(), Some("xhigh"));
        assert_eq!(default_max.target_effort.as_deref(), Some("xhigh"));

        let mut gc_max = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-hydrogen-xhigh",
            &mut gc_max,
            ClientThinkingSwitch::Enabled,
            Some("max"),
            None,
            None,
        );
        assert_eq!(
            gc_max["thinkingConfig"],
            json!({ "includeThoughts": true, "thinkingLevel": 100 })
        );

        // 2. Single-pass invariant: low -> medium & medium -> high must NOT chain low -> high
        let mut chained_cfg = crate::proxy::config::ThinkingBudgetConfig::default();
        chained_cfg
            .mode_mapping
            .rules
            .insert("low".to_string(), "medium".to_string());
        chained_cfg
            .mode_mapping
            .rules
            .insert("medium".to_string(), "high".to_string());
        chained_cfg
            .mode_mapping
            .rules
            .insert("off".to_string(), "low".to_string());
        chained_cfg
            .mode_mapping
            .rules
            .insert("default".to_string(), "high".to_string());
        chained_cfg
            .mode_mapping
            .rules
            .insert("high".to_string(), "off".to_string());
        crate::proxy::config::update_thinking_budget_config(chained_cfg.clone());

        let low_intent = resolve_thinking_intent(ClientThinkingSwitch::Enabled, Some("low"));
        assert_eq!(low_intent.routing_effort.as_deref(), Some("medium"));
        let mut gc_low = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-hydrogen-tiered",
            &mut gc_low,
            ClientThinkingSwitch::Enabled,
            Some("low"),
            None,
            None,
        );
        assert_eq!(
            gc_low["thinkingConfig"],
            json!({ "includeThoughts": true, "thinkingLevel": "MEDIUM" })
        );

        // 3. off -> low revives thinking on Disabled switch
        let off_intent = resolve_thinking_intent(ClientThinkingSwitch::Disabled, None);
        assert_eq!(off_intent.switch, ClientThinkingSwitch::Enabled);
        assert_eq!(off_intent.routing_effort.as_deref(), Some("low"));
        let mut gc_off = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-hydrogen-low",
            &mut gc_off,
            ClientThinkingSwitch::Disabled,
            None,
            None,
            None,
        );
        assert_eq!(
            gc_off["thinkingConfig"],
            json!({ "includeThoughts": true, "thinkingLevel": "LOW" })
        );

        // 4. default -> high applies when client omits effort
        let def_intent = resolve_thinking_intent(ClientThinkingSwitch::Default, None);
        assert_eq!(def_intent.switch, ClientThinkingSwitch::Enabled);
        assert_eq!(def_intent.routing_effort.as_deref(), Some("high"));

        // 5. high -> off disables thinking
        let high_intent = resolve_thinking_intent(ClientThinkingSwitch::Enabled, Some("high"));
        assert_eq!(high_intent.switch, ClientThinkingSwitch::Disabled);
        assert_eq!(high_intent.routing_effort.as_deref(), Some("none"));
        let mut gc_high_off = json!({});
        InboundThinkingPipeline::configure_inbound_thinking(
            "gemini-4-hydrogen-low",
            &mut gc_high_off,
            ClientThinkingSwitch::Enabled,
            Some("high"),
            None,
            None,
        );
        assert_eq!(
            gc_high_off["thinkingConfig"],
            json!({ "includeThoughts": false, "thinkingLevel": "LOW" })
        );

        // 6. Disabling mode_mapping.enabled bypasses custom rules
        chained_cfg.mode_mapping.enabled = false;
        crate::proxy::config::update_thinking_budget_config(chained_cfg);
        let bypassed = resolve_thinking_intent(ClientThinkingSwitch::Enabled, Some("low"));
        assert_eq!(bypassed.routing_effort.as_deref(), Some("low"));
        let bypassed_off = resolve_thinking_intent(ClientThinkingSwitch::Disabled, None);
        assert_eq!(bypassed_off.switch, ClientThinkingSwitch::Disabled);
    }

    #[test]
    fn test_gemini_snake_case_thinking_extraction_and_normalization() {
        let _config_lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::proxy::config::update_thinking_budget_config(
            crate::proxy::config::ThinkingBudgetConfig::default(),
        );

        let snake_body = json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generation_config": {
                "thinking_config": {
                    "thinking_level": "LOW",
                    "include_thoughts": true
                }
            }
        });
        let (fields, intent) = extract_gemini_thinking_intent(&snake_body);
        assert!(fields.has_thinking_config);
        assert_eq!(fields.level.as_deref(), Some("LOW"));
        assert_eq!(fields.include_thoughts, Some(true));
        assert_eq!(intent.switch, ClientThinkingSwitch::Enabled);
        assert_eq!(intent.routing_effort.as_deref(), Some("low"));

        let snake_off = json!({
            "request": {
                "generation_config": {
                    "thinking_config": {
                        "thinking_budget": 0,
                        "include_thoughts": false
                    }
                }
            }
        });
        let (off_fields, off_intent) = extract_gemini_thinking_intent(&snake_off);
        assert_eq!(off_fields.budget, Some(0));
        assert_eq!(off_intent.switch, ClientThinkingSwitch::Disabled);
        assert_eq!(off_intent.routing_effort.as_deref(), Some("none"));

        let mut normalized = snake_body.clone();
        normalize_gemini_snake_case_thinking_config(&mut normalized);
        assert!(normalized.get("generation_config").is_none());
        let tc = &normalized["generationConfig"]["thinkingConfig"];
        assert_eq!(tc["thinkingLevel"], "LOW");
        assert_eq!(tc["includeThoughts"], true);
        assert!(tc.get("thinking_level").is_none());
        assert!(tc.get("include_thoughts").is_none());
    }

    #[test]
    fn try_degrade_thinking_budget_does_not_fabricate_nonexistent_medium_model() {
        // gemini-3.1-pro-high 在官方目录中没有 -medium 档位，不得凭空改写成 404 模型名
        let mut body = json!({
            "model": "gemini-3.1-pro-high",
            "request": {
                "generationConfig": {
                    "thinkingConfig": {
                        "thinkingLevel": "HIGH",
                        "includeThoughts": true
                    }
                }
            }
        });
        let degraded = InboundThinkingPipeline::try_degrade_thinking_budget(&mut body);
        assert!(
            degraded,
            "thinkingLevel HIGH -> MEDIUM should still degrade"
        );
        assert_eq!(
            body["model"].as_str(),
            Some("gemini-3.1-pro-high"),
            "must not rewrite gemini-3.1-pro-high to nonexistent gemini-3.1-pro-medium"
        );
        assert_eq!(
            body["request"]["generationConfig"]["thinkingConfig"]["thinkingLevel"].as_str(),
            Some("MEDIUM")
        );
    }
}
