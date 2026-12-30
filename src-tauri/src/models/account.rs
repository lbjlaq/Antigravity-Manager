use super::{quota::QuotaData, token::TokenData};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub(crate) fn default_priority() -> u8 {
    50
}

pub(crate) fn validate_priority(priority: u8) -> Result<(), String> {
    if !(1..=100).contains(&priority) {
        return Err("priority must be an integer between 1 and 100".to_string());
    }
    Ok(())
}

pub(crate) fn deserialize_priority<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u8, D::Error> {
    let priority = u8::deserialize(deserializer)?;
    validate_priority(priority).map_err(serde::de::Error::custom)?;
    Ok(priority)
}

const MAX_MODEL_PRIORITY_KEY_LEN: usize = 128;
const MAX_MODEL_PRIORITY_ENTRIES: usize = 256;

pub(crate) fn is_valid_model_priority_key(key: &str) -> bool {
    if key.is_empty() || key.len() > MAX_MODEL_PRIORITY_KEY_LEN {
        return false;
    }
    let bytes = key.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() || key.contains("..") || key.ends_with('/') {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'@'))
}

pub(crate) fn validate_model_priorities(
    priorities: &HashMap<String, u8>,
) -> Result<HashMap<String, u8>, String> {
    if priorities.len() > MAX_MODEL_PRIORITY_ENTRIES {
        return Err(format!(
            "too many model priority overrides ({} > {})",
            priorities.len(),
            MAX_MODEL_PRIORITY_ENTRIES
        ));
    }
    let mut normalized = HashMap::with_capacity(priorities.len());
    for (raw_key, &value) in priorities {
        validate_priority(value)?;
        let key = raw_key.trim().to_ascii_lowercase();
        if !is_valid_model_priority_key(&key) {
            return Err(format!(
                "invalid model priority key '{}': expected 'gemini', 'claude', or a valid model identifier",
                raw_key
            ));
        }
        if normalized.insert(key.clone(), value).is_some() {
            return Err(format!(
                "duplicate model priority key '{}' after normalization",
                key
            ));
        }
    }
    Ok(normalized)
}

pub(crate) fn deserialize_model_priorities<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<HashMap<String, u8>, D::Error> {
    let raw = Option::<HashMap<String, u8>>::deserialize(deserializer)?.unwrap_or_default();
    validate_model_priorities(&raw).map_err(serde::de::Error::custom)
}

pub(crate) fn deserialize_optional_model_priorities<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<HashMap<String, u8>>, D::Error> {
    let raw = Option::<HashMap<String, u8>>::deserialize(deserializer)?;
    match raw {
        Some(map) => validate_model_priorities(&map)
            .map(Some)
            .map_err(serde::de::Error::custom),
        None => Ok(None),
    }
}

/// Map any requested or normalized model identifier to its canonical scheduling priority family ("gemini" or "claude").
pub(crate) fn resolve_model_priority_group(
    target_model: &str,
    normalized_target: &str,
) -> &'static str {
    let norm = normalized_target.trim().to_ascii_lowercase();
    let raw = target_model.trim().to_ascii_lowercase();
    if norm == "claude"
        || norm.contains("claude")
        || norm.starts_with("gpt")
        || raw.contains("claude")
        || raw.starts_with("gpt")
    {
        "claude"
    } else {
        "gemini"
    }
}

/// 账号级模型访问策略模式 (Fixes #4004)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ModelAccessMode {
    #[default]
    All,
    Allow,
    Deny,
}

/// 账号级模型访问控制规则配置
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ModelAccessRule {
    #[serde(default)]
    pub mode: ModelAccessMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<String>,
}

impl ModelAccessRule {
    /// Aliases may grant access, but a deny rule always checks the actual target too.
    pub fn allows_request(&self, requested_model: &str, resolved_model: Option<&str>) -> bool {
        let req_clean = requested_model
            .trim()
            .strip_prefix("models/")
            .unwrap_or(requested_model.trim());
        let res_clean = resolved_model
            .map(|m| m.trim().strip_prefix("models/").unwrap_or(m.trim()))
            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case(req_clean));

        match self.mode {
            crate::models::account::ModelAccessMode::All => true,
            crate::models::account::ModelAccessMode::Allow => {
                self.allows(req_clean) || res_clean.is_some_and(|r| self.allows(r))
            }
            crate::models::account::ModelAccessMode::Deny => {
                self.allows(req_clean) && res_clean.is_none_or(|r| self.allows(r))
            }
        }
    }

    /// 判定指定模型是否满足该账号的模型访问规则
    pub fn allows(&self, model: &str) -> bool {
        match self.mode {
            ModelAccessMode::All => true,
            ModelAccessMode::Allow => {
                if self.patterns.is_empty() {
                    false
                } else {
                    self.patterns.iter().any(|p| wildcard_match(p, model))
                }
            }
            ModelAccessMode::Deny => {
                if self.patterns.is_empty() {
                    true
                } else {
                    !self.patterns.iter().any(|p| wildcard_match(p, model))
                }
            }
        }
    }
}

/// 高性能通用通配符匹配算法（支持 `*` 匹配零或多个字符、`?` 匹配单个字符，大小写不敏感，O(1) 辅助内存，零堆分配）
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p_bytes = pattern.trim().as_bytes();
    let t_bytes = text.trim().as_bytes();
    let mut p_idx = 0;
    let mut t_idx = 0;
    let mut star_idx = None;
    let mut match_idx = 0;

    while t_idx < t_bytes.len() {
        if p_idx < p_bytes.len()
            && (p_bytes[p_idx] == b'?'
                || p_bytes[p_idx].to_ascii_lowercase() == t_bytes[t_idx].to_ascii_lowercase())
        {
            p_idx += 1;
            t_idx += 1;
        } else if p_idx < p_bytes.len() && p_bytes[p_idx] == b'*' {
            star_idx = Some(p_idx);
            match_idx = t_idx;
            p_idx += 1;
        } else if let Some(star) = star_idx {
            p_idx = star + 1;
            match_idx += 1;
            t_idx = match_idx;
        } else {
            return false;
        }
    }

    while p_idx < p_bytes.len() && p_bytes[p_idx] == b'*' {
        p_idx += 1;
    }

    p_idx == p_bytes.len()
}

/// Iteratively strip known thinking/tier suffixes (e.g. `gemini-4-hydrogen-tiered-high`
/// -> `gemini-4-hydrogen-tiered` -> `gemini-4-hydrogen`).
fn strip_all_tier_suffixes(model: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut cur = model.trim().to_ascii_lowercase();
    for _ in 0..4 {
        let next =
            crate::proxy::common::model_mapping::strip_tier_suffix(&cur).to_ascii_lowercase();
        if next.is_empty() || next == cur {
            break;
        }
        chain.push(next.clone());
        cur = next;
    }
    chain
}

/// Resolve the effective scheduling priority (1-100; lower wins) for an account.
///
/// Precedence (most specific to least specific):
/// 1. Exact requested model ID (e.g. `gemini-3.8-flash-high`, `claude-opus-5-5-high`)
/// 2. Tier-stripped / image-variant base model IDs (e.g. `gemini-4-argon`, `claude-opus-5-5`,
///    `gemini-3.8-flash`, `gemini-3.1-flash-image`)
/// 3. Normalized standard ID (and its tier-stripped base) when more specific than the coarse family
/// 4. Coarse model-family override (`"gemini"` or `"claude"`)
/// 5. Account default `base_priority`
pub(crate) fn resolve_effective_model_priority(
    base_priority: u8,
    model_priorities: &HashMap<String, u8>,
    target_model: &str,
    normalized_target: &str,
) -> u8 {
    if model_priorities.is_empty() {
        return base_priority;
    }

    let raw = target_model.trim().to_ascii_lowercase();
    let norm = normalized_target.trim().to_ascii_lowercase();
    let family = resolve_model_priority_group(&raw, &norm);

    if !raw.is_empty() && raw != family {
        if let Some(&p) = model_priorities.get(&raw) {
            return p;
        }
    }

    if !raw.is_empty() {
        for base in strip_all_tier_suffixes(&raw) {
            if base != family {
                if let Some(&p) = model_priorities.get(&base) {
                    return p;
                }
            }
        }
        let img_base = crate::proxy::common::model_mapping::strip_image_variant_suffix(&raw)
            .to_ascii_lowercase();
        if !img_base.is_empty() && img_base != raw && img_base != family {
            if let Some(&p) = model_priorities.get(&img_base) {
                return p;
            }
        }
    }

    if !norm.is_empty() && norm != raw && norm != family {
        if let Some(&p) = model_priorities.get(&norm) {
            return p;
        }
        for base in strip_all_tier_suffixes(&norm) {
            if base != family {
                if let Some(&p) = model_priorities.get(&base) {
                    return p;
                }
            }
        }
    }

    if let Some(&p) = model_priorities.get(family) {
        return p;
    }

    base_priority
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveLimitStatus {
    pub model: String,
    pub status: u16,
    pub reason: String,
    pub until: i64,
    pub detected_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 上游封禁证据（如 TOS_VIOLATION）。
///
/// 控制面端点（`loadCodeAssist` / `fetchAvailableModels` /
/// `retrieveUserQuotaSummary` / `countTokens`）对被 TOS 封禁的账号仍会返回 200；
/// 只有数据面推理端点（`v1internal:generateContent` / `streamGenerateContent`）
/// 会在鉴权层返回 403。因此封禁探测必须发送最小推理请求，且配额刷新成功
/// 绝不能作为解封依据；只有数据面探针恢复 2xx 后才可清除封禁。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountBanInfo {
    /// 上游 reason code，如 `TOS_VIOLATION`。
    pub code: String,
    /// 上游返回的可读错误消息。
    pub message: String,
    /// 申诉链接（若上游提供）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appeal_url: Option<String>,
}

impl AccountBanInfo {
    /// 判断一次上游响应是否属于账号级封禁。
    ///
    /// 只接受 403；429/5xx/网络错误都属于「状态未知」，绝不能据此封号。
    pub fn classify_upstream(status: u16, body: &str) -> Option<Self> {
        if status != 403 {
            return None;
        }
        Self::classify_text(body)
    }

    /// 从 403 响应体（原始 JSON 或已拼接的日志文本）中识别封禁证据。
    pub fn classify_text(body: &str) -> Option<Self> {
        let lower = body.to_lowercase();

        // 只保留高置信、账号级 TOS 封禁信号。`suspicious_activity`、泛化的
        // `third-party`、临时 `account is locked` 等词会把风控/验证 403 误升级为
        // 永久封禁；新增关键词前必须先用真实封禁样本验证并补负向测试。
        const BAN_REASON_CODES: [&str; 8] = [
            "tos_violation",
            "terms_of_service_violation",
            "policy_violation",
            "abuse_detected",
            "account_suspended",
            "account_banned",
            "user_disabled",
            "account_disabled",
        ];
        const BAN_PHRASES: [&str; 6] = [
            "violation of terms of service",
            "violation of the terms of service",
            "service has been disabled in this account",
            "account has been suspended",
            "account is suspended",
            "account has been disabled",
        ];

        let reason_code = BAN_REASON_CODES
            .iter()
            .find(|code| lower.contains(*code))
            .map(|code| (*code).to_string());
        let has_phrase = BAN_PHRASES.iter().any(|phrase| lower.contains(*phrase));

        if reason_code.is_none() && !has_phrase {
            return None;
        }

        let mut message: Option<String> = None;
        let mut code = reason_code;
        let mut appeal_url: Option<String> = None;

        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(body) {
            Self::extract_from_json(&parsed, &mut message, &mut code, &mut appeal_url);

            // 部分上游会把内层 JSON 序列化进 error 字符串。
            if let Some(inner) = parsed.get("error").and_then(|value| value.as_str()) {
                if let Ok(inner_parsed) = serde_json::from_str::<serde_json::Value>(inner) {
                    Self::extract_from_json(
                        &inner_parsed,
                        &mut message,
                        &mut code,
                        &mut appeal_url,
                    );
                }
            }
        }

        let fallback_message = body
            .trim()
            .strip_prefix("Forbidden (403): ")
            .unwrap_or_else(|| body.trim());
        let message = message
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| {
                if fallback_message.is_empty() {
                    "Upstream account ban detected".to_string()
                } else {
                    fallback_message.chars().take(800).collect()
                }
            });

        // JSON 解析失败（例如日志前缀拼接）时，从原始文本里兜底提取完整 URL。
        // 这里必须容忍 `https:\/\/...` 这类转义形式，且不能把查询串里的 `&` 当成终点。
        if appeal_url.is_none() {
            appeal_url = Self::extract_url_from_text(body);
        }

        Some(Self {
            code: code.unwrap_or_else(|| "BANNED".to_string()),
            message,
            appeal_url: appeal_url.map(|url| {
                url.replace("\\u0026", "&")
                    .trim()
                    .trim_end_matches(|c: char| matches!(c, ',' | '"' | '\\' | '}' | ']'))
                    .to_string()
            }),
        })
    }

    /// 从任意文本中提取完整 URL（支持 JSON 转义的 `https:\/\/...`）。
    ///
    /// 不能使用 `[^\\s"'\\]` 这类排除反斜杠的字符类：上游 JSON 常把斜杠转义成
    /// `\/`，那样会在 `https:\` 处截断，导致复制出的申诉链接不完整。
    pub fn extract_url_from_text(text: &str) -> Option<String> {
        // 优先从 appeal_url / validation_url 字段之后取 URL，避免误取错误消息里的
        // 说明性链接（例如文档首页）而不是真正的申诉/验证入口。
        let source = text
            .find("appeal_url")
            .map(|index| &text[index..])
            .or_else(|| text.find("validation_url").map(|index| &text[index..]))
            .unwrap_or(text);

        let regex = regex::Regex::new(r#"https?:\\?/\\?/[^\s"']+"#).ok()?;
        let matched = regex.find(source)?.as_str();
        let decoded = matched
            .replace("\\/", "/")
            .replace("\\u0026", "&")
            .replace("\\u003d", "=")
            .replace("&amp;", "&");
        let trimmed = decoded
            .trim_end_matches(|c: char| matches!(c, ',' | '"' | '\\' | '}' | ']' | ')' | '.'));
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            Some(trimmed.to_string())
        } else {
            None
        }
    }

    fn extract_from_json(
        parsed: &serde_json::Value,
        message: &mut Option<String>,
        code: &mut Option<String>,
        appeal_url: &mut Option<String>,
    ) {
        let error = parsed.get("error").unwrap_or(parsed);

        if message.is_none() {
            if let Some(value) = error.get("message").and_then(|value| value.as_str()) {
                *message = Some(value.to_string());
            }
        }

        if let Some(details) = error.get("details").and_then(|value| value.as_array()) {
            for detail in details {
                if let Some(reason) = detail.get("reason").and_then(|value| value.as_str()) {
                    let lower_reason = reason.to_lowercase();
                    // 只接受与封禁语义相关的 reason code，避免被
                    // SUBSCRIPTION_REQUIRED / PERMISSION_DENIED 等泛化原因覆盖。
                    if [
                        "violation",
                        "suspend",
                        "account_disabled",
                        "user_disabled",
                        "ban",
                    ]
                    .iter()
                    .any(|marker| lower_reason.contains(marker))
                    {
                        *code = Some(reason.to_string());
                    }
                }

                if appeal_url.is_none() {
                    if let Some(url) = detail
                        .get("metadata")
                        .and_then(|metadata| metadata.get("appeal_url"))
                        .and_then(|value| value.as_str())
                    {
                        *appeal_url = Some(url.to_string());
                    }
                }

                if appeal_url.is_none() {
                    if let Some(url) = detail
                        .get("links")
                        .and_then(|value| value.as_array())
                        .and_then(|links| {
                            links.iter().find_map(|link| {
                                let description = link
                                    .get("description")
                                    .and_then(|value| value.as_str())
                                    .unwrap_or_default()
                                    .to_lowercase();
                                if description.contains("appeal") {
                                    link.get("url")
                                        .and_then(|value| value.as_str())
                                        .map(|value| value.to_string())
                                } else {
                                    None
                                }
                            })
                        })
                    {
                        *appeal_url = Some(url);
                    }
                }
            }
        }

        if appeal_url.is_none() {
            if let Some(url) = error.get("appeal_url").and_then(|value| value.as_str()) {
                *appeal_url = Some(url.to_string());
            }
        }
    }
}

/// 账号锁定原因分类。
///
/// 403/封禁的持久化状态会在日配额刷新、验证解除、定向测活等多个路径里读写；
/// 统一在这里分类，避免各处用略有差异的字符串前缀判断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccountLockKind {
    /// 上游确认的账号级封禁（`banned: ...`）。
    Banned,
    /// 明确的账号级 403 锁定。
    HardForbidden,
    /// 人机验证/风控挑战，解除后应允许恢复。
    Validation,
    /// 配额保护，不是 403。
    QuotaProtection,
    /// 用户手动或其他原因。
    Manual,
}

pub(crate) fn classify_lock_reason(reason: &str) -> AccountLockKind {
    let lower = reason.trim().to_ascii_lowercase();
    if lower.starts_with("banned:") {
        return AccountLockKind::Banned;
    }
    if lower.contains("validation_required")
        || lower.contains("verify your account")
        || lower.contains("validation_url")
        || lower.contains("further action is required")
    {
        return AccountLockKind::Validation;
    }
    if lower.starts_with("forbidden (403)") || lower.contains("403 forbidden") {
        return AccountLockKind::HardForbidden;
    }
    if lower == "quota_protection" {
        return AccountLockKind::QuotaProtection;
    }
    AccountLockKind::Manual
}

/// 判定是否属于上游地区不支持（假 403 / 代理出口 IP 地区限制错误）。
/// 该类错误属于网络/代理出口层面的地区问题，不能被定性为账号本身的封禁或模型权限失效。
pub fn is_location_unsupported_error(error_text: &str) -> bool {
    let lower = error_text.to_ascii_lowercase();
    lower.contains("user location is not supported")
        || lower.contains("location not supported")
        || lower.contains("location is not supported")
        || lower.contains("location not allowed")
        || lower.contains("unsupported_location")
}

/// 判定是否属于上游端点级 / 内部网关型 403（如 Google Sandbox 的 ÜberProxy / Sandbox Service Lockdown）。
/// 该类错误由端点访问控制或内部反向代理层触发，与 OAuth 账号本身状态无关，严禁触发账号封禁或模型冻结。
pub fn is_non_account_endpoint_forbidden(error_text: &str) -> bool {
    let trimmed = error_text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();

    if lower.contains("uberproxy")
        || lower.contains("&uuml;berproxy")
        || lower.contains("überproxy")
        || lower.contains("sandbox service lockdown")
        || lower.contains("go/service-lockdown")
        || lower.contains("columbo403.corp.google.com")
        || lower.contains("columbo403-link")
        || lower.contains("acl_name=uberproxy")
        || (lower.contains("error code 69") && lower.contains("sandbox"))
    {
        return true;
    }

    // 通用 HTML 网关错误页防线：Google 内部反代/沙箱锁定 HTML 错误页绝不作为 OAuth 账号封禁依据
    let looks_like_html = lower.starts_with("<!doctype html") || lower.starts_with("<html");
    looks_like_html
        && (lower.contains("corp.google.com")
            || lower.contains("google-internal")
            || lower.contains("service-lockdown")
            || (lower.contains("error 403") && lower.contains("google"))
            || (lower.contains("403") && lower.contains("sandbox")))
}

/// 聚合守卫：判定 403 是否属于非账号级错误（出口地区限制 或 端点级/内部网关型 403）。
/// 命中时不得污染账号状态、不得写入 `forbidden_models`、不得禁用账号。
pub fn is_non_account_403_error(error_text: &str) -> bool {
    is_html_error_page(error_text)
        || is_location_unsupported_error(error_text)
        || is_non_account_endpoint_forbidden(error_text)
}

pub const MODEL_FAMILIES: [&str; 7] = ["claude", "gpt", "gemini", "o1", "o3", "o4", "imagen"];

pub(crate) fn is_html_error_page(reason: &str) -> bool {
    let lower = reason.to_lowercase();
    lower.contains("<!doctype html") || lower.contains("<html") || lower.contains("</html>")
}

/// 词边界校验模型 token 是否属于指定模型家族。
///
/// 对短家族名（`o1`/`o3`/`o4`）仅接受 token 开头词边界匹配，避免 `columbo403-link`、`foo4-bar`
/// 或 base64 片段被裸子串误识别为模型 ID。
fn matches_model_family_token(token_lower: &str, family: &str) -> bool {
    if token_lower == family {
        return true;
    }
    let has_delim_prefix = token_lower.starts_with(family)
        && token_lower[family.len()..]
            .chars()
            .next()
            .is_some_and(|c| matches!(c, '-' | '_' | '.' | '@'));
    if has_delim_prefix {
        return true;
    }
    if family.len() <= 2 {
        return false;
    }
    token_lower
        .split(|c: char| matches!(c, '-' | '_' | '.' | '@'))
        .any(|seg| seg == family)
}

/// 从任意文本 token 中清洗并提取有效的模型 ID。
/// 支持处理 Google Vertex / Cloud Code 资源路径（如 `projects/.../models/gemini-3-pro`）。
pub(crate) fn clean_model_token(token: &str) -> Option<String> {
    let token = token.trim_matches(|c: char| {
        matches!(
            c,
            '`' | '\'' | '"' | ':' | '(' | ')' | '[' | ']' | ',' | ';' | '.'
        )
    });
    // 若 token 是资源路径（如 "projects/.../locations/us/publishers/google/models/gemini-3-pro" 或 "s/gemini-3-pro"），取最后一个 `/` 后的片段
    let token = if let Some(slash_idx) = token.rfind('/') {
        &token[slash_idx + 1..]
    } else {
        token
    };
    let token = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
    if token.is_empty() {
        return None;
    }
    // 防误提取：含 `@` 的 token 是邮箱地址（如 gemini-code-assist-user-feedback@google.com），
    // 绝不能当作模型名。
    if token.contains('@') {
        return None;
    }
    // 大小写无关地按词边界/合法前缀校验是否属于已知模型家族
    let token_lower = token.to_lowercase();
    if MODEL_FAMILIES
        .iter()
        .any(|f| matches_model_family_token(&token_lower, f))
    {
        return Some(token.to_string());
    }
    None
}

/// 校验持久化或待保留的 `forbidden_models` scope 是否为合法模型标识/家族名。
///
/// PR #4259 之前的旧版本可能将 ÜberProxy HTML ID（如 `"columbo403-link"`）或报错文本中的邮箱
/// （如 `"gemini-code-assist-user-feedback@google.com"`）持久化写入 `forbidden_models`。
/// 该守卫仅识别并剔除绝对不可能是合法模型/家族的脏数据，真实模型级 403（如 `gemini-4-hydrogen`、
/// `claude-3-5-sonnet`、`claude`、`o4-mini`、`gpt-oss-120b`、`imagen` 等）保持完整不受影响。
pub(crate) fn is_valid_forbidden_model_scope(scope: &str) -> bool {
    let trimmed = scope.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('@')
        || trimmed.chars().any(char::is_whitespace)
    {
        return false;
    }
    clean_model_token(trimmed).is_some_and(|cleaned| cleaned.eq_ignore_ascii_case(trimmed))
}

/// 原地清理账号 JSON 对象中的无效 `forbidden_models` 条目，仅修改 `forbidden_models` 字段以保留并发更新。
/// 返回 `true` 表示字段发生了实际清理。
pub(crate) fn sanitize_forbidden_models_in_json(doc: &mut serde_json::Value) -> bool {
    let Some(obj) = doc.as_object_mut() else {
        return false;
    };
    let Some(arr) = obj.get("forbidden_models").and_then(|v| v.as_array()) else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    let original_len = arr.len();
    let mut seen = HashSet::new();
    let cleaned: Vec<String> = arr
        .iter()
        .filter_map(|v| v.as_str())
        .filter(|s| is_valid_forbidden_model_scope(s))
        .filter(|s| seen.insert((*s).to_string()))
        .map(str::to_string)
        .collect();
    if cleaned.len() == original_len {
        return false;
    }
    if cleaned.is_empty() {
        obj.remove("forbidden_models");
    } else {
        obj.insert("forbidden_models".to_string(), serde_json::json!(cleaned));
    }
    true
}

/// 从 403/禁用原因中提取可冻结的具体模型 scope。
///
/// 只有能明确指向模型家族或模型 token 时才返回 Some；区域/验证/配额项目/端点 HTML 网关错误等
/// 非模型级限制返回 None，避免把整号或端点 403 误记成模型级。
pub(crate) fn forbidden_model_scope(reason: &str) -> Option<String> {
    let trimmed = reason.trim();
    if is_non_account_403_error(trimmed) {
        return None;
    }

    let lower = trimmed.to_lowercase();
    if lower.contains("validation_required")
        || lower.contains("challenge")
        || lower.contains("verify your account")
        || lower.contains("user location")
        || lower.contains("location not supported")
        || lower.contains("location is not supported")
        || lower.contains("location not allowed")
        || lower.contains("quota project")
        // 账号级资格不符（如 "not eligible for Gemini Code Assist"），不是模型级 403。
        // 防止 "please email gemini-code-assist-user-feedback@google.com" 被误提取为模型名。
        || lower.contains("not eligible")
        || lower.contains("code assist")
    {
        return None;
    }

    // 1. 优先提取 "model" 或 "models/" 后的具体模型名或资源路径片段
    if let Some(idx) = lower.find("model") {
        let after_model = &lower[idx + 5..];
        let trimmed = after_model.trim_start_matches(|c: char| {
            c == ' ' || c == '\'' || c == '"' || c == ':' || c == '`' || c == '/'
        });
        let raw_token = trimmed
            .split(|c: char| c == ' ' || c == '\'' || c == '"' || c == '`' || c == ',' || c == ';')
            .next()
            .unwrap_or("");
        if let Some(cleaned) = clean_model_token(raw_token) {
            return Some(cleaned);
        }
    }

    // 2. 扫描带版本号或家族名的合法模型 token
    for raw_token in lower.split(|c: char| {
        c == ' '
            || c == '\''
            || c == '"'
            || c == '`'
            || c == ','
            || c == ';'
            || c == '('
            || c == ')'
            || c == ':'
    }) {
        if let Some(cleaned) = clean_model_token(raw_token) {
            if cleaned.contains('-') {
                return Some(cleaned);
            }
        }
    }

    // 3. Family-only scopes require an explicit denial next to the family name.
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    for family in MODEL_FAMILIES {
        let family_access_denied =
            words.windows(3).any(|window| {
                window[0] == family && window[1] == "access" && window[2] == "denied"
            }) || words.windows(4).any(|window| {
                window[0] == "access"
                    && window[1] == "to"
                    && window[2] == family
                    && window[3] == "denied"
            }) || words
                .windows(5)
                .any(|window| window == ["not", "authorized", "to", "access", family])
                || words
                    .windows(6)
                    .any(|window| window == ["do", "not", "have", "access", "to", family]);
        if family_access_denied {
            return Some(family.to_string());
        }
    }

    None
}

/// 判断单个 forbidden scope 是否覆盖目标模型。
///
/// 核心契约：
/// 1. 宽 scope 拦截具体 target（如 scope "claude" 拦截 target "claude-3-5-sonnet"）；
/// 2. 具体 scope 拦截自身及派生变体（如 scope "claude-3-5-sonnet" 拦截 target "claude-3-5-sonnet-thinking"）；
/// 3. 具体 scope 严禁逆向拦截宽泛类别（如 scope "claude-3-5-sonnet" 绝不能拦截 target "claude"）；
/// 4. 文本模型 scope 严禁误拦截生图模型（如 scope "gemini-3-pro" 绝不能拦截 "gemini-3-pro-image"）；
/// 5. 严格词边界匹配，杜绝 "gpt-4" 误拦截 "gpt-4o"。
pub(crate) fn model_scope_matches(scope: &str, model: &str) -> bool {
    let scope = scope.trim().to_lowercase();
    let target = model.trim().to_lowercase();
    if scope.is_empty() || target.is_empty() {
        return false;
    }
    let scope_base = crate::proxy::common::model_mapping::strip_tier_suffix(&scope);
    let target_base = crate::proxy::common::model_mapping::strip_tier_suffix(&target);

    // 生图变体剥离（如 -4k / -2k）
    let scope_img_base = crate::proxy::common::model_mapping::strip_image_variant_suffix(&scope);
    let target_img_base = crate::proxy::common::model_mapping::strip_image_variant_suffix(&target);

    // 文本模型严禁误伤生图模型：若 target 属于生图但 scope 并不声明生图，不匹配
    let target_is_image = target.contains("image") || target.starts_with("imagen");
    let scope_is_image = scope.contains("image") || scope.starts_with("imagen");
    if target_is_image && !scope_is_image {
        return false;
    }

    // 1. 完全相同或基名相同
    if scope == target
        || scope == target_base
        || scope_base == target
        || scope_base == target_base
        || scope_img_base == target_img_base
    {
        return true;
    }

    // 2. 目标模型以该 scope 加上词分隔符（'-' 或 '@'）为前缀
    let is_prefix_variant =
        |t: &str, s: &str| t.starts_with(&format!("{}-", s)) || t.starts_with(&format!("{}@", s));
    if is_prefix_variant(&target, &scope)
        || is_prefix_variant(&target_base, &scope)
        || is_prefix_variant(&target, &scope_base)
        || is_prefix_variant(&target_base, &scope_base)
        || is_prefix_variant(&target_img_base, &scope_img_base)
    {
        return true;
    }

    // 3. 模型家族匹配（仅当 scope 是纯家族名时允许拦截属于该家族的具体模型）
    if MODEL_FAMILIES.contains(&scope.as_str()) {
        return is_prefix_variant(&target, &scope)
            || is_prefix_variant(&target_base, &scope)
            || target == scope
            || target_base == scope;
    }

    false
}

pub(crate) fn is_model_forbidden_by_scopes(model: &str, scopes: &HashSet<String>) -> bool {
    scopes.iter().any(|scope| model_scope_matches(scope, model))
}

/// 最近一次数据面推理探针的结论。
///
/// `Unknown` 只表示本次无法判断，绝不等同于健康；账号锁仍由 `banned` /
/// `validation_blocked` / `quota.is_forbidden` 独立表达。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountProbeState {
    Healthy,
    ValidationRequired,
    Banned,
    #[default]
    Unknown,
}

/// 账号数据结构
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub name: Option<String>,
    /// Lower values are selected first when assigning a new proxy account.
    #[serde(
        default = "default_priority",
        deserialize_with = "deserialize_priority"
    )]
    pub priority: u8,
    /// Optional per-model-family ("gemini" / "claude") and per-model / series priority overrides
    /// (1-100; lower is selected first). Resolves exact model -> series/base -> family -> `priority`.
    #[serde(
        default,
        skip_serializing_if = "HashMap::is_empty",
        deserialize_with = "deserialize_model_priorities"
    )]
    pub model_priorities: HashMap<String, u8>,
    /// Optional account-level model access whitelist/blacklist rule (Fixes #4004)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_access: Option<ModelAccessRule>,
    pub token: TokenData,
    /// 可选的设备指纹，用于切换账号时固定机器信息
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_profile: Option<DeviceProfile>,
    /// 设备指纹历史（生成/采集时记录），不含基线
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_history: Vec<DeviceProfileVersion>,
    pub quota: Option<QuotaData>,
    /// Disabled accounts are ignored by the proxy token pool (e.g. revoked refresh_token -> invalid_grant).
    #[serde(default)]
    pub disabled: bool,
    /// Optional human-readable reason for disabling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    /// Unix timestamp when the account was disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_at: Option<i64>,
    /// 用户手动禁用了反代功能（与系统锁如 banned / 403 / validation 隔离）。
    /// 当系统锁解除时，若 manual_proxy_disabled 为 true，账号仍保持禁用状态。
    #[serde(default)]
    pub manual_proxy_disabled: bool,
    /// User manually disabled proxy feature (does not affect app usage).
    #[serde(default)]
    pub proxy_disabled: bool,
    /// Optional human-readable reason for proxy disabling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_disabled_reason: Option<String>,
    /// Unix timestamp when the proxy was disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_disabled_at: Option<i64>,
    /// 受配额保护禁用的模型列表 [NEW #621]
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub protected_models: HashSet<String>,
    /// 模型级 403 冻结（原始模型 ID 或模型族 token）。
    /// 与账号级 `banned` / `quota.is_forbidden` 独立：只影响对应模型，其他模型仍可调度。
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub forbidden_models: HashSet<String>,
    /// Temporary live upstream throttles observed from actual generation requests.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub live_limited_models: HashMap<String, LiveLimitStatus>,
    /// 账号级验证阻断状态。只有权威推理探针成功或用户显式解除才能清除。
    #[serde(default)]
    pub validation_blocked: bool,
    /// 验证锁的自动重探冷却截止时间，不再表示账号会自动恢复。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_blocked_until: Option<i64>,
    /// 最近一次观察到验证挑战的时间，用于诊断展示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_blocked_at: Option<i64>,
    /// 账号级验证/封禁锁版本；每次新增或更新系统锁时递增，用于拒绝旧探针解锁并发新增的锁。
    #[serde(default)]
    pub system_lock_revision: u64,
    /// [NEW] 验证阻止原因
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_blocked_reason: Option<String>,
    /// [NEW] 验证链接 URL (#1522)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_url: Option<String>,
    /// 上游已确认的账号封禁（如 TOS_VIOLATION）。
    ///
    /// 与 `disabled` / `proxy_disabled` 不同：该状态只由数据面推理探针的结果驱动，
    /// 配额刷新成功不会清除它，只有数据面推理探针恢复 2xx 才会自动解封。
    #[serde(default)]
    pub banned: bool,
    /// 封禁原因码（如 `TOS_VIOLATION`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banned_code: Option<String>,
    /// 封禁原因（上游可读错误消息）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banned_reason: Option<String>,
    /// 封禁发现时间戳。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banned_at: Option<i64>,
    /// 封禁申诉链接（若上游提供）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ban_appeal_url: Option<String>,
    /// 上次执行数据面推理探针的时间戳（无论成功、失败或结果未知）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ban_probed_at: Option<i64>,
    /// 最近一次数据面推理探针结论；旧账号缺失时按未知处理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_state: Option<AccountProbeState>,
    pub created_at: i64,
    pub last_used: i64,
    /// 绑定的代理 ID (None = 使用全局代理池)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_id: Option<String>,
    /// 代理绑定时间
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_bound_at: Option<i64>,
    /// 用户自定义标签
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_label: Option<String>,
    /// [NEW] 运行时 QoS 状态 ("suspicious" | "jailed" | "probing" | "half_open")
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos_status: Option<String>,
    /// [NEW] 运行时 QoS 冷却剩余时间 (秒)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos_reset_seconds: Option<u64>,
}

impl Account {
    pub fn new(id: String, email: String, token: TokenData) -> Self {
        let now = chrono::Utc::now().timestamp();
        Self {
            id,
            email,
            name: None,
            priority: default_priority(),
            model_priorities: HashMap::new(),
            model_access: None,
            token,
            device_profile: None,
            device_history: Vec::new(),
            quota: None,
            disabled: false,
            disabled_reason: None,
            disabled_at: None,
            manual_proxy_disabled: false,
            proxy_disabled: false,
            proxy_disabled_reason: None,
            proxy_disabled_at: None,
            protected_models: HashSet::new(),
            forbidden_models: HashSet::new(),
            live_limited_models: HashMap::new(),
            validation_blocked: false,
            validation_blocked_until: None,
            validation_blocked_at: None,
            system_lock_revision: 0,
            validation_blocked_reason: None,
            validation_url: None,
            probe_state: None,
            banned: false,
            banned_code: None,
            banned_reason: None,
            banned_at: None,
            ban_appeal_url: None,
            last_ban_probed_at: None,
            created_at: now,
            last_used: now,
            proxy_id: None,
            proxy_bound_at: None,
            custom_label: None,
            qos_status: None,
            qos_reset_seconds: None,
        }
    }

    pub fn update_last_used(&mut self) {
        self.last_used = chrono::Utc::now().timestamp();
    }

    /// 当前账号是否处于上游确认的封禁状态。
    pub fn is_banned(&self) -> bool {
        self.banned
    }

    /// 将持久化的封禁状态还原为结构化证据。
    pub fn ban_info(&self) -> Option<AccountBanInfo> {
        if !self.banned {
            return None;
        }
        Some(AccountBanInfo {
            code: self
                .banned_code
                .clone()
                .unwrap_or_else(|| "BANNED".to_string()),
            message: self.banned_reason.clone().unwrap_or_default(),
            appeal_url: self.ban_appeal_url.clone(),
        })
    }

    pub fn is_model_forbidden(&self, model: &str) -> bool {
        is_model_forbidden_by_scopes(model, &self.forbidden_models)
    }

    /// 清理 `forbidden_models` 中绝对无效的非模型垃圾条目（如旧版本遗留的 `"columbo403-link"`），
    /// 保留所有合法模型与家族级 403 锁定。返回被移除的条目列表（已排序）。
    pub(crate) fn sanitize_forbidden_models(&mut self) -> Vec<String> {
        let mut removed = Vec::new();
        self.forbidden_models.retain(|scope| {
            if is_valid_forbidden_model_scope(scope) {
                true
            } else {
                removed.push(scope.clone());
                false
            }
        });
        removed.sort();
        removed
    }

    /// 验证锁是否生效。
    ///
    /// `validation_blocked_until` 只是自动重探冷却时间，不能作为恢复依据；
    /// 只有权威推理探针成功或用户显式解除才能清除验证锁。
    pub fn is_validation_block_active(&self, _now: i64) -> bool {
        self.validation_blocked
    }

    /// 验证锁是否已过自动重探冷却期（仍保持阻断，仅允许再次探测）。
    pub fn is_validation_reprobe_due(&self, now: i64) -> bool {
        self.validation_blocked
            && self
                .validation_blocked_until
                .map_or(true, |until| until <= now)
    }

    /// 合并一次探针观测；旧观测不能覆盖并发期间更新的结论。
    pub fn merge_probe_observation(&mut self, observed_at: i64, state: AccountProbeState) {
        if self
            .last_ban_probed_at
            .is_none_or(|previous| observed_at >= previous)
        {
            self.last_ban_probed_at = Some(observed_at);
            self.probe_state = Some(state);
        }
    }

    /// 是否存在有效的系统锁（Banned / HardForbidden / 处于有效窗口的 Validation）
    pub fn has_active_system_lock(&self, now: i64) -> bool {
        if self.banned {
            return true;
        }
        if self.is_validation_block_active(now) {
            return true;
        }
        if self.proxy_disabled {
            let kind = classify_lock_reason(self.proxy_disabled_reason.as_deref().unwrap_or(""));
            if matches!(
                kind,
                AccountLockKind::HardForbidden | AccountLockKind::Banned
            ) {
                return true;
            }
        }
        if let Some(quota) = self.quota.as_ref() {
            if quota.is_forbidden {
                let kind = classify_lock_reason(quota.forbidden_reason.as_deref().unwrap_or(""));
                // 关键守卫（审查项 3）：只要 quota 标记为 is_forbidden 且非 QuotaProtection，
                // 包括空原因与未识别的 403 原因，一律视为有效系统锁，严禁允许手动启用导致调度端跳过的不一致！
                if !matches!(kind, AccountLockKind::QuotaProtection) {
                    return true;
                }
            }
        }
        false
    }

    pub fn update_quota(&mut self, mut quota: QuotaData) {
        // A failed/partial summary is not evidence that a previously observed active bucket recovered,
        // but already-expired buckets and retired groups omitted from a fresh summary must not resurrect (Fixes #4048).
        let now_ts = chrono::Utc::now().timestamp();
        // An unknown enterprise quota still supersedes personal groups, unlike a missing summary.
        let has_fresh_groups = quota.enterprise_quota_unknown
            || quota
                .quota_groups
                .as_ref()
                .is_some_and(|groups| !groups.is_empty());
        let active_g4_codenames: HashSet<String> = quota
            .models
            .iter()
            .filter_map(|m| {
                let lower = m.name.to_lowercase();
                if lower.contains("-disabled") || lower.ends_with("_disabled") {
                    return None;
                }
                crate::proxy::common::model_mapping::extract_gemini4_codename(&lower)
            })
            .collect();
        let known_codenames: Vec<String> = active_g4_codenames.iter().cloned().collect();

        if let Some(existing) = &self.quota {
            if let Some(old_groups) = &existing.quota_groups {
                let groups = quota.quota_groups.get_or_insert_with(Vec::new);
                let fresh_is_enterprise =
                    quota.enterprise_quota_unknown || groups.iter().any(|g| g.is_enterprise());
                for old_group in old_groups {
                    // Enterprise and `cloudcode-pa` quotas measure different pools: a fresh summary
                    // from one source supersedes everything the other source reported.
                    if has_fresh_groups && old_group.is_enterprise() != fresh_is_enterprise {
                        continue;
                    }
                    let fresh_index = groups
                        .iter()
                        .position(|g| g.display_name == old_group.display_name);

                    if fresh_index.is_none() && has_fresh_groups {
                        // A fresh non-empty summary dropped this group entirely.
                        // Never resurrect a dedicated G4 group (e.g. retired Gemini 4 Argon) whose
                        // codename is no longer in the account's active models, and never resurrect
                        // any dropped group whose buckets have all expired.
                        if let Some(code) = old_group.dedicated_g4_codename(&known_codenames) {
                            if !quota.models.is_empty() && !active_g4_codenames.contains(&code) {
                                continue;
                            }
                        }
                        let active_old_buckets: Vec<_> = old_group
                            .buckets
                            .iter()
                            .filter(|b| !b.is_expired(now_ts))
                            .cloned()
                            .collect();
                        if active_old_buckets.is_empty() {
                            continue;
                        }
                        let mut restored = old_group.clone();
                        restored.buckets = active_old_buckets
                            .into_iter()
                            .map(|mut b| {
                                b.observed_at
                                    .get_or_insert(existing.last_updated.saturating_mul(1000));
                                b
                            })
                            .collect();
                        groups.push(restored);
                        continue;
                    }

                    let index = fresh_index.unwrap_or_else(|| {
                        groups.push(crate::models::quota::QuotaGroup {
                            buckets: Vec::new(),
                            ..old_group.clone()
                        });
                        groups.len() - 1
                    });
                    for old_bucket in &old_group.buckets {
                        let mut previous = old_bucket.clone();
                        let observed_at = *previous
                            .observed_at
                            .get_or_insert(existing.last_updated.saturating_mul(1000));
                        if let Some(current) = groups[index]
                            .buckets
                            .iter_mut()
                            .find(|b| b.bucket_id == previous.bucket_id)
                        {
                            let current_observed_at = current
                                .observed_at
                                .unwrap_or(quota.last_updated.saturating_mul(1000));
                            if current_observed_at <= observed_at
                                && (!previous.is_expired(now_ts) || current.is_expired(now_ts))
                            {
                                *current = previous;
                            }
                        } else if !has_fresh_groups || !previous.is_expired(now_ts) {
                            groups[index].buckets.push(previous);
                        }
                    }
                }
            }
        }
        if quota.enterprise_quota_unknown && quota.quota_groups.as_ref().is_some_and(Vec::is_empty)
        {
            // Consumers treat a present-but-empty summary as a full shared pool.
            quota.quota_groups = None;
        }
        if quota.subscription_tier.is_none() {
            if let Some(ref existing) = self.quota {
                quota.subscription_tier = existing.subscription_tier.clone();
            }
        }
        quota.ensure_subscription_tier();

        // 如果账号当前模型列表中无任何 Claude 或 GPT 模型（例如不支持 Opus 5.5 且 4.6 / GPT 均已下线），
        // 彻底清理历史保留的虚假 3P 配额分组，杜绝幽灵配额复活并留空展示
        let has_claude_or_gpt = quota.models.iter().any(|m| {
            let n = m.name.to_lowercase();
            n.starts_with("claude") || n.starts_with("gpt")
        });
        if !has_claude_or_gpt {
            if let Some(ref mut groups) = quota.quota_groups {
                groups.retain(|g| !g.is_third_party());
            }
        }

        // 模型级 403：不能写成账号级 is_forbidden，否则一个模型会停掉整号。
        // 403 快照通常没有 models，保留上一次成功刷新得到的其他模型配额。
        if !self.banned {
            if let Some(scope) = quota
                .forbidden_reason
                .as_deref()
                .and_then(forbidden_model_scope)
            {
                self.forbidden_models.insert(scope);
                quota.is_forbidden = false;
                quota.forbidden_reason = None;
                if quota.models.is_empty() {
                    if let Some(existing) = &self.quota {
                        quota.models = existing.models.clone();
                        if quota.quota_groups.is_none() {
                            quota.quota_groups = existing.quota_groups.clone();
                        }
                    }
                }
            }
        }

        // Daily/Sandbox 配额端点对被封禁与 403 账号仍返回 200；一次成功的配额快照
        // 不能抵消数据面推理探针确认过的封禁与 403 锁定。
        // 只有 `clear_account_ban` 或数据面推理探针 2xx 成功
        // `clear_account_forbidden_and_validation` 才能解除。
        //
        // 关键防护：即使当前账号碰巧有 validation 锁，既有的 hard 403 / banned 锁也绝对不能被压制遗失。
        let had_validation_lock = self.validation_blocked;
        let had_hard_lock = self.banned
            || (self.quota.as_ref().is_some_and(|existing| {
                existing.is_forbidden
                    && classify_lock_reason(existing.forbidden_reason.as_deref().unwrap_or(""))
                        == AccountLockKind::HardForbidden
            }))
            || (self.proxy_disabled
                && self.proxy_disabled_reason.as_deref().is_some_and(|reason| {
                    classify_lock_reason(reason) == AccountLockKind::HardForbidden
                }));

        // 配额 200 不是验证恢复证据。即使验证重探冷却已过，也必须保留阻断，
        // 直到数据面探针明确成功或用户显式解除。
        if had_validation_lock && !had_hard_lock {
            quota.is_forbidden = true;
            quota.forbidden_reason = Some(
                self.validation_blocked_reason
                    .clone()
                    .unwrap_or_else(|| "VALIDATION_REQUIRED".to_string()),
            );
        }

        if had_hard_lock {
            quota.is_forbidden = true;
            // 确保保留真正的 hard lock 理由，不被临时 validation 理由覆盖
            if quota.forbidden_reason.is_none()
                || quota.forbidden_reason.as_deref().map_or(false, |r| {
                    classify_lock_reason(r) == AccountLockKind::Validation
                })
            {
                quota.forbidden_reason = self
                    .banned_reason
                    .clone()
                    .or_else(|| {
                        self.quota.as_ref().and_then(|e| {
                            if classify_lock_reason(e.forbidden_reason.as_deref().unwrap_or(""))
                                == AccountLockKind::HardForbidden
                            {
                                e.forbidden_reason.clone()
                            } else {
                                None
                            }
                        })
                    })
                    .or_else(|| {
                        if self.proxy_disabled
                            && classify_lock_reason(
                                self.proxy_disabled_reason.as_deref().unwrap_or(""),
                            ) == AccountLockKind::HardForbidden
                        {
                            self.proxy_disabled_reason.clone()
                        } else {
                            None
                        }
                    });
            }
            if self.banned {
                // 封禁期间不保留过期配额，避免 API/UI 误读为「仍有 100% 可用」。
                quota.models.clear();
                quota.quota_groups = None;
            }
        }

        self.quota = Some(quota);
    }
}

/// 账号索引数据（accounts.json）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountIndex {
    pub version: String,
    pub accounts: Vec<AccountSummary>,
    pub current_account_id: Option<String>,
    #[serde(default)]
    pub current_target_ide: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_classic_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_ide_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_agy_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_acp_account_id: Option<String>,
}

/// 客户端独立当前账号状态（同时指示经典款、Antigravity IDE、Antigravity CLI、IDE Plugin 四端状态）
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ActiveClientsStatus {
    pub classic_account_id: Option<String>,
    pub classic_email: Option<String>,
    pub ide_account_id: Option<String>,
    pub ide_email: Option<String>,
    pub agy_account_id: Option<String>,
    pub agy_email: Option<String>,
    pub acp_account_id: Option<String>,
    pub acp_email: Option<String>,
}

/// 账号摘要信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountSummary {
    pub id: String,
    pub email: String,
    pub name: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub proxy_disabled: bool,
    /// 受保护的模型列表 [NEW] 供 UI 显示锁定图标
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub protected_models: HashSet<String>,
    pub created_at: i64,
    pub last_used: i64,
}

impl AccountIndex {
    pub fn new() -> Self {
        Self {
            version: "2.0".to_string(),
            accounts: Vec::new(),
            current_account_id: None,
            current_target_ide: None,
            current_classic_account_id: None,
            current_ide_account_id: None,
            current_agy_account_id: None,
            current_acp_account_id: None,
        }
    }
}

impl Default for AccountIndex {
    fn default() -> Self {
        Self::new()
    }
}

/// 设备指纹（storage.json 中 telemetry 相关字段）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceProfile {
    pub machine_id: String,
    pub mac_machine_id: String,
    pub dev_device_id: String,
    pub sqm_id: String,
}

/// 指纹历史版本
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceProfileVersion {
    pub id: String,
    pub created_at: i64,
    pub label: String,
    pub profile: DeviceProfile,
    #[serde(default)]
    pub is_current: bool,
}

/// 导出账号项（用于备份/迁移）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountExportItem {
    pub email: String,
    pub refresh_token: String,
}

/// [NEW #3726] 批量导入输入项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportAccountEntry {
    #[serde(default)]
    pub email: Option<String>,
    pub refresh_token: String,
}

/// [NEW #3726] 批量导入实时进度事件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchImportProgress {
    pub current: usize,
    pub total: usize,
    pub success: usize,
    pub failed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_email: Option<String>,
}

/// [NEW #3726] 批量导入最终统计结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchImportResult {
    pub total: usize,
    pub success: usize,
    pub failed: usize,
    pub errors: Vec<String>,
}

/// 导出账号响应
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountExportResponse {
    pub accounts: Vec<AccountExportItem>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_priority_defaults_and_rejects_invalid_values() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let account = Account::new("test".into(), "test@test.invalid".into(), token);
        assert_eq!(account.priority, 50);
        let mut json = serde_json::to_value(account).unwrap();
        json.as_object_mut().unwrap().remove("priority");
        assert_eq!(
            serde_json::from_value::<Account>(json.clone())
                .unwrap()
                .priority,
            50
        );
        for priority in [1, 100] {
            json["priority"] = serde_json::json!(priority);
            assert_eq!(
                serde_json::from_value::<Account>(json.clone())
                    .unwrap()
                    .priority,
                priority
            );
        }
        for value in [
            serde_json::json!(0),
            serde_json::json!(101),
            serde_json::json!(-1),
            serde_json::json!(1.5),
            serde_json::json!("50"),
            serde_json::Value::Null,
        ] {
            json["priority"] = value;
            assert!(serde_json::from_value::<Account>(json.clone()).is_err());
        }
        assert!(
            crate::modules::account::update_account_priority("missing", 0)
                .unwrap_err()
                .contains("priority")
        );
        assert!(
            crate::modules::account::update_account_priority("missing", 101)
                .unwrap_err()
                .contains("priority")
        );
    }

    #[test]
    fn account_model_priorities_validate_and_resolve_groups() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let account = Account::new("test".into(), "test@test.invalid".into(), token);
        assert!(account.model_priorities.is_empty());

        let mut json = serde_json::to_value(account).unwrap();
        assert!(
            json.get("model_priorities").is_none(),
            "empty model_priorities should be omitted from serialized JSON"
        );

        json["model_priorities"] = serde_json::json!({
            "claude": 1,
            "gemini": 80,
            "Gemini-4-Argon": 10,
            "claude-opus-5-5-high": 5,
            "gpt-oss-120b-medium": 65
        });
        let parsed = serde_json::from_value::<Account>(json.clone()).unwrap();
        assert_eq!(parsed.model_priorities.get("claude"), Some(&1));
        assert_eq!(parsed.model_priorities.get("gemini"), Some(&80));
        assert_eq!(parsed.model_priorities.get("gemini-4-argon"), Some(&10));
        assert_eq!(
            parsed.model_priorities.get("claude-opus-5-5-high"),
            Some(&5)
        );
        assert_eq!(
            parsed.model_priorities.get("gpt-oss-120b-medium"),
            Some(&65)
        );

        for invalid in [
            serde_json::json!({"claude": 0}),
            serde_json::json!({"gemini": 101}),
            serde_json::json!({"": 10}),
            serde_json::json!({"   ": 10}),
            serde_json::json!({"bad model": 10}),
            serde_json::json!({"gemini-*": 10}),
            serde_json::json!({"../etc": 10}),
            serde_json::json!({"-leading-dash": 10}),
            serde_json::json!({"Gemini": 10, "gemini": 20}),
        ] {
            json["model_priorities"] = invalid;
            assert!(
                serde_json::from_value::<Account>(json.clone()).is_err(),
                "expected invalid model_priorities payload to fail deserialization"
            );
        }

        assert_eq!(
            resolve_model_priority_group("claude-sonnet-4-6", "claude-sonnet-4-6"),
            "claude"
        );
        assert_eq!(
            resolve_model_priority_group("gpt-4o", "claude-sonnet-4-6"),
            "claude"
        );
        assert_eq!(
            resolve_model_priority_group("gemini-3.1-pro-high", "gemini-3.1-pro-high"),
            "gemini"
        );
        assert_eq!(
            resolve_model_priority_group("gemini-4-argon-high", "gemini-4-argon-high"),
            "gemini"
        );
    }

    #[test]
    fn account_model_priorities_resolve_hierarchical_precedence() {
        let mut overrides = HashMap::new();
        overrides.insert("gemini".to_string(), 80);
        overrides.insert("claude".to_string(), 70);
        overrides.insert("gemini-4-argon".to_string(), 20);
        overrides.insert("gemini-4-argon-high".to_string(), 5);
        overrides.insert("gemini-4-hydrogen".to_string(), 15);
        overrides.insert("gemini-3.1-flash-image".to_string(), 30);
        overrides.insert("claude-opus-5-5".to_string(), 8);
        overrides.insert("claude-opus-5-5-high".to_string(), 2);
        overrides.insert("gpt-oss-120b".to_string(), 90);

        // 1. Exact model variant beats series, family, and default
        assert_eq!(
            resolve_effective_model_priority(
                50,
                &overrides,
                "gemini-4-argon-high",
                "gemini-4-argon"
            ),
            5
        );
        assert_eq!(
            resolve_effective_model_priority(50, &overrides, "claude-opus-5-5-high", "claude"),
            2
        );

        // 2. Tier-stripped series beats family and default (even when normalized_target == "claude")
        assert_eq!(
            resolve_effective_model_priority(
                50,
                &overrides,
                "gemini-4-argon-medium",
                "gemini-4-argon"
            ),
            20
        );
        assert_eq!(
            resolve_effective_model_priority(50, &overrides, "claude-opus-5-5-medium", "claude"),
            8
        );
        // Double-suffix tier stripping (gemini-4-hydrogen-tiered-xhigh -> gemini-4-hydrogen)
        assert_eq!(
            resolve_effective_model_priority(
                50,
                &overrides,
                "gemini-4-hydrogen-tiered-xhigh",
                "gemini-4-hydrogen"
            ),
            15
        );
        // Image resolution variant stripping (gemini-3.1-flash-image-4k -> gemini-3.1-flash-image)
        assert_eq!(
            resolve_effective_model_priority(
                50,
                &overrides,
                "gemini-3.1-flash-image-4k",
                "gemini-3.1-flash-image"
            ),
            30
        );
        // GPT-OSS tier stripping beats coarse "claude" family
        assert_eq!(
            resolve_effective_model_priority(
                50,
                &overrides,
                "gpt-oss-120b-medium",
                "gpt-oss-120b-medium"
            ),
            90
        );

        // 3. Unmatched model falls back to coarse family
        assert_eq!(
            resolve_effective_model_priority(
                50,
                &overrides,
                "gemini-3.8-flash-high",
                "gemini-3.8-flash"
            ),
            80
        );
        assert_eq!(
            resolve_effective_model_priority(50, &overrides, "claude-sonnet-5-5-high", "claude"),
            70
        );

        // 4. Without family override, unmatched model falls back to account default priority
        let mut only_argon = HashMap::new();
        only_argon.insert("gemini-4-argon".to_string(), 10);
        assert_eq!(
            resolve_effective_model_priority(
                50,
                &only_argon,
                "gemini-4-argon-low",
                "gemini-4-argon"
            ),
            10
        );
        assert_eq!(
            resolve_effective_model_priority(
                50,
                &only_argon,
                "gemini-3.8-flash-high",
                "gemini-3.8-flash"
            ),
            50
        );
    }

    #[test]
    fn test_update_quota_purges_phantom_3p_groups_when_no_claude_or_gpt_models() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);

        // 先给账号注入包含 Claude 分组与模型的数据
        let mut initial_quota = QuotaData::new();
        initial_quota.models = vec![crate::models::quota::ModelQuota {
            name: "claude-sonnet-4-6".to_string(),
            percentage: 100,
            reset_time: "2026-11-08T00:00:00Z".to_string(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        }];
        initial_quota.quota_groups = Some(vec![
            crate::models::quota::QuotaGroup {
                display_name: "Gemini Models".to_string(),
                description: None,
                buckets: vec![],
            },
            crate::models::quota::QuotaGroup {
                display_name: "Claude and GPT models".to_string(),
                description: None,
                buckets: vec![],
            },
        ]);
        account.update_quota(initial_quota);
        assert_eq!(
            account
                .quota
                .as_ref()
                .unwrap()
                .quota_groups
                .as_ref()
                .unwrap()
                .len(),
            2
        );

        // 现在模拟新一轮上游数据：Claude 4.6 下线，账号中仅剩 Gemini 模型
        let mut updated_quota = QuotaData::new();
        updated_quota.models = vec![crate::models::quota::ModelQuota {
            name: "gemini-3.8-flash-high".to_string(),
            percentage: 80,
            reset_time: "2026-11-05T00:00:00Z".to_string(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        }];
        updated_quota.quota_groups = Some(vec![
            crate::models::quota::QuotaGroup {
                display_name: "Gemini Models".to_string(),
                description: None,
                buckets: vec![],
            },
            crate::models::quota::QuotaGroup {
                display_name: "Claude and GPT models".to_string(),
                description: None,
                buckets: vec![],
            },
        ]);

        account.update_quota(updated_quota);

        let final_groups = account
            .quota
            .as_ref()
            .unwrap()
            .quota_groups
            .as_ref()
            .unwrap();
        // 3P 分组必须被彻底剥离留空，不得残留任何 Claude and GPT models 分组
        assert_eq!(final_groups.len(), 1);
        assert_eq!(final_groups[0].display_name, "Gemini Models");
    }

    #[test]
    fn account_update_quota_drops_retired_argon_and_expired_buckets_on_fresh_summary() {
        let now = chrono::Utc::now().timestamp();
        let past_reset = chrono::DateTime::from_timestamp(now - 3600, 0)
            .unwrap()
            .to_rfc3339();
        let future_reset = chrono::DateTime::from_timestamp(now + 7200, 0)
            .unwrap()
            .to_rfc3339();

        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);

        let mut initial_quota = QuotaData::new();
        initial_quota.quota_groups = Some(vec![
            crate::models::quota::QuotaGroup {
                display_name: "Gemini Models".to_string(),
                description: None,
                buckets: vec![
                    crate::models::quota::QuotaBucket {
                        bucket_id: "gemini-5h".to_string(),
                        window: "5h".to_string(),
                        remaining_fraction: 0.0,
                        reset_time: past_reset.clone(),
                        observed_at: Some((now - 7200) * 1000),
                        cycle_tokens: None,
                        display_name: None,
                        description: None,
                    },
                    crate::models::quota::QuotaBucket {
                        bucket_id: "gemini-weekly".to_string(),
                        window: "weekly".to_string(),
                        remaining_fraction: 0.9,
                        reset_time: future_reset.clone(),
                        observed_at: Some((now - 60) * 1000),
                        cycle_tokens: None,
                        display_name: None,
                        description: None,
                    },
                ],
            },
            crate::models::quota::QuotaGroup {
                display_name: "Gemini 4 Argon".to_string(),
                description: None,
                buckets: vec![crate::models::quota::QuotaBucket {
                    bucket_id: "gemini-argon-wtu-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: 0.0,
                    reset_time: future_reset.clone(),
                    observed_at: Some((now - 60) * 1000),
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            },
        ]);
        account.update_quota(initial_quota);

        // Fresh summary removes retired Gemini 4 Argon and only returns active Gemini Models + Neon model
        let mut fresh_quota = QuotaData::new();
        fresh_quota.last_updated = now;
        fresh_quota.models = vec![crate::models::quota::ModelQuota {
            name: "gemini-4-neon".to_string(),
            percentage: 90,
            reset_time: future_reset.clone(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        }];
        fresh_quota.quota_groups = Some(vec![crate::models::quota::QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: vec![crate::models::quota::QuotaBucket {
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining_fraction: 0.9,
                reset_time: future_reset,
                observed_at: Some(now * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            }],
        }]);
        account.update_quota(fresh_quota);

        let groups = account
            .quota
            .as_ref()
            .unwrap()
            .quota_groups
            .as_ref()
            .unwrap();
        assert_eq!(groups.len(), 1, "retired Gemini 4 Argon must not resurrect");
        assert_eq!(groups[0].display_name, "Gemini Models");
        assert_eq!(
            groups[0].buckets.len(),
            1,
            "expired gemini-5h bucket must not be carried over"
        );
        assert_eq!(groups[0].buckets[0].bucket_id, "gemini-weekly");
    }

    #[test]
    fn classifies_tos_violation_ban_response() {
        let body = r#"{
            "error": {
                "code": 403,
                "message": "This service has been disabled in this account for violation of Terms of Service. Please submit an appeal to continue using this product.",
                "status": "PERMISSION_DENIED",
                "details": [{
                    "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                    "reason": "TOS_VIOLATION",
                    "domain": "cloudcode-pa.googleapis.com",
                    "metadata": {
                        "uiMessage": "true",
                        "appeal_url": "https://forms.gle/hGzM9MEUv2azZsrb9",
                        "appeal_url_link_text": "Submit Appeal"
                    }
                }]
            }
        }"#;

        let info = AccountBanInfo::classify_upstream(403, body).expect("must detect TOS ban");
        assert_eq!(info.code, "TOS_VIOLATION");
        assert!(info.message.contains("violation of Terms of Service"));
        assert_eq!(
            info.appeal_url.as_deref(),
            Some("https://forms.gle/hGzM9MEUv2azZsrb9")
        );
    }

    #[test]
    fn ignores_non_ban_403_and_non_403_statuses() {
        let validation = r#"{"error":{"code":403,"message":"Validation required","status":"PERMISSION_DENIED","details":[{"reason":"VALIDATION_REQUIRED","metadata":{"validation_url":"https://example.test/verify"}}]}}"#;
        assert!(AccountBanInfo::classify_upstream(403, validation).is_none());

        let ban_body = r#"{"error":{"code":403,"message":"violation of Terms of Service","status":"PERMISSION_DENIED"}}"#;
        assert!(AccountBanInfo::classify_upstream(429, ban_body).is_none());
        assert!(AccountBanInfo::classify_upstream(500, ban_body).is_none());

        let model_suspension = r#"{"error":{"code":403,"message":"This model is temporarily suspended for this account"}}"#;
        assert!(
            AccountBanInfo::classify_upstream(403, model_suspension).is_none(),
            "model-level suspension must not ban the whole account"
        );
    }

    #[test]
    fn extracts_full_escaped_appeal_url_without_truncation() {
        let raw = r#"Forbidden (403): {"error":{"message":"violation of Terms of Service","details":[{"metadata":{"appeal_url":"https:\/\/example.com\/appeal?token=abc\u0026next=https%3A%2F%2Fx.test%2Fa"}}]}}"#;
        let url = AccountBanInfo::extract_url_from_text(raw).expect("must extract URL");
        assert_eq!(
            url,
            "https://example.com/appeal?token=abc&next=https%3A%2F%2Fx.test%2Fa"
        );

        let info = AccountBanInfo::classify_text(raw).expect("must classify ban");
        assert_eq!(
            info.appeal_url.as_deref(),
            Some("https://example.com/appeal?token=abc&next=https%3A%2F%2Fx.test%2Fa")
        );
    }

    #[test]
    fn banned_account_keeps_quota_forbidden_after_successful_refresh() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);
        account.banned = true;
        account.banned_code = Some("TOS_VIOLATION".into());
        account.banned_reason = Some("violation of Terms of Service".into());

        let mut fresh_quota = QuotaData::new();
        fresh_quota.is_forbidden = false;
        account.update_quota(fresh_quota);

        let quota = account.quota.as_ref().unwrap();
        assert!(
            quota.is_forbidden,
            "daily quota success must not lift a ban"
        );
        assert_eq!(
            quota.forbidden_reason.as_deref(),
            Some("violation of Terms of Service")
        );
    }

    #[test]
    fn forbidden_account_keeps_quota_forbidden_after_successful_daily_refresh() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);
        account.banned = false;
        account.proxy_disabled = true;
        // 账号级 403 必须保持；模型级 403 是否整号停用属于独立策略，不在本测试断言。
        account.proxy_disabled_reason = Some("Forbidden (403): Location not supported".into());
        let mut q = QuotaData::new();
        q.is_forbidden = true;
        q.forbidden_reason = Some("Forbidden (403): Location not supported".into());
        account.quota = Some(q);

        // Daily quota snapshot returns 200 with is_forbidden: false
        let mut fresh_quota = QuotaData::new();
        fresh_quota.is_forbidden = false;
        account.update_quota(fresh_quota);

        let quota = account.quota.as_ref().unwrap();
        assert!(
            quota.is_forbidden,
            "403 锁定账号接收日配额快照时不得丢失 is_forbidden 状态"
        );
        assert_eq!(
            quota.forbidden_reason.as_deref(),
            Some("Forbidden (403): Location not supported")
        );
    }

    #[test]
    fn does_not_classify_generic_third_party_or_appeal_only_response() {
        let body = r#"{
            "error": {
                "code": 403,
                "message": "Account blocked due to detection of unauthorized third-party software. Appeal here: https://docs.google.com/forms/d/e/1FAIpQLScOJWibQ_-hYuVv63kJTgEqlgAaOwRLGFTbXm-QY1gz8U0CGA/viewform",
                "status": "PERMISSION_DENIED"
            }
        }"#;

        assert!(
            AccountBanInfo::classify_upstream(403, body).is_none(),
            "泛化 third-party 文本与 appeal 链接不能单独作为账号级封禁证据；如确有此类封禁，需先引入结构化 reason 白名单并用真实样本验证"
        );
    }

    #[test]
    fn ignores_risk_control_and_temporary_lock_responses() {
        let suspicious = r#"{"error":{"code":403,"message":"We detected unusual activity. Verify your account.","details":[{"reason":"SUSPICIOUS_ACTIVITY","metadata":{"validation_url":"https://example.test/verify"}}]}}"#;
        assert!(
            AccountBanInfo::classify_upstream(403, suspicious).is_none(),
            "risk-control/validation 403 不得升级为永久封禁"
        );

        let null_appeal = r#"{"error":{"code":403,"message":"User not authorized to access model claude-3-5-sonnet","details":[{"reason":"MODEL_ACCESS_DENIED","metadata":{"appeal_url":null}}]}}"#;
        assert!(
            AccountBanInfo::classify_upstream(403, null_appeal).is_none(),
            "appeal_url key 存在但值为 null 不得作为封禁证据"
        );

        let temporary_lock = r#"{"error":{"code":403,"message":"This account is locked for 60 minutes due to repeated requests."}}"#;
        assert!(
            AccountBanInfo::classify_upstream(403, temporary_lock).is_none(),
            "临时锁定不得当成永久封禁"
        );
    }

    #[test]
    fn test_is_location_unsupported_error() {
        assert!(is_location_unsupported_error(
            "User location is not supported"
        ));
        assert!(is_location_unsupported_error("Location not supported"));
        assert!(is_location_unsupported_error(
            "Forbidden: location is not supported for the API use"
        ));
        assert!(is_location_unsupported_error("UNSUPPORTED_LOCATION"));
        assert!(is_location_unsupported_error("User location not allowed"));
        assert!(!is_location_unsupported_error("TOS_VIOLATION"));
        assert!(!is_location_unsupported_error("RESOURCE_EXHAUSTED"));
        assert!(!is_location_unsupported_error("VALIDATION_REQUIRED"));
    }

    #[test]
    fn is_non_account_endpoint_forbidden_detects_uberproxy_and_ignores_real_account_403() {
        let uberproxy_html = r#"<!DOCTYPE html>
<html>
<head><title>&Uuml;berProxy: Error 403</title></head>
<body>
<h1>Error 403 (Forbidden)</h1>
<p>Error Code 69: Access to this sandbox service has been restricted to Google-internal users under Sandbox Service Lockdown. For more information see go/service-lockdown.</p>
<a id="columbo403-link" href="https://columbo403.corp.google.com/up403?acl_name=uberproxy&amp;client=203.0.113.1">Debug</a>
</body>
</html>"#;

        assert!(is_non_account_endpoint_forbidden(uberproxy_html));
        assert!(is_non_account_403_error(uberproxy_html));
        assert!(is_non_account_endpoint_forbidden(
            "ÜberProxy: Error 403 - Sandbox Service Lockdown"
        ));
        assert!(is_non_account_endpoint_forbidden(
            "Error Code 69: restricted sandbox service"
        ));
        assert!(is_non_account_endpoint_forbidden(
            "See go/service-lockdown or https://columbo403.corp.google.com/up403?acl_name=uberproxy"
        ));
        assert!(is_non_account_endpoint_forbidden(
            "let columbo403 = document.getElementById('columbo403-link');"
        ));
        assert!(is_non_account_403_error("User location is not supported"));

        // 绝不误放行真实账号级 / 模型级 403
        assert!(!is_non_account_endpoint_forbidden(
            r#"{"error":{"code":403,"message":"Account suspended due to TOS_VIOLATION","status":"PERMISSION_DENIED"}}"#
        ));
        assert!(!is_non_account_403_error(
            r#"{"error":{"code":403,"message":"The caller does not have permission","status":"PERMISSION_DENIED"}}"#
        ));
        assert!(!is_non_account_endpoint_forbidden(
            r#"{"error":{"code":403,"message":"VALIDATION_REQUIRED: please verify your account"}}"#
        ));
        assert!(!is_non_account_403_error(
            "Forbidden (403): Access denied to models/gemini-3-pro"
        ));
    }

    #[test]
    fn forbidden_model_scope_rejects_html_and_substring_false_positives() {
        let uberproxy_html = r#"<!DOCTYPE html>
<html>
<head><title>&Uuml;berProxy: Error 403</title></head>
<body>
<p>Error Code 69: Sandbox Service Lockdown (go/service-lockdown).</p>
<a id="columbo403-link" href="https://columbo403.corp.google.com/up403?acl_name=uberproxy&amp;sig=YWJjby1vMS1vMw==">Inspect</a>
<div data-token="base64-payload-o1-chunk-o3-end"></div>
</body>
</html>"#;

        assert_eq!(forbidden_model_scope(uberproxy_html), None);
        assert_eq!(
            forbidden_model_scope(
                "<!doctype html><html><body><div id=\"columbo403-link\">403</div></body></html>"
            ),
            None
        );
        // 短词家族名不得因裸子串误命中
        assert_eq!(
            forbidden_model_scope(
                "Forbidden (403): internal gateway rejected foo4-bar and columbo403-link"
            ),
            None
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): token abc-o1xyz-token and baro3-baz rejected"),
            None
        );
        assert_eq!(clean_model_token("columbo403-link"), None);
        assert_eq!(clean_model_token("foo4-bar"), None);
        assert_eq!(clean_model_token("baro3-baz"), None);

        // 既有合法模型提取 100% 不回归
        assert_eq!(
            forbidden_model_scope("Forbidden (403): access to gemini-3-pro denied"),
            Some("gemini-3-pro".to_string())
        );
        assert_eq!(
            forbidden_model_scope(
                "Forbidden (403): User not authorized to access model claude-3-5-sonnet"
            ),
            Some("claude-3-5-sonnet".to_string())
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): access denied to model o3-mini"),
            Some("o3-mini".to_string())
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): access denied to o4-mini"),
            Some("o4-mini".to_string())
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): access denied to o1-preview"),
            Some("o1-preview".to_string())
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): o3 access denied"),
            Some("o3".to_string())
        );
    }

    #[test]
    fn sanitize_forbidden_models_removes_only_invalid_non_model_scopes() {
        assert!(!is_valid_forbidden_model_scope("columbo403-link"));
        assert!(!is_valid_forbidden_model_scope("foo4-bar"));
        assert!(!is_valid_forbidden_model_scope(
            "gemini-code-assist-user-feedback@google.com"
        ));
        assert!(!is_valid_forbidden_model_scope(
            "https://columbo403.corp.google.com/up403"
        ));
        assert!(!is_valid_forbidden_model_scope(""));
        assert!(!is_valid_forbidden_model_scope("   "));
        assert!(!is_valid_forbidden_model_scope("gemini 3 pro"));

        for valid in [
            "gemini-4-hydrogen",
            "gemini-3.8-flash",
            "gemini-3.1-pro",
            "claude-3-5-sonnet",
            "claude-opus-4-6-thinking",
            "claude",
            "gemini",
            "gpt-oss-120b",
            "o1-preview",
            "o3-mini",
            "o4-mini",
            "imagen-3.0-generate-001",
            "Gemini-3-Pro",
        ] {
            assert!(
                is_valid_forbidden_model_scope(valid),
                "expected valid forbidden model scope to be preserved: {valid}"
            );
        }

        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);
        account.forbidden_models.insert("columbo403-link".into());
        account
            .forbidden_models
            .insert("gemini-code-assist-user-feedback@google.com".into());
        account.forbidden_models.insert("gemini-4-hydrogen".into());
        account.forbidden_models.insert("claude-3-5-sonnet".into());

        let removed = account.sanitize_forbidden_models();
        assert_eq!(
            removed,
            vec![
                "columbo403-link".to_string(),
                "gemini-code-assist-user-feedback@google.com".to_string()
            ]
        );
        assert!(!account.forbidden_models.contains("columbo403-link"));
        assert!(account.forbidden_models.contains("gemini-4-hydrogen"));
        assert!(account.forbidden_models.contains("claude-3-5-sonnet"));

        // JSON in-place sanitization removes key when only garbage remains, and preserves valid scopes + sibling fields.
        let mut pure_garbage = serde_json::json!({
            "id": "acc-1",
            "token": { "access_token": "fresh-token" },
            "forbidden_models": ["columbo403-link"]
        });
        assert!(sanitize_forbidden_models_in_json(&mut pure_garbage));
        assert!(pure_garbage.get("forbidden_models").is_none());
        assert_eq!(pure_garbage["token"]["access_token"], "fresh-token");
        assert!(!sanitize_forbidden_models_in_json(&mut pure_garbage));

        let mut mixed = serde_json::json!({
            "id": "acc-2",
            "forbidden_models": ["columbo403-link", "gemini-4-hydrogen"]
        });
        assert!(sanitize_forbidden_models_in_json(&mut mixed));
        assert_eq!(
            mixed["forbidden_models"],
            serde_json::json!(["gemini-4-hydrogen"])
        );
        assert!(!sanitize_forbidden_models_in_json(&mut mixed));
    }

    #[test]
    fn classifies_lock_reasons_case_insensitively() {
        assert_eq!(
            classify_lock_reason("banned: TOS_VIOLATION"),
            AccountLockKind::Banned
        );
        assert_eq!(
            classify_lock_reason("Forbidden (403): Location not supported"),
            AccountLockKind::HardForbidden
        );
        assert_eq!(
            classify_lock_reason("validation_required"),
            AccountLockKind::Validation
        );
        assert_eq!(
            classify_lock_reason("VALIDATION_REQUIRED"),
            AccountLockKind::Validation
        );
        assert_eq!(
            classify_lock_reason("quota_protection"),
            AccountLockKind::QuotaProtection
        );
        assert_eq!(classify_lock_reason("manual"), AccountLockKind::Manual);
    }

    #[test]
    fn banned_account_takes_precedence_over_validation_lock() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);
        account.banned = true;
        account.banned_code = Some("TOS_VIOLATION".into());
        account.banned_reason = Some("violation of Terms of Service".into());
        account.validation_blocked = true;
        account.validation_blocked_reason = Some("VALIDATION_REQUIRED".into());
        account.proxy_disabled = true;
        account.proxy_disabled_reason = Some("validation_required".into());
        let mut q = QuotaData::new();
        q.is_forbidden = true;
        q.forbidden_reason = Some("VALIDATION_REQUIRED".into());
        account.quota = Some(q);

        let mut fresh_quota = QuotaData::new();
        fresh_quota.is_forbidden = false;
        account.update_quota(fresh_quota);

        let quota = account.quota.as_ref().unwrap();
        assert!(
            quota.is_forbidden,
            "账号级封禁必须优先于 validation 锁，不能被日配额 200 冲掉"
        );
        assert_eq!(
            quota.forbidden_reason.as_deref(),
            Some("violation of Terms of Service")
        );
        assert!(account.banned);
    }

    #[test]
    fn validation_lock_survives_quota_200_until_authoritative_recovery() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);
        account.validation_blocked = true;
        account.proxy_disabled = true;
        account.proxy_disabled_reason = Some("validation_required".into());
        let mut q = QuotaData::new();
        q.is_forbidden = true;
        q.forbidden_reason = Some("VALIDATION_REQUIRED: human captcha".into());
        account.quota = Some(q);

        let mut fresh_quota = QuotaData::new();
        fresh_quota.is_forbidden = false;
        account.update_quota(fresh_quota);

        assert!(
            account.quota.as_ref().unwrap().is_forbidden,
            "配额 200 不得清除验证锁；只有权威推理探针成功才能恢复"
        );
        assert_eq!(
            account.quota.as_ref().unwrap().forbidden_reason.as_deref(),
            Some("VALIDATION_REQUIRED")
        );
        assert!(account.validation_blocked);
    }

    #[test]
    fn extracts_model_scope_from_forbidden_reason() {
        assert_eq!(
            forbidden_model_scope(
                "Forbidden (403): User not authorized to access model claude-3-5-sonnet"
            ),
            Some("claude-3-5-sonnet".to_string())
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): access to gemini-3-pro denied"),
            Some("gemini-3-pro".to_string())
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): claude access denied"),
            Some("claude".to_string())
        );
        assert_eq!(
            clean_model_token("columbo403-link"),
            None,
            "HTML IDs must not match model families as arbitrary substrings"
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): the proxy mentioned gemini in its diagnostic"),
            None,
            "a family name mentioned in unrelated prose must not freeze that family"
        );
        // 关键防护（审查项 3）：资源路径含 /locations/ 与反引号，绝不能被 location 误杀为 None
        assert_eq!(
            forbidden_model_scope("Forbidden (403): Publisher Model `projects/123/locations/us-central1/publishers/google/models/gemini-3-pro` was not found or your project does not have access to it."),
            Some("gemini-3-pro".to_string())
        );
        // 关键防护（审查项 3）：前置 models/ 形式，提取出纯净模型 token 而不是带 "s/" 垃圾前缀
        assert_eq!(
            forbidden_model_scope("Forbidden (403): Access denied to models/gemini-3-flash"),
            Some("gemini-3-flash".to_string())
        );
        // 关键防护（审查项 3）：支持大小写不敏感提取与 imagen 家族提取
        assert_eq!(
            forbidden_model_scope(
                "Forbidden (403): User not authorized for model Imagen-3.0-generate-001"
            ),
            Some("imagen-3.0-generate-001".to_string())
        );
        assert_eq!(
            clean_model_token("Gemini-3-Pro-High"),
            Some("Gemini-3-Pro-High".to_string())
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): Location not supported"),
            None
        );
        assert_eq!(
            forbidden_model_scope("Forbidden (403): User location is not allowed"),
            None
        );
        assert_eq!(
            forbidden_model_scope("VALIDATION_REQUIRED: verify your account"),
            None
        );
        // 关键防护：账号级 "not eligible for Gemini Code Assist" 绝不能提取模型 scope，
        // 否则 "gemini-code-assist-user-feedback@google.com" 邮箱地址会被误写入 forbidden_models。
        assert_eq!(
            forbidden_model_scope(
                "Your account is not eligible for Gemini Code\n\t\tAssist at this time. If you believe this is an error,\n\t\tplease email gemini-code-assist-user-feedback@google.com."
            ),
            None
        );
        assert_eq!(
            forbidden_model_scope(
                "Your current account is not eligible for Gemini Code Assist for individuals because it is not currently available in your location."
            ),
            None
        );
        // clean_model_token 应拒绝含 @ 的邮箱地址
        assert_eq!(
            clean_model_token("gemini-code-assist-user-feedback@google.com"),
            None
        );
    }

    #[test]
    fn matches_model_scopes_by_family_and_token() {
        assert!(model_scope_matches("claude", "claude-3-5-sonnet"));
        assert!(model_scope_matches(
            "claude-3-5-sonnet",
            "claude-3-5-sonnet-thinking"
        ));
        assert!(model_scope_matches("gemini", "gemini-3-pro"));
        assert!(!model_scope_matches("claude-3-5-sonnet", "gemini-3-pro"));
        assert!(!model_scope_matches("o1", "gemini-3-pro"));

        // 关键防护（审查项 11）：具体模型 scope 严禁逆向拦截宽泛类别
        assert!(!model_scope_matches("claude-3-5-sonnet", "claude"));
        assert!(!model_scope_matches("gemini-3.8-flash", "gemini"));
        assert!(!model_scope_matches("gpt-4o", "gpt"));

        // 关键防护（审查项 11）：词边界限定，杜绝 gpt-4 误伤 gpt-4o，文本模型误伤生图模型
        assert!(!model_scope_matches("gpt-4", "gpt-4o"));
        assert!(!model_scope_matches("gemini-3-pro", "gemini-3-pro-image"));
        assert!(model_scope_matches(
            "gemini-3-pro-image-4k",
            "gemini-3-pro-image"
        ));
        assert!(model_scope_matches("imagen", "imagen-3.0-generate-001"));
    }

    #[test]
    fn model_scoped_quota_forbidden_does_not_lock_whole_account() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);
        let mut q = QuotaData::new();
        q.is_forbidden = true;
        q.forbidden_reason =
            Some("Forbidden (403): User not authorized to access model claude-3-5-sonnet".into());

        account.update_quota(q);

        assert!(!account.quota.as_ref().unwrap().is_forbidden);
        assert!(account.forbidden_models.contains("claude-3-5-sonnet"));
    }

    #[test]
    fn ignores_service_disabled_project_level_error() {
        let service_disabled_json = r#"{
            "error": {
                "code": 403,
                "message": "Cloud Code API has not been used in project 123456 before or it is disabled. Enable it by visiting https://console.developers.google.com/apis/api/cloudaistudio.googleapis.com/overview?project=123456 then retry.",
                "status": "PERMISSION_DENIED",
                "details": [
                    {
                        "@type": "type.googleapis.com/google.rpc.Help",
                        "links": [
                            {
                                "description": "Google developers console API activation",
                                "url": "https://console.developers.google.com/apis/api/cloudaistudio.googleapis.com/overview?project=123456"
                            }
                        ]
                    },
                    {
                        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                        "reason": "SERVICE_DISABLED",
                        "domain": "googleapis.com",
                        "metadata": {
                            "consumer": "projects/123456",
                            "service": "cloudaistudio.googleapis.com"
                        }
                    }
                ]
            }
        }"#;

        assert!(
            AccountBanInfo::classify_upstream(403, service_disabled_json).is_none(),
            "项目级 SERVICE_DISABLED 不得误判为账号级永久封禁"
        );
    }

    #[test]
    fn hard_forbidden_preserved_even_when_validation_blocked() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);
        account.banned = false;
        account.proxy_disabled = true;
        account.proxy_disabled_reason = Some("Forbidden (403): Location not supported".into());
        let mut q = QuotaData::new();
        q.is_forbidden = true;
        q.forbidden_reason = Some("Forbidden (403): Location not supported".into());
        account.quota = Some(q);

        // 此时账号并发遇到了验证挑战
        account.validation_blocked = true;
        account.validation_blocked_until = Some(chrono::Utc::now().timestamp() + 600);

        // Daily 200 配额到来
        let mut fresh_quota = QuotaData::new();
        fresh_quota.is_forbidden = false;
        account.update_quota(fresh_quota);

        let quota = account.quota.as_ref().unwrap();
        assert!(
            quota.is_forbidden,
            "即使同时存在 validation 锁，既有的 hard 403 锁定也绝不能被 Daily 200 冲刷丢弃"
        );
        assert_eq!(
            quota.forbidden_reason.as_deref(),
            Some("Forbidden (403): Location not supported")
        );
    }

    #[test]
    fn manual_proxy_disabled_separated_from_system_locks() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);
        account.manual_proxy_disabled = true;
        account.proxy_disabled = true;
        account.proxy_disabled_reason = Some("testing manual".into());

        let now = chrono::Utc::now().timestamp();
        assert!(!account.has_active_system_lock(now));

        // 发生 403 系统锁
        account.proxy_disabled_reason = Some("Forbidden (403): Location not supported".into());
        assert!(account.has_active_system_lock(now));
    }

    #[test]
    fn validation_lock_persists_after_reprobe_cooldown() {
        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);
        account.validation_blocked = true;
        account.validation_blocked_until = Some(100);

        assert!(account.is_validation_block_active(99));
        assert!(account.is_validation_block_active(100));
        assert!(account.is_validation_block_active(101));
        assert!(!account.is_validation_reprobe_due(99));
        assert!(account.is_validation_reprobe_due(100));
        assert!(account.is_validation_reprobe_due(101));

        account.validation_blocked_until = Some(0);
        assert!(account.is_validation_block_active(999));
        assert!(account.is_validation_reprobe_due(999));
    }

    #[test]
    fn test_wildcard_match_patterns() {
        // 精确匹配
        assert!(wildcard_match("claude-3-7-sonnet", "claude-3-7-sonnet"));
        assert!(!wildcard_match("claude-3-7-sonnet", "claude-3-5-sonnet"));

        // 大小写不敏感
        assert!(wildcard_match("Claude-*", "claude-3-7-sonnet"));
        assert!(wildcard_match("gemini-*", "GEMINI-2.5-PRO"));

        // 单星号全匹配
        assert!(wildcard_match("*", "anything"));
        assert!(wildcard_match("*", ""));

        // 前缀通配
        assert!(wildcard_match("claude*", "claude-3-5-sonnet"));
        assert!(wildcard_match("claude-*", "claude-3-5-sonnet"));
        assert!(!wildcard_match("claude-*", "gemini-flash"));

        // 后缀通配
        assert!(wildcard_match("*-flash", "gemini-2.5-flash"));
        assert!(wildcard_match("*-flash*", "gemini-2.5-flash-thinking"));

        // 包含通配
        assert!(wildcard_match("*pro*", "gemini-2.5-pro"));
        assert!(wildcard_match("*pro*", "claude-3-pro-max"));
        assert!(!wildcard_match("*pro*", "gemini-flash"));

        // 问号单字符匹配
        assert!(wildcard_match("gemini-?.?-flash", "gemini-2.5-flash"));
        assert!(!wildcard_match("gemini-?.?-flash", "gemini-20.5-flash"));

        // 多星号混合
        assert!(wildcard_match(
            "gemini-*-flash-*",
            "gemini-2.5-flash-thinking"
        ));
        assert!(!wildcard_match("gemini-*-flash-*", "gemini-2.5-flash"));
    }

    #[test]
    fn test_model_access_rules() {
        // Mode::All 默认允许所有
        let all_rule = ModelAccessRule {
            mode: ModelAccessMode::All,
            patterns: vec!["claude*".into()],
        };
        assert!(all_rule.allows("claude-3-7-sonnet"));
        assert!(all_rule.allows("gemini-2.5-pro"));

        // Mode::Allow 白名单
        let allow_rule = ModelAccessRule {
            mode: ModelAccessMode::Allow,
            patterns: vec!["claude*".into(), "gemini-*-flash*".into()],
        };
        assert!(allow_rule.allows("claude-3-5-sonnet"));
        assert!(allow_rule.allows("gemini-2.5-flash-thinking"));
        assert!(!allow_rule.allows("gemini-2.5-pro"));

        // Mode::Deny 黑名单
        let deny_rule = ModelAccessRule {
            mode: ModelAccessMode::Deny,
            patterns: vec!["*opus*".into(), "gemini-*-pro*".into()],
        };
        assert!(!deny_rule.allows("claude-opus-4-6"));
        assert!(!deny_rule.allows("gemini-2.5-pro"));
        assert!(deny_rule.allows("claude-3-5-sonnet"));
        assert!(deny_rule.allows("gemini-2.5-flash"));
    }

    #[test]
    fn test_update_quota_does_not_mix_enterprise_and_personal_groups() {
        let reset = (chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339();
        let snapshot = |name: &str, bucket_id: &str, fraction: f64| {
            let mut quota = QuotaData::new();
            quota.quota_groups = Some(vec![crate::models::quota::QuotaGroup {
                display_name: name.to_string(),
                description: None,
                buckets: vec![crate::models::quota::QuotaBucket {
                    bucket_id: bucket_id.to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: fraction,
                    reset_time: reset.clone(),
                    observed_at: Some(chrono::Utc::now().timestamp_millis()),
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            }]);
            quota
        };
        let personal = || snapshot("Gemini Models", "gemini-weekly", 1.0);
        let enterprise = || snapshot("Gemini Enterprise Quota", "gemini-enterprise-weekly", 0.25);

        for (old, fresh, expected) in [
            (personal(), enterprise(), "gemini-enterprise-weekly"),
            (enterprise(), personal(), "gemini-weekly"),
        ] {
            let mut account = Account::new(
                "acc-enterprise".to_string(),
                "corp@example.invalid".to_string(),
                TokenData::new(
                    "access".to_string(),
                    "refresh".to_string(),
                    3600,
                    Some("corp@example.invalid".to_string()),
                    None,
                    None,
                    true,
                    None,
                ),
            );
            account.update_quota(old);
            account.update_quota(fresh);
            // A refresh without any summary keeps the last known group.
            account.update_quota(QuotaData::new());
            let groups = account.quota.unwrap().quota_groups.unwrap();
            let ids: Vec<_> = groups
                .iter()
                .flat_map(|g| g.buckets.iter().map(|b| b.bucket_id.as_str()))
                .collect();
            assert_eq!(ids, [expected]);
        }
    }

    #[test]
    fn account_update_quota_rejects_older_expired_snapshot_over_newer_expired_bucket() {
        let now = chrono::Utc::now().timestamp();
        let past_reset_newer = chrono::DateTime::from_timestamp(now - 1800, 0)
            .unwrap()
            .to_rfc3339();
        let past_reset_older = chrono::DateTime::from_timestamp(now - 3600, 0)
            .unwrap()
            .to_rfc3339();
        let future_reset = chrono::DateTime::from_timestamp(now + 7200, 0)
            .unwrap()
            .to_rfc3339();

        let token = TokenData::new(
            "test".into(),
            "test".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        let mut account = Account::new("test".into(), "test@test.invalid".into(), token);

        // 1. Both previous (newer) and incoming (older) have expired reset_time: keep newer previous.
        let mut newer_expired = QuotaData::new();
        newer_expired.last_updated = now - 60;
        newer_expired.quota_groups = Some(vec![crate::models::quota::QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: vec![crate::models::quota::QuotaBucket {
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining_fraction: 0.9,
                reset_time: past_reset_newer.clone(),
                observed_at: Some((now - 60) * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            }],
        }]);
        account.update_quota(newer_expired);

        let mut older_expired = QuotaData::new();
        older_expired.last_updated = now - 120;
        older_expired.quota_groups = Some(vec![crate::models::quota::QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: vec![crate::models::quota::QuotaBucket {
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining_fraction: 0.2,
                reset_time: past_reset_older,
                observed_at: Some((now - 120) * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            }],
        }]);
        account.update_quota(older_expired);

        let retained = &account
            .quota
            .as_ref()
            .unwrap()
            .quota_groups
            .as_ref()
            .unwrap()[0]
            .buckets[0];
        assert_eq!(retained.reset_time, past_reset_newer);
        assert_eq!(retained.observed_at, Some((now - 60) * 1000));

        // 2. Fresh non-expired snapshot still replaces an expired previous bucket (#4048 invariant).
        let mut fresh_non_expired = QuotaData::new();
        fresh_non_expired.last_updated = now - 90;
        fresh_non_expired.quota_groups = Some(vec![crate::models::quota::QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: vec![crate::models::quota::QuotaBucket {
                bucket_id: "gemini-weekly".to_string(),
                window: "weekly".to_string(),
                remaining_fraction: 1.0,
                reset_time: future_reset.clone(),
                observed_at: Some((now - 90) * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            }],
        }]);
        account.update_quota(fresh_non_expired);

        let updated = &account
            .quota
            .as_ref()
            .unwrap()
            .quota_groups
            .as_ref()
            .unwrap()[0]
            .buckets[0];
        assert_eq!(updated.reset_time, future_reset);
    }
}
