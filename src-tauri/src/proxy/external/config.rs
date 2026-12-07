use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 外部 API 渠道支持的协议类型（与本地四大入口协议对齐）
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ExternalProtocol {
    #[default]
    OpenaiChat,
    OpenaiResponses,
    Anthropic,
    Gemini,
}

impl ExternalProtocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenaiChat => "openai_chat",
            Self::OpenaiResponses => "openai_responses",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Self::OpenaiChat => "OpenAI",
            Self::OpenaiResponses => "Responses",
            Self::Anthropic => "Claude",
            Self::Gemini => "Gemini",
        }
    }
}

/// 外部请求出站代理模式
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EgressProxyMode {
    /// 继承当前反代服务原有出口（proxy_pool / upstream_proxy）
    #[default]
    Inherit,
    /// 绑定 proxy_pool 中指定节点 ID
    BoundProxy,
    /// 直连（不走代理）
    Direct,
}

/// 渠道内的单条 API Key
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExternalApiKey {
    #[serde(default = "generate_key_id")]
    pub id: String,
    pub key: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// 单渠道下的模型配置条目
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExternalModelEntry {
    /// 对外暴露及客户端请求的模型名称（不含渠道自动前缀，或已带前缀）
    pub alias: String,
    /// 发往上游的真实模型名称（空字符串时回退为 alias）
    #[serde(default)]
    pub upstream_model: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub expose_in_list: bool,
    /// 单模型优先级覆盖（为空时继承所属渠道的 priority）
    #[serde(default)]
    pub priority_override: Option<i32>,
    /// 可选覆盖 max_tokens / max_output_tokens
    #[serde(default)]
    pub max_tokens_override: Option<u32>,
    /// 可选覆盖请求超时（秒）
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

impl ExternalModelEntry {
    pub fn effective_upstream_model(&self) -> &str {
        let trimmed = self.upstream_model.trim();
        if trimmed.is_empty() {
            self.alias.trim()
        } else {
            trimmed
        }
    }
}

/// 外部 API 渠道配置
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExternalProvider {
    #[serde(default = "generate_provider_id")]
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub protocol: ExternalProtocol,
    pub base_url: String,
    /// 可选控制台 / API Key 管理页面网址（用于界面快速进入）
    #[serde(default)]
    pub console_url: Option<String>,
    #[serde(default)]
    pub api_keys: Vec<ExternalApiKey>,
    #[serde(default)]
    pub egress_mode: EgressProxyMode,
    #[serde(default)]
    pub bound_proxy_id: Option<String>,
    #[serde(default)]
    pub custom_headers: HashMap<String, String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// 渠道默认优先级（数值越高越优先；默认 50，原生默认 100）
    #[serde(default = "default_provider_priority")]
    pub priority: i32,
    /// 同优先级加权轮询权重
    #[serde(default = "default_weight")]
    pub weight: u32,
    /// 可选模型名前缀（如 "or/"）
    #[serde(default)]
    pub model_prefix: Option<String>,
    #[serde(default)]
    pub models: Vec<ExternalModelEntry>,
    /// 可选标签（如 "中转", "官转"）
    #[serde(default)]
    pub tags: Vec<String>,
    /// 最近测活时间戳（秒）
    #[serde(default)]
    pub last_check_at: Option<i64>,
    /// 最近测活延迟（毫秒）
    #[serde(default)]
    pub last_latency_ms: Option<u64>,
    /// 最近一次错误信息
    #[serde(default)]
    pub last_error: Option<String>,
    /// 健康状态: unknown | healthy | error
    #[serde(default = "default_status_unknown")]
    pub status: String,
}

/// 规范化外部渠道 Base URL：自动补全缺失的 http://，移除末尾斜杠，仅允许 http/https 协议
pub fn normalize_external_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Base URL is empty".to_string());
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{}", trimmed)
    };
    let parsed =
        url::Url::parse(&with_scheme).map_err(|e| format!("Invalid Base URL '{}': {}", raw, e))?;
    match parsed.scheme() {
        "http" | "https" => Ok(with_scheme),
        other => Err(format!(
            "Unsupported Base URL scheme '{}': only http and https are allowed",
            other
        )),
    }
}

impl ExternalProvider {
    pub fn is_local_endpoint(&self) -> bool {
        let Ok(normalized) = normalize_external_base_url(&self.base_url) else {
            return false;
        };
        if let Ok(parsed) = url::Url::parse(&normalized) {
            if let Some(host) = parsed.host_str() {
                let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
                return h == "localhost"
                    || h == "127.0.0.1"
                    || h == "::1"
                    || h == "0.0.0.0"
                    || h == "host.docker.internal";
            }
        }
        false
    }

    pub fn has_usable_credentials(&self) -> bool {
        self.api_keys
            .iter()
            .any(|k| k.enabled && !k.key.trim().is_empty())
            || self.is_local_endpoint()
    }

    pub fn effective_model_aliases<'a>(&'a self, entry: &'a ExternalModelEntry) -> Vec<String> {
        let alias = entry.alias.trim();
        if alias.is_empty() {
            return Vec::new();
        }
        let mut names = vec![alias.to_string()];
        if let Some(prefix) = self.model_prefix.as_deref().map(str::trim) {
            if !prefix.is_empty() {
                let prefixed = format!("{}{}", prefix, alias);
                if !prefixed.eq_ignore_ascii_case(alias) {
                    names.push(prefixed);
                }
            }
        }
        names
    }

    pub fn display_model_name(&self, entry: &ExternalModelEntry) -> String {
        let alias = entry.alias.trim();
        if let Some(prefix) = self.model_prefix.as_deref().map(str::trim) {
            if !prefix.is_empty() && !alias.starts_with(prefix) {
                return format!("{}{}", prefix, alias);
            }
        }
        alias.to_string()
    }
}

/// 按模型分配优先级的单个目标项
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelRouteTarget {
    /// 目标标识：`"native"` 表示原生 Antigravity 账号池，`"provider:<provider_id>"` 表示指定外部渠道
    pub target: String,
    /// 优先级（数值越高越优先）
    #[serde(default = "default_provider_priority")]
    pub priority: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// 按模型维度的优先级与回退规则
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelPriorityRule {
    /// 模型名或通配模式（如 `claude-opus-4-6`、`deepseek-*`、`*`）
    pub model: String,
    /// 有序/带优先级的路由目标列表
    #[serde(default)]
    pub targets: Vec<ModelRouteTarget>,
    /// 当前目标返回 429/5xx/无配额/网络错误时是否自动降级到下一优先级目标
    #[serde(default = "default_true")]
    pub fallback_on_error: bool,
}

/// 外部 API 聚合模块完整配置（持久化在 ProxyConfig.external_api）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExternalApiConfig {
    /// 模块总开关（默认关闭，可在设置页按需加载启用）
    #[serde(default)]
    pub enabled: bool,
    /// 未配置模型级规则时，原生 Antigravity 账号池的默认优先级（默认 100）
    #[serde(default = "default_native_priority")]
    pub default_native_priority: i32,
    /// 同名模型未显式禁用回退时，是否默认允许跨原生/外部故障转移
    #[serde(default = "default_true")]
    pub default_fallback_on_error: bool,
    /// 外部 API 渠道列表
    #[serde(default)]
    pub providers: Vec<ExternalProvider>,
    /// 按模型分配的优先级规则列表
    #[serde(default)]
    pub model_priorities: Vec<ModelPriorityRule>,
}

impl Default for ExternalApiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            default_native_priority: default_native_priority(),
            default_fallback_on_error: true,
            providers: Vec::new(),
            model_priorities: Vec::new(),
        }
    }
}

impl ExternalApiConfig {
    /// 应用环境变量覆盖（保证 Headless/CLI 一致性）
    pub fn effective(&self) -> Self {
        let mut cfg = self.clone();
        if let Some(flag) = parse_bool_env("ANTIGRAVITY_EXTERNAL_API_MODULE")
            .or_else(|| parse_bool_env("ABV_EXTERNAL_API_MODULE"))
        {
            cfg.enabled = flag;
        }
        cfg
    }
}

fn parse_bool_env(name: &str) -> Option<bool> {
    let val = std::env::var(name).ok()?;
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn default_true() -> bool {
    true
}

fn default_provider_priority() -> i32 {
    50
}

fn default_native_priority() -> i32 {
    100
}

fn default_weight() -> u32 {
    1
}

fn default_status_unknown() -> String {
    "unknown".to_string()
}

fn generate_provider_id() -> String {
    format!("ext_{}", uuid::Uuid::new_v4().simple())
}

fn generate_key_id() -> String {
    format!("key_{}", uuid::Uuid::new_v4().simple())
}
