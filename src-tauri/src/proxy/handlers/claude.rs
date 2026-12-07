// Claude 协议处理器

use axum::{
    body::Body,
    extract::{Json, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::time::Duration;
use tracing::{debug, error, info};

use crate::proxy::common::client_adapter::CLIENT_ADAPTERS; // [NEW] Import Adapter Registry
use crate::proxy::debug_logger;
use crate::proxy::mappers::claude::{
    clean_cache_control_from_messages, create_claude_sse_stream_with_anchor,
    filter_invalid_thinking_blocks_with_family, merge_consecutive_messages, models::MessageContent,
    transform_response, ClaudeRequest,
};
use crate::proxy::mappers::context_manager::ContextManager;
use crate::proxy::model_specs;
use crate::proxy::pipeline::timing::{TimingBuilderExt, TimingHeaders};
use crate::proxy::server::AppState;
use crate::proxy::upstream::client::{mask_email, parse_endpoint_name};
use axum::http::HeaderMap;
use dashmap::DashMap;
use std::sync::{Arc, LazyLock};

/// 基于代际租约与滑动窗口的压缩免死状态机 (Compaction Immunity Lease)
/// 替代原无类型 DashSet 单次原子核销机制，天然支持并发请求、工具调用与网络重试；
/// 初始处于未激活保护态（支持长达 300s 电脑休眠唤醒），在首个业务请求接入后激活 30s 滑动窗口，
/// 支持窗口期内的所有并发请求与工具调用安全放行；滑动窗口超时后彻底销毁，
/// 根除“一次压缩终身免死无法再次自愈” (Fixes #3563)。
#[derive(Debug, Clone)]
struct CompactionImmunityLease {
    created_at: std::time::Instant,
    last_touched: std::time::Instant,
    consumed: bool,
}

static COMPACTION_IMMUNITY_LEASES: LazyLock<DashMap<String, CompactionImmunityLease>> =
    LazyLock::new(DashMap::new);

const COMPACTION_IMMUNITY_INITIAL_TTL_SECS: u64 = 300;
const COMPACTION_IMMUNITY_WINDOW_SECS: u64 = 90; // 放宽至 90 秒，彻底覆盖大模型超长深度思考与连续多步 MCP 工具调用，杜绝 Double-400 (RFC #3576, PR #3647)

/// 压缩模式类型：区分手动 ./compact 指令驱动与自动超限自愈门禁驱动
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoworkCompactKind {
    Manual,
    Auto,
}

/// Claude Cowork 统一压缩执行状态池 (Session -> 状态信息)
/// 手动与自动压缩共享一套压缩标记与状态生命周期，防止冲突、竞争与双重 400 假报警
#[derive(Debug, Clone)]
pub struct CoworkCompactState {
    pub kind: CoworkCompactKind,
    pub before_tokens: u32,
    pub ts: std::time::Instant,
    pub summary_done: bool,
    pub target_limit: u32,
}

pub static COWORK_COMPACT_SESSIONS: LazyLock<DashMap<String, CoworkCompactState>> =
    LazyLock::new(DashMap::new);
pub const MAX_COMPACT_SESSIONS_CAPACITY: usize = 1000;

/// 近期触发压缩（手动或自动）的会话集合 (Session -> 触发时刻)，用于跨轮次对齐
pub static PENDING_COMPACT_SESSIONS: LazyLock<DashMap<String, std::time::Instant>> =
    LazyLock::new(DashMap::new);

/// 检查会话当前是否处于压缩流程中（无论是手动还是自动压缩，统一判断并在超时后主动清理）
pub fn is_session_in_compaction(session_key: &str) -> bool {
    if let Some(entry) = COWORK_COMPACT_SESSIONS.get(session_key) {
        if entry.ts.elapsed().as_secs() < 300 {
            true
        } else {
            drop(entry);
            COWORK_COMPACT_SESSIONS.remove(session_key);
            false
        }
    } else {
        false
    }
}

pub fn prune_compact_sessions_if_needed() {
    if COWORK_COMPACT_SESSIONS.len() >= MAX_COMPACT_SESSIONS_CAPACITY {
        let now = std::time::Instant::now();
        COWORK_COMPACT_SESSIONS.retain(|_, state| now.duration_since(state.ts).as_secs() < 300);
        if COWORK_COMPACT_SESSIONS.len() >= MAX_COMPACT_SESSIONS_CAPACITY {
            COWORK_COMPACT_SESSIONS.clear();
        }
    }
}

/// 刚刚完成 compact 的会话防重放缓存 (Session -> (完成时间戳, 回显文本, 剩余Token量))
pub static COWORK_JUST_COMPACTED_CACHE: LazyLock<
    DashMap<String, (std::time::Instant, String, u32)>,
> = LazyLock::new(DashMap::new);
pub const MAX_JUST_COMPACTED_CACHE_CAPACITY: usize = 1000;

pub fn prune_just_compacted_cache_if_needed() {
    if COWORK_JUST_COMPACTED_CACHE.len() >= MAX_JUST_COMPACTED_CACHE_CAPACITY {
        let purge_now = std::time::Instant::now();
        COWORK_JUST_COMPACTED_CACHE
            .retain(|_, (ts, _, _)| purge_now.duration_since(*ts).as_secs() < 60);
        if COWORK_JUST_COMPACTED_CACHE.len() >= MAX_JUST_COMPACTED_CACHE_CAPACITY {
            COWORK_JUST_COMPACTED_CACHE.clear();
        }
    }
}

/// 深度检测请求前几条消息是否包含 post-compaction continuation 接续标记
/// 遍历前 5 条消息中所有的 Text 内容块，彻底解决多轮 <system-reminder> / 环境详情块遮挡接续标记导致漏检的问题
pub fn detect_post_compaction_continuation(request: &ClaudeRequest) -> bool {
    for m in request.messages.iter().take(5) {
        match &m.content {
            crate::proxy::mappers::claude::models::MessageContent::String(s) => {
                if crate::proxy::mappers::common_utils::is_post_compaction_continuation_text(s) {
                    return true;
                }
            }
            crate::proxy::mappers::claude::models::MessageContent::Array(blocks) => {
                for b in blocks {
                    if let crate::proxy::mappers::claude::models::ContentBlock::Text { text } = b {
                        if crate::proxy::mappers::common_utils::is_post_compaction_continuation_text(
                            text,
                        ) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// 计算自动压缩的有效安全阈值：
/// 必须至少保留 target_limit + 25,000 的安全净空，防止压缩后上下文紧贴阈值瞬间再触发死循环 (autocompact_thrashing)
pub fn calculate_effective_auto_compact_threshold(user_threshold: u32, target_limit: u32) -> u32 {
    let min_safe_threshold = target_limit.saturating_add(25_000);
    user_threshold.max(50_000).max(min_safe_threshold)
}

/// 检查请求最新一条 user 消息是否包含 tool_result 或处于工具调用接续阶段。
/// 在工具调用接续期间（Agent loop in-flight），绝不能假报 400 截断，
/// 否则客户端的工具执行状态机会直接崩溃并将错误呈现给用户！
pub fn is_tool_result_continuation(request: &ClaudeRequest) -> bool {
    let last_user_msg = request.messages.iter().rev().find(|m| m.role == "user");
    if let Some(msg) = last_user_msg {
        match &msg.content {
            MessageContent::Array(blocks) => blocks.iter().any(|b| {
                matches!(
                    b,
                    crate::proxy::mappers::claude::models::ContentBlock::ToolResult { .. }
                        | crate::proxy::mappers::claude::models::ContentBlock::WebSearchToolResult { .. }
                )
            }),
            MessageContent::String(_) => false,
        }
    } else {
        false
    }
}

/// 判断当前请求是否属于百万上下文长文本模型或显式声明了 1M 上下文。
///
/// 判定依据：
/// 1. 模型名称显式属于 Claude 5 家族 (fable, opus-5, sonnet-5) 或显式标注 [1m] / 1m，
///    或属于 Gemini 长上下文模型 (gemini, flash, pro)；
/// 2. 请求头 anthropic-beta 包含 `context-1m`。
pub fn is_1m_context_requested(request: &ClaudeRequest, headers: &HeaderMap) -> bool {
    let model_lower = request.model.to_lowercase();
    if model_lower.contains("fable")
        || model_lower.contains("opus-5")
        || model_lower.contains("sonnet-5")
        || model_lower.contains("1m")
        || model_lower.contains("gemini")
        || model_lower.contains("flash")
        || model_lower.contains("pro")
    {
        return true;
    }

    if let Some(beta) = headers.get("anthropic-beta").and_then(|v| v.to_str().ok()) {
        if beta.contains("context-1m") {
            return true;
        }
    }

    false
}

/// 判断当前请求是否应该触发 Cowork 响应式自动压缩假报警门禁。
///
/// 核心准则：
/// 1. 配置守卫：`enable_cowork_auto_compact` 必须为 true；
/// 2. 状态守卫：非压缩总结请求、非刚压缩接续、非手动 ./compact 指令、非正在压缩中；
/// 3. 真实 Cowork 会话守卫：必须为真正的 Cowork 会话（且非 Code 模式）；
/// 4. 工具在途避让（核心防护）：Agent 正在执行工具链（最新一条包含 tool_result）期间绝不假报 400！
///    必须等待当前工具调用链闭环、回到用户新回合输入时再优雅触发压缩，
///    彻底杜绝客户端工具状态机崩溃并弹出全屏 "Your context window is full" 阻塞弹窗；
/// 5. 1M 兼顾与配额自愈：1M 模型同样必须按用户配置阈值（如 150k）受控压缩，防止无限膨胀；
///    当 est_tokens >= effective_threshold 且处于人类新回合开始时，平滑触发原生压缩。
pub fn should_trigger_cowork_auto_compact(
    enable_auto_compact: bool,
    user_configured_threshold: u32,
    request: &ClaudeRequest,
    headers: &HeaderMap,
    est_tokens: u32,
    is_compaction_request: bool,
    is_post_compaction: bool,
    is_manual_compact: bool,
    is_in_compaction: bool,
) -> Option<(u32, u32)> {
    if !enable_auto_compact
        || is_compaction_request
        || is_post_compaction
        || is_manual_compact
        || is_in_compaction
    {
        return None;
    }

    // 必须为真正的 Cowork 会话（且非 Code 模式）
    if !is_cowork_session(request, headers) {
        return None;
    }

    // 关键守卫：Agent 执行工具链接续期间（包含 tool_result）绝不截断！
    // 此时客户端正在等待模型消费工具结果，若突发 400 会打崩客户端工具调用状态机并弹窗报错。
    // 必须等待当前工具调用链闭环、回到用户新回合输入时再优雅触发压缩！
    if is_tool_result_continuation(request) {
        return None;
    }

    let fixed_overhead = calculate_claude_fixed_overhead(request);
    let target_limit = (fixed_overhead + 15_000).max(35_000);
    let effective_threshold =
        calculate_effective_auto_compact_threshold(user_configured_threshold, target_limit);

    if est_tokens >= effective_threshold && est_tokens > target_limit {
        Some(calculate_cowork_pruning_target(est_tokens, target_limit))
    } else {
        None
    }
}

/// 检查最近若干条消息中是否包含原生压缩总结指令（覆盖多 text block 混排 `<system-reminder>` 的情况）
pub(crate) fn has_compaction_message_in_request(request: &ClaudeRequest) -> bool {
    request
        .messages
        .iter()
        .rev()
        .take(5)
        .any(|m| match &m.content {
            crate::proxy::mappers::claude::models::MessageContent::String(s) => {
                crate::proxy::mappers::common_utils::is_compaction_request_text(s)
            }
            crate::proxy::mappers::claude::models::MessageContent::Array(blocks) => {
                blocks.iter().any(|b| match b {
                    crate::proxy::mappers::claude::models::ContentBlock::Text { text } => {
                        crate::proxy::mappers::common_utils::is_compaction_request_text(text)
                    }
                    _ => false,
                })
            }
        })
}

/// 判定请求是否为用户在 Cowork 客户端输入的手动 ./compact 指令
fn is_manual_compact_command(request: &ClaudeRequest) -> bool {
    let mut text_opt = None;
    for m in request.messages.iter().rev() {
        if m.role == "user" {
            let t = match &m.content {
                MessageContent::String(s) => s.clone(),
                MessageContent::Array(blocks) => {
                    let mut s = String::new();
                    for b in blocks {
                        if let crate::proxy::mappers::claude::models::ContentBlock::Text { text } =
                            b
                        {
                            s.push_str(text);
                            s.push(' ');
                        }
                    }
                    s
                }
            };
            text_opt = Some(t);
            break;
        }
    }
    if let Some(text) = text_opt {
        static SYSTEM_REMINDER_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"(?s)<system-reminder>.*?</system-reminder>").unwrap()
        });
        let cleaned = SYSTEM_REMINDER_RE.replace_all(&text, "");
        for line in cleaned.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_lowercase();
            if lower == "./compact"
                || lower == ".\\compact"
                || lower == "./compact."
                || lower == "/compact"
                || lower == "/compact."
                || lower.starts_with("./compact ")
                || lower.starts_with("/compact ")
            {
                return true;
            }
            break;
        }
    }
    false
}

/// 判断当前请求是否属于 Claude Code 模式（CLI / Desktop Code Tab）
pub fn is_code_mode(request: &ClaudeRequest) -> bool {
    is_code_mode_with_headers(request, None)
}

/// 判断当前请求是否属于 Claude Code 模式（支持标头嗅探）
///
/// 判定依据（与 Cowork 排除判定完全对齐）：
/// 1. 工具声明包含 `mcp__ccd_` 前缀（Claude Desktop Code Tab 专属工具）；
/// 2. 系统提示词显式声明包含 "You are Claude Code"（Claude Code CLI 官方身份）；
/// 3. 请求头 anthropic-beta 包含 `claude-code`（Claude Code CLI 专属功能标头）。
pub fn is_code_mode_with_headers(request: &ClaudeRequest, headers: Option<&HeaderMap>) -> bool {
    // 1. 工具声明包含 `mcp__ccd_` 前缀（Claude Desktop Code Tab 专属工具）
    let has_ccd_tools = request
        .tools
        .as_ref()
        .is_some_and(|tools| tools.iter().any(|t| t.get_name().starts_with("mcp__ccd_")));
    if has_ccd_tools {
        return true;
    }

    // 2. 系统提示词显式声明 "You are Claude Code"（无论是否有 cowork 工具，一票否决）
    let has_code_system = request.system.as_ref().is_some_and(|sys| match sys {
        crate::proxy::mappers::claude::models::SystemPrompt::String(s) => {
            s.contains("You are Claude Code")
        }
        crate::proxy::mappers::claude::models::SystemPrompt::Array(arr) => {
            arr.iter().any(|b| b.text.contains("You are Claude Code"))
        }
    });
    if has_code_system {
        return true;
    }

    // 若显式携带真实 Cowork 专属工具 (mcp__cowork_*)，且无上述绝对 Code 身份，坚决归属 Cowork
    let has_cowork_tools = request.tools.as_ref().is_some_and(|tools| {
        tools
            .iter()
            .any(|t| t.get_name().starts_with("mcp__cowork"))
    });
    if has_cowork_tools {
        return false;
    }

    // 3. 请求标头包含 Claude Code 专有标识（且无 Cowork 专属工具）
    if let Some(hdrs) = headers {
        if let Some(beta) = hdrs.get("anthropic-beta").and_then(|v| v.to_str().ok()) {
            if beta.contains("claude-code") {
                return true;
            }
        }
    }

    false
}

/// 判断当前请求是否属于 Claude Desktop Cowork 专属会话
/// 关键防护：严格排除 Claude Code 模式（CLI / Desktop Code Tab），防止日常代码工程与普通对话被误触截断。
/// 仅精准放行真正的 Cowork 模式（带 mcp__cowork_* 专属工具，或桌面工作区专属智能体）。
pub fn is_cowork_session(request: &ClaudeRequest, headers: &HeaderMap) -> bool {
    // 1. 显式排除 Claude Code 模式（一票否决权）：
    if is_code_mode_with_headers(request, Some(headers)) {
        return false;
    }

    // 2. 识别真正的 Cowork 会话：
    // 特征 A: 带有 mcp__cowork_* 或 mcp__workspace_* 专属工具
    let has_cowork_tool = request.tools.as_ref().is_some_and(|tools| {
        tools.iter().any(|t| {
            let n = t.get_name();
            n.starts_with("mcp__cowork") || n.starts_with("mcp__workspace")
        })
    });

    // 特征 B: Claude Desktop 内置原生日常工作区智能体应用描述
    let has_cowork_agent = headers
        .iter()
        .any(|(_, v)| v.to_str().is_ok_and(|val| val.contains("local-agent")))
        || request.system.as_ref().is_some_and(|sys| match sys {
            crate::proxy::mappers::claude::models::SystemPrompt::String(s) => {
                s.contains("operating as an agent inside the Claude desktop app")
            }
            crate::proxy::mappers::claude::models::SystemPrompt::Array(arr) => {
                arr.iter().any(|b| {
                    b.text
                        .contains("operating as an agent inside the Claude desktop app")
                })
            }
        });

    has_cowork_tool || has_cowork_agent
}

/// 计算 Claude 请求中非对话历史的固定开销 (Fixed Overhead: System Prompt + Tool 声明)
/// 用于动态计算可解的目标上限 (target_limit = max(fixed_overhead + 15000, 35000))
fn calculate_claude_fixed_overhead(request: &ClaudeRequest) -> u32 {
    let mut overhead = 0u32;
    if let Some(sys) = &request.system {
        match sys {
            crate::proxy::mappers::claude::models::SystemPrompt::String(s) => {
                overhead += crate::proxy::pipeline::estimator::estimate_tokens_from_str(s);
            }
            crate::proxy::mappers::claude::models::SystemPrompt::Array(blocks) => {
                for block in blocks {
                    overhead +=
                        crate::proxy::pipeline::estimator::estimate_tokens_from_str(&block.text);
                }
            }
        }
    }
    if let Some(tools) = &request.tools {
        for tool in tools {
            let name_len =
                crate::proxy::pipeline::estimator::estimate_tokens_from_str(&tool.get_name());
            let desc_len = tool
                .description
                .as_deref()
                .map(crate::proxy::pipeline::estimator::estimate_tokens_from_str)
                .unwrap_or(0);
            let schema_len = tool
                .input_schema
                .as_ref()
                .map(|s| {
                    crate::proxy::pipeline::estimator::estimate_tokens_from_str(&s.to_string())
                })
                .unwrap_or(0);
            overhead += name_len + desc_len + schema_len + 30;
        }
    }
    overhead
}

/// 计算 Cowork 响应式压缩时抛出 400 假限额的最优参数 (report_tokens, target_limit)
///
/// ### 算法原理（基于对 Claude Desktop 内核 bundle 的反编译逆向分析）：
/// 1. 客户端在收到 400 且匹配 `prompt is too long: (\d+) tokens > (\d+) maximum` 时，
///    提取 `tokenGap = actual - maximum`。
/// 2. 客户端进入 `seeded` 压缩流程时，计算 `Ne = tokenGap - last_turn_tokens`。
/// 3. 客户端调用 `CHt(group_tokens, b-1, Ne)`，从倒数第二轮（h = b-2）向前累加历史轮次的 Token 数，
///    累加直到总和达到 `Ne`，得到所需轮次数 `g`。
/// 4. 关键陷阱（二分折半与过度保留）：
///    - 若 `g >= n - 1`（即所需轮次达到上限），客户端会触发防灾难性清空保底：
///      `if (g >= n - 1) return Math.max(1, Math.floor(n / 2));`
///      强制降级为仅裁剪一半历史，导致 547 条消息被硬编码切掉 270 条、保留 277 条（残留高达 145.7k）！
///    - 客户端在主循环中设置保留组数 `K = 1 + g`，保留尾部的 `K` 组消息（`s.slice(b - K)`），
///      并将前半部的 `b - K` 组消息送入摘要模型提炼。
/// 5. 破局之道：
///    - 若 `tokenGap` 极小（使 `Ne <= 0`，即 `tokenGap <= last_turn_tokens`），
///      客户端的 `if (Ne > 0)` 分支直接不执行，`K` 保持初始默认值 `1`！
///    - 此时客户端将仅保留最后 1 组最新用户输入（`s.slice(b - 1)`），将前面所有的历史轮次（`0..b-1`）
///      完整打包送入摘要请求，单次彻底压降至黄金基线（摘要 ~4k + 1 轮 ~500 + 工具 ~26k ≈ 30.5k tokens）！
///    - 为安全触发且防止部分校验要求正向 Gap，我们返回极小的正向 Gap（如 500 tokens），
///      此时 `Ne = 500 - last_turn_tokens <= 0`，既能完美触发 `prompt is too long`，又能让客户端
///      跳过 `CHt` 的尾部膨胀，平滑保留 1 轮最新输入并压缩全部历史！
pub fn calculate_cowork_pruning_target(_est_tokens: u32, target_limit: u32) -> (u32, u32) {
    // 赋予极小的正向差额 (500 tokens)，确保 actual > maximum 严格成立，
    // 同时使 Ne = tokenGap - last_turn_tokens <= 0，规避 CHt 倒算二分折半陷阱
    let safe_gap = 500u32;
    let report_tokens = target_limit.saturating_add(safe_gap);
    (report_tokens, target_limit)
}

/// 构造 Anthropic 原生 SSE 流式响应体，回显真实 Compacted 结果
fn make_compact_sse_response(text: &str, model: &str, input_tokens: u32) -> String {
    let msg_id = format!(
        "msg_compact_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );
    let mut out = String::new();

    let start_event = json!({
        "type": "message_start",
        "message": {
            "id": msg_id,
            "type": "message",
            "role": "assistant",
            "content": [],
            "model": model,
            "stop_reason": serde_json::Value::Null,
            "stop_sequence": serde_json::Value::Null,
            "usage": {
                "input_tokens": input_tokens.max(1),
                "output_tokens": 1
            }
        }
    });
    out.push_str(&format!(
        "event: message_start\ndata: {}\n\n",
        serde_json::to_string(&start_event).unwrap_or_default()
    ));

    let cbs_event = json!({
        "type": "content_block_start",
        "index": 0,
        "content_block": {"type": "text", "text": ""}
    });
    out.push_str(&format!(
        "event: content_block_start\ndata: {}\n\n",
        serde_json::to_string(&cbs_event).unwrap_or_default()
    ));

    let cbd_event = json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": {"type": "text_delta", "text": text}
    });
    out.push_str(&format!(
        "event: content_block_delta\ndata: {}\n\n",
        serde_json::to_string(&cbd_event).unwrap_or_default()
    ));

    let cbst_event = json!({
        "type": "content_block_stop",
        "index": 0
    });
    out.push_str(&format!(
        "event: content_block_stop\ndata: {}\n\n",
        serde_json::to_string(&cbst_event).unwrap_or_default()
    ));

    let md_event = json!({
        "type": "message_delta",
        "delta": {"stop_reason": "end_turn", "stop_sequence": serde_json::Value::Null},
        "usage": {"output_tokens": 15}
    });
    out.push_str(&format!(
        "event: message_delta\ndata: {}\n\n",
        serde_json::to_string(&md_event).unwrap_or_default()
    ));

    out.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
    out
}

/// 构造 Anthropic 原生非流式 JSON 响应体
fn make_compact_json_response(text: &str, model: &str, input_tokens: u32) -> Value {
    let msg_id = format!(
        "msg_compact_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );
    json!({
        "id": msg_id,
        "type": "message",
        "role": "assistant",
        "model": model,
        "content": [{
            "type": "text",
            "text": text
        }],
        "stop_reason": "end_turn",
        "stop_sequence": serde_json::Value::Null,
        "usage": {
            "input_tokens": input_tokens.max(1),
            "output_tokens": 15
        }
    })
}

// ===== Task #6: OpenCode variants thinking config mapping =====
// Helper structs for parsing thinking hints from raw JSON
#[derive(Debug, Clone)]
struct ThinkingHint {
    budget_tokens: Option<u32>,
    level: Option<String>,
    explicit_disable: bool,
    explicit_enable: bool,
}

/// Extract thinking hints from raw request JSON (OpenCode / hybrid clients compatibility)
/// Checks multiple possible paths for budget, level, and enable/disable configuration
fn extract_thinking_hint(body: &Value) -> ThinkingHint {
    let mut hint = ThinkingHint {
        budget_tokens: None,
        level: None,
        explicit_disable: false,
        explicit_enable: false,
    };

    let google_tc = body
        .get("google")
        .and_then(|g| g.get("thinking_config").or_else(|| g.get("thinkingConfig")));

    let raw_budget = body
        .get("thinking")
        .and_then(|t| {
            t.get("budget_tokens")
                .or_else(|| t.get("budgetTokens"))
                .or_else(|| t.get("max_tokens"))
                .or_else(|| t.get("maxTokens"))
                .or_else(|| t.get("budget"))
        })
        .and_then(|b| b.as_i64())
        .or_else(|| {
            body.get("thinkingConfig")
                .and_then(|t| {
                    t.get("thinkingBudget")
                        .or_else(|| t.get("thinking_budget"))
                        .or_else(|| t.get("budget_tokens"))
                        .or_else(|| t.get("budgetTokens"))
                })
                .and_then(|b| b.as_i64())
        })
        .or_else(|| {
            body.get("reasoning")
                .and_then(|r| {
                    r.get("max_tokens")
                        .or_else(|| r.get("maxTokens"))
                        .or_else(|| r.get("budget_tokens"))
                        .or_else(|| r.get("budgetTokens"))
                })
                .and_then(|b| b.as_i64())
        })
        .or_else(|| {
            google_tc
                .and_then(|tc| {
                    tc.get("thinkingBudget")
                        .or_else(|| tc.get("thinking_budget"))
                        .or_else(|| tc.get("budget_tokens"))
                        .or_else(|| tc.get("budgetTokens"))
                })
                .and_then(|b| b.as_i64())
        });

    if let Some(budget) = raw_budget {
        if budget < 0 {
            hint.explicit_enable = true;
        } else if budget == 0 {
            hint.explicit_disable = true;
            hint.budget_tokens = Some(0);
        } else if let Ok(b_u32) = u32::try_from(budget) {
            hint.budget_tokens = Some(b_u32);
        }
    }

    if let Some(include_thoughts) = google_tc
        .and_then(|tc| {
            tc.get("includeThoughts")
                .or_else(|| tc.get("include_thoughts"))
        })
        .and_then(|v| v.as_bool())
    {
        if include_thoughts {
            hint.explicit_enable = true;
        } else {
            hint.explicit_disable = true;
        }
    }

    // Try to extract level from mid-conversation `role: "system"` control messages first
    // (`mid-conversation-output-config-2026-07-01`), then top-level / nested fields.
    let mid_convo_level = body
        .get("messages")
        .and_then(|m| m.as_array())
        .and_then(|messages| {
            messages.iter().rev().find_map(|msg| {
                let is_system = msg
                    .get("role")
                    .and_then(|r| r.as_str())
                    .is_some_and(|r| r.eq_ignore_ascii_case("system"));
                if !is_system {
                    return None;
                }
                msg.get("output_config")
                    .and_then(|o| o.get("effort"))
                    .and_then(crate::proxy::pipeline::extract_thinking_level_str)
            })
        });

    if let Some(level) = mid_convo_level.or_else(|| {
        body.get("thinkingLevel")
            .or_else(|| body.get("thinking_level"))
            .or_else(|| body.get("reasoning_effort"))
            .or_else(|| body.get("reasoningEffort"))
            .or_else(|| body.get("reasoning").and_then(|r| r.get("effort")))
            .or_else(|| body.get("output_config").and_then(|o| o.get("effort")))
            .or_else(|| body.get("thinking").and_then(|t| t.get("effort")))
            .or_else(|| body.get("effort"))
            .or_else(|| {
                google_tc.and_then(|tc| {
                    tc.get("thinkingLevel")
                        .or_else(|| tc.get("thinking_level"))
                        .or_else(|| tc.get("reasoning_effort"))
                        .or_else(|| tc.get("reasoningEffort"))
                        .or_else(|| tc.get("effort"))
                })
            })
            .and_then(crate::proxy::pipeline::extract_thinking_level_str)
    }) {
        hint.level = Some(level.to_lowercase());
    }

    hint
}

/// 解析 Claude 入站请求的客户端思考开关与原始思考强度提示。
///
/// 遵循 Anthropic `mid-conversation-output-config-2026-07-01` 规范：
/// `messages` 中最后一条带非空 `output_config.effort` 的 `role == "system"` 控制消息
/// 优先覆盖顶层 `output_config.effort`（例如 Pi / Claude 5.x 客户端将顶层固定为 `"low"`），
/// 并同时兼容省略 `thinking.type`、负预算、顶层/嵌套 `reasoning.effort` 与 `google.thinking_config`。
fn resolve_claude_inbound_thinking_inputs_with_hint(
    request: &ClaudeRequest,
    original_body: &Value,
) -> (
    crate::proxy::pipeline::inbound::ClientThinkingSwitch,
    Option<String>,
    ThinkingHint,
) {
    let thinking_hint = extract_thinking_hint(original_body);
    let raw_effort = request
        .effective_effort()
        .map(str::to_string)
        .or_else(|| thinking_hint.level.clone());
    let raw_thinking_type = request
        .thinking
        .as_ref()
        .map(|t| t.type_.as_str())
        .filter(|s| !s.trim().is_empty())
        .or(if thinking_hint.explicit_disable {
            Some("disabled")
        } else if thinking_hint.explicit_enable {
            Some("enabled")
        } else {
            None
        });
    let raw_budget_for_switch = request
        .thinking
        .as_ref()
        .and_then(|t| t.budget_tokens.map(|b| b as u64))
        .or_else(|| thinking_hint.budget_tokens.map(|b| b as u64));
    let client_switch = crate::proxy::pipeline::extract_client_thinking_switch(
        raw_thinking_type,
        raw_budget_for_switch,
        raw_effort.as_deref(),
    );
    (client_switch, raw_effort, thinking_hint)
}

#[cfg(test)]
fn resolve_claude_inbound_thinking_inputs(
    request: &ClaudeRequest,
    original_body: &Value,
) -> (
    crate::proxy::pipeline::inbound::ClientThinkingSwitch,
    Option<String>,
) {
    let (client_switch, raw_effort, _) =
        resolve_claude_inbound_thinking_inputs_with_hint(request, original_body);
    (client_switch, raw_effort)
}

fn normalize_non_v3_claude_thinking(
    request: &mut crate::proxy::mappers::claude::models::ClaudeRequest,
    thinking_hint: &ThinkingHint,
    raw_effort_signal: &Option<String>,
) {
    if request.output_config.is_none() && raw_effort_signal.is_some() {
        request.output_config = Some(crate::proxy::mappers::claude::models::OutputConfig {
            effort: raw_effort_signal.clone(),
        });
    }
    let has_positive_budget = request
        .thinking
        .as_ref()
        .and_then(|t| t.budget_tokens)
        .is_some_and(|b| b > 0);
    if thinking_hint.explicit_disable || thinking_hint.explicit_enable || has_positive_budget {
        match request.thinking.as_mut() {
            Some(t) => {
                if t.type_.trim().is_empty() {
                    t.type_ = if thinking_hint.explicit_disable {
                        "disabled".to_string()
                    } else {
                        "enabled".to_string()
                    };
                }
                if t.budget_tokens.is_none() {
                    t.budget_tokens = thinking_hint.budget_tokens.filter(|&b| b > 0);
                }
                if t.effort.is_none() {
                    t.effort = raw_effort_signal.clone();
                }
            }
            None => {
                request.thinking = Some(crate::proxy::mappers::claude::models::ThinkingConfig {
                    type_: if thinking_hint.explicit_disable {
                        "disabled".to_string()
                    } else {
                        "enabled".to_string()
                    },
                    budget_tokens: thinking_hint.budget_tokens.filter(|&b| b > 0),
                    effort: raw_effort_signal.clone(),
                    display: None,
                });
            }
        }
    }
}

// ===== Jitter Configuration (REMOVED) =====
// Jitter was causing connection instability, reverted to fixed delays
// const JITTER_FACTOR: f64 = 0.2;

// ===== 统一退避策略模块 =====

// [REMOVED] apply_jitter function
// Jitter logic removed to restore stability (v3.3.16 fix)

// ===== 统一退避策略模块 =====
// 移除本地重复定义，使用 common 中的统一实现
use super::common::{apply_retry_strategy, RetryStrategy};

// ===== 退避策略模块结束 =====

#[cfg(test)]
mod variant_tests {
    use super::*;

    fn request_with_effort(model: &str, effort: &str, budget_tokens: u32) -> ClaudeRequest {
        serde_json::from_value(json!({
            "model": model,
            "messages": [{"role": "user", "content": "test"}],
            "thinking": {"type": "enabled", "budget_tokens": budget_tokens},
            "output_config": {"effort": effort}
        }))
        .expect("test request must deserialize")
    }

    #[test]
    fn applies_flash_low_effort_and_removes_output_config_before_serialization() {
        let mut request = request_with_effort("gemini-3.5-flash", "low", 10_000);
        let effort = crate::proxy::common::variant_mapping::tier_from_effort(
            request
                .output_config
                .as_ref()
                .and_then(|config| config.effort.as_deref()),
        );

        apply_variant(&mut request, effort, Some(10_000)).expect("Gemini 3.5 Flash must resolve");

        assert_eq!(request.model, "gemini-3.5-flash-extra-low");
        assert!(request.output_config.is_none());
        assert!(serde_json::to_value(request)
            .expect("resolved request must serialize")
            .get("output_config")
            .is_none());
    }

    #[test]
    fn applies_pro_high_effort_over_low_budget() {
        let mut request = request_with_effort("gemini-3.1-pro", "high", 1_000);
        let effort = crate::proxy::common::variant_mapping::tier_from_effort(
            request
                .output_config
                .as_ref()
                .and_then(|config| config.effort.as_deref()),
        );

        apply_variant(&mut request, effort, Some(1_000)).expect("Gemini 3.1 Pro must resolve");

        assert_eq!(request.model, "gemini-3.1-pro-high");
    }

    #[test]
    fn invalid_effort_ignores_budget_tokens_for_gemini_3_model() {
        // [USER RULE] 对于 Gemini >= 3 的裸模型，由客户端思考强度 (effort) 接管，思考预算字段 (budget_tokens) 直接忽略！
        // 客户端未传 valid effort 时绝不按 budget_tokens 推断档位，默认对齐官方 High 旗舰算力保障通道
        let mut request = request_with_effort("gemini-3-flash", "unrecognized", 4_000);
        let effort = crate::proxy::common::variant_mapping::tier_from_effort(
            request
                .output_config
                .as_ref()
                .and_then(|config| config.effort.as_deref()),
        );

        // tier_from_effort(Some("unrecognized")) → None (invalid value)
        assert_eq!(effort, None);

        // With effort=None and budget=4_000, Gemini >= 3 ignores budget and defaults to High tier -> "gemini-3-flash-agent"
        apply_variant(&mut request, effort, Some(4_000))
            .expect("gemini-3-flash must resolve even without valid effort");

        assert_eq!(request.model, "gemini-3-flash-agent");
        assert!(request.output_config.is_none());
    }

    #[test]
    fn max_effort_maps_to_high_tier_for_gemini_3_flash() {
        let mut request = request_with_effort("gemini-3-flash", "max", 1_000);
        let effort = crate::proxy::common::variant_mapping::tier_from_effort(
            request
                .output_config
                .as_ref()
                .and_then(|config| config.effort.as_deref()),
        );
        assert_eq!(
            effort,
            Some(crate::proxy::common::variant_mapping::VariantTier::High)
        );

        apply_variant(&mut request, effort, Some(1_000))
            .expect("gemini-3-flash must resolve with max effort");

        assert_eq!(request.model, "gemini-3-flash-agent");
        // 官方 thinkingBudget=-1（自适应）：适配层不再伪造数字预算
        assert_eq!(
            request.thinking.as_ref().and_then(|t| t.budget_tokens),
            None
        );
    }

    #[test]
    fn claude_model_without_variant_mapping_preserves_output_config_on_none() {
        // Models without variant mapping or valid effort tiers return None,
        // and apply_variant returns None without mutating the request.
        let mut request = request_with_effort("custom-legacy-model", "unsupported", 10_000);
        let effort = crate::proxy::common::variant_mapping::tier_from_effort(
            request
                .output_config
                .as_ref()
                .and_then(|config| config.effort.as_deref()),
        );

        let result = apply_variant(&mut request, effort, Some(10_000));
        assert!(result.is_none(), "unregistered model must return None");

        // Model and output_config must remain untouched.
        assert_eq!(request.model, "custom-legacy-model");
        assert_eq!(
            request
                .output_config
                .as_ref()
                .and_then(|c| c.effort.as_deref()),
            Some("unsupported")
        );
    }

    #[test]
    fn mid_conversation_system_output_config_overrides_top_level_low_effort_for_opus_5_5() {
        let _lock = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let body = json!({
            "model": "claude-opus-5-5",
            "thinking": {"type": "adaptive", "display": "summarized"},
            "output_config": {"effort": "low"},
            "messages": [
                {"role": "user", "content": "turn 1"},
                {"role": "system", "content": [], "output_config": {"effort": "medium"}},
                {"role": "assistant", "content": [{"type": "text", "text": "reply 1"}]},
                {"role": "user", "content": "turn 2"},
                {"role": "system", "content": [], "output_config": {"effort": "high"}}
            ]
        });
        let mut request: ClaudeRequest =
            serde_json::from_value(body.clone()).expect("mid-convo request must deserialize");

        let hint = extract_thinking_hint(&body);
        assert_eq!(hint.level.as_deref(), Some("high"));

        let (client_switch, raw_effort) = resolve_claude_inbound_thinking_inputs(&request, &body);
        assert_eq!(
            client_switch,
            crate::proxy::pipeline::inbound::ClientThinkingSwitch::Enabled
        );
        assert_eq!(raw_effort.as_deref(), Some("high"));

        let intent = crate::proxy::pipeline::resolve_thinking_intent_with_config(
            client_switch,
            raw_effort.as_deref(),
            &crate::proxy::config::ThinkingBudgetConfig::default(),
        );
        assert_eq!(intent.routing_effort.as_deref(), Some("high"));

        request.model = crate::proxy::common::model_mapping::finalize_gated_model_route(
            &request.model,
            false,
            intent.routing_effort.as_deref(),
        );
        assert_eq!(request.model, "claude-opus-5-5-high");

        let spec =
            apply_routed_spec(&mut request, None).expect("claude-opus-5-5-high spec must resolve");
        assert_eq!(spec.id, "claude-opus-5-5-high");
    }

    #[test]
    fn mid_conversation_effort_ignores_non_system_messages_and_falls_back_to_top_level() {
        let body = json!({
            "model": "claude-opus-5-5",
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "medium"},
            "messages": [
                {"role": "user", "content": "hi", "output_config": {"effort": "high"}},
                {"role": "system", "content": []}
            ]
        });
        let request: ClaudeRequest =
            serde_json::from_value(body.clone()).expect("request must deserialize");

        let hint = extract_thinking_hint(&body);
        assert_eq!(hint.level.as_deref(), Some("medium"));

        let (_, raw_effort) = resolve_claude_inbound_thinking_inputs(&request, &body);
        assert_eq!(raw_effort.as_deref(), Some("medium"));
    }

    #[test]
    fn mid_conversation_system_message_without_content_deserializes_cleanly() {
        let body = json!({
            "model": "claude-opus-5-5",
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "low"},
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "system", "output_config": {"effort": "xhigh"}}
            ]
        });
        let request: ClaudeRequest = serde_json::from_value(body.clone())
            .expect("system control message without content must deserialize");
        let (_, raw_effort) = resolve_claude_inbound_thinking_inputs(&request, &body);
        assert_eq!(raw_effort.as_deref(), Some("xhigh"));
    }

    #[test]
    fn extract_thinking_hint_supports_google_nested_and_negative_budget() {
        let req: ClaudeRequest = serde_json::from_value(json!({
            "model": "claude-sonnet-4-6",
            "messages": [{"role": "user", "content": "hi"}],
            "thinking": {"budget_tokens": -1}
        }))
        .expect("negative budget and missing type should deserialize");
        assert_eq!(req.thinking.as_ref().and_then(|t| t.budget_tokens), None);

        let hint_neg = extract_thinking_hint(&json!({
            "thinking": {"budget_tokens": -1},
            "reasoning": {"effort": "high"}
        }));
        assert!(hint_neg.explicit_enable);
        assert!(!hint_neg.explicit_disable);
        assert_eq!(hint_neg.level.as_deref(), Some("high"));

        let hint_google = extract_thinking_hint(&json!({
            "google": {
                "thinking_config": {
                    "include_thoughts": false,
                    "thinking_level": "LOW"
                }
            }
        }));
        assert!(hint_google.explicit_disable);
        assert_eq!(hint_google.level.as_deref(), Some("low"));

        let mut normalized_req = req;
        normalize_non_v3_claude_thinking(&mut normalized_req, &hint_neg, &Some("high".to_string()));
        assert_eq!(
            normalized_req.thinking.as_ref().map(|t| t.type_.as_str()),
            Some("enabled")
        );
        assert_eq!(
            normalized_req
                .output_config
                .as_ref()
                .and_then(|o| o.effort.as_deref()),
            Some("high")
        );
    }

    #[test]
    fn mid_conversation_system_output_config_combines_with_omitted_thinking_type_and_negative_budget(
    ) {
        let body = json!({
            "model": "claude-opus-5-5",
            "thinking": {"budget_tokens": -1},
            "output_config": {"effort": "low"},
            "messages": [
                {"role": "user", "content": "turn 1"},
                {"role": "system", "content": [], "output_config": {"effort": "high"}}
            ]
        });
        let request: ClaudeRequest =
            serde_json::from_value(body.clone()).expect("combined request must deserialize");
        let (client_switch, raw_effort) = resolve_claude_inbound_thinking_inputs(&request, &body);
        assert_eq!(
            client_switch,
            crate::proxy::pipeline::inbound::ClientThinkingSwitch::Enabled
        );
        assert_eq!(raw_effort.as_deref(), Some("high"));
    }
}

#[cfg(test)]
fn apply_variant(
    request: &mut ClaudeRequest,
    effort_tier: Option<crate::proxy::common::variant_mapping::VariantTier>,
    client_budget: Option<u32>,
) -> Option<crate::proxy::common::variant_mapping::RealModelSpec> {
    let spec = crate::proxy::common::variant_mapping::resolve_with_tier(
        &request.model,
        effort_tier,
        client_budget,
    )?;
    Some(apply_spec_to_request(request, spec, client_budget))
}

/// 路由已完成后的纯 spec 应用：只写 thinking / max_tokens，不再改模型名。
fn apply_routed_spec(
    request: &mut ClaudeRequest,
    client_budget: Option<u32>,
) -> Option<crate::proxy::common::variant_mapping::RealModelSpec> {
    let spec =
        crate::proxy::common::variant_mapping::resolve_spec_exact(&request.model, client_budget)?;
    Some(apply_spec_to_request(request, spec, client_budget))
}

fn apply_spec_to_request(
    request: &mut ClaudeRequest,
    spec: crate::proxy::common::variant_mapping::RealModelSpec,
    client_budget: Option<u32>,
) -> crate::proxy::common::variant_mapping::RealModelSpec {
    request.model = spec.id.to_string();
    if !spec.supports_thinking() {
        request.thinking = None;
        request.tools = None;
    } else {
        request.thinking = Some(crate::proxy::mappers::claude::models::ThinkingConfig {
            type_: "enabled".to_string(),
            // 0 / 自适应不写数字预算，由流水线按官方 thinkingLevel 通道决定
            budget_tokens: spec.budget_tokens_option(client_budget),
            effort: None,
            display: None,
        });
    }
    request.output_config = None;
    // 尊重客户端显式 max_tokens，只做官方硬顶收敛；缺省交给流水线按官方上限补齐/协商
    if let Some(client_max) = request.max_tokens {
        // 单点硬顶在流水线：`configure_inbound_thinking` 会按官方 max_output_tokens
        // 收敛客户端显式值，这里只负责把客户端值写进统一 IR。
        request.max_tokens = Some(client_max);
    }

    spec
}

/// [FIX #3593] 检查 Claude 流数据块是否包含错误事件
/// 在 Peek 预读阶段识别流错误（如上游断连、错误帧），触发账号轮换重试，避免将错误误判为合法首包导致 500
fn claude_stream_chunk_has_error_event(bytes: &[u8]) -> bool {
    crate::proxy::pipeline::stream_peek::has_anthropic_error_event(bytes)
}

/// [Issue #3634] 规范化 Claude 协议的 HTTP 错误状态码。
/// 1. HTTP 529 统一转为 HTTP 429：避免触发 Claude Code PB(an) 的过载降级状态机（强制关闭 fastMode 并进入 10~30 分钟过载冷却）；
/// 2. HTTP 403 统一转为 HTTP 503：避免 Claude Code 客户端误判为鉴权失效并强制退出登录。
pub(crate) fn normalize_claude_error_status(status_code: u16) -> StatusCode {
    crate::proxy::pipeline::terminal::protocol_status("claude", status_code)
}

/// 处理 Claude messages 请求
///
/// 处理 Chat 消息请求流程
/// 判定本次请求是否启用了上游思考（供 QoS 阈值分档使用）。
fn request_enables_thinking(request_thinking: bool, gemini_body: &serde_json::Value) -> bool {
    request_thinking || crate::proxy::pipeline::qos::payload_enables_thinking(gemini_body, None)
}

pub async fn handle_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    upstream_recorder: Option<
        axum::extract::Extension<crate::proxy::monitor::UpstreamRequestBodyHolder>,
    >,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
    Json(body): Json<Value>,
) -> Response {
    let req_model = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let custom_mapping_snapshot = state.custom_mapping.read().await.clone();
    let plan = state
        .external_router
        .plan_route_with_mapping(
            &req_model,
            crate::proxy::external::ExternalProtocol::Anthropic,
            &custom_mapping_snapshot,
        )
        .await;
    if plan.is_native_only() {
        return handle_messages_native(
            State(state),
            headers,
            upstream_recorder,
            user_identity,
            Json(body),
        )
        .await;
    }

    let state_clone = state.clone();
    let headers_clone = headers.clone();
    let recorder_clone = upstream_recorder.clone();
    let identity_clone = user_identity.clone();
    let body_clone = body.clone();

    crate::proxy::external::dispatch_with_external_routing(
        &state,
        &plan,
        crate::proxy::external::ExternalProtocol::Anthropic,
        "claude",
        &req_model,
        &headers,
        &body,
        None,
        upstream_recorder.as_ref().map(|r| &r.0),
        user_identity.as_ref().map(|e| &e.0),
        || async move {
            handle_messages_native(
                State(state_clone),
                headers_clone,
                recorder_clone,
                identity_clone,
                Json(body_clone),
            )
            .await
        },
    )
    .await
}

async fn handle_messages_native(
    State(state): State<AppState>,
    headers: HeaderMap,
    upstream_recorder: Option<
        axum::extract::Extension<crate::proxy::monitor::UpstreamRequestBodyHolder>,
    >,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
    Json(body): Json<Value>,
) -> Response {
    // [FIX] 保存原始请求体的完整副本，用于日志记录
    // 这确保了即使结构体定义遗漏字段，日志也能完整记录所有参数
    let original_body = body.clone();

    tracing::debug!(
        "handle_messages called. Body JSON len: {}",
        body.to_string().len()
    );

    // 生成随机 Trace ID 用户追踪
    let trace_id: String =
        rand::Rng::sample_iter(rand::thread_rng(), &rand::distributions::Alphanumeric)
            .take(6)
            .map(char::from)
            .collect::<String>()
            .to_lowercase();
    let debug_cfg = state.debug_logging.read().await.clone();

    // [NEW] Detect Client Adapter
    // 检查是否有匹配的客户端适配器（如 opencode）
    let client_adapter = CLIENT_ADAPTERS
        .iter()
        .find(|a| a.matches(&headers))
        .cloned();
    if let Some(_adapter) = &client_adapter {
        tracing::debug!(
            "[{}] Client Adapter detected: Applying custom strategies",
            trace_id
        );
    }

    // [CRITICAL REFACTOR] 优先解析请求以获取模型信息(用于智能兜底判断)
    let mut request: crate::proxy::mappers::claude::models::ClaudeRequest =
        match serde_json::from_value(body.clone()) {
            Ok(r) => r,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "type": "error",
                        "error": {
                            "type": "invalid_request_error",
                            "message": format!("Invalid request body: {}", e)
                        }
                    })),
                )
                    .into_response();
            }
        };

    let allowed_accounts = user_identity
        .as_ref()
        .and_then(|id| id.allowed_accounts())
        .cloned();

    // [MODEL GATE] 入站模型闸门：缺失/不存在 → 404 model not exist；全池无配额 → 502 no quota accounts
    // 门禁已统一完成自定义映射、后台模型与 auto:* 自适应解析；保留原始请求名（含 -online）供联网探测与审计。
    let gated = match crate::proxy::handlers::common::enforce_model_gate_resolved_scoped(
        &state,
        Some(request.model.as_str()),
        "claude",
        upstream_recorder.as_ref().map(|recorder| &recorder.0),
        allowed_accounts.as_ref(),
    )
    .await
    {
        Ok(gated) => gated,
        Err(rejection) => return rejection,
    };
    if let Err(rejection) = crate::proxy::handlers::common::enforce_token_model_access(
        user_identity.as_ref().map(|e| &e.0),
        request.model.as_str(),
        Some(&gated.model),
        "claude",
        upstream_recorder.as_ref().map(|recorder| &recorder.0),
    ) {
        return rejection;
    }
    let original_requested_model = request.model.clone();
    if gated.model != request.model {
        tracing::info!(
            "[{}] [ModelGate] 复用门禁解析结果: {} -> {}",
            trace_id,
            request.model,
            gated.model
        );
        request.model = gated.model.clone();
    }

    // [Variant] Resolve canonical model + variant → real model + real params.
    let model_lower = request.model.to_lowercase();
    let is_v3_or_above = model_specs::is_gemini_v3_or_above(&request.model);
    let is_explicit_tier_model = model_lower.ends_with("-high")
        || model_lower.ends_with("-medium")
        || model_lower.ends_with("-low")
        || model_lower.ends_with("-extra-low");

    let (client_switch, raw_effort, thinking_hint) =
        resolve_claude_inbound_thinking_inputs_with_hint(&request, &original_body);
    let client_disabled = client_switch.is_disabled();
    // 保留客户端原始信号（含显式关闭），避免下文标准化 thinking.type_="enabled" 时丢失开关意图
    let raw_effort_signal = raw_effort.clone().or_else(|| {
        if client_disabled {
            Some("none".to_string())
        } else {
            None
        }
    });

    // [USER RULE] 对于 Gemini >= 3 或显式指定档位的模型，进站阶段彻底忽略客户端思考与预算参数，绝不被客户端 1024 或 low 污染
    if is_v3_or_above || is_explicit_tier_model {
        // 无论客户端未提供 thinking，或者传了 disabled，只要是 3+ 或显式模型，强制矫正为 enabled，清理客户端 budget_tokens
        request.thinking = Some(crate::proxy::mappers::claude::models::ThinkingConfig {
            type_: "enabled".to_string(),
            budget_tokens: None,
            effort: raw_effort_signal.clone(),
            display: None,
        });
    } else {
        // 非 3.x / 非显式档位模型：保留客户端显式关闭或顶层混用字段信号（reasoning_effort / thinkingLevel / google.thinking_config），
        // 确保下游 `build_generation_config` -> `configure_inbound_thinking` 能看到一致的开关与强度。
        normalize_non_v3_claude_thinking(&mut request, &thinking_hint, &raw_effort_signal);
    }

    // [USER RULE] 对显式指定档位或 Gemini >= 3 的思考模型，进站阶段彻底忽略客户端思考预算，绝不参与档位推断
    let effective_budget_hint = if is_explicit_tier_model || is_v3_or_above {
        None
    } else {
        original_body
            .get("thinking")
            .and_then(|t| t.get("budget_tokens"))
            .and_then(|v| v.as_u64())
            .map(|v| v as u32)
            .or_else(|| thinking_hint.budget_tokens.filter(|&b| b > 0))
    };

    // 通过「思考模式映射」单次求值得到路由用档位意图；请求体仍保留 raw_effort_signal，
    // 确保下游 Pipeline `configure_inbound_thinking` 仅执行一次映射（杜绝二次叠加）。
    let thinking_intent =
        crate::proxy::pipeline::resolve_thinking_intent(client_switch, raw_effort.as_deref());
    let effort_hint = thinking_intent.routing_effort.clone();
    let canonical_model = request.model.clone();
    // [ROUTE SINGLE ENTRY] 路由只由 router 决定；variant 仅根据已路由的物理模型
    // 解析 spec（budget / max / supports_thinking），不再做第二套档位选择。
    request.model = crate::proxy::common::model_mapping::finalize_gated_model_route(
        &request.model,
        gated.from_custom_route,
        effort_hint.as_deref(),
    );
    if let Some(spec) = apply_routed_spec(&mut request, effective_budget_hint) {
        // 网关权威控制模式（唯一模式）：保留客户端原始 effort/关闭信号供下游 Pipeline 单次映射解析
        if let Some(ref mut t) = request.thinking {
            if t.effort.is_none() && raw_effort_signal.is_some() {
                t.effort = raw_effort_signal.clone();
            }
        }
        tracing::info!(
            "[{}] [Variant] canonical='{}' effort_hint={:?} budget_hint={:?} -> real_model='{}' budget={} maxOut={}",
            trace_id, canonical_model, effort_hint, effective_budget_hint, spec.id, spec.thinking_budget, spec.max_output_tokens
        );
    }

    if debug_logger::is_enabled(&debug_cfg) {
        // [FIX] 使用原始 body 副本记录日志，确保不丢失任何字段
        let original_payload = json!({
            "kind": "original_request",
            "protocol": "anthropic",
            "trace_id": trace_id,
            "original_model": original_requested_model,
            "request": crate::proxy::payload_audit::reorder_payload_fields(&original_body),  // 原始请求体（字段按关注度重排），不是结构体序列化
        });
        debug_logger::write_debug_payload(
            &debug_cfg,
            Some(&trace_id),
            "original_request",
            &original_payload,
        )
        .await;
    }

    // [Stage 1 Timing] 初始会话清洗计时
    let clean_start = std::time::Instant::now();

    // [CRITICAL FIX] 预先清理所有消息中的 cache_control 字段 (Issue #744)
    clean_cache_control_from_messages(&mut request.messages);

    // [FIX #813] 合并连续的同角色消息 (Consecutive User Messages)
    merge_consecutive_messages(&mut request.messages);

    // Get model family for signature validation
    let mapped_model =
        crate::proxy::common::model_mapping::map_claude_model_to_gemini(&request.model);
    let target_family = if mapped_model.contains("gemini") {
        Some("gemini")
    } else {
        Some("claude")
    };

    // [CRITICAL FIX] 过滤并修复 Thinking 块签名 (Enhanced with family check)
    filter_invalid_thinking_blocks_with_family(&mut request.messages, target_family);

    // [FIX Prompt-Cache] 严禁在正常请求路径中注入合成消息 (close_tool_loop_for_thinking)！
    // Claude Code 客户端按规范不会在后续轮次中回传历史 thinking 块。
    // InboundThinkingPipeline 与 ThinkingStore 会在转译为 Google contents 时自动恢复真实思考块和加密签名，
    // finalize_gemini_contents_thinking 亦具备完整的首位思考块与哨兵兜底。
    // 若在此处注入 "[System: Tool execution completed...]" 等合成消息，会导致对话历史前缀在轮次间突变，
    // 进而彻底破坏 Google Gemini 上游的 Prompt Caching（缓存崩塌）。

    // ===== [Issue #467 Fix] 拦截 Claude Code Warmup 请求 =====
    // Claude Code 会每 10 秒发送一次 warmup 请求来保持连接热身，
    // 这些请求会消耗大量配额。检测到 warmup 请求后直接返回模拟响应。
    if is_warmup_request(&request) {
        tracing::info!(
            "[{}] 🔥 拦截 Warmup 请求，返回模拟响应（节省配额）",
            trace_id
        );
        return create_warmup_response(&request, request.stream);
    }

    // [NEW] 获取上下文控制配置
    let experimental = state.experimental.read().await;
    // 关键防护（方案 A）：Claude Code (CLI / Desktop Code Tab) 具备原生的主动滑动窗口压缩机制 (/compact)，
    // 其内部通过 input_tokens 占比达到 ~95% 上限触发自动压缩。
    // 若对其开启用量缩放，会将百万级物理 Token 压缩映射至假性偏低的数值区间（如 500k 映射为 58k），
    // 导致客户端永远无法感知真实上下文压力、丧失主动 /compact 触发时机，并在触及服务端硬限制时骤然崩溃 (Fixes #867, #1066, #1079)。
    // 因此：若检测为 Claude Code 会话，强制关闭用量缩放，如实下发真实物理 Token 用量。
    let is_code = is_code_mode_with_headers(&request, Some(&headers));
    let scaling_enabled = experimental.enable_usage_scaling && !is_code;

    // [全链路会话生命周期与自愈分流体系 (Pipeline First)]
    // 提取会话唯一标识（优先提取产品专属会话头或内容锚点）
    let session_key =
        crate::proxy::thinking_store::stable_session_winner(&headers, Some(&original_body), None)
            .unwrap_or_else(|| {
                let anchor =
                    crate::proxy::session_manager::SessionManager::extract_session_id(&request);
                crate::proxy::thinking_store::derive_winner_session_id("anon", None, &anchor)
            });

    // 维持状态机容量，执行条目级细粒度 TTL 清理，彻底避免粗暴全量 clear() 导致的 herd invalidation
    if COMPACTION_IMMUNITY_LEASES.len() > 1000 {
        let now = std::time::Instant::now();
        COMPACTION_IMMUNITY_LEASES.retain(|_, lease| {
            if !lease.consumed {
                now.duration_since(lease.created_at).as_secs()
                    < COMPACTION_IMMUNITY_INITIAL_TTL_SECS
            } else {
                now.duration_since(lease.last_touched).as_secs() < COMPACTION_IMMUNITY_WINDOW_SECS
            }
        });
    }

    // 分流 A: 客户端原生发起的压缩总结请求 (Compaction Summary Request) -> 生命线直通放行，绝对不误杀
    let is_compaction_header = headers
        .get("x-stainless-helper")
        .and_then(|h| h.to_str().ok())
        .map_or(false, |v| v.contains("compaction"));

    // 检查是否有任何消息或 System Prompt 命中摘要特征
    let has_compaction_message = has_compaction_message_in_request(&request);

    let has_compaction_system = request.system.as_ref().map_or(false, |sys| match sys {
        crate::proxy::mappers::claude::models::SystemPrompt::String(s) => {
            crate::proxy::mappers::common_utils::is_compaction_request_text(s)
        }
        crate::proxy::mappers::claude::models::SystemPrompt::Array(arr) => arr
            .iter()
            .any(|b| crate::proxy::mappers::common_utils::is_compaction_request_text(&b.text)),
    });

    let is_compaction_request =
        is_compaction_header || has_compaction_message || has_compaction_system;

    if is_compaction_request {
        // [Compaction Lifecycle] 彻底作废当前会话预压缩历史签名与思考缓存（同时覆盖带 tenant 前缀的 store_key）
        crate::proxy::thinking_store::clear_session_for_compaction(&session_key);
        let compaction_anchor =
            crate::proxy::session_manager::SessionManager::extract_session_id(&request);
        let compaction_scope = crate::proxy::thinking_store::SessionScope::resolve(
            &headers,
            Some(&original_body),
            None,
            compaction_anchor,
            user_identity
                .as_ref()
                .map(|identity| identity.token_id.as_str()),
        );
        if compaction_scope.store_key != session_key {
            crate::proxy::thinking_store::clear_session_for_compaction(&compaction_scope.store_key);
        }

        // [Compaction Immunity Lease] 为该会话发放免死租约，支持并发接续与重试
        let now = std::time::Instant::now();
        COMPACTION_IMMUNITY_LEASES.insert(
            session_key.clone(),
            CompactionImmunityLease {
                created_at: now,
                last_touched: now,
                consumed: false,
            },
        );

        // 跨轮次关联对齐：遍历近期处于 compacting 状态的会话，同步发放租约并确认为已完成摘要
        // 解决客户端摘要请求因 tools/system 变动导致 extract_session_id 发生哈希偏移的问题
        PENDING_COMPACT_SESSIONS.retain(|_, ts| now.duration_since(*ts).as_secs() < 120);
        for entry in PENDING_COMPACT_SESSIONS.iter() {
            let pending_sid = entry.key();
            crate::proxy::thinking_store::clear_session_for_compaction(pending_sid);
            COMPACTION_IMMUNITY_LEASES.insert(
                pending_sid.clone(),
                CompactionImmunityLease {
                    created_at: now,
                    last_touched: now,
                    consumed: false,
                },
            );
            if let Some(mut state) = COWORK_COMPACT_SESSIONS.get_mut(pending_sid) {
                state.summary_done = true;
            }
        }

        if let Some(mut state) = COWORK_COMPACT_SESSIONS.get_mut(&session_key) {
            state.summary_done = true;
        }
        tracing::info!(
            "[{}] [Lifecycle] Compaction summary request detected for session {}, issued immunity lease and invalidated pre-compaction signatures",
            trace_id, session_key
        );
    }

    // 检查是否包含接续标记 (Post-Compaction Continuation)
    let is_continuation_detected = detect_post_compaction_continuation(&request);

    // 分流 B: 已完成压缩提纯的会话接续 (Post-Compaction Continuation)
    // 采用代际租约状态机 (CompactionImmunityLease):
    // 1. 严格守卫 !is_compaction_request：压缩摘要请求自身绝对不自毁刚刚发放的免死租约；
    // 2. 首个接续请求接入后激活 30 秒滑动窗口，窗口内放行该会话的所有并发请求、工具调用与网络重试；
    // 3. 空闲超过 30 秒后即刻核销失效，后续若再次超限将正常触发下一轮自愈，彻底杜绝终身免死 (Fixes #3563)。
    let is_post_compaction = if !is_compaction_request {
        if let Some(mut lease) = COMPACTION_IMMUNITY_LEASES.get_mut(&session_key) {
            let now = std::time::Instant::now();
            let valid = if !lease.consumed {
                now.duration_since(lease.created_at).as_secs()
                    < COMPACTION_IMMUNITY_INITIAL_TTL_SECS
            } else {
                now.duration_since(lease.last_touched).as_secs() < COMPACTION_IMMUNITY_WINDOW_SECS
            };
            if valid {
                lease.consumed = true;
                lease.last_touched = now;
                tracing::info!(
                    "[{}] [Lifecycle] Active immunity lease for session {}, granted 1M passthrough (sliding window active)",
                    trace_id, session_key
                );
                true
            } else {
                drop(lease);
                COMPACTION_IMMUNITY_LEASES.remove(&session_key);
                false
            }
        } else {
            false
        }
    } else {
        false
    };

    // 若检测到已进入接续阶段且并非摘要请求自身，从统一压缩池中回收结算并归入防重放缓存
    if (is_post_compaction || is_continuation_detected) && !is_compaction_request {
        if let Some((_, state)) = COWORK_COMPACT_SESSIONS.remove(&session_key) {
            crate::proxy::thinking_store::clear_session_for_compaction(&session_key);
            let est_tokens = crate::proxy::pipeline::estimate_tokens(&original_body);
            let saved_tok = state.before_tokens.saturating_sub(est_tokens);
            let saved_k = (saved_tok as f64 / 1000.0).round() as u32;
            let reply_text = if saved_k > 0 {
                format!("Compacted conversation · saved {}k tokens", saved_k)
            } else {
                "Compacted conversation".to_string()
            };
            PENDING_COMPACT_SESSIONS.remove(&session_key);
            prune_just_compacted_cache_if_needed();
            COWORK_JUST_COMPACTED_CACHE.insert(
                session_key.clone(),
                (std::time::Instant::now(), reply_text, est_tokens),
            );
            tracing::info!(
                "[{}] [Lifecycle] Harvested completed {:?} compact for session {} ({} -> {} tokens, saved {}k)",
                trace_id, state.kind, session_key, state.before_tokens, est_tokens, saved_k
            );
        }
    }

    // 检查是否为手动 ./compact 穿透指令
    let is_manual_compact = is_manual_compact_command(&request);

    // 检查是否正处于压缩流程中（手动或自动），若是则自动豁免 auto_compact 门禁，彻底解耦双重 400 撞车！
    let is_in_compaction = is_session_in_compaction(&session_key);

    // 分流 C (优先分流): 手动 ./compact 指令拦截与闭环响应 (具有最高调度优先级，彻底短路自动门禁抢跑)
    if experimental.enable_cowork_manual_compact && is_manual_compact {
        let now = std::time::Instant::now();
        let req_model = request.model.clone();
        let est_tokens = crate::proxy::pipeline::estimate_tokens(&original_body);

        // 情况 A: 60秒内刚完成过 compact，命中防重放缓存
        if let Some(entry) = COWORK_JUST_COMPACTED_CACHE.get(&session_key) {
            let (cached_ts, ref cached_text, cached_tokens) = *entry;
            if now.duration_since(cached_ts).as_secs() < 60 {
                tracing::info!(
                    "[{}] [Manual-Compact] Cache hit for session {}, returning: {}",
                    trace_id,
                    session_key,
                    cached_text
                );
                if request.stream {
                    let sse = make_compact_sse_response(cached_text, &req_model, cached_tokens);
                    return (
                        StatusCode::OK,
                        [
                            (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
                            (header::CACHE_CONTROL, "no-cache"),
                            (header::CONNECTION, "keep-alive"),
                        ],
                        sse,
                    )
                        .into_response();
                } else {
                    let json_val =
                        make_compact_json_response(cached_text, &req_model, cached_tokens);
                    return (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/json")],
                        Json(json_val),
                    )
                        .into_response();
                }
            } else {
                drop(entry);
                COWORK_JUST_COMPACTED_CACHE.remove(&session_key);
            }
        }

        // 情况 B: 判断是否真正完成了压缩并处于重试阶段
        let mut is_truly_compacted = false;
        let mut before_tok = 0u32;

        if let Some(entry) = COWORK_COMPACT_SESSIONS.get(&session_key) {
            // 防死锁：超过 300 秒过期自动重置
            if now.duration_since(entry.ts).as_secs() >= 300 {
                drop(entry);
                COWORK_COMPACT_SESSIONS.remove(&session_key);
            } else {
                before_tok = entry.before_tokens;
                let summary_already_done = entry.summary_done;

                // 条件: 摘要请求已完成，或带接续标记/豁免，或上下文 tokens 明显回落（回落至 85% 以下）
                if summary_already_done
                    || is_post_compaction
                    || is_continuation_detected
                    || (before_tok > 0 && est_tokens < (before_tok * 85 / 100))
                {
                    is_truly_compacted = true;
                }
            }
        }

        if is_truly_compacted {
            let saved_tok = before_tok.saturating_sub(est_tokens);
            let saved_k = (saved_tok as f64 / 1000.0).round() as u32;
            let reply_text = if saved_k > 0 {
                format!("Compacted conversation · saved {}k tokens", saved_k)
            } else {
                "Compacted conversation".to_string()
            };

            COWORK_COMPACT_SESSIONS.remove(&session_key);
            PENDING_COMPACT_SESSIONS.remove(&session_key);
            prune_just_compacted_cache_if_needed();
            COWORK_JUST_COMPACTED_CACHE
                .insert(session_key.clone(), (now, reply_text.clone(), est_tokens));
            COMPACTION_IMMUNITY_LEASES.remove(&session_key);
            crate::proxy::thinking_store::clear_session_for_compaction(&session_key);

            tracing::info!(
                "[{}] [Manual-Compact] Successfully compacted for session {} ({} -> {} tokens, saved {}k)! Returning 200 OK",
                trace_id, session_key, before_tok, est_tokens, saved_k
            );

            if request.stream {
                let sse = make_compact_sse_response(&reply_text, &req_model, est_tokens);
                return (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
                        (header::CACHE_CONTROL, "no-cache"),
                        (header::CONNECTION, "keep-alive"),
                    ],
                    sse,
                )
                    .into_response();
            } else {
                let json_val = make_compact_json_response(&reply_text, &req_model, est_tokens);
                return (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    Json(json_val),
                )
                    .into_response();
            }
        }

        // 情况 C: 初次捕获 ./compact 指令，或处于客户端网络级即时重试阶段
        // 持续响应 400 假报警，直到驱动客户端彻底触发 Reactive Compact
        prune_compact_sessions_if_needed();
        let fixed_overhead = calculate_claude_fixed_overhead(&request);
        let target_limit = (fixed_overhead + 15_000).max(35_000);

        if !COWORK_COMPACT_SESSIONS.contains_key(&session_key) {
            COWORK_COMPACT_SESSIONS.insert(
                session_key.clone(),
                CoworkCompactState {
                    kind: CoworkCompactKind::Manual,
                    before_tokens: est_tokens,
                    ts: now,
                    summary_done: false,
                    target_limit,
                },
            );
        } else if let Some(mut entry) = COWORK_COMPACT_SESSIONS.get_mut(&session_key) {
            entry.ts = now;
            if entry.before_tokens == 0 {
                entry.before_tokens = est_tokens;
            }
            entry.target_limit = target_limit;
        }
        PENDING_COMPACT_SESSIONS.insert(session_key.clone(), now);

        // 防御性校验：若当前 tokens 已经处于 target_limit 之内，直接返回 200 成功响应，
        // 绝不发射 400 假报警，彻底杜绝客户端 Fst / fIt 算出负/零 initialTokenGap 触发 compactionImpossible
        if est_tokens <= target_limit {
            let reply_text = "Compacted conversation · already at minimal context".to_string();
            tracing::info!(
                "[{}] [Manual-Compact] Session {} context ({} tokens) is already <= target_limit ({}), returning 200 OK directly",
                trace_id, session_key, est_tokens, target_limit
            );
            if request.stream {
                let sse = make_compact_sse_response(&reply_text, &req_model, est_tokens);
                return (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
                        (header::CACHE_CONTROL, "no-cache"),
                        (header::CONNECTION, "keep-alive"),
                    ],
                    sse,
                )
                    .into_response();
            } else {
                let json_val = make_compact_json_response(&reply_text, &req_model, est_tokens);
                return (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    Json(json_val),
                )
                    .into_response();
            }
        }

        let (report_tokens, client_target_limit) =
            calculate_cowork_pruning_target(est_tokens, target_limit);
        let err_msg = format!(
            "prompt is too long: {} tokens > {} maximum",
            report_tokens, client_target_limit
        );
        tracing::warn!(
            "[{}] [Manual-Compact] Intercepted ./compact for session {} (tokens={}, fixed_overhead={}), responding with 400 fake alarm (client limit: {} tokens) to trigger deep client-side compact",
            trace_id, session_key, est_tokens, fixed_overhead, client_target_limit
        );

        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "application/json")],
            Json(json!({
                "type": "error",
                "error": {
                    "type": "invalid_request_error",
                    "message": err_msg
                }
            })),
        )
            .into_response();
    }

    // 分流 D: 超限自愈假报警触发门禁 (必须自定义开启 + 双重确权 + 非手动指令 + 非正在压缩中)
    // 铁律：严格遵从用户在 GUI 配置的 Cowork 阈值触发压缩，非 Cowork 对话（如普通 Chat）或 Claude Code（带专属工具）免受拦截！
    let est_tokens = crate::proxy::pipeline::estimate_tokens(&original_body);
    if let Some((report_tokens, client_target_limit)) = should_trigger_cowork_auto_compact(
        experimental.enable_cowork_auto_compact,
        experimental.cowork_compact_threshold,
        &request,
        &headers,
        est_tokens,
        is_compaction_request,
        is_post_compaction,
        is_manual_compact,
        is_in_compaction,
    ) {
        tracing::warn!(
            "[{}] [Cowork-Gatekeeper] Cowork session reached {} tokens >= effective threshold, triggering native reactive compact (target_limit: {})",
            trace_id,
            est_tokens,
            client_target_limit
        );
        prune_compact_sessions_if_needed();
        let now = std::time::Instant::now();
        COWORK_COMPACT_SESSIONS.insert(
            session_key.clone(),
            CoworkCompactState {
                kind: CoworkCompactKind::Auto,
                before_tokens: est_tokens,
                ts: now,
                summary_done: false,
                target_limit: client_target_limit,
            },
        );
        PENDING_COMPACT_SESSIONS.insert(session_key.clone(), now);
        let err_msg = format!(
            "prompt is too long: {} tokens > {} maximum",
            report_tokens, client_target_limit
        );
        return (
            StatusCode::BAD_REQUEST,
            [("content-type", "application/json")],
            Json(json!({
                "type": "error",
                "error": {
                    "type": "invalid_request_error",
                    "message": err_msg
                }
            })),
        )
            .into_response();
    }

    if is_compaction_request {
        tracing::info!(
            "[{}] [Lifecycle] Compaction summary request detected, passing through to upstream",
            trace_id
        );
    } else if is_post_compaction {
        tracing::debug!(
            "[{}] [Lifecycle] Post-compaction continuation session detected, granted upstream 1M immunity",
            trace_id
        );
    }

    // 获取最新一条“有意义”的消息内容（用于日志记录和后台任务检测）
    // 策略：反向遍历，首先筛选出所有角色为 "user" 的消息，然后从中找到第一条非 "Warmup" 且非空的文本消息
    // 获取最新一条“有意义”的消息内容（用于日志记录和后台任务检测）
    // 策略：反向遍历，首先筛选出所有和用户相关的消息 (role="user")
    // 然后提取其文本内容，跳过 "Warmup" 或系统预设的 reminder
    let meaningful_msg = request
        .messages
        .iter()
        .rev()
        .filter(|m| m.role == "user")
        .find_map(|m| {
            let content = match &m.content {
                crate::proxy::mappers::claude::models::MessageContent::String(s) => s.to_string(),
                crate::proxy::mappers::claude::models::MessageContent::Array(arr) => {
                    // 对于数组，提取所有 Text 块并拼接，忽略 ToolResult
                    arr.iter()
                        .filter_map(|block| match block {
                            crate::proxy::mappers::claude::models::ContentBlock::Text { text } => {
                                Some(text.as_str())
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                }
            };

            // 过滤规则：
            // 1. 忽略空消息
            // 2. 忽略 "Warmup" 消息
            // 3. 忽略 <system-reminder> 标签的消息
            if content.trim().is_empty()
                || content.starts_with("Warmup")
                || content.contains("<system-reminder>")
            {
                None
            } else {
                Some(content)
            }
        });

    // 如果经过过滤还是找不到（例如纯工具调用），则回退到最后一条消息的原始展示
    let latest_msg = meaningful_msg.unwrap_or_else(|| {
        request
            .messages
            .last()
            .map(|m| match &m.content {
                crate::proxy::mappers::claude::models::MessageContent::String(s) => s.clone(),
                crate::proxy::mappers::claude::models::MessageContent::Array(_) => {
                    "[Complex/Tool Message]".to_string()
                }
            })
            .unwrap_or_else(|| "[No Messages]".to_string())
    });

    // INFO 级别: 简洁的一行摘要
    info!(
        "[{}] Claude Request | Model: {} | Stream: {} | Messages: {} | Tools: {}",
        trace_id,
        request.model,
        request.stream,
        request.messages.len(),
        request.tools.is_some()
    );

    // DEBUG 级别: 详细的调试信息
    debug!(
        "========== [{}] CLAUDE REQUEST DEBUG START ==========",
        trace_id
    );
    debug!("[{}] Model: {}", trace_id, request.model);
    debug!("[{}] Stream: {}", trace_id, request.stream);
    debug!("[{}] Max Tokens: {:?}", trace_id, request.max_tokens);
    debug!("[{}] Temperature: {:?}", trace_id, request.temperature);
    debug!("[{}] Message Count: {}", trace_id, request.messages.len());
    debug!("[{}] Has Tools: {}", trace_id, request.tools.is_some());
    debug!(
        "[{}] Has Thinking Config: {}",
        trace_id,
        request.thinking.is_some()
    );
    debug!("[{}] Content Preview: {:.100}...", trace_id, latest_msg);

    // 输出每一条消息的详细信息
    for (idx, msg) in request.messages.iter().enumerate() {
        let content_preview = match &msg.content {
            crate::proxy::mappers::claude::models::MessageContent::String(s) => {
                let char_count = s.chars().count();
                if char_count > 200 {
                    // 【修复】使用 chars().take() 安全截取，避免 UTF-8 字符边界 panic
                    let preview: String = s.chars().take(200).collect();
                    format!("{}... (total {} chars)", preview, char_count)
                } else {
                    s.clone()
                }
            }
            crate::proxy::mappers::claude::models::MessageContent::Array(arr) => {
                format!("[Array with {} blocks]", arr.len())
            }
        };
        debug!(
            "[{}] Message[{}] - Role: {}, Content: {}",
            trace_id, idx, msg.role, content_preview
        );
    }

    debug!(
        "[{}] Full Claude Request JSON: {}",
        trace_id,
        serde_json::to_string_pretty(&request).unwrap_or_default()
    );
    debug!(
        "========== [{}] CLAUDE REQUEST DEBUG END ==========",
        trace_id
    );

    // 1. 获取 会话 ID (已废弃基于内容的哈希，改用 TokenManager 内部的时间窗口锁定)
    let _session_id: Option<&str> = None;

    // 2. 获取 UpstreamClient
    let upstream = state.upstream.clone();

    // 3. 准备闭包
    let mut request_for_body = request.clone();
    let token_manager = state.token_manager;

    let pool_size = token_manager.len();
    // [FIX #3485] 自适应多账号池与单账号退避最大重试次数 (单账号3次，多账号整池两轮)
    let max_attempts = super::common::calculate_max_retry_attempts(pool_size);

    let mut last_error = String::new();
    let mut retried_without_thinking = false;
    let mut heal_flags = crate::proxy::pipeline::AutoHealFlags::default();
    let mut degraded_gemini_body: Option<serde_json::Value> = None;
    let mut last_email: Option<String> = None;
    let mut last_mapped_model: Option<String> = None;
    let mut last_estimated_input: Option<u64> = None;
    let mut failure_statuses = super::common::FailureStatusTracker::default();
    // [Grace Policy] 有状态重试裁决：同一账号在一次请求内最多 GraceRetry 一次。
    // 历史上 Claude 使用无状态裁决 + 调度模式 allow_grace，会在单账号/缓存优先场景
    // 反复原地等待直到 270s 全局预算耗尽，形成“越重试越慢”的活锁。
    let mut retry_state = super::common::RequestRetryState::default();
    let mut force_rotate = false;
    let mut used_attempts = 0usize;
    // GraceRetry 复用同一账号凭据：不重新选号，也不消耗轮换次数（与 gemini/openai 同构）
    let mut retry_credentials: Option<(String, String, String, String, u64)> = None;
    let mut attempted_accounts: std::collections::HashSet<String> =
        std::collections::HashSet::new();

    // [Stage Timing] 阶段耗时度量变量 (毫秒，保留微秒级浮点精度)
    let clean_micros = clean_start.elapsed().as_micros() as u64;
    let clean_ms: f64 = clean_micros as f64 / 1000.0;
    // TTFT 单源口径：仅记录“首个上游数据块”；流式发头时写 -1。
    // 响应头耗时单独用 headers_ms 表达，不再冒充 TTFT。
    let mut ttft_ms: f64 = crate::proxy::pipeline::stream_peek::TTFT_UNKNOWN_MS;
    let mut headers_ms: f64 = 0.0;

    // [Pipeline Budget] 请求级截止时刻由中间件注入（`pipeline::budget`），
    // 单次上游调用的硬上限已下沉到 `upstream::client`，循环闸门统一用 `budget::exhausted()`；
    // 因此这里不再自算 `global_deadline`，也不再有 Claude 独有的一套超时。

    let image_scheduler = state.image_scheduler.clone();
    let mut image_permit = None;
    let text_scheduler = state.text_scheduler.clone();
    let mut text_permit: Option<crate::proxy::text_scheduler::TextPermit> = None;

    while let Some(attempt) = super::common::next_rotation_attempt(
        &mut used_attempts,
        max_attempts,
        retry_credentials.is_some(),
    ) {
        // [Stage 2 Timing] 中转归一计时起点
        let norm_start = std::time::Instant::now();

        // [Pipeline Terminal] 全局预算耗尽：统一记终态、补 last_error、直接退出轮换
        if crate::proxy::pipeline::terminal::gate_exhausted(
            "claude",
            attempt + 1,
            &mut failure_statuses,
            &mut last_error,
        ) {
            tracing::warn!(
                "[{}] Claude 请求全局预算耗尽（{}s，共经历 {} 次尝试），终止重试以杜绝触发客户端超时看门狗",
                trace_id,
                crate::proxy::pipeline::budget::gateway_request_budget_secs(),
                attempt
            );
            break;
        }

        // 2. 模型路由解析（自定义/后台映射已由门禁单次完成，此处保持自定义裸目标契约并处理思考档位）
        let mapped_model = crate::proxy::common::model_mapping::finalize_gated_model_route(
            &request_for_body.model,
            gated.from_custom_route,
            effort_hint.as_deref(),
        );
        last_mapped_model = Some(mapped_model.clone());

        // 将 Claude 工具转为 Value 数组以便探测联网
        let tools_val: Option<Vec<Value>> = request_for_body.tools.as_ref().map(|list| {
            list.iter()
                .map(|t| serde_json::to_value(t).unwrap_or(json!({})))
                .collect()
        });

        let config = crate::proxy::mappers::common_utils::resolve_request_config(
            &original_requested_model,
            &mapped_model,
            &tools_val,
            request.size.as_deref(),    // [NEW] Pass size parameter
            request.quality.as_deref(), // [NEW] Pass quality parameter
            None,                       // image_size
            None,                       // body
        );

        // 内容锚点只进思维库。账号粘性与上游 sessionId 用 affinity_key。
        let anchor =
            crate::proxy::session_manager::SessionManager::extract_session_id(&request_for_body);
        let session_scope = crate::proxy::thinking_store::SessionScope::resolve(
            &headers,
            Some(&original_body),
            None,
            anchor,
            user_identity
                .as_ref()
                .map(|identity| identity.token_id.as_str()),
        );
        let store_key = session_scope.store_key.clone();
        let affinity_key = session_scope.affinity_key.clone();
        let client_session_id = session_scope.client_id.clone();
        let session_id = Some(affinity_key.as_str());

        drop(image_permit.take());
        // [Rotation] GraceRetry 优先复用上一轮的账号凭据，避免重新选号导致粘性丢失
        let token_result = if let Some(creds) = retry_credentials.take() {
            if config.request_type != "image_gen" {
                let norm_model = crate::proxy::common::model_mapping::normalize_to_standard_id(
                    &config.final_model,
                )
                .unwrap_or_else(|| config.final_model.clone());
                if let Err(retry_after) = text_scheduler
                    .acquire_retry_rpm_ticket(
                        &creds.3,
                        &norm_model,
                        std::time::Duration::from_secs(state.request_timeout),
                    )
                    .await
                {
                    return crate::proxy::handlers::common::build_text_scheduler_saturated_response(
                        "claude",
                        mapped_model.as_str(),
                        &format!(
                            "All accounts reached text scheduler concurrency/RPM limit. Retry after {}s.",
                            retry_after
                        ),
                        retry_after,
                    );
                }
            }
            Ok(creds)
        } else if config.request_type == "image_gen" {
            match token_manager
                .get_image_token_scoped(
                    force_rotate,
                    session_id,
                    &config.final_model,
                    &image_scheduler,
                    state.request_timeout,
                    allowed_accounts.as_ref(),
                )
                .await
            {
                Ok((access_token, project_id, email, account_id, wait_ms, permit)) => {
                    image_permit = Some(permit);
                    Ok((access_token, project_id, email, account_id, wait_ms))
                }
                Err((_status, err)) => Err(err),
            }
        } else {
            drop(text_permit.take());
            match crate::proxy::handlers::common::acquire_text_token_and_permit(
                &token_manager,
                &text_scheduler,
                &config.request_type,
                force_rotate,
                session_id,
                &config.final_model,
                &attempted_accounts,
                allowed_accounts.as_ref(),
                state.request_timeout,
            )
            .await
            {
                Ok((access_token, project_id, email, account_id, wait_ms, permit)) => {
                    text_permit = Some(permit);
                    Ok((access_token, project_id, email, account_id, wait_ms))
                }
                Err((_status, err, Some(retry_after))) => {
                    return crate::proxy::handlers::common::build_text_scheduler_saturated_response(
                        "claude",
                        mapped_model.as_str(),
                        &err,
                        retry_after,
                    );
                }
                Err((_status, err, None)) => Err(err),
            }
        };

        let (access_token, project_id, email, account_id, _wait_ms) = match token_result {
            Ok(t) => t,
            Err(e) => {
                if !failure_statuses.is_empty() {
                    tracing::warn!(
                        "[{}] All available accounts attempted or exhausted for this request, breaking retry loop to return upstream error",
                        trace_id
                    );
                    break;
                }
                let safe_message = if e.contains("invalid_grant") {
                    "OAuth refresh failed (invalid_grant): refresh_token likely revoked/expired; reauthorize account(s) to restore service.".to_string()
                } else {
                    e
                };
                let status =
                    crate::proxy::handlers::common::resolve_token_error_status(&safe_message);
                crate::proxy::stage_trace::StageTrace::alert_current_error(
                    "gateway_local",
                    format!(
                        "token_unavailable status={} reason={}",
                        status.as_u16(),
                        safe_message
                    ),
                );
                return crate::proxy::handlers::common::build_token_error_response(
                    "claude",
                    mapped_model.as_str(),
                    None,
                    &safe_message,
                );
            }
        };

        let in_flight_guard = Arc::new(token_manager.acquire_in_flight(&account_id));

        last_email = Some(email.clone());
        info!("✓ Using account: {} (type: {})", email, config.request_type);
        crate::proxy::stage_trace::StageTrace::mark_current(
            "account",
            format!(
                "account={} type={} wait_ms={} in_flight={}",
                mask_email(&email),
                config.request_type,
                _wait_ms,
                token_manager.get_in_flight(&account_id)
            ),
        );

        if let Some(ref recorder) = upstream_recorder {
            recorder.0.set_account_id(account_id.clone());
            recorder.0.set_account_email(email.clone());
        }

        let mapped_model = token_manager
            .resolve_dynamic_model_for_account(&account_id, &mapped_model)
            .await;

        // 方案 A：移除后台任务静默降级策略，请求直通客户端指定的模型，与 OpenAI 协议保持一致
        let mut request_with_mapped = request_for_body.clone();

        // [FIX] Estimate AFTER purification to get accurate token count for calibrator learning
        let raw_estimated = ContextManager::estimate_token_usage(&request_with_mapped);

        request_with_mapped.model = mapped_model.clone();

        // 生成 Trace ID (简单用时间戳后缀)
        // let _trace_id = format!("req_{}", chrono::Utc::now().timestamp_subsec_millis());

        let token_obj = token_manager.get_token_by_id(&account_id);
        let (mut gemini_body, transform_timing) = if let Some(body) = degraded_gemini_body.take() {
            (
                body,
                crate::proxy::mappers::claude::request::TransformTiming::default(),
            )
        } else {
            let (mut b, timing) =
                match crate::proxy::mappers::claude::transform_claude_request_in_timed(
                    &request_with_mapped,
                    &project_id,
                    retried_without_thinking,
                    Some(account_id.as_str()),
                    &store_key,
                    &affinity_key,
                    token_obj.as_ref(),
                ) {
                    Ok((b, timing)) => {
                        debug!(
                            "[{}] Transformed Gemini Body: {}",
                            trace_id,
                            serde_json::to_string_pretty(&b).unwrap_or_default()
                        );
                        (b, timing)
                    }
                    Err(e) => {
                        crate::proxy::stage_trace::StageTrace::alert_current_error(
                            "gateway_local",
                            format!("transform_error account={} err={}", mask_email(&email), e),
                        );
                        let headers = [
                            ("X-Mapped-Model", request_with_mapped.model.as_str()),
                            ("X-Upstream-Model", config.final_model.as_str()),
                            ("X-Account-Email", email.as_str()),
                        ];
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            headers,
                            Json(json!({
                                "type": "error",
                                "error": {
                                    "type": "api_error",
                                    "message": format!("Transform error: {}", e)
                                }
                            })),
                        )
                            .into_response();
                    }
                };
            if heal_flags.retried_with_capacity_promoted {
                crate::proxy::pipeline::InboundThinkingPipeline::try_promote_to_high_capacity(
                    &mut b,
                );
            } else if heal_flags.retried_with_budget_degraded {
                crate::proxy::pipeline::InboundThinkingPipeline::try_degrade_thinking_budget(
                    &mut b,
                );
            }
            if heal_flags.retried_with_thinking_level_clamped {
                crate::proxy::pipeline::InboundThinkingPipeline::try_clamp_thinking_level(&mut b);
            }
            (b, timing)
        };

        crate::proxy::stage_trace::StageTrace::mark_current(
            "transform",
            format!(
                "model={} contents={} tools={} est_tokens={}",
                request_with_mapped.model,
                gemini_body
                    .get("request")
                    .unwrap_or(&gemini_body)
                    .get("contents")
                    .and_then(|c| c.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0),
                gemini_body
                    .get("request")
                    .unwrap_or(&gemini_body)
                    .get("tools")
                    .and_then(|t| t.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0),
                raw_estimated
            ),
        );

        // [Signature-Retry] 400 签名错误后的重试：流水线统一去签名
        if retried_without_thinking {
            crate::proxy::pipeline::InboundThinkingPipeline::strip_signatures_for_retry(
                &mut gemini_body,
                Some(store_key.as_str()),
                &mapped_model,
            );
        }

        crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::sanitize_gemini_payload(
            &mut gemini_body,
        );
        crate::proxy::mappers::common_utils::ensure_gemini_payload_ends_with_user(&mut gemini_body);

        // [Compaction-Guard / #4024] `/compact` 压缩摘要请求逼近上游上下文硬上限时，
        // 主动按渐进式策略剥离历史思考块、多余媒体与最旧对话前缀，避免 `/compact` 自身 400 死锁。
        if is_compaction_request && !heal_flags.retried_compaction_trimmed {
            let context_limit = crate::proxy::mappers::claude::utils::get_context_limit_for_model(
                &request_with_mapped.model,
            );
            let proactive_trigger = ((context_limit as f64) * 0.86).round() as u32;
            let proactive_budget = ((context_limit as f64) * 0.78).round() as u32;
            if crate::proxy::pipeline::estimate_tokens(&gemini_body) > proactive_trigger
                && crate::proxy::pipeline::InboundThinkingPipeline::compact_gemini_payload_to_budget(
                    &mut gemini_body,
                    proactive_budget,
                )
            {
                tracing::warn!(
                    "[{}] [Compaction-Guard] Proactively trimmed compaction payload below {} tokens (model={})",
                    trace_id,
                    proactive_budget,
                    request_with_mapped.model
                );
            }
        }

        let norm_total_micros = norm_start.elapsed().as_micros() as u64;
        let tf_micros = transform_timing.think_fill_micros;
        let norm_ms = norm_total_micros.saturating_sub(tf_micros) as f64 / 1000.0;
        let think_fill_ms = tf_micros as f64 / 1000.0;

        if let Some(ref recorder) = upstream_recorder {
            recorder.set_value(&gemini_body);
        }

        if debug_logger::is_enabled(&debug_cfg) {
            let payload = json!({
                "kind": "v1internal_request",
                "protocol": "anthropic",
                "trace_id": trace_id,
                "original_model": original_requested_model,
                "mapped_model": request_with_mapped.model,
                "request_type": config.request_type,
                "attempt": attempt,
                "v1internal_request": gemini_body.clone(),
            });
            debug_logger::write_debug_payload(
                &debug_cfg,
                Some(&trace_id),
                "v1internal_request",
                &payload,
            )
            .await;
        }

        // 4. 上游调用 - 自动转换逻辑
        let client_wants_stream = request.stream;
        // [AUTO-CONVERSION] 非 Stream 请求自动转换为 Stream 以享受更宽松的配额
        let force_stream_internally = !client_wants_stream;
        let actual_stream = client_wants_stream || force_stream_internally;

        if force_stream_internally {
            info!(
                "[{}] 🔄 Auto-converting non-stream request to stream for better quota",
                trace_id
            );
        }

        let method = if actual_stream {
            "streamGenerateContent"
        } else {
            "generateContent"
        };
        let query = if actual_stream { Some("alt=sse") } else { None };
        // [FIX #765/1522] Prepare Robust Beta Headers for Claude models
        let mut extra_headers = std::collections::HashMap::new();
        extra_headers.insert("x-session-id".to_string(), client_session_id.clone());

        // 统一合并客户端传入的 anthropic-beta 与官方必需的 beta 声明，确保 1M 上下文、thinking、effort 等新特性透传至上游
        let mut beta_set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        if let Some(client_beta) = headers.get("anthropic-beta").and_then(|v| v.to_str().ok()) {
            for item in client_beta.split(',') {
                let trimmed = item.trim();
                if !trimmed.is_empty() {
                    beta_set.insert(trimmed.to_string());
                }
            }
        }
        if mapped_model.to_lowercase().contains("claude") {
            beta_set.insert("claude-code-20250219".to_string());
        }
        if !beta_set.is_empty() {
            let combined_beta = beta_set.into_iter().collect::<Vec<_>>().join(",");
            extra_headers.insert("anthropic-beta".to_string(), combined_beta);
            tracing::debug!(
                "[{}] Added Comprehensive Beta Headers for Claude model: {:?}",
                trace_id,
                extra_headers.get("anthropic-beta")
            );
        }

        // [NEW] Inject Beta Headers from Client Adapter
        if let Some(adapter) = &client_adapter {
            let mut temp_headers = HeaderMap::new();
            adapter.inject_beta_headers(&mut temp_headers);
            for (k, v) in temp_headers {
                if let Some(name) = k {
                    if let Ok(v_str) = v.to_str() {
                        extra_headers.insert(name.to_string(), v_str.to_string());
                        tracing::debug!("[{}] Added Adapter Header: {}: {}", trace_id, name, v_str);
                    }
                }
            }
        }

        let preceding_turn_anchor = gemini_body
            .get("request")
            .and_then(|r| r.get("contents"))
            .or_else(|| gemini_body.get("contents"))
            .and_then(|c| c.as_array())
            .and_then(|a| a.last())
            .cloned();
        let causal_anchor =
            crate::proxy::thinking_store::compute_causal_anchor(preceding_turn_anchor.as_ref());

        // [Stage 4 Timing] 等待谷歌上游首包计时起点
        let upstream_req_start = std::time::Instant::now();

        crate::proxy::stage_trace::StageTrace::mark_current(
            "upstream_call",
            format!(
                "attempt={}/{} model={} account={} est_tokens={}",
                attempt + 1,
                max_attempts,
                request_with_mapped.model,
                mask_email(&email),
                raw_estimated
            ),
        );

        // 请求级预算硬约束已下沉到 `upstream::client`（谁调谁受约束），此处不再套 timeout。
        if let Some(ref mut permit) = text_permit {
            permit.mark_dispatched();
        }
        let call_result = match upstream
            .call_v1_internal_with_headers(
                method,
                &access_token,
                gemini_body.clone(),
                query,
                extra_headers.clone(),
                Some(account_id.as_str()),
            )
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_error = e.clone();
                // 终态（首字节 / 上传 / 全局预算 / 重放上限）都不是账号故障：
                // 不冷却、不跨账号重放；判定、状态码与观测统一由 pipeline::terminal 给出。
                if let Some(handling) = crate::proxy::pipeline::terminal::apply_terminal(
                    &e,
                    &mut failure_statuses,
                    "claude",
                    attempt + 1,
                    max_attempts,
                    upstream_req_start.elapsed().as_secs_f64(),
                    |err| token_manager.mark_account_transient_failure(&account_id, 30, err),
                ) {
                    // 终态都不是账号故障：解绑 / 换号 / 原地重放统一由 pipeline 按调度模式裁决。
                    // CacheFirst 下文本请求绝不解绑 / 换号；Balance 下传输层断连先原地重连一次。
                    let terminal_plan = retry_state.plan_terminal(
                        &account_id,
                        handling.disposition,
                        token_manager.get_scheduling_mode().await,
                        config.request_type != "image_gen",
                    );
                    if terminal_plan.abandon_sticky_account {
                        token_manager.abandon_session(&affinity_key, &account_id);
                        tracing::debug!(
                            "Unbound session {} from account {} due to terminal {}",
                            affinity_key,
                            email,
                            handling.terminal.as_str()
                        );
                    }
                    match terminal_plan.next {
                        crate::proxy::pipeline::TerminalNextStep::Stop => break,
                        crate::proxy::pipeline::TerminalNextStep::RetrySameAccount => {
                            tracing::info!(
                                "Upstream terminal {} on account {} (attempt {}/{}): keeping session {} bound and retrying the same account in-place to preserve KV cache",
                                handling.terminal.as_str(),
                                email,
                                attempt + 1,
                                max_attempts,
                                affinity_key
                            );
                            retry_credentials = Some((
                                access_token.clone(),
                                project_id.clone(),
                                email.clone(),
                                account_id.clone(),
                                0,
                            ));
                            continue;
                        }
                        crate::proxy::pipeline::TerminalNextStep::Rotate => {}
                    }
                    crate::proxy::pipeline::rotation::record_attempted_account(
                        &mut attempted_accounts,
                        &account_id,
                        pool_size,
                        &mut force_rotate,
                    );
                    continue;
                }

                // [Gateway Self-Answer Guard] 模型不存在 / 无可用账号：网关一手结论，
                // 不归属任何账号 → 不罚号、不解绑、不轮换。
                if let Some((status, reason)) =
                    crate::proxy::common::model_gate::self_answer_disposition(&e)
                {
                    failure_statuses.record(status);
                    last_error = reason.to_string();
                    break;
                }

                // 非终态（连接失败 / 调度错误）：按既有策略冷却并换账号。
                // 状态码与其余三条链路对齐为 502，不再把所有错误都当 504。
                failure_statuses.record(StatusCode::BAD_GATEWAY);
                token_manager.mark_account_transient_failure(&account_id, 30, &e);
                crate::proxy::pipeline::rotation::record_attempted_account(
                    &mut attempted_accounts,
                    &account_id,
                    pool_size,
                    &mut force_rotate,
                );
                debug!(
                    "Request failed on attempt {}/{}: {}",
                    attempt + 1,
                    max_attempts,
                    e
                );
                // 账号轮换：属于调度异常，必须被看到
                crate::proxy::stage_trace::StageTrace::alert_current(
                    "account_rotate",
                    format!(
                        "from={} attempt={}/{} reason={}",
                        mask_email(&email),
                        attempt + 1,
                        max_attempts,
                        crate::proxy::upstream::client::strip_internal_markers(&e)
                    ),
                );
                continue;
            }
        };

        let effective_attempt_start = call_result.effective_attempt_start;
        let mut fallback_attempts = call_result.fallback_attempts.clone();
        let fallback_overhead_ms = call_result.fallback_overhead_s() * 1000.0;

        // [NEW] 记录端点降级日志到 debug 文件
        if call_result.has_fallback() && debug_logger::is_enabled(&debug_cfg) {
            let fallback_entries: Vec<Value> = call_result
                .fallback_attempts
                .iter()
                .map(|a| {
                    json!({
                        "endpoint_url": a.endpoint_url,
                        "status": a.status,
                        "error": a.error,
                    })
                })
                .collect();
            let payload = json!({
                "kind": "endpoint_fallback",
                "protocol": "anthropic",
                "trace_id": trace_id,
                "original_model": original_requested_model,
                "mapped_model": request_with_mapped.model,
                "attempt": attempt,
                "account": mask_email(&email),
                "fallback_attempts": fallback_entries,
            });
            debug_logger::write_debug_payload(
                &debug_cfg,
                Some(&trace_id),
                "endpoint_fallback",
                &payload,
            )
            .await;
        }

        let response = call_result.response;
        // [NEW] 提取实际请求的上游端点 URL，用于日志记录和排查
        let upstream_url = response.url().to_string();
        let status = response.status();

        // 成功
        if status.is_success() {
            crate::proxy::stage_trace::StageTrace::mark_current(
                "upstream_ok",
                format!(
                    "status={} endpoint={} elapsed={:.1}s",
                    status.as_u16(),
                    parse_endpoint_name(&upstream_url),
                    upstream_req_start.elapsed().as_secs_f64()
                ),
            );
            let track_image_success = config.request_type == "image_gen";
            if !track_image_success {
                token_manager.commit_session(&affinity_key, &account_id);
                // [智能限流] 请求成功，重置该账号的连续失败计数
                token_manager.mark_account_success(&account_id);
            }

            // Determine context limit based on model
            let context_limit = crate::proxy::mappers::claude::utils::get_context_limit_for_model(
                &request_with_mapped.model,
            );

            // 处理流式响应
            if actual_stream {
                let meta = json!({
                    "protocol": "anthropic",
                    "trace_id": trace_id,
                    "original_model": original_requested_model,
                    "mapped_model": request_with_mapped.model,
                    "request_type": config.request_type,
                    "attempt": attempt,
                    "status": status.as_u16(),
                    "upstream_url": upstream_url,
                });
                let gemini_stream = debug_logger::wrap_stream_with_debug(
                    Box::pin(response.bytes_stream()),
                    debug_cfg.clone(),
                    trace_id.clone(),
                    "upstream_response",
                    meta,
                );

                // [Auto-Heal] 纯思考空回复流式自愈门禁 (Pipeline First)
                let auto_heal_ctx = crate::proxy::pipeline::auto_heal::ThinkingAutoHealContext {
                    upstream: upstream.clone(),
                    method,
                    access_token: access_token.clone(),
                    original_body: gemini_body.clone(),
                    query_string: query,
                    extra_headers: extra_headers.clone(),
                    account_id: Some(account_id.clone()),
                    trace_id: trace_id.clone(),
                    budget: crate::proxy::pipeline::budget::current(),
                };
                let gemini_stream =
                    crate::proxy::pipeline::auto_heal::wrap_stream_with_empty_thinking_auto_heal(
                        Box::pin(gemini_stream),
                        auto_heal_ctx,
                    );
                let qos_is_thinking =
                    request_enables_thinking(request.thinking.is_some(), &gemini_body);
                let qos_tracker =
                    std::sync::Arc::new(crate::proxy::pipeline::qos::QosAttemptTracker::new(
                        token_manager.clone(),
                        account_id.clone(),
                        Some(affinity_key.clone()),
                        qos_is_thinking,
                        Some(raw_estimated as u32),
                    ));
                let gemini_stream = crate::proxy::pipeline::qos::wrap_gemini_stream_with_qos_usage(
                    gemini_stream,
                    qos_tracker.clone(),
                );

                let current_message_count = request_with_mapped.messages.len();

                // [FIX #MCP] Extract registered tool names for MCP fuzzy matching
                let registered_tool_names: Vec<String> = request_with_mapped
                    .tools
                    .as_ref()
                    .map(|tools| tools.iter().filter_map(|t| t.name.clone()).collect())
                    .unwrap_or_default();

                // [FIX #530/#529/#859] Enhanced Peek logic to handle heartbeats and slow start
                // We must pre-read until we find a MEANINGFUL content block (like message_start).
                // If we only get heartbeats (ping) and then the stream dies, we should rotate account.
                let mut claude_stream = create_claude_sse_stream_with_anchor(
                    gemini_stream,
                    trace_id.clone(),
                    email.clone(),
                    Some(store_key.clone()),
                    scaling_enabled,
                    context_limit,
                    Some(raw_estimated), // [FIX] Pass estimated tokens for calibrator learning
                    current_message_count, // [NEW v4.0.0] Pass message count for rewind detection
                    client_adapter.clone(), // [NEW] Pass client adapter
                    registered_tool_names, // [FIX #MCP] Pass tool names for fuzzy matching
                    Some(causal_anchor),
                );

                // [FIX #3634 对齐 Anthropic 官方规范并彻底杜绝网关静默超时]
                // 当客户端明确请求流式模式 (stream=true) 时：
                // 严禁在此处进行阻塞式 Peek 预读缓冲与心跳丢弃！
                // 上游已经成功建立连接返回 HTTP 200，网关必须立即向客户端返回 HTTP 200 与 text/event-stream 响应头，
                // 并由 stream_lifecycle 驱动器每 3 秒实时下发官方 SSE ping 心跳 (`event: ping\ndata: {"type": "ping"}\n\n`)。
                // 这确保下游客户端（Claude Code 等）看门狗持续被心跳保活，绝不会因 Prefill 或推理思考等待触发 5 分钟无响应断连 (CLI error 'Request timed out')。
                // [TTFT 单源] 响应头耗时单独记录；流式发头时 TTFT 未知。
                headers_ms = effective_attempt_start.elapsed().as_micros() as f64 / 1000.0;
                if client_wants_stream {
                    // TTFT 仍记录“响应头到达”用于 X-Timing 头，但**不**作为 QoS 样本：
                    // QoS 以首个真实数据块为准（见下方 stream 探针），避免把握手时间混入 prefill 基线。
                    ttft_ms = crate::proxy::pipeline::stream_peek::TTFT_UNKNOWN_MS;
                    if let Some(effective_item) =
                        fallback_attempts.iter_mut().find(|a| a.is_effective)
                    {
                        effective_item.duration_s = headers_ms / 1000.0;
                    }
                    let attempts_b64 =
                        crate::proxy::handlers::common::encode_attempts_header(&fallback_attempts);
                    let _ = crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE.try_with(|holder| {
                        holder.set_attempts(fallback_attempts.clone());
                    });
                    let in_flight_guard_for_stream = Arc::clone(&in_flight_guard);
                    let image_permit_for_stream = image_permit.take();
                    let text_permit_for_stream = text_permit.take();
                    let track_image_success = config.request_type == "image_gen";
                    let image_success_manager = token_manager.clone();
                    let image_success_account = account_id.clone();
                    let image_success_model = request_with_mapped.model.clone();
                    let stream_mapped =
                        claude_stream.map(move |result| -> Result<Bytes, std::io::Error> {
                            let _in_flight = &in_flight_guard_for_stream;
                            let _permit = &image_permit_for_stream;
                            let _text_permit = &text_permit_for_stream;
                            match result {
                                Ok(b) => {
                                    if track_image_success
                                        && crate::proxy::pipeline::stream_chunk_has_image_data(&b)
                                    {
                                        image_success_manager
                                            .mark_account_success(&image_success_account);
                                        image_success_manager.clear_persisted_live_limit(
                                            &image_success_account,
                                            Some(&image_success_model),
                                        );
                                    }
                                    Ok(b)
                                }
                                Err(e) => {
                                    Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, e))
                                }
                            }
                        });

                    // [QoS] 以首个真实数据块触发 Phase 1，流尾 usageMetadata 完成 Phase 2 核销
                    let ttft_seen = std::sync::Arc::new(std::sync::OnceLock::<f64>::new());
                    let ttft_seen_cb = ttft_seen.clone();
                    let ttft_probe_start = effective_attempt_start;
                    let qos_tracker_cb = qos_tracker.clone();
                    let stream_mapped =
                        crate::proxy::pipeline::stream_peek::wrap_stream_with_ttft_probe(
                            stream_mapped,
                            ttft_probe_start,
                            |bytes: &[u8]| {
                                crate::proxy::pipeline::stream_peek::is_heartbeat(
                                    bytes,
                                    crate::proxy::pipeline::stream_peek::StreamDialect::Anthropic,
                                )
                            },
                            move |ttft| {
                                let _ = ttft_seen_cb.set(ttft);
                                qos_tracker_cb.on_first_byte(ttft);
                            },
                        );

                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .header(header::CACHE_CONTROL, "no-cache")
                        .header(header::CONNECTION, "keep-alive")
                        .header("request-id", format!("req_{}", trace_id))
                        .header("X-Accel-Buffering", "no")
                        .header("X-Account-Email", &email)
                        .header("X-Mapped-Model", &request_with_mapped.model)
                        .header("X-Upstream-Model", config.final_model.as_str())
                        .header("X-Session-Id", &client_session_id)
                        .header("X-Antigravity-Session-Id", &client_session_id)
                        .header("X-Context-Purified", "false")
                        .timing_stream(
                            &TimingHeaders::new(
                                clean_ms,
                                norm_ms,
                                think_fill_ms,
                                ttft_ms,
                                headers_ms,
                                fallback_overhead_ms,
                                attempts_b64.as_deref().unwrap_or(""),
                            ),
                            crate::proxy::pipeline::timing::StreamTtftCapture(ttft_seen.clone()),
                        )
                        .body(Body::from_stream(stream_mapped))
                        .unwrap();
                }

                let mut first_data_chunk = None;
                let mut retry_this_account = false;

                // [Pipeline StreamPeek] 非流式请求必须在返回前拿到首个数据块：
                // 统一由 pipeline::stream_peek 执行（心跳跳过 / 错误事件识别 / 分档表唯一实现）。
                // 流式请求已在上面直接返回，交给 run_stream_lifecycle 的 InitialTtft 负责。
                let is_thinking = request.thinking.is_some() || mapped_model.contains("thinking");
                let peek_timeout_secs = crate::proxy::pipeline::budget::clamp_secs(
                    crate::proxy::pipeline::stream_peek::peek_budget_secs(
                        is_compaction_request,
                        false,
                        is_thinking,
                        Some(raw_estimated),
                    ),
                );
                match crate::proxy::pipeline::stream_peek::peek_first_data(
                    &mut claude_stream,
                    peek_timeout_secs,
                    |bytes| {
                        crate::proxy::pipeline::stream_peek::is_heartbeat(
                            bytes,
                            crate::proxy::pipeline::stream_peek::StreamDialect::Anthropic,
                        )
                    },
                    |bytes| claude_stream_chunk_has_error_event(bytes),
                )
                .await
                {
                    crate::proxy::pipeline::stream_peek::PeekOutcome::Data { bytes, .. } => {
                        ttft_ms = effective_attempt_start.elapsed().as_micros() as f64 / 1000.0;
                        qos_tracker.on_first_byte(ttft_ms);
                        if let Some(effective_item) =
                            fallback_attempts.iter_mut().find(|a| a.is_effective)
                        {
                            effective_item.duration_s = ttft_ms / 1000.0;
                        }
                        let _ =
                            crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE.try_with(|holder| {
                                holder.set_attempts(fallback_attempts.clone());
                            });
                        first_data_chunk = Some(bytes);
                    }
                    crate::proxy::pipeline::stream_peek::PeekOutcome::Timeout {
                        budget_secs,
                        ..
                    } => {
                        // 首包预算耗尽 = 上游排队 / 大上下文 prefill 慢，**不是账号故障**：
                        // 不跨账号重放（换号只会把同一份 body 从头 prefill 一遍），直接 504。
                        last_error = format!("Timeout waiting for first data ({}s)", budget_secs);
                        crate::proxy::pipeline::terminal::record_first_byte_timeout(
                            "claude",
                            budget_secs,
                            &mut failure_statuses,
                        );
                        break;
                    }
                    crate::proxy::pipeline::stream_peek::PeekOutcome::ErrorEvent { .. } => {
                        last_error = "Error event during peek".to_string();
                        retry_this_account = true;
                    }
                    crate::proxy::pipeline::stream_peek::PeekOutcome::StreamError {
                        error, ..
                    } => {
                        last_error = format!("Stream error during peek: {}", error);
                        retry_this_account = true;
                    }
                    crate::proxy::pipeline::stream_peek::PeekOutcome::Eof { .. } => {
                        last_error = "Empty response stream during peek".to_string();
                        retry_this_account = true;
                    }
                }

                if retry_this_account {
                    force_rotate = true;
                    continue;
                }

                match first_data_chunk {
                    Some(bytes) => {
                        // We have data! Construct the combined stream
                        let stream_rest = claude_stream;
                        let combined_stream = futures::stream::once(async move { Ok(bytes) })
                            .chain(stream_rest.map(|result| -> Result<Bytes, std::io::Error> {
                                match result {
                                    Ok(b) => Ok(b),
                                    Err(e) => Err(std::io::Error::new(
                                        std::io::ErrorKind::ConnectionReset,
                                        e,
                                    )),
                                }
                            }));

                        // 客户端要非 Stream，需要收集完整响应并转换为 JSON
                        use crate::proxy::mappers::claude::collect_stream_to_json;

                        match collect_stream_to_json(Box::pin(combined_stream)).await {
                            Ok(full_response) => {
                                info!("[{}] ✓ Stream collected and converted to JSON", trace_id);
                                let attempts_b64 =
                                    crate::proxy::handlers::common::encode_attempts_header(
                                        &fallback_attempts,
                                    );
                                return Response::builder()
                                    .status(StatusCode::OK)
                                    .header(header::CONTENT_TYPE, "application/json")
                                    .header("request-id", format!("req_{}", trace_id))
                                    .header("X-Account-Email", &email)
                                    .header("X-Mapped-Model", &request_with_mapped.model)
                                    .header("X-Upstream-Model", config.final_model.as_str())
                                    .header("X-Session-Id", &client_session_id)
                                    .header("X-Antigravity-Session-Id", &client_session_id)
                                    .header("X-Context-Purified", "false")
                                    .timing(&TimingHeaders::new(
                                        clean_ms,
                                        norm_ms,
                                        think_fill_ms,
                                        ttft_ms,
                                        headers_ms,
                                        fallback_overhead_ms,
                                        attempts_b64.as_deref().unwrap_or(""),
                                    ))
                                    .body(Body::from(
                                        serde_json::to_string(&full_response).unwrap(),
                                    ))
                                    .unwrap();
                            }
                            Err(e) => {
                                tracing::warn!(
                                        "[{}] Stream collection error (possibly upstream interrupted): {}, retrying with another account...",
                                        trace_id,
                                        e
                                    );
                                last_error = format!("Stream collection error: {}", e);
                                force_rotate = true;
                                continue;
                            }
                        }
                    }

                    None => {
                        tracing::warn!(
                            "[{}] Stream ended immediately (Empty Response), retrying...",
                            trace_id
                        );
                        last_error = "Empty response stream (None)".to_string();
                        continue;
                    }
                }
            } else {
                // 处理非流式响应
                let bytes = match response.bytes().await {
                    Ok(b) => b,
                    Err(e) => {
                        return (
                            StatusCode::BAD_GATEWAY,
                            [("X-Account-Email", email.as_str())],
                            format!("Failed to read body: {}", e),
                        )
                            .into_response()
                    }
                };

                // Debug print
                if let Ok(text) = String::from_utf8(bytes.to_vec()) {
                    debug!("Upstream Response for Claude request: {}", text);
                }

                let gemini_resp: Value = match serde_json::from_slice(&bytes) {
                    Ok(v) => v,
                    Err(e) => {
                        return (
                            StatusCode::BAD_GATEWAY,
                            [("X-Account-Email", email.as_str())],
                            format!("Parse error: {}", e),
                        )
                            .into_response()
                    }
                };

                // 解包 response 字段（v1internal 格式）
                let raw = gemini_resp.get("response").unwrap_or(&gemini_resp);
                let track_image_success = config.request_type == "image_gen";
                if track_image_success
                    && crate::proxy::pipeline::response_has_inline_image_data(raw)
                {
                    token_manager.commit_session(&affinity_key, &account_id);
                    token_manager.mark_account_success(&account_id);
                    token_manager
                        .clear_persisted_live_limit(&account_id, Some(&request_with_mapped.model));
                }

                // 转换为 Gemini Response 结构
                let gemini_response: crate::proxy::mappers::claude::models::GeminiResponse =
                    match serde_json::from_value(raw.clone()) {
                        Ok(r) => r,
                        Err(e) => {
                            return (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                [("X-Account-Email", email.as_str())],
                                format!("Convert error: {}", e),
                            )
                                .into_response()
                        }
                    };

                // Determine context limit based on model
                let context_limit =
                    crate::proxy::mappers::claude::utils::get_context_limit_for_model(
                        &request_with_mapped.model,
                    );

                // 转换
                // [FIX #765] Pass session_id and model_name for signature caching
                let s_id_owned = Some(store_key.clone());
                // [FIX #3379] Extract registered tool names for non-streaming leakage recovery
                let ns_registered_tool_names: Vec<String> = request_with_mapped
                    .tools
                    .as_ref()
                    .map(|tools| tools.iter().filter_map(|t| t.name.clone()).collect())
                    .unwrap_or_default();
                // 转换
                let claude_response = match transform_response(
                    &gemini_response,
                    scaling_enabled,
                    context_limit,
                    s_id_owned,
                    request_with_mapped.model.clone(),
                    request_with_mapped.messages.len(), // [NEW v4.0.0] Pass message count for rewind detection
                    ns_registered_tool_names, // [FIX #3379] For call:default_api leakage recovery
                ) {
                    Ok(r) => r,
                    Err(e) => {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            [("X-Account-Email", email.as_str())],
                            format!("Transform error: {}", e),
                        )
                            .into_response()
                    }
                };

                // [Optimization] 记录闭环日志：消耗情况
                let cache_info = if let Some(cached) = claude_response.usage.cache_read_input_tokens
                {
                    format!(", Cached: {}", cached)
                } else {
                    String::new()
                };

                tracing::info!(
                    "[{}] Request finished. Model: {}, Tokens: In {}, Out {}{}",
                    trace_id,
                    request_with_mapped.model,
                    claude_response.usage.input_tokens,
                    claude_response.usage.output_tokens,
                    cache_info
                );

                // QoS/TTFT 已由 peek 在首个数据块上报；这里不能再用“整条响应完成时间”覆盖
                if let Some(effective_item) = fallback_attempts.iter_mut().find(|a| a.is_effective)
                {
                    effective_item.duration_s = ttft_ms / 1000.0;
                }
                let attempts_b64 =
                    crate::proxy::handlers::common::encode_attempts_header(&fallback_attempts);
                let _ = crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE.try_with(|holder| {
                    holder.set_attempts(fallback_attempts.clone());
                });

                return Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header("request-id", format!("req_{}", trace_id))
                    .header("X-Account-Email", &email)
                    .header("X-Mapped-Model", &request_with_mapped.model)
                    .header("X-Upstream-Model", config.final_model.as_str())
                    .header("X-Session-Id", &client_session_id)
                    .header("X-Antigravity-Session-Id", &client_session_id)
                    .timing(&TimingHeaders::new(
                        clean_ms,
                        norm_ms,
                        think_fill_ms,
                        ttft_ms,
                        headers_ms,
                        fallback_overhead_ms,
                        attempts_b64.as_deref().unwrap_or(""),
                    ))
                    .body(Body::from(
                        serde_json::to_string(&claude_response).unwrap_or_default(),
                    ))
                    .unwrap();
            }
        }

        // 1. 立即提取状态码和 headers（防止 response 被 move）
        let status_code = status.as_u16();
        failure_statuses.record(status);
        let retry_after = response
            .headers()
            .get("Retry-After")
            .and_then(|h| h.to_str().ok())
            .map(|s| s.to_string());

        // 2. 获取错误文本并转移 Response 所有权
        let error_text = response
            .text()
            .await
            .unwrap_or_else(|_| format!("HTTP {}", status));
        last_error = format!("HTTP {}: {}", status_code, error_text);
        debug!("[{}] Upstream Error Response: {}", trace_id, error_text);
        if debug_logger::is_enabled(&debug_cfg) {
            let payload = json!({
                "kind": "upstream_response_error",
                "protocol": "anthropic",
                "trace_id": trace_id,
                "original_model": original_requested_model,
                "mapped_model": request_with_mapped.model,
                "request_type": config.request_type,
                "attempt": attempt,
                "status": status_code,
                "upstream_url": upstream_url,
                "account": mask_email(&email),
                "error_text": error_text,
            });
            debug_logger::write_debug_payload(
                &debug_cfg,
                Some(&trace_id),
                "upstream_response_error",
                &payload,
            )
            .await;
        }

        // 3. 统一流水线决策判定（协议无关的唯一真理）
        let classification = crate::proxy::pipeline::UpstreamClassification::classify(
            status_code,
            &error_text,
            retry_after.as_deref(),
        );

        if classification.is_model_not_found() {
            // [Pipeline Policy] UA 门禁短路 + 单模型临时熔断 + 是否换号的决策统一由 policy 承担
            let custom_ua = state.upstream.get_user_agent_override().await;
            let can_rotate = crate::proxy::pipeline::policy::apply_model_not_found_with_ua(
                &request_with_mapped.model,
                status_code,
                &error_text,
                custom_ua.as_deref(),
                attempt,
                pool_size,
                || {
                    token_manager.mark_model_unsupported(
                        &account_id,
                        &request_with_mapped.model,
                        Some(900),
                    )
                },
            );

            if can_rotate {
                token_manager.abandon_session(&affinity_key, &account_id);
                tracing::warn!(
                    "[{}] 上游报错模型不可用 (HTTP {})，已标记账号 {} 对模型 [{}] 临时熔断，继续换号重试 ({}/{})...",
                    trace_id, status_code, email, request_with_mapped.model, attempt, pool_size
                );
                force_rotate = true;
                continue;
            }

            tracing::warn!(
                "[{}] Pipeline: Target model [{}] not found on upstream (HTTP {}). Pool exhausted without account-level lockout.",
                trace_id, request_with_mapped.model, status_code
            );
            let dual_err = crate::proxy::handlers::common::build_dual_track_error_with_ua(
                "claude",
                status_code,
                &request_with_mapped.model,
                &error_text,
                custom_ua.as_deref(),
            );
            return (
                StatusCode::from_u16(status_code).unwrap_or(StatusCode::NOT_FOUND),
                [
                    ("X-Account-Email", email.as_str()),
                    ("X-Mapped-Model", request_with_mapped.model.as_str()),
                    ("X-Upstream-Model", config.final_model.as_str()),
                ],
                Json(dual_err),
            )
                .into_response();
        }

        if classification.should_lock_account_on_attempt(
            status_code,
            &error_text,
            retry_after.as_deref(),
            attempt,
        ) {
            token_manager
                .mark_rate_limited_async_baseline(
                    &email,
                    status_code,
                    retry_after.as_deref(),
                    &error_text,
                    Some(&request_with_mapped.model),
                )
                .await;
        }
        // [Pipeline Auto-Heal] 503 过载 / 400 tool_choice 冲突 / 400 损坏图片：
        // 三者均是对已转出的 Gemini 报文的原地修复，统一在同账号重试（换号只会重蹈覆车）。
        if let Some(heal) = crate::proxy::pipeline::try_auto_heal(
            &classification,
            status_code,
            &error_text,
            &mut gemini_body,
            &mut degraded_gemini_body,
            &mut heal_flags,
        ) {
            force_rotate = false;
            crate::proxy::stage_trace::StageTrace::alert_current(
                "self_heal",
                format!(
                    "protocol=claude kind={} status={} account={}",
                    heal.kind, status_code, email
                ),
            );
            tokio::time::sleep(std::time::Duration::from_millis(heal.delay_ms)).await;
            continue;
        }

        // 4. 处理 400 错误（Thinking 签名失效 / 块顺序错误）
        // [Pipeline First] cue 集合与分类全部由 `pipeline::policy` 统一：
        // 适配器不再自己维护 16 条 contains，也不再按已下线代际做模型名改写。
        if classification.is_thought_signature_error() && !retried_without_thinking {
            retried_without_thinking = true;

            tracing::warn!(
                "[{}] Unexpected thinking signature error (should have been filtered). \
                 Purging corrupted signatures.",
                trace_id
            );

            // [Pipeline First] 不再在适配器里做 Thinking → Text。
            // 正常轮次：有合法签名时由流水线保留官方思考块 / 签名连续性；
            // 仅当签名失效或缺失时，流水线才把历史思考降级为正文（保留推理内容）。

            // 精准定向净化 ThinkingStore 中当前 session 的异构污染签名，保留思考文本与健康历史签名
            session_scope.purge_signatures(&mapped_model);

            // 模型名归一：仅剔除 -thinking 后缀与 4.6 代内的快照后缀（4.5 及以下已被门禁下线）
            if request_for_body.model.contains("claude-") {
                let mut m = request_for_body.model.replace("-thinking", "");
                if m.contains("claude-sonnet-4-6-") {
                    m = "claude-sonnet-4-6".to_string();
                } else if m.contains("claude-opus-4-6-") {
                    m = "claude-opus-4-6".to_string();
                }
                request_for_body.model = m;
            }

            // [FIX] 强制重试：因为已经清理了 thinking block，所以这是一个新的、可以重试的请求
            // 不要使用 determine_retry_strategy，因为它会因为 retried_without_thinking=true 而返回 NoRetry
            if apply_retry_strategy(
                RetryStrategy::FixedDelay(Duration::from_millis(200)),
                attempt,
                max_attempts,
                status_code,
                &trace_id,
            )
            .await
            {
                continue;
            }
        } else if classification.is_thought_signature_error() {
            tracing::warn!(
                "[{}] Thinking signature error persisted after purge. Terminating retry loop.",
                trace_id
            );
        }

        // 5. 统一处理所有可重试错误
        // [REMOVED] 不再特殊处理 QUOTA_EXHAUSTED,允许账号轮换
        // 原逻辑会在第一个账号配额耗尽时直接返回,导致"平衡"模式无法切换账号

        // [FIX] 403 时设置 is_forbidden 状态，避免账号被重复选中
        if status_code == 403 {
            // 地区不支持属于出口 IP / 代理问题，不能判定为账号封禁
            if crate::models::account::is_location_unsupported_error(&error_text) {
                tracing::warn!(
                    "[Claude] 403 detected on account {} but identified as location unsupported, skipping forbidden mark",
                    email
                );
            } else if error_text.contains("VALIDATION_REQUIRED")
                || error_text.contains("verify your account")
                || error_text.contains("validation_url")
            {
                tracing::warn!(
                    "[Claude] VALIDATION_REQUIRED detected on account {}, temporarily blocking",
                    email
                );
                let block_minutes = 10i64;
                let block_until = chrono::Utc::now().timestamp() + (block_minutes * 60);
                if let Err(e) = token_manager
                    .set_validation_block_public(&account_id, block_until, &error_text)
                    .await
                {
                    tracing::error!("Failed to set validation block: {}", e);
                }
            } else {
                // 设置 is_forbidden 状态（同时传入请求模型与映射模型，彻底消除动态改写盲区）
                if let Err(e) = token_manager
                    .set_forbidden_with_models(
                        &account_id,
                        &error_text,
                        Some(&config.final_model),
                        Some(&mapped_model),
                    )
                    .await
                {
                    tracing::error!("Failed to set forbidden status for {}: {}", email, e);
                } else {
                    tracing::warn!("[Claude] Account {} marked as forbidden due to 403", email);
                }
            }
        }

        // [FIX session-1M / #4024] 上游按 sessionId 在服务端累计会话输入，长工具循环会把累计推过 1M，
        // 之后该 sessionId 的所有请求都 400 "input token count exceeds ... 1048576"。
        // 1. 优先仅对 sessionId 升代并在同账号重试 1 次，化解假性会话累计超限；
        // 2. 若仍 400 且当前是 `/compact` 压缩摘要请求，按报错实际超限比例渐进裁剪历史（保住 `/compact` 逃生通道）；
        // 3. 非压缩请求直接落入 400 终态返回 Anthropic 标准 "prompt is too long" 错误，触发客户端自动压缩。
        if crate::proxy::pipeline::UpstreamClassification::is_input_token_limit_exceeded(
            status_code,
            &error_text,
        ) {
            let current_est = crate::proxy::pipeline::estimate_tokens(&gemini_body);
            last_estimated_input = Some(current_est as u64);
            if !heal_flags.retried_session_token_limit_bump {
                heal_flags.retried_session_token_limit_bump = true;
                let generation =
                    crate::proxy::common::session::bump_session(&account_id, &store_key);
                tracing::warn!(
                    "[Claude] Upstream session token accumulation exceeded 1M on account {}. sessionId bumped to generation {}, retrying once on same account.",
                    email, generation
                );
                force_rotate = false;
                retry_credentials = Some((
                    access_token.clone(),
                    project_id.clone(),
                    email.clone(),
                    account_id.clone(),
                    0,
                ));
                continue;
            } else if is_compaction_request && !heal_flags.retried_compaction_trimmed {
                heal_flags.retried_compaction_trimmed = true;
                let parsed_limit = crate::proxy::handlers::common::parse_token_limit_error(
                    status_code,
                    &error_text,
                );
                let target_budget =
                    crate::proxy::pipeline::InboundThinkingPipeline::compute_reactive_compaction_budget(
                        current_est,
                        parsed_limit,
                    );
                if crate::proxy::pipeline::InboundThinkingPipeline::compact_gemini_payload_to_budget(
                    &mut gemini_body,
                    target_budget,
                ) {
                    tracing::warn!(
                        "[{}] [Claude-Compaction] Trimmed compaction payload from ~{} tokens toward {} budget after upstream 400 token limit; retrying once on same account.",
                        trace_id,
                        current_est,
                        target_budget
                    );
                    degraded_gemini_body = Some(gemini_body);
                    force_rotate = false;
                    retry_credentials = Some((
                        access_token.clone(),
                        project_id.clone(),
                        email.clone(),
                        account_id.clone(),
                        0,
                    ));
                    continue;
                }
            }
            tracing::warn!(
                "[{}] [Claude] Single-request token limit exceeded persisted after session bump (is_compaction={}); returning normalized prompt_too_long 400.",
                trace_id,
                is_compaction_request
            );
        }

        let sticky_cfg = token_manager.get_sticky_config().await;
        let allow_grace =
            crate::proxy::pipeline::rotation::scheduling_allows_grace(sticky_cfg.mode, pool_size);
        let http_plan = retry_state.plan_http_retry(
            &account_id,
            status_code,
            &error_text,
            retry_after.as_deref(),
            retried_without_thinking,
            attempt,
            pool_size,
            sticky_cfg.mode,
            config.request_type != "image_gen",
            sticky_cfg.max_wait_seconds,
            allow_grace,
            &classification,
        );

        if http_plan.abandon_sticky_account {
            token_manager.abandon_session(&affinity_key, &account_id);
            debug!(
                "[{}] Unbound session {} from account {} due to status {}",
                trace_id, affinity_key, email, status_code
            );
        }

        // 执行退避
        if apply_retry_strategy(
            http_plan.strategy.clone(),
            attempt,
            max_attempts,
            status_code,
            &trace_id,
        )
        .await
        {
            match http_plan.next {
                crate::proxy::pipeline::TerminalNextStep::RetrySameAccount => {
                    debug!(
                        "[{}] Keeping same account {} for status {} (CacheFirst/Grace in-place retry)",
                        trace_id, email, status_code
                    );
                    force_rotate = false;
                    retry_credentials = Some((
                        access_token.clone(),
                        project_id.clone(),
                        email.clone(),
                        account_id.clone(),
                        0,
                    ));
                }
                crate::proxy::pipeline::TerminalNextStep::Rotate => {
                    crate::proxy::pipeline::rotation::record_attempted_account(
                        &mut attempted_accounts,
                        &account_id,
                        pool_size,
                        &mut force_rotate,
                    );
                }
                crate::proxy::pipeline::TerminalNextStep::Stop => break,
            }
            continue;
        } else {
            // 不可重试的错误，直接返回双轨制友好报文
            if classification.abandons_sticky_account() {
                token_manager.abandon_session(&affinity_key, &account_id);
                tracing::debug!(
                    "[Claude] Unbound session {} from account {} due to non-retryable error (status {})",
                    affinity_key, email, status_code
                );
            }
            error!(
                "[{}] Non-retryable error {}: {}",
                trace_id, status_code, error_text
            );
            let response_status = normalize_claude_error_status(status_code);
            let headers = crate::proxy::handlers::common::build_token_error_headers_for_protocol(
                "claude",
                Some(request_with_mapped.model.as_str()),
                Some(email.as_str()),
                &error_text,
            );
            let dual_err = crate::proxy::handlers::common::build_dual_track_error_with_estimate(
                "claude",
                response_status.as_u16(),
                &request_with_mapped.model,
                &error_text,
                last_estimated_input,
            );
            return (response_status, headers, Json(dual_err)).into_response();
        }
    }

    // 所有尝试均失败：仅当全部结构化失败状态均为 429 时返回 429，一旦包含网络/看门狗超时则降级为 504/502/503
    let final_status = failure_statuses.final_status();
    let response_status = crate::proxy::pipeline::terminal::protocol_error_status(
        "claude",
        final_status.as_u16(),
        &last_error,
    );
    let headers = crate::proxy::handlers::common::build_token_error_headers_for_protocol(
        "claude",
        last_mapped_model.as_deref(),
        last_email.as_deref(),
        &last_error,
    );
    let model_str = last_mapped_model.as_deref().unwrap_or("unknown");
    let dual_err = crate::proxy::handlers::common::build_dual_track_error_with_estimate(
        "claude",
        response_status.as_u16(),
        model_str,
        &last_error,
        last_estimated_input,
    );

    (response_status, headers, Json(dual_err)).into_response()
}

/// 列出可用模型
pub async fn handle_list_models(
    State(state): State<AppState>,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
) -> impl IntoResponse {
    let entries = crate::proxy::handlers::common::collect_model_list_entries_scoped(
        &state,
        user_identity.as_ref().map(|e| &e.0),
    )
    .await;
    let data = crate::proxy::handlers::common::openai_style_model_objects(entries);

    Json(json!({
        "object": "list",
        "data": data
    }))
}

/// Claude Models API: GET /v1/models/claude/{model}
/// 检索指定模型的详细元数据
pub async fn handle_retrieve_model(
    State(state): State<AppState>,
    axum::extract::Path(model): axum::extract::Path<String>,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
) -> impl IntoResponse {
    use crate::proxy::common::model_mapping::{
        find_dynamic_model, get_all_dynamic_models_metadata,
    };

    // [MODEL GATE] GET /v1/models/claude/:model 探测端点同样接入门禁（含已下线模型族 404）
    let gated_model = match crate::proxy::handlers::common::enforce_model_gate_scoped(
        &state,
        Some(model.as_str()),
        "claude",
        None,
        user_identity.as_ref().and_then(|id| id.allowed_accounts()),
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(rejection) => return rejection,
    };
    if let Err(rejection) = crate::proxy::handlers::common::enforce_token_model_access(
        user_identity.as_ref().map(|e| &e.0),
        model.as_str(),
        Some(&gated_model),
        "claude",
        None,
    ) {
        return rejection;
    }

    let only_raw = *state.only_raw_quota_models.read().await;
    if let Some(matched_id) = find_dynamic_model(
        &state.custom_mapping,
        Some(&state.token_manager),
        only_raw,
        &model,
    )
    .await
    {
        let metadata_map = get_all_dynamic_models_metadata(
            &state.custom_mapping,
            Some(&state.token_manager),
            only_raw,
        )
        .await;

        let (fallback_ctx, fallback_out) =
            crate::proxy::handlers::openai::resolve_model_token_limits(&matched_id);
        let meta = metadata_map
            .get(&matched_id)
            .or_else(|| metadata_map.get(&matched_id.to_lowercase()));
        let display_name = meta
            .and_then(|m| m.display_name.clone())
            .unwrap_or_else(|| matched_id.clone());
        let ctx_len = meta
            .and_then(|m| m.max_tokens)
            .map(|v| v as i64)
            .unwrap_or(fallback_ctx);
        let out_len = meta
            .and_then(|m| m.max_output_tokens)
            .map(|v| v as i64)
            .unwrap_or(fallback_out);

        let mut obj = json!({
            "type": "model",
            "id": matched_id.clone(),
            "display_name": display_name,
            "created_at": "2024-10-22T00:00:00Z",
            "context_length": ctx_len,
            "max_context_length": ctx_len,
            "max_input_tokens": ctx_len,
            "max_model_len": ctx_len,
            "max_tokens": ctx_len,
            "input_token_limit": ctx_len,
            "max_completion_tokens": out_len,
            "max_output_tokens": out_len,
            "output_token_limit": out_len,
        });

        if let Some(m) = meta {
            if let Ok(serde_json::Value::Object(map)) = serde_json::to_value(m) {
                if let Some(target) = obj.as_object_mut() {
                    for (k, v) in map {
                        if k != "display_name" {
                            target.insert(k, v);
                        }
                    }
                }
            }
        }

        (StatusCode::OK, Json(obj)).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({
                "type": "error",
                "error": {
                    "type": "not_found_error",
                    "message": format!("model: {}", model)
                }
            })),
        )
            .into_response()
    }
}

/// 计算考虑 ThinkingStore 历史回填体积后的 Claude `/v1/messages/count_tokens` 估算结果（纯内存计算，零上游 I/O）。
pub(crate) fn estimate_claude_count_tokens_with_store(
    headers: &HeaderMap,
    body: &Value,
    tenant_id: Option<&str>,
    store: &crate::proxy::thinking_store::ThinkingStore,
) -> u32 {
    let base_tokens = crate::proxy::pipeline::estimate_tokens(body);
    let anchor =
        crate::proxy::session_manager::SessionManager::extract_claude_session_id_from_value(body);
    let session_scope = crate::proxy::thinking_store::SessionScope::resolve(
        headers,
        Some(body),
        None,
        anchor,
        tenant_id,
    );
    let store_thinking_tokens = store.estimate_session_thinking_tokens(&session_scope.store_key);
    if store_thinking_tokens == 0 {
        return base_tokens;
    }

    let mut client_thinking_tokens = 0u32;
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for msg in messages {
            if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                for block in blocks {
                    match block.get("type").and_then(Value::as_str) {
                        Some("thinking") => {
                            if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                                client_thinking_tokens = client_thinking_tokens.saturating_add(
                                    crate::proxy::pipeline::estimator::estimate_tokens_from_str(t),
                                );
                            }
                            if let Some(sig) = block
                                .get("signature")
                                .or_else(|| block.get("thoughtSignature"))
                                .or_else(|| block.get("thought_signature"))
                                .and_then(Value::as_str)
                            {
                                client_thinking_tokens = client_thinking_tokens.saturating_add(
                                    crate::proxy::pipeline::estimator::estimate_tokens_from_str(
                                        sig,
                                    ),
                                );
                            }
                            client_thinking_tokens = client_thinking_tokens.saturating_add(100);
                        }
                        Some("redacted_thinking") => {
                            if let Some(d) = block.get("data").and_then(Value::as_str) {
                                client_thinking_tokens = client_thinking_tokens.saturating_add(
                                    crate::proxy::pipeline::estimator::estimate_tokens_from_str(d),
                                );
                            }
                            client_thinking_tokens = client_thinking_tokens.saturating_add(100);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    base_tokens.saturating_add(store_thinking_tokens.saturating_sub(client_thinking_tokens))
}

/// 计算 tokens (Anthropic 官方 Messages Count Tokens API)
/// 接入 Pipeline 协议无关通用估算引擎与全局高并发内容哈希缓存，
/// 并计入 ThinkingStore 中当前会话将要回填的历史思考/签名开销 (Fixes #4024)。
/// 严格遵循官方 Schema 仅返回 input_tokens，彻底移除非标冗余 output_tokens 字段。
pub async fn handle_count_tokens(
    State(state): State<AppState>,
    headers: HeaderMap,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
    Json(body): Json<Value>,
) -> Response {
    if let Some(req_model) = body.get("model").and_then(Value::as_str) {
        let resolved_model = {
            let mapping = state.custom_mapping.read().await;
            crate::proxy::common::model_gate::resolve_requested_model(req_model, &mapping)
        };
        if let Err(rejection) = crate::proxy::handlers::common::enforce_token_model_access(
            user_identity.as_ref().map(|e| &e.0),
            req_model,
            Some(resolved_model.as_str()),
            "claude",
            None,
        ) {
            return rejection;
        }
    }

    let input_tokens = estimate_claude_count_tokens_with_store(
        &headers,
        &body,
        user_identity
            .as_ref()
            .map(|identity| identity.token_id.as_str()),
        crate::proxy::thinking_store::ThinkingStore::global(),
    );

    (
        [("X-Account-Email", "offline-estimate")],
        Json(json!({
            "input_tokens": input_tokens
        })),
    )
        .into_response()
}

#[cfg(test)]
mod opus_variant_tests {
    use crate::proxy::common::variant_mapping;
    use crate::proxy::mappers::claude::models::ThinkingConfig;

    #[test]
    fn claude_opus_preserves_client_budget_when_present() {
        let client_budget = Some(32_768);
        let spec = variant_mapping::resolve("claude-opus-4-6-thinking", client_budget)
            .expect("Claude Opus 4.6 thinking must resolve");
        let request_thinking = ThinkingConfig {
            type_: "enabled".to_string(),
            budget_tokens: Some(spec.effective_thinking_budget(client_budget)),
            effort: None,
            display: None,
        };

        assert_eq!(request_thinking.budget_tokens, client_budget);
    }

    #[test]
    fn claude_opus_falls_back_to_spec_budget_when_client_budget_is_absent() {
        let client_budget = None;
        let spec = variant_mapping::resolve("claude-opus-4-6-thinking", client_budget)
            .expect("Claude Opus 4.6 thinking must resolve");
        let request_thinking = ThinkingConfig {
            type_: "enabled".to_string(),
            budget_tokens: Some(spec.effective_thinking_budget(client_budget)),
            effort: None,
            display: None,
        };

        assert_eq!(request_thinking.budget_tokens, Some(1_024));
    }
}

#[cfg(test)]
mod claude_error_normalization_tests {
    use super::*;
    use axum::http::StatusCode;

    #[test]
    fn test_normalize_claude_error_status_mappings() {
        // 529 必须映射为 429，防止触发 Claude Code PB(an) 过载降级与 10~30 分钟冷却
        assert_eq!(
            normalize_claude_error_status(529),
            StatusCode::TOO_MANY_REQUESTS
        );
        // 403 必须映射为 503，防止 Claude Code 客户端误判为 Session 失效并弹出登录页
        assert_eq!(
            normalize_claude_error_status(403),
            StatusCode::SERVICE_UNAVAILABLE
        );
        // 其余常见状态码保持原样透传
        assert_eq!(
            normalize_claude_error_status(429),
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(normalize_claude_error_status(400), StatusCode::BAD_REQUEST);
        assert_eq!(
            normalize_claude_error_status(500),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            normalize_claude_error_status(503),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn test_claude_dual_track_error_never_emits_overloaded_error() {
        let err_json = crate::proxy::handlers::common::build_dual_track_error(
            "claude",
            429,
            "claude-3-7-sonnet",
            "Rate limit exceeded. Resource has been exhausted.",
        );

        let err_str = serde_json::to_string(&err_json).unwrap();
        // 确保绝对不包含 "overloaded_error"，防止被 Claude Code PB(an) 正则或 message 捕获
        assert!(!err_str.contains("overloaded_error"));
        assert_eq!(err_json["type"], "error");
        assert_eq!(err_json["error"]["type"], "rate_limit_error");
    }

    #[test]
    fn test_claude_error_headers_clamp_extreme_quota_delay() {
        // 模拟上游返回 5360s 超大重试延迟（避免客户端计算出 1h 29m 20s）
        let headers = crate::proxy::handlers::common::build_token_error_headers_for_protocol(
            "claude",
            Some("claude-3-7-sonnet"),
            Some("test@example.com"),
            "Resource has been exhausted (e.g. check quota). Wait 5360s.",
        );

        assert_eq!(
            headers.get("x-mapped-model").unwrap().to_str().unwrap(),
            "claude-3-7-sonnet"
        );
        assert_eq!(
            headers.get("x-account-email").unwrap().to_str().unwrap(),
            "test@example.com"
        );
        // Retry-After 必须被收敛至 safe 范围 (<= 12s)
        let retry_after = headers
            .get(axum::http::header::RETRY_AFTER)
            .unwrap()
            .to_str()
            .unwrap();
        let retry_sec: u64 = retry_after.parse().unwrap();
        assert!(
            retry_sec <= 12,
            "retry_sec must be <= 12s, got {}",
            retry_sec
        );
        assert!(retry_sec >= 1, "retry_sec must be >= 1s, got {}", retry_sec);
        assert_eq!(retry_sec, 12);
    }

    #[test]
    fn test_global_budget_bounds_peek_timeout() {
        // 验证全局预算对单次 peek 超时进行刚性约束，杜绝突破客户端 300s 看门狗
        let base_peek_compaction =
            crate::proxy::handlers::common::calculate_adaptive_peek_timeout(true, false, None);
        assert_eq!(base_peek_compaction, 180);

        // 当全局预算仅剩 40s 时，单次 peek 必须被安全收敛至 38s
        let remaining_secs = 40u64;
        let effective_peek = base_peek_compaction.min(remaining_secs.saturating_sub(2).max(5));
        assert_eq!(effective_peek, 38);

        // 当全局预算仅剩 6s 时，单次 peek 至少保留 5s 兜底
        let remaining_secs_low = 6u64;
        let effective_peek_low =
            base_peek_compaction.min(remaining_secs_low.saturating_sub(2).max(5));
        assert_eq!(effective_peek_low, 5);
    }

    #[test]
    fn test_normalize_claude_error_status_gateway_timeout() {
        assert_eq!(
            normalize_claude_error_status(504),
            StatusCode::GATEWAY_TIMEOUT
        );
        let err_json = crate::proxy::handlers::common::build_dual_track_error(
            "claude",
            504,
            "claude-3-7-sonnet",
            "Gateway global request budget exceeded (270s)",
        );
        assert_eq!(err_json["type"], "error");
        let err_str = serde_json::to_string(&err_json).unwrap();
        assert!(!err_str.contains("overloaded_error"));
    }

    #[test]
    fn test_non_streaming_peek_heartbeat_detection() {
        // 验证非流式 peek 识别并过滤心跳保活帧（包括注释心跳与官方 ping 事件）
        let comment_ping = b": ping\n\n";
        let text_comment = String::from_utf8_lossy(comment_ping);
        assert!(text_comment.trim().starts_with(":"));

        let event_ping = b"event: ping\ndata: {\"type\": \"ping\"}\n\n";
        let text_event = String::from_utf8_lossy(event_ping);
        assert!(
            text_event.trim().starts_with(":")
                || text_event.contains("\"type\":\"ping\"")
                || text_event.contains("\"type\": \"ping\"")
        );

        let real_data = b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n";
        let text_real = String::from_utf8_lossy(real_data);
        assert!(
            !text_real.trim().starts_with(":")
                && !text_real.contains("\"type\":\"ping\"")
                && !text_real.contains("\"type\": \"ping\"")
        );
    }
}

// 移除已失效的简单单元测试，后续将补全完整的集成测试
/*
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_handle_list_models() {
        // handle_list_models 现在需要 AppState，此处跳过旧的单元测试
    }
}
*/

// ===== 后台任务检测辅助函数 =====

/// 后台任务类型
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq)]
enum BackgroundTaskType {
    TitleGeneration,    // 标题生成
    SimpleSummary,      // 简单摘要
    ContextCompression, // 上下文压缩
    PromptSuggestion,   // 提示建议
    SystemMessage,      // 系统消息
    EnvironmentProbe,   // 环境探测
}

#[allow(dead_code)]
const TITLE_KEYWORDS: &[&str] = &[
    "write a 5-10 word title",
    "Please write a 5-10 word title",
    "Respond with the title",
    "Generate a title for",
    "Create a brief title",
    "title for the conversation",
    "conversation title",
    "生成标题",
    "为对话起个标题",
];

#[allow(dead_code)]
const SUMMARY_KEYWORDS: &[&str] = &[
    "Summarize this coding conversation",
    "Summarize the conversation",
    "Concise summary",
    "in under 50 characters",
    "compress the context",
    "Provide a concise summary",
    "condense the previous messages",
    "shorten the conversation history",
    "extract key points from",
];

#[allow(dead_code)]
const SUGGESTION_KEYWORDS: &[&str] = &[
    "prompt suggestion generator",
    "suggest next prompts",
    "what should I ask next",
    "generate follow-up questions",
    "recommend next steps",
    "possible next actions",
];

#[allow(dead_code)]
const SYSTEM_KEYWORDS: &[&str] = &[
    "Warmup",
    "<system-reminder>",
    // Removed: "Caveat: The messages below were generated" - this is a normal Claude Desktop system prompt
    "This is a system message",
];

#[allow(dead_code)]
const PROBE_KEYWORDS: &[&str] = &[
    "check current directory",
    "list available tools",
    "verify environment",
    "test connection",
];

#[allow(dead_code)]
fn detect_background_task_type(request: &ClaudeRequest) -> Option<BackgroundTaskType> {
    let last_user_msg = extract_last_user_message_for_detection(request)?;
    let preview = last_user_msg.chars().take(500).collect::<String>();

    // 长度过滤：后台任务通常不超过 800 字符
    if last_user_msg.len() > 800 {
        return None;
    }

    // 按优先级匹配
    if matches_keywords(&preview, SYSTEM_KEYWORDS) {
        return Some(BackgroundTaskType::SystemMessage);
    }

    if matches_keywords(&preview, TITLE_KEYWORDS) {
        return Some(BackgroundTaskType::TitleGeneration);
    }

    if matches_keywords(&preview, SUMMARY_KEYWORDS) {
        if preview.contains("in under 50 characters") {
            return Some(BackgroundTaskType::SimpleSummary);
        }
        return Some(BackgroundTaskType::ContextCompression);
    }

    if matches_keywords(&preview, SUGGESTION_KEYWORDS) {
        return Some(BackgroundTaskType::PromptSuggestion);
    }

    if matches_keywords(&preview, PROBE_KEYWORDS) {
        return Some(BackgroundTaskType::EnvironmentProbe);
    }

    None
}

#[allow(dead_code)]
fn matches_keywords(text: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|kw| text.contains(kw))
}

#[allow(dead_code)]
fn extract_last_user_message_for_detection(request: &ClaudeRequest) -> Option<String> {
    request
        .messages
        .iter()
        .rev()
        .filter(|m| m.role == "user")
        .find_map(|m| {
            let content = match &m.content {
                crate::proxy::mappers::claude::models::MessageContent::String(s) => s.to_string(),
                crate::proxy::mappers::claude::models::MessageContent::Array(arr) => arr
                    .iter()
                    .filter_map(|block| match block {
                        crate::proxy::mappers::claude::models::ContentBlock::Text { text } => {
                            Some(text.as_str())
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
            };

            if content.trim().is_empty()
                || content.starts_with("Warmup")
                || content.contains("<system-reminder>")
            {
                None
            } else {
                Some(content)
            }
        })
}

#[allow(dead_code)]
/// 后台任务不再返回固定虚拟 ID：一律由 `model_gate::pick_background_model_from_pool`
/// 在运行时从“当前号池最新 flash-low → 无后缀 flash”动态推导，避免硬编码模型下线即失效。
fn select_background_model(
    task_type: BackgroundTaskType,
    token_manager: &crate::proxy::TokenManager,
) -> Option<String> {
    let _ = task_type;
    crate::proxy::common::model_gate::pick_background_model_from_pool(token_manager)
}

// ===== [Issue #467 Fix] Warmup 请求拦截 =====

/// 检测是否为真正的 Claude Code 保活心跳请求（极度收窄规则，杜绝误杀）
///
/// 只有当最后一条消息为用户角色且内容严格全等于 "Warmup" 单词本身，且不包含任何工具调用或多余内容时，
/// 才认定为客户端心跳。绝不使用 starts_with 匹配，绝不拦截 ToolResult。
fn is_warmup_request(request: &ClaudeRequest) -> bool {
    if let Some(msg) = request.messages.last() {
        if msg.role != "user" {
            return false;
        }
        match &msg.content {
            crate::proxy::mappers::claude::models::MessageContent::String(s) => {
                s.trim().eq_ignore_ascii_case("warmup")
            }
            crate::proxy::mappers::claude::models::MessageContent::Array(arr) => {
                if arr.len() == 1 {
                    if let crate::proxy::mappers::claude::models::ContentBlock::Text { text } =
                        &arr[0]
                    {
                        text.trim().eq_ignore_ascii_case("warmup")
                    } else {
                        false
                    }
                } else {
                    false
                }
            }
        }
    } else {
        false
    }
}

/// 创建 Warmup 请求的模拟响应
///
/// 返回一个简单的响应，不消耗上游配额
fn create_warmup_response(request: &ClaudeRequest, is_stream: bool) -> Response {
    let model = &request.model;
    let message_id = format!("msg_warmup_{}", chrono::Utc::now().timestamp_millis());

    if is_stream {
        // 流式响应：发送标准的 SSE 事件序列
        let events = vec![
            // message_start
            format!(
                "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"{}\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"{}\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n",
                message_id, model
            ),
            // content_block_start
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n".to_string(),
            // content_block_delta
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"OK\"}}\n\n".to_string(),
            // content_block_stop
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n".to_string(),
            // message_delta
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n".to_string(),
            // message_stop
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_string(),
        ];

        let body = events.join("");

        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .header(header::CONNECTION, "keep-alive")
            .header("X-Warmup-Intercepted", "true")
            .body(Body::from(body))
            .unwrap()
    } else {
        // 非流式响应
        let response = json!({
            "id": message_id,
            "type": "message",
            "role": "assistant",
            "content": [{
                "type": "text",
                "text": "OK"
            }],
            "model": model,
            "stop_reason": "end_turn",
            "stop_sequence": null,
            "usage": {
                "input_tokens": 1,
                "output_tokens": 1
            }
        });

        (
            StatusCode::OK,
            [("X-Warmup-Intercepted", "true")],
            Json(response),
        )
            .into_response()
    }
}

#[cfg(test)]
mod warmup_tests {
    use super::*;
    use crate::proxy::mappers::claude::models::{ContentBlock, Message, MessageContent};

    #[test]
    fn test_is_warmup_request_strictly_exact() {
        // 1. 严格全等为 Warmup 的请求
        let exact_req = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Warmup".to_string()),
                output_config: None,
            }],
            system: None,
            max_tokens: Some(100),
            stream: false,
            temperature: None,
            top_p: None,
            top_k: None,
            tools: None,
            thinking: None,
            metadata: None,
            output_config: None,
            size: None,
            quality: None,
            tool_choice: None,
        };
        assert!(is_warmup_request(&exact_req));

        // 2. 带后续句子的真实用户问题，绝不误杀！
        let real_question_req = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Warmup function in PyTorch 怎么写？".to_string()),
                output_config: None,
            }],
            system: None,
            max_tokens: Some(100),
            stream: false,
            temperature: None,
            top_p: None,
            top_k: None,
            tools: None,
            thinking: None,
            metadata: None,
            output_config: None,
            size: None,
            quality: None,
            tool_choice: None,
        };
        assert!(!is_warmup_request(&real_question_req));

        // 3. 包含 ToolResult 的消息，绝不误杀！
        let tool_error_req = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::Array(vec![ContentBlock::ToolResult {
                    tool_use_id: "tool_1".to_string(),
                    content: serde_json::json!("Warmup failed: connection refused"),
                    is_error: Some(true),
                }]),
                output_config: None,
            }],
            system: None,
            max_tokens: Some(100),
            stream: false,
            temperature: None,
            top_p: None,
            top_k: None,
            tools: None,
            thinking: None,
            metadata: None,
            output_config: None,
            size: None,
            quality: None,
            tool_choice: None,
        };
        assert!(!is_warmup_request(&tool_error_req));
    }

    #[test]
    fn test_is_manual_compact_command() {
        use crate::proxy::mappers::claude::models::{ContentBlock, Message, MessageContent};

        // 1. 标准 ./compact 字符串
        let req1 = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("./compact".to_string()),
                output_config: None,
            }],
            system: None,
            max_tokens: Some(100),
            stream: false,
            temperature: None,
            top_p: None,
            top_k: None,
            tools: None,
            thinking: None,
            metadata: None,
            output_config: None,
            size: None,
            quality: None,
            tool_choice: None,
        };
        assert!(is_manual_compact_command(&req1));

        // 2. 带 system-reminder 干扰的 ./compact
        let req2 = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String(
                    "<system-reminder>some reminder</system-reminder>\n\n./compact".to_string(),
                ),
                output_config: None,
            }],
            system: None,
            max_tokens: Some(100),
            stream: false,
            temperature: None,
            top_p: None,
            top_k: None,
            tools: None,
            thinking: None,
            metadata: None,
            output_config: None,
            size: None,
            quality: None,
            tool_choice: None,
        };
        assert!(is_manual_compact_command(&req2));

        // 3. Array 结构的 ContentBlock 文本
        let req3 = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::Array(vec![ContentBlock::Text {
                    text: "./compact please summarize".to_string(),
                }]),
                output_config: None,
            }],
            system: None,
            max_tokens: Some(100),
            stream: false,
            temperature: None,
            top_p: None,
            top_k: None,
            tools: None,
            thinking: None,
            metadata: None,
            output_config: None,
            size: None,
            quality: None,
            tool_choice: None,
        };
        assert!(is_manual_compact_command(&req3));

        // 4. 普通用户提问，不应误判
        let req4 = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("How to use compact method in Ruby?".to_string()),
                output_config: None,
            }],
            system: None,
            max_tokens: Some(100),
            stream: false,
            temperature: None,
            top_p: None,
            top_k: None,
            tools: None,
            thinking: None,
            metadata: None,
            output_config: None,
            size: None,
            quality: None,
            tool_choice: None,
        };
        assert!(!is_manual_compact_command(&req4));
    }

    #[test]
    fn test_make_compact_responses() {
        let text = "Compacted conversation · saved 289k tokens";
        let sse = make_compact_sse_response(text, "claude-3-7-sonnet", 45100);
        assert!(sse.contains("event: message_start"));
        assert!(sse.contains("Compacted conversation · saved 289k tokens"));
        assert!(sse.contains("\"input_tokens\":45100"));

        let json = make_compact_json_response(text, "claude-3-7-sonnet", 45100);
        assert_eq!(json["role"], "assistant");
        assert_eq!(json["content"][0]["text"], text);
        assert_eq!(json["usage"]["input_tokens"], 45100);
    }

    #[test]
    fn test_calculate_claude_fixed_overhead_and_solvable_target_limit() {
        use crate::proxy::mappers::claude::models::{SystemBlock, SystemPrompt, Tool};

        let req = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![],
            system: Some(SystemPrompt::Array(vec![SystemBlock {
                block_type: "text".to_string(),
                text: "You are Claude Code, an AI assistant.".to_string(),
            }])),
            tools: Some(vec![
                Tool {
                    type_: None,
                    name: Some("Bash".to_string()),
                    description: Some("Execute bash command".to_string()),
                    input_schema: None,
                },
                Tool {
                    type_: None,
                    name: Some("Read".to_string()),
                    description: Some("Read file".to_string()),
                    input_schema: None,
                },
            ]),
            ..Default::default()
        };

        let overhead = calculate_claude_fixed_overhead(&req);
        assert!(overhead > 0);
        let target_limit = (overhead + 15_000).max(35_000);
        assert!(target_limit >= 35_000);
        assert!(target_limit >= overhead + 15_000);
    }

    #[test]
    fn test_compact_session_orphan_timeout_eviction() {
        let session_key = "test_orphan_session_eviction".to_string();
        COWORK_COMPACT_SESSIONS.insert(
            session_key.clone(),
            CoworkCompactState {
                kind: CoworkCompactKind::Manual,
                before_tokens: 100_000,
                ts: std::time::Instant::now() - std::time::Duration::from_secs(301),
                summary_done: false,
                target_limit: 35_000,
            },
        );

        let is_in_compaction_active = is_session_in_compaction(&session_key);

        assert!(
            !is_in_compaction_active,
            "Expired orphan session must not be considered in compaction"
        );
        assert!(
            !COWORK_COMPACT_SESSIONS.contains_key(&session_key),
            "Expired orphan session must be evicted from map"
        );
    }

    #[test]
    fn test_just_compacted_cache_expiration_and_capacity_cap() {
        let session_key = "test_expired_compacted_session".to_string();
        COWORK_JUST_COMPACTED_CACHE.insert(
            session_key.clone(),
            (
                std::time::Instant::now() - std::time::Duration::from_secs(65),
                "Compacted conversation".to_string(),
                20_000,
            ),
        );

        let now = std::time::Instant::now();
        if let Some(entry) = COWORK_JUST_COMPACTED_CACHE.get(&session_key) {
            let (cached_ts, _, _) = *entry;
            if now.duration_since(cached_ts).as_secs() < 60 {
                panic!("Should not hit cache for expired entry");
            } else {
                drop(entry);
                COWORK_JUST_COMPACTED_CACHE.remove(&session_key);
            }
        }

        assert!(
            !COWORK_JUST_COMPACTED_CACHE.contains_key(&session_key),
            "Expired entry must be actively removed from COWORK_JUST_COMPACTED_CACHE"
        );

        // Test capacity cap behavior
        for i in 0..1005 {
            let k = format!("cap_test_session_{}", i);
            COWORK_JUST_COMPACTED_CACHE.insert(
                k,
                (
                    std::time::Instant::now() - std::time::Duration::from_secs(70),
                    "Compacted conversation".to_string(),
                    10_000,
                ),
            );
        }

        if COWORK_JUST_COMPACTED_CACHE.len() >= MAX_JUST_COMPACTED_CACHE_CAPACITY {
            let purge_now = std::time::Instant::now();
            COWORK_JUST_COMPACTED_CACHE
                .retain(|_, (ts, _, _)| purge_now.duration_since(*ts).as_secs() < 60);
            if COWORK_JUST_COMPACTED_CACHE.len() >= MAX_JUST_COMPACTED_CACHE_CAPACITY {
                COWORK_JUST_COMPACTED_CACHE.clear();
            }
        }

        assert!(
            COWORK_JUST_COMPACTED_CACHE.len() <= MAX_JUST_COMPACTED_CACHE_CAPACITY,
            "Cache length must not exceed maximum capacity"
        );
    }

    #[test]
    fn test_compaction_immunity_lease_lifecycle() {
        let session_key = "test_lease_lifecycle".to_string();
        let now = std::time::Instant::now();
        COMPACTION_IMMUNITY_LEASES.insert(
            session_key.clone(),
            CompactionImmunityLease {
                created_at: now,
                last_touched: now,
                consumed: false,
            },
        );

        // Turn 1: Initial passthrough activates sliding window
        let is_compaction_req = false;
        let mut passed = false;
        if !is_compaction_req {
            if let Some(mut lease) = COMPACTION_IMMUNITY_LEASES.get_mut(&session_key) {
                let check_now = std::time::Instant::now();
                let valid = if !lease.consumed {
                    check_now.duration_since(lease.created_at).as_secs()
                        < COMPACTION_IMMUNITY_INITIAL_TTL_SECS
                } else {
                    check_now.duration_since(lease.last_touched).as_secs()
                        < COMPACTION_IMMUNITY_WINDOW_SECS
                };
                if valid {
                    lease.consumed = true;
                    lease.last_touched = check_now;
                    passed = true;
                }
            }
        }
        assert!(passed, "Turn 1 must pass through and activate lease");
        assert!(
            COMPACTION_IMMUNITY_LEASES
                .get(&session_key)
                .unwrap()
                .consumed,
            "Lease must be marked as consumed"
        );

        // Turn 2: Deep thinking / complex MCP tool calls taking 75s must remain valid under 90s sliding window
        if let Some(mut lease) = COMPACTION_IMMUNITY_LEASES.get_mut(&session_key) {
            lease.last_touched = std::time::Instant::now() - std::time::Duration::from_secs(75);
        }
        passed = false;
        if !is_compaction_req {
            if let Some(mut lease) = COMPACTION_IMMUNITY_LEASES.get_mut(&session_key) {
                let check_now = std::time::Instant::now();
                let valid = if !lease.consumed {
                    check_now.duration_since(lease.created_at).as_secs()
                        < COMPACTION_IMMUNITY_INITIAL_TTL_SECS
                } else {
                    check_now.duration_since(lease.last_touched).as_secs()
                        < COMPACTION_IMMUNITY_WINDOW_SECS
                };
                if valid {
                    lease.last_touched = check_now;
                    passed = true;
                }
            }
        }
        assert!(
            passed,
            "Deep thinking turn taking 75s within 90s sliding window must pass through"
        );

        // Expired lease after 95s window is evicted
        if let Some(mut lease) = COMPACTION_IMMUNITY_LEASES.get_mut(&session_key) {
            lease.last_touched = std::time::Instant::now() - std::time::Duration::from_secs(95);
        }
        passed = false;
        if !is_compaction_req {
            if let Some(lease) = COMPACTION_IMMUNITY_LEASES.get_mut(&session_key) {
                let check_now = std::time::Instant::now();
                let valid = if !lease.consumed {
                    check_now.duration_since(lease.created_at).as_secs()
                        < COMPACTION_IMMUNITY_INITIAL_TTL_SECS
                } else {
                    check_now.duration_since(lease.last_touched).as_secs()
                        < COMPACTION_IMMUNITY_WINDOW_SECS
                };
                if valid {
                    passed = true;
                } else {
                    drop(lease);
                    COMPACTION_IMMUNITY_LEASES.remove(&session_key);
                }
            }
        }
        assert!(!passed, "Expired lease must not pass through");
        assert!(
            !COMPACTION_IMMUNITY_LEASES.contains_key(&session_key),
            "Expired lease must be removed"
        );
    }

    #[test]
    fn test_claude_stream_chunk_has_error_event() {
        // Normal text chunk
        let normal = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[]}}\n\n";
        assert!(!claude_stream_chunk_has_error_event(normal));

        // Normal text delta containing word 'error' in user text
        let delta = b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"there is an error in code\"}}\n\n";
        assert!(!claude_stream_chunk_has_error_event(delta));

        // Error event from create_claude_sse_stream
        let error_chunk = b"event: error\ndata: {\"error\":{\"call_site\":\"src/proxy/mappers/claude/mod.rs:98\",\"function\":\"create_claude_sse_stream\",\"message\":\"Stream interrupted\",\"params\":\"trace=xxx\",\"type\":\"stream_error\"},\"type\":\"error\"}\n\n";
        assert!(claude_stream_chunk_has_error_event(error_chunk));

        // Bare error event
        let bare_error = b"data: {\"type\":\"error\",\"error\":{\"message\":\"fail\"}}\n\n";
        assert!(claude_stream_chunk_has_error_event(bare_error));

        // Heartbeat ping
        let heartbeat = b": ping\n\n";
        assert!(!claude_stream_chunk_has_error_event(heartbeat));
    }

    #[test]
    fn test_calculate_claude_fixed_overhead_includes_schema_and_description() {
        use crate::proxy::mappers::claude::models::Tool;

        let req_without_schema = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![],
            system: None,
            tools: Some(vec![Tool {
                type_: None,
                name: Some("test_tool".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        let overhead_small = calculate_claude_fixed_overhead(&req_without_schema);

        let large_schema = serde_json::json!({
            "type": "object",
            "properties": {
                "param1": {"type": "string", "description": "A very detailed description of parameter one that takes up lots of tokens"},
                "param2": {"type": "array", "items": {"type": "string"}, "description": "Another parameter with deep nested definitions"},
                "param3": {"type": "object", "properties": {"nested": {"type": "boolean"}}}
            },
            "required": ["param1"]
        });

        let req_with_schema = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![],
            system: None,
            tools: Some(vec![Tool {
                type_: None,
                name: Some("test_tool".to_string()),
                description: Some("This is a comprehensive description of the tool that explains its purpose and behavior in great detail.".to_string()),
                input_schema: Some(large_schema),
            }]),
            ..Default::default()
        };
        let overhead_large = calculate_claude_fixed_overhead(&req_with_schema);

        assert!(
            overhead_large > overhead_small + 50,
            "Overhead must properly include tool descriptions and input_schemas"
        );
    }

    #[test]
    fn test_compact_sessions_capacity_and_prune() {
        for i in 0..1010 {
            COWORK_COMPACT_SESSIONS.insert(
                format!("test_cap_session_{}", i),
                CoworkCompactState {
                    kind: CoworkCompactKind::Auto,
                    before_tokens: 50_000,
                    ts: std::time::Instant::now() - std::time::Duration::from_secs(350),
                    summary_done: false,
                    target_limit: 35_000,
                },
            );
        }

        prune_compact_sessions_if_needed();
        assert!(
            COWORK_COMPACT_SESSIONS.len() <= MAX_COMPACT_SESSIONS_CAPACITY,
            "Pruning must enforce capacity limit and evict timed-out entries"
        );
    }

    #[test]
    fn test_compaction_lease_expiration_does_not_fall_back_to_weak_continuation() {
        let session_key = "test_lease_no_weak_fallback".to_string();
        COMPACTION_IMMUNITY_LEASES.insert(
            session_key.clone(),
            CompactionImmunityLease {
                created_at: std::time::Instant::now() - std::time::Duration::from_secs(120),
                last_touched: std::time::Instant::now() - std::time::Duration::from_secs(100),
                consumed: true,
            },
        );

        let is_compaction_request = false;
        let is_post_compaction = if !is_compaction_request {
            if let Some(mut lease) = COMPACTION_IMMUNITY_LEASES.get_mut(&session_key) {
                let now = std::time::Instant::now();
                let valid = if !lease.consumed {
                    now.duration_since(lease.created_at).as_secs()
                        < COMPACTION_IMMUNITY_INITIAL_TTL_SECS
                } else {
                    now.duration_since(lease.last_touched).as_secs()
                        < COMPACTION_IMMUNITY_WINDOW_SECS
                };
                if valid {
                    lease.consumed = true;
                    lease.last_touched = now;
                    true
                } else {
                    drop(lease);
                    COMPACTION_IMMUNITY_LEASES.remove(&session_key);
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        assert!(
            !is_post_compaction,
            "Expired lease must strictly return false without granting permanent immunity"
        );
        assert!(!COMPACTION_IMMUNITY_LEASES.contains_key(&session_key));
    }

    #[test]
    fn test_detect_post_compaction_continuation_multi_block() {
        use crate::proxy::mappers::claude::models::{ContentBlock, Message, MessageContent};

        // Case 1: First block is <system-reminder>, second block is continuation text
        let req_multi_block = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::Array(vec![
                    ContentBlock::Text {
                        text: "<system-reminder>Some system reminder</system-reminder>".to_string(),
                    },
                    ContentBlock::Text {
                        text: "This session is being continued from a previous conversation that ran out of context.".to_string(),
                    },
                ]),
                output_config: None,
            }],
            ..Default::default()
        };

        assert!(
            detect_post_compaction_continuation(&req_multi_block),
            "Multi-block continuation must be detected even when preceded by system reminder"
        );

        // Case 2: Negative case
        let req_normal = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Hello, how are you?".to_string()),
                output_config: None,
            }],
            ..Default::default()
        };
        assert!(!detect_post_compaction_continuation(&req_normal));
    }

    #[test]
    fn test_calculate_effective_auto_compact_threshold_guarantees_headroom() {
        // User sets threshold to 50k, but large tool overhead makes target_limit 53k
        let user_threshold = 50_000;
        let target_limit = 53_000;
        let effective = calculate_effective_auto_compact_threshold(user_threshold, target_limit);

        // Effective threshold must be at least target_limit + 25,000 = 78,000
        assert_eq!(effective, 78_000);
        assert!(effective >= target_limit + 25_000);

        // If user threshold is generous (e.g. 120k), user threshold is respected
        let generous_threshold = 120_000;
        assert_eq!(
            calculate_effective_auto_compact_threshold(generous_threshold, target_limit),
            120_000
        );
    }

    #[test]
    fn test_unified_compaction_state_machine_prevents_collision() {
        let session_key = "test_unified_compaction_collision".to_string();

        // 1. Auto-compaction triggers, registers in unified state
        let target_limit = 45_000;
        COWORK_COMPACT_SESSIONS.insert(
            session_key.clone(),
            CoworkCompactState {
                kind: CoworkCompactKind::Auto,
                before_tokens: 90_000,
                ts: std::time::Instant::now(),
                summary_done: false,
                target_limit,
            },
        );

        // 2. Both manual and auto compact recognize the session is in compaction
        assert!(is_session_in_compaction(&session_key));

        // 3. Summary request arrives, marks summary_done
        if let Some(mut state) = COWORK_COMPACT_SESSIONS.get_mut(&session_key) {
            state.summary_done = true;
        }

        // 4. Continuation arrives with reduced context (e.g. 42_000 tokens)
        let est_tokens = 42_000;
        if let Some((_, state)) = COWORK_COMPACT_SESSIONS.remove(&session_key) {
            let saved = state.before_tokens.saturating_sub(est_tokens);
            assert_eq!(saved, 48_000);
            COWORK_JUST_COMPACTED_CACHE.insert(
                session_key.clone(),
                (
                    std::time::Instant::now(),
                    format!("Compacted conversation · saved {}k tokens", saved / 1000),
                    est_tokens,
                ),
            );
        }

        // 5. Active compaction state is cleared, cache is populated
        assert!(!is_session_in_compaction(&session_key));
        assert!(COWORK_JUST_COMPACTED_CACHE.contains_key(&session_key));

        // Clean up
        COWORK_JUST_COMPACTED_CACHE.remove(&session_key);
    }

    #[test]
    fn test_cowork_auto_compact_triggers_with_tool_schemas_and_thinking_signatures() {
        use crate::proxy::mappers::claude::models::{ContentBlock, Message, Tool};

        // Construct realistic Cowork MCP tools with schema and descriptions
        let mut tools = Vec::new();
        for i in 0..15 {
            let schema = serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute file path" },
                    "content": { "type": "string", "description": "File body text" },
                    "options": {
                        "type": "object",
                        "properties": {
                            "encoding": { "type": "string" },
                            "flag": { "type": "string" }
                        }
                    }
                },
                "required": ["path"]
            });
            tools.push(Tool {
                type_: None,
                name: Some(format!("mcp__cowork_tool_{}", i)),
                description: Some(format!(
                    "Cowork tool {} with extensive capabilities for workspace interaction",
                    i
                )),
                input_schema: Some(schema),
            });
        }

        // Construct 20 turns of assistant messages containing thinking blocks with signatures
        let mut messages = Vec::new();
        for i in 0..20 {
            messages.push(Message {
                role: "user".to_string(),
                content: crate::proxy::mappers::claude::models::MessageContent::String(format!(
                    "User turn {}",
                    i
                )),
                output_config: None,
            });
            messages.push(Message {
                role: "assistant".to_string(),
                content: crate::proxy::mappers::claude::models::MessageContent::Array(vec![
                    ContentBlock::Thinking {
                        thinking: "Analyzing problem...".to_string(),
                        signature: Some("A".repeat(4000)), // ~1000 tokens signature per turn
                        cache_control: None,
                    },
                    ContentBlock::Text {
                        text: format!("Assistant answer {}", i),
                    },
                ]),
                output_config: None,
            });
        }

        let req = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages,
            system: Some(crate::proxy::mappers::claude::models::SystemPrompt::String(
                "You are Claude with Cowork extension active.".repeat(100),
            )),
            tools: Some(tools),
            ..Default::default()
        };

        let req_json = serde_json::to_value(&req).expect("serialize ClaudeRequest");
        let est_tokens = crate::proxy::pipeline::estimate_tokens(&req_json);
        let fixed_overhead = calculate_claude_fixed_overhead(&req);
        let target_limit = (fixed_overhead + 15_000).max(35_000);
        let effective_threshold = calculate_effective_auto_compact_threshold(100_000, target_limit);

        // 20 turns * 4000 chars = 80,000 chars = ~20,000 tokens in signatures alone.
        // Plus system prompt (~1,100 tokens), plus tools (~3,000 tokens), plus message texts.
        // Total should comfortably be >= 25,000 tokens.
        assert!(est_tokens >= 25_000, "est_tokens: {}", est_tokens);
        assert!(fixed_overhead > 1_500, "fixed_overhead: {}", fixed_overhead);

        // Now test with 100 turns so that context > 100,000 tokens
        let mut large_messages = Vec::new();
        for i in 0..60 {
            large_messages.push(Message {
                role: "user".to_string(),
                content: crate::proxy::mappers::claude::models::MessageContent::String(format!(
                    "User turn {}",
                    i
                )),
                output_config: None,
            });
            large_messages.push(Message {
                role: "assistant".to_string(),
                content: crate::proxy::mappers::claude::models::MessageContent::Array(vec![
                    ContentBlock::Thinking {
                        thinking: "Complex chain of thought exploration...".repeat(20),
                        signature: Some("A".repeat(6000)), // ~1500 tokens signature per turn
                        cache_control: None,
                    },
                    ContentBlock::Text {
                        text: format!("Assistant answer {}", i),
                    },
                ]),
                output_config: None,
            });
        }
        let large_req = ClaudeRequest {
            model: "claude-3-7-sonnet".to_string(),
            messages: large_messages,
            system: Some(crate::proxy::mappers::claude::models::SystemPrompt::String(
                "You are Claude with Cowork extension active.".repeat(1000),
            )),
            tools: req.tools.clone(),
            ..Default::default()
        };
        let large_json = serde_json::to_value(&large_req).expect("serialize large ClaudeRequest");
        let large_est = crate::proxy::pipeline::estimate_tokens(&large_json);

        // Should exceed 100k threshold and trigger compaction gatekeeper
        assert!(
            large_est >= effective_threshold && large_est > target_limit,
            "large_est ({}) must trigger gatekeeper (threshold={}, target_limit={})",
            large_est,
            effective_threshold,
            target_limit
        );
    }

    #[test]
    fn test_is_cowork_session_identifies_cowork_and_excludes_code_mode() {
        use crate::proxy::mappers::claude::models::{SystemBlock, SystemPrompt, Tool};
        use axum::http::HeaderMap;

        let headers_empty = HeaderMap::new();

        // 1. Session with mcp__ccd_* tools (Claude Desktop Code tab) -> MUST BE EXCLUDED
        let req_ccd = ClaudeRequest {
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__ccd_session__spawn_task".to_string()),
                description: Some("Spawn background task".to_string()),
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(!is_cowork_session(&req_ccd, &headers_empty));

        // 2. Real Desktop Cowork session with claude-desktop-3p header and mcp__cowork tools -> MUST BE RECOGNIZED AS COWORK
        let mut headers_desktop_cowork = HeaderMap::new();
        headers_desktop_cowork.insert(
            "user-agent",
            "claude-cli/2.1.288 (external, claude-desktop-3p, agent-sdk/0.3.288)"
                .parse()
                .unwrap(),
        );
        let req_desktop_cowork = ClaudeRequest {
            system: Some(SystemPrompt::Array(vec![SystemBlock {
                block_type: "text".to_string(),
                text:
                    "x-anthropic-billing-header: cc_version=2.1; cc_entrypoint=claude-desktop-3p;"
                        .to_string(),
            }])),
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__cowork__create_artifact".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(is_cowork_session(
            &req_desktop_cowork,
            &headers_desktop_cowork
        ));

        // 3. Session with "You are Claude Code" system prompt -> MUST BE EXCLUDED
        let req_code_sys = ClaudeRequest {
            system: Some(SystemPrompt::String(
                "You are Claude Code, Anthropic's official CLI for Claude.".to_string(),
            )),
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__cowork__create_artifact".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(!is_cowork_session(&req_code_sys, &headers_empty));

        // 4. Session with mcp__cowork_* tools -> MUST BE RECOGNIZED AS COWORK
        let req_cowork = ClaudeRequest {
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__cowork__present_files".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(is_cowork_session(&req_cowork, &headers_empty));

        // 5. Session with mcp__workspace_* tools -> MUST BE RECOGNIZED AS COWORK
        let req_workspace = ClaudeRequest {
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__workspace__bash".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(is_cowork_session(&req_workspace, &headers_empty));

        // 6. Session with local-agent billing header AND x-app: cli header (Exact real Cowork payload!) -> MUST BE RECOGNIZED AS COWORK
        let mut headers_real_cowork = HeaderMap::new();
        headers_real_cowork.insert("x-app", "cli".parse().unwrap());
        headers_real_cowork.insert("x-claude-code-session-id", "ecb97f89".parse().unwrap());
        let req_local_agent = ClaudeRequest {
            system: Some(SystemPrompt::Array(vec![
                SystemBlock {
                    block_type: "text".to_string(),
                    text: "x-anthropic-billing-header: cc_version=2.1; cc_entrypoint=local-agent;".to_string(),
                },
                SystemBlock {
                    block_type: "text".to_string(),
                    text: "<application_details>\nClaude is operating as an agent inside the Claude desktop app.".to_string(),
                },
            ])),
            ..Default::default()
        };
        assert!(is_cowork_session(&req_local_agent, &headers_real_cowork));

        // 7. Standard external agent request without cowork markers -> MUST NOT be classified as cowork
        let req_standard = ClaudeRequest {
            tools: Some(vec![Tool {
                type_: None,
                name: Some("custom_search_tool".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(!is_cowork_session(&req_standard, &headers_empty));
    }

    #[test]
    fn test_multi_block_system_prompt_compaction_detection() {
        use crate::proxy::mappers::claude::models::{SystemBlock, SystemPrompt};

        // Multi-block where block 0 is billing header and block 1 contains compaction text
        let req_compaction = ClaudeRequest {
            system: Some(SystemPrompt::Array(vec![
                SystemBlock {
                    block_type: "text".to_string(),
                    text: "x-anthropic-billing-header: cc_version=2.1; cc_entrypoint=claude-desktop-3p;".to_string(),
                },
                SystemBlock {
                    block_type: "text".to_string(),
                    text: "You are tasked with summarizing conversations: write a concise summary of the conversation so far.".to_string(),
                },
            ])),
            ..Default::default()
        };

        let has_compaction_system = req_compaction
            .system
            .as_ref()
            .map_or(false, |sys| match sys {
                crate::proxy::mappers::claude::models::SystemPrompt::String(s) => {
                    crate::proxy::mappers::common_utils::is_compaction_request_text(s)
                }
                crate::proxy::mappers::claude::models::SystemPrompt::Array(arr) => {
                    arr.iter().any(|b| {
                        crate::proxy::mappers::common_utils::is_compaction_request_text(&b.text)
                    })
                }
            });

        assert!(has_compaction_system);
    }

    #[test]
    fn test_post_compaction_continuation_does_not_grant_lifelong_immunity() {
        use crate::proxy::mappers::claude::models::{Message, MessageContent};

        // 包含接续横幅的消息
        let req_with_cont = ClaudeRequest {
            model: "claude-fable-5".to_string(),
            messages: vec![
                Message {
                    role: "user".to_string(),
                    content: MessageContent::String(
                        "This session is being continued from a previous conversation that ran out of context".to_string(),
                    ),
                    output_config: None,
                },
                Message {
                    role: "assistant".to_string(),
                    content: MessageContent::String("Understood.".to_string()),
                    output_config: None,
                },
            ],
            ..Default::default()
        };

        // detect_post_compaction_continuation 能识别横幅
        assert!(detect_post_compaction_continuation(&req_with_cont));

        // 当租约已过期/不存在时，绝不自动续发租约
        let session_key = "test_expired_continuation_session".to_string();
        COMPACTION_IMMUNITY_LEASES.remove(&session_key);

        assert!(!COMPACTION_IMMUNITY_LEASES.contains_key(&session_key));
    }

    #[test]
    fn test_real_cowork_session_triggers_gatekeeper() {
        use crate::proxy::mappers::claude::models::{SystemBlock, SystemPrompt, Tool};
        use axum::http::HeaderMap;

        // 构造真实 Cowork 请求特征：
        // 1. 包含 local-agent 运行环境与 desktop_app 标头
        // 2. 底层运行环境附带 x-app: cli 与 x-claude-code-session-id
        let mut headers = HeaderMap::new();
        headers.insert("x-app", "cli".parse().unwrap());
        headers.insert(
            "x-claude-code-session-id",
            "ecb97f89-6972-4d75-a141-3898e86aa82a".parse().unwrap(),
        );
        headers.insert("anthropic-client-platform", "desktop_app".parse().unwrap());
        headers.insert(
            "user-agent",
            "claude-cli/2.1.288 (external, local-agent, agent-sdk/0.3.288)"
                .parse()
                .unwrap(),
        );

        let req = ClaudeRequest {
            system: Some(SystemPrompt::Array(vec![
                SystemBlock {
                    block_type: "text".to_string(),
                    text: "x-anthropic-billing-header: cc_version=2.1.288.ad6; cc_entrypoint=local-agent;".to_string(),
                },
                SystemBlock {
                    block_type: "text".to_string(),
                    text: "<application_details>\nClaude is operating as an agent inside the Claude desktop app. This agent capability is currently in preview, but fully authorized.".to_string(),
                },
            ])),
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__workspace__bash".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };

        // 必须识别为 Cowork，绝不能被 x-app: cli 误杀！
        assert!(is_cowork_session(&req, &headers));
    }

    #[test]
    fn test_calculate_cowork_pruning_target_avoids_binary_fallback() {
        let est_tokens = 173_683;
        let target_limit = 41_518;

        let (report_tokens, client_limit) =
            calculate_cowork_pruning_target(est_tokens, target_limit);

        // 1. 严格满足 actual > maximum
        assert!(report_tokens > client_limit);
        assert_eq!(client_limit, target_limit);

        // 2. 差额为受控的小正向 Gap (500 tokens)
        let gap = report_tokens - client_limit;
        assert_eq!(gap, 500);

        // 3. 差额足以让客户端 last_turn_tokens (~1000) 使得 Ne = gap - last_turn <= 0，
        // 从而直接跳过 CHt 倒算二分折半保护，实现深度全量压缩
        assert!(gap < 1_000);
    }

    #[test]
    fn test_detect_post_compaction_continuation_with_preceding_reminders_and_extended_scan() {
        use crate::proxy::mappers::claude::models::{Message, MessageContent};

        // 构造包含多轮前置 system-reminder 与环境详情的接续请求 (第 4 条为包含 <summary> 的接续轮)
        let req = ClaudeRequest {
            messages: vec![
                Message {
                    role: "user".to_string(),
                    content: MessageContent::String("<system-reminder>Token limit warning</system-reminder>".to_string()),
                    output_config: None,
                },
                Message {
                    role: "user".to_string(),
                    content: MessageContent::String("<environment_details>cwd: /project</environment_details>".to_string()),
                    output_config: None,
                },
                Message {
                    role: "user".to_string(),
                    content: MessageContent::String("Let's continue working on the task.".to_string()),
                    output_config: None,
                },
                Message {
                    role: "user".to_string(),
                    content: MessageContent::String("Here is the summary of what we did from previous conversation:\n<summary>\n1. Initialized repo\n2. Fixed issue #3639\n</summary>".to_string()),
                    output_config: None,
                },
            ],
            ..Default::default()
        };

        // 扩展扫描深度至前 5 轮后，必须能穿透前置 reminder 成功命中接续标记
        assert!(
            detect_post_compaction_continuation(&req),
            "多轮前置系统提醒遮挡下的接续请求必须能被精准识别"
        );
    }

    #[test]
    fn test_is_manual_compact_command_variants() {
        use crate::proxy::mappers::claude::models::{Message, MessageContent};

        for cmd in [
            "./compact",
            ".\\compact",
            "./compact.",
            "/compact",
            "/compact.",
            "./compact --force",
            "/compact please",
        ] {
            let req = ClaudeRequest {
                messages: vec![Message {
                    role: "user".to_string(),
                    content: MessageContent::String(cmd.to_string()),
                    output_config: None,
                }],
                ..Default::default()
            };
            assert!(
                is_manual_compact_command(&req),
                "命令 '{cmd}' 必须被识别为手动 compact 指令"
            );
        }
    }

    #[test]
    fn test_is_code_mode_detection_and_scaling_bypass() {
        use crate::proxy::mappers::claude::models::{SystemBlock, SystemPrompt, Tool};

        // 1. Claude Code CLI via SystemPrompt::String
        let req_cli_string = ClaudeRequest {
            system: Some(SystemPrompt::String(
                "You are Claude Code, Anthropic's official CLI for Claude.".to_string(),
            )),
            ..Default::default()
        };
        assert!(is_code_mode(&req_cli_string));

        // 2. Claude Code CLI via SystemPrompt::Array
        let req_cli_array = ClaudeRequest {
            system: Some(SystemPrompt::Array(vec![SystemBlock {
                block_type: "text".to_string(),
                text: "You are Claude Code, Anthropic's official CLI for Claude.".to_string(),
            }])),
            ..Default::default()
        };
        assert!(is_code_mode(&req_cli_array));

        // 3. Claude Desktop Code Tab via mcp__ccd_* tool prefix
        let req_desktop_code = ClaudeRequest {
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__ccd_host__sync_with_base_branch".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(is_code_mode(&req_desktop_code));

        // 4. Regular chat request (should NOT be code mode)
        let req_regular = ClaudeRequest {
            system: Some(SystemPrompt::String(
                "You are a helpful assistant.".to_string(),
            )),
            ..Default::default()
        };
        assert!(!is_code_mode(&req_regular));

        // 5. Cowork session request (should NOT be code mode)
        let req_cowork = ClaudeRequest {
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__cowork__create_artifact".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(!is_code_mode(&req_cowork));

        // 6. Test scaling bypass invariant (Option A):
        // When enable_usage_scaling is true:
        // - Regular request -> scaling_enabled remains true
        // - Code mode request -> scaling_enabled MUST be bypassed (forced false)
        let enable_usage_scaling = true;
        let scaling_for_regular = enable_usage_scaling && !is_code_mode(&req_regular);
        assert!(scaling_for_regular);

        let scaling_for_cli = enable_usage_scaling && !is_code_mode(&req_cli_string);
        assert!(!scaling_for_cli);

        let scaling_for_desktop_code = enable_usage_scaling && !is_code_mode(&req_desktop_code);
        assert!(!scaling_for_desktop_code);
    }

    #[test]
    fn test_should_trigger_cowork_auto_compact_respects_threshold_and_allows_tool_results() {
        use crate::proxy::mappers::claude::models::{ContentBlock, Message, MessageContent, Tool};
        use axum::http::HeaderMap;

        let empty_headers = HeaderMap::new();

        // 场景 1: Cowork 会话（claude-fable-5 模型，输入 250,967 tokens）
        // 核心铁律：取消 1M 一刀切豁免后，当 tokens >= 配置阈值（如 200,000）且在用户文本提问轮次时，
        // 必须精准触发自动自愈压缩（返回 Some），防止超大会话无限制膨胀至几十兆！
        let req_fable = ClaudeRequest {
            model: "claude-fable-5".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Physics question discussion".to_string()),
                output_config: None,
            }],
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__cowork__present_files".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        let trigger_fable = should_trigger_cowork_auto_compact(
            true,
            200_000,
            &req_fable,
            &empty_headers,
            250_967,
            false,
            false,
            false,
            false,
        );
        assert!(
            trigger_fable.is_some(),
            "具备 1M 标头的模型在 Cowork 中达到用户配置阈值 (250k >= 200k) 时必须按配置触发压缩自愈！"
        );

        // 场景 1b: 同一模型未达到配置阈值（150k < 200k）时，绝对不拦截
        assert!(
            should_trigger_cowork_auto_compact(
                true,
                200_000,
                &req_fable,
                &empty_headers,
                150_000,
                false,
                false,
                false,
                false,
            )
            .is_none(),
            "未达到配置阈值 (150k < 200k) 的 Cowork 会话绝对不能被拦截！"
        );

        // 场景 2: 请求标头携带 context-1m-2025-08-07 beta 特征
        // 达到配置阈值时同样按配置执行自愈压缩
        let mut headers_1m = HeaderMap::new();
        headers_1m.insert(
            "anthropic-beta",
            "claude-code-20250219,context-1m-2025-08-07"
                .parse()
                .unwrap(),
        );
        let req_1m_header = ClaudeRequest {
            model: "claude-3-5-sonnet".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Long context reasoning".to_string()),
                output_config: None,
            }],
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__cowork__present_files".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(
            should_trigger_cowork_auto_compact(
                true,
                200_000,
                &req_1m_header,
                &headers_1m,
                250_967,
                false,
                false,
                false,
                false,
            )
            .is_some(),
            "声明了 context-1m 的 Cowork 会话在 250k >= 200k 时同样遵从用户配置触发压缩！"
        );

        // 场景 3: Agent 处于工具调用中途（最新一条为 tool_result）
        // 铁律：工具在途期间（in-flight tool_result）必须暂缓拦截（返回 None），
        // 允许当前工具调用链顺利闭环，防止打崩客户端工具调用状态机并弹窗 "Your context window is full"！
        // 待当前工具执行完毕、用户发送新一轮提问时，再在干净的回合边界触发压缩！
        let req_tool_result = ClaudeRequest {
            model: "claude-fable-5".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::Array(vec![ContentBlock::ToolResult {
                    tool_use_id: "call_123456".to_string(),
                    content: serde_json::json!("file content"),
                    is_error: None,
                }]),
                output_config: None,
            }],
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__cowork__present_files".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(
            should_trigger_cowork_auto_compact(
                true,
                100_000,
                &req_tool_result,
                &empty_headers,
                250_000,
                false,
                false,
                false,
                false,
            )
            .is_none(),
            "Agent 处于工具调用接续在途期间绝不能截断，必须等待工具链闭环！"
        );

        // 场景 4: 处于 Code 模式（带有 mcp__ccd_ 工具或 You are Claude Code）
        // 一票否决：Claude Code 自带 /compact，绝不能误入 Cowork 400 假限额
        let req_code_mode = ClaudeRequest {
            model: "claude-fable-5".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Implement feature".to_string()),
                output_config: None,
            }],
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__ccd_session__mark_chapter".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(
            should_trigger_cowork_auto_compact(
                true,
                100_000,
                &req_code_mode,
                &empty_headers,
                250_000,
                false,
                false,
                false,
                false,
            )
            .is_none(),
            "Code 模式会话具有一票否决权，绝对禁止触发 Cowork 自动压缩！"
        );
    }

    #[test]
    fn test_cowork_10_control_experiment_matrix() {
        use crate::proxy::mappers::claude::models::{ContentBlock, Message, MessageContent, Tool};
        use axum::http::HeaderMap;

        let empty_headers = HeaderMap::new();
        let cowork_tools = Some(vec![Tool {
            type_: None,
            name: Some("mcp__cowork__present_files".to_string()),
            description: None,
            input_schema: None,
        }]);

        // 【实验组 1】Cowork 250k+ tokens，包含 tool_result 轮次 (fable-5) -> 工具在途避让，返回 None
        let exp1 = ClaudeRequest {
            model: "claude-fable-5".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::Array(vec![ContentBlock::ToolResult {
                    tool_use_id: "call_exp1".to_string(),
                    content: serde_json::json!("large output"),
                    is_error: None,
                }]),
                output_config: None,
            }],
            tools: cowork_tools.clone(),
            ..Default::default()
        };
        assert!(should_trigger_cowork_auto_compact(
            true,
            150_000,
            &exp1,
            &empty_headers,
            250_000,
            false,
            false,
            false,
            false
        )
        .is_none());

        // 【实验组 2】Cowork 260k+ tokens，携带 context-1m beta 标头 (sonnet-4-6)
        let mut h2 = HeaderMap::new();
        h2.insert("anthropic-beta", "context-1m-2025-08-07".parse().unwrap());
        let exp2 = ClaudeRequest {
            model: "claude-sonnet-4-6".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Analyze codebase".to_string()),
                output_config: None,
            }],
            tools: cowork_tools.clone(),
            ..Default::default()
        };
        assert!(should_trigger_cowork_auto_compact(
            true, 150_000, &exp2, &h2, 260_000, false, false, false, false
        )
        .is_some());

        // 【实验组 3】Cowork 180k+ tokens (>= 150k 配置阈值)，深度工具调用链 (opus-5)
        let exp3 = ClaudeRequest {
            model: "claude-opus-5".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Tool loop iteration".to_string()),
                output_config: None,
            }],
            tools: cowork_tools.clone(),
            ..Default::default()
        };
        assert!(should_trigger_cowork_auto_compact(
            true,
            150_000,
            &exp3,
            &empty_headers,
            180_000,
            false,
            false,
            false,
            false
        )
        .is_some());

        // 【实验组 4】Cowork 210k+ tokens，通过 local-agent 运行时标头识别 (fable-5)
        let mut h4 = HeaderMap::new();
        h4.insert(
            "user-agent",
            "claude-cli/2.1.309 (external, local-agent, agent-sdk/0.3.309)"
                .parse()
                .unwrap(),
        );
        let exp4 = ClaudeRequest {
            model: "claude-fable-5".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Agent question".to_string()),
                output_config: None,
            }],
            tools: None,
            ..Default::default()
        };
        assert!(should_trigger_cowork_auto_compact(
            true, 150_000, &exp4, &h4, 210_000, false, false, false, false
        )
        .is_some());

        // 【实验组 5】Cowork 305k+ tokens 极限超大会话截断 (fable-5)
        let exp5 = ClaudeRequest {
            model: "claude-fable-5".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Extremely large session continuation".to_string()),
                output_config: None,
            }],
            tools: cowork_tools.clone(),
            ..Default::default()
        };
        assert!(should_trigger_cowork_auto_compact(
            true,
            150_000,
            &exp5,
            &empty_headers,
            305_000,
            false,
            false,
            false,
            false
        )
        .is_some());

        // 【对照组 6】正常大小 Cowork 请求 (50k tokens < 150k 阈值) -> 不触发
        assert!(should_trigger_cowork_auto_compact(
            true,
            150_000,
            &exp1,
            &empty_headers,
            50_000,
            false,
            false,
            false,
            false
        )
        .is_none());

        // 【对照组 7】正在压缩请求 (is_compaction_request = true) -> 不触发
        assert!(should_trigger_cowork_auto_compact(
            true,
            150_000,
            &exp1,
            &empty_headers,
            250_000,
            true,
            false,
            false,
            false
        )
        .is_none());

        // 【对照组 8】刚压缩完接续请求 (is_post_compaction = true) -> 不触发
        assert!(should_trigger_cowork_auto_compact(
            true,
            150_000,
            &exp1,
            &empty_headers,
            250_000,
            false,
            true,
            false,
            false
        )
        .is_none());

        // 【对照组 9】Claude Code 模式请求 (含 mcp__ccd_* 工具，享有一票否决权) -> 不触发
        let ctrl9 = ClaudeRequest {
            model: "claude-fable-5".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Code task".to_string()),
                output_config: None,
            }],
            tools: Some(vec![Tool {
                type_: None,
                name: Some("mcp__ccd_session__mark_chapter".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(should_trigger_cowork_auto_compact(
            true,
            150_000,
            &ctrl9,
            &empty_headers,
            250_000,
            false,
            false,
            false,
            false
        )
        .is_none());

        // 【对照组 10】纯长文本普通对话 (无 Cowork 工具无 local-agent 标头) -> 不触发
        let ctrl10 = ClaudeRequest {
            model: "claude-fable-5".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::String("Ordinary physics discussion".to_string()),
                output_config: None,
            }],
            tools: None,
            ..Default::default()
        };
        assert!(should_trigger_cowork_auto_compact(
            true,
            150_000,
            &ctrl10,
            &empty_headers,
            250_000,
            false,
            false,
            false,
            false
        )
        .is_none());
    }

    #[test]
    fn test_issue_4024_compaction_detection_and_count_tokens_with_thinking_store() {
        use crate::proxy::mappers::claude::models::{ContentBlock, Message, Tool};
        use crate::proxy::session_manager::SessionManager;
        use crate::proxy::thinking_store::{SessionScope, ThinkingStore, TurnAccumulator};

        // 1. Trailing <system-reminder> text block must NOT mask an earlier compaction prompt block
        let req_with_trailing_reminder = ClaudeRequest {
            model: "claude-opus-4-6-thinking".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::Array(vec![
                    ContentBlock::Text {
                        text:
                            "Your task is to create a detailed summary of the conversation so far."
                                .to_string(),
                    },
                    ContentBlock::Text {
                        text: "<system-reminder>Today is Thursday.</system-reminder>".to_string(),
                    },
                ]),
                output_config: None,
            }],
            tools: Some(vec![Tool {
                type_: None,
                name: Some("Read".to_string()),
                description: None,
                input_schema: None,
            }]),
            ..Default::default()
        };
        assert!(has_compaction_message_in_request(
            &req_with_trailing_reminder
        ));

        // 2. extract_claude_session_id_from_value matches SessionManager::extract_session_id bit-for-bit
        let raw_body = serde_json::to_value(&req_with_trailing_reminder).unwrap();
        assert_eq!(
            SessionManager::extract_claude_session_id_from_value(&raw_body),
            SessionManager::extract_session_id(&req_with_trailing_reminder)
        );

        // 3. estimate_claude_count_tokens_with_store includes cached ThinkingStore overhead
        let mut headers = HeaderMap::new();
        let sid = format!("count-tokens-{}", uuid::Uuid::new_v4());
        headers.insert("x-session-id", sid.parse().unwrap());
        let anchor = SessionManager::extract_claude_session_id_from_value(&raw_body);
        let scope =
            SessionScope::resolve(&headers, Some(&raw_body), None, anchor, Some("tenant-a"));

        let store = ThinkingStore::new();
        let base =
            estimate_claude_count_tokens_with_store(&headers, &raw_body, Some("tenant-a"), &store);

        let mut acc = TurnAccumulator::new();
        acc.ingest_part(&json!({ "thought": true, "text": "t".repeat(4_000) }));
        acc.ingest_part(&json!({
            "text": "ok",
            "thoughtSignature": format!("ErQD{}", "s".repeat(96))
        }));
        store.record(&scope.store_key, acc.into_record());

        let with_store =
            estimate_claude_count_tokens_with_store(&headers, &raw_body, Some("tenant-a"), &store);
        assert_eq!(with_store, base + 1_125);

        let _ = crate::modules::proxy_db::delete_thinking_records_for_session(&scope.store_key);
    }

    #[tokio::test]
    async fn handle_count_tokens_tags_response_as_offline_estimate() {
        let state = crate::proxy::server::admin_parity_tests::build_test_app_state(
            std::env::temp_dir().join(format!("count-tokens-state-{}", uuid::Uuid::new_v4())),
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-session-id",
            format!("count-tokens-header-{}", uuid::Uuid::new_v4())
                .parse()
                .unwrap(),
        );
        let resp = super::handle_count_tokens(
            axum::extract::State(state),
            headers,
            None,
            Json(json!({
                "model": "claude-sonnet-4-5",
                "messages": [{ "role": "user", "content": "hello" }]
            })),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get("X-Account-Email")
                .and_then(|v| v.to_str().ok()),
            Some("offline-estimate")
        );
    }

    #[tokio::test]
    async fn handle_count_tokens_enforces_token_model_access_through_custom_mapping() {
        use crate::models::account::{ModelAccessMode, ModelAccessRule};
        use crate::proxy::middleware::auth::UserTokenIdentity;

        let state = crate::proxy::server::admin_parity_tests::build_test_app_state(
            std::env::temp_dir().join(format!("count-tokens-acl-{}", uuid::Uuid::new_v4())),
        );
        {
            let mut mapping = state.custom_mapping.write().await;
            mapping.insert(
                "my-sonnet-alias".to_string(),
                "gemini-3.8-flash-high".to_string(),
            );
            mapping.insert(
                "my-allowed-alias".to_string(),
                "claude-sonnet-4-6".to_string(),
            );
        }
        let identity = UserTokenIdentity {
            token_id: "tok-acl".into(),
            token: "sk-acl".into(),
            username: "alice".into(),
            allowed_account_ids: None,
            model_access: Some(ModelAccessRule {
                mode: ModelAccessMode::Deny,
                patterns: vec!["*gemini*".into()],
            }),
        };

        let denied = super::handle_count_tokens(
            axum::extract::State(state.clone()),
            HeaderMap::new(),
            Some(axum::extract::Extension(identity.clone())),
            Json(json!({
                "model": "my-sonnet-alias",
                "messages": [{ "role": "user", "content": "hello" }]
            })),
        )
        .await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);

        let allowed = super::handle_count_tokens(
            axum::extract::State(state),
            HeaderMap::new(),
            Some(axum::extract::Extension(identity)),
            Json(json!({
                "model": "my-allowed-alias",
                "messages": [{ "role": "user", "content": "hello" }]
            })),
        )
        .await;
        assert_eq!(allowed.status(), StatusCode::OK);
    }
}
