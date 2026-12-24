// 上游客户端实现
// 基于高性能通讯接口封装

use dashmap::DashMap;
use once_cell::sync::Lazy;
use rquest::{header, Client, Response, StatusCode};
use serde_json::Value;
use std::ops::Deref;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::Duration;

/// 上游请求载荷所属媒体分类（用于分场景首响应头超时调度）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadMediaKind {
    /// 视频载荷
    Video,
    /// 图像载荷（图像生成或内联图片）
    Image,
    /// 文字代码聊天（常规对话）
    TextChat,
    /// 其他轻量请求（countTokens、辅助接口等）
    Other,
}

impl PayloadMediaKind {
    /// 相对「统一首字延迟（TTFT）」基准的媒体增量（秒）
    ///
    /// 为什么不再维护独立的绝对超时表：`v1internal:streamGenerateContent` 的响应头
    /// 跟随首个 chunk 一起下发，`TTFB` 与 `TTFT` 是同一个物理等待。拆成两张绝对表
    /// 只会让同一个等待被两个处置相反的看门狗切割（30s 掐死 180s 的预算）。
    ///
    /// 因此这里只保留「相对 TTFT 的增量」：
    /// - 文字代码聊天：+0（就是 TTFT 本身）
    /// - 图片：+45（图像生成/内联图片 prefill 更久）
    /// - 视频：+60
    /// - 其他辅助接口：-30（如标题生成，应当更快失败而不是陪跑）
    pub fn first_byte_offset_secs(&self) -> i64 {
        match self {
            Self::TextChat => 0,
            Self::Image => 45,
            Self::Video => 60,
            Self::Other => -30,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TextChat => "text_chat",
            Self::Image => "image",
            Self::Video => "video",
            Self::Other => "other",
        }
    }
}

/// 扫描请求载荷判定所属媒体场景（通用且协议无关）
pub fn detect_payload_media_kind(
    body: &Value,
    method: &str,
    is_image_gen: bool,
) -> PayloadMediaKind {
    if method == "countTokens" || method == "loadCodeAssist" || method == "fetchAvailableModels" {
        return PayloadMediaKind::Other;
    }
    if is_image_gen {
        return PayloadMediaKind::Image;
    }

    if payload_contains_mime_prefix(body, "video/") {
        return PayloadMediaKind::Video;
    }
    if payload_contains_mime_prefix(body, "image/") {
        return PayloadMediaKind::Image;
    }

    PayloadMediaKind::TextChat
}

fn payload_contains_mime_prefix(body: &Value, prefix: &str) -> bool {
    let root = if body.get("request").is_some() {
        body.get("request").unwrap()
    } else {
        body
    };
    if let Some(contents) = root.get("contents").and_then(Value::as_array) {
        for content in contents {
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for part in parts {
                    let inline_mime = part
                        .get("inlineData")
                        .or_else(|| part.get("inline_data"))
                        .and_then(|obj| obj.get("mimeType").or_else(|| obj.get("mime_type")))
                        .and_then(Value::as_str);
                    if let Some(m) = inline_mime {
                        if m.starts_with(prefix) {
                            return true;
                        }
                    }
                    let file_mime = part
                        .get("fileData")
                        .or_else(|| part.get("file_data"))
                        .and_then(|obj| obj.get("mimeType").or_else(|| obj.get("mime_type")))
                        .and_then(Value::as_str);
                    if let Some(m) = file_mime {
                        if m.starts_with(prefix) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

/// 解析端点易读简称 (Daily, Sandbox, Prod, Custom)
pub fn parse_endpoint_name(base_url: &str) -> &'static str {
    if base_url.contains("sandbox") {
        "Sandbox"
    } else if base_url.contains("daily") {
        "Daily"
    } else if base_url.contains("cloudcode-pa.googleapis.com") {
        "Prod"
    } else if base_url.contains("businessaicode.googleapis.com") {
        "Enterprise"
    } else {
        "Custom"
    }
}

/// 端点降级与请求尝试的链路记录信息
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FallbackAttemptLog {
    /// 尝试的端点简称 (如 "Daily", "Sandbox", "Prod")
    pub endpoint_name: String,
    /// 尝试的端点 URL
    pub endpoint_url: String,
    /// HTTP 状态码 (网络错误时为 None)
    pub status: Option<u16>,
    /// 耗时 (秒)
    pub duration_s: f64,
    /// 距离上一尝试失败到当前尝试发起之间的 fallback 切换延迟 (秒)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switch_delay_s: Option<f64>,
    /// 错误描述
    pub error: String,
    /// 是否为最终命中的有效端点
    pub is_effective: bool,
}

/// 上游调用结果，包含响应和降级尝试记录
pub struct UpstreamCallResult {
    /// 最终的 HTTP 响应
    pub response: Response,
    /// 所有端点尝试记录 (包含前置失败项与最终有效项)
    pub fallback_attempts: Vec<FallbackAttemptLog>,
    /// 最终有效端点发起请求的时间戳 (用于计算纯粹的点到点首包 TTFT)
    pub effective_attempt_start: std::time::Instant,
}

impl UpstreamCallResult {
    /// 是否发生了端点降级 (存在非有效端点尝试)
    pub fn has_fallback(&self) -> bool {
        self.fallback_attempts.iter().any(|a| !a.is_effective)
    }

    /// 获取前置失败端点累计的总开销 (秒，包含失败耗时与切换延迟)
    pub fn fallback_overhead_s(&self) -> f64 {
        self.fallback_attempts
            .iter()
            .filter(|a| !a.is_effective)
            .map(|a| a.duration_s + a.switch_delay_s.unwrap_or(0.0))
            .sum()
    }
}

/// 首字预算基准硬上限（秒）
///
/// 文字基准允许充分发挥初始宽限 (默认 180s，与前端契约 100% 对齐)，在超大上下文与高阶思考场景下给予首选端点充分时间生成首字。
pub const MAX_FIRST_BYTE_BUDGET_SECS: u64 = 180;

/// 叠加媒体增量后的首字最终上限（图片 +45 / 视频 +60）
///
/// 允许带图/带视频请求在文字基准之上充分获得多模态宽限，仍受全局请求总预算约束 (270s)。
pub const MAX_FIRST_BYTE_CEILING_SECS: u64 = 270;

/// 全链路总超时安全上限（秒）
///
/// 对齐请求级全局预算 (270s)，彻底解除 160s 暴力硬截断导致的慢长请求反向 504 误杀。
pub const MAX_CLIENT_SAFE_TOTAL_BUDGET_SECS: u64 =
    crate::proxy::pipeline::budget::DEFAULT_GATEWAY_REQUEST_BUDGET_SECS;

/// 由请求体体积粗估 token 规模（仅用于超时曲线分档，不参与计费/统计）
///
/// 实测本协议族约 3.5 bytes/token（150k 上下文 ≈ 520KB，210k ≈ 730KB）。
pub fn estimate_payload_tokens(body_len: usize) -> u32 {
    ((body_len as u64).saturating_mul(2) / 7).min(u32::MAX as u64) as u32
}

/// 按 token 规模给出 TTFT 下限（与大上下文 prefill 的真实耗时曲线对齐）
///
/// 唯一实现在 `pipeline::stream_peek::adaptive_ttft_secs`：
/// 握手首字节预算与「响应头之后等首 chunk」的 peek 预算必须使用同一张表，
/// 否则会出现“预算 30s / 阈值 120s”这类跨层错配。
fn adaptive_ttft_secs(estimated_tokens: u32) -> u64 {
    crate::proxy::pipeline::stream_peek::adaptive_ttft_secs(estimated_tokens)
}

/// 上传预算来源（诊断可观测性：明确本次预算是按体积自适应还是用户手填）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadBudgetSource {
    /// 按配置的声明带宽（下限）估算：实测不慢于声明值时，声明值就是更慢、更宽松的一侧
    AdaptiveSize,
    /// 按体积 ÷ 被动实测上行速度估算：实测比声明下限还慢时才启用，用于放宽预算
    AdaptiveObserved,
}

impl UploadBudgetSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AdaptiveSize => "adaptive_size",
            Self::AdaptiveObserved => "adaptive_observed_speed",
        }
    }
}

/// 一次上游调用的分阶段超时计划
#[derive(Debug, Clone)]
pub struct UpstreamTimeoutPlan {
    /// 单个端点尝试中的上传阶段预算（秒）
    pub upload_budget_secs: u64,
    /// 首选端点「统一首字延迟」预算（秒，含上传完成后的排队与 prefill）
    pub first_byte_primary_secs: u64,
    /// 备用端点「统一首字延迟」预算（秒，增量减半）
    pub first_byte_fallback_secs: u64,
    /// 整条请求共享的首字预算（秒，端点之间共同消耗，不再逐端点相乘）
    pub first_byte_total_secs: u64,
    /// 允许尝试的端点数量上限（大体积请求默认只试 1 个，抑制重传放大）
    pub endpoint_attempt_limit: usize,
    /// 全链路总预算（秒）
    pub total_budget_secs: u64,
    /// 上传无进展空闲超时（秒）
    pub stall_secs: u64,
    /// 上传预算来源
    pub budget_source: UploadBudgetSource,
    /// 是否属于大体积请求
    pub large_body: bool,
    /// 计划生成时采到的被动上行速度样本（bytes/s）
    pub observed_bps: Option<u64>,
}

/// 发送阶段（用于错误分类与诊断）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendStage {
    /// 仍在向上游写出请求体（有进展，或底层传输错误）
    Upload,
    /// 上传阶段连续无进展，stall 看门狗触发
    UploadStalled,
    /// 请求体已发完，正在等待首个上游字节（响应头与首 chunk 同源，即 TTFT）
    AwaitFirstByte,
    /// 已拿到响应头或底层已完成
    Completed,
}

impl SendStage {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Upload => "upload",
            Self::UploadStalled => "upload_stalled",
            Self::AwaitFirstByte => "await_first_byte",
            Self::Completed => "completed",
        }
    }
}

/// 请求体上传进度快照（仅统计已被传输层消费的字节，不含本地磁盘 IO）
pub struct UploadProgress {
    total: usize,
    sent: std::sync::atomic::AtomicUsize,
    finished: std::sync::atomic::AtomicBool,
    started: std::time::Instant,
    last_progress_ms: std::sync::atomic::AtomicU64,
    /// 首个字节交付给传输层的时刻（毫秒，相对 started；u64::MAX 表示尚未开始）
    first_byte_ms: std::sync::atomic::AtomicU64,
}

impl UploadProgress {
    pub fn new(total: usize) -> Self {
        Self {
            total,
            sent: std::sync::atomic::AtomicUsize::new(0),
            finished: std::sync::atomic::AtomicBool::new(total == 0),
            started: std::time::Instant::now(),
            last_progress_ms: std::sync::atomic::AtomicU64::new(0),
            first_byte_ms: std::sync::atomic::AtomicU64::new(u64::MAX),
        }
    }

    /// 记录已交付给传输层的字节数
    pub fn record(&self, bytes: usize) {
        use std::sync::atomic::Ordering;
        let now_ms = self.started.elapsed().as_millis() as u64;
        let sent = self.sent.fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.last_progress_ms.store(now_ms, Ordering::Relaxed);
        let _ = self.first_byte_ms.compare_exchange(
            u64::MAX,
            now_ms,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        if self.total > 0 && sent >= self.total {
            self.finished.store(true, Ordering::Release);
        }
    }

    /// 主动标记上传完成（固定长度 body 无进度反馈时使用）
    pub fn mark_finished(&self) {
        use std::sync::atomic::Ordering;
        self.last_progress_ms
            .store(self.started.elapsed().as_millis() as u64, Ordering::Relaxed);
        self.finished.store(true, Ordering::Release);
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(std::sync::atomic::Ordering::Acquire)
    }

    /// 首个字节开始传输后的已用时长（尚未开始则为 None）
    ///
    /// 上传预算必须从“真正开始传输”而不是“发起请求”起算：
    /// 建连/TLS/写头不应占用按体积估算出来的传输预算。
    pub fn elapsed_since_first_byte(&self) -> Option<std::time::Duration> {
        use std::sync::atomic::Ordering;
        let first = self.first_byte_ms.load(Ordering::Relaxed);
        if first == u64::MAX {
            return None;
        }
        let now_ms = self.started.elapsed().as_millis() as u64;
        Some(std::time::Duration::from_millis(
            now_ms.saturating_sub(first),
        ))
    }

    /// 返回 (已发送字节, 是否完成, 无进展时长)
    pub fn snapshot(&self) -> (usize, bool, std::time::Duration) {
        use std::sync::atomic::Ordering;
        let sent = self.sent.load(Ordering::Relaxed);
        let finished = self.finished.load(Ordering::Acquire);
        let now_ms = self.started.elapsed().as_millis() as u64;
        let last_ms = self.last_progress_ms.load(Ordering::Relaxed);
        (
            sent,
            finished,
            std::time::Duration::from_millis(now_ms.saturating_sub(last_ms)),
        )
    }

    pub fn total(&self) -> usize {
        self.total
    }

    /// 上传完成后的有效平均速度（bytes/s）
    pub fn completed_throughput_bps(&self, upload_elapsed: std::time::Duration) -> Option<u64> {
        let secs = upload_elapsed.as_secs_f64();
        if secs < 0.5 {
            return None;
        }
        let sent = self.sent.load(std::sync::atomic::Ordering::Relaxed);
        if sent == 0 {
            return None;
        }
        Some((sent as f64 / secs) as u64)
    }
}

/// 被动上行吞吐估计器：仅在真实请求上传成功后更新，不发起任何测速请求
static UPLOAD_THROUGHPUT_EWMA_BPS: once_cell::sync::Lazy<parking_lot::RwLock<Option<f64>>> =
    once_cell::sync::Lazy::new(|| parking_lot::RwLock::new(None));

/// 读取当前被动上行速度估计（bytes/s）
pub fn current_upload_throughput_bps() -> Option<u64> {
    UPLOAD_THROUGHPUT_EWMA_BPS.read().map(|v| v as u64)
}

/// 用一个上传样本更新 EWMA（样本过小或过快时直接忽略）。
///
/// 阈值必须覆盖现场常见的 5~30KB/s 慢速上传；历史上 `<32KB/s` 被丢弃，
/// 导致预算永远学不到慢速，只能按声明的 2Mbps 下限 5~18s 硬切。
fn observe_upload_throughput(bps: u64) {
    if bps < 4 * 1024 || bps > 1024 * 1024 * 1024 {
        return;
    }
    let mut guard = UPLOAD_THROUGHPUT_EWMA_BPS.write();
    let next = match *guard {
        Some(prev) => prev * 0.7 + (bps as f64) * 0.3,
        None => bps as f64,
    };
    *guard = Some(next);
}

/// 清空被动上行速度估计（单元测试隔离与运行时重置）
pub fn reset_upload_throughput_estimate() {
    *UPLOAD_THROUGHPUT_EWMA_BPS.write() = None;
}

/// 寄存器一次成功完成的上传样本
pub fn record_upload_throughput_sample(bytes: usize, elapsed: std::time::Duration) {
    let secs = elapsed.as_secs_f64();
    if bytes == 0 || secs < 0.5 {
        return;
    }
    observe_upload_throughput((bytes as f64 / secs) as u64);
}

/// 分阶段发送结果
struct PhasedSendOutcome {
    /// 底层发送结果（被看门狗掐断时附带合成错误）
    result: Result<Response, String>,
    /// 进程中断时所在阶段
    stage: SendStage,
    /// 已交付给传输层的字节数
    bytes_sent: usize,
    /// 上传阶段耗时（仅当上传确实完成时有值）
    upload_elapsed: Option<std::time::Duration>,
    /// 失败是否由看门狗预算（首字节 / 总预算）掐断；false 表示底层传输自身报错
    budget_exhausted: bool,
}

/// 邮箱脱敏：只显示前3位 + *** + @域名前2位 + ***
/// 例: "userexample@gmail.com" → "use***@gm***"
pub fn mask_email(email: &str) -> String {
    if let Some(at_pos) = email.find('@') {
        let local = &email[..at_pos];
        let domain = &email[at_pos + 1..];
        let local_prefix: String = local.chars().take(3).collect();
        let domain_prefix: String = domain.chars().take(2).collect();
        format!("{}***@{}***", local_prefix, domain_prefix)
    } else {
        // 不是合法邮箱格式，直接截取前5位
        let prefix: String = email.chars().take(5).collect();
        format!("{}***", prefix)
    }
}

// [Pipeline First] 终态标记与分类收敛到 `pipeline::terminal`：
// 协议适配器不再各自 `contains` 字符串，也不再各自决定 504 / 502。
// 这里保留同名导出，保证既有调用点（含单测）无需改动。
pub use crate::proxy::pipeline::terminal::{
    FIRST_BYTE_STAGE_TERMINAL_MARKER, GATEWAY_BUDGET_TERMINAL_MARKER, REPLAY_CAP_TERMINAL_MARKER,
    TRANSPORT_RESET_TERMINAL_MARKER, UPLOAD_STAGE_TERMINAL_MARKER, UPLOAD_STALLED_TERMINAL_MARKER,
};

/// 判断上游错误是否为“大体积上传阶段终止、不应再跨账号重传”的终态失败
pub fn is_upload_stage_failure(error_text: &str) -> bool {
    matches!(
        crate::proxy::pipeline::terminal::classify(error_text),
        Some(
            crate::proxy::pipeline::terminal::UpstreamTerminal::Upload
                | crate::proxy::pipeline::terminal::UpstreamTerminal::UploadStalled
        )
    )
}

/// 判断上游错误是否为“首字节预算耗尽、不应跨账号重放”的终态失败
pub fn is_first_byte_stage_failure(error_text: &str) -> bool {
    crate::proxy::pipeline::terminal::classify(error_text)
        == Some(crate::proxy::pipeline::terminal::UpstreamTerminal::FirstByte)
}

/// 任一终态（上传 / 首字节 / 全局预算 / 重放上限）：都不再跨账号重放
pub fn is_terminal_replay_suppressed(error_text: &str) -> bool {
    crate::proxy::pipeline::terminal::classify(error_text).is_some()
}

/// 剔除仅用于内部链路控制与诊断的标记，避免泄漏到客户端错误报文
pub fn strip_internal_markers(error_text: &str) -> String {
    crate::proxy::pipeline::terminal::strip_markers(error_text)
}

/// [NEW] 错误日志脱敏：抹除报错信息中的 access_token, proxy_url 等敏感凭证
pub fn sanitize_error_for_log(error_text: &str) -> String {
    // 抹除常见敏感 key 的值
    let re = regex::Regex::new(r#"(?i)(access_token|refresh_token|id_token|authorization|api_key|secret|password|proxy_url|http_proxy|https_proxy)\s*[:=]\s*[^"'\\\s,}\]]+"#).unwrap();
    let redacted = re.replace_all(error_text, "$1=<redacted>");

    // 抹除 Bearer token
    let re_bearer = regex::Regex::new(r#"(?i)(bearer\s+)[^"'\\\s,}\]]+"#).unwrap();
    let redacted = re_bearer.replace_all(&redacted, "$1<redacted>");

    // 限制长度防止日志炸弹 (UTF-8 字符边界安全保护)
    if redacted.len() > 1000 {
        format!(
            "{}... (truncated)",
            crate::proxy::mappers::common_utils::safe_truncate_str(&redacted, 1000)
        )
    } else {
        redacted.into_owned()
    }
}

// Cloud Code v1internal endpoints (fallback order: Daily → Sandbox → Prod)
//
// Daily 优先 —— 它是官方 IDE 原生唯一主力端点（`language_server` 的启动参数即指向它），
// 稳定支持思维链与工具调用；Sandbox 为沙箱备用容灾；Prod 端点因全流量必报 429 已被彻底剔除。
//
// [FIX Issue #3525 / PR #3526] 顺序同时是**正确性**要求，不只是可用性偏好：
// 同一账号 / 模型 / 代理下，Sandbox 对部分地区返回**终止性 400**
// `User location is not supported for the API use.`，而 `should_try_next_endpoint`
// 只对 408 / 404 / 5xx 回退 → 400 不触发回退，故 Sandbox 排首位会让已验证可用的
// Daily 永远不被尝试。Sandbox 保留为回退项、回退判定规则不变 ——
// **不对所有 400 无条件重试**。
#[allow(dead_code)]
const V1_INTERNAL_BASE_URL_PROD: &str = "https://cloudcode-pa.googleapis.com/v1internal";
const V1_INTERNAL_BASE_URL_DAILY: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";
const V1_INTERNAL_BASE_URL_SANDBOX: &str =
    "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal";

pub const V1_INTERNAL_BASE_URL_FALLBACKS: [&str; 2] = [
    V1_INTERNAL_BASE_URL_DAILY, // 优先级 1: Daily (官方 IDE 原生主力端点，毫秒级响应，稳定支持长流式与思维链)
    V1_INTERNAL_BASE_URL_SANDBOX, // 优先级 2: Sandbox (沙箱备用，极速响应，实测完美承载 100k+ 上下文，无缝容灾)
];

/// 大 body 上传的端点偏好阈值：达到该体量时，主端点冷却期间优先健康 Sandbox，
/// 避免把同一份大 body 先重传到已知故障的主端点。
const UPLOAD_HEAVY_BODY_BYTES: usize = 512 * 1024;

/// 提取端点的主机名或规范标识，使不同 API 路径（如 :loadCodeAssist、:fetchAvailableModels、v1internal）
/// 能共享底层主机的健康度状态，避免同一死端点在不同业务模块重复超时。
pub fn extract_endpoint_host(url_or_host: &str) -> &str {
    let s = if let Some(stripped) = url_or_host.strip_prefix("https://") {
        stripped
    } else if let Some(stripped) = url_or_host.strip_prefix("http://") {
        stripped
    } else {
        url_or_host
    };
    let host_part = s.split('/').next().unwrap_or(s);
    host_part.split(':').next().unwrap_or(host_part)
}

/// 判断 HTTP 状态码是否属于应当尝试下一个候选端点的临时/可重试故障。
pub fn should_try_next_endpoint(status: StatusCode) -> bool {
    UpstreamClient::should_try_next_endpoint(status)
}

/// 判断端点或主机是否为 Google 内部沙箱备用端点（含 sandbox.googleapis.com）。
/// 沙箱端点具有严格的地区准入限制（非美 IP 会返回 400 User location is not supported 或网络不可达），
/// 在端点重排时绝不能抢占主端点 (Daily)，且在发生故障时须施加更长冷却观察期，防止高频踩坑与毒化。
pub fn is_sandbox_endpoint(endpoint_or_host: &str) -> bool {
    let host = extract_endpoint_host(endpoint_or_host);
    host.contains("sandbox.googleapis.com")
}

/// 判断特定端点在特定状态码下是否可重试或回退。
/// 特别针对 Sandbox 沙箱端点：非美 IP 会返回 400 Bad Request (FAILED_PRECONDITION: User location is not supported)，
/// 此时必须标记该端点失败并快速回退到主端点。
pub fn should_try_next_endpoint_for_url(status: StatusCode, endpoint_url: &str) -> bool {
    if status == StatusCode::BAD_REQUEST {
        let host = extract_endpoint_host(endpoint_url);
        is_sandbox_endpoint(host) || host.contains("sandbox")
    } else {
        should_try_next_endpoint(status)
    }
}

/// Sandbox 遭遇 Google 内部网关锁定（ÜberProxy / Sandbox Service Lockdown）时的扩展隔离冷却（秒）。
const SANDBOX_LOCKDOWN_COOLDOWN_SECS: u64 = 1800;

#[derive(Debug, Clone, Copy)]
struct EndpointFailureEntry {
    failed_at: std::time::Instant,
    cooldown: std::time::Duration,
    lockdown: bool,
}

/// 端点健康追踪器：记录故障端点与冷却期，动态优化上游端点 Fallback 顺序，避免无状态重复踩坑。
#[derive(Debug, Clone)]
pub struct EndpointHealthTracker {
    /// 记录最近一次故障的时间戳与冷却期 (host -> EndpointFailureEntry)
    failures: Arc<DashMap<String, EndpointFailureEntry>>,
    /// 冷却观察期 (默认 30s)
    cooldown: std::time::Duration,
}

static GLOBAL_ENDPOINT_HEALTH: Lazy<EndpointHealthTracker> =
    Lazy::new(EndpointHealthTracker::default);

/// 获取全局端点健康追踪器实例（跨模块共享，包括主网关请求、项目解析 loadCodeAssist、配额查询）
pub fn get_global_endpoint_health() -> &'static EndpointHealthTracker {
    &GLOBAL_ENDPOINT_HEALTH
}

impl EndpointHealthTracker {
    pub fn new(cooldown: std::time::Duration) -> Self {
        Self {
            failures: Arc::new(DashMap::new()),
            cooldown,
        }
    }

    fn base_cooldown_for_host(&self, host: &str) -> std::time::Duration {
        if is_sandbox_endpoint(host) {
            self.cooldown.max(std::time::Duration::from_secs(300))
        } else {
            self.cooldown
        }
    }

    /// 标记端点调用失败（记录当前时间戳，以 host 聚合）
    /// 特别针对沙箱端点，施加更长的隔离冷却观察期（默认至少 300s），避免高频重试导致非美环境持续 400
    pub fn mark_failure(&self, endpoint: &str) {
        self.mark_failure_internal(endpoint, None, false);
    }

    /// 标记 Sandbox 命中 Google 内部网关锁定（ÜberProxy / Sandbox Service Lockdown），
    /// 施加更长的隔离期（1800s），避免后续请求反复回退到必死的 Sandbox 端点。
    pub fn mark_sandbox_lockdown(&self, endpoint: &str) {
        self.mark_failure_internal(
            endpoint,
            Some(std::time::Duration::from_secs(
                SANDBOX_LOCKDOWN_COOLDOWN_SECS,
            )),
            true,
        );
    }

    fn mark_failure_internal(
        &self,
        endpoint: &str,
        min_cooldown: Option<std::time::Duration>,
        lockdown: bool,
    ) {
        let host = extract_endpoint_host(endpoint);
        let now = std::time::Instant::now();
        let mut cd = self.base_cooldown_for_host(host);
        if let Some(min_cd) = min_cooldown {
            cd = cd.max(min_cd);
        }
        // 若端点已处于更长隔离期的锁定状态，普通故障标记不缩短其隔离时间
        let mut final_lockdown = lockdown;
        if let Some(existing) = self.failures.get(host) {
            if existing.lockdown && existing.failed_at.elapsed() < existing.cooldown {
                cd = cd.max(existing.cooldown);
                final_lockdown = true;
            }
        }
        self.failures.insert(
            host.to_string(),
            EndpointFailureEntry {
                failed_at: now,
                cooldown: cd,
                lockdown: final_lockdown,
            },
        );
        tracing::warn!(
            host = %host,
            endpoint = %endpoint,
            cooldown_secs = cd.as_secs(),
            lockdown = final_lockdown,
            "Marked upstream endpoint host as unhealthy (entering cooldown)"
        );
    }

    /// 检查指定端点当前是否处于 Sandbox Lockdown 隔离期
    pub fn is_in_lockdown(&self, endpoint: &str) -> bool {
        let host = extract_endpoint_host(endpoint);
        if let Some(entry) = self.failures.get(host) {
            let state = *entry.value();
            if state.failed_at.elapsed() >= state.cooldown {
                drop(entry);
                self.failures.remove(host);
                false
            } else {
                state.lockdown
            }
        } else {
            false
        }
    }

    /// 标记端点调用成功（清除故障标记，立即恢复健康）
    pub fn mark_success(&self, endpoint: &str) {
        let host = extract_endpoint_host(endpoint);
        if self.failures.remove(host).is_some() {
            tracing::info!(
                host = %host,
                endpoint = %endpoint,
                "Upstream endpoint host recovered and marked healthy"
            );
        }
    }

    /// 检查指定端点当前是否健康（无故障记录，或已超出冷却期）
    #[allow(dead_code)]
    pub fn is_healthy(&self, endpoint: &str) -> bool {
        let host = extract_endpoint_host(endpoint);
        if let Some(entry) = self.failures.get(host) {
            let state = *entry.value();
            if state.failed_at.elapsed() >= state.cooldown {
                drop(entry);
                self.failures.remove(host);
                true
            } else {
                false
            }
        } else {
            true
        }
    }

    /// 根据各端点健康状况与冷却期，动态排列优先级顺序。
    /// - 健康主端点排在最前，保持原有的相对优先级；
    /// - 处于冷却期内的主端点排在次前，按故障发生时间由远及近（优先探活恢复）；
    /// - 沙箱备用端点 (sandbox.googleapis.com) 永远排在主端点之后，绝不因主端点偶发抖动而抢占首位导致非美用户大面积 400；
    /// - 永远保留所有端点，确保在全故障极端情况下仍能兜底尝试。
    pub fn get_ordered_endpoints<'a>(&self, default_endpoints: &[&'a str]) -> Vec<&'a str> {
        self.get_ordered_endpoints_with_preference(default_endpoints, false)
    }

    /// 与 [`Self::get_ordered_endpoints`] 相同，但允许在上传重请求时优先健康 Sandbox。
    ///
    /// 默认策略刻意让冷却中的主端点先探活（避免 Sandbox 抢占导致非美用户 400）；
    /// 但对大 body 上传，主端点冷却时继续先传 Daily 会把同一份 body 再传一遍。
    /// `prefer_healthy_sandbox=true` 时顺序变为：健康主端点 → 健康 Sandbox → 不健康主端点 → 不健康 Sandbox。
    pub fn get_ordered_endpoints_with_preference<'a>(
        &self,
        default_endpoints: &[&'a str],
        prefer_healthy_sandbox: bool,
    ) -> Vec<&'a str> {
        let mut healthy_primary = Vec::new();
        let mut unhealthy_primary = Vec::new();
        let mut healthy_sandbox = Vec::new();
        let mut unhealthy_sandbox = Vec::new();

        for &ep in default_endpoints {
            let host = extract_endpoint_host(ep);
            let is_sandbox = is_sandbox_endpoint(host);

            let mut fail_time = None;
            if let Some(entry) = self.failures.get(host) {
                let state = *entry.value();
                if state.failed_at.elapsed() >= state.cooldown {
                    drop(entry);
                    self.failures.remove(host);
                } else {
                    fail_time = Some(state.failed_at);
                }
            }

            match (is_sandbox, fail_time) {
                (false, None) => healthy_primary.push(ep),
                (false, Some(t)) => unhealthy_primary.push((ep, t)),
                (true, None) => healthy_sandbox.push(ep),
                (true, Some(t)) => unhealthy_sandbox.push((ep, t)),
            }
        }

        // 不健康的端点：按照失败时间从早到晚排序（先失败的更早尝试探活）
        unhealthy_primary.sort_by_key(|&(_, time)| time);
        unhealthy_sandbox.sort_by_key(|&(_, time)| time);

        let mut result = healthy_primary;
        if prefer_healthy_sandbox {
            result.extend(healthy_sandbox);
            for (ep, _) in unhealthy_primary {
                result.push(ep);
            }
        } else {
            for (ep, _) in unhealthy_primary {
                result.push(ep);
            }
            result.extend(healthy_sandbox);
        }
        for (ep, _) in unhealthy_sandbox {
            result.push(ep);
        }

        result
    }
}

impl Default for EndpointHealthTracker {
    fn default() -> Self {
        Self::new(std::time::Duration::from_secs(30))
    }
}

/// Default number of independent HTTP/2 client shards per upstream route.
///
/// Because `rquest` with `Emulation::Chrome123` negotiates HTTP/2, hyper2
/// multiplexes every concurrent request inside a single `Client` onto one TCP
/// connection per host (`pool_max_idle_per_host` only expands HTTP/1.1 pools).
/// Under concurrent multi-agent load over high-RTT or proxied links, all
/// requests then contend on a single TCP congestion window. Sharding into a
/// small pool of independent `Client` instances with least-in-flight selection
/// keeps sequential traffic pinned to shard 0 (preserving warm connections
/// inside the 15s `pool_idle_timeout`) while spilling concurrent bursts across
/// independent TCP/HTTP2 connections.
///
/// `ANTIGRAVITY_UPSTREAM_CLIENT_SHARDS` (clamped to `1..=16`) overrides this
/// default, but is read **once** at [`UpstreamClient::new`] construction and
/// cached in `shard_count`; it is **not** hot-reloadable via
/// [`UpstreamClient::rebuild_default_client`] or [`UpstreamClient::clear_client_cache`]
/// (a process restart is required for changes to take effect).
pub const DEFAULT_HTTP2_CLIENT_SHARDS: usize = 4;
const MIN_HTTP2_CLIENT_SHARDS: usize = 1;
const MAX_HTTP2_CLIENT_SHARDS: usize = 16;

fn parse_http2_client_shards(raw: Option<&str>) -> usize {
    raw.and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(MIN_HTTP2_CLIENT_SHARDS, MAX_HTTP2_CLIENT_SHARDS))
        .unwrap_or(DEFAULT_HTTP2_CLIENT_SHARDS)
}

/// Read `ANTIGRAVITY_UPSTREAM_CLIENT_SHARDS` once at [`UpstreamClient::new`]
/// construction (not hot-reloadable; restart required to apply env changes).
fn configured_http2_client_shards() -> usize {
    parse_http2_client_shards(
        std::env::var("ANTIGRAVITY_UPSTREAM_CLIENT_SHARDS")
            .ok()
            .as_deref(),
    )
}

struct ClientShard {
    client: Client,
    /// Active lease occupancy / load counter with intentional dual semantics
    /// (behavior contract — do NOT "simplify" to a single mode):
    ///
    /// - **Fast path** ([`ShardedClientPool::acquire`]): treated as a binary
    ///   busy flag via `compare_exchange(0, 1)`, atomically claiming the
    ///   lowest-index idle shard (`0 -> 1`).
    /// - **Slow path** ([`ShardedClientPool::acquire`] when every shard is
    ///   non-zero): treated as an in-flight load counter (`load` to find the
    ///   minimum + `fetch_add(1)`), paired with `fetch_sub(1)` in
    ///   [`ClientLease::drop`].
    ///
    /// Simplifying to pure boolean flags breaks least-loaded tie-breaking when
    /// concurrency exceeds `shard_count`; simplifying to unconditional
    /// `fetch_add` / load-scanning loses the lock-free idle-shard claim on
    /// bursts and can skew concurrent callers onto the same shard under race.
    in_flight: AtomicUsize,
}

/// RAII lease for one shard inside a [`ShardedClientPool`].
///
/// Automatically decrements the shard's `in_flight` count on drop, including
/// early returns, timeouts, cancellations, and panics.
pub struct ClientLease {
    shard: Arc<ClientShard>,
    #[cfg(test)]
    shard_index: usize,
}

impl ClientLease {
    #[cfg(test)]
    pub(crate) fn shard_index(&self) -> usize {
        self.shard_index
    }
}

impl Deref for ClientLease {
    type Target = Client;

    fn deref(&self) -> &Self::Target {
        &self.shard.client
    }
}

impl Drop for ClientLease {
    fn drop(&mut self) {
        self.shard.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ShardedClientPool {
    shards: Vec<Arc<ClientShard>>,
}

impl ShardedClientPool {
    fn from_clients(clients: Vec<Client>) -> Self {
        debug_assert!(
            !clients.is_empty(),
            "ShardedClientPool requires at least one client"
        );
        let shards = if clients.is_empty() {
            vec![Arc::new(ClientShard {
                client: Client::new(),
                in_flight: AtomicUsize::new(0),
            })]
        } else {
            clients
                .into_iter()
                .map(|client| {
                    Arc::new(ClientShard {
                        client,
                        in_flight: AtomicUsize::new(0),
                    })
                })
                .collect()
        };
        Self { shards }
    }

    fn build_with<F>(shard_count: usize, mut build_one: F) -> Result<Self, rquest::Error>
    where
        F: FnMut() -> Result<Client, rquest::Error>,
    {
        let count = shard_count.clamp(MIN_HTTP2_CLIENT_SHARDS, MAX_HTTP2_CLIENT_SHARDS);
        let mut clients = Vec::with_capacity(count);
        for _ in 0..count {
            clients.push(build_one()?);
        }
        Ok(Self::from_clients(clients))
    }

    /// Select the shard with the fewest active requests (lowest index on tie).
    ///
    /// Lowest-index tie-breaking keeps single-stream / sequential callers on
    /// shard 0 so its connection stays warm within `pool_idle_timeout` (15s),
    /// while concurrent callers spill onto shards 1..N without contending on
    /// one TCP socket.
    ///
    /// Relies on [`ClientShard::in_flight`]'s dual-semantics contract:
    /// `compare_exchange(0, 1)` claims idle shards as a binary flag on the fast
    /// path, whereas overflow callers treat `in_flight` as an additive counter.
    #[cfg_attr(not(test), allow(clippy::unused_enumerate_index))]
    fn acquire(&self) -> ClientLease {
        // Fast path: atomically claim the first idle shard (0 -> 1) so
        // simultaneous burst callers spread cleanly across distinct shards.
        for (_idx, shard) in self.shards.iter().enumerate() {
            if shard
                .in_flight
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return ClientLease {
                    shard: Arc::clone(shard),
                    #[cfg(test)]
                    shard_index: _idx,
                };
            }
        }

        // All shards busy: pick the least-loaded shard (lowest index on tie).
        let mut best_idx = 0;
        let mut best_load = usize::MAX;
        for (idx, shard) in self.shards.iter().enumerate() {
            let load = shard.in_flight.load(Ordering::Acquire);
            if load < best_load {
                best_idx = idx;
                best_load = load;
            }
        }
        let shard = Arc::clone(&self.shards[best_idx]);
        shard.in_flight.fetch_add(1, Ordering::AcqRel);
        ClientLease {
            shard,
            #[cfg(test)]
            shard_index: best_idx,
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.shards.len()
    }

    #[cfg(test)]
    fn in_flight_counts(&self) -> Vec<usize> {
        self.shards
            .iter()
            .map(|s| s.in_flight.load(Ordering::Acquire))
            .collect()
    }
}

/// Upper bound on cached per-account upstream HTTP/2 client pools.
const MAX_UPSTREAM_CLIENT_CACHE_ENTRIES: usize = 256;

/// Cache identity for an isolated upstream HTTP/2 client pool.
///
/// Keying by `account_scope` ensures different Google accounts never multiplex
/// onto the same TCP/TLS/HTTP2 socket or share TLS session tickets even when
/// sharing a proxy node or direct egress.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientCacheKey {
    account_scope: String,
    proxy_id: Option<String>,
    skip_tls_verify: bool,
}

pub struct UpstreamClient {
    default_client: RwLock<Arc<ShardedClientPool>>,
    default_proxy_config: RwLock<Option<crate::proxy::config::UpstreamProxyConfig>>,
    proxy_pool: Option<Arc<crate::proxy::proxy_pool::ProxyPoolManager>>,
    client_cache: DashMap<ClientCacheKey, Arc<ShardedClientPool>>,
    /// Fixed at construction from `ANTIGRAVITY_UPSTREAM_CLIENT_SHARDS` (not hot-reloadable; restart required).
    shard_count: usize,
    user_agent_override: RwLock<Option<String>>,
    endpoint_health: EndpointHealthTracker,
}

impl UpstreamClient {
    pub fn new(
        proxy_config: Option<crate::proxy::config::UpstreamProxyConfig>,
        proxy_pool: Option<Arc<crate::proxy::proxy_pool::ProxyPoolManager>>,
    ) -> Self {
        Self::new_with_shards(proxy_config, proxy_pool, configured_http2_client_shards())
    }

    fn new_with_shards(
        proxy_config: Option<crate::proxy::config::UpstreamProxyConfig>,
        proxy_pool: Option<Arc<crate::proxy::proxy_pool::ProxyPoolManager>>,
        shard_count: usize,
    ) -> Self {
        let shard_count = shard_count.clamp(MIN_HTTP2_CLIENT_SHARDS, MAX_HTTP2_CLIENT_SHARDS);
        let default_client = match Self::build_client_pool_internal(
            proxy_config.clone(),
            shard_count,
        ) {
            Ok(pool) => pool,
            Err(err_with_proxy) => {
                tracing::error!(
                    error = %err_with_proxy,
                    "Failed to create default HTTP client pool with configured upstream proxy; retrying without proxy"
                );
                match Self::build_client_pool_internal(None, shard_count) {
                    Ok(pool) => pool,
                    Err(err_without_proxy) => {
                        tracing::error!(
                            error = %err_without_proxy,
                            "Failed to create default HTTP client pool without proxy; falling back to bare client"
                        );
                        Arc::new(ShardedClientPool::from_clients(vec![Client::new()]))
                    }
                }
            }
        };

        Self {
            default_client: RwLock::new(default_client),
            default_proxy_config: RwLock::new(proxy_config),
            proxy_pool,
            client_cache: DashMap::new(),
            shard_count,
            user_agent_override: RwLock::new(None),
            endpoint_health: get_global_endpoint_health().clone(),
        }
    }

    /// [HOT-RELOAD] Rebuild the default HTTP client pool using the supplied upstream
    /// proxy config. Called from `update_proxy` so changes to the upstream proxy
    /// take effect without restarting the app.
    pub async fn rebuild_default_client(
        &self,
        proxy_config: Option<crate::proxy::config::UpstreamProxyConfig>,
    ) {
        let new_pool = match Self::build_client_pool_internal(
            proxy_config.clone(),
            self.shard_count,
        ) {
            Ok(pool) => pool,
            Err(err_with_proxy) => {
                tracing::error!(
                    error = %err_with_proxy,
                    "Hot-reload: failed to rebuild default HTTP client pool with configured upstream proxy; retrying without proxy"
                );
                match Self::build_client_pool_internal(None, self.shard_count) {
                    Ok(pool) => pool,
                    Err(err_without_proxy) => {
                        tracing::error!(
                            error = %err_without_proxy,
                            "Hot-reload: failed to rebuild default HTTP client pool without proxy; keeping previous client"
                        );
                        return;
                    }
                }
            }
        };
        {
            let mut proxy_guard = self.default_proxy_config.write().await;
            *proxy_guard = proxy_config;
        }
        {
            let mut guard = self.default_client.write().await;
            *guard = new_pool;
        }
        // Evict cached per-account pools built from the previous default upstream proxy.
        self.client_cache.retain(|k, _| k.proxy_id.is_some());
        tracing::info!(
            shards = self.shard_count,
            "UpstreamClient default_client rebuilt (upstream proxy hot-reloaded)"
        );
    }

    /// [HOT-RELOAD] Drop all per-proxy cached client pools. Call after the pool
    /// configuration changes (proxy URL/credentials edited, proxy removed,
    /// bindings changed) so the next request rebuilds with fresh settings.
    pub fn clear_client_cache(&self) {
        let size = self.client_cache.len();
        self.client_cache.clear();
        if size > 0 {
            tracing::info!(
                "UpstreamClient cleared {} cached per-proxy client pools",
                size
            );
        }
    }

    /// Base client builder configured with common connection pool, timeouts, and adaptive HTTP/2 keep-alive
    fn base_client_builder() -> rquest::ClientBuilder {
        // [Fixes #3763 / #4044] 连接期看门狗与 HTTP/2 保活开关在客户端构建时读取快照，
        // 修改后随 UpstreamClient 热重建或重启服务生效。
        const UPSTREAM_HTTP2_KEEPALIVE_INTERVAL_SECS: u64 = 15;
        // 与请求总超时 7200s 对齐：在 hyper2 1.5.5 状态机中，收到 PING ACK 会立即清零计时并按 15s 继续保活，
        // 而静默丢弃 PING 的线路会保持单个未决 PING 且不会在 75s 处自杀强断活跃长流（由 15s pool_idle_timeout 回收空闲连接）。
        const UPSTREAM_HTTP2_KEEPALIVE_TIMEOUT_SECS: u64 = 7200;

        let timeout_cfg = crate::proxy::get_upload_timeout_config();
        let connect_secs = timeout_cfg.connect_secs.clamp(3, 120);
        let mut builder = Client::builder()
            .emulation(rquest_util::Emulation::Chrome123)
            // Connection settings (优化连接复用，减少建立开销)
            // [FIX #3763] 建连仅涉及 TCP/TLS 握手，默认 10s，兼顾跨国网络抖动与快速识别死端点
            .connect_timeout(Duration::from_secs(connect_secs))
            .pool_max_idle_per_host(10) // 每主机最多 10 个空闲连接 (防止过多闲置连接被上游服务端静默掐断)
            // [FIX] 空闲连接收紧至 15s，避免 GFE 在 20~30s 静默掐断空闲 TCP 后客户端复用死连接引发 error reading a body from connection
            .pool_idle_timeout(Duration::from_secs(15));

        if timeout_cfg.http2_keepalive_enabled {
            // [FIX #4044] 自适应无自杀 HTTP/2 保活：
            // 1. 长思考静默期仅依赖 TCP 保活无法刷新代理侧应用层空闲计时器，需定期发送 HTTP/2 PING；
            // 2. 在 hyper2 1.5.5 下需启用 keep_alive_while_idle(true) 才能稳定触发 PING，同时依赖上方的 15s 空闲回收避免池内闲置连接长期发送探测；
            // 3. 将 keep_alive_timeout 对齐请求总超时 (7200s) 而非 60s，避免在静默丢弃 PING ACK 的线路上于 75s 主动掐死活跃流；
            // 4. 可通过 upload_timeouts.http2_keepalive_enabled 或环境变量 ABV_HTTP2_KEEPALIVE=0 关闭作为逃生开关。
            builder = builder.http2(|mut h2| {
                h2.keep_alive_interval(Duration::from_secs(UPSTREAM_HTTP2_KEEPALIVE_INTERVAL_SECS))
                    .keep_alive_timeout(Duration::from_secs(UPSTREAM_HTTP2_KEEPALIVE_TIMEOUT_SECS))
                    .keep_alive_while_idle(true);
            });
        }

        let builder = builder
            .tcp_keepalive(Duration::from_secs(30))
            .timeout(Duration::from_secs(7200));

        Self::apply_default_user_agent(builder)
    }

    /// Internal helper to build a sharded client pool with optional upstream proxy config
    fn build_client_pool_internal(
        proxy_config: Option<crate::proxy::config::UpstreamProxyConfig>,
        shard_count: usize,
    ) -> Result<Arc<ShardedClientPool>, rquest::Error> {
        let mut resolved_proxy: Option<rquest::Proxy> = None;

        if let Some(url) =
            crate::proxy::system_proxy::resolve_effective_upstream_proxy_url(proxy_config.as_ref())
        {
            if let Ok(proxy) = rquest::Proxy::all(&url) {
                let redacted = crate::proxy::proxy_pool::ProxyPoolManager::redact_proxy_url(&url);
                tracing::info!(
                    shards = shard_count,
                    "UpstreamClient enabled proxy: {}",
                    redacted
                );
                resolved_proxy = Some(proxy);
            }
        }

        let pool = ShardedClientPool::build_with(shard_count, || {
            let mut builder = Self::base_client_builder();
            if let Some(proxy) = resolved_proxy.as_ref() {
                builder = builder.proxy(proxy.clone());
            }
            builder.build()
        })?;
        Ok(Arc::new(pool))
    }

    #[cfg(test)]
    fn build_client_internal(
        proxy_config: Option<crate::proxy::config::UpstreamProxyConfig>,
    ) -> Result<Client, rquest::Error> {
        let pool = Self::build_client_pool_internal(proxy_config, 1)?;
        Ok(pool.acquire().shard.client.clone())
    }

    /// Build a sharded client pool with a specific proxy (from ProxyPool)
    fn build_client_pool_with_proxy(
        &self,
        proxy: rquest::Proxy,
        skip_tls_verify: bool,
    ) -> Result<Arc<ShardedClientPool>, rquest::Error> {
        let pool = ShardedClientPool::build_with(self.shard_count, || {
            Self::base_client_builder()
                .proxy(proxy.clone())
                .cert_verification(!skip_tls_verify)
                .build()
        })?;
        Ok(Arc::new(pool))
    }

    fn apply_default_user_agent(builder: rquest::ClientBuilder) -> rquest::ClientBuilder {
        let ua = crate::constants::current_egress_user_agent();
        if header::HeaderValue::from_str(&ua).is_ok() {
            builder.user_agent(ua.as_str())
        } else {
            tracing::warn!(
                user_agent = %ua,
                "Invalid default User-Agent value, using fallback"
            );
            builder.user_agent("antigravity")
        }
    }

    /// Set dynamic User-Agent override
    pub async fn set_user_agent_override(&self, ua: Option<String>) {
        let mut lock = self.user_agent_override.write().await;
        *lock = ua;
        tracing::debug!("UpstreamClient User-Agent override updated: {:?}", lock);
    }

    /// Get current raw User-Agent override string if set
    pub async fn get_user_agent_override(&self) -> Option<String> {
        self.user_agent_override.read().await.clone()
    }

    /// Get current User-Agent (sanitized with safety floor >= 4.3.0)
    pub async fn get_user_agent(&self) -> String {
        let ua_override = self.user_agent_override.read().await;
        match ua_override.as_ref() {
            Some(ua) => crate::constants::sanitize_egress_user_agent(ua),
            None => crate::constants::current_egress_user_agent(),
        }
    }

    fn evict_client_cache_if_full(&self) {
        if self.client_cache.len() < MAX_UPSTREAM_CLIENT_CACHE_ENTRIES {
            return;
        }
        let to_remove = self
            .client_cache
            .len()
            .saturating_sub(MAX_UPSTREAM_CLIENT_CACHE_ENTRIES * 4 / 5)
            .max(1);
        let keys: Vec<ClientCacheKey> = self
            .client_cache
            .iter()
            .take(to_remove)
            .map(|entry| entry.key().clone())
            .collect();
        for key in keys {
            self.client_cache.remove(&key);
        }
    }

    /// Acquire a least-in-flight HTTP/2 client shard lease for a specific account
    /// and optional active proxy-pool in-flight guard (fallible: respects proxy
    /// pool strict mode).
    ///
    /// Hold the returned [`ClientLease`] across the upstream call so concurrent
    /// requests spread across independent TCP/HTTP2 connections.
    pub async fn try_acquire_client_lease(
        &self,
        account_id: Option<&str>,
    ) -> Result<
        (
            ClientLease,
            Option<Arc<crate::proxy::proxy_pool::ProxyInFlightGuard>>,
        ),
        String,
    > {
        let normalized_account = account_id.map(str::trim).filter(|s| !s.is_empty());

        if let Some(pool) = &self.proxy_pool {
            let strict = pool.is_strict_mode().await;
            if let Some(acc_id) = normalized_account {
                // Try to get per-account proxy
                match pool.get_proxy_for_account(acc_id).await {
                    Ok(Some(proxy_cfg)) => {
                        let in_flight_guard = proxy_cfg.in_flight_guard.clone();
                        let cache_key = ClientCacheKey {
                            account_scope: acc_id.to_string(),
                            proxy_id: Some(proxy_cfg.entry_id.clone()),
                            skip_tls_verify: proxy_cfg.skip_tls_verify,
                        };
                        // Check cache
                        if let Some(sharded) = self.client_cache.get(&cache_key) {
                            return Ok((sharded.acquire(), in_flight_guard));
                        }
                        // Build new per-account isolated sharded pool and cache it atomically
                        let entry_id = proxy_cfg.entry_id.clone();
                        let skip_tls_verify = proxy_cfg.skip_tls_verify;
                        match self.build_client_pool_with_proxy(proxy_cfg.proxy, skip_tls_verify) {
                            Ok(sharded) => {
                                self.evict_client_cache_if_full();
                                let entry =
                                    self.client_cache.entry(cache_key).or_insert_with(|| {
                                        tracing::info!(
                                            shards = self.shard_count,
                                            "Using isolated ProxyPool proxy ID: {} for account: {}",
                                            entry_id,
                                            acc_id
                                        );
                                        Arc::clone(&sharded)
                                    });
                                return Ok((entry.value().acquire(), in_flight_guard));
                            }
                            Err(e) => {
                                if strict {
                                    return Err(format!(
                                        "[Strict Proxy] 构建账号 {} 代理 {} 客户端失败: {}",
                                        acc_id, entry_id, e
                                    ));
                                }
                                tracing::error!(
                                    "Failed to build client pool for proxy {}: {}, falling back to default",
                                    entry_id,
                                    e
                                );
                            }
                        }
                    }
                    Ok(None) => {
                        if strict {
                            return Err(format!(
                                "[Strict Proxy] 严格代理模式已开启，但账号 {} 未解析到可用代理节点，已禁止回退直连/默认出口",
                                acc_id
                            ));
                        }
                        // No proxy found or required for this account, use per-account default pool
                    }
                    Err(e) => {
                        if strict {
                            return Err(e);
                        }
                        tracing::error!(
                            "Error getting proxy for account {}: {}, falling back to default",
                            acc_id,
                            e
                        );
                    }
                }
            }
        }

        // Per-account isolated pool even when sharing direct egress or a global upstream proxy,
        // preventing distinct Bearer tokens from multiplexing onto the same HTTP/2 TLS socket.
        if let Some(acc_id) = normalized_account {
            let cache_key = ClientCacheKey {
                account_scope: acc_id.to_string(),
                proxy_id: None,
                skip_tls_verify: false,
            };
            if let Some(sharded) = self.client_cache.get(&cache_key) {
                return Ok((sharded.acquire(), None));
            }
            let proxy_cfg = self.default_proxy_config.read().await.clone();
            match Self::build_client_pool_internal(proxy_cfg, self.shard_count) {
                Ok(sharded) => {
                    self.evict_client_cache_if_full();
                    let entry = self
                        .client_cache
                        .entry(cache_key)
                        .or_insert_with(|| Arc::clone(&sharded));
                    return Ok((entry.value().acquire(), None));
                }
                Err(e) => {
                    tracing::error!(
                        account = acc_id,
                        error = %e,
                        "Failed to build isolated default client pool for account; falling back to shared default pool"
                    );
                }
            }
        }

        // Fallback to default sharded pool (generic/unscoped requests)
        let default_pool = Arc::clone(&*self.default_client.read().await);
        Ok((default_pool.acquire(), None))
    }

    /// Get client for a specific account and optional active proxy-pool in-flight guard
    /// (fallible: respects proxy pool strict mode).
    ///
    /// Prefer [`Self::try_acquire_client_lease`] for in-flight upstream requests so
    /// least-in-flight sharding tracks active load until the call completes.
    pub async fn try_acquire_client(
        &self,
        account_id: Option<&str>,
    ) -> Result<
        (
            Client,
            Option<Arc<crate::proxy::proxy_pool::ProxyInFlightGuard>>,
        ),
        String,
    > {
        self.try_acquire_client_lease(account_id)
            .await
            .map(|(lease, guard)| (lease.shard.client.clone(), guard))
    }

    /// Get client for a specific account (fallible: respects proxy pool strict mode)
    pub async fn try_get_client(&self, account_id: Option<&str>) -> Result<Client, String> {
        self.try_acquire_client(account_id)
            .await
            .map(|(client, _)| client)
    }

    /// Get client for a specific account (or default if no proxy bound) along with
    /// any active proxy-pool in-flight connection guard.
    pub async fn acquire_client(
        &self,
        account_id: Option<&str>,
    ) -> (
        Client,
        Option<Arc<crate::proxy::proxy_pool::ProxyInFlightGuard>>,
    ) {
        match self.try_acquire_client(account_id).await {
            Ok(acquired) => acquired,
            Err(e) => {
                tracing::error!(
                    "[Strict Proxy] Fallback triggered on infallible get_client({:?}): {}",
                    account_id,
                    e
                );
                let default_pool = Arc::clone(&*self.default_client.read().await);
                (default_pool.acquire().shard.client.clone(), None)
            }
        }
    }

    /// Get client for a specific account (or default if no proxy bound)
    pub async fn get_client(&self, account_id: Option<&str>) -> Client {
        self.acquire_client(account_id).await.0
    }

    /// Build v1internal URL
    fn build_url(base_url: &str, method: &str, query_string: Option<&str>) -> String {
        if let Some(qs) = query_string {
            format!("{}:{}?{}", base_url, method, qs)
        } else {
            format!("{}:{}", base_url, method)
        }
    }

    /// Determine if we should try next endpoint (fallback logic)
    pub fn should_try_next_endpoint(status: StatusCode) -> bool {
        status == StatusCode::REQUEST_TIMEOUT
            || status == StatusCode::NOT_FOUND
            || status.is_server_error()
    }

    /// Determine if we should try next endpoint considering endpoint-specific characteristics.
    /// Specifically: Sandbox cluster rejects non-US IPs with 400 Bad Request (FAILED_PRECONDITION).
    /// When this occurs on a sandbox endpoint, we must rotate to Prod instead of returning 400 to the client.
    pub fn should_try_next_endpoint_for_url(status: StatusCode, endpoint_url: &str) -> bool {
        should_try_next_endpoint_for_url(status, endpoint_url)
    }

    /// 判定上游错误是否为模型算力/集群容量耗尽 (MODEL_CAPACITY_EXHAUSTED / 503 / 504)
    pub fn is_model_capacity_exhausted(status: StatusCode, error_body: &str) -> bool {
        (status == StatusCode::SERVICE_UNAVAILABLE || status == StatusCode::GATEWAY_TIMEOUT)
            && (error_body.contains("MODEL_CAPACITY_EXHAUSTED")
                || error_body.contains("No capacity available for model"))
    }

    /// 依据“请求体大小 ÷ 上传带宽 × (1 + 额外等待系数)”估算上传阶段最大等待时间（秒）
    ///
    /// 预算语义：`min_upload_mbps` 是用户声明的**最低**上行带宽，据此算出的是“传完这份 body
    /// 最慢要多久”的上界；被动实测样本（EWMA）只允许在上界之外继续放宽，绝不允许收紧：
    /// - `record()` 记的是“交给传输层”的字节，小请求体会被 socket/TLS 缓冲瞬间吞掉，样本显著虚高；
    /// - EWMA 是跨账号 / 代理 / 端点的进程级全局值，快链路的一次样本会替慢链路缩短预算。
    ///
    /// 用虚高样本收紧预算，等于把仍在稳定上传的大包掐死在半途：现场 8.77MB 图片请求被估成 15s，
    /// 实测仅 437KB/s（需要 20s+），于是在 6.55MB 处被中断，并误报为上游网络 504。
    pub fn calculate_upload_budget_secs(
        body_len: usize,
        cfg: &crate::proxy::config::UploadTimeoutConfig,
        observed_bps: Option<u64>,
    ) -> (u64, UploadBudgetSource) {
        // Mbps（十进制）→ B/s：1 Mbps = 1_000_000 bit/s ÷ 8 = 125_000 B/s
        let floor_bps = ((cfg.min_upload_mbps.max(0.1)) * 125_000.0).round() as u64;
        let floor_bps = floor_bps.max(1);
        // 实测比声明下限还慢 → 声明值不可信，按实测放宽；实测更快 → 声明值仍是更慢一侧，永不收紧
        let (effective_bps, source) = match observed_bps.filter(|bps| *bps > 0) {
            Some(bps) if bps < floor_bps => (bps, UploadBudgetSource::AdaptiveObserved),
            _ => (floor_bps, UploadBudgetSource::AdaptiveSize),
        };

        // 最大等待时间 = 请求体大小 ÷ 上传带宽 × (1 + 额外等待系数)
        let transfer_secs = (body_len as f64) / (effective_bps as f64);
        let wait_secs = transfer_secs * (1.0 + cfg.extra_wait_ratio.max(0.0));
        let min_floor = if body_len >= crate::proxy::pipeline::budget::REPLAY_GUARD_BODY_BYTES {
            15
        } else {
            5
        };
        let budget = (wait_secs.ceil() as u64).max(min_floor);
        (budget, source)
    }

    /// 计算「统一首字延迟（TTFT）」预算（秒）
    ///
    /// 语义：上传完成 → 首个上游字节（响应头与首个 chunk 同源，TTFB≡TTFT）。
    /// - 基准 = max(用户设置的首字响应宽限, 按 token 规模的 prefill 自适应下限)
    /// - 叠加媒体增量：常规 +0 / 图片 +45 / 视频 +60 / 辅助 -30
    /// - 备用端点增量减半，避免一个慢端点吃掉整条请求的预算
    /// - 旧配置 `header_wait_secs` 已废弃：不再作为下限参与预算（统一 TTFT 为唯一来源）
    pub fn calculate_first_byte_wait_secs(
        media_kind: PayloadMediaKind,
        attempt_idx: usize,
        _cfg: &crate::proxy::config::UploadTimeoutConfig,
        stream_cfg: &crate::proxy::config::StreamTimeoutConfig,
        body_len: usize,
        is_capacity_exhausted: bool,
    ) -> u64 {
        // 容量枯竭时统一收敛至 15s 快速探活，尽快把轮换机会留给健康账号
        if is_capacity_exhausted {
            return 15;
        }

        let (base_cap, ceiling_cap) = crate::proxy::pipeline::budget::effective_first_byte_caps_for(
            stream_cfg,
            crate::proxy::pipeline::budget::env_gateway_request_budget_secs(),
        );
        let estimated_tokens = crate::proxy::pipeline::budget::estimated_tokens()
            .unwrap_or_else(|| estimate_payload_tokens(body_len));
        let base = stream_cfg
            .initial_ttft_secs
            .max(adaptive_ttft_secs(estimated_tokens))
            .clamp(15, base_cap.max(15));

        let offset = media_kind.first_byte_offset_secs();
        // 次要端点增量减半（仅对“加时”方向）；负增量保持原值，
        // 否则辅助接口的备用端点会比首选端点等得更久，语义反转。
        let scaled_offset = if attempt_idx == 0 || offset <= 0 {
            offset
        } else {
            offset / 2
        };
        let value = (base as i64 + scaled_offset).clamp(15, ceiling_cap.max(15) as i64) as u64;
        value
    }

    /// 构造带进度回传的分块请求体
    ///
    /// 按 64 KiB 切块 yield，传输层只有在前一块被写入连接后才会拉取下一块，
    /// 因此 `UploadProgress` 记录的是“已被传输层消费”的字节，可用于真实的停滞检测。
    fn build_progress_body(body_bytes: Vec<u8>, progress: Arc<UploadProgress>) -> rquest::Body {
        const CHUNK_SIZE: usize = 64 * 1024;
        // 使用 Bytes 切片实现零拷贝分块（仅引用计数），避免大 body 再复制一份
        let body = bytes::Bytes::from(body_bytes);
        let stream = futures::stream::unfold(
            (body, 0usize, progress),
            |(body, offset, progress)| async move {
                if offset >= body.len() {
                    return None;
                }
                let end = (offset + CHUNK_SIZE).min(body.len());
                let chunk = body.slice(offset..end);
                // 只有传输层拉取下一块时才记账，从而真实反映背压与网络进展
                progress.record(chunk.len());
                Some((Ok::<_, std::io::Error>(chunk), (body, end, progress)))
            },
        );
        rquest::Body::wrap_stream(stream)
    }

    /// 分阶段主管道：上传阶段看「进展 + 体积/速度预算」，上传完成后进入「统一首字延迟」
    ///
    /// 返回的 `SendStage` 用于外部区分是“上传被截断”还是“已发完在等首字节”，
    /// 以避免把上传中断误报成远端已确认失败，并支撑大体积请求的重传放大抑制。
    #[allow(clippy::too_many_arguments)]
    async fn send_with_phased_budget(
        req_builder: rquest::RequestBuilder,
        progress: Arc<UploadProgress>,
        body_len: usize,
        upload_budget: Duration,
        stall_timeout: Duration,
        first_byte_wait: Duration,
        hard_deadline: std::time::Instant,
    ) -> PhasedSendOutcome {
        use tokio::time::MissedTickBehavior;

        let send_future = req_builder.send();
        tokio::pin!(send_future);

        let attempt_start = std::time::Instant::now();
        let mut upload_done_at: Option<std::time::Instant> = None;

        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticker.tick().await; // 消费 interval 的首个立即 tick

        let mut slow_reported = false;
        // 软上传预算只用于观测/提示：有进展时不再作为硬终止条件。
        let mut soft_budget_extended = false;
        loop {
            tokio::select! {
                biased;
                res = &mut send_future => {
                    let (sent, finished, _) = progress.snapshot();
                    let upload_elapsed = upload_done_at.map(|t| t.duration_since(attempt_start));
                    if finished {
                        let elapsed = upload_elapsed.unwrap_or_else(|| attempt_start.elapsed());
                        if let Some(bps) = progress.completed_throughput_bps(elapsed) {
                            observe_upload_throughput(bps);
                        }
                    }
                    let stage = match res {
                        Ok(_) => SendStage::Completed,
                        Err(_) if finished => SendStage::AwaitFirstByte,
                        Err(_) => SendStage::Upload,
                    };
                    if let Err(ref err) = res {
                        tracing::debug!(
                            stage = stage.as_str(),
                            bytes_sent = sent,
                            error = %err,
                            "Phased upstream send failed"
                        );
                    }
                    return PhasedSendOutcome {
                        result: res.map_err(|e| e.to_string()),
                        stage,
                        bytes_sent: sent,
                        upload_elapsed,
                        budget_exhausted: false,
                    };
                }
                _ = ticker.tick() => {
                    let now = std::time::Instant::now();
                    let (sent, finished, idle) = progress.snapshot();

                    if finished && upload_done_at.is_none() {
                        upload_done_at = Some(now);
                    }

                    // 慢请求实时留痕：单次上游尝试一旦越过阈值就立即打一条，
                    // 不必等请求结束（挂死 150s 的请求也能在 25s 时就被看到）。
                    if !slow_reported {
                        let threshold = crate::proxy::stage_trace::slow_threshold_ms();
                        if threshold > 0 && attempt_start.elapsed().as_millis() >= threshold {
                            slow_reported = true;
                            crate::proxy::stage_trace::StageTrace::notice_current(
                                "upstream_slow",
                                format!(
                                    "elapsed={:.1}s phase={} sent={}/{} upload_budget={}s first_byte_budget={}s",
                                    attempt_start.elapsed().as_secs_f64(),
                                    if upload_done_at.is_some() {
                                        "await_first_byte"
                                    } else {
                                        "upload"
                                    },
                                    sent,
                                    body_len,
                                    upload_budget.as_secs(),
                                    first_byte_wait.as_secs()
                                ),
                            );
                        }
                    }

                    // 1. 首字节等待阶段（上传已结束；响应头与首个 chunk 同源）
                    if let Some(done_at) = upload_done_at {
                        if now.duration_since(done_at) >= first_byte_wait {
                            let upload_elapsed = Some(done_at.duration_since(attempt_start));
                            return PhasedSendOutcome {
                                result: Err(format!(
                                    "First byte budget exhausted after {}s (upload completed: {}s, {} bytes, stage=await_first_byte)",
                                    first_byte_wait.as_secs(),
                                    upload_elapsed.map(|d| d.as_secs_f64()).unwrap_or_default(),
                                    sent
                                )),
                                stage: SendStage::AwaitFirstByte,
                                bytes_sent: sent,
                                upload_elapsed,
                                budget_exhausted: true,
                            };
                        }
                    } else {
                        // 2. 上传阶段：进展驱动。
                        //    - 只有连续 stall_timeout 无任何进展才终止（UploadStalled）；
                        //    - upload_budget 仅作为软预算/观测阈值：有进展时只记录一次扩展事件，
                        //      不再按固定 5~18s 硬切断，避免把 5~30KB/s 的慢流误杀；
                        //    - 真正的硬上限由 hard_deadline（全局请求预算）兜底。
                        if idle >= stall_timeout {
                            // 失败/中止的上传同样是有效慢速样本；只在成功上传后采样会让
                            // EWMA 永远停留在旧的高速值。
                            if let Some(elapsed) = progress.elapsed_since_first_byte() {
                                if let Some(bps) = progress.completed_throughput_bps(elapsed) {
                                    observe_upload_throughput(bps);
                                }
                            }
                            let soft_exceeded = progress
                                .elapsed_since_first_byte()
                                .map(|elapsed| elapsed >= upload_budget)
                                .unwrap_or(false);
                            return PhasedSendOutcome {
                                result: Err(format!(
                                    "Upload stalled: no progress for {}s (sent {}/{} bytes, upload_budget={}s, soft_budget_exceeded={})",
                                    idle.as_secs(),
                                    sent,
                                    body_len,
                                    upload_budget.as_secs(),
                                    soft_exceeded
                                )),
                                stage: SendStage::UploadStalled,
                                bytes_sent: sent,
                                upload_elapsed: None,
                                budget_exhausted: false,
                            };
                        }
                        if let Some(transfer_elapsed) = progress.elapsed_since_first_byte() {
                            if transfer_elapsed >= upload_budget && !soft_budget_extended {
                                soft_budget_extended = true;
                                let secs = transfer_elapsed.as_secs_f64().max(0.001);
                                let rate_kbps = (sent as f64 / secs / 1024.0) as u64;
                                crate::proxy::stage_trace::StageTrace::notice_current(
                                    "upload_budget_extended",
                                    format!(
                                        "sent={}/{} rate={}KB/s transfer_elapsed={:.1}s soft_upload_budget={}s stall_timeout={}s idle={}s (progressing; waiting for stall timeout)",
                                        sent,
                                        body_len,
                                        rate_kbps,
                                        transfer_elapsed.as_secs_f64(),
                                        upload_budget.as_secs(),
                                        stall_timeout.as_secs(),
                                        idle.as_secs()
                                    ),
                                );
                            }
                        }
                    }

                    // 3. 全链总预算硬截止（优先保障用户可感知的上限）
                    if now >= hard_deadline {
                        let upload_elapsed = upload_done_at.map(|t| t.duration_since(attempt_start));
                        if let Some(done_at) = upload_done_at {
                            let waited_secs = now.duration_since(done_at).as_secs();
                            return PhasedSendOutcome {
                                result: Err(format!(
                                    "First byte budget exhausted after {}s (upload completed: {}s, {} bytes, stage=await_first_byte)",
                                    waited_secs,
                                    upload_elapsed.map(|d| d.as_secs_f64()).unwrap_or_default(),
                                    sent
                                )),
                                stage: SendStage::AwaitFirstByte,
                                bytes_sent: sent,
                                upload_elapsed,
                                budget_exhausted: true,
                            };
                        }
                        return PhasedSendOutcome {
                            result: Err(format!(
                                "Total upstream budget exhausted (sent {}/{} bytes, stage=upload)",
                                sent,
                                body_len
                            )),
                            stage: SendStage::Upload,
                            bytes_sent: sent,
                            upload_elapsed: None,
                            budget_exhausted: true,
                        };
                    }
                }
            }
        }
    }

    /// 生成一次上游调用的分阶段超时计划（上传 / 统一首字延迟 / 端点尝试上限 / 全链总预算）
    pub fn plan_upstream_timeouts(
        media_kind: PayloadMediaKind,
        body_len: usize,
        cfg: &crate::proxy::config::UploadTimeoutConfig,
    ) -> UpstreamTimeoutPlan {
        Self::plan_upstream_timeouts_with_observed(
            media_kind,
            body_len,
            cfg,
            current_upload_throughput_bps(),
        )
    }

    /// 同 `plan_upstream_timeouts`，但显式传入被动测速样本（便于确定性与可重复验证）
    pub fn plan_upstream_timeouts_with_observed(
        media_kind: PayloadMediaKind,
        body_len: usize,
        cfg: &crate::proxy::config::UploadTimeoutConfig,
        observed_bps: Option<u64>,
    ) -> UpstreamTimeoutPlan {
        let (upload_budget_secs, budget_source) =
            Self::calculate_upload_budget_secs(body_len, cfg, observed_bps);

        // 上传重传成本只由 body 字节数决定；token 数属于 prefill/首字预算，
        // 不应把 642KB/155k tokens 的 agent 请求误判为“大 body”而禁用端点回退。
        let large_body = body_len >= cfg.large_body_threshold_bytes();
        let max_endpoints = V1_INTERNAL_BASE_URL_FALLBACKS.len();
        let endpoint_attempt_limit = if large_body {
            cfg.large_body_endpoint_attempts.clamp(1, max_endpoints)
        } else {
            max_endpoints
        };

        let stream_cfg = crate::proxy::config::get_stream_timeout_config();
        let env_override = crate::proxy::pipeline::budget::env_gateway_request_budget_secs();
        let (_, ceiling_cap) = crate::proxy::pipeline::budget::effective_first_byte_caps_for(
            &stream_cfg,
            env_override,
        );
        let safe_total_cap = crate::proxy::pipeline::budget::effective_gateway_budget_secs_for(
            &stream_cfg,
            env_override,
        );
        let primary =
            Self::calculate_first_byte_wait_secs(media_kind, 0, cfg, &stream_cfg, body_len, false);
        let fallback =
            Self::calculate_first_byte_wait_secs(media_kind, 1, cfg, &stream_cfg, body_len, false);
        // 首字预算在端点之间共享（不再逐端点相乘），并受当前生效首字天花板约束
        let first_byte_total_secs = primary.max(fallback).min(ceiling_cap);

        // 每个端点尝试都包含完整上传阶段；首字预算全链只计一份
        // 关键防护：total_budget_secs 必须受全局预算上限约束，
        // 默认 270s 保护看门狗；开启扩展开关/环境覆写后按配置总预算放行。
        let total_budget_secs = upload_budget_secs
            .saturating_mul(endpoint_attempt_limit as u64)
            .saturating_add(first_byte_total_secs)
            .min(safe_total_cap);

        // 停滞超时：上传阶段单次持续无进展超时。不随 body 体积估算结果被挤压到极小值，
        // 至少给足建连与握手宽限（max connect_secs）。
        let stall_secs = cfg.stall_secs.max(cfg.connect_secs);

        UpstreamTimeoutPlan {
            upload_budget_secs,
            first_byte_primary_secs: primary,
            first_byte_fallback_secs: fallback,
            first_byte_total_secs,
            endpoint_attempt_limit,
            total_budget_secs,
            stall_secs,
            budget_source,
            large_body,
            observed_bps,
        }
    }

    /// Call v1internal API (Basic Method)
    ///
    /// Initiates a basic network request, supporting multi-endpoint auto-fallback.
    /// [UPDATED] Takes optional account_id for per-account proxy selection.
    pub async fn call_v1_internal(
        &self,
        method: &str,
        access_token: &str,
        body: Value,
        query_string: Option<&str>,
        account_id: Option<&str>, // [NEW] Account ID for proxy selection
    ) -> Result<UpstreamCallResult, String> {
        self.call_v1_internal_with_headers(
            method,
            access_token,
            body,
            query_string,
            std::collections::HashMap::new(),
            account_id,
        )
        .await
    }

    /// [FIX #765] 调用 v1internal API，支持透传额外的 Headers
    /// [ENHANCED] 返回 UpstreamCallResult，包含降级尝试记录，用于 debug 日志
    ///
    /// [Pipeline Budget] 这里是"请求级全局预算"的最终闸门：整次调用（含 403 降级重试、
    /// 端点切换、分阶段上传与首字节等待）不得超过本请求的剩余全局预算。
    /// 下沉到这里之后，四个协议适配器不再各自 `tokio::time::timeout` 包一层——
    /// 历史上只有 Claude 包了，其余三条链路只能靠内部预算兜底。
    pub async fn call_v1_internal_with_headers(
        &self,
        method: &str,
        access_token: &str,
        body: Value,
        query_string: Option<&str>,
        extra_headers: std::collections::HashMap<String, String>,
        account_id: Option<&str>,
    ) -> Result<UpstreamCallResult, String> {
        // Enforce the final canonical model after tier selection and account-specific rewrites,
        // before creating a client or performing any network/credential side effects.
        if matches!(
            method,
            "generateContent" | "streamGenerateContent" | "countTokens"
        ) {
            if let Some(ctx) = crate::proxy::pipeline::budget::current() {
                ctx.check_model_access(&body)?;
            }
        }
        let Some(remaining_secs) = crate::proxy::pipeline::budget::remaining_secs() else {
            // 无入口上下文（后台任务 / 辅助调用 / 单测）：行为不变
            return self
                .call_v1_internal_with_headers_inner(
                    method,
                    access_token,
                    body,
                    query_string,
                    extra_headers,
                    account_id,
                )
                .await;
        };

        let attempt_budget_secs =
            remaining_secs.max(crate::proxy::pipeline::budget::MIN_ATTEMPT_BUDGET_SECS);
        match tokio::time::timeout(
            std::time::Duration::from_secs(attempt_budget_secs),
            self.call_v1_internal_with_headers_inner(
                method,
                access_token,
                body,
                query_string,
                extra_headers,
                account_id,
            ),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(format!(
                "{}Gateway global request budget ({}s) exhausted while awaiting upstream (method={})",
                GATEWAY_BUDGET_TERMINAL_MARKER,
                crate::proxy::pipeline::budget::gateway_request_budget_secs(),
                method
            )),
        }
    }

    pub(crate) fn capture_upstream_request_snapshot(
        headers: &header::HeaderMap,
        body: &Value,
        account_id: Option<&str>,
    ) {
        let _ = crate::proxy::monitor::CURRENT_UPSTREAM_CAPTURE.try_with(|holder| {
            holder.set_value(body);
            let pairs: Vec<(&str, &str)> = headers
                .iter()
                .filter_map(|(k, v)| v.to_str().ok().map(|s| (k.as_str(), s)))
                .collect();
            holder.set_headers_json(crate::proxy::payload_audit::header_pairs_to_redacted_json(
                pairs,
            ));
            if let Some(aid) = account_id.map(str::trim).filter(|s| !s.is_empty()) {
                holder.set_account_id(aid.to_string());
            }
        });
    }

    /// 裁决发送阶段失败是否构成上游终态（阻止跨端点回退与跨账号重放）。
    ///
    /// - 当 `!has_next_for_send_stage` 为真（当前已是本次调用允许尝试的最后一个端点）时，
    ///   无论该末尾端点是 Daily 还是 Sandbox，只要处于 `AwaitFirstByte | Upload | UploadStalled` 阶段，
    ///   都必须标记为对应终态（`FirstByte` / `TransportReset` / `Upload` / `UploadStalled`），
    ///   防止末尾 Sandbox 端点吞掉终态标记后退化为外层跨账号重传与粘性会话改绑；
    /// - 当后面仍有可尝试端点时：
    ///   - `AwaitFirstByte` 且 `budget_exhausted && !is_sandbox`：非 Sandbox 主端点已耗尽整次调用的
    ///     共享首字预算，继续回退 Sandbox 只会带着残余的几秒预算重传同一份 body，直接标为 `FirstByte` 终态；
    ///   - `Upload | UploadStalled` 且 `budget_exhausted || (terminal_large_body_failure && !is_sandbox)`：
    ///     上传阶段已触发 `hard_deadline` 耗尽整次调用硬预算，或命中非 Sandbox 主端点的大体积单次尝试策略，
    ///     直接标为 `Upload` / `UploadStalled` 终态，避免无意义进入下一端点并在回退入口被改标为 `FirstByte`。
    fn classify_send_stage_terminal(
        global_exhausted: bool,
        send_stage: SendStage,
        budget_exhausted: bool,
        has_next_for_send_stage: bool,
        terminal_large_body_failure: bool,
        is_sandbox: bool,
    ) -> Option<crate::proxy::pipeline::terminal::UpstreamTerminal> {
        if global_exhausted {
            return Some(crate::proxy::pipeline::terminal::UpstreamTerminal::GlobalBudget);
        }
        match send_stage {
            SendStage::AwaitFirstByte
                if !has_next_for_send_stage || (budget_exhausted && !is_sandbox) =>
            {
                if budget_exhausted {
                    Some(crate::proxy::pipeline::terminal::UpstreamTerminal::FirstByte)
                } else {
                    Some(crate::proxy::pipeline::terminal::UpstreamTerminal::TransportReset)
                }
            }
            SendStage::Upload | SendStage::UploadStalled
                if !has_next_for_send_stage
                    || budget_exhausted
                    || (terminal_large_body_failure && !is_sandbox) =>
            {
                Some(if send_stage == SendStage::UploadStalled {
                    crate::proxy::pipeline::terminal::UpstreamTerminal::UploadStalled
                } else {
                    crate::proxy::pipeline::terminal::UpstreamTerminal::Upload
                })
            }
            _ => None,
        }
    }

    /// 读取并无损重建 `rquest::Response`（用于检查 Sandbox 403 响应体是否为 ÜberProxy / Sandbox Lockdown，
    /// 若不是端点级错误则原样透传给上层 handler；若读取响应体中途发生传输失败则原样向上传播错误，
    /// 绝不降级为空 body 导致被误判为普通账号级 403）。
    async fn inspect_and_reconstruct_response(
        resp: Response,
    ) -> Result<(String, Response), rquest::Error> {
        use rquest::ResponseBuilderExt;

        let status = resp.status();
        let version = resp.version();
        let headers = resp.headers().clone();
        let url = resp.url().clone();
        let bytes = resp.bytes().await?;
        let body_text = String::from_utf8_lossy(&bytes).into_owned();

        let mut builder = axum::http::Response::builder()
            .status(status)
            .version(version)
            .url(url);
        for (name, value) in &headers {
            if name == header::CONTENT_ENCODING || name == header::TRANSFER_ENCODING {
                continue;
            }
            builder = builder.header(name, value);
        }
        let rebuilt = builder
            .body(bytes.to_vec())
            .unwrap_or_else(|_| axum::http::Response::new(bytes.to_vec()));
        Ok((body_text, Response::from(rebuilt)))
    }

    /// 当主端点发生传输错误后回退到 Sandbox 遭遇锁定跳过/403 时，确保还原的主端点错误带有正确终态标记，
    /// 避免上层将其误判为可跨号重放错误或普通 403。
    fn ensure_primary_transport_error_marker(
        primary_err: String,
        primary_send_stage: Option<SendStage>,
    ) -> String {
        if crate::proxy::pipeline::terminal::classify(&primary_err).is_some() {
            return primary_err;
        }
        match primary_send_stage {
            Some(SendStage::AwaitFirstByte) => {
                format!("{}{}", TRANSPORT_RESET_TERMINAL_MARKER, primary_err)
            }
            Some(SendStage::UploadStalled) => {
                format!("{}{}", UPLOAD_STALLED_TERMINAL_MARKER, primary_err)
            }
            Some(SendStage::Upload) => {
                format!("{}{}", UPLOAD_STAGE_TERMINAL_MARKER, primary_err)
            }
            _ => primary_err,
        }
    }

    /// `call_v1_internal_with_headers` 的实际实现（已在外层完成请求级预算夹取）
    async fn call_v1_internal_with_headers_inner(
        &self,
        method: &str,
        access_token: &str,
        body: Value,
        query_string: Option<&str>,
        extra_headers: std::collections::HashMap<String, String>,
        account_id: Option<&str>, // [NEW] Account ID
    ) -> Result<UpstreamCallResult, String> {
        // Gemini Enterprise 许可账号只能通过 businessaicode 推理；该端点没有 countTokens，
        // 由调用方回退到本地估算。
        let license = if matches!(method, "generateContent" | "streamGenerateContent") {
            let client = self.try_get_client(account_id).await?;
            super::business_ai_code::resolve_license(&client, account_id, access_token).await
        } else {
            None
        };
        let enterprise_endpoint = license.as_ref().map(|license| license.endpoint());
        let enterprise_endpoints = enterprise_endpoint.as_deref().map(|endpoint| [endpoint]);
        let endpoints: &[&str] = match &enterprise_endpoints {
            Some(endpoints) => endpoints,
            None => &V1_INTERNAL_BASE_URL_FALLBACKS,
        };

        self.call_v1_internal_with_headers_on_endpoints(
            endpoints,
            license.as_ref(),
            method,
            access_token,
            body,
            query_string,
            extra_headers,
            account_id,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_v1_internal_with_headers_on_endpoints(
        &self,
        default_endpoints: &[&str],
        enterprise_license: Option<&super::business_ai_code::EnterpriseLicense>,
        method: &str,
        access_token: &str,
        mut body: Value,
        query_string: Option<&str>,
        extra_headers: std::collections::HashMap<String, String>,
        account_id: Option<&str>, // [NEW] Account ID
    ) -> Result<UpstreamCallResult, String> {
        // [DEFENSE] 全局终极防御拦截：净化所有发往上游报文中的损坏/空 inlineData 以及触发 Google WAF 拦截的违规计费元数据，并最终统一对齐官方信封与前缀拓扑
        crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::with_rewrite_snapshot(|| {
            if let Some(inner) = body.get_mut("request") {
                crate::proxy::mappers::common_utils::sanitize_gemini_payload_inline_data(inner);
                crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::sanitize_gemini_payload(
                    inner,
                );
                crate::proxy::mappers::common_utils::ensure_gemini_payload_ends_with_user(inner);
            } else {
                crate::proxy::mappers::common_utils::sanitize_gemini_payload_inline_data(&mut body);
                crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::sanitize_gemini_payload(
                    &mut body,
                );
                crate::proxy::mappers::common_utils::ensure_gemini_payload_ends_with_user(
                    &mut body,
                );
            }
            Self::finalize_request_body(method, &mut body);
        });

        // [Pipeline First] 在**统一的转出报文**（Gemini Canonical IR）上估一次 token：
        // 四条协议适配器最终都汇聚到这里，因此估算口径天然一致，
        // 不再依赖各 handler 自带的估算点（Gemini/OpenAI 原本根本没有）。
        // 该值供首字节预算按真实 prefill 规模取值，替换 body_len/3.5 的体积估算。
        let payload_tokens = crate::proxy::pipeline::estimator::estimate_tokens(&body);
        if payload_tokens > 0 {
            crate::proxy::pipeline::budget::set_estimated_tokens(payload_tokens);
        }

        // [Cache-Opt:Settling Delay] 巨型冷请求落盘防竞争平滑延迟
        // 当同一 Session 刚完成巨型冷请求计算时，给予上游极其短暂的异步 KV 索引落地窗口，
        // 彻底解决连续紧邻工具轮次击穿 KV Cache 的问题。
        if payload_tokens >= 16_000 {
            let session_id = extra_headers
                .get("x-session-id")
                .or_else(|| extra_headers.get("x-antigravity-session-id"))
                .cloned()
                .or_else(|| {
                    body.get("sessionId")
                        .or_else(|| body.get("request").and_then(|r| r.get("sessionId")))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                });
            if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
                let settling_delay_ms = crate::modules::config::load_app_config()
                    .map(|cfg| cfg.proxy.scheduling.resolve_cache_settling_delay_ms())
                    .unwrap_or(1000);
                if let Some(delay_ms) = crate::proxy::cache_manager::global_cache_manager()
                    .check_and_consume_settling_delay(
                        &sid,
                        payload_tokens as u32,
                        settling_delay_ms,
                    )
                {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
            }
        }

        // [NEW] Acquire a least-in-flight client shard for this account (strict mode rejects silent fallback)
        let (client, _proxy_in_flight_guard) = self.try_acquire_client_lease(account_id).await?;

        // 构建 Headers (所有端点复用)
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/json"),
        );
        let mut auth_val = header::HeaderValue::from_str(&format!("Bearer {}", access_token))
            .map_err(|e| e.to_string())?;
        auth_val.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, auth_val);

        headers.insert(
            header::USER_AGENT,
            header::HeaderValue::from_str(&self.get_user_agent().await).unwrap_or_else(|e| {
                tracing::warn!("Invalid User-Agent header value, using fallback: {}", e);
                header::HeaderValue::from_str(
                    crate::constants::current_egress_user_agent().as_str(),
                )
                .unwrap_or_else(|_| header::HeaderValue::from_static("antigravity"))
            }),
        );

        // [Issue #3960] x-goog-user-project 治理:
        // - 消费级 aicode-consumers: 严禁在 content 请求中携带 x-goog-user-project，避免 403 (User is not permitted to use project aicode-consumers)
        // - 企业 / 自费 GCP 账号: 必须保留 x-goog-user-project: <project_id>，否则 Google Cloud 校验项目归属失败并返回 403 PERMISSION_DENIED
        let is_content_request = matches!(method, "generateContent" | "streamGenerateContent");
        let mut retain_user_project = false;
        if let Some(proj) = body
            .get("project")
            .and_then(|v| v.as_str())
            .filter(|p| crate::modules::credential_contract::is_custom_gcp_project(Some(p)))
        {
            if let Ok(hv) = header::HeaderValue::from_str(proj) {
                headers.insert("x-goog-user-project", hv);
                retain_user_project = true;
            }
        }

        // 注入业务透传 Headers (如 anthropic-beta)
        // 严格过滤客户端特征伪头，确保出站请求头 100% 对齐官方 Antigravity Hub
        for (k, v) in extra_headers {
            let k_lower = k.to_ascii_lowercase();
            if k_lower == "user-agent"
                || k_lower == "x-session-id"
                || k_lower == "x-client-name"
                || k_lower == "x-client-version"
                || k_lower == "x-machine-id"
                || k_lower == "x-vscode-sessionid"
                || k_lower.starts_with("x-jeikcode")
            {
                continue;
            }
            if let Ok(hk) = header::HeaderName::from_bytes(k.as_bytes()) {
                if let Ok(hv) = header::HeaderValue::from_str(&v) {
                    headers.insert(hk, hv);
                }
            }
        }
        if is_content_request && !retain_user_project {
            headers.remove("x-goog-user-project");
        }

        // [Issue #4357] 消费级账号（project == aicode-consumers）出站必须携带
        // X-Aicode-Account-Track: consumer：补充 Unified(884) 双通道授权后，上游要求
        // 884 客户端在推理接口（v1internal:generateContent / streamGenerateContent）与
        // 预热请求中携带该轨道头，否则一律 403 PERMISSION_DENIED，并连锁触发
        // mark_account_forbidden_with_model 批量误禁双通道账号。与配额链路 quota.rs
        // 中 with_consumer_track 的判定口径保持一致，在 Pipeline 统一出站点注入，
        // 覆盖反代（四协议适配器）与预热全部流量。
        if let Some(track) = crate::modules::credential_contract::account_track_header_value(
            body.get("project").and_then(|v| v.as_str()),
        ) {
            headers.insert(
                header::HeaderName::from_static(
                    crate::modules::credential_contract::ACCOUNT_TRACK_HEADER_LOWER,
                ),
                header::HeaderValue::from_static(track),
            );
        }

        // [PIPELINE ALIGNMENT] 统一对齐官方上游特权头：所有 Claude 系列模型出站统一注入 anthropic-beta 声明
        let target_model_str = body
            .get("model")
            .and_then(|v| v.as_str())
            .or_else(|| {
                body.get("request")
                    .and_then(|r| r.get("model"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("");
        if target_model_str.to_lowercase().contains("claude")
            && !headers.contains_key("anthropic-beta")
        {
            headers.insert(
                header::HeaderName::from_static("anthropic-beta"),
                header::HeaderValue::from_static("claude-code-20250219"),
            );
        }

        // 企业通道的计费与授权归属由 URL 中的项目和 entitlement 决定，不需要 quota project 头。
        let wire_body = match enterprise_license {
            Some(license) => {
                headers.remove("x-goog-user-project");
                std::borrow::Cow::Owned(license.build_request(&body))
            }
            None => std::borrow::Cow::Borrowed(&body),
        };

        // [DEBUG] Log headers for verification
        tracing::debug!(?headers, "Final Upstream Request Headers");

        Self::capture_upstream_request_snapshot(&headers, &wire_body, account_id);

        let mut has_triggered_downgrade = false;
        let mut fallback_attempts: Vec<FallbackAttemptLog> = Vec::new();
        let mut last_attempt_failed_at: Option<std::time::Instant> = None;
        let is_image_gen = body
            .get("requestType")
            .and_then(|v| v.as_str())
            .map(|rt| rt == "image_gen")
            .unwrap_or(false)
            || target_model_str.contains("image")
            || target_model_str.starts_with("imagen-")
            || body
                .get("request")
                .and_then(|r| r.get("generationConfig"))
                .and_then(|g| g.get("imageConfig"))
                .is_some();
        let body_bytes = serde_json::to_vec(wire_body.as_ref()).map_err(|e| e.to_string())?;
        // [Pipeline Replay Guard] 同一请求内对大 body 的上游调用次数封顶：
        // 429/5xx 轮换不再把同一份几百 KB 的报文体反复上传（带宽维度的笛卡尔积）。
        if let Err(call_no) =
            crate::proxy::pipeline::budget::register_upstream_call(body_bytes.len())
        {
            return Err(format!(
                "{}Cross-account replay cap reached for large body (call #{}, limit={}, body_len={})",
                REPLAY_CAP_TERMINAL_MARKER,
                call_no,
                crate::proxy::pipeline::budget::MAX_LARGE_BODY_UPSTREAM_CALLS,
                body_bytes.len()
            ));
        }
        // 分阶段超时计划：上传阶段独立预算（按体积/实测速度自适应），
        // 上传完成后进入「统一首字延迟」（响应头与首 chunk 同源）；大体积请求仍保留重传放大抑制。
        let media_kind = detect_payload_media_kind(&body, method, is_image_gen);
        let upload_cfg = crate::proxy::get_upload_timeout_config();
        let stream_cfg = crate::proxy::config::get_stream_timeout_config();
        let timeout_plan = Self::plan_upstream_timeouts(media_kind, body_bytes.len(), &upload_cfg);
        // [Pipeline Budget] 四大协议共用的请求级硬上限：
        // 已经耗尽就不再发起新的上游尝试（避免带着 0 预算空转一圈又去轮换账号）。
        if crate::proxy::pipeline::budget::exhausted() {
            return Err(format!(
                "{}Gateway global request budget exhausted before upstream call (method={}, body_len={})",
                GATEWAY_BUDGET_TERMINAL_MARKER,
                method,
                body_bytes.len()
            ));
        }
        // 把本次调用的内部预算夹到“本请求剩余全局预算”（无入口 deadline 的后台任务不受影响）
        let total_budget_secs =
            crate::proxy::pipeline::budget::clamp_budget_secs(timeout_plan.total_budget_secs);
        tracing::debug!(
            "[Upload-Timeout] method={} kind={} body_len={} large_body={} upload_budget={}s (source={}, observed={:?}B/s) first_byte={}s/{}s (shared={}s) stall={}s attempts={} total_budget={}s",
            method,
            media_kind.as_str(),
            body_bytes.len(),
            timeout_plan.large_body,
            timeout_plan.upload_budget_secs,
            timeout_plan.budget_source.as_str(),
            timeout_plan.observed_bps,
            timeout_plan.first_byte_primary_secs,
            timeout_plan.first_byte_fallback_secs,
            timeout_plan.first_byte_total_secs,
            timeout_plan.stall_secs,
            timeout_plan.endpoint_attempt_limit,
            timeout_plan.total_budget_secs
        );
        let call_overall_start = std::time::Instant::now();
        let mut is_capacity_exhausted = false;

        // [TEMPORARY FIX #3074] 针对 403 SERVICE_DISABLED 的自动降级重试逻辑
        // 我们包装一层循环，以便在检测到特定错误时移除 Header 并重试
        loop {
            let mut last_err: Option<String> = None;
            let mut last_send_stage: Option<SendStage> = None;
            let mut last_failed_send_stage: Option<SendStage> = None;
            let mut should_retry_without_header = false;

            // 动态健康度排序：优先尝试健康端点，跳过处于冷却期的故障端点，避免无状态重复累积 40s 超时。
            // 大 body 上传时，若主端点处于冷却期，优先健康 Sandbox，避免把同一份 body 先重传到 Daily。
            let prefer_healthy_sandbox =
                matches!(method, "generateContent" | "streamGenerateContent")
                    && body_bytes.len() >= UPLOAD_HEAVY_BODY_BYTES;
            let candidate_endpoints = self
                .endpoint_health
                .get_ordered_endpoints_with_preference(default_endpoints, prefer_healthy_sandbox);
            let endpoints_snapshot = candidate_endpoints
                .iter()
                .map(|u| {
                    format!(
                        "{}:{}",
                        parse_endpoint_name(u),
                        if self.endpoint_health.is_healthy(u) {
                            "ok"
                        } else {
                            "cooldown"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            if candidate_endpoints
                .iter()
                .any(|u| !self.endpoint_health.is_healthy(u))
            {
                // 端点处于冷却 = 降级状态，必须被看到
                crate::proxy::stage_trace::StageTrace::alert_current(
                    "endpoints_degraded",
                    endpoints_snapshot,
                );
            } else {
                crate::proxy::stage_trace::StageTrace::mark_current(
                    "endpoints",
                    endpoints_snapshot,
                );
            }

            // 遍历候选端点，失败时自动切换
            for (idx, base_url) in candidate_endpoints.iter().enumerate() {
                // 若主端点已失败且备选 Sandbox 处于 Google 内部网关锁定隔离期，直接跳过必死的 Sandbox，
                // 还原主端点真实传输错误（附带终态标记），避免反复撞墙与触发假 403。
                if idx > 0
                    && is_sandbox_endpoint(base_url)
                    && self.endpoint_health.is_in_lockdown(base_url)
                    && last_err.is_some()
                {
                    tracing::warn!(
                        endpoint = %base_url,
                        method = %method,
                        "Skipping Sandbox fallback because endpoint is in lockdown cooldown; preserving primary error"
                    );
                    crate::proxy::stage_trace::StageTrace::alert_current(
                        "sandbox_lockdown_skip",
                        format!(
                            "host={} reason=lockdown_cooldown",
                            parse_endpoint_name(base_url)
                        ),
                    );
                    if let Some(primary_err) = last_err.take() {
                        last_err = Some(Self::ensure_primary_transport_error_marker(
                            primary_err,
                            last_failed_send_stage,
                        ));
                    }
                    break;
                }

                let url = Self::build_url(base_url, method, query_string);

                // [Fixes #3763] 重传放大抑制的分层判据：
                // - 发送阶段网络故障（上传停滞/超时/连接中断）可能需要完整重传，受大体积单次尝试策略约束；
                // - 早到的 HTTP 错误响应（404/5xx 等）通常在上游提前拒绝时返回，重试代价低，仍允许端点 fallback。
                let has_next_endpoint = idx + 1 < candidate_endpoints.len();
                let has_next_for_send_stage =
                    has_next_endpoint && idx + 1 < timeout_plan.endpoint_attempt_limit;

                let elapsed_secs = call_overall_start.elapsed().as_secs();
                let remaining_budget = total_budget_secs.saturating_sub(elapsed_secs);
                if remaining_budget == 0 && idx > 0 {
                    let marker = if crate::proxy::pipeline::budget::exhausted() {
                        GATEWAY_BUDGET_TERMINAL_MARKER
                    } else {
                        match last_send_stage {
                            Some(SendStage::Upload) => UPLOAD_STAGE_TERMINAL_MARKER,
                            Some(SendStage::UploadStalled) => UPLOAD_STALLED_TERMINAL_MARKER,
                            _ => FIRST_BYTE_STAGE_TERMINAL_MARKER,
                        }
                    };
                    let budget_err = format!(
                        "{}Total upstream timeout budget ({}s) exhausted before attempting endpoint {} (elapsed={:.1}s), aborting fallback chain",
                        marker, total_budget_secs, base_url, call_overall_start.elapsed().as_secs_f64()
                    );
                    tracing::warn!(%budget_err);
                    last_err = Some(budget_err);
                    break;
                }

                let mut req_builder = client.post(&url).headers(headers.clone());

                // [Pipeline Budget] 非流式请求必须把 body 读取也纳入请求预算：
                // `RequestBuilder::timeout` 的作用域是“建连 → 响应体读完”，
                // 否则全局预算只能约束到响应头，body 直读路径（Claude bytes /
                // OpenAI json / 音频 / 生图 / countTokens）会退化到客户端 7200s 总超时。
                // 流式方法不设：长回答由 stream_lifecycle 的空闲/过渡超时约束，
                // 不能按整条流时长截断。
                if method != "streamGenerateContent"
                    && crate::proxy::pipeline::budget::current().is_some()
                {
                    req_builder = req_builder.timeout(Duration::from_secs(
                        remaining_budget
                            .max(crate::proxy::pipeline::budget::MIN_ATTEMPT_BUDGET_SECS),
                    ));
                }

                // [FIX] 仅对流式接口 (streamGenerateContent) 使用分块传输仿真
                // 对其他接口 (如 generateContent, loadCodeAssist) 发送正常的固定长度 Body
                // 否则图像生成会因为缺少 Content-Length 而被 Google 服务端拒绝或限流 (429)
                // [Fixes #3763] 流式路径按块 yield 并回传真实上传进度，使背压可观测、停滞可检测
                let progress = if method == "streamGenerateContent" {
                    let progress = Arc::new(UploadProgress::new(body_bytes.len()));
                    req_builder = req_builder.body(Self::build_progress_body(
                        body_bytes.clone(),
                        progress.clone(),
                    ));
                    Some(progress)
                } else {
                    req_builder = req_builder.body(body_bytes.clone());
                    None
                };

                let switch_delay_s = last_attempt_failed_at.map(|t| t.elapsed().as_secs_f64());
                let attempt_start = std::time::Instant::now();

                // [WATCHDOG] 分阶段超时：上传阶段受体积/速度自适应预算与停滞检测约束，
                // 上传完成后进入统一首字延迟（TTFB≡TTFT），不再用固定的 30/25s 提前截断大上下文 prefill。
                // 首选端点 (idx == 0) 应享有完整的首字节等待预算（初衷是给首选端点充分时间生成首字），
                // 绝不在首选端点身上预扣 1/3 导致提前掐断；只有备用端点才按降级比例受限。
                let reserve_for_fallback = if has_next_for_send_stage && idx > 0 {
                    timeout_plan.first_byte_total_secs / 3
                } else {
                    0
                };
                let mut first_byte_budget_secs = Self::calculate_first_byte_wait_secs(
                    media_kind,
                    idx,
                    &upload_cfg,
                    &stream_cfg,
                    body_bytes.len(),
                    is_capacity_exhausted,
                )
                .min(remaining_budget.saturating_sub(reserve_for_fallback).max(5));
                // 备用端点（idx > 0，如 Sandbox）仅作为降级尝试，其首字节等待预算封顶 45s，
                // 严防慢端点或非美地区网络假死吃空整条请求的剩余预算，确保账号池能够及时轮换。
                if idx > 0 {
                    first_byte_budget_secs = first_byte_budget_secs.min(45);
                }
                // [Fixes #3821] 上传阶段优先保证传输所需时间（按体积/实测速度自适应），
                // 仅预留最小探活时间给首字节阶段，彻底避免首字预算（如 145s）倒挂倒扣导致大请求体（如 28.9MB）被掐死在 15s；
                // 全链路总时间依然受 hard_deadline 刚性硬保护。
                let upload_budget_secs = timeout_plan.upload_budget_secs.min(
                    remaining_budget
                        .saturating_sub(crate::proxy::pipeline::budget::MIN_ATTEMPT_BUDGET_SECS)
                        .max(10),
                );
                let hard_deadline =
                    std::time::Instant::now() + Duration::from_secs(remaining_budget.max(5));

                let attempt_detail = format!(
                    "endpoint={} host={} kind={} body_len={} upload_budget={}s first_byte_budget={}s reserve={}s remaining={}s",
                    idx,
                    parse_endpoint_name(base_url),
                    media_kind.as_str(),
                    body_bytes.len(),
                    upload_budget_secs,
                    first_byte_budget_secs,
                    reserve_for_fallback,
                    remaining_budget
                );
                if idx == 0 {
                    crate::proxy::stage_trace::StageTrace::mark_current(
                        "upstream_attempt",
                        attempt_detail,
                    );
                } else {
                    // 已经不是首个端点 = 发生了端点降级/切换，必须被看到
                    crate::proxy::stage_trace::StageTrace::alert_current(
                        "endpoint_switch",
                        attempt_detail,
                    );
                }

                let outcome = match progress {
                    Some(progress) => {
                        Self::send_with_phased_budget(
                            req_builder,
                            progress,
                            body_bytes.len(),
                            Duration::from_secs(upload_budget_secs),
                            Duration::from_secs(timeout_plan.stall_secs),
                            Duration::from_secs(first_byte_budget_secs),
                            hard_deadline,
                        )
                        .await
                    }
                    None => {
                        // 固定长度 body 无进度反馈：以“上传预算 + 首字预算”作为单端点总宽限。
                        let total_secs = upload_budget_secs
                            .saturating_add(first_byte_budget_secs)
                            .min(remaining_budget.max(5));
                        match tokio::time::timeout(
                            Duration::from_secs(total_secs),
                            req_builder.send(),
                        )
                        .await
                        {
                            Ok(res) => {
                                // progress == None 无字节进度可观测，无法区分建连/上传/等首字阶段：
                                // 失败时统一按 AwaitFirstByte（TransportReset）处理以避免误罚号；
                                // 同时失败分支 bytes_sent 记为 0（无实测已发字节，避免诊断日志虚报 100% 进度）。
                                let (stage, bytes_sent) = if res.is_ok() {
                                    (SendStage::Completed, body_bytes.len())
                                } else {
                                    (SendStage::AwaitFirstByte, 0)
                                };
                                PhasedSendOutcome {
                                    result: res.map_err(|e| e.to_string()),
                                    stage,
                                    bytes_sent,
                                    upload_elapsed: None,
                                    budget_exhausted: false,
                                }
                            }
                            Err(_) => PhasedSendOutcome {
                                result: Err(format!(
                                    "First byte budget exhausted after {}s at {} (fixed-length body: upload_budget={}s + first_byte={}s, stage=await_first_byte)",
                                    total_secs, base_url, upload_budget_secs, first_byte_budget_secs
                                )),
                                stage: SendStage::AwaitFirstByte,
                                bytes_sent: 0,
                                upload_elapsed: None,
                                budget_exhausted: true,
                            },
                        }
                    }
                };
                let duration_s = attempt_start.elapsed().as_secs_f64();
                let send_stage = outcome.stage;
                last_send_stage = Some(send_stage);
                let sent_bytes = outcome.bytes_sent;
                let upload_elapsed = outcome.upload_elapsed;
                let budget_exhausted = outcome.budget_exhausted;
                let response = outcome.result;

                match response {
                    Ok(resp) => {
                        let status = resp.status();
                        if status.is_success() {
                            self.endpoint_health.mark_success(base_url);
                            let detail = format!(
                                "status={} host={} elapsed={:.1}s",
                                status.as_u16(),
                                parse_endpoint_name(base_url),
                                duration_s
                            );
                            if idx > 0 || has_triggered_downgrade {
                                // 降级后才成功：属于异常恢复，必须被看到
                                crate::proxy::stage_trace::StageTrace::alert_current(
                                    "upstream_fallback_ok",
                                    detail,
                                );
                            } else {
                                crate::proxy::stage_trace::StageTrace::mark_current(
                                    "upstream_headers",
                                    detail,
                                );
                            }
                            if idx > 0 || has_triggered_downgrade {
                                tracing::info!(
                                    "✓ Upstream fallback succeeded | Endpoint: {} | Status: {} | Next endpoints available: {}",
                                    base_url,
                                    status,
                                    candidate_endpoints.len() - idx - 1
                                );
                            } else {
                                tracing::debug!(
                                    "✓ Upstream request succeeded | Endpoint: {} | Status: {}",
                                    base_url,
                                    status
                                );
                            }
                            fallback_attempts.push(FallbackAttemptLog {
                                endpoint_name: parse_endpoint_name(base_url).to_string(),
                                endpoint_url: url.clone(),
                                status: Some(status.as_u16()),
                                duration_s,
                                switch_delay_s,
                                error: String::new(),
                                is_effective: true,
                            });
                            return Ok(UpstreamCallResult {
                                response: resp,
                                fallback_attempts,
                                effective_attempt_start: attempt_start,
                            });
                        }

                        // [FIX] Sandbox 返回 403（尤其是 ÜberProxy / Sandbox Service Lockdown HTML 错误页）治理：
                        // 1. 立即标记 Sandbox 不健康（Lockdown 施加 1800s 长冷却）；
                        // 2. 若仍有后续端点，切到下一端点（绝不误触发 x-goog-user-project 降级）；
                        // 3. 若作为主端点失败后的回退端点（idx > 0）命中 ÜberProxy / Lockdown 403，
                        //    绝不用该 403 HTML 覆盖主端点的真实传输错误诱骗上层锁号，而是还原主端点传输错误返回。
                        let resp = if status == StatusCode::FORBIDDEN
                            && is_sandbox_endpoint(base_url)
                        {
                            let (raw_body, rebuilt_resp) =
                                match Self::inspect_and_reconstruct_response(resp).await {
                                    Ok(parsed) => parsed,
                                    Err(read_err) => {
                                        self.endpoint_health.mark_failure(base_url);
                                        last_attempt_failed_at = Some(std::time::Instant::now());
                                        let read_err_detail = format!(
                                            "Upstream Sandbox 403 body read failed at {} (method={}): {}",
                                            base_url, method, read_err
                                        );
                                        tracing::warn!(
                                            endpoint = %base_url,
                                            method = %method,
                                            idx = idx,
                                            error = %read_err,
                                            "Failed to read Sandbox 403 response body; propagating as transport error instead of account-level 403"
                                        );
                                        crate::proxy::stage_trace::StageTrace::alert_current(
                                            "sandbox_403_body_read_err",
                                            format!(
                                                "host={} status=403 elapsed={:.1}s err={}",
                                                parse_endpoint_name(base_url),
                                                duration_s,
                                                read_err
                                            ),
                                        );
                                        fallback_attempts.push(FallbackAttemptLog {
                                            endpoint_name: parse_endpoint_name(base_url)
                                                .to_string(),
                                            endpoint_url: url.clone(),
                                            status: Some(status.as_u16()),
                                            duration_s,
                                            switch_delay_s,
                                            error: read_err_detail.clone(),
                                            is_effective: false,
                                        });
                                        if has_next_endpoint {
                                            if last_err.is_none() {
                                                last_err = Some(format!(
                                                    "{}{}",
                                                    TRANSPORT_RESET_TERMINAL_MARKER,
                                                    read_err_detail
                                                ));
                                            }
                                            continue;
                                        }
                                        if idx > 0 {
                                            if let Some(primary_err) = last_err.take() {
                                                let primary_marked =
                                                    Self::ensure_primary_transport_error_marker(
                                                        primary_err,
                                                        last_failed_send_stage,
                                                    );
                                                last_err = Some(format!(
                                                    "{}; fallback {} 403 body read failed: {}",
                                                    primary_marked, base_url, read_err
                                                ));
                                                break;
                                            }
                                        }
                                        last_err = Some(format!(
                                            "{}{}",
                                            TRANSPORT_RESET_TERMINAL_MARKER, read_err_detail
                                        ));
                                        break;
                                    }
                                };
                            let is_endpoint_lockdown =
                                crate::models::account::is_non_account_endpoint_forbidden(
                                    &raw_body,
                                );
                            if is_endpoint_lockdown {
                                self.endpoint_health.mark_sandbox_lockdown(base_url);
                            } else {
                                self.endpoint_health.mark_failure(base_url);
                            }

                            if is_endpoint_lockdown {
                                last_attempt_failed_at = Some(std::time::Instant::now());
                                let lockdown_note =
                                    "HTTP 403 (Sandbox Service Lockdown / non-account endpoint forbidden)";
                                tracing::warn!(
                                    endpoint = %base_url,
                                    method = %method,
                                    idx = idx,
                                    has_primary_err = last_err.is_some(),
                                    "Sandbox endpoint returned non-account ÜberProxy/Lockdown 403; marked endpoint unhealthy"
                                );
                                crate::proxy::stage_trace::StageTrace::alert_current(
                                    "sandbox_lockdown_403",
                                    format!(
                                        "host={} status=403 elapsed={:.1}s preserve_primary_err={}",
                                        parse_endpoint_name(base_url),
                                        duration_s,
                                        idx > 0 && last_err.is_some()
                                    ),
                                );
                                fallback_attempts.push(FallbackAttemptLog {
                                    endpoint_name: parse_endpoint_name(base_url).to_string(),
                                    endpoint_url: url.clone(),
                                    status: Some(status.as_u16()),
                                    duration_s,
                                    switch_delay_s,
                                    error: lockdown_note.to_string(),
                                    is_effective: false,
                                });
                                if has_next_endpoint {
                                    if last_err.is_none() {
                                        last_err = Some(lockdown_note.to_string());
                                    }
                                    continue;
                                }
                                if idx > 0 {
                                    if let Some(primary_err) = last_err.take() {
                                        last_err =
                                            Some(Self::ensure_primary_transport_error_marker(
                                                primary_err,
                                                last_failed_send_stage,
                                            ));
                                        break;
                                    }
                                }
                                last_err = Some(format!(
                                    "Upstream Sandbox endpoint {} rejected request: {}",
                                    base_url, lockdown_note
                                ));
                                break;
                            }
                            rebuilt_resp
                        } else {
                            resp
                        };

                        // [NEW] 检测 403 错误 (Issue #3074)
                        // 只要带有项目 Header 且返回 403，我们就尝试降级重试一次
                        if status == StatusCode::FORBIDDEN
                            && !has_triggered_downgrade
                            && headers.contains_key("x-goog-user-project")
                        {
                            last_attempt_failed_at = Some(std::time::Instant::now());
                            let raw_body = resp.text().await.unwrap_or_default();
                            let sanitized = sanitize_error_for_log(&raw_body);
                            let err_detail = if sanitized.trim().is_empty() {
                                "403 Forbidden with project header (downgrading without header)"
                                    .to_string()
                            } else {
                                sanitized.trim().to_string()
                            };
                            fallback_attempts.push(FallbackAttemptLog {
                                endpoint_name: parse_endpoint_name(base_url).to_string(),
                                endpoint_url: url.clone(),
                                status: Some(status.as_u16()),
                                duration_s,
                                switch_delay_s,
                                error: err_detail,
                                is_effective: false,
                            });
                            tracing::warn!(
                                "Detected 403 Forbidden with project header, retrying WITHOUT x-goog-user-project header (Account: {:?})",
                                account_id
                            );
                            should_retry_without_header = true;
                            break;
                        }

                        // 如果有下一个端点且当前错误可重试，则切换
                        if has_next_endpoint
                            && Self::should_try_next_endpoint_for_url(status, base_url)
                        {
                            self.endpoint_health.mark_failure(base_url);
                            last_attempt_failed_at = Some(std::time::Instant::now());
                            let raw_body = resp.text().await.unwrap_or_default();
                            if Self::is_model_capacity_exhausted(status, &raw_body) {
                                is_capacity_exhausted = true;
                                tracing::warn!(
                                    "Upstream endpoint {} returned model capacity exhausted (status={}), subsequent candidates will fast probe",
                                    base_url, status
                                );
                            }
                            let sanitized = sanitize_error_for_log(&raw_body);
                            let err_msg = if sanitized.trim().is_empty() {
                                format!("HTTP {}", status)
                            } else {
                                sanitized.trim().to_string()
                            };
                            tracing::warn!(
                                "Upstream endpoint returned {} at {} (method={}): {}",
                                status,
                                base_url,
                                method,
                                err_msg
                            );
                            // [NEW] 记录降级尝试
                            fallback_attempts.push(FallbackAttemptLog {
                                endpoint_name: parse_endpoint_name(base_url).to_string(),
                                endpoint_url: url.clone(),
                                status: Some(status.as_u16()),
                                duration_s,
                                switch_delay_s,
                                error: err_msg.clone(),
                                is_effective: false,
                            });
                            last_err = Some(err_msg);
                            continue;
                        }

                        // 不可重试的错误或已是最后一个端点，直接返回
                        if is_sandbox_endpoint(base_url)
                            && (status == StatusCode::BAD_REQUEST
                                || status == StatusCode::FORBIDDEN
                                || status.is_server_error())
                        {
                            self.endpoint_health.mark_failure(base_url);
                        }
                        fallback_attempts.push(FallbackAttemptLog {
                            endpoint_name: parse_endpoint_name(base_url).to_string(),
                            endpoint_url: url.clone(),
                            status: Some(status.as_u16()),
                            duration_s,
                            switch_delay_s,
                            error: format!("HTTP {}", status),
                            is_effective: false,
                        });
                        return Ok(UpstreamCallResult {
                            response: resp,
                            fallback_attempts,
                            effective_attempt_start: attempt_start,
                        });
                    }
                    Err(e) => {
                        self.endpoint_health.mark_failure(base_url);
                        last_attempt_failed_at = Some(std::time::Instant::now());
                        last_failed_send_stage = Some(send_stage);
                        // 上传未完成时 upload_elapsed 为 None，退化成整段尝试耗时估算，
                        // 否则诊断里会出现误导性的 effective_bps=0（现场实际有 437KB/s 在传）。
                        let effective_bps = upload_elapsed
                            .map(|elapsed| elapsed.as_secs_f64())
                            .unwrap_or_else(|| duration_s)
                            .max(0.001);
                        let effective_bps = (sent_bytes as f64 / effective_bps) as u64;
                        let is_sandbox = is_sandbox_endpoint(base_url);
                        let terminal_large_body_failure =
                            timeout_plan.large_body && timeout_plan.endpoint_attempt_limit <= 1;
                        // 终态判定统一交给 `pipeline::terminal` 分类：
                        // - 全局预算耗尽：整条请求已到点
                        // - 末尾可尝试端点（无论 Daily 还是 Sandbox）或主端点预算已耗尽：按发送阶段标为对应终态，防止末尾吞掉终态标记或带着耗尽预算无效回退
                        // - 大体积单次尝试策略：主端点失败后不再继续 fallback 重传同一份大 body（首选为 Sandbox 时允许回退主端点）
                        let global_exhausted = crate::proxy::pipeline::budget::exhausted();
                        let terminal = Self::classify_send_stage_terminal(
                            global_exhausted,
                            send_stage,
                            budget_exhausted,
                            has_next_for_send_stage,
                            terminal_large_body_failure,
                            is_sandbox,
                        );
                        let detail = if !fallback_attempts.is_empty() {
                            format!(
                                "Upstream send failed at {} (fallback attempt {} after primary {}): {}",
                                base_url,
                                idx + 1,
                                fallback_attempts[0].endpoint_name,
                                e
                            )
                        } else {
                            format!(
                                "Upstream send failed at {} (method={}, kind={}, body_len={}, stage={}, bytes_sent={}, progress_pct={:.1}%, effective_bps={}, budget_source={}, upload_budget={}s, first_byte_budget={}s, large_body={}, endpoint_attempts={}, total_elapsed={:.1}s): {}",
                                base_url,
                                method,
                                media_kind.as_str(),
                                body_bytes.len(),
                                send_stage.as_str(),
                                sent_bytes,
                                if body_bytes.is_empty() {
                                    0.0
                                } else {
                                    sent_bytes as f64 * 100.0 / body_bytes.len() as f64
                                },
                                effective_bps,
                                timeout_plan.budget_source.as_str(),
                                upload_budget_secs,
                                first_byte_budget_secs,
                                timeout_plan.large_body,
                                timeout_plan.endpoint_attempt_limit,
                                call_overall_start.elapsed().as_secs_f64(),
                                e
                            )
                        };
                        let msg = match terminal {
                            Some(terminal) => format!("{}{}", terminal.marker(), detail),
                            None => detail,
                        };
                        tracing::warn!(
                            %msg,
                            large_body = timeout_plan.large_body,
                            "Upstream send failed (staged diagnostics)"
                        );
                        crate::proxy::stage_trace::StageTrace::alert_current(
                            "upstream_send_err",
                            format!(
                                "stage={} host={} elapsed={:.1}s err={} | {}",
                                send_stage.as_str(),
                                parse_endpoint_name(base_url),
                                duration_s,
                                e,
                                msg
                            ),
                        );
                        // [NEW] 记录网络错误的降级尝试
                        fallback_attempts.push(FallbackAttemptLog {
                            endpoint_name: parse_endpoint_name(base_url).to_string(),
                            endpoint_url: url.clone(),
                            status: None,
                            duration_s,
                            switch_delay_s,
                            error: msg.clone(),
                            is_effective: false,
                        });
                        last_err = Some(msg);

                        // 终态：不再换端点、也不再换账号重放同一份 body。
                        // - 首字节耗尽：上游只是慢，换端点只会让同一份大 body 从头 prefill
                        // - 全局预算耗尽：整条请求已到点
                        // - 大体积单次尝试：重试只会从头上传同一大 body
                        if let Some(terminal) = terminal {
                            tracing::warn!(
                                body_len = body_bytes.len(),
                                first_byte_budget_secs,
                                terminal = terminal.as_str(),
                                "Terminal upstream failure: suppressing endpoint fallback and cross-account replay"
                            );
                            break;
                        }

                        // 如果是最后一个可重传端点，退出循环
                        if !has_next_for_send_stage {
                            break;
                        }
                        continue;
                    }
                }
            }

            // 处理降级逻辑
            if should_retry_without_header {
                headers.remove("x-goog-user-project");
                has_triggered_downgrade = true;
                // 重启外层 loop，从第一个端点再次尝试
                continue;
            }

            // 如果没有触发降级且所有端点都尝试过，返回最后的错误
            let final_err = last_err.unwrap_or_else(|| "All endpoints failed".to_string());
            tracing::error!(
                error = %final_err,
                account = ?account_id,
                method = %method,
                "Upstream network request failed across all endpoints (non-server fault)"
            );
            return Err(final_err);
        }
    }

    /// Finish envelope construction on the transport-owned body.
    fn finalize_request_body(method: &str, body: &mut Value) {
        use crate::proxy::mappers::prompt_sanitizer::PromptSanitizer;
        PromptSanitizer::with_rewrite_snapshot(|| {
            Self::align_request_body(method, body);
            let sideloaded =
                crate::proxy::pipeline::InboundThinkingPipeline::finalize_prompt_sideload(body);
            PromptSanitizer::finalize_prompt_rewrites_after_sideload(body, sideloaded);
        });
    }

    fn align_request_body(method: &str, body: &mut Value) {
        if method == "countTokens" {
            crate::proxy::pipeline::InboundThinkingPipeline::align_count_tokens_envelope(body);
        } else {
            crate::proxy::pipeline::InboundThinkingPipeline::align_official_envelope(body);
        }
    }

    /// 获取可用模型列表
    ///
    /// 获取远端模型列表，支持多端点自动 Fallback
    #[allow(dead_code)] // API ready for future model discovery feature
    pub async fn fetch_available_models(
        &self,
        access_token: &str,
        account_id: Option<&str>,
    ) -> Result<Value, String> {
        // 复用 call_v1_internal，然后解析 JSON
        let result = self
            .call_v1_internal(
                "fetchAvailableModels",
                access_token,
                serde_json::json!({}),
                None,
                account_id,
            )
            .await?;
        let json: Value = result
            .response
            .json()
            .await
            .map_err(|e| format!("Parse json failed: {}", e))?;
        Ok(json)
    }

    /// 辅助型 v1internal 调用（非用户请求路径，例如后台上下文摘要）。
    ///
    /// 为什么需要它：这类调用点位于 mapper / 辅助函数里，历史上拿不到 `AppState.upstream`
    /// 便手写 URL —— 结果形状与 host 双双漂移
    /// （`{host}/v1internal/projects/{p}/locations/global/models/{m}:generateContent`
    /// 在 daily / sandbox / prod 三个 host 上一律返回 HTML 404，导致该功能从未成功过）。
    ///
    /// 这里复用与主请求路径**完全相同**的四个来源，避免再次漂移：
    /// - 客户端 `self.try_acquire_client_lease(account_id)` —— 同一套按账号代理池选择与 `client_cache`，
    ///   并随上游代理热更新一并生效（见 `rebuild_default_client` / `clear_client_cache`）。
    ///   账号绑定专属代理时辅助请求同样走它，不会从真实 IP 泄漏出去。
    /// - 端点顺序 `V1_INTERNAL_BASE_URL_FALLBACKS`（Daily → Sandbox → Prod）
    /// - URL 形状 `Self::build_url`（`{base}:{method}`，模型名放在 body 里）
    /// - 回退判定 `Self::should_try_next_endpoint`（408 / 404 / 5xx 才换端点）
    ///
    /// 与 `call_v1_internal` 的差异（有意为之）：不注入请求级 Header
    /// （`x-vscode-sessionid` 等）。超时由调用方用 `timeout_secs` 指定 ——
    /// 客户端默认 600s，对摘要过长，故显式收紧。
    pub async fn call_v1_internal_auxiliary(
        &self,
        method: &str,
        access_token: &str,
        mut body: Value,
        account_id: Option<&str>,
        timeout_secs: u64,
    ) -> Result<Value, String> {
        Self::finalize_request_body(method, &mut body);
        let (client, _proxy_in_flight_guard) = self.try_acquire_client_lease(account_id).await?;
        let mut last_error = String::new();

        let candidate_endpoints = self
            .endpoint_health
            .get_ordered_endpoints(&V1_INTERNAL_BASE_URL_FALLBACKS);

        for base_url in candidate_endpoints.iter() {
            let url = Self::build_url(base_url, method, None);

            let response = match client
                .post(&url)
                .header("Authorization", format!("Bearer {}", access_token))
                .header("Content-Type", "application/json")
                .timeout(Duration::from_secs(timeout_secs))
                .json(&body)
                .send()
                .await
            {
                Ok(response) => response,
                Err(e) => {
                    self.endpoint_health.mark_failure(base_url);
                    tracing::warn!(
                        endpoint = %url,
                        error = %e,
                        "Auxiliary v1internal request failed, trying next endpoint"
                    );
                    last_error = format!("request to {} failed: {}", url, e);
                    continue;
                }
            };

            let status = response.status();
            if !status.is_success() {
                let text = response.text().await.unwrap_or_default();
                last_error = format!("{} returned {}: {}", url, status, text);

                // 与主请求路径同一判定：408 / 404 / 5xx 以及 sandbox 400 换端点；
                // 其余状态说明请求本身有问题，直接终止，不做无效重试。
                if !Self::should_try_next_endpoint_for_url(status, base_url) {
                    tracing::error!(
                        error = %last_error,
                        "Auxiliary v1internal request failed with non-retryable status (non-server fault)"
                    );
                    return Err(last_error);
                }
                self.endpoint_health.mark_failure(base_url);
                tracing::warn!(
                    endpoint = %url,
                    status = %status,
                    "Auxiliary v1internal request returned retryable status, trying next endpoint"
                );
                continue;
            }

            self.endpoint_health.mark_success(base_url);
            return response
                .json()
                .await
                .map_err(|e| format!("failed to parse response from {}: {}", url, e));
        }

        let final_err = if last_error.is_empty() {
            "no v1internal endpoint available".to_string()
        } else {
            last_error
        };
        tracing::error!(
            error = %final_err,
            "Auxiliary v1internal request failed across all endpoints (non-server fault)"
        );
        Err(final_err)
    }
}

/// 派生确定性 UUID 格式的客户端窗口 Session ID (RFC 4122 v4 格式)
#[allow(dead_code)]
fn derive_session_uuid(seed: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"antigravity-session-v1:");
    hasher.update(seed.as_bytes());
    let hash = hasher.finalize();
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-4{:01x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        hash[0], hash[1], hash[2], hash[3],
        hash[4], hash[5],
        hash[6] & 0x0f, hash[7],
        (hash[8] & 0x3f) | 0x80, hash[9],
        hash[10], hash[11], hash[12], hash[13], hash[14], hash[15]
    )
}

#[cfg(test)]
#[path = "prompt_rewrite_tests.rs"]
mod prompt_rewrite_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_url() {
        let base_url = "https://cloudcode-pa.googleapis.com/v1internal";

        let url1 = UpstreamClient::build_url(base_url, "generateContent", None);
        assert_eq!(
            url1,
            "https://cloudcode-pa.googleapis.com/v1internal:generateContent"
        );

        let url2 = UpstreamClient::build_url(base_url, "streamGenerateContent", Some("alt=sse"));
        assert_eq!(
            url2,
            "https://cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn test_endpoint_health_all_healthy_preserves_order() {
        let tracker = EndpointHealthTracker::new(Duration::from_secs(60));
        let endpoints = ["ep1", "ep2", "ep3"];
        let ordered = tracker.get_ordered_endpoints(&endpoints);
        assert_eq!(ordered, vec!["ep1", "ep2", "ep3"]);
    }

    #[test]
    fn test_endpoint_health_single_failure_moves_to_back() {
        let tracker = EndpointHealthTracker::new(Duration::from_secs(60));
        let endpoints = ["daily", "sandbox", "prod"];
        tracker.mark_failure("daily");

        let ordered = tracker.get_ordered_endpoints(&endpoints);
        assert_eq!(ordered, vec!["sandbox", "prod", "daily"]);
    }

    #[test]
    fn test_endpoint_health_two_failures_prioritizes_healthy() {
        let tracker = EndpointHealthTracker::new(Duration::from_secs(60));
        let endpoints = ["daily", "sandbox", "prod"];
        tracker.mark_failure("daily");
        tracker.mark_failure("sandbox");

        let ordered = tracker.get_ordered_endpoints(&endpoints);
        assert_eq!(ordered[0], "prod");
        assert_eq!(ordered.len(), 3);
        assert!(ordered.contains(&"daily"));
        assert!(ordered.contains(&"sandbox"));
    }

    #[test]
    fn test_endpoint_health_success_clears_failure() {
        let tracker = EndpointHealthTracker::new(Duration::from_secs(60));
        let endpoints = ["daily", "sandbox", "prod"];
        tracker.mark_failure("daily");
        assert_eq!(
            tracker.get_ordered_endpoints(&endpoints),
            vec!["sandbox", "prod", "daily"]
        );

        tracker.mark_success("daily");
        assert_eq!(
            tracker.get_ordered_endpoints(&endpoints),
            vec!["daily", "sandbox", "prod"]
        );
    }

    #[test]
    fn test_endpoint_health_all_failed_preserves_all_endpoints() {
        let tracker = EndpointHealthTracker::new(Duration::from_secs(60));
        let endpoints = ["daily", "sandbox", "prod"];
        tracker.mark_failure("daily");
        tracker.mark_failure("sandbox");
        tracker.mark_failure("prod");

        let ordered = tracker.get_ordered_endpoints(&endpoints);
        assert_eq!(ordered.len(), 3);
        assert!(ordered.contains(&"daily"));
        assert!(ordered.contains(&"sandbox"));
        assert!(ordered.contains(&"prod"));
    }

    #[test]
    fn test_endpoint_health_cooldown_expiry() {
        let tracker = EndpointHealthTracker::new(Duration::from_millis(10));
        let endpoints = ["daily", "sandbox", "prod"];
        tracker.mark_failure("daily");
        assert_eq!(
            tracker.get_ordered_endpoints(&endpoints),
            vec!["sandbox", "prod", "daily"]
        );

        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            tracker.get_ordered_endpoints(&endpoints),
            vec!["daily", "sandbox", "prod"]
        );
    }

    #[test]
    fn test_extract_endpoint_host() {
        assert_eq!(
            extract_endpoint_host("https://daily-cloudcode-pa.googleapis.com/v1internal"),
            "daily-cloudcode-pa.googleapis.com"
        );
        assert_eq!(
            extract_endpoint_host(
                "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist"
            ),
            "daily-cloudcode-pa.googleapis.com"
        );
        assert_eq!(
            extract_endpoint_host(
                "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:fetchAvailableModels"
            ),
            "daily-cloudcode-pa.sandbox.googleapis.com"
        );
        assert_eq!(
            extract_endpoint_host(
                "https://cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse"
            ),
            "cloudcode-pa.googleapis.com"
        );
        assert_eq!(
            extract_endpoint_host("daily-cloudcode-pa.googleapis.com"),
            "daily-cloudcode-pa.googleapis.com"
        );
    }

    #[test]
    fn test_endpoint_health_cross_api_sharing() {
        let tracker = EndpointHealthTracker::new(Duration::from_secs(60));
        let base_endpoints = [
            "https://daily-cloudcode-pa.googleapis.com/v1internal",
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal",
            "https://cloudcode-pa.googleapis.com/v1internal",
        ];
        let load_project_endpoints = [
            "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:loadCodeAssist",
            "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
        ];

        // 模拟 loadCodeAssist 发现 daily 和 sandbox 故障
        tracker.mark_failure("https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist");
        tracker.mark_failure(
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:loadCodeAssist",
        );

        // 验证主聊天请求端点立即动态重排，优先走健康的 prod
        let ordered_base = tracker.get_ordered_endpoints(&base_endpoints);
        assert_eq!(
            ordered_base[0],
            "https://cloudcode-pa.googleapis.com/v1internal"
        );

        // 验证其他 API (如 loadCodeAssist 本身) 也同步重排
        let ordered_load = tracker.get_ordered_endpoints(&load_project_endpoints);
        assert_eq!(
            ordered_load[0],
            "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist"
        );

        // 模拟 prod 成功
        tracker.mark_success("https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist");
        assert!(tracker.is_healthy("https://cloudcode-pa.googleapis.com/v1internal"));
    }

    #[test]
    fn upload_prefers_healthy_sandbox_when_primary_in_cooldown() {
        let tracker = EndpointHealthTracker::new(Duration::from_secs(60));
        // 主端点故障、Sandbox 健康
        tracker.mark_failure(V1_INTERNAL_BASE_URL_DAILY);

        // 默认策略：冷却中的主端点仍在健康 Sandbox 之前（探活主端点）
        let default_order = tracker.get_ordered_endpoints(&V1_INTERNAL_BASE_URL_FALLBACKS);
        assert_eq!(
            default_order,
            vec![V1_INTERNAL_BASE_URL_DAILY, V1_INTERNAL_BASE_URL_SANDBOX]
        );

        // 上传重请求：健康 Sandbox 优先，避免把大 body 再传一遍到已知故障的主端点
        let upload_order =
            tracker.get_ordered_endpoints_with_preference(&V1_INTERNAL_BASE_URL_FALLBACKS, true);
        assert_eq!(
            upload_order,
            vec![V1_INTERNAL_BASE_URL_SANDBOX, V1_INTERNAL_BASE_URL_DAILY]
        );
    }

    #[test]
    fn classify_send_stage_terminal_marks_upload_even_when_last_endpoint_is_sandbox() {
        use crate::proxy::pipeline::terminal::UpstreamTerminal;

        // 1. 常规请求 (has_next_for_send_stage=true, large_body=false) 在首个端点 Daily 失败：
        //    不打终态标记，允许继续回退到第二个端点 Sandbox。
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::UploadStalled,
                false,
                true,
                false,
                false,
            ),
            None
        );

        // 2. 常规请求 (< 4MB, large_body=false) 在首个端点 (has_next_for_send_stage=true) 上传阶段触发 hard_deadline
        //    (budget_exhausted=true)：必须立即标为 Upload 终态，避免无意义进入下一端点并在 remaining_budget==0 入口被改标为 FirstByte。
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::Upload,
                true,
                true,
                false,
                false,
            ),
            Some(UpstreamTerminal::Upload)
        );
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::Upload,
                true,
                true,
                false,
                true,
            ),
            Some(UpstreamTerminal::Upload)
        );

        // 3. 第二个（也是最后一个）端点是 Sandbox (has_next_for_send_stage=false, is_sandbox=true)：
        //    必须打上 Upload / UploadStalled 终态标记，防止外层退化为跨账号重传。
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::UploadStalled,
                false,
                false,
                false,
                true,
            ),
            Some(UpstreamTerminal::UploadStalled)
        );
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::Upload,
                false,
                false,
                true,
                true,
            ),
            Some(UpstreamTerminal::Upload)
        );
    }

    #[test]
    fn classify_send_stage_terminal_marks_await_first_byte_across_daily_and_sandbox() {
        use crate::proxy::pipeline::terminal::UpstreamTerminal;

        // 1. 主端点 Daily (is_sandbox=false) 首字预算耗尽：即使后面还有 Sandbox (has_next=true)，
        //    也必须立即标为 FirstByte 终态，避免带着残余的几秒预算去 Sandbox 白白重传并在末尾丢标记。
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::AwaitFirstByte,
                true,
                true,
                false,
                false,
            ),
            Some(UpstreamTerminal::FirstByte)
        );

        // 2. 主端点 Daily (is_sandbox=false) 发生传输层断连 (budget_exhausted=false)：
        //    当后面仍有 Sandbox 可尝试 (has_next=true) 时不打终态，允许立即回退到 Sandbox。
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::AwaitFirstByte,
                false,
                true,
                false,
                false,
            ),
            None
        );

        // 3. 若 Sandbox 作为首选端点被尝试 (is_sandbox=true, has_next=true) 且首字超时：
        //    不打终态，允许回退到主端点 Daily。
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::AwaitFirstByte,
                true,
                true,
                false,
                true,
            ),
            None
        );

        // 4. 末尾端点是 Sandbox (has_next=false, is_sandbox=true)：
        //    无论首字超时还是传输断连，都必须打上 FirstByte / TransportReset 终态标记，
        //    防止外层 handler 因丢失标记误走非终态分支而冷却账号、强制换号并改绑 CacheFirst 会话。
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::AwaitFirstByte,
                true,
                false,
                false,
                true,
            ),
            Some(UpstreamTerminal::FirstByte)
        );
        assert_eq!(
            UpstreamClient::classify_send_stage_terminal(
                false,
                SendStage::AwaitFirstByte,
                false,
                false,
                false,
                true,
            ),
            Some(UpstreamTerminal::TransportReset)
        );
    }

    #[test]
    fn test_v1_internal_fallbacks_order_prioritizes_daily_over_sandbox() {
        assert_eq!(
            V1_INTERNAL_BASE_URL_FALLBACKS,
            [V1_INTERNAL_BASE_URL_DAILY, V1_INTERNAL_BASE_URL_SANDBOX,]
        );
    }

    #[test]
    fn test_should_try_next_endpoint_for_url() {
        use rquest::StatusCode;

        // 标准可重试状态码（所有端点均适用）
        assert!(should_try_next_endpoint_for_url(
            StatusCode::REQUEST_TIMEOUT,
            "https://cloudcode-pa.googleapis.com/v1internal"
        ));
        assert!(should_try_next_endpoint_for_url(
            StatusCode::NOT_FOUND,
            "https://daily-cloudcode-pa.googleapis.com/v1internal"
        ));
        assert!(should_try_next_endpoint_for_url(
            StatusCode::INTERNAL_SERVER_ERROR,
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal"
        ));

        // 400 Bad Request：仅在 Sandbox 端点标记为可重试以回退 Prod，非 Sandbox 端点直接终止
        assert!(should_try_next_endpoint_for_url(
            StatusCode::BAD_REQUEST,
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal"
        ));
        assert!(!should_try_next_endpoint_for_url(
            StatusCode::BAD_REQUEST,
            "https://daily-cloudcode-pa.googleapis.com/v1internal"
        ));
        assert!(!should_try_next_endpoint_for_url(
            StatusCode::BAD_REQUEST,
            "https://cloudcode-pa.googleapis.com/v1internal"
        ));
    }

    #[test]
    fn test_is_sandbox_endpoint() {
        assert!(is_sandbox_endpoint(
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal"
        ));
        assert!(is_sandbox_endpoint(
            "daily-cloudcode-pa.sandbox.googleapis.com"
        ));
        assert!(!is_sandbox_endpoint(
            "https://daily-cloudcode-pa.googleapis.com/v1internal"
        ));
        assert!(!is_sandbox_endpoint("daily-cloudcode-pa.googleapis.com"));
        assert!(!is_sandbox_endpoint(
            "https://cloudcode-pa.googleapis.com/v1internal"
        ));
    }

    #[test]
    fn test_endpoint_health_sandbox_never_leapfrogs_primary_daily() {
        let tracker = EndpointHealthTracker::new(Duration::from_secs(60));
        let endpoints = [
            "https://daily-cloudcode-pa.googleapis.com/v1internal",
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal",
        ];

        // 场景 1: 两个端点均健康，Daily 始终在首位
        assert_eq!(
            tracker.get_ordered_endpoints(&endpoints),
            vec![
                "https://daily-cloudcode-pa.googleapis.com/v1internal",
                "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal",
            ]
        );

        // 场景 2: Daily 偶发抖动进入冷却期
        // 核心铁律（非毒化恢复）：Daily 绝不能被降级到沙箱之后！
        // 否则非美 IP 用户会在下一个请求中因沙箱 400 Location not supported 或网络阻断而全军覆没！
        tracker.mark_failure("https://daily-cloudcode-pa.googleapis.com/v1internal");
        assert_eq!(
            tracker.get_ordered_endpoints(&endpoints),
            vec![
                "https://daily-cloudcode-pa.googleapis.com/v1internal",
                "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal",
            ],
            "沙箱端点绝不能抢占 Daily 主端点首位！"
        );

        // 场景 3: Daily 恢复成功，标记健康
        tracker.mark_success("https://daily-cloudcode-pa.googleapis.com/v1internal");
        assert_eq!(
            tracker.get_ordered_endpoints(&endpoints),
            vec![
                "https://daily-cloudcode-pa.googleapis.com/v1internal",
                "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal",
            ]
        );

        // 场景 4: Sandbox 发生故障时施加至少 300s 隔离观察期
        tracker.mark_failure("https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal");
        assert!(
            !tracker.is_healthy("https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal"),
            "沙箱端点在故障后必须进入冷却隔离期"
        );
    }

    #[test]
    fn test_is_model_capacity_exhausted() {
        use rquest::StatusCode;

        let err_503 = r#"{"error":{"code":503,"message":"No capacity available for model gemini-3.8-flash-high on the server","status":"UNAVAILABLE","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"MODEL_CAPACITY_EXHAUSTED"}]}}"#;
        assert!(UpstreamClient::is_model_capacity_exhausted(
            StatusCode::SERVICE_UNAVAILABLE,
            err_503
        ));
        assert!(UpstreamClient::is_model_capacity_exhausted(
            StatusCode::GATEWAY_TIMEOUT,
            err_503
        ));

        let err_500 = r#"{"error":{"code":500,"message":"Internal server error"}}"#;
        assert!(!UpstreamClient::is_model_capacity_exhausted(
            StatusCode::INTERNAL_SERVER_ERROR,
            err_500
        ));

        let err_200 = r#"ok"#;
        assert!(!UpstreamClient::is_model_capacity_exhausted(
            StatusCode::OK,
            err_200
        ));
    }

    fn default_upload_cfg() -> crate::proxy::config::UploadTimeoutConfig {
        crate::proxy::config::UploadTimeoutConfig::default()
    }

    #[test]
    fn test_upload_budget_adaptive_manual_and_caps() {
        let cfg = default_upload_cfg();

        // 1) 小文本：预算收敛在 5~10s 级别，保留小请求的快速故障切换能力
        let (small, small_source) = UpstreamClient::calculate_upload_budget_secs(1024, &cfg, None);
        assert_eq!(small_source, UploadBudgetSource::AdaptiveSize);
        assert_eq!(small, 5, "small body budget should clamp to minimum 5s");

        // 2) 47.4MB 大视频：公式 请求体大小 ÷ 上传带宽 × (1 + 额外等待系数)
        // 47_374_672 / 100_000 ≈ 473.7s * 1.4 ≈ 663s (min_upload_mbps=0.8)
        let big = 47_374_672usize;
        let (big_budget, _) = UpstreamClient::calculate_upload_budget_secs(big, &cfg, None);
        assert!(
            big_budget >= 650 && big_budget <= 680,
            "47MB body budget should be around 660-670s with 0.8Mbps, got {big_budget}"
        );

        // 3) 实测快于声明下限：只作参考，预算不得收紧（现场 8.77MB 被 15s 掐断的根因）
        let (fast_budget, fast_source) =
            UpstreamClient::calculate_upload_budget_secs(big, &cfg, Some(1000 * 1024));
        assert_eq!(fast_source, UploadBudgetSource::AdaptiveSize);
        assert_eq!(fast_budget, big_budget);

        // 4) 实测慢于声明下限：说明声明值不可信，按实测放宽而不是按声明值硬等
        let (slow_budget, slow_source) =
            UpstreamClient::calculate_upload_budget_secs(big, &cfg, Some(8 * 1024));
        assert_eq!(slow_source, UploadBudgetSource::AdaptiveObserved);
        assert!(slow_budget > big_budget);
    }

    #[test]
    fn test_upload_budget_never_shrinks_below_declared_floor() {
        // 现场回归（8.77MB / kind=image / budget_source=adaptive_observed_speed）：
        // 存量配置 min_upload_mbps=2.0，被动 EWMA 被测成 ~850KB/s，旧实现据此把预算收紧到 15s；
        // 而这条请求真实上行只有 437KB/s、完整传输需要 20s+，于是在 6.55MB 处被掐断，
        // 并被打包成 504 upstream_network_error（看起来像上游网络故障，实际是本地预算先到）。
        let cfg = crate::proxy::config::UploadTimeoutConfig {
            min_upload_mbps: 2.0,
            ..Default::default()
        };
        let body = 8_772_751usize;

        // 1) 实测比声明下限更快：预算取声明下限一侧（≈50s），8.77MB 才有完整传输窗口
        let (budget, source) =
            UpstreamClient::calculate_upload_budget_secs(body, &cfg, Some(850 * 1024));
        assert!(budget >= 50, "budget={budget}s source={source:?}");
        assert_eq!(source, UploadBudgetSource::AdaptiveSize);

        // 2) 实测比声明下限更慢（如走慢代理）：按实测放宽到能传完
        let (slow_budget, slow_source) =
            UpstreamClient::calculate_upload_budget_secs(body, &cfg, Some(100 * 1024));
        assert!(slow_budget >= 119, "slow budget={slow_budget}s");
        assert_eq!(slow_source, UploadBudgetSource::AdaptiveObserved);
    }

    #[test]
    fn test_first_byte_budget_merges_ttft_and_media_offsets() {
        let cfg = default_upload_cfg();
        let stream_cfg = crate::proxy::config::get_stream_timeout_config();

        // 统一首字延迟：文字基准（用户 TTFT 与自适应取大后封顶）
        let text = UpstreamClient::calculate_first_byte_wait_secs(
            PayloadMediaKind::TextChat,
            0,
            &cfg,
            &stream_cfg,
            1024,
            false,
        );
        assert!((15..=MAX_FIRST_BYTE_BUDGET_SECS).contains(&text));

        // 媒体增量：图片 +45、视频 +60、辅助 -30
        let image = UpstreamClient::calculate_first_byte_wait_secs(
            PayloadMediaKind::Image,
            0,
            &cfg,
            &stream_cfg,
            1024,
            false,
        );
        let video = UpstreamClient::calculate_first_byte_wait_secs(
            PayloadMediaKind::Video,
            0,
            &cfg,
            &stream_cfg,
            1024,
            false,
        );
        let other = UpstreamClient::calculate_first_byte_wait_secs(
            PayloadMediaKind::Other,
            0,
            &cfg,
            &stream_cfg,
            1024,
            false,
        );
        assert_eq!(image, (text + 45).min(MAX_FIRST_BYTE_CEILING_SECS));
        assert_eq!(video, (text + 60).min(MAX_FIRST_BYTE_CEILING_SECS));
        assert_eq!(other, text.saturating_sub(30).max(15));
        assert!(other < text && text < image && image <= video);

        // 次要端点：加时增量减半，负增量保持原值（否则辅助接口语义反转）
        let image_fallback = UpstreamClient::calculate_first_byte_wait_secs(
            PayloadMediaKind::Image,
            1,
            &cfg,
            &stream_cfg,
            1024,
            false,
        );
        assert_eq!(
            image_fallback,
            (text + 45 / 2).min(MAX_FIRST_BYTE_CEILING_SECS)
        );
        let other_fallback = UpstreamClient::calculate_first_byte_wait_secs(
            PayloadMediaKind::Other,
            1,
            &cfg,
            &stream_cfg,
            1024,
            false,
        );
        assert_eq!(other_fallback, other);

        // 容量枯竭：固定 15s 快速探活
        assert_eq!(
            UpstreamClient::calculate_first_byte_wait_secs(
                PayloadMediaKind::Video,
                0,
                &cfg,
                &stream_cfg,
                1024,
                true
            ),
            15
        );

        // 大上下文：自适应下限抬升，不会被默认值压死
        let huge_body = 3_500_000usize;
        let huge = UpstreamClient::calculate_first_byte_wait_secs(
            PayloadMediaKind::TextChat,
            0,
            &cfg,
            &stream_cfg,
            huge_body,
            false,
        );
        assert!(huge >= MAX_FIRST_BYTE_BUDGET_SECS);

        // header_wait_secs 已废弃：不再抬高统一 TTFT 预算
        let raised = crate::proxy::config::UploadTimeoutConfig {
            header_wait_secs: 200,
            ..cfg.clone()
        };
        assert_eq!(
            UpstreamClient::calculate_first_byte_wait_secs(
                PayloadMediaKind::TextChat,
                0,
                &raised,
                &stream_cfg,
                1024,
                false
            ),
            text
        );

        // 端点预算共享：总预算 = 上传×端点数 + 一份首字预算，而非逐端点相乘
        let small_plan = UpstreamClient::plan_upstream_timeouts_with_observed(
            PayloadMediaKind::TextChat,
            1024,
            &cfg,
            None,
        );
        assert!(!small_plan.large_body);
        assert_eq!(
            small_plan.endpoint_attempt_limit,
            V1_INTERNAL_BASE_URL_FALLBACKS.len()
        );
        assert_eq!(small_plan.first_byte_total_secs, text);
        assert_eq!(
            small_plan.total_budget_secs,
            (small_plan.upload_budget_secs * small_plan.endpoint_attempt_limit as u64
                + small_plan.first_byte_total_secs)
                .min(MAX_CLIENT_SAFE_TOTAL_BUDGET_SECS)
        );
        assert_eq!(
            small_plan.stall_secs, 45,
            "stall_secs must not be squeezed down by small body upload budget"
        );

        // 重放护栏阈值（4MB）以上的大请求体，即便声明带宽极高，上传预算也有 15s 保底，
        // 且 stall_secs 不被上传预算挤压（停滞判定与传输预算解耦）
        let very_fast_cfg = crate::proxy::config::UploadTimeoutConfig {
            min_upload_mbps: 100.0,
            ..cfg.clone()
        };
        let gated_plan = UpstreamClient::plan_upstream_timeouts_with_observed(
            PayloadMediaKind::TextChat,
            crate::proxy::pipeline::budget::REPLAY_GUARD_BODY_BYTES,
            &very_fast_cfg,
            None,
        );
        assert_eq!(
            gated_plan.upload_budget_secs, 15,
            ">=4MB bodies keep 15s floor"
        );
        assert_eq!(gated_plan.stall_secs, 45);

        // 大体积请求默认仅允许 1 个端点，抑制同一大 body 重传放大
        let big_plan = UpstreamClient::plan_upstream_timeouts_with_observed(
            PayloadMediaKind::Video,
            cfg.large_body_threshold_bytes() + 1,
            &cfg,
            None,
        );
        assert!(big_plan.large_body);
        assert_eq!(big_plan.endpoint_attempt_limit, 1);
        assert_eq!(big_plan.stall_secs, 45);
        assert!(big_plan.total_budget_secs >= big_plan.upload_budget_secs);

        // 大上下文/大 token 数不再单独触发“大 body”端点限制：上传成本只看字节数。
        // 1MB/155k tokens 的 agent 请求仍应允许端点回退（Daily -> Sandbox）。
        let text_1mb = UpstreamClient::plan_upstream_timeouts_with_observed(
            PayloadMediaKind::TextChat,
            1024 * 1024,
            &cfg,
            None,
        );
        assert!(!text_1mb.large_body);
        assert_eq!(
            text_1mb.endpoint_attempt_limit,
            V1_INTERNAL_BASE_URL_FALLBACKS.len()
        );
    }

    #[test]
    fn test_connect_timeout_config() {
        let cfg = crate::proxy::config::UploadTimeoutConfig::default();
        assert_eq!(cfg.connect_secs, 10);
        assert!(cfg.http2_keepalive_enabled);

        let normalized = crate::proxy::config::UploadTimeoutConfig {
            connect_secs: 0,
            ..cfg
        }
        .normalized();
        assert_eq!(normalized.connect_secs, 3);
    }

    #[test]
    fn test_base_client_builder_respects_http2_keepalive_toggle() {
        let _guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_abv = std::env::var_os("ABV_HTTP2_KEEPALIVE");
        let prev_antigravity = std::env::var_os("ANTIGRAVITY_HTTP2_KEEPALIVE");

        std::env::remove_var("ANTIGRAVITY_HTTP2_KEEPALIVE");
        std::env::set_var("ABV_HTTP2_KEEPALIVE", "1");
        assert!(UpstreamClient::build_client_internal(None).is_ok());

        std::env::set_var("ABV_HTTP2_KEEPALIVE", "0");
        assert!(UpstreamClient::build_client_internal(None).is_ok());

        match prev_abv {
            Some(v) => std::env::set_var("ABV_HTTP2_KEEPALIVE", v),
            None => std::env::remove_var("ABV_HTTP2_KEEPALIVE"),
        }
        match prev_antigravity {
            Some(v) => std::env::set_var("ANTIGRAVITY_HTTP2_KEEPALIVE", v),
            None => std::env::remove_var("ANTIGRAVITY_HTTP2_KEEPALIVE"),
        }
    }

    #[test]
    fn test_upload_stage_terminal_marker_roundtrip() {
        let msg = format!(
            "{}Upstream send failed (stage=upload, body_len=47374672)",
            UPLOAD_STAGE_TERMINAL_MARKER
        );
        assert!(is_upload_stage_failure(&msg));
        assert!(!is_upload_stage_failure("ordinary network error"));
        assert_eq!(
            strip_internal_markers(&msg),
            "Upstream send failed (stage=upload, body_len=47374672)"
        );
    }

    #[test]
    fn test_upload_progress_tracks_consumed_bytes_and_throughput() {
        let progress = UploadProgress::new(100);
        assert!(!progress.is_finished());
        // 尚未开始传输时没有传输预算计时，仅靠停滞检测兜底
        assert!(progress.elapsed_since_first_byte().is_none());

        progress.record(40);
        assert!(progress.elapsed_since_first_byte().is_some());
        let (sent, finished, _) = progress.snapshot();
        assert_eq!(sent, 40);
        assert!(!finished);

        progress.record(60);
        let (sent, finished, _) = progress.snapshot();
        assert_eq!(sent, 100);
        assert!(finished);

        // 平均速度样本
        let bps = progress
            .completed_throughput_bps(std::time::Duration::from_secs(2))
            .expect("throughput sample");
        assert_eq!(bps, 50);

        // 样本过短时不计入估计，避免瞬时抖动污染全局 EWMA
        assert!(progress
            .completed_throughput_bps(std::time::Duration::from_millis(100))
            .is_none());
        reset_upload_throughput_estimate();
        assert!(current_upload_throughput_bps().is_none());
        record_upload_throughput_sample(4 * 1024 * 1024, std::time::Duration::from_secs(2));
        assert!(current_upload_throughput_bps().is_some());

        // 5~30KB/s 的慢速样本必须进入 EWMA；此前 `<32KB/s` 被丢弃，
        // 导致 5s 固定预算永远学不到现场真实上行。
        reset_upload_throughput_estimate();
        observe_upload_throughput(5 * 1024);
        assert_eq!(current_upload_throughput_bps(), Some(5 * 1024));
        reset_upload_throughput_estimate();
        observe_upload_throughput(1024);
        assert!(
            current_upload_throughput_bps().is_none(),
            "samples below the 4KB/s floor must stay ignored"
        );
        reset_upload_throughput_estimate();
    }

    #[test]
    fn first_byte_wait_respects_extended_ttft_opt_in() {
        let cfg = default_upload_cfg();
        let capped = crate::proxy::config::StreamTimeoutConfig {
            initial_ttft_secs: 600,
            gateway_request_budget_secs: 900,
            allow_extended_ttft_budget: false,
            ..Default::default()
        };
        assert_eq!(
            UpstreamClient::calculate_first_byte_wait_secs(
                PayloadMediaKind::TextChat,
                0,
                &cfg,
                &capped,
                1024,
                false,
            ),
            MAX_FIRST_BYTE_BUDGET_SECS
        );

        let extended = crate::proxy::config::StreamTimeoutConfig {
            initial_ttft_secs: 600,
            gateway_request_budget_secs: 900,
            allow_extended_ttft_budget: true,
            ..Default::default()
        };
        assert_eq!(
            UpstreamClient::calculate_first_byte_wait_secs(
                PayloadMediaKind::TextChat,
                0,
                &cfg,
                &extended,
                1024,
                false,
            ),
            600
        );
        assert_eq!(
            UpstreamClient::calculate_first_byte_wait_secs(
                PayloadMediaKind::Video,
                0,
                &cfg,
                &extended,
                1024,
                false,
            ),
            660
        );
    }

    #[test]
    fn test_parse_http2_client_shards_defaults_and_clamps() {
        assert_eq!(parse_http2_client_shards(None), DEFAULT_HTTP2_CLIENT_SHARDS);
        assert_eq!(
            parse_http2_client_shards(Some("")),
            DEFAULT_HTTP2_CLIENT_SHARDS
        );
        assert_eq!(
            parse_http2_client_shards(Some("invalid")),
            DEFAULT_HTTP2_CLIENT_SHARDS
        );
        assert_eq!(
            parse_http2_client_shards(Some("0")),
            MIN_HTTP2_CLIENT_SHARDS
        );
        assert_eq!(parse_http2_client_shards(Some("1")), 1);
        assert_eq!(parse_http2_client_shards(Some(" 6 ")), 6);
        assert_eq!(
            parse_http2_client_shards(Some("99")),
            MAX_HTTP2_CLIENT_SHARDS
        );
    }

    #[test]
    fn test_sharded_client_pool_reuses_shard_zero_when_sequential() {
        let pool = ShardedClientPool::build_with(4, || Ok(Client::new())).expect("4-shard pool");
        assert_eq!(pool.len(), 4);
        assert_eq!(pool.in_flight_counts(), vec![0, 0, 0, 0]);

        for _ in 0..5 {
            let lease = pool.acquire();
            assert_eq!(lease.shard_index(), 0);
            assert_eq!(pool.in_flight_counts(), vec![1, 0, 0, 0]);
            drop(lease);
            assert_eq!(pool.in_flight_counts(), vec![0, 0, 0, 0]);
        }
    }

    #[test]
    fn test_sharded_client_pool_balances_concurrent_leases_and_reclaims_on_drop() {
        let pool = ShardedClientPool::build_with(4, || Ok(Client::new())).expect("4-shard pool");

        let l0 = pool.acquire();
        let l1 = pool.acquire();
        let l2 = pool.acquire();
        let l3 = pool.acquire();
        assert_eq!(
            [
                l0.shard_index(),
                l1.shard_index(),
                l2.shard_index(),
                l3.shard_index()
            ],
            [0, 1, 2, 3]
        );
        assert_eq!(pool.in_flight_counts(), vec![1, 1, 1, 1]);

        let l4 = pool.acquire();
        let l5 = pool.acquire();
        let l6 = pool.acquire();
        let l7 = pool.acquire();
        assert_eq!(
            [
                l4.shard_index(),
                l5.shard_index(),
                l6.shard_index(),
                l7.shard_index()
            ],
            [0, 1, 2, 3]
        );
        assert_eq!(pool.in_flight_counts(), vec![2, 2, 2, 2]);

        // Release both leases on shard 1; the next acquire must claim freed shard 1.
        drop(l1);
        drop(l5);
        assert_eq!(pool.in_flight_counts(), vec![2, 0, 2, 2]);

        let reused = pool.acquire();
        assert_eq!(reused.shard_index(), 1);
        assert_eq!(pool.in_flight_counts(), vec![2, 1, 2, 2]);

        drop((l0, l2, l3, l4, l6, l7, reused));
        assert_eq!(pool.in_flight_counts(), vec![0, 0, 0, 0]);
    }

    #[tokio::test]
    async fn test_upstream_client_acquire_client_shards_and_survives_hot_reload() {
        let upstream = UpstreamClient::new_with_shards(None, None, 4);

        let (l0, _) = upstream
            .try_acquire_client_lease(None)
            .await
            .expect("shard 0");
        let (l1, _) = upstream
            .try_acquire_client_lease(None)
            .await
            .expect("shard 1");
        let (l2, _) = upstream
            .try_acquire_client_lease(None)
            .await
            .expect("shard 2");
        let (l3, _) = upstream
            .try_acquire_client_lease(None)
            .await
            .expect("shard 3");
        assert_eq!(
            [
                l0.shard_index(),
                l1.shard_index(),
                l2.shard_index(),
                l3.shard_index()
            ],
            [0, 1, 2, 3]
        );

        // Compatibility get_client/acquire_client must not leak an in-flight lease.
        let _compat_client = upstream.get_client(None).await;
        let _compat_acquired = upstream.acquire_client(None).await;
        {
            let pool = upstream.default_client.read().await;
            assert_eq!(pool.in_flight_counts(), vec![1, 1, 1, 1]);
        }

        // Hot-reload swaps the pool cleanly while existing leases remain valid.
        upstream.rebuild_default_client(None).await;
        let (fresh, _) = upstream
            .try_acquire_client_lease(None)
            .await
            .expect("fresh shard 0");
        assert_eq!(fresh.shard_index(), 0);

        drop((l0, l1, l2, l3, fresh));
        let pool = upstream.default_client.read().await;
        assert_eq!(pool.in_flight_counts(), vec![0, 0, 0, 0]);
    }

    #[tokio::test]
    async fn test_upstream_client_isolates_pools_per_account_and_hot_reloads() {
        let upstream = UpstreamClient::new_with_shards(None, None, 2);

        let (lease_a1, _) = upstream
            .try_acquire_client_lease(Some("acct-alpha"))
            .await
            .expect("acct-alpha lease 1");
        let (lease_b1, _) = upstream
            .try_acquire_client_lease(Some("acct-beta"))
            .await
            .expect("acct-beta lease 1");
        let (lease_a2, _) = upstream
            .try_acquire_client_lease(Some("  acct-alpha  "))
            .await
            .expect("acct-alpha lease 2");

        let pool_a = upstream
            .client_cache
            .get(&ClientCacheKey {
                account_scope: "acct-alpha".to_string(),
                proxy_id: None,
                skip_tls_verify: false,
            })
            .expect("acct-alpha pool cached")
            .clone();
        let pool_b = upstream
            .client_cache
            .get(&ClientCacheKey {
                account_scope: "acct-beta".to_string(),
                proxy_id: None,
                skip_tls_verify: false,
            })
            .expect("acct-beta pool cached")
            .clone();

        assert!(
            !Arc::ptr_eq(&pool_a, &pool_b),
            "distinct accounts must never share the same HTTP/2 client pool"
        );
        assert_eq!(upstream.client_cache.len(), 2);
        // Second concurrent lease for acct-alpha spreads across shard 1 of acct-alpha's own pool.
        assert_eq!(lease_a1.shard_index(), 0);
        assert_eq!(lease_a2.shard_index(), 1);
        assert_eq!(lease_b1.shard_index(), 0);
        drop((lease_a1, lease_a2, lease_b1));

        // Hot-reloading default upstream proxy must evict per-account default pools.
        upstream.rebuild_default_client(None).await;
        assert!(
            upstream.client_cache.is_empty(),
            "rebuild_default_client must evict cached per-account default pools"
        );
    }

    #[tokio::test]
    async fn sandbox_uberproxy_403_marks_sandbox_unhealthy_and_preserves_primary_error() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let daily_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let daily_addr = daily_listener.local_addr().unwrap();
        let sandbox_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sandbox_addr = sandbox_listener.local_addr().unwrap();

        let daily_hits = Arc::new(AtomicUsize::new(0));
        let sandbox_hits = Arc::new(AtomicUsize::new(0));

        // Mock Daily：接受连接后直接断开，模拟传输层断连
        let daily_hits_task = Arc::clone(&daily_hits);
        let daily_server = tokio::spawn(async move {
            for _ in 0..2 {
                if let Ok((stream, _)) = daily_listener.accept().await {
                    daily_hits_task.fetch_add(1, Ordering::SeqCst);
                    drop(stream);
                }
            }
        });

        // Mock Sandbox：返回 Google ÜberProxy Sandbox Service Lockdown HTML 403
        let sandbox_hits_task = Arc::clone(&sandbox_hits);
        let sandbox_server = tokio::spawn(async move {
            let html = "<!DOCTYPE html><html><head><title>&Uuml;berProxy: Error 403</title></head><body><p>Error Code 69: Access to this sandbox service has been restricted to Google-internal users under Sandbox Service Lockdown. See go/service-lockdown.</p><a id=\"columbo403-link\" href=\"https://columbo403.corp.google.com/up403?acl_name=uberproxy&amp;client=203.0.113.1\">Debug</a></body></html>";
            let raw_resp = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            if let Ok((mut stream, _)) = sandbox_listener.accept().await {
                sandbox_hits_task.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(raw_resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let http_client = Client::builder()
            .no_proxy()
            .resolve("daily-cloudcode-pa.googleapis.com", daily_addr)
            .resolve("daily-cloudcode-pa.sandbox.googleapis.com", sandbox_addr)
            .build()
            .unwrap();

        let upstream = UpstreamClient {
            default_client: RwLock::new(Arc::new(ShardedClientPool::from_clients(vec![
                http_client,
            ]))),
            default_proxy_config: RwLock::new(None),
            proxy_pool: None,
            client_cache: DashMap::new(),
            shard_count: 1,
            user_agent_override: RwLock::new(None),
            endpoint_health: EndpointHealthTracker::new(Duration::from_secs(30)),
        };

        let daily_url = format!(
            "http://daily-cloudcode-pa.googleapis.com:{}/v1internal",
            daily_addr.port()
        );
        let sandbox_url = format!(
            "http://daily-cloudcode-pa.sandbox.googleapis.com:{}/v1internal",
            sandbox_addr.port()
        );
        let endpoints = [daily_url.as_str(), sandbox_url.as_str()];

        let payload = serde_json::json!({
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "hello" }] }
                ]
            }
        });

        let first_err = match upstream
            .call_v1_internal_with_headers_on_endpoints(
                &endpoints,
                None,
                "generateContent",
                "test-token",
                payload.clone(),
                None,
                std::collections::HashMap::new(),
                None,
            )
            .await
        {
            Ok(res) => panic!(
                "Sandbox ÜberProxy 403 must not return Ok(status={}) over primary error",
                res.response.status()
            ),
            Err(err) => err,
        };

        assert!(
            !upstream.endpoint_health.is_healthy(&sandbox_url),
            "Sandbox must be marked unhealthy after ÜberProxy 403"
        );
        assert!(
            upstream.endpoint_health.is_in_lockdown(&sandbox_url),
            "Sandbox must enter lockdown cooldown after ÜberProxy 403"
        );
        assert!(
            first_err.contains("daily-cloudcode-pa.googleapis.com"),
            "returned error must preserve primary Daily transport error: {first_err}"
        );
        assert!(
            first_err.contains(TRANSPORT_RESET_TERMINAL_MARKER),
            "restored primary transport error should retain transport_reset terminal marker: {first_err}"
        );
        assert_eq!(daily_hits.load(Ordering::SeqCst), 1);
        assert_eq!(sandbox_hits.load(Ordering::SeqCst), 1);

        // 第二次请求：Sandbox 已在 lockdown 冷却中，主端点断连后应直接跳过 Sandbox 不再撞墙
        let second_err = match upstream
            .call_v1_internal_with_headers_on_endpoints(
                &endpoints,
                None,
                "generateContent",
                "test-token",
                payload,
                None,
                std::collections::HashMap::new(),
                None,
            )
            .await
        {
            Ok(res) => panic!(
                "second call should preserve primary transport error and skip locked sandbox, got status={}",
                res.response.status()
            ),
            Err(err) => err,
        };
        assert!(second_err.contains("daily-cloudcode-pa.googleapis.com"));
        assert_eq!(daily_hits.load(Ordering::SeqCst), 2);
        assert_eq!(
            sandbox_hits.load(Ordering::SeqCst),
            1,
            "locked-down Sandbox must not be hit repeatedly"
        );

        daily_server.abort();
        sandbox_server.abort();
    }

    #[tokio::test]
    async fn sandbox_business_403_marks_unhealthy_but_preserves_response_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let sandbox_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sandbox_addr = sandbox_listener.local_addr().unwrap();

        let json_body = r#"{"error":{"code":403,"message":"Access denied to models/gemini-3-pro","status":"PERMISSION_DENIED"}}"#;
        let server = tokio::spawn(async move {
            let raw_resp = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                json_body.len(),
                json_body
            );
            if let Ok((mut stream, _)) = sandbox_listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(raw_resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let http_client = Client::builder()
            .no_proxy()
            .resolve("daily-cloudcode-pa.sandbox.googleapis.com", sandbox_addr)
            .build()
            .unwrap();

        let upstream = UpstreamClient {
            default_client: RwLock::new(Arc::new(ShardedClientPool::from_clients(vec![
                http_client,
            ]))),
            default_proxy_config: RwLock::new(None),
            proxy_pool: None,
            client_cache: DashMap::new(),
            shard_count: 1,
            user_agent_override: RwLock::new(None),
            endpoint_health: EndpointHealthTracker::new(Duration::from_secs(30)),
        };

        let sandbox_url = format!(
            "http://daily-cloudcode-pa.sandbox.googleapis.com:{}/v1internal",
            sandbox_addr.port()
        );
        let endpoints = [sandbox_url.as_str()];

        let payload = serde_json::json!({
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "hello" }] }
                ]
            }
        });

        let result = upstream
            .call_v1_internal_with_headers_on_endpoints(
                &endpoints,
                None,
                "generateContent",
                "test-token",
                payload,
                None,
                std::collections::HashMap::new(),
                None,
            )
            .await
            .expect("normal business 403 must still be returned to caller");

        assert_eq!(result.response.status(), StatusCode::FORBIDDEN);
        assert!(
            !upstream.endpoint_health.is_healthy(&sandbox_url),
            "Sandbox 403 must still mark sandbox unhealthy"
        );
        assert!(
            !upstream.endpoint_health.is_in_lockdown(&sandbox_url),
            "normal business 403 must not trigger lockdown state"
        );
        let body = result.response.text().await.unwrap();
        assert_eq!(body, json_body);

        server.abort();
    }

    #[tokio::test]
    async fn sandbox_403_body_read_disconnect_propagates_transport_error_instead_of_403() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let sandbox_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sandbox_addr = sandbox_listener.local_addr().unwrap();

        // Mock Sandbox：返回 403 响应头但声明的 Content-Length 远大于实际写入字节后直接断连
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = sandbox_listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let partial = "HTTP/1.1 403 Forbidden\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 512\r\nConnection: close\r\n\r\n<!DOCTYPE html><title>partial";
                let _ = stream.write_all(partial.as_bytes()).await;
                let _ = stream.flush().await;
                drop(stream);
            }
        });

        let http_client = Client::builder()
            .no_proxy()
            .resolve("daily-cloudcode-pa.sandbox.googleapis.com", sandbox_addr)
            .build()
            .unwrap();

        let upstream = UpstreamClient {
            default_client: RwLock::new(Arc::new(ShardedClientPool::from_clients(vec![
                http_client,
            ]))),
            default_proxy_config: RwLock::new(None),
            proxy_pool: None,
            client_cache: DashMap::new(),
            shard_count: 1,
            user_agent_override: RwLock::new(None),
            endpoint_health: EndpointHealthTracker::new(Duration::from_secs(30)),
        };

        let sandbox_url = format!(
            "http://daily-cloudcode-pa.sandbox.googleapis.com:{}/v1internal",
            sandbox_addr.port()
        );
        let endpoints = [sandbox_url.as_str()];

        let payload = serde_json::json!({
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "hello" }] }
                ]
            }
        });

        let err = match upstream
            .call_v1_internal_with_headers_on_endpoints(
                &endpoints,
                None,
                "generateContent",
                "test-token",
                payload,
                None,
                std::collections::HashMap::new(),
                None,
            )
            .await
        {
            Ok(res) => panic!(
                "truncated Sandbox 403 body read must propagate transport error instead of Ok(status={})",
                res.response.status()
            ),
            Err(err) => err,
        };

        assert!(
            err.contains(TRANSPORT_RESET_TERMINAL_MARKER),
            "Sandbox 403 body read failure must carry transport_reset terminal marker: {err}"
        );
        assert!(
            err.contains("403 body read failed"),
            "error should explain Sandbox 403 body read failure: {err}"
        );
        assert!(
            !upstream.endpoint_health.is_healthy(&sandbox_url),
            "Sandbox must be marked unhealthy after 403 body read disconnect"
        );
        assert!(
            !upstream.endpoint_health.is_in_lockdown(&sandbox_url),
            "mid-body disconnect must not be classified as confirmed lockdown"
        );

        server.abort();
    }

    #[tokio::test]
    async fn sandbox_403_body_read_disconnect_after_primary_failure_preserves_transport_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let daily_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let daily_addr = daily_listener.local_addr().unwrap();
        let sandbox_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sandbox_addr = sandbox_listener.local_addr().unwrap();

        let daily_server = tokio::spawn(async move {
            if let Ok((stream, _)) = daily_listener.accept().await {
                drop(stream);
            }
        });
        let sandbox_server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = sandbox_listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let partial = "HTTP/1.1 403 Forbidden\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 512\r\nConnection: close\r\n\r\n<!DOCTYPE html><title>partial";
                let _ = stream.write_all(partial.as_bytes()).await;
                let _ = stream.flush().await;
                drop(stream);
            }
        });

        let http_client = Client::builder()
            .no_proxy()
            .resolve("daily-cloudcode-pa.googleapis.com", daily_addr)
            .resolve("daily-cloudcode-pa.sandbox.googleapis.com", sandbox_addr)
            .build()
            .unwrap();

        let upstream = UpstreamClient {
            default_client: RwLock::new(Arc::new(ShardedClientPool::from_clients(vec![
                http_client,
            ]))),
            default_proxy_config: RwLock::new(None),
            proxy_pool: None,
            client_cache: DashMap::new(),
            shard_count: 1,
            user_agent_override: RwLock::new(None),
            endpoint_health: EndpointHealthTracker::new(Duration::from_secs(30)),
        };

        let daily_url = format!(
            "http://daily-cloudcode-pa.googleapis.com:{}/v1internal",
            daily_addr.port()
        );
        let sandbox_url = format!(
            "http://daily-cloudcode-pa.sandbox.googleapis.com:{}/v1internal",
            sandbox_addr.port()
        );
        let endpoints = [daily_url.as_str(), sandbox_url.as_str()];

        let payload = serde_json::json!({
            "request": {
                "contents": [
                    { "role": "user", "parts": [{ "text": "hello" }] }
                ]
            }
        });

        let err = match upstream
            .call_v1_internal_with_headers_on_endpoints(
                &endpoints,
                None,
                "generateContent",
                "test-token",
                payload,
                None,
                std::collections::HashMap::new(),
                None,
            )
            .await
        {
            Ok(res) => panic!(
                "fallback Sandbox 403 body read disconnect must not return Ok(status={})",
                res.response.status()
            ),
            Err(err) => err,
        };

        assert!(
            err.contains(TRANSPORT_RESET_TERMINAL_MARKER),
            "combined error must retain transport_reset terminal marker: {err}"
        );
        assert!(
            err.contains("daily-cloudcode-pa.googleapis.com"),
            "combined error must preserve primary Daily transport failure: {err}"
        );
        assert!(
            err.contains("403 body read failed"),
            "combined error must preserve Sandbox 403 body read failure detail: {err}"
        );
        assert!(!upstream.endpoint_health.is_healthy(&sandbox_url));

        daily_server.abort();
        sandbox_server.abort();
    }

    #[tokio::test]
    async fn enterprise_license_sends_converted_body_without_quota_project_header() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let expected: usize = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse().unwrap())
                        })
                        .unwrap();
                    if body.len() >= expected {
                        break;
                    }
                }
                assert!(n > 0, "client closed before sending the full request");
            }
            let payload = r#"{"candidates":[]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(raw).unwrap()
        });

        let upstream = UpstreamClient {
            default_client: RwLock::new(Arc::new(ShardedClientPool::from_clients(vec![
                Client::builder().no_proxy().build().unwrap(),
            ]))),
            default_proxy_config: RwLock::new(None),
            proxy_pool: None,
            client_cache: DashMap::new(),
            shard_count: 1,
            user_agent_override: RwLock::new(None),
            endpoint_health: EndpointHealthTracker::new(Duration::from_secs(30)),
        };
        let license = crate::proxy::upstream::business_ai_code::EnterpriseLicense {
            project_id: "corp-project".into(),
            user_tier: "gcp-ge-plus-tier".into(),
            location: "global".into(),
        };
        let endpoint = format!("http://{addr}/v1beta/projects/corp-project/locations/global");

        let result = tokio::time::timeout(
            Duration::from_secs(10),
            upstream.call_v1_internal_with_headers_on_endpoints(
                &[endpoint.as_str()],
                Some(&license),
                "generateContent",
                "test-token",
                serde_json::json!({
                    "project": "corp-project",
                    "model": "gemini-4-carbon-medium",
                    "request": {
                        "contents": [{ "role": "user", "parts": [{ "text": "hello" }] }],
                        "sessionId": "s1"
                    }
                }),
                None,
                std::collections::HashMap::new(),
                None,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result.response.status(), StatusCode::OK);

        let raw = server.await.unwrap();
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        assert!(head
            .starts_with("POST /v1beta/projects/corp-project/locations/global:generateContent "));
        assert!(!head.to_ascii_lowercase().contains("x-goog-user-project"));
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["aicode"]["experience"], "gemini-4-carbon-medium");
        assert_eq!(body["entitlement"]["userTier"], "gcp-ge-plus-tier");
        for field in ["project", "model", "request", "sessionId", "requestId"] {
            assert!(body.get(field).is_none(), "unexpected field {field}");
        }
    }
}
