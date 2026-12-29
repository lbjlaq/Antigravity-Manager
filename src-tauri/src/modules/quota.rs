use crate::models::AccountBanInfo;
use crate::models::QuotaData;
use crate::modules::config;
use crate::proxy::upstream::business_ai_code;
use once_cell::sync::Lazy;
use rquest;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// 配额模块专属端点健康追踪器（独立观察期 60s），
/// 与主代理网关的 GLOBAL_ENDPOINT_HEALTH 严格解耦，
/// 坚决杜绝后台配额轮询与 project_id 探针超时污染推理主力端点（Issue #3506, PR #3680）
static QUOTA_ENDPOINT_HEALTH: Lazy<crate::proxy::upstream::client::EndpointHealthTracker> =
    Lazy::new(|| {
        crate::proxy::upstream::client::EndpointHealthTracker::new(std::time::Duration::from_secs(
            60,
        ))
    });

pub fn get_quota_endpoint_health() -> &'static crate::proxy::upstream::client::EndpointHealthTracker
{
    &QUOTA_ENDPOINT_HEALTH
}

// Quota API endpoints (fallback order: Daily → Sandbox)
//
// [FIX Issue #3525] Daily 优先，与官方 Antigravity language_server 的出站端点一致。
// Daily 为官方主力端点；Sandbox 为快速沙箱备用。
//
// 配额读数必须来自与推理相同的 host（`V1_INTERNAL_BASE_URL_FALLBACKS`）。
// Prod (`cloudcode-pa.googleapis.com`) 已在 6a4806e 从推理端点中移除，但它对同一账号
// 返回的 Gemini 配额与 Daily / Sandbox 不一致（耗尽账号报 100%，可用账号报 0%）。
// `EndpointHealthTracker` 会把 Prod 当作健康主端点排在 Sandbox 之前，
// 所以只要 Daily 失败一次，账号页的额度就会在两套数字之间跳变。
const QUOTA_API_ENDPOINTS: [&str; 2] = [
    "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels",
    "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:fetchAvailableModels",
];

// Quota Summary API endpoints (weekly + 5h grouped quota, fallback order: Daily → Sandbox)
const QUOTA_SUMMARY_ENDPOINTS: [&str; 2] = [
    "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary",
    "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:retrieveUserQuotaSummary",
];

/// Critical retry threshold: considered near recovery when quota reaches 95%
const NEAR_READY_THRESHOLD: i32 = 95;
const MAX_RETRIES: u32 = 3;
const RETRY_DELAY_SECS: u64 = 30;

fn active_persisted_model_limit<'a>(
    limits: &'a std::collections::HashMap<String, crate::models::account::LiveLimitStatus>,
    model: &str,
    now: i64,
) -> Option<&'a crate::models::account::LiveLimitStatus> {
    let standard_name = crate::proxy::common::model_mapping::normalize_to_standard_id(model);
    limits.iter().find_map(|(key, status)| {
        (crate::proxy::rate_limit::is_active_persisted_long_limit(key, status, now)
            && (key.eq_ignore_ascii_case(model)
                || standard_name
                    .as_ref()
                    .is_some_and(|standard| key == standard)))
        .then_some(status)
    })
}

#[derive(Debug, Serialize, Deserialize)]
struct QuotaResponse {
    models: std::collections::HashMap<String, crate::models::OfficialModelInfo>,
    #[serde(rename = "deprecatedModelIds")]
    deprecated_model_ids: Option<std::collections::HashMap<String, DeprecatedModelInfo>>,
    #[serde(rename = "agentModelSorts", default)]
    agent_model_sorts: Vec<AgentModelSort>,
    #[serde(rename = "imageGenerationModelIds", default)]
    image_generation_model_ids: Vec<String>,
    #[serde(rename = "tieredModelIds", default)]
    tiered_model_ids: Option<std::collections::HashMap<String, Vec<String>>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AgentModelSort {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    #[serde(default)]
    groups: Vec<AgentModelSortGroup>,
}

#[derive(Debug, Serialize, Deserialize)]
struct AgentModelSortGroup {
    #[serde(rename = "modelIds", default)]
    model_ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct DeprecatedModelInfo {
    #[serde(rename = "newModelId")]
    new_model_id: String,
}

// ---- retrieveUserQuotaSummary 响应反序列化结构 ----

#[derive(Debug, Deserialize)]
pub(crate) struct QuotaSummaryResponse {
    groups: Vec<QuotaSummaryGroup>,
}

impl QuotaSummaryResponse {
    pub(crate) fn into_groups(self, observed_at: i64) -> Vec<crate::models::quota::QuotaGroup> {
        self.groups
            .into_iter()
            .map(|g| crate::models::quota::QuotaGroup {
                display_name: g.display_name.unwrap_or_default(),
                description: g.description,
                buckets: g
                    .buckets
                    .into_iter()
                    .filter_map(|b| parse_quota_summary_bucket(b, observed_at))
                    .collect(),
            })
            .collect()
    }
}

#[derive(Debug, Deserialize)]
struct QuotaSummaryGroup {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    description: Option<String>,
    #[serde(default)]
    buckets: Vec<QuotaSummaryBucket>,
}

#[derive(Debug, Deserialize)]
struct QuotaSummaryBucket {
    #[serde(rename = "bucketId")]
    bucket_id: Option<String>,
    window: Option<String>,
    #[serde(rename = "remainingFraction")]
    remaining_fraction: Option<f64>,
    #[serde(rename = "resetTime")]
    reset_time: Option<String>,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LoadProjectResponse {
    #[serde(rename = "cloudaicompanionProject")]
    project_id: Option<String>,
    #[serde(rename = "currentTier")]
    current_tier: Option<Tier>,
    #[serde(rename = "paidTier")]
    paid_tier: Option<Tier>,
    #[serde(rename = "isWorkspaceUser")]
    is_workspace_user: Option<bool>,
    #[serde(rename = "allowedTiers")]
    allowed_tiers: Option<Vec<Tier>>,
    #[allow(dead_code)]
    #[serde(rename = "ineligibleTiers")]
    ineligible_tiers: Option<Vec<IneligibleTier>>,
}

#[derive(Debug, Deserialize)]
struct IneligibleTier {
    #[allow(dead_code)]
    #[serde(rename = "reasonCode")]
    reason_code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Tier {
    #[allow(dead_code)]
    is_default: Option<bool>,
    id: Option<String>,
    #[allow(dead_code)]
    #[serde(rename = "quotaTier")]
    quota_tier: Option<String>,
    name: Option<String>,
    #[allow(dead_code)]
    slug: Option<String>,
}

/// 账号状态探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BanProbeOutcome {
    /// 数据面推理端点明确返回封禁证据。
    Banned(AccountBanInfo),
    /// 数据面推理端点明确返回账号验证挑战，保留原始响应以提取验证链接。
    ValidationRequired(String),
    /// 数据面推理端点返回 2xx：账号当前可正常推理。
    Healthy,
    /// 网络错误 / 429 / 5xx / 非封禁类 403 等，无法判断（绝不能据此解封）。
    Unknown,
}

/// 数据面推理端点（权威封禁探针：Daily 主力 + Prod 兜底互备）。
///
/// 实测：控制面端点（`loadCodeAssist` / `fetchAvailableModels` /
/// `retrieveUserQuotaSummary` / `countTokens`）对被 TOS 封禁的账号仍返回 200；
/// 只有真正的推理入口 `v1internal:generateContent` 会在鉴权层直接返回
/// `403 PERMISSION_DENIED` + `TOS_VIOLATION`。
///
/// 因此封禁探测必须发送一个最小推理请求，且不能复用配额端点或控制面元数据接口。
const BAN_PROBE_ENDPOINTS: [&str; 2] = [
    "https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent",
    "https://cloudcode-pa.googleapis.com/v1internal:generateContent",
];

/// 纯函数：把一次探针响应归类为封禁 / 未封禁 / 未知。
///
/// 2xx 必须包含真实的 Google 模型响应结构（`candidates`），避免代理拦截页或假 200 误解封；
/// 验证挑战是独立于封禁的账号级阻断证据，必须落验证锁，不能被压缩成 `Unknown`
/// 后交给控制面配额接口决定；地区限制、模型级 403、429、5xx 等仍保持 `Unknown`。
pub(crate) fn classify_ban_probe_response(status: u16, body: &str) -> BanProbeOutcome {
    if crate::models::account::is_html_error_page(body) {
        return BanProbeOutcome::Unknown;
    }

    if (200..300).contains(&status) {
        if body.contains("\"candidates\"") {
            return BanProbeOutcome::Healthy;
        }
        return BanProbeOutcome::Unknown;
    }
    if status != 403 {
        return BanProbeOutcome::Unknown;
    }

    // 验证挑战与 TOS 封禁是不同状态：前者需要用户完成验证，后者需要申诉。
    // 二者都优先于控制面配额 200，不能降级为无法判断。
    if let Some(info) = AccountBanInfo::classify_upstream(403, body) {
        return BanProbeOutcome::Banned(info);
    }
    if is_validation_challenge_body(body) {
        return BanProbeOutcome::ValidationRequired(body.to_string());
    }
    // 区域限制 / 模型级权限拒绝不是账号级封禁或验证。
    BanProbeOutcome::Unknown
}

/// 探测账号是否被上游封禁。
///
/// 使用官方目录选出的后台模型发送简短的 `generateContent` 请求：
/// - 2xx ⇒ `Healthy`（可作为解封权威依据）；
/// - 403 + 验证证据 ⇒ `ValidationRequired`；
/// - 403 + TOS 证据 ⇒ `Banned`；
/// - 其余 ⇒ `Unknown`，必须保持现有封禁状态，绝不能据此解封。
///
/// `project_id` 缺失时仍会发请求：封禁账号在鉴权层即被拦截，不影响 403 识别；
/// 正常账号若因缺少 project 返回 400，会落到 `Unknown`，由后续配额刷新补齐 project 后重试。
pub async fn probe_account_ban(
    access_token: &str,
    project_id: Option<&str>,
    account_id: Option<&str>,
    account_email: Option<&str>,
) -> BanProbeOutcome {
    // 使用随机 UUID 会话标识，避免暴露 `ban_probe_` 等自动化探针特征。
    let session_id = uuid::Uuid::new_v4().to_string();

    let Some(payload) =
        build_ban_probe_payload_with_email(project_id, account_id, account_email, &session_id)
    else {
        tracing::debug!("No active catalog model available for ban probe");
        return BanProbeOutcome::Unknown;
    };
    // 对齐常规代理请求的 Chrome TLS/JA3 指纹，降低后台探针与正常流量之间的特征差异（#4201）
    let client = create_chrome_client(account_id).await;

    if let Some(license) =
        business_ai_code::resolve_license(&client, account_id, access_token).await
    {
        return probe_enterprise_ban(
            &client,
            business_ai_code::API_BASE_URL,
            access_token,
            account_id,
            &license,
            payload,
        )
        .await;
    }
    probe_ban_endpoints(
        &client,
        &BAN_PROBE_ENDPOINTS,
        access_token,
        account_id,
        // [Issue #4357] 消费级账号（aicode-consumers）探针请求同样必须携带轨道头，
        // 否则 Unified(884) 双通道账号会被误判为 403 封禁；企业/GCP 账号保持原样。
        crate::modules::credential_contract::is_consumer_project(project_id),
        &payload,
    )
    .await
}

/// 持证账号在 `BAN_PROBE_ENDPOINTS` 上恒为 403，探针必须走推理实际使用的企业端点，
/// 否则账号一旦被 403 锁定就永远等不到 `Healthy` 来解锁。
/// 默认探针模型不在许可证目录内时改用目录中的模型，避免模型级拒绝被当成无法判断。
async fn probe_enterprise_ban(
    client: &rquest::Client,
    api_base_url: &str,
    access_token: &str,
    account_id: Option<&str>,
    license: &business_ai_code::EnterpriseLicense,
    mut payload: serde_json::Value,
) -> BanProbeOutcome {
    match business_ai_code::fetch_models(client, api_base_url, access_token, license).await {
        Ok(models) => {
            let is_available = models.iter().any(|model| payload["model"] == model.name);
            let substitute = models.iter().find(|model| model.recommended == Some(true));
            if let (false, Some(model)) = (is_available, substitute) {
                payload["model"] = json!(model.name);
            }
        }
        Err(error) => {
            tracing::debug!(%error, "Enterprise catalog unavailable, using the default probe model")
        }
    }
    let url = format!("{}:generateContent", license.endpoint_at(api_base_url));
    probe_ban_endpoints(
        client,
        &[&url],
        access_token,
        account_id,
        false,
        &license.build_request(&payload),
    )
    .await
}

async fn probe_ban_endpoints(
    client: &rquest::Client,
    endpoints: &[&str],
    access_token: &str,
    account_id: Option<&str>,
    consumer_track: bool,
    payload: &serde_json::Value,
) -> BanProbeOutcome {
    let mut last_outcome = BanProbeOutcome::Unknown;

    for ep_url in endpoints {
        let request = client
            .post(*ep_url)
            .timeout(std::time::Duration::from_secs(15))
            .bearer_auth(access_token)
            .header(
                rquest::header::USER_AGENT,
                crate::constants::current_egress_user_agent().as_str(),
            )
            // 显式声明 Connection: close，禁止复用 Google 403 封号后被切断的 TCP 连接，
            // 彻底根除短时连续探测时的 UNEXPECTED_EOF / 假 Unknown 异常
            .header(rquest::header::CONNECTION, "close")
            .json(payload);
        let response = with_consumer_track(request, consumer_track).send().await;

        match response {
            Ok(response) => {
                let status = response.status().as_u16();
                let text = response.text().await.unwrap_or_default();
                let outcome = classify_ban_probe_response(status, &text);
                tracing::debug!(
                    account = account_id.unwrap_or("<unknown>"),
                    endpoint = ep_url,
                    %status,
                    outcome = ?outcome,
                    "Ban probe completed"
                );
                // 封禁探针为纯后台健康诊断，绝不写入流量日志，保持监控面板清爽纯净
                match outcome {
                    BanProbeOutcome::Banned(_)
                    | BanProbeOutcome::ValidationRequired(_)
                    | BanProbeOutcome::Healthy => return outcome,
                    BanProbeOutcome::Unknown => {
                        last_outcome = outcome;
                        continue;
                    }
                }
            }
            Err(e) => {
                tracing::debug!(
                    account = account_id.unwrap_or("<unknown>"),
                    endpoint = ep_url,
                    error = %e,
                    "Ban probe endpoint failed, trying next"
                );
                continue;
            }
        }
    }

    last_outcome
}

const BAN_PROBE_PROMPTS: &[&str] = &[
    "Reply with OK if ready.",
    "Confirm readiness in one short word.",
    "Give a one-word greeting.",
    "What is 2 + 2? Answer with just the number.",
];

#[cfg(test)]
fn build_ban_probe_payload(
    project_id: Option<&str>,
    account_id: Option<&str>,
    session_id: &str,
) -> Option<serde_json::Value> {
    build_ban_probe_payload_with_email(project_id, account_id, None, session_id)
}

fn build_ban_probe_payload_with_email(
    project_id: Option<&str>,
    account_id: Option<&str>,
    account_email: Option<&str>,
    session_id: &str,
) -> Option<serde_json::Value> {
    use crate::models::OfficialModelCatalog;
    use rand::seq::SliceRandom;

    // 目录可能返回标记为 Leaving Soon 的候选，其中包括原来的 3.8 Flash Medium。
    let probe_model = OfficialModelCatalog::background_model_candidates()
        .into_iter()
        .find(|id| {
            !crate::proxy::common::model_gate::is_retired_model_id(id)
                && OfficialModelCatalog::get(id).is_none_or(|info| {
                    !info.is_disabled()
                        && info.is_internal != Some(true)
                        && !info
                            .tag_title
                            .is_some_and(|tag| tag.eq_ignore_ascii_case("Leaving Soon"))
                })
        })?;
    let mut rng = rand::thread_rng();
    let prompt = BAN_PROBE_PROMPTS
        .choose(&mut rng)
        .copied()
        .unwrap_or(BAN_PROBE_PROMPTS[0]);
    let base_request = json!({
        "model": &probe_model,
        "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
        "systemInstruction": {
            "role": "user",
            "parts": [{ "text": "You are Antigravity, a helpful assistant." }]
        },
        "generationConfig": {
            "maxOutputTokens": 32000,
            "thinkingConfig": {
                "includeThoughts": true,
                "thinkingLevel": "LOW"
            }
        }
    });

    let mut wrapped = crate::proxy::mappers::gemini::wrapper::wrap_request(
        &base_request,
        project_id.unwrap_or(""),
        &probe_model,
        account_id,
        Some(session_id),
        None,
    );
    let (official_user_agent, _) =
        crate::proxy::mappers::common_utils::resolve_official_fingerprint_for_account(
            None,
            account_email,
        );
    wrapped["userAgent"] = json!(official_user_agent);
    Some(wrapped)
}

/// Get shared HTTP Client (15s timeout) with Chrome TLS/JA3 emulation for inference probes
async fn create_chrome_client(account_id: Option<&str>) -> rquest::Client {
    if let Some(pool) = crate::proxy::proxy_pool::get_global_proxy_pool() {
        pool.get_effective_client(account_id, 15).await
    } else {
        crate::utils::http::get_client_for_account(account_id)
    }
}

/// Get shared HTTP Client (15s timeout) for pure info fetching (No JA3)
async fn create_standard_client(account_id: Option<&str>) -> rquest::Client {
    if let Some(pool) = crate::proxy::proxy_pool::get_global_proxy_pool() {
        pool.get_effective_standard_client(account_id, 15).await
    } else {
        crate::utils::http::get_standard_client_for_account(account_id)
    }
}

/// Get shared HTTP Client (60s timeout) for pure info fetching (No JA3)
#[allow(dead_code)] // 预留给预热/后台任务调用
async fn create_long_standard_client(account_id: Option<&str>) -> rquest::Client {
    if let Some(pool) = crate::proxy::proxy_pool::get_global_proxy_pool() {
        pool.get_effective_standard_client(account_id, 60).await
    } else {
        crate::utils::http::get_long_standard_client_for_account(account_id)
    }
}

// 项目 / 档位解析端点（fallback order: Daily → Sandbox → Prod）
const CLOUD_CODE_LOAD_PROJECT_ENDPOINTS: [&str; 3] = [
    "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
    "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:loadCodeAssist",
    "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
];

/// Fetch project ID and subscription tier
async fn fetch_project_id(
    access_token: &str,
    email: &str,
    account_id: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>) {
    let client = create_standard_client(account_id).await;
    let account = account_id.and_then(|id| crate::modules::load_account(id).ok());
    // Explicit GCP projects keep their original business context.
    let consumer = account.as_ref().is_some_and(|a| {
        crate::modules::credential_contract::is_consumer_project(a.token.project_id.as_deref())
            || (!a.token.is_gcp_tos
                && (a.token.key() == crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY
                    || a.quota
                        .as_ref()
                        .and_then(|q| q.raw_tier.as_deref())
                        .is_some_and(|id| id.starts_with("ws-"))))
    });
    fetch_project_from_endpoints(
        &client,
        get_quota_endpoint_health(),
        &CLOUD_CODE_LOAD_PROJECT_ENDPOINTS,
        access_token,
        email,
        consumer,
        business_ai_code::API_BASE_URL,
        account.as_ref().and_then(|a| a.token.project_id.as_deref()),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_project_from_endpoints(
    client: &rquest::Client,
    health_tracker: &crate::proxy::upstream::client::EndpointHealthTracker,
    endpoints: &[&str],
    access_token: &str,
    email: &str,
    consumer: bool,
    enterprise_api_base_url: &str,
    bound_project: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>) {
    let meta = json!({"metadata": {"ideType": "ANTIGRAVITY"}});
    let candidate_endpoints = health_tracker.get_ordered_endpoints(endpoints);

    for (ep_idx, ep_url) in candidate_endpoints.iter().enumerate() {
        let request = client
            .post(*ep_url)
            .timeout(std::time::Duration::from_secs(15))
            .header(
                rquest::header::AUTHORIZATION,
                format!("Bearer {}", access_token),
            )
            .header(rquest::header::CONTENT_TYPE, "application/json")
            .header(
                rquest::header::USER_AGENT,
                crate::constants::current_egress_user_agent().as_str(),
            );
        let res = with_consumer_track(request, consumer)
            .json(&meta)
            .send()
            .await;

        match res {
            Ok(res) => {
                let status = res.status();
                if status.is_success() {
                    health_tracker.mark_success(ep_url);
                    if let Ok(mut raw_value) = res.json::<serde_json::Value>().await {
                        // Unbound 884 Unified tokens are initially tagged `antigravity_gcp` +
                        // `is_gcp_tos = true` and lack `project_id`, causing `loadCodeAssist`
                        // without `X-Aicode-Account-Track: consumer` to return an empty project
                        // and `GOOGLE_TOS_NOT_SUPPORTED_BY_CLIENT`. Retry once on the consumer
                        // track and adopt it only if the server returns a consumer/Workspace project.
                        let mut retry_consumer_track = !consumer
                            && crate::proxy::project_resolver::should_retry_load_project_with_consumer_track(
                                &raw_value,
                            );
                        // Licensed Gemini Enterprise accounts receive the same empty response, and
                        // the consumer track would answer them with a personal free tier. The
                        // license is the only signal that tells the two apart.
                        if retry_consumer_track {
                            match business_ai_code::lookup_license(
                                client,
                                enterprise_api_base_url,
                                access_token,
                                bound_project,
                            )
                            .await
                            {
                                Ok(Some(license)) => {
                                    let tier = "ENTERPRISE".to_string();
                                    return (
                                        Some(license.project_id),
                                        Some(tier.clone()),
                                        Some(tier),
                                    );
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    // An unknown license state must not overwrite an explicit GCP project.
                                    retry_consumer_track =
                                        !crate::modules::credential_contract::is_custom_gcp_project(
                                            bound_project,
                                        );
                                    crate::modules::logger::log_warn(&format!(
                                        "⚠️  [{}] Gemini Enterprise license lookup failed: {}",
                                        email, error
                                    ));
                                }
                            }
                        }
                        if retry_consumer_track {
                            let retry_req = client
                                .post(*ep_url)
                                .timeout(std::time::Duration::from_secs(15))
                                .header(
                                    rquest::header::AUTHORIZATION,
                                    format!("Bearer {}", access_token),
                                )
                                .header(rquest::header::CONTENT_TYPE, "application/json")
                                .header(
                                    rquest::header::USER_AGENT,
                                    crate::constants::current_egress_user_agent().as_str(),
                                );
                            match with_consumer_track(retry_req, true)
                                .json(&meta)
                                .send()
                                .await
                            {
                                Ok(retry_res) if retry_res.status().is_success() => {
                                    if let Ok(retry_val) =
                                        retry_res.json::<serde_json::Value>().await
                                    {
                                        if crate::proxy::project_resolver::is_consumer_load_project_response(
                                            &retry_val,
                                        ) {
                                            crate::modules::logger::log_info(&format!(
                                                "🔄 [{}] loadCodeAssist switched to consumer track at {}",
                                                email, ep_url
                                            ));
                                            raw_value = retry_val;
                                        }
                                    }
                                }
                                Ok(retry_res) => {
                                    tracing::debug!(
                                        account = %email,
                                        endpoint = ep_url,
                                        status = %retry_res.status(),
                                        "loadCodeAssist consumer-track retry returned non-2xx; keeping original response"
                                    );
                                }
                                Err(e) => {
                                    tracing::debug!(
                                        account = %email,
                                        endpoint = ep_url,
                                        error = %e,
                                        "loadCodeAssist consumer-track retry failed; keeping original response"
                                    );
                                }
                            }
                        }

                        if let Ok(data) = serde_json::from_value::<LoadProjectResponse>(raw_value) {
                            let project_id = data.project_id.clone();

                            // paidTier 优先；Workspace 缺少付费等级时不能被 currentTier 降为个人免费档。
                            let raw_tier = data
                                .paid_tier
                                .as_ref()
                                .and_then(|t| t.id.clone().or_else(|| t.name.clone()))
                                .filter(|tier| !tier.trim().is_empty())
                                .or_else(|| {
                                    (data.is_workspace_user == Some(true))
                                        .then(|| "ENTERPRISE".to_string())
                                })
                                .or_else(|| {
                                    data.current_tier
                                        .as_ref()
                                        .and_then(|t| t.id.clone().or_else(|| t.name.clone()))
                                })
                                .or_else(|| {
                                    data.allowed_tiers.as_ref().and_then(|allowed| {
                                        allowed
                                            .iter()
                                            .find(|t| {
                                                t.id.as_deref() == Some("free-tier")
                                                    || t.is_default == Some(true)
                                            })
                                            .and_then(|t| t.id.clone().or_else(|| t.name.clone()))
                                    })
                                })
                                .unwrap_or_else(|| "free-tier".to_string());

                            let subscription_tier = {
                                let normalized =
                                    crate::models::quota::normalize_subscription_tier(&raw_tier);
                                if crate::models::quota::is_known_tier(&normalized)
                                    || crate::models::quota::workspace_subscription_tier(&raw_tier)
                                        .is_some()
                                {
                                    Some(normalized)
                                } else {
                                    // standard-tier 或其他未知档位安全归入 FREE
                                    Some("FREE".to_string())
                                }
                            };

                            if let Some(ref tier) = subscription_tier {
                                crate::modules::logger::log_info(&format!(
                                    "📊 [{}] Subscription identified successfully: {} (raw: {})",
                                    email, tier, raw_tier
                                ));
                            }

                            if ep_idx > 0 {
                                crate::modules::logger::log_info(&format!(
                                    "loadCodeAssist fallback succeeded at endpoint #{} ({})",
                                    ep_idx + 1,
                                    ep_url
                                ));
                            }

                            return (project_id, subscription_tier, Some(raw_tier));
                        }
                    }
                } else {
                    if crate::proxy::upstream::client::should_try_next_endpoint_for_url(
                        status, ep_url,
                    ) {
                        health_tracker.mark_failure(ep_url);
                    }
                    crate::modules::logger::log_warn(&format!(
                        "⚠️  [{}] loadCodeAssist failed at {}: Status: {}",
                        email, ep_url, status
                    ));
                    continue;
                }
            }
            Err(e) => {
                health_tracker.mark_failure(ep_url);
                crate::modules::logger::log_error(&format!(
                    "❌ [{}] loadCodeAssist network error at {}: {}",
                    email, ep_url, e
                ));
                continue;
            }
        }
    }

    (None, None, None)
}

/// 解析账号的 project_id（控制面查询，被封禁账号同样会返回 200）。
///
/// 仅用于给数据面封禁探针补齐 project 上下文：探针必须携带真实 project，
/// 正常账号才能返回 2xx；被封禁账号无论 project 是否存在都会在鉴权层被 403 拦截。
pub async fn resolve_project_id(
    access_token: &str,
    email: &str,
    account_id: Option<&str>,
) -> Option<String> {
    fetch_project_id(access_token, email, account_id).await.0
}

/// Unified entry point for fetching account quota
pub async fn fetch_quota(
    access_token: &str,
    email: &str,
    account_id: Option<&str>,
) -> crate::error::AppResult<(QuotaData, Option<String>)> {
    fetch_quota_with_cache(access_token, email, None, account_id).await
}

/// Fetch quota with cache support
pub async fn fetch_quota_with_cache(
    access_token: &str,
    email: &str,
    cached_project_id: Option<&str>,
    account_id: Option<&str>,
) -> crate::error::AppResult<(QuotaData, Option<String>)> {
    // `loadCodeAssist` 是订阅等级的唯一权威来源，必须每次都调用。
    //
    // 历史实现为了「省一次 API 调用」，在 project_id 已缓存且账号已有 tier 时直接跳过
    // loadCodeAssist。后果是：一个账号一旦被写入错误的 tier，就再也不可能被纠正
    // —— 这正是「免费账号被标记成 Pro 后永远是 Pro」无法自愈的原因。
    //
    // 始终调用 loadCodeAssist；仅在上游返回空值时用缓存/已存值兜底，避免网络抖动把数据抹掉。
    let (fresh_project_id, fresh_tier, fresh_raw_tier) =
        fetch_project_id(access_token, email, account_id).await;

    let project_id = fresh_project_id.or_else(|| cached_project_id.map(|s| s.to_string()));

    let existing_account = account_id.and_then(|id| crate::modules::load_account(id).ok());
    let existing_tier = existing_account
        .as_ref()
        .and_then(|acc| acc.quota.as_ref().and_then(|q| q.subscription_tier.clone()));
    let existing_raw_tier = existing_account
        .as_ref()
        .and_then(|acc| acc.quota.as_ref().and_then(|q| q.raw_tier.clone()));

    // 上游值优先；上游这次没给（网络失败 / 未识别）才保留旧值。
    let subscription_tier = fresh_tier.or(existing_tier);
    let raw_tier = fresh_raw_tier.or(existing_raw_tier);

    let client = create_standard_client(account_id).await;
    let (mut quota, project_id) = fetch_quota_from_endpoints(
        &client,
        get_quota_endpoint_health(),
        &QUOTA_API_ENDPOINTS,
        &QUOTA_SUMMARY_ENDPOINTS,
        access_token,
        email,
        account_id,
        project_id,
        subscription_tier,
        raw_tier,
    )
    .await?;

    if !quota.is_forbidden {
        if let Some(license) =
            business_ai_code::resolve_license(&client, account_id, access_token).await
        {
            let (previous, previous_groups) = existing_account
                .and_then(|account| account.quota)
                .map(|quota| (quota.models, quota.quota_groups.unwrap_or_default()))
                .unwrap_or_default();
            apply_enterprise_models(
                &client,
                business_ai_code::API_BASE_URL,
                access_token,
                email,
                &license,
                previous,
                &mut quota,
            )
            .await;
            apply_enterprise_quota(
                &client,
                business_ai_code::API_BASE_URL,
                access_token,
                email,
                &license,
                previous_groups,
                &mut quota,
            )
            .await;
        }
    }
    Ok((quota, project_id))
}

/// 用许可证的模型目录替换 `cloudcode-pa` 返回的模型列表：持证账号的推理只走企业端点，
/// 模型门禁必须以该端点的目录为准。两边都有的模型保留已解析的额度。
/// 目录查询失败或为空时沿用上次快照，避免一次网络抖动让企业模型整体下线。
async fn apply_enterprise_models(
    client: &rquest::Client,
    api_base_url: &str,
    access_token: &str,
    email: &str,
    license: &business_ai_code::EnterpriseLicense,
    previous: Vec<crate::models::quota::ModelQuota>,
    quota: &mut QuotaData,
) {
    let result = business_ai_code::fetch_models(client, api_base_url, access_token, license).await;
    match result {
        Ok(models) if !models.is_empty() => {
            quota.models = models
                .into_iter()
                .map(
                    |model| match quota.models.iter().find(|known| known.name == model.name) {
                        Some(known) => crate::models::quota::ModelQuota {
                            percentage: known.percentage,
                            reset_time: known.reset_time.clone(),
                            ..model
                        },
                        None => model,
                    },
                )
                .collect();
        }
        outcome => {
            crate::modules::logger::log_warn(&format!(
                "⚠️  [{}] Gemini Enterprise model catalog unavailable: {}",
                email,
                outcome.err().unwrap_or_else(|| "empty catalog".to_string())
            ));
            if !previous.is_empty() {
                quota.models = previous;
            }
        }
    }
}

/// 用企业端点的周配额替换 `cloudcode-pa` 返回的分组：后者统计的是个人通道，与持证账号的用量无关。
/// 查询失败时沿用上次未过期的企业配额；没有可沿用的数据时标记为未知，绝不回退到个人通道的数值。
async fn apply_enterprise_quota(
    client: &rquest::Client,
    api_base_url: &str,
    access_token: &str,
    email: &str,
    license: &business_ai_code::EnterpriseLicense,
    previous: Vec<crate::models::quota::QuotaGroup>,
    quota: &mut QuotaData,
) {
    let result =
        business_ai_code::fetch_quota_groups(client, api_base_url, access_token, license).await;
    let groups = match result {
        Ok(groups) if groups.iter().any(|group| !group.buckets.is_empty()) => groups,
        outcome => {
            crate::modules::logger::log_warn(&format!(
                "⚠️  [{}] Gemini Enterprise quota unavailable: {}",
                email,
                outcome.err().unwrap_or_else(|| "empty quota".to_string())
            ));
            let now = chrono::Utc::now().timestamp();
            previous
                .into_iter()
                .filter(|group| group.is_enterprise())
                .filter_map(|mut group| {
                    group.buckets.retain(|bucket| !bucket.is_expired(now));
                    (!group.buckets.is_empty()).then_some(group)
                })
                .collect()
        }
    };

    let limiting = groups
        .iter()
        .flat_map(|group| &group.buckets)
        .min_by(|a, b| a.remaining_fraction.total_cmp(&b.remaining_fraction));
    let (percentage, reset_time) = match limiting {
        Some(bucket) => (
            enterprise_model_percentage(bucket.remaining_fraction),
            bucket.reset_time.clone(),
        ),
        None => (
            crate::models::quota::ModelQuota::UNKNOWN_PERCENTAGE,
            String::new(),
        ),
    };
    for model in &mut quota.models {
        model.percentage = percentage;
        model.reset_time = reset_time.clone();
    }
    quota.enterprise_quota_unknown = limiting.is_none();
    quota.quota_groups = (!groups.is_empty()).then_some(groups);
}

/// 调度器把 0% 视为耗尽并跳过账号，因此仍有余量时至少返回 1%；
/// 耗尽阈值与 `TokenManager` 判定配额桶耗尽的 0.001 保持一致。
fn enterprise_model_percentage(remaining_fraction: f64) -> i32 {
    let percentage = (remaining_fraction * 100.0).round() as i32;
    if remaining_fraction > 0.001 {
        percentage.max(1)
    } else {
        percentage
    }
}

fn with_consumer_track(request: rquest::RequestBuilder, enabled: bool) -> rquest::RequestBuilder {
    if enabled {
        request.header(
            crate::modules::credential_contract::ACCOUNT_TRACK_HEADER,
            crate::modules::credential_contract::ACCOUNT_TRACK_CONSUMER,
        )
    } else {
        request
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn fetch_quota_from_endpoints(
    client: &rquest::Client,
    health_tracker: &crate::proxy::upstream::client::EndpointHealthTracker,
    quota_endpoints: &[&str],
    summary_endpoints: &[&str],
    access_token: &str,
    email: &str,
    account_id: Option<&str>,
    project_id: Option<String>,
    subscription_tier: Option<String>,
    raw_tier: Option<String>,
) -> crate::error::AppResult<(QuotaData, Option<String>)> {
    use crate::error::AppError;

    // Consumer accounts need the consumer project fallback to avoid a misleading full quota
    // when `project` is omitted; enterprise accounts must resolve their own project and must
    // never borrow the consumer project.
    let effective_project = project_id
        .as_deref()
        .map(str::trim)
        .filter(|pid| !pid.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            crate::modules::credential_contract::fallback_project_id_for_email(Some(email))
                .map(str::to_owned)
        });
    let payload = match effective_project.as_deref() {
        Some(pid) => json!({ "project": pid }),
        None => json!({}),
    };

    let mut last_error: Option<AppError> = None;
    let candidate_endpoints = health_tracker.get_ordered_endpoints(quota_endpoints);

    for (ep_idx, ep_url) in candidate_endpoints.iter().enumerate() {
        let has_next = ep_idx + 1 < candidate_endpoints.len();

        let request = client
            .post(*ep_url)
            .timeout(std::time::Duration::from_secs(15))
            .bearer_auth(access_token)
            .header(
                rquest::header::USER_AGENT,
                crate::constants::current_egress_user_agent().as_str(),
            );
        match with_consumer_track(
            request,
            crate::modules::credential_contract::is_consumer_project(effective_project.as_deref()),
        )
        .json(&payload)
        .send()
        .await
        {
            Ok(response) => {
                // Convert HTTP error status to AppError
                if let Err(_) = response.error_for_status_ref() {
                    let status = response.status();

                    if crate::proxy::upstream::client::should_try_next_endpoint_for_url(
                        status, ep_url,
                    ) {
                        health_tracker.mark_failure(ep_url);
                    }

                    // 403 说明该账号本身不可用（未验证 / 被限制），但需排除 HTML 网关错误页与端点级/内部网关型 403（如 Sandbox ÜberProxy Lockdown）。
                    if status == rquest::StatusCode::FORBIDDEN {
                        let text = response.text().await.unwrap_or_default();
                        if crate::models::account::is_html_error_page(&text)
                            || crate::models::account::is_non_account_endpoint_forbidden(&text)
                        {
                            health_tracker.mark_failure(ep_url);
                            crate::modules::logger::log_warn(&format!(
                                "Quota API {} returned non-account endpoint/HTML 403, skipping forbidden snapshot",
                                ep_url
                            ));
                            last_error = Some(AppError::Network(
                                format!(
                                    "Quota API {ep_url} returned a non-account endpoint/HTML 403"
                                ),
                                None,
                            ));
                            continue;
                        }
                        crate::modules::logger::log_warn(&format!(
                            "Account unauthorized (403 Forbidden): {}",
                            text
                        ));
                        // 封禁优先于验证锁，且地区不支持/端点级 403 不应走临时验证锁定 (#3995)
                        let is_validation =
                            crate::models::AccountBanInfo::classify_upstream(403, &text).is_none()
                                && !crate::models::account::is_non_account_403_error(&text)
                                && is_validation_challenge_body(&text);
                        let q = record_quota_403_forbidden(
                            account_id,
                            &text,
                            is_validation,
                            subscription_tier.clone(),
                            raw_tier.clone(),
                        );
                        return Ok((q, project_id.clone()));
                    }

                    let text = response.text().await.unwrap_or_default();

                    // 429/5xx: fallback to next endpoint
                    if has_next
                        && (status == rquest::StatusCode::TOO_MANY_REQUESTS
                            || status.is_server_error())
                    {
                        crate::modules::logger::log_warn(&format!(
                            "Quota API {} returned {}, falling back to next endpoint",
                            ep_url, status
                        ));
                        last_error = Some(AppError::Network(
                            format!("HTTP {} - {}", status, text),
                            Some(status.as_u16()),
                        ));
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        continue; // 换下一个 endpoint
                    }

                    return Err(AppError::Network(
                        format!("API Error: {} - {}", status, text),
                        Some(status.as_u16()),
                    ));
                }

                health_tracker.mark_success(ep_url);

                if ep_idx > 0 {
                    crate::modules::logger::log_info(&format!(
                        "Quota API fallback succeeded at endpoint #{} ({})",
                        ep_idx + 1,
                        ep_url
                    ));
                }

                let quota_response: QuotaResponse =
                    response.json().await.map_err(AppError::from)?;

                let mut quota_data = QuotaData::new();

                // Use debug level for detailed info to avoid console noise
                tracing::debug!("Quota API returned {} models", quota_response.models.len());

                // 提取该账号在官方 fetchAvailableModels 中真实披露支持的推荐/专用模型集合：
                // 1. agentModelSorts (Recommended 核心模型列表，如 gemini-4-argon-*, gemini-3.8-flash-*, claude-opus-5-5-*, claude-sonnet-5-5-* 或 claude-*-4-6, gpt-oss-120b-medium)
                // 2. imageGenerationModelIds (图像生成模型，如 gemini-3.1-flash-image)
                // 3. tieredModelIds (自适应分层模型，如 gemini-3.8-flash-tiered, gemini-3.5-flash-lite)
                let mut official_supported_ids = std::collections::HashSet::new();
                for sort in &quota_response.agent_model_sorts {
                    for group in &sort.groups {
                        for id in &group.model_ids {
                            official_supported_ids.insert(id.trim().to_lowercase());
                        }
                    }
                }
                for id in &quota_response.image_generation_model_ids {
                    official_supported_ids.insert(id.trim().to_lowercase());
                }
                if let Some(ref tiered_map) = quota_response.tiered_model_ids {
                    for ids in tiered_map.values() {
                        for id in ids {
                            official_supported_ids.insert(id.trim().to_lowercase());
                        }
                    }
                }
                // [2026-10-29] 不再向官方可用集合里注入任何“字典存在但未开通”的模型（如 gemini-3.1-flash-lite），
                // 对外模型列表严格等于 fetchAvailableModels 的可用集合。

                // Parse deprecated model routing rules before moving into sync_live_catalog
                let deprecated_redirects: std::collections::HashMap<String, String> =
                    quota_response
                        .deprecated_model_ids
                        .as_ref()
                        .map(|dep| {
                            dep.iter()
                                .map(|(old_id, info)| (old_id.clone(), info.new_model_id.clone()))
                                .collect()
                        })
                        .unwrap_or_default();

                // 使用在线官方推荐结构同步动态目录（替换静态快照推荐列表、分层元数据并刷新模型规格）
                crate::models::OfficialModelCatalog::sync_live_catalog(
                    Some(email),
                    quota_response.models.clone(),
                    &official_supported_ids,
                    quota_response.tiered_model_ids.as_ref(),
                    (!deprecated_redirects.is_empty()).then_some(&deprecated_redirects),
                );

                // Parse deprecated model routing rules
                if let Some(deprecated) = quota_response.deprecated_model_ids {
                    for (old_id, info) in deprecated {
                        // Register forwarding rules (including those mapping to gemini-pro-agent)
                        quota_data
                            .model_forwarding_rules
                            .insert(old_id, info.new_model_id);
                    }
                }

                // 归一化订阅等级。注意：**不再**用模型列表做兜底推断
                // （fetchAvailableModels 对免费号和 Pro 号返回完全相同的全量目录）。
                let final_tier = raw_tier
                    .as_deref()
                    .and_then(crate::models::quota::workspace_subscription_tier)
                    .unwrap_or_else(|| {
                        crate::models::quota::resolve_subscription_tier(
                            subscription_tier.as_deref(),
                        )
                    });
                quota_data.subscription_tier = Some(final_tier.clone());
                quota_data.raw_tier = raw_tier.clone();
                let is_ultra = final_tier == "ULTRA"
                    && raw_tier
                        .as_deref()
                        .and_then(crate::models::quota::workspace_subscription_tier)
                        .is_none();

                // Best-effort: 先行获取分组配额摘要 (weekly + 5h windows)。
                // 若 retrieveUserQuotaSummary 返回明确的人机验证或封禁 403，直接中止配额构建并标记账号受限，
                // 防止静态目录 fetchAvailableModels 200 OK 被误判为 100% 健康账号。
                let (mut quota_groups, summary_denied) = match fetch_quota_summary(
                    client,
                    health_tracker,
                    summary_endpoints,
                    access_token,
                    email,
                    &payload,
                )
                .await
                {
                    QuotaSummaryOutcome::Groups {
                        groups,
                        prior_denial,
                    } => (Some(groups), prior_denial),
                    QuotaSummaryOutcome::AccountBlocked {
                        body,
                        is_validation,
                    } => {
                        let q = record_quota_403_forbidden(
                            account_id,
                            &body,
                            is_validation,
                            Some(final_tier),
                            raw_tier.clone(),
                        );
                        return Ok((q, project_id.clone()));
                    }
                    QuotaSummaryOutcome::Denied => (None, true),
                    QuotaSummaryOutcome::Unavailable => (None, false),
                };

                // A denied summary cannot invalidate a recent, explicit model-level
                // QUOTA_EXHAUSTED response persisted from the inference path.
                let persisted_live_limits = if summary_denied {
                    account_id
                        .and_then(|id| crate::modules::load_account(id).ok())
                        .map(|account| account.live_limited_models)
                        .unwrap_or_default()
                } else {
                    std::collections::HashMap::new()
                };
                let now = chrono::Utc::now().timestamp();

                // Pre-collect any active Gemini 4+ codenames returned by fetchAvailableModels
                // so future dedicated groups (even with short names like "Helium") are isolated
                // from general Gemini/3P pools.
                let mut known_g4_codenames: Vec<String> = Vec::new();
                for (name, info) in &quota_response.models {
                    let nl = name.trim().to_lowercase();
                    if info.is_disabled()
                        || nl.contains("-disabled")
                        || nl.ends_with("_disabled")
                        || nl == "gemini-flash-worker-agy"
                    {
                        continue;
                    }
                    if let Some(code) =
                        crate::proxy::common::model_mapping::extract_gemini4_codename(&nl)
                    {
                        if !known_g4_codenames.iter().any(|c| c == &code) {
                            known_g4_codenames.push(code);
                        }
                    }
                }

                // 遍历官方公开模型目录，将模型可用性与额度解析解耦：
                // 只要模型在官方支持清单且符合旗舰基准线，坚决予以保留，不再因缺少 quotaInfo 而丢弃模型。
                for (name, info) in quota_response.models {
                    let name_lower = name.trim().to_lowercase();

                    // 显式过滤官方明确标记禁用或内部专用的条目（如 disabled: true、-disabled / _disabled、gemini-flash-worker-agy）
                    if info.is_disabled()
                        || name_lower.contains("-disabled")
                        || name_lower.ends_with("_disabled")
                        || name_lower == "gemini-flash-worker-agy"
                    {
                        continue;
                    }

                    let in_official_sort = official_supported_ids.is_empty()
                        || official_supported_ids.contains(&name_lower);

                    // 仅保留当前账号官方实际支持且符合旗舰基准线的模型（彻底剔除 2.5、3.5-flash-low、3-flash-agent、chat_* 等遗留内部条目）
                    if !in_official_sort
                        || !crate::proxy::common::model_mapping::is_model_compliant_with_baseline(
                            &name,
                        )
                    {
                        continue;
                    }

                    // 1. 提取模型级额度（若上游依然携带 quotaInfo）
                    let model_pct: Option<i32> = model_quota_percentage(info.quota_info.as_ref());
                    let raw_reset = info
                        .quota_info
                        .as_ref()
                        .and_then(|qi| qi.reset_time.as_deref());
                    let model_reset = raw_reset
                        .filter(|s| usable_model_reset(s))
                        .map(str::to_owned);

                    // 2. 提取分组配额（来自 retrieveUserQuotaSummary 的 5h 与 weekly 双窗口）
                    let mut group_pct: Option<i32> = None;
                    let mut group_reset: Option<String> = None;

                    if let Some(ref groups) = quota_groups {
                        let matched_group = match match_quota_group_for_model_with_codenames(
                            groups,
                            &name_lower,
                            is_ultra,
                            &known_g4_codenames,
                        ) {
                            QuotaGroupMatch::Matched(g) => Some(g),
                            QuotaGroupMatch::NoGroupKeep => None,
                            QuotaGroupMatch::SkipUnauthorized => continue,
                        };

                        if let Some(group) = matched_group {
                            // ================================================================
                            // 【临时观测结论 · 2026-11-05】Argon 各档位的配额桶归属
                            // ================================================================
                            // 以下结论来自当日对真实账号的直连上游对照实验（非官方文档，
                            // 通过“发请求 + 前后快照 remainingFraction + 用 tokens/Δ 反推桶容量”得出）：
                            //
                            //   argon-high   : 计量走 gemini-5h + gemini-weekly（通用高算力池，
                            //                  反推容量约 1.04M tokens）；
                            //                  但**准入前提仍是 argon 桶 > 0** ——
                            //                  实测 argon=0 时，5h 即使有 78% 余量，三档依旧全部 429。
                            //   argon-medium : 计量走 gemini-argon-wtu-weekly（反推容量约 1.55M tokens）。
                            //   argon-low    : 与 medium 共享同一个 argon 周桶（两者余量同步变动）。
                            //
                            // 【当下结论】用 argon 桶判定可用性是**对的**（它同时是 high 的准入闸门）。
                            // 【重要警告】切勿“优化”成按档位绑定不同桶 —— 那会让 argon=0 但 5h 健康的
                            //   账号被误判为可用，制造假阳性并触发上游 429。
                            //
                            // 【关于 quotaInfo 的坑】上游对 argon-high 下发的 quotaInfo 是“多桶最小值”
                            //   （当时多为 5h 的值），与 argon 桶余量不一致，属展示口径差异，
                            //   **不可作为准入判据**，也不建议据此修改展示逻辑。
                            //
                            // 【为何暂不动调度算法】
                            //   1. 观测期间上游行为正在变动：同一账号 argon-high 的 quotaInfo 在
                            //      十几分钟内从“等于 5h”变成“不等于任一边”，说明官方可能正在调整该字段；
                            //   2. 现有逻辑在“可用性判定”上是自洽的（argon 桶既是准入也是门禁）；
                            //   3. 上游未做请求前容量预估（实测允许单次请求超额吃穿最后一点余量，
                            //      归零后下一次才 429），因此网关侧无论怎么建桶映射都无法完全预判；
                            //   4. 此映射属易变的“上游内部实现细节”，固化它违背本项目
                            //      “避免脆弱硬编码、优先通用解法”的约定。
                            //
                            // 【后人须知】若未来出现“argon 额度充足但 argon-high 持续 429”或
                            //   “argon 已归零但 high 仍可用”的现象，请**先重新实测**（切勿直接改代码）：
                            //   a) 直连 daily-cloudcode-pa 发三档各 2~3 次，记录每次前后
                            //      retrieveUserQuotaSummary 的每个桶 remainingFraction；
                            //   b) 用 tokens ÷ ΔremainingFraction 反推桶容量，容量相同则同桶；
                            //   c) 特别验证 argon=0 时 high 是否仍被拒（这一步能确认准入闸门是否还在）；
                            //   d) 若上游已改变归属，再同步更新本注释与判定逻辑。
                            // ================================================================
                            let bucket_5h = group.buckets.iter().find(|b| {
                                let win = b.window.to_lowercase();
                                let bid = b.bucket_id.to_lowercase();
                                win.contains("5h")
                                    || bid.contains("5h")
                                    || win.contains("hour")
                                    || bid.contains("hour")
                            });
                            let bucket_weekly = group.buckets.iter().find(|b| {
                                let win = b.window.to_lowercase();
                                let bid = b.bucket_id.to_lowercase();
                                win.contains("week")
                                    || bid.contains("week")
                                    || win.contains("7d")
                                    || bid.contains("7d")
                            });

                            let chosen_bucket = match (bucket_5h, bucket_weekly) {
                                (Some(h), Some(w)) => {
                                    if w.remaining_fraction <= 0.001 {
                                        Some(w)
                                    } else if h.remaining_fraction < w.remaining_fraction {
                                        Some(h)
                                    } else if w.remaining_fraction < h.remaining_fraction {
                                        Some(w)
                                    } else {
                                        if !w.reset_time.is_empty() {
                                            Some(w)
                                        } else {
                                            Some(h)
                                        }
                                    }
                                }
                                (Some(h), None) => Some(h),
                                (None, Some(w)) => Some(w),
                                _ => group.buckets.first(),
                            };

                            if let Some(b) = chosen_bucket {
                                group_pct = Some((b.remaining_fraction * 100.0).round() as i32);
                                if !b.reset_time.is_empty() {
                                    group_reset = Some(b.reset_time.clone());
                                }
                            }
                        }
                    }

                    // 3. 综合模型级与分组级额度：
                    // - 若上游不再下发模型级 quotaInfo（如当前 Gemini 系）：自动回退使用分组额度
                    // - 若两者皆存在：取两者更严格的额度，但模型级显式为 0% 时绝不被正数分组覆盖
                    // - 分组接口拒绝访问且没有模型读数时，保留旧快照，不把未知写成 100%
                    // - 其余缺省情况保留模型记录，由上游做最终鉴权
                    let (mut final_percentage, mut final_reset) = match (model_pct, group_pct) {
                        (Some(m_p), Some(g_p)) => {
                            if m_p <= 0 {
                                (0, model_reset.or(group_reset).unwrap_or_default())
                            } else {
                                let p = m_p.min(g_p);
                                let r = if p == g_p {
                                    group_reset.or(model_reset)
                                } else {
                                    model_reset.or(group_reset)
                                };
                                (p, r.unwrap_or_default())
                            }
                        }
                        (Some(m_p), None) => (m_p, model_reset.unwrap_or_default()),
                        (None, Some(g_p)) => (g_p, group_reset.unwrap_or_default()),
                        // #3091: don't replace the last snapshot with 0% or the 100% fallback
                        // when an epoch placeholder is the only model signal.
                        (None, None) if raw_reset.is_some_and(|s| !s.is_empty()) => {
                            return Err(AppError::Network(
                                format!("No usable quota for {name}: placeholder reset time"),
                                None,
                            ));
                        }
                        (None, None) if summary_denied => {
                            return Err(AppError::Network(
                                format!(
                                    "Quota summary denied and no model quota reported for {name}"
                                ),
                                None,
                            ));
                        }
                        (None, None) => (100, String::new()),
                    };

                    if summary_denied {
                        if let Some(status) =
                            active_persisted_model_limit(&persisted_live_limits, &name, now)
                        {
                            final_percentage = 0;
                            if let Some(reset) = chrono::DateTime::from_timestamp(status.until, 0) {
                                final_reset = reset.to_rfc3339();
                            }
                        }
                    }

                    let model_quota = crate::models::quota::ModelQuota {
                        name,
                        percentage: final_percentage,
                        reset_time: final_reset,
                        display_name: info.display_name,
                        supports_images: info.supports_images,
                        supports_thinking: info.supports_thinking,
                        thinking_budget: info.thinking_budget.map(|v| v as i32),
                        recommended: info.recommended,
                        max_tokens: info.max_tokens.map(|v| v as i32),
                        max_output_tokens: info.max_output_tokens.map(|v| v as i32),
                        model: Some(info.model),
                        supported_mime_types: info.supported_mime_types,
                    };
                    quota_data.add_model(model_quota);
                }

                // [NEW] 若上游下发了 Argon 专属配额组（如 Pro），或当前账号为官方 Ultra 旗舰账号，但 models 中未显式拆分条目时，为该账号注入 Argon 官方权威模型条目
                if let Some(ref groups) = quota_groups {
                    let has_argon_group = groups.iter().any(|g| {
                        let gname = g.display_name.to_lowercase();
                        gname.contains("argon")
                            || g.buckets.iter().any(|b| {
                                let bid = b.bucket_id.to_lowercase();
                                let bname = b.display_name.as_deref().unwrap_or("").to_lowercase();
                                bid.contains("argon") || bname.contains("argon")
                            })
                    });
                    if (has_argon_group || is_ultra)
                        && !quota_data.models.iter().any(|m| {
                            crate::proxy::common::model_mapping::extract_gemini4_codename(
                                &m.name.to_lowercase(),
                            )
                            .as_deref()
                                == Some("argon")
                        })
                    {
                        let argon_b = groups
                            .iter()
                            .find_map(|g| {
                                let gname = g.display_name.to_lowercase();
                                if gname.contains("argon") {
                                    return g.buckets.first();
                                }
                                g.buckets.iter().find(|b| {
                                    let bid = b.bucket_id.to_lowercase();
                                    let bname =
                                        b.display_name.as_deref().unwrap_or("").to_lowercase();
                                    bid.contains("argon") || bname.contains("argon")
                                })
                            })
                            .or_else(|| {
                                if is_ultra {
                                    find_general_gemini_group(groups, &known_g4_codenames)
                                        .and_then(|g| g.buckets.first())
                                } else {
                                    None
                                }
                            });
                        let pct = argon_b
                            .map(|b| (b.remaining_fraction * 100.0).round() as i32)
                            .unwrap_or(100);
                        let reset = argon_b.map(|b| b.reset_time.clone()).unwrap_or_default();
                        for argon_name in [
                            "gemini-4-argon",
                            "gemini-4-argon-high",
                            "gemini-4-argon-medium",
                            "gemini-4-argon-low",
                            "gemini-pro-orchestrator-g1-pro",
                            "gemini-pro-orchestrator-argon",
                        ] {
                            let label = match argon_name {
                                "gemini-4-argon-high" => "Gemini 4 Argon (High)",
                                "gemini-4-argon-medium" => "Gemini 4 Argon (Medium)",
                                "gemini-4-argon-low" => "Gemini 4 Argon (Low)",
                                "gemini-pro-orchestrator-g1-pro"
                                | "gemini-pro-orchestrator-argon" => "Orchestrator (Argon)",
                                _ => "Gemini 4 Argon",
                            };
                            let placeholder = match argon_name {
                                "gemini-pro-orchestrator-g1-pro" => "MODEL_PLACEHOLDER_M668",
                                "gemini-pro-orchestrator-argon" => "MODEL_PLACEHOLDER_M681",
                                _ => "MODEL_PLACEHOLDER_M421",
                            };
                            let catalog_max_output =
                                crate::models::OfficialModelCatalog::get(argon_name)
                                    .and_then(|info| info.max_output_tokens)
                                    .filter(|&v| v > 0)
                                    .map(|v| v as i32)
                                    .unwrap_or(65536);
                            quota_data.add_model(crate::models::quota::ModelQuota {
                                name: argon_name.to_string(),
                                percentage: pct,
                                reset_time: reset.clone(),
                                display_name: Some(label.to_string()),
                                supports_images: Some(true),
                                supports_thinking: Some(true),
                                thinking_budget: Some(-1),
                                recommended: Some(true),
                                max_tokens: Some(1048576),
                                max_output_tokens: Some(catalog_max_output),
                                model: Some(placeholder.to_string()),
                                supported_mime_types: None,
                            });
                        }
                    }

                    // 检查 quota_groups 是否包含 carbon 分组（Pro/Ultra 账号自动授权）
                    let is_pro =
                        final_tier == "PRO" || final_tier == "ULTRA" || final_tier == "ENTERPRISE";
                    let has_carbon_group = groups.iter().any(|g| {
                        let gname = g.display_name.to_lowercase();
                        gname.contains("carbon")
                            || g.buckets.iter().any(|b| {
                                let bid = b.bucket_id.to_lowercase();
                                let bname = b.display_name.as_deref().unwrap_or("").to_lowercase();
                                bid.contains("carbon") || bname.contains("carbon")
                            })
                    });
                    if (has_carbon_group || is_pro)
                        && !quota_data.models.iter().any(|m| {
                            crate::proxy::common::model_mapping::extract_gemini4_codename(
                                &m.name.to_lowercase(),
                            )
                            .as_deref()
                                == Some("carbon")
                        })
                    {
                        let carbon_b = groups
                            .iter()
                            .find_map(|g| {
                                let gname = g.display_name.to_lowercase();
                                if gname.contains("carbon") {
                                    return g.buckets.first();
                                }
                                g.buckets.iter().find(|b| {
                                    let bid = b.bucket_id.to_lowercase();
                                    let bname =
                                        b.display_name.as_deref().unwrap_or("").to_lowercase();
                                    bid.contains("carbon") || bname.contains("carbon")
                                })
                            })
                            .or_else(|| {
                                if is_pro {
                                    find_general_gemini_group(groups, &known_g4_codenames)
                                        .and_then(|g| g.buckets.first())
                                } else {
                                    None
                                }
                            });
                        let pct = carbon_b
                            .map(|b| (b.remaining_fraction * 100.0).round() as i32)
                            .unwrap_or(100);
                        let reset = carbon_b.map(|b| b.reset_time.clone()).unwrap_or_default();
                        for carbon_name in [
                            "gemini-4-carbon",
                            "gemini-4-carbon-high",
                            "gemini-4-carbon-medium",
                            "gemini-4-carbon-low",
                            "gemini-4-carbon-xhigh",
                            "gemini-pro-orchestrator",
                        ] {
                            let label = match carbon_name {
                                "gemini-4-carbon-high" => "Gemini 4 Carbon (High)",
                                "gemini-4-carbon-medium" => "Gemini 4 Carbon (Medium)",
                                "gemini-4-carbon-low" => "Gemini 4 Carbon (Low)",
                                "gemini-4-carbon-xhigh" => "Gemini 4 Carbon (XHigh)",
                                "gemini-pro-orchestrator" => "Orchestrator (Carbon)",
                                _ => "Gemini 4 Carbon",
                            };
                            let placeholder = match carbon_name {
                                "gemini-4-carbon-xhigh" => "MODEL_PLACEHOLDER_M4_CARBON_XHIGH",
                                "gemini-4-carbon-high" => "MODEL_PLACEHOLDER_M427",
                                "gemini-4-carbon-medium" => "MODEL_PLACEHOLDER_M437",
                                "gemini-4-carbon-low" => "MODEL_PLACEHOLDER_M438",
                                "gemini-pro-orchestrator" => "MODEL_PLACEHOLDER_M667",
                                _ => "MODEL_PLACEHOLDER_M427",
                            };
                            let catalog_max_output =
                                crate::models::OfficialModelCatalog::get(carbon_name)
                                    .and_then(|info| info.max_output_tokens)
                                    .filter(|&v| v > 0)
                                    .map(|v| v as i32)
                                    .unwrap_or(262144);
                            quota_data.add_model(crate::models::quota::ModelQuota {
                                name: carbon_name.to_string(),
                                percentage: pct,
                                reset_time: reset.clone(),
                                display_name: Some(label.to_string()),
                                supports_images: Some(true),
                                supports_thinking: Some(true),
                                thinking_budget: Some(-1),
                                recommended: Some(true),
                                max_tokens: Some(1048576),
                                max_output_tokens: Some(catalog_max_output),
                                model: Some(placeholder.to_string()),
                                supported_mime_types: None,
                            });
                        }
                    }
                }

                // [3P ISOLATION] 若账号实际可用模型中没有任何 Claude 或 GPT 模型（如不支持 Opus 5.5 且 4.6/GPT 已下线），
                // 剔除 upstream 统一返回的虚假 3P 配额分组，防止号池与展示层误判
                if let Some(ref mut groups) = quota_groups {
                    let has_claude_or_gpt = quota_data.models.iter().any(|m| {
                        let n = m.name.to_lowercase();
                        n.starts_with("claude") || n.starts_with("gpt")
                    });
                    if !has_claude_or_gpt {
                        groups.retain(|g| !g.is_third_party());
                    }
                }

                quota_data.quota_groups = quota_groups;

                return Ok((quota_data, project_id.clone()));
            }
            Err(e) => {
                crate::modules::logger::log_warn(&format!(
                    "Quota API request failed at {}: {}",
                    ep_url, e
                ));
                last_error = Some(AppError::from(e));
                if has_next {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
                continue; // 换下一个 endpoint
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        AppError::Unknown("Quota fetch failed: all endpoints exhausted".to_string())
    }))
}

#[derive(Debug)]
enum QuotaSummaryOutcome {
    Groups {
        groups: Vec<crate::models::quota::QuotaGroup>,
        prior_denial: bool,
    },
    AccountBlocked {
        body: String,
        is_validation: bool,
    },
    Denied,
    Unavailable,
}

fn is_validation_challenge_body(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("validation_required")
        || lower.contains("validation_url")
        || lower.contains("verify your account")
        || lower.contains("further action is required")
}

fn is_account_ineligible_body(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("not eligible for antigravity")
        || lower.contains("not eligible for gemini code assist")
}

/// Classify a 403 response body from `retrieveUserQuotaSummary`.
///
/// Priority:
/// 1. Region/location-unsupported 403 (`None`) so the `#3995` location guard stays intact;
/// 2. High-confidence ban/TOS violations (`Some(false)`, enforcing `banned > validation`);
/// 3. Explicit validation challenge (`Some(true)` -> 10m validation block + URL);
/// 4. Account-level ineligibility (`Some(false)` -> `mark_account_forbidden`);
/// 5. Generic permission error (`None` for GCP/Vertex fallback).
pub(crate) fn classify_quota_summary_403(body: &str) -> Option<bool> {
    if crate::models::account::is_non_account_403_error(body) {
        None
    } else if crate::models::AccountBanInfo::classify_upstream(403, body).is_some() {
        Some(false)
    } else if is_validation_challenge_body(body) {
        Some(true)
    } else if is_account_ineligible_body(body) {
        Some(false)
    } else {
        None
    }
}

fn record_quota_403_forbidden(
    account_id: Option<&str>,
    text: &str,
    is_validation: bool,
    subscription_tier: Option<String>,
    raw_tier: Option<String>,
) -> QuotaData {
    let mut q = QuotaData::new();
    q.is_forbidden = true;
    q.forbidden_reason = Some(text.to_string());
    // 保留本次 loadCodeAssist 拿到的等级；拿不到才回退到已存值
    q.subscription_tier = subscription_tier;
    q.raw_tier = raw_tier;

    if let Some(id) = account_id {
        if is_validation {
            let block_minutes = 10i64;
            let block_until = chrono::Utc::now().timestamp() + (block_minutes * 60);
            let _ = crate::modules::account::mark_account_validation_blocked(id, block_until, text);
        } else {
            let _ = crate::modules::account::mark_account_forbidden(
                id,
                &format!("Forbidden (403): {}", text),
            );
        }
    }

    q
}

fn subscription_track_mismatch(body: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    let error = &value["error"];
    error["status"] == "SUBSCRIPTION_REQUIRED"
        || error["reason"] == "SUBSCRIPTION_REQUIRED"
        || error["details"].as_array().is_some_and(|details| {
            details
                .iter()
                .any(|d| d["reason"] == "SUBSCRIPTION_REQUIRED")
        })
        || error["message"].as_str().is_some_and(|m| {
            m.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| word == "SUBSCRIPTION_REQUIRED")
        })
}

/// Fetch grouped quota summary (weekly + 5h windows) via retrieveUserQuotaSummary.
///
/// Try the fallback endpoint before treating a generic 403 as a denied quota read.
/// Explicit account restrictions remain distinct from quota read failures.
async fn fetch_quota_summary(
    client: &rquest::Client,
    health_tracker: &crate::proxy::upstream::client::EndpointHealthTracker,
    endpoints: &[&str],
    access_token: &str,
    email: &str,
    payload: &serde_json::Value,
) -> QuotaSummaryOutcome {
    let candidate_endpoints = health_tracker.get_ordered_endpoints(endpoints);

    let mut denied = false;
    let mut consumer =
        crate::modules::credential_contract::is_consumer_project(payload["project"].as_str());
    let mut endpoints = candidate_endpoints.iter().enumerate();
    let mut retry = None;
    while let Some((ep_idx, ep_url)) = retry.take().or_else(|| endpoints.next()) {
        let request = client
            .post(*ep_url)
            .timeout(std::time::Duration::from_secs(15))
            .bearer_auth(access_token)
            .header(
                rquest::header::USER_AGENT,
                crate::constants::current_egress_user_agent().as_str(),
            );
        let res = with_consumer_track(request, consumer)
            .json(payload)
            .send()
            .await;
        match res {
            Ok(response) => {
                let status = response.status();
                if !status.is_success() {
                    if status == rquest::StatusCode::FORBIDDEN {
                        let body = response.text().await.unwrap_or_default();
                        if let Some(is_validation) = classify_quota_summary_403(&body) {
                            crate::modules::logger::log_warn(&format!(
                                "QuotaSummary API unauthorized (403 Forbidden) for {}: {}",
                                email, body
                            ));
                            return QuotaSummaryOutcome::AccountBlocked {
                                body,
                                is_validation,
                            };
                        }
                        // Preserve validation/ban precedence and retry only an explicit track mismatch once.
                        if !consumer && subscription_track_mismatch(&body) {
                            consumer = true;
                            retry = Some((ep_idx, ep_url));
                            continue;
                        }
                        denied = true;
                    }

                    if crate::proxy::upstream::client::should_try_next_endpoint_for_url(
                        status, ep_url,
                    ) {
                        health_tracker.mark_failure(ep_url);
                    }
                    crate::modules::logger::log_warn(&format!(
                        "QuotaSummary API {} returned {}, trying next endpoint",
                        ep_url, status
                    ));
                    continue;
                }

                health_tracker.mark_success(ep_url);
                if ep_idx > 0 {
                    crate::modules::logger::log_info(&format!(
                        "QuotaSummary API fallback succeeded at endpoint #{} ({})",
                        ep_idx + 1,
                        ep_url
                    ));
                }

                let summary: QuotaSummaryResponse = match response.json().await {
                    Ok(s) => s,
                    Err(e) => {
                        crate::modules::logger::log_warn(&format!(
                            "QuotaSummary JSON parse failed for {}: {}",
                            email, e
                        ));
                        continue;
                    }
                };

                let observed_at = chrono::Utc::now().timestamp_millis();
                let groups = summary.into_groups(observed_at);

                tracing::debug!("[{}] QuotaSummary fetched {} groups", email, groups.len());
                // The fallback can omit quota for some models, even when its HTTP request succeeds.
                return QuotaSummaryOutcome::Groups {
                    groups,
                    prior_denial: denied,
                };
            }
            Err(e) => {
                health_tracker.mark_failure(ep_url);
                crate::modules::logger::log_warn(&format!(
                    "QuotaSummary API request failed at {}: {}",
                    ep_url, e
                ));
                continue;
            }
        }
    }

    if denied {
        return QuotaSummaryOutcome::Denied;
    }
    QuotaSummaryOutcome::Unavailable
}

/// Internal fetch quota logic
#[allow(dead_code)]
pub async fn fetch_quota_inner(
    access_token: &str,
    email: &str,
) -> crate::error::AppResult<(QuotaData, Option<String>)> {
    fetch_quota_with_cache(access_token, email, None, None).await
}

/// Batch fetch all account quotas (backup functionality)
#[allow(dead_code)]
pub async fn fetch_all_quotas(
    accounts: Vec<(String, String, String)>,
) -> Vec<(String, crate::error::AppResult<QuotaData>)> {
    let mut results = Vec::new();
    for (id, email, access_token) in accounts {
        let res = fetch_quota(&access_token, &email, Some(&id)).await;
        results.push((email, res.map(|(q, _)| q)));
    }
    results
}

/// Get valid token (auto-refresh if expired)
pub async fn get_valid_token_for_warmup(
    account: &crate::models::account::Account,
) -> Result<(String, String), String> {
    use crate::modules::oauth::{RefreshScope, TOKEN_REFRESH_SKEW_SECONDS};
    let token = crate::modules::account::refresh_stored(
        account,
        RefreshScope::Primary(TOKEN_REFRESH_SKEW_SECONDS),
    )
    .await?;

    // 探活只需要 project_id，不需要每次重新拉取订阅等级。已有缓存时直接复用，
    // 避免自动选号遍历多个候选时重复请求 loadCodeAssist。
    // 注意：fetch_quota_with_cache 仍必须每次调用 loadCodeAssist 作为 tier 权威源。
    let final_pid = if let Some(pid) = token
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|pid| !pid.is_empty())
    {
        pid.to_string()
    } else {
        let (project_id, _, _) =
            fetch_project_id(&token.access_token, &account.email, Some(&account.id)).await;
        match project_id.or_else(|| {
            crate::modules::credential_contract::fallback_project_id_for_email(Some(&account.email))
                .map(str::to_owned)
        }) {
            Some(pid) => pid,
            None => {
                return Err(format!(
                    "账号 {} 缺少可用的 project_id，无法执行预热",
                    account.email
                ))
            }
        }
    };

    Ok((token.access_token, final_pid))
}

/// 单次预热尝试结果，供调用方在 403/429 时立即熔断该账号剩余模型预热。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmupAttemptOutcome {
    Succeeded,
    TransientFailure,
    CircuitBreak,
}

fn classify_warmup_failure_status(status: u16) -> WarmupAttemptOutcome {
    if status == 403 || status == 429 {
        WarmupAttemptOutcome::CircuitBreak
    } else {
        WarmupAttemptOutcome::TransientFailure
    }
}

/// Send warmup request via proxy internal API and return structured outcome.
pub async fn warmup_model_directly_with_outcome(
    access_token: &str,
    model_name: &str,
    project_id: &str,
    email: &str,
    percentage: i32,
    account_id: Option<&str>,
    probe_intent: bool,
) -> WarmupAttemptOutcome {
    // Get currently configured proxy port
    let port = config::load_app_config()
        .map(|c| c.proxy.port)
        .unwrap_or(8045);

    let warmup_url = format!("http://127.0.0.1:{}/internal/warmup", port);
    let mut body = json!({
        "email": email,
        "model": model_name,
        "access_token": access_token,
        "project_id": project_id,
        "probe_intent": probe_intent
    });
    if let Some(acc_id) = account_id {
        body["account_id"] = json!(acc_id);
    }

    // Use a no-proxy client for local loopback requests
    // This prevents Docker environments from routing localhost through external proxies
    let client = rquest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .no_proxy()
        .build()
        .unwrap_or_else(|_| rquest::Client::new());
    let resp = client
        .post(&warmup_url)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await;

    match resp {
        Ok(response) => {
            let status = response.status();
            let status_code = status.as_u16();
            let text = response.text().await.unwrap_or_default();
            if status.is_success() {
                if let Ok(parsed) =
                    serde_json::from_str::<crate::proxy::handlers::warmup::WarmupResponse>(&text)
                {
                    if !parsed.success {
                        let detail = parsed.error.as_deref().unwrap_or(&parsed.message);
                        crate::modules::logger::log_error(&format!(
                            "[Warmup] ✗ {} for {} (was {}%): {} (WarmupResponse.success=false)",
                            model_name, email, percentage, detail
                        ));
                        return parsed
                            .status
                            .map(classify_warmup_failure_status)
                            .unwrap_or(WarmupAttemptOutcome::TransientFailure);
                    }
                }
                crate::modules::logger::log_info(&format!(
                    "[Warmup] ✓ Triggered {} for {} (was {}%)",
                    model_name, email, percentage
                ));
                WarmupAttemptOutcome::Succeeded
            } else {
                crate::modules::logger::log_error(&format!(
                    "[Warmup] ✗ {} for {} (was {}%): HTTP {} - {} (非服务端故障)",
                    model_name, email, percentage, status, text
                ));
                classify_warmup_failure_status(status_code)
            }
        }
        Err(e) => {
            crate::modules::logger::log_error(&format!(
                "[Warmup] ✗ {} for {} (was {}%): {} (网络请求异常，非服务端故障)",
                model_name, email, percentage, e
            ));
            WarmupAttemptOutcome::TransientFailure
        }
    }
}

/// Send warmup request via proxy internal API
pub async fn warmup_model_directly(
    access_token: &str,
    model_name: &str,
    project_id: &str,
    email: &str,
    percentage: i32,
    account_id: Option<&str>,
    probe_intent: bool,
) -> bool {
    warmup_model_directly_with_outcome(
        access_token,
        model_name,
        project_id,
        email,
        percentage,
        account_id,
        probe_intent,
    )
    .await
        == WarmupAttemptOutcome::Succeeded
}

pub(crate) fn is_account_eligible_for_warmup(
    account: &crate::models::Account,
    now_ts: i64,
) -> bool {
    !account.disabled
        && !account.proxy_disabled
        && !account.manual_proxy_disabled
        && !account.banned
        && !account.is_validation_block_active(now_ts)
        && !account.quota.as_ref().is_some_and(|q| q.is_forbidden)
}

fn warmup_candidate_rank(name_lower: &str) -> u8 {
    if name_lower.contains("flash")
        && !name_lower.contains("thinking")
        && !name_lower.contains("image")
    {
        0
    } else if !name_lower.contains("thinking")
        && !name_lower.contains("image")
        && !name_lower.contains("imagen")
    {
        1
    } else if name_lower.contains("thinking") {
        2
    } else {
        3
    }
}

#[cfg(test)]
pub(crate) fn select_models_for_manual_warmup(
    fresh_quota: &QuotaData,
) -> Vec<(String, String, i32)> {
    select_models_for_manual_warmup_with_policy(fresh_quota, false, &[])
}

#[cfg(test)]
pub(crate) fn select_models_for_manual_warmup_with_policy(
    fresh_quota: &QuotaData,
    hide_unlisted_official_models: bool,
    blocked_models: &[String],
) -> Vec<(String, String, i32)> {
    select_models_for_manual_warmup_detailed(
        fresh_quota,
        hide_unlisted_official_models,
        blocked_models,
        "",
        0,
    )
    .into_iter()
    .map(|(series_key, name, pct, _)| (series_key, name, pct))
    .collect()
}

pub(crate) fn is_warmup_model_policy_allowed(
    name: &str,
    hide_unlisted_official_models: bool,
    blocked_models: &[String],
) -> bool {
    let lower = name.trim().to_lowercase();
    !lower.is_empty()
        && !lower.contains("-disabled")
        && !lower.ends_with("_disabled")
        && lower != "gemini-flash-worker-agy"
        && !crate::proxy::common::model_mapping::is_model_blocked_by_config(
            name,
            hide_unlisted_official_models,
            blocked_models,
        )
}

fn select_models_for_manual_warmup_detailed(
    fresh_quota: &QuotaData,
    hide_unlisted_official_models: bool,
    blocked_models: &[String],
    email: &str,
    now_ts: i64,
) -> Vec<(String, String, i32, Vec<String>)> {
    let is_ultra = fresh_quota
        .subscription_tier
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("ULTRA"))
        && fresh_quota
            .raw_tier
            .as_deref()
            .and_then(crate::models::quota::workspace_subscription_tier)
            .is_none();
    let mut known_codenames: Vec<String> = Vec::new();
    for m in &fresh_quota.models {
        if let Some(code) = extract_g4_codename(&m.name.to_lowercase()) {
            if !known_codenames.iter().any(|c| c == &code) {
                known_codenames.push(code);
            }
        }
    }

    let groups = fresh_quota
        .quota_groups
        .as_deref()
        .filter(|g| !g.is_empty());
    let mut selected: Vec<(String, String, i32, u8, Vec<String>)> = Vec::new();

    for m in &fresh_quota.models {
        if m.percentage < 100 {
            continue;
        }
        let lower = m.name.trim().to_lowercase();
        if !is_warmup_model_policy_allowed(&m.name, hide_unlisted_official_models, blocked_models) {
            continue;
        }
        let fallback_series_key = || -> Option<String> {
            if lower.starts_with("claude") || lower.starts_with("gpt") {
                Some("series:claude-3p".to_string())
            } else if let Some(code) = extract_g4_codename(&lower) {
                if code == "argon" && !is_ultra {
                    None
                } else {
                    Some(format!("series:g4-{}", code))
                }
            } else if lower.contains("image") || lower.contains("imagen") {
                Some("series:gemini-image".to_string())
            } else if lower.starts_with("gemini") {
                Some("series:gemini".to_string())
            } else {
                Some(format!("model:{}", lower))
            }
        };

        let weekly_history_keys;
        let series_key = if let Some(group_list) = groups {
            match match_quota_group_for_model_with_codenames(
                group_list,
                &lower,
                is_ultra,
                &known_codenames,
            ) {
                QuotaGroupMatch::SkipUnauthorized => continue,
                QuotaGroupMatch::Matched(group) => {
                    weekly_history_keys =
                        crate::modules::scheduler::weekly_warmup_history_keys_for_group(
                            email,
                            fresh_quota,
                            group,
                            now_ts,
                        );
                    if let Some(code) = group.dedicated_g4_codename(&known_codenames) {
                        format!("group:g4-{}", code)
                    } else if group.is_third_party() {
                        "group:3p".to_string()
                    } else if !group.display_name.trim().is_empty() {
                        format!("group:{}", group.display_name.trim().to_lowercase())
                    } else {
                        "group:gemini".to_string()
                    }
                }
                QuotaGroupMatch::NoGroupKeep => {
                    weekly_history_keys =
                        crate::modules::scheduler::weekly_warmup_history_keys_for_model(
                            email,
                            fresh_quota,
                            &m.name,
                            now_ts,
                        );
                    match fallback_series_key() {
                        Some(k) => k,
                        None => continue,
                    }
                }
            }
        } else {
            weekly_history_keys = crate::modules::scheduler::weekly_warmup_history_keys_for_model(
                email,
                fresh_quota,
                &m.name,
                now_ts,
            );
            match fallback_series_key() {
                Some(k) => k,
                None => continue,
            }
        };

        let rank = warmup_candidate_rank(&lower);
        if let Some(existing) = selected.iter_mut().find(|entry| entry.0 == series_key) {
            if existing.3 > rank {
                existing.1 = m.name.clone();
                existing.2 = m.percentage;
                existing.3 = rank;
                existing.4 = weekly_history_keys;
            }
        } else {
            selected.push((
                series_key,
                m.name.clone(),
                m.percentage,
                rank,
                weekly_history_keys,
            ));
        }
    }

    selected
        .into_iter()
        .map(|(series_key, name, pct, _, weekly_history_keys)| {
            (series_key, name, pct, weekly_history_keys)
        })
        .collect()
}

/// Smart warmup for all accounts
pub async fn warm_up_all_accounts() -> Result<String, String> {
    let mut retry_count = 0;

    loop {
        let all_accounts = crate::modules::account::list_accounts().unwrap_or_default();
        let now_ts = chrono::Utc::now().timestamp();
        // Filter disabled, proxy-disabled (auto/manual), banned, forbidden, and active validation-cooldown accounts
        let target_accounts: Vec<_> = all_accounts
            .into_iter()
            .filter(|a| is_account_eligible_for_warmup(a, now_ts))
            .collect();

        if target_accounts.is_empty() {
            return Ok("No accounts available".to_string());
        }

        crate::modules::logger::log_info(&format!(
            "[Warmup] Screening models for {} accounts...",
            target_accounts.len()
        ));

        let (hide_unlisted_official_models, blocked_models) = config::load_app_config()
            .map(|c| {
                (
                    c.proxy.hide_unlisted_official_models,
                    c.proxy.blocked_models,
                )
            })
            .unwrap_or((false, Vec::new()));

        let mut warmup_items = Vec::new();
        let mut has_near_ready_models = false;

        // Concurrently fetch quotas (batch size 5)
        let batch_size = 5;
        for batch in target_accounts.chunks(batch_size) {
            let mut handles = Vec::new();
            for account in batch {
                let account = account.clone();
                let handle = tokio::spawn(async move {
                    let (token, pid) = match get_valid_token_for_warmup(&account).await {
                        Ok(t) => t,
                        Err(_) => return None,
                    };
                    let quota = fetch_quota_with_cache(
                        &token,
                        &account.email,
                        Some(&pid),
                        Some(&account.id),
                    )
                    .await
                    .ok();
                    Some((account.id.clone(), account.email.clone(), token, pid, quota))
                });
                handles.push(handle);
            }

            for handle in handles {
                if let Ok(Some((id, email, token, pid, Some((fresh_quota, _))))) = handle.await {
                    if fresh_quota.is_forbidden {
                        let reason = fresh_quota
                            .forbidden_reason
                            .as_deref()
                            .unwrap_or("Warmup: 403 Forbidden - quota fetch denied");
                        match classify_quota_summary_403(reason) {
                            Some(true) => {
                                crate::modules::logger::log_warn(&format!(
                                    "[Warmup] Account {} requires validation (VALIDATION_REQUIRED), skipping warmup",
                                    email
                                ));
                            }
                            Some(false) => {
                                crate::modules::logger::log_warn(&format!(
                                    "[Warmup] Account {} returned 403 Forbidden during quota fetch, marking as forbidden",
                                    email
                                ));
                                let _ =
                                    crate::modules::account::mark_account_forbidden(&id, reason);
                            }
                            None => {
                                crate::modules::logger::log_warn(&format!(
                                    "[Warmup] Account {} skipped warmup on non-ban 403 (location/permission)",
                                    email
                                ));
                            }
                        }
                        continue;
                    }

                    if fresh_quota.models.iter().any(|m| {
                        m.percentage >= NEAR_READY_THRESHOLD
                            && m.percentage < 100
                            && is_warmup_model_policy_allowed(
                                &m.name,
                                hide_unlisted_official_models,
                                &blocked_models,
                            )
                    }) {
                        has_near_ready_models = true;
                    }

                    let screen_now_ts = chrono::Utc::now().timestamp();
                    for (series_key, model_to_ping, pct, weekly_history_keys) in
                        select_models_for_manual_warmup_detailed(
                            &fresh_quota,
                            hide_unlisted_official_models,
                            &blocked_models,
                            &email,
                            screen_now_ts,
                        )
                    {
                        warmup_items.push((
                            id.clone(),
                            email.clone(),
                            series_key,
                            model_to_ping,
                            token.clone(),
                            pid.clone(),
                            pct,
                            weekly_history_keys,
                        ));
                    }
                }
            }
        }

        if !warmup_items.is_empty() {
            let total_before = warmup_items.len();

            // Filter out series/models warmed up within 4 hours
            warmup_items.retain(|(_, email, series_key, model, _, _, _, _)| {
                let series_history_key = format!("{}:{}:100", email, series_key);
                let model_history_key = format!("{}:{}:100", email, model);
                !crate::modules::scheduler::check_cooldown(&series_history_key, 14400)
                    && !crate::modules::scheduler::check_cooldown(&model_history_key, 14400)
            });

            if warmup_items.is_empty() {
                let skipped = total_before;
                crate::modules::logger::log_info(&format!(
                    "[Warmup] Returning to frontend: All models in cooldown, skipped {}",
                    skipped
                ));
                return Ok(format!(
                    "All models are in cooldown, skipped {} items",
                    skipped
                ));
            }

            let total = warmup_items.len();
            let skipped = total_before - total;

            if skipped > 0 {
                crate::modules::logger::log_info(&format!(
                    "[Warmup] Skipped {} models in cooldown, preparing to warmup {}",
                    skipped, total
                ));
            }

            crate::modules::logger::log_info(&format!(
                "[Warmup] 🔥 Starting manual warmup for {} model series",
                total
            ));

            tokio::spawn(async move {
                let mut success = 0;

                type WarmupTaskItem = (
                    String,
                    String,
                    String,
                    String,
                    String,
                    String,
                    i32,
                    Vec<String>,
                );
                let mut account_tasks: std::collections::HashMap<String, Vec<WarmupTaskItem>> =
                    std::collections::HashMap::new();

                for item in warmup_items {
                    account_tasks.entry(item.1.clone()).or_default().push(item);
                }

                let mut account_handles = Vec::new();
                for (_email, items) in account_tasks {
                    let handle = tokio::spawn(async move {
                        let mut local_success = 0;
                        let mut warmed_account_id: Option<String> = None;
                        let item_count = items.len();
                        for (
                            idx,
                            (id, email, series_key, model, token, pid, pct, weekly_history_keys),
                        ) in items.into_iter().enumerate()
                        {
                            match warmup_model_directly_with_outcome(
                                &token,
                                &model,
                                &pid,
                                &email,
                                pct,
                                Some(&id),
                                false,
                            )
                            .await
                            {
                                WarmupAttemptOutcome::Succeeded => {
                                    local_success += 1;
                                    if warmed_account_id.is_none() {
                                        warmed_account_id = Some(id);
                                    }
                                    let ts = chrono::Utc::now().timestamp();
                                    crate::modules::scheduler::record_warmup_history(
                                        &format!("{}:{}:100", email, series_key),
                                        ts,
                                    );
                                    crate::modules::scheduler::record_warmup_history(
                                        &format!("{}:{}:100", email, model),
                                        ts,
                                    );
                                    for key in &weekly_history_keys {
                                        crate::modules::scheduler::record_warmup_history(key, ts);
                                    }
                                }
                                WarmupAttemptOutcome::CircuitBreak => {
                                    crate::modules::logger::log_warn(&format!(
                                        "[Warmup] Circuit-breaking remaining model warmups for {} after 403/429 on {}",
                                        email, model
                                    ));
                                    break;
                                }
                                WarmupAttemptOutcome::TransientFailure => {}
                            }
                            if idx + 1 < item_count {
                                tokio::time::sleep(tokio::time::Duration::from_millis(1500)).await;
                            }
                        }
                        (local_success, warmed_account_id)
                    });
                    account_handles.push(handle);
                }

                let mut warmed_account_ids = Vec::new();
                for handle in account_handles {
                    if let Ok((count, acc_id_opt)) = handle.await {
                        success += count;
                        if let Some(acc_id) = acc_id_opt {
                            if !warmed_account_ids.contains(&acc_id) {
                                warmed_account_ids.push(acc_id);
                            }
                        }
                    }
                }

                crate::modules::logger::log_info(&format!(
                    "[Warmup] Warmup task completed: success {}/{}",
                    success, total
                ));
                tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
                if !warmed_account_ids.is_empty() {
                    let _ = crate::modules::account::refresh_accounts_quotas_by_ids(
                        &warmed_account_ids,
                    )
                    .await;
                }
                crate::modules::log_bridge::emit_accounts_refreshed();
            });
            crate::modules::logger::log_info(&format!(
                "[Warmup] Returning to frontend: Warmup task triggered for {} model series",
                total
            ));
            return Ok(format!("Warmup task triggered for {} model series", total));
        }

        if has_near_ready_models && retry_count < MAX_RETRIES {
            retry_count += 1;
            crate::modules::logger::log_info(&format!(
                "[Warmup] Critical recovery model detected, waiting {}s to retry ({}/{})",
                RETRY_DELAY_SECS, retry_count, MAX_RETRIES
            ));
            tokio::time::sleep(tokio::time::Duration::from_secs(RETRY_DELAY_SECS)).await;
            continue;
        }

        return Ok("No models need warmup".to_string());
    }
}

/// Warmup for single account
pub async fn warm_up_account(account_id: &str) -> Result<String, String> {
    let accounts = crate::modules::account::list_accounts().unwrap_or_default();
    let account_owned = accounts
        .iter()
        .find(|a| a.id == account_id)
        .cloned()
        .ok_or_else(|| "Account not found".to_string())?;

    if !is_account_eligible_for_warmup(&account_owned, chrono::Utc::now().timestamp()) {
        return Err("Account is disabled or temporarily blocked from warmup".to_string());
    }

    let email = account_owned.email.clone();
    let (token, pid) = get_valid_token_for_warmup(&account_owned).await?;
    let (fresh_quota, _) =
        fetch_quota_with_cache(&token, &email, Some(&pid), Some(&account_owned.id))
            .await
            .map_err(|e| format!("Failed to fetch quota: {}", e))?;

    if fresh_quota.is_forbidden {
        let reason = fresh_quota
            .forbidden_reason
            .as_deref()
            .unwrap_or("Warmup: 403 Forbidden - quota fetch denied");
        match classify_quota_summary_403(reason) {
            Some(true) => {
                crate::modules::logger::log_warn(&format!(
                    "[Warmup] Account {} requires validation (VALIDATION_REQUIRED), skipping warmup",
                    email
                ));
                return Err("Account requires validation (VALIDATION_REQUIRED)".to_string());
            }
            Some(false) => {
                crate::modules::logger::log_warn(&format!(
                    "[Warmup] Account {} returned 403 Forbidden during quota fetch, marking as forbidden",
                    email
                ));
                let _ = crate::modules::account::mark_account_forbidden(account_id, reason);
                return Err("Account is forbidden (403)".to_string());
            }
            None => {
                crate::modules::logger::log_warn(&format!(
                    "[Warmup] Account {} skipped warmup on non-ban 403 (location/permission)",
                    email
                ));
                return Err(
                    "Account warmup skipped due to location or permission error (403)".to_string(),
                );
            }
        }
    }

    let (hide_unlisted_official_models, blocked_models) = config::load_app_config()
        .map(|c| {
            (
                c.proxy.hide_unlisted_official_models,
                c.proxy.blocked_models,
            )
        })
        .unwrap_or((false, Vec::new()));
    let screen_now_ts = chrono::Utc::now().timestamp();
    let models_to_warm = select_models_for_manual_warmup_detailed(
        &fresh_quota,
        hide_unlisted_official_models,
        &blocked_models,
        &email,
        screen_now_ts,
    );
    if models_to_warm.is_empty() {
        return Ok("No warmup needed".to_string());
    }

    let total = models_to_warm.len();
    let mut succeeded = 0;

    for (idx, (series_key, name, pct, weekly_history_keys)) in
        models_to_warm.into_iter().enumerate()
    {
        match warmup_model_directly_with_outcome(
            &token,
            &name,
            &pid,
            &email,
            pct,
            Some(account_id),
            true,
        )
        .await
        {
            WarmupAttemptOutcome::Succeeded => {
                succeeded += 1;
                let now_ts = chrono::Utc::now().timestamp();
                crate::modules::scheduler::record_warmup_history(
                    &format!("{}:{}:100", email, series_key),
                    now_ts,
                );
                crate::modules::scheduler::record_warmup_history(
                    &format!("{}:{}:100", email, name),
                    now_ts,
                );
                for key in &weekly_history_keys {
                    crate::modules::scheduler::record_warmup_history(key, now_ts);
                }
            }
            WarmupAttemptOutcome::CircuitBreak => {
                crate::modules::logger::log_warn(&format!(
                    "[Warmup] Circuit-breaking remaining single-account warmups for {} after 403/429 on {}",
                    email, name
                ));
                break;
            }
            WarmupAttemptOutcome::TransientFailure => {}
        }
        if idx + 1 < total {
            tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
        }
    }

    if let Ok((updated_quota, _)) =
        fetch_quota_with_cache(&token, &email, Some(&pid), Some(account_id)).await
    {
        let _ = crate::modules::account::update_account_quota(account_id, updated_quota);
    }
    crate::modules::log_bridge::emit_accounts_refreshed();

    if succeeded == 0 {
        return Err(format!("Warmup failed for all {} model series", total));
    }

    Ok(format!(
        "Successfully warmed up {}/{} model series",
        succeeded, total
    ))
}

#[derive(Debug)]
enum QuotaGroupMatch<'a> {
    Matched(&'a crate::models::quota::QuotaGroup),
    NoGroupKeep,
    SkipUnauthorized,
}

fn group_matches_codename(group: &crate::models::quota::QuotaGroup, code: &str) -> bool {
    let gname = group.display_name.to_lowercase();
    gname.contains(code)
        || group.buckets.iter().any(|b| {
            let bid = b.bucket_id.to_lowercase();
            let bname = b.display_name.as_deref().unwrap_or("").to_lowercase();
            bid.contains(code) || bname.contains(code)
        })
}

fn is_claude_or_3p_group(group: &crate::models::quota::QuotaGroup) -> bool {
    group.is_third_party()
}

fn is_dedicated_g4_group(
    group: &crate::models::quota::QuotaGroup,
    known_codenames: &[String],
) -> bool {
    group.dedicated_g4_codename(known_codenames).is_some()
}

fn find_general_gemini_group<'a>(
    groups: &'a [crate::models::quota::QuotaGroup],
    known_codenames: &[String],
) -> Option<&'a crate::models::quota::QuotaGroup> {
    groups
        .iter()
        .find(|g| {
            !is_dedicated_g4_group(g, known_codenames)
                && !is_claude_or_3p_group(g)
                && (g.display_name.to_lowercase().contains("gemini")
                    || g.buckets
                        .iter()
                        .any(|b| b.bucket_id.to_lowercase().contains("gemini")))
        })
        .or_else(|| {
            groups
                .iter()
                .find(|g| !is_dedicated_g4_group(g, known_codenames) && !is_claude_or_3p_group(g))
        })
}

/// Extract a Gemini 4+ codename (e.g. "argon", "hydrogen", "carbon") when present.
fn extract_g4_codename(name_lower: &str) -> Option<String> {
    crate::proxy::common::model_mapping::extract_gemini4_codename(name_lower)
}

/// Match a model from `fetchAvailableModels` against `retrieveUserQuotaSummary` groups.
///
/// Only legacy `argon` enforces the dedicated-group-or-Ultra gate (#3745). Other Gemini 4+
/// models (e.g. `hydrogen`, `carbon`, or future codenames) prefer a matching dedicated group
/// when present and otherwise fall back to the standard Gemini pool across all account tiers.
fn match_quota_group_for_model_with_codenames<'a>(
    groups: &'a [crate::models::quota::QuotaGroup],
    name_lower: &str,
    is_ultra: bool,
    known_codenames: &[String],
) -> QuotaGroupMatch<'a> {
    let g4_codename = extract_g4_codename(name_lower);
    let is_argon = g4_codename.as_deref() == Some("argon");
    let is_claude_or_gpt = g4_codename.is_none()
        && (name_lower.starts_with("claude") || name_lower.starts_with("gpt"));

    if is_claude_or_gpt {
        return groups
            .iter()
            .find(|g| !is_dedicated_g4_group(g, known_codenames) && is_claude_or_3p_group(g))
            .map_or(QuotaGroupMatch::NoGroupKeep, QuotaGroupMatch::Matched);
    }

    if let Some(code) = g4_codename.as_deref() {
        if let Some(specific) = groups.iter().find(|g| group_matches_codename(g, code)) {
            return QuotaGroupMatch::Matched(specific);
        }
        // Only Argon preserves the strict non-Ultra dedicated-group gate (#3745).
        if is_argon && !is_ultra {
            return QuotaGroupMatch::SkipUnauthorized;
        }
        return find_general_gemini_group(groups, known_codenames).map_or(
            if is_argon {
                QuotaGroupMatch::SkipUnauthorized
            } else {
                QuotaGroupMatch::NoGroupKeep
            },
            QuotaGroupMatch::Matched,
        );
    }

    // Standard Gemini models avoid dedicated G4/3P groups.
    find_general_gemini_group(groups, known_codenames)
        .map_or(QuotaGroupMatch::NoGroupKeep, QuotaGroupMatch::Matched)
}

#[cfg_attr(not(test), allow(dead_code))]
fn match_quota_group_for_model<'a>(
    groups: &'a [crate::models::quota::QuotaGroup],
    name_lower: &str,
    is_ultra: bool,
) -> QuotaGroupMatch<'a> {
    match_quota_group_for_model_with_codenames(groups, name_lower, is_ultra, &[])
}

/// 从 `fetchAvailableModels` 的 `quotaInfo` 推导模型级剩余百分比。
///
/// proto3 JSON 会省略值为 0 的字段：已耗尽模型的 `quotaInfo` 只带 `resetTime`、
/// 不带 `remainingFraction`。这种情况按 0 处理，而不是当作"未知"：否则当
/// `retrieveUserQuotaSummary` 同时失败时，合并逻辑会落到 `(None, None) => 100`，
/// 已耗尽的模型显示 100%。
///
/// `quotaInfo` 缺失，或既没有 `remainingFraction` 也没有非空 `resetTime` 时，返回 `None`（未知）。
/// 解析 `retrieveUserQuotaSummary` 单个配额桶。
///
/// proto3 JSON 会省略值为 0 的浮点字段：已耗尽的桶（如 `3p-weekly`、`gemini-weekly`）
/// 会省略 `remainingFraction`，仅保留 `resetTime` / `bucketId` / `window`。
/// 与 `model_quota_percentage` 保持一致：存在非空 `reset_time` 时将缺失的
/// `remaining_fraction` 还原为 `0.0`，避免整条已耗尽桶被静默丢弃 (Fixes #4048)。
fn parse_quota_summary_bucket(
    b: QuotaSummaryBucket,
    observed_at: i64,
) -> Option<crate::models::quota::QuotaBucket> {
    let reset_time = b.reset_time.unwrap_or_default();
    let bucket_id = b.bucket_id.unwrap_or_default();
    let window = b.window.unwrap_or_default();
    let remaining_fraction = match b.remaining_fraction {
        Some(fraction) => fraction.clamp(0.0, 1.0),
        None if !reset_time.trim().is_empty()
            || (!bucket_id.trim().is_empty() && !window.trim().is_empty()) =>
        {
            0.0
        }
        None => return None,
    };

    Some(crate::models::quota::QuotaBucket {
        bucket_id,
        window,
        remaining_fraction,
        reset_time,
        observed_at: Some(observed_at),
        cycle_tokens: None,
        display_name: b.display_name,
        description: b.description,
    })
}

fn usable_model_reset(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && !chrono::DateTime::parse_from_rfc3339(value)
            .is_ok_and(|time| time.timestamp() == 0 && time.timestamp_subsec_nanos() == 0)
}

fn model_quota_percentage(
    quota_info: Option<&crate::models::official_model::OfficialQuotaInfo>,
) -> Option<i32> {
    let qi = quota_info?;
    match qi.remaining_fraction {
        Some(fraction) => Some((fraction * 100.0).round() as i32),
        None if qi.reset_time.as_deref().is_some_and(usable_model_reset) => Some(0),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RestoreDataDir(Option<std::ffi::OsString>);

    impl Drop for RestoreDataDir {
        fn drop(&mut self) {
            if let Some(value) = self.0.take() {
                std::env::set_var("ABV_DATA_DIR", value);
            } else {
                std::env::remove_var("ABV_DATA_DIR");
            }
        }
    }

    fn parse_model_info(json: &str) -> crate::models::OfficialModelInfo {
        serde_json::from_str(json).expect("test fixture must parse as OfficialModelInfo")
    }

    #[test]
    fn test_model_quota_percentage_treats_omitted_remaining_fraction_as_exhausted() {
        // proto3 JSON 省略值为 0 的字段：已耗尽模型的 quotaInfo 只带 resetTime
        let exhausted = parse_model_info(r#"{"quotaInfo":{"resetTime":"2026-11-23T08:00:00Z"}}"#);
        assert_eq!(
            model_quota_percentage(exhausted.quota_info.as_ref()),
            Some(0)
        );
    }

    #[test]
    fn test_model_quota_percentage_keeps_explicit_and_unknown_values() {
        let cases: [(&str, Option<i32>); 6] = [
            (
                r#"{"quotaInfo":{"remainingFraction":0.42,"resetTime":"2026-11-23T08:00:00Z"}}"#,
                Some(42),
            ),
            (r#"{"quotaInfo":{"remainingFraction":1}}"#, Some(100)),
            (
                r#"{"quotaInfo":{"remainingFraction":0,"resetTime":"2026-11-23T08:00:00Z"}}"#,
                Some(0),
            ),
            // 既无 remainingFraction 也无 resetTime：无法判断，仍为未知
            (r#"{"quotaInfo":{}}"#, None),
            (r#"{"quotaInfo":{"resetTime":""}}"#, None),
            // 上游不下发 quotaInfo（如部分 Gemini 模型）：回退到分组配额
            (r#"{}"#, None),
        ];

        for (json, expected) in cases {
            let info = parse_model_info(json);
            assert_eq!(
                model_quota_percentage(info.quota_info.as_ref()),
                expected,
                "quotaInfo fixture: {}",
                json
            );
        }
    }

    #[test]
    fn summary_denial_preserves_only_active_persisted_model_limits() {
        let now = chrono::Utc::now().timestamp();
        let limits = std::collections::HashMap::from([
            (
                "gemini-3-pro-high".to_string(),
                crate::models::account::LiveLimitStatus {
                    model: "gemini-3-pro-high".to_string(),
                    status: 429,
                    reason: "QuotaExhausted".to_string(),
                    until: now + 7200,
                    detected_at: now,
                    message: Some(
                        r#"QUOTA_EXHAUSTED; retry after 7200000ms; {"quotaResetDelay":"2h"}"#
                            .to_string(),
                    ),
                },
            ),
            (
                "gemini-3-flash".to_string(),
                crate::models::account::LiveLimitStatus {
                    model: "gemini-3-flash".to_string(),
                    status: 429,
                    reason: "QuotaExhausted".to_string(),
                    until: now - 1,
                    detected_at: now - 7201,
                    message: Some(
                        r#"QUOTA_EXHAUSTED; retry after 7200000ms; {"quotaResetDelay":"2h"}"#
                            .to_string(),
                    ),
                },
            ),
        ]);

        assert!(active_persisted_model_limit(&limits, "gemini-3-pro", now).is_some());
        assert!(active_persisted_model_limit(&limits, "gemini-3-flash", now).is_none());
        assert!(active_persisted_model_limit(&limits, "gemini-3.1-pro-high", now).is_none());
    }

    #[test]
    fn workspace_ultra_label_does_not_grant_argon_warmup() {
        let mut quota: QuotaData = serde_json::from_value(json!({
            "models": [{"name": "gemini-4-argon-high", "percentage": 100, "reset_time": ""}],
            "last_updated": 1,
            "subscription_tier": "ULTRA",
            "raw_tier": "ws-ultra-tier"
        }))
        .unwrap();
        assert!(select_models_for_manual_warmup(&quota).is_empty());
        quota.raw_tier = Some("g1-ultra-tier".into());
        assert_eq!(select_models_for_manual_warmup(&quota).len(), 1);
    }

    #[tokio::test]
    async fn workspace_tier_refresh_survives_persistence_and_pool_reload() {
        use axum::{extract::Path, http::HeaderMap, routing::post, Router};
        use std::time::Duration;

        let _guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let data_dir = tempfile::tempdir().unwrap();
        let _restore_data_dir = RestoreDataDir(std::env::var_os("ABV_DATA_DIR"));
        std::env::set_var("ABV_DATA_DIR", data_dir.path());
        let app = Router::new()
            .route("/load/:case", post(|Path(case): Path<String>| async move {
                let mut response = match case.as_str() {
                    "teams" => json!({"isWorkspaceUser": true, "paidTier": {"id": "ws-gemini-teams-standard-tier"}, "currentTier": {"id": "free-tier"}}),
                    "workspace-fallback" => json!({"isWorkspaceUser": true, "currentTier": {"id": "free-tier"}}),
                    "workspace-empty-paid" => json!({"isWorkspaceUser": true, "paidTier": {"id": ""}, "currentTier": {"id": "free-tier"}}),
                    "paid-priority" => json!({"isWorkspaceUser": true, "paidTier": {"id": "g1-pro-tier"}, "currentTier": {"id": "free-tier"}}),
                    "personal-free" => json!({"currentTier": {"id": "free-tier"}}),
                    "personal-null-workspace" => json!({"isWorkspaceUser": null, "currentTier": {"id": "free-tier"}}),
                    "personal-pro" => json!({"isWorkspaceUser": false, "paidTier": {"id": "g1-pro-tier"}}),
                    "future-workspace" => json!({"paidTier": {"id": "ws-business-plus-tier"}}),
                    _ => panic!("unexpected fixture"),
                };
                response["cloudaicompanionProject"] = json!("aicode-consumers");
                axum::Json(response)
            }))
            .route("/models", post(|headers: HeaderMap| async move {
                assert_eq!(headers["x-aicode-account-track"], "consumer");
                axum::Json(json!({"models": {"gemini-3.8-flash": {"quotaInfo": {"remainingFraction": 1.0}}}}))
            }))
            .route("/summary", post(|| async {
                axum::Json(json!({"groups": [{"displayName": "Team", "description": "Shared quota"}]}))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let health =
            crate::proxy::upstream::client::EndpointHealthTracker::new(Duration::from_secs(60));
        let result = tokio::time::timeout(Duration::from_secs(12), async {
            let mut teams = None;
            for (case, expected, raw) in [
                ("teams", "TEAMS STANDARD", "ws-gemini-teams-standard-tier"),
                ("workspace-fallback", "ENTERPRISE", "ENTERPRISE"),
                ("workspace-empty-paid", "ENTERPRISE", "ENTERPRISE"),
                ("paid-priority", "PRO", "g1-pro-tier"),
                ("personal-free", "FREE", "free-tier"),
                ("personal-null-workspace", "FREE", "free-tier"),
                ("personal-pro", "PRO", "g1-pro-tier"),
                ("future-workspace", "BUSINESS PLUS", "ws-business-plus-tier"),
            ] {
                let endpoint = format!("http://{address}/load/{case}");
                let (project, tier, raw_tier) = fetch_project_from_endpoints(
                    &client,
                    &health,
                    &[&endpoint],
                    "fixture",
                    "workspace@example.invalid",
                    true,
                    "http://127.0.0.1:9/unreachable",
                    None,
                )
                .await;
                assert_eq!(tier.as_deref(), Some(expected), "{case}");
                assert_eq!(raw_tier.as_deref(), Some(raw), "{case}");
                let models = format!("http://{address}/models");
                let summary = format!("http://{address}/summary");
                let (mut quota, _) = fetch_quota_from_endpoints(
                    &client,
                    &health,
                    &[&models],
                    &[&summary],
                    "fixture",
                    "workspace@example.invalid",
                    None,
                    project,
                    tier,
                    raw_tier,
                )
                .await
                .unwrap();
                quota.ensure_subscription_tier();
                assert_eq!(quota.subscription_tier.as_deref(), Some(expected), "{case}");
                assert_eq!(quota.raw_tier.as_deref(), Some(raw), "{case}");
                if case == "teams" {
                    teams = Some(quota);
                }
            }
            let token = crate::models::TokenData::new(
                "fixture-access".into(),
                "fixture-refresh".into(),
                3600,
                Some("workspace@example.invalid".into()),
                Some("aicode-consumers".into()),
                None,
                false,
                None,
            );
            let mut account = crate::modules::account::upsert_account(
                "workspace@example.invalid".into(),
                None,
                token,
            )
            .unwrap();
            let mut old_quota = QuotaData::new();
            old_quota.subscription_tier = Some("FREE".into());
            account.quota = Some(old_quota);
            account.update_quota(teams.unwrap());
            crate::modules::account::save_account(&account).unwrap();
            let restored = crate::modules::account::load_account(&account.id).unwrap();
            assert_eq!(
                restored
                    .quota
                    .as_ref()
                    .unwrap()
                    .subscription_tier
                    .as_deref(),
                Some("TEAMS STANDARD")
            );
            let manager =
                crate::proxy::token_manager::TokenManager::new(data_dir.path().to_path_buf());
            assert_eq!(manager.load_accounts().await.unwrap(), 1);
            assert_eq!(
                manager
                    .get_token_by_id(&account.id)
                    .unwrap()
                    .subscription_tier
                    .as_deref(),
                Some("ENTERPRISE")
            );
            let mut updated = restored;
            updated.quota.as_mut().unwrap().raw_tier = Some("ws-business-plus-tier".into());
            updated.quota.as_mut().unwrap().ensure_subscription_tier();
            crate::modules::account::save_account(&updated).unwrap();
            manager.reload_account(&account.id).await.unwrap();
            assert_eq!(
                manager
                    .get_token_by_id(&account.id)
                    .unwrap()
                    .subscription_tier
                    .as_deref(),
                Some("ENTERPRISE")
            );
        })
        .await;
        server.abort();
        let _ = server.await;
        result.expect("workspace refresh entry points timed out");
    }

    #[tokio::test]
    async fn dual_channel_summary_retries_subscription_once_and_preserves_workspace_description() {
        use axum::{
            http::{HeaderMap, StatusCode},
            routing::post,
            Router,
        };
        use std::time::Duration;
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        let app = Router::new().route(
            "/",
            post(move |headers: HeaderMap| async move {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if headers
                    .get("x-aicode-account-track")
                    .is_some_and(|v| v == "consumer")
                {
                    (
                        StatusCode::OK,
                        axum::Json(
                            json!({"groups":[{"displayName":"Team","description":"shared"}]}),
                        ),
                    )
                } else {
                    (
                        StatusCode::FORBIDDEN,
                        axum::Json(
                            json!({"error":{"details":[{"reason":"SUBSCRIPTION_REQUIRED"}]}}),
                        ),
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let health =
            crate::proxy::upstream::client::EndpointHealthTracker::new(Duration::from_secs(60));
        for (project, n) in [("default", 2), ("aicode-consumers", 3)] {
            let summary = tokio::time::timeout(
                Duration::from_secs(4),
                fetch_quota_summary(
                    &client,
                    &health,
                    &[&url],
                    "fixture",
                    "test@example.invalid",
                    &json!({"project":project}),
                ),
            )
            .await
            .unwrap();
            let QuotaSummaryOutcome::Groups {
                groups,
                prior_denial: false,
            } = summary
            else {
                panic!("expected team summary");
            };
            assert_eq!(groups[0].description.as_deref(), Some("shared"));
            assert!(groups[0].buckets.is_empty());
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), n);
        }
        server.abort();
        assert!(!subscription_track_mismatch("unstructured 403"));
    }

    #[tokio::test]
    async fn test_quota_refresh_does_not_publish_full_quota_when_summary_is_denied() {
        use axum::{
            extract::{Json, Path},
            http::StatusCode,
            response::IntoResponse,
            routing::post,
            Router,
        };
        use std::time::Duration;

        let _guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let data_dir = tempfile::tempdir().unwrap();
        let _restore_data_dir = RestoreDataDir(std::env::var_os("ABV_DATA_DIR"));
        std::env::set_var("ABV_DATA_DIR", data_dir.path());

        let account_id = "quota-summary-denied-live-limit";
        let now = chrono::Utc::now().timestamp();
        let mut account = crate::models::account::Account::new(
            account_id.to_string(),
            "quota-test@gmail.com".to_string(),
            crate::models::token::TokenData::new(
                "fixture-access-token".to_string(),
                "fixture-refresh-token".to_string(),
                3600,
                Some("quota-test@gmail.com".to_string()),
                None,
                None,
                false,
                None,
            ),
        );
        account.live_limited_models.insert(
            "gemini-3.8-flash".to_string(),
            crate::models::account::LiveLimitStatus {
                model: "gemini-3.8-flash".to_string(),
                status: 429,
                reason: "QuotaExhausted".to_string(),
                until: now + 7200,
                detected_at: now,
                message: Some(
                    r#"QUOTA_EXHAUSTED; retry after 7200000ms; {"quotaResetDelay":"2h"}"#
                        .to_string(),
                ),
            },
        );
        crate::modules::account::save_account(&account).unwrap();

        let app = Router::new()
            .route(
                "/models-html",
                post(|| async {
                    (
                        StatusCode::FORBIDDEN,
                        "<!doctype html><html>Forbidden</html>",
                    )
                }),
            )
            .route(
                "/summary",
                post(|| async {
                    (
                        StatusCode::FORBIDDEN,
                        "<!doctype html><html>Verify your account</html>",
                    )
                }),
            )
            .route(
                "/summary-empty",
                post(|| async { axum::Json(json!({"groups": []})) }),
            )
            .route(
                "/models/:quota",
                post(
                    |Path(case): Path<String>, Json(payload): Json<serde_json::Value>| async move {
                        assert_eq!(
                            payload["project"],
                            crate::modules::credential_contract::CONSUMER_PROJECT_ID
                        );
                        let model = match case.as_str() {
                            "unknown" => json!({}),
                            "epoch" => json!({"quotaInfo":{"resetTime":"1970-01-01T00:00:00Z"}}),
                            "epoch-zero" => json!({"quotaInfo":{"resetTime":"1970-01-01T08:00:00+08:00", "remainingFraction":0}}),
                            "exhausted" => {
                                json!({"quotaInfo": {"resetTime": "2026-12-11T00:00:00Z"}})
                            }
                            "full" => json!({"quotaInfo": {"remainingFraction": 1.0}}),
                            _ => unreachable!(),
                        };
                        axum::Json(json!({"models": {"gemini-3.8-flash": model}})).into_response()
                    },
                ),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let health =
            crate::proxy::upstream::client::EndpointHealthTracker::new(Duration::from_secs(60));
        let summary = format!("http://{address}/summary");
        let empty_summary = format!("http://{address}/summary-empty");

        for (case, expected, summaries) in [
            ("exhausted", Some(0), vec![summary.as_str()]),
            ("full", Some(100), vec![summary.as_str()]),
            ("unknown", None, vec![summary.as_str()]),
            ("epoch", None, vec![empty_summary.as_str()]),
            ("epoch-zero", Some(0), vec![empty_summary.as_str()]),
            (
                "unknown",
                None,
                vec![summary.as_str(), empty_summary.as_str()],
            ),
        ] {
            let models = format!("http://{address}/models/{case}");
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                fetch_quota_from_endpoints(
                    &client,
                    &health,
                    &[&models],
                    &summaries,
                    "fixture-token",
                    "quota-test@gmail.com",
                    None,
                    None,
                    None,
                    None,
                ),
            )
            .await
            .expect("loopback quota refresh timed out");

            if let Some(percentage) = expected {
                let (quota, _) = result.unwrap();
                assert_eq!(quota.models.len(), 1);
                assert_eq!(quota.models[0].percentage, percentage);
                if case == "epoch-zero" {
                    assert!(quota.models[0].reset_time.is_empty());
                }
                assert!(!quota.is_forbidden);
                continue;
            }
            assert!(
                matches!(result, Err(crate::error::AppError::Network(_, None))),
                "no usable quota for {case} must fail the refresh, got {result:?}",
            );
        }

        let full_models = format!("http://{address}/models/full");
        let recovered = tokio::time::timeout(
            Duration::from_secs(5),
            fetch_quota_from_endpoints(
                &client,
                &health,
                &[&full_models],
                &[&summary],
                "fixture-token",
                "quota-test@gmail.com",
                Some(account_id),
                None,
                None,
                None,
            ),
        )
        .await
        .expect("persisted live-limit refresh timed out")
        .unwrap();
        assert_eq!(recovered.0.models[0].percentage, 0);
        assert!(!recovered.0.models[0].reset_time.is_empty());

        let html_models = format!("http://{address}/models-html");
        let valid_models = format!("http://{address}/models/full");
        for (endpoints, has_fallback) in [
            (vec![html_models.as_str(), valid_models.as_str()], true),
            (vec![html_models.as_str()], false),
        ] {
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                fetch_quota_from_endpoints(
                    &client,
                    &health,
                    &endpoints,
                    &[&summary],
                    "fixture-token",
                    "quota-test@gmail.com",
                    None,
                    None,
                    None,
                    None,
                ),
            )
            .await
            .expect("loopback quota refresh timed out");

            if has_fallback {
                let (quota, _) = result.unwrap();
                assert!(
                    !quota.is_forbidden,
                    "HTML 403 is not an account restriction"
                );
                assert_eq!(quota.models[0].percentage, 100);
                continue;
            }
            assert!(
                matches!(result, Err(crate::error::AppError::Network(_, None))),
                "an HTML 403 with no fallback must fail the refresh, got {result:?}",
            );
        }

        server.abort();
    }

    #[tokio::test]
    async fn test_fetch_quota_omits_project_and_consumer_track_for_enterprise_without_project() {
        use axum::{extract::Json, http::HeaderMap, routing::post, Router};
        use std::time::Duration;

        let app = Router::new().route(
            "/quota",
            post(
                |headers: HeaderMap, Json(payload): Json<serde_json::Value>| async move {
                    assert!(
                        payload.get("project").is_none(),
                        "enterprise account without project must not send project: {payload}"
                    );
                    assert!(
                        headers
                            .get(crate::modules::credential_contract::ACCOUNT_TRACK_HEADER_LOWER)
                            .is_none(),
                        "enterprise account must not send consumer track header"
                    );
                    axum::Json(json!({
                        "models": {
                            "gemini-3.8-flash": { "quotaInfo": { "remainingFraction": 1.0 } }
                        },
                        "groups": []
                    }))
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let health =
            crate::proxy::upstream::client::EndpointHealthTracker::new(Duration::from_secs(60));
        let endpoint = format!("http://{address}/quota");

        let (quota, stored_project) = tokio::time::timeout(
            Duration::from_secs(5),
            fetch_quota_from_endpoints(
                &client,
                &health,
                &[&endpoint],
                &[&endpoint],
                "fixture-token",
                "dev@corp.example",
                None,
                None,
                None,
                None,
            ),
        )
        .await
        .expect("enterprise quota request timed out")
        .unwrap();

        assert_eq!(quota.models.len(), 1);
        assert_eq!(quota.models[0].percentage, 100);
        assert_eq!(stored_project, None);
        server.abort();
    }

    #[tokio::test]
    async fn test_fetch_quota_preserves_http_status_on_401_and_429() {
        use axum::{http::StatusCode, routing::post, Router};
        use std::time::Duration;

        let app = Router::new()
            .route(
                "/models-401",
                post(|| async {
                    (
                        StatusCode::UNAUTHORIZED,
                        r#"{"error":{"code":401,"message":"Invalid credentials","status":"UNAUTHENTICATED"}}"#,
                    )
                }),
            )
            .route(
                "/models-429",
                post(|| async {
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        r#"{"error":{"code":429,"message":"Rate limited","status":"RESOURCE_EXHAUSTED"}}"#,
                    )
                }),
            )
            .route(
                "/models-500",
                post(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "upstream error") }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let health =
            crate::proxy::upstream::client::EndpointHealthTracker::new(Duration::from_secs(60));

        let url_401 = format!("http://{address}/models-401");
        let err_401 = fetch_quota_from_endpoints(
            &client,
            &health,
            &[url_401.as_str()],
            &[],
            "stale-token",
            "user@example.invalid",
            None,
            None,
            None,
            None,
        )
        .await
        .expect_err("401 response must return error");
        assert!(
            matches!(err_401, crate::error::AppError::Network(ref msg, Some(401)) if msg.contains("UNAUTHENTICATED")),
            "401 response must return AppError::Network(_, Some(401)) so callers trigger forced refresh, got: {err_401:?}"
        );

        let url_429 = format!("http://{address}/models-429");
        let err_429 = fetch_quota_from_endpoints(
            &client,
            &health,
            &[url_429.as_str()],
            &[],
            "token",
            "user@example.invalid",
            None,
            None,
            None,
            None,
        )
        .await
        .expect_err("429 response must return error");
        assert!(
            matches!(err_429, crate::error::AppError::Network(ref msg, Some(429)) if msg.contains("RESOURCE_EXHAUSTED")),
            "429 response must return AppError::Network(_, Some(429)), got: {err_429:?}"
        );

        let url_500 = format!("http://{address}/models-500");
        let err_500 = fetch_quota_from_endpoints(
            &client,
            &health,
            &[url_500.as_str()],
            &[],
            "token",
            "user@example.invalid",
            None,
            None,
            None,
            None,
        )
        .await
        .expect_err("500 response must return error");
        assert!(
            matches!(err_500, crate::error::AppError::Network(_, Some(500))),
            "500 response must preserve HTTP status code, got: {err_500:?}"
        );

        server.abort();
    }

    #[test]
    fn test_quota_and_load_project_endpoints_health_reordering() {
        let tracker = crate::proxy::upstream::client::EndpointHealthTracker::new(
            std::time::Duration::from_secs(60),
        );

        let quota_api_order = vec![
            "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels",
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:fetchAvailableModels",
        ];
        let quota_summary_order = vec![
            "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary",
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:retrieveUserQuotaSummary",
        ];

        // 默认顺序：loadCodeAssist 为 Daily 优先；配额接口为 Daily -> Sandbox
        assert_eq!(
            tracker.get_ordered_endpoints(&CLOUD_CODE_LOAD_PROJECT_ENDPOINTS)[0],
            "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist"
        );
        assert_eq!(
            tracker.get_ordered_endpoints(&QUOTA_API_ENDPOINTS),
            quota_api_order
        );
        assert_eq!(
            tracker.get_ordered_endpoints(&QUOTA_SUMMARY_ENDPOINTS),
            quota_summary_order
        );

        // 标记 Daily 故障（如日常请求中发生超时或连接失败）
        tracker.mark_failure("https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist");

        // loadCodeAssist 仍会跳到健康的主端点 Prod（沙箱备用端点永远排在主端点之后）
        assert_eq!(
            tracker.get_ordered_endpoints(&CLOUD_CODE_LOAD_PROJECT_ENDPOINTS)[0],
            "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist"
        );
        // 配额接口没有 Prod 可跳：冷却中的 Daily 先探活，Sandbox 兜底，顺序不变
        assert_eq!(
            tracker.get_ordered_endpoints(&QUOTA_API_ENDPOINTS),
            quota_api_order
        );
        assert_eq!(
            tracker.get_ordered_endpoints(&QUOTA_SUMMARY_ENDPOINTS),
            quota_summary_order
        );
    }

    /// 配额读数必须来自推理实际使用的 host。Prod 已在 6a4806e 从推理端点移除，
    /// 而它报告的 Gemini 配额与 Daily / Sandbox 不一致；两份列表一旦再次分叉，这里会失败。
    #[test]
    fn test_quota_endpoints_only_use_inference_hosts() {
        use crate::proxy::upstream::client::{
            extract_endpoint_host, V1_INTERNAL_BASE_URL_FALLBACKS,
        };

        let inference_hosts: Vec<&str> = V1_INTERNAL_BASE_URL_FALLBACKS
            .iter()
            .map(|url| extract_endpoint_host(url))
            .collect();

        let mut graded = 0;
        for endpoint in QUOTA_API_ENDPOINTS
            .iter()
            .chain(QUOTA_SUMMARY_ENDPOINTS.iter())
        {
            let host = extract_endpoint_host(endpoint);
            assert!(
                inference_hosts.contains(&host),
                "quota endpoint {} uses host {}, which inference never calls (inference hosts: {:?})",
                endpoint,
                host,
                inference_hosts
            );
            graded += 1;
        }

        assert!(graded > 0, "no quota endpoints were graded");
        assert_eq!(
            graded,
            QUOTA_API_ENDPOINTS.len() + QUOTA_SUMMARY_ENDPOINTS.len()
        );
    }

    #[test]
    fn test_ban_probe_payload_uses_the_catalog_background_model() {
        let _guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let payload = build_ban_probe_payload(
            Some("fixture-project"),
            Some("fixture-account"),
            "fixture-session",
        )
        .expect("embedded catalog should provide a probe model");
        assert_eq!(payload["model"], "gemini-3.5-flash-lite");
        assert_eq!(payload["request"]["model"], payload["model"]);
        assert_eq!(payload["project"], "fixture-project");
        assert!(payload["request"]["systemInstruction"].is_object());
        assert!(payload["request"]["generationConfig"]["thinkingConfig"].is_object());
        assert!(payload["request"]["sessionId"].is_string());
        assert_ne!(payload["request"]["contents"][0]["parts"][0]["text"], "hi");
    }

    #[test]
    fn test_ban_probe_payload_email_fallback_keeps_canonical_enterprise_fingerprint() {
        let enterprise = build_ban_probe_payload_with_email(
            Some("corp-gcp-project"),
            Some("acct-ent"),
            Some("dev@corp.example"),
            "fixture-session-1",
        )
        .expect("enterprise probe payload");
        assert_eq!(enterprise["userAgent"], "jetski");
        assert!(enterprise["request"]["sessionId"].is_string());

        let consumer = build_ban_probe_payload_with_email(
            Some("aicode-consumers"),
            Some("acct-consumer"),
            Some("alice@gmail.com"),
            "fixture-session-2",
        )
        .expect("consumer probe payload");
        assert_eq!(consumer["userAgent"], "antigravity");

        let enterprise_on_consumer_project = build_ban_probe_payload_with_email(
            Some("aicode-consumers"),
            Some("acct-ent"),
            Some("dev@corp.example"),
            "fixture-session-3",
        )
        .expect("enterprise email fallback payload");
        assert_eq!(
            enterprise_on_consumer_project["userAgent"], "jetski",
            "email fallback must match resolve_official_fingerprint's canonical rule"
        );
    }

    #[test]
    fn test_warmup_failure_status_circuit_breaks_on_403_and_429() {
        assert_eq!(
            classify_warmup_failure_status(403),
            WarmupAttemptOutcome::CircuitBreak
        );
        assert_eq!(
            classify_warmup_failure_status(429),
            WarmupAttemptOutcome::CircuitBreak
        );
        assert_eq!(
            classify_warmup_failure_status(502),
            WarmupAttemptOutcome::TransientFailure
        );
        assert_eq!(
            classify_warmup_failure_status(404),
            WarmupAttemptOutcome::TransientFailure
        );
    }

    #[test]
    fn test_ban_probe_classifies_only_high_confidence_tos_403_as_banned() {
        let tos = r#"{"error":{"code":403,"message":"This service has been disabled in this account for violation of Terms of Service. Please submit an appeal to continue using this product.","status":"PERMISSION_DENIED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"TOS_VIOLATION","domain":"cloudcode-pa.googleapis.com"}]}}"#;
        match classify_ban_probe_response(403, tos) {
            BanProbeOutcome::Banned(info) => {
                assert_eq!(info.code, "TOS_VIOLATION");
                assert!(info.message.to_lowercase().contains("terms of service"));
            }
            other => panic!("expected Banned, got {:?}", other),
        }

        // 数据面 2xx 且包含 candidates：账号可正常推理，可作为解封权威依据。
        assert_eq!(
            classify_ban_probe_response(
                200,
                r#"{"candidates":[{"content":{"parts":[{"text":"hi"}]}}]}"#
            ),
            BanProbeOutcome::Healthy
        );

        // 假 200（如代理报错页、空白页等）绝不作为解封依据，必须保持 Unknown。
        assert_eq!(
            classify_ban_probe_response(200, "{}"),
            BanProbeOutcome::Unknown
        );
        assert_eq!(
            classify_ban_probe_response(200, "<html>Proxy Error</html>"),
            BanProbeOutcome::Unknown
        );

        // 验证挑战必须独立归类；区域限制、模型级权限拒绝仍为 Unknown。
        let validation = r#"{"error":{"code":403,"message":"validation_required","details":[{"metadata":{"validation_url":"https://accounts.google.com/challenge"}}]}}"#;
        assert_eq!(
            classify_ban_probe_response(403, validation),
            BanProbeOutcome::ValidationRequired(validation.to_string())
        );
        for body in [
            r#"{"error":{"code":403,"message":"User location is not supported for the API use."}}"#,
            r#"{"error":{"code":403,"message":"Model not found or not available for this account"}}"#,
            r#"{"error":{"code":403,"message":"Permission denied for model gemini-3-pro"}}"#,
        ] {
            assert_eq!(
                classify_ban_probe_response(403, body),
                BanProbeOutcome::Unknown,
                "403 without high-confidence TOS evidence must stay Unknown: {body}"
            );
        }
        assert_eq!(
            classify_ban_probe_response(429, "{}"),
            BanProbeOutcome::Unknown
        );
        assert_eq!(
            classify_ban_probe_response(500, "{}"),
            BanProbeOutcome::Unknown
        );
        assert_eq!(
            classify_ban_probe_response(400, "{}"),
            BanProbeOutcome::Unknown
        );
    }

    #[test]
    fn test_ban_probe_ignores_html_responses() {
        for (status, body) in [
            (
                200,
                r#"<!doctype html><html>Unexpected response: "candidates"</html>"#,
            ),
            (403, "<!doctype html><html>Verify your account</html>"),
            (
                403,
                "<!doctype html><html>Account has been suspended</html>",
            ),
        ] {
            assert_eq!(
                classify_ban_probe_response(status, body),
                BanProbeOutcome::Unknown
            );
        }
    }

    #[test]
    fn test_ban_probe_does_not_treat_generic_permission_denied_as_ban() {
        let body = r#"{"error":{"code":403,"message":"The caller does not have permission","status":"PERMISSION_DENIED"}}"#;
        assert_eq!(
            classify_ban_probe_response(403, body),
            BanProbeOutcome::Unknown
        );
    }

    fn make_test_group(display_name: &str, bucket_id: &str) -> crate::models::quota::QuotaGroup {
        crate::models::quota::QuotaGroup {
            display_name: display_name.to_string(),
            description: None,
            buckets: vec![crate::models::quota::QuotaBucket {
                bucket_id: bucket_id.to_string(),
                window: "5h".to_string(),
                remaining_fraction: 0.85,
                reset_time: "2026-11-13T18:00:00Z".to_string(),
                observed_at: None,
                cycle_tokens: None,
                display_name: None,
                description: None,
            }],
        }
    }

    #[test]
    fn test_match_quota_group_preserves_hydrogen_and_carbon_for_non_ultra_without_dedicated_group()
    {
        let groups = vec![
            make_test_group("Gemini", "gemini-5h"),
            make_test_group("Claude", "3p-5h"),
        ];

        // Non-Ultra accounts without a dedicated "hydrogen"/"carbon" bucket must fall back
        // to the standard Gemini pool instead of discarding models returned by fetchAvailableModels.
        for model in [
            "gemini-4-hydrogen-high",
            "gemini-4-hydrogen-low",
            "gemini-4-carbon-xhigh",
            "gemini-4-helium-medium",
        ] {
            match match_quota_group_for_model(&groups, model, false) {
                QuotaGroupMatch::Matched(g) => assert_eq!(g.display_name, "Gemini"),
                other => panic!("expected Gemini fallback for {model}, got {other:?}"),
            }
        }

        // Legacy Argon still enforces the dedicated-group-or-Ultra gate (#3745).
        assert!(matches!(
            match_quota_group_for_model(&groups, "gemini-4-argon-high", false),
            QuotaGroupMatch::SkipUnauthorized
        ));
        match match_quota_group_for_model(&groups, "gemini-4-argon-high", true) {
            QuotaGroupMatch::Matched(g) => assert_eq!(g.display_name, "Gemini"),
            other => panic!("expected Ultra Argon fallback to Gemini, got {other:?}"),
        }
    }

    #[test]
    fn test_match_quota_group_prefers_dedicated_g4_group_when_present() {
        let groups = vec![
            make_test_group("Gemini", "gemini-5h"),
            make_test_group("Hydrogen", "hydrogen-weekly"),
            make_test_group("Argon", "argon-weekly"),
            make_test_group("Claude", "3p-5h"),
        ];

        match match_quota_group_for_model(&groups, "gemini-4-hydrogen-high", false) {
            QuotaGroupMatch::Matched(g) => assert_eq!(g.display_name, "Hydrogen"),
            other => panic!("expected dedicated Hydrogen group, got {other:?}"),
        }
        match match_quota_group_for_model(&groups, "gemini-4-argon-high", false) {
            QuotaGroupMatch::Matched(g) => assert_eq!(g.display_name, "Argon"),
            other => panic!("expected dedicated Argon group, got {other:?}"),
        }
        match match_quota_group_for_model(&groups, "gemini-3.8-flash-high", false) {
            QuotaGroupMatch::Matched(g) => assert_eq!(g.display_name, "Gemini"),
            other => panic!("expected standard Gemini group, got {other:?}"),
        }
    }

    #[test]
    fn test_match_quota_group_isolates_dynamic_codename_and_ignores_numeric_versions() {
        // Pure numeric segment after "gemini-4-" must not be treated as a codename.
        assert_eq!(extract_g4_codename("gemini-4-1-flash"), None);
        assert_eq!(extract_g4_codename("gemini-4-pro-preview"), None);
        assert_eq!(
            extract_g4_codename("gemini-4-helium-xhigh"),
            Some("helium".to_string())
        );

        let groups = vec![
            make_test_group("Helium", "helium-weekly"),
            make_test_group("Gemini", "gemini-5h"),
        ];
        let known_codenames = vec!["helium".to_string()];

        match match_quota_group_for_model_with_codenames(
            &groups,
            "gemini-4-helium-xhigh",
            false,
            &known_codenames,
        ) {
            QuotaGroupMatch::Matched(g) => assert_eq!(g.display_name, "Helium"),
            other => panic!("expected Helium group, got {other:?}"),
        }

        // Standard Gemini must skip the dynamic Helium group even when Helium comes first.
        match match_quota_group_for_model_with_codenames(
            &groups,
            "gemini-3.8-flash-high",
            false,
            &known_codenames,
        ) {
            QuotaGroupMatch::Matched(g) => assert_eq!(g.display_name, "Gemini"),
            other => panic!("expected Gemini group, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_quota_summary_bucket_preserves_exhausted_proto3_omitted_fraction() {
        let exhausted: QuotaSummaryBucket = serde_json::from_str(
            r#"{"bucketId":"3p-weekly","window":"weekly","resetTime":"2026-12-01T00:00:00Z"}"#,
        )
        .unwrap();
        let parsed = parse_quota_summary_bucket(exhausted, 12345)
            .expect("exhausted proto3 bucket omitting remainingFraction must parse as 0.0");
        assert_eq!(parsed.bucket_id, "3p-weekly");
        assert_eq!(parsed.window, "weekly");
        assert_eq!(parsed.remaining_fraction, 0.0);
        assert_eq!(parsed.reset_time, "2026-12-01T00:00:00Z");

        let explicit: QuotaSummaryBucket = serde_json::from_str(
            r#"{"bucketId":"gemini-5h","window":"5h","remainingFraction":0.75,"resetTime":"2026-12-01T05:00:00Z"}"#,
        )
        .unwrap();
        let parsed_explicit = parse_quota_summary_bucket(explicit, 12345).unwrap();
        assert_eq!(parsed_explicit.remaining_fraction, 0.75);

        let empty: QuotaSummaryBucket = serde_json::from_str(r#"{}"#).unwrap();
        assert!(parse_quota_summary_bucket(empty, 12345).is_none());
    }

    #[test]
    fn test_is_claude_or_3p_group_matches_bucket_id_when_display_name_is_generic() {
        let group = make_test_group("Third-party models", "3p-weekly");
        assert!(is_claude_or_3p_group(&group));
        assert!(group.is_third_party());
    }

    #[test]
    fn test_classify_quota_summary_403_detects_validation_and_ban_while_ignoring_generic_403() {
        let validation_body = r#"{
            "error": {
                "code": 403,
                "message": "Verify your account to continue.",
                "status": "PERMISSION_DENIED",
                "details": [
                    {
                        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                        "reason": "VALIDATION_REQUIRED",
                        "domain": "cloudcode-pa.googleapis.com",
                        "metadata": {
                            "validation_url": "https://accounts.google.com/v3/signin/continue?plt=abc"
                        }
                    }
                ]
            }
        }"#;
        assert_eq!(classify_quota_summary_403(validation_body), Some(true));

        let eligibility_body = r#"{"error":{"code":403,"message":"Your current account is not eligible for Antigravity."}}"#;
        assert_eq!(classify_quota_summary_403(eligibility_body), Some(false));

        let location_eligibility_body = r#"{"error":{"code":403,"message":"User location is not supported for the API use. Current account is not eligible for Antigravity."}}"#;
        assert_eq!(classify_quota_summary_403(location_eligibility_body), None);

        let tos_ban_with_validation_text = r#"{
            "error": {
                "code": 403,
                "message": "This account has been suspended for Terms of Service violations. Verify your account to continue.",
                "status": "PERMISSION_DENIED",
                "details": [
                    {
                        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                        "reason": "TOS_VIOLATION",
                        "metadata": {
                            "validation_url": "https://accounts.google.com/v3/signin/continue?plt=abc"
                        }
                    }
                ]
            }
        }"#;
        assert_eq!(
            classify_quota_summary_403(tos_ban_with_validation_text),
            Some(false)
        );

        let generic_body = r#"{"error":{"code":403,"message":"The caller does not have permission","status":"PERMISSION_DENIED"}}"#;
        assert_eq!(classify_quota_summary_403(generic_body), None);
    }

    fn make_test_model_quota(name: &str, percentage: i32) -> crate::models::quota::ModelQuota {
        crate::models::quota::ModelQuota {
            name: name.to_string(),
            percentage,
            reset_time: "2026-12-01T00:00:00Z".to_string(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        }
    }

    #[test]
    fn test_is_account_eligible_for_warmup_respects_manual_proxy_disabled_and_validation_cooldown()
    {
        let token = crate::models::TokenData::new(
            "at".into(),
            "rt".into(),
            3600,
            Some("u@example.com".into()),
            Some("pid".into()),
            None,
            false,
            None,
        );
        let mut acc = crate::models::Account::new("acc-1".into(), "u@example.com".into(), token);
        assert!(is_account_eligible_for_warmup(&acc, 1_700_000_000));

        acc.manual_proxy_disabled = true;
        assert!(!is_account_eligible_for_warmup(&acc, 1_700_000_000));
        acc.manual_proxy_disabled = false;

        acc.validation_blocked = true;
        acc.validation_blocked_until = Some(1_700_000_600);
        assert!(!is_account_eligible_for_warmup(&acc, 1_700_000_100));
        assert!(!is_account_eligible_for_warmup(&acc, 1_700_000_700));
        acc.validation_blocked = false;

        let mut forbidden_quota = QuotaData::new();
        forbidden_quota.is_forbidden = true;
        acc.quota = Some(forbidden_quota);
        assert!(!is_account_eligible_for_warmup(&acc, 1_700_000_000));
    }

    #[test]
    fn test_select_models_for_manual_warmup_deduplicates_groups_and_tier_variants() {
        let mut quota = QuotaData::new();
        quota.subscription_tier = Some("PRO".into());
        quota.quota_groups = Some(vec![
            make_test_group("Gemini Models", "gemini-weekly"),
            make_test_group("Claude and GPT models", "3p-weekly"),
        ]);
        quota.models = vec![
            make_test_model_quota("gemini-2.5-pro", 100),
            make_test_model_quota("gemini-2.5-flash", 100),
            make_test_model_quota("gemini-3-pro-high", 100),
            make_test_model_quota("gemini-2.5-flash-thinking", 100),
            make_test_model_quota("claude-opus-4-6-thinking", 100),
            make_test_model_quota("claude-sonnet-4-5", 100),
            make_test_model_quota("gpt-oss-120b-medium", 100),
            make_test_model_quota("gemini-4-argon-high", 100),
        ];

        let selected = select_models_for_manual_warmup(&quota);
        assert_eq!(
            selected.len(),
            2,
            "expected 1 model per quota group: {:?}",
            selected
        );
        assert_eq!(selected[0].1, "gemini-2.5-flash");
        assert_eq!(selected[1].1, "claude-sonnet-4-5");
    }

    #[test]
    fn test_select_models_for_manual_warmup_with_policy_filters_unlisted_and_blocked_models() {
        let mut quota = QuotaData::new();
        quota.subscription_tier = Some("PRO".into());
        quota.quota_groups = Some(vec![
            make_test_group("Gemini Models", "gemini-weekly"),
            make_test_group("Claude and GPT models", "3p-weekly"),
        ]);
        quota.models = vec![
            make_test_model_quota("gemini-3.5-flash-lite", 100),
            make_test_model_quota("gemini-3.8-flash-low", 100),
            make_test_model_quota("claude-sonnet-4-6", 100),
            make_test_model_quota("claude-opus-4-6-thinking", 100),
        ];

        let selected = select_models_for_manual_warmup_with_policy(
            &quota,
            true,
            &["claude-sonnet-4-6".to_string()],
        );
        assert_eq!(selected.len(), 2, "selected={:?}", selected);
        assert_eq!(selected[0].1, "gemini-3.8-flash-low");
        assert_eq!(selected[1].1, "claude-opus-4-6-thinking");
    }

    #[test]
    fn test_manual_warmup_selection_carries_scheduler_weekly_history_keys() {
        use crate::models::quota::{QuotaBucket, QuotaGroup};

        let now_ts = chrono::DateTime::parse_from_rfc3339("2026-12-24T17:00:00Z")
            .unwrap()
            .timestamp();
        let floating_reset = chrono::DateTime::from_timestamp(now_ts + 7 * 86400 + 2, 0)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let mut quota = QuotaData::new();
        quota.last_updated = now_ts;
        quota.subscription_tier = Some("PRO".into());
        quota.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".into(),
            description: None,
            buckets: vec![QuotaBucket {
                bucket_id: "gemini-weekly".into(),
                window: "weekly".into(),
                remaining_fraction: 1.0,
                reset_time: floating_reset,
                observed_at: Some(now_ts * 1000),
                cycle_tokens: None,
                display_name: None,
                description: None,
            }],
        }]);
        quota.models = vec![make_test_model_quota("gemini-3.8-flash-low", 100)];

        let selected =
            select_models_for_manual_warmup_detailed(&quota, false, &[], "u@example.com", now_ts);
        assert_eq!(selected.len(), 1, "selected={:?}", selected);
        assert_eq!(selected[0].1, "gemini-3.8-flash-low");
        assert!(
            selected[0]
                .3
                .contains(&"u@example.com:gemini-weekly:weekly:initial".to_string()),
            "manual warmup must carry scheduler-compatible weekly history keys: {:?}",
            selected[0].3
        );
    }

    #[tokio::test]
    async fn load_code_assist_retries_consumer_track_and_preserves_gcp_accounts() {
        use axum::{extract::Path, http::HeaderMap, routing::post, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        use std::time::Duration;

        let consumer_load_calls = Arc::new(AtomicUsize::new(0));
        let consumer_load_calls_srv = consumer_load_calls.clone();
        let app = Router::new()
            .route(
                "/load/:case",
                post(move |Path(case): Path<String>, headers: HeaderMap| {
                    let consumer_load_calls = consumer_load_calls_srv.clone();
                    async move {
                        let is_consumer = headers
                            .get("x-aicode-account-track")
                            .and_then(|v| v.to_str().ok())
                            == Some("consumer");
                        if is_consumer {
                            consumer_load_calls.fetch_add(1, Ordering::SeqCst);
                        }
                        match (case.as_str(), is_consumer) {
                            ("unified", false)
                            | ("workspace", false)
                            | ("gcp-unassigned", false)
                            | ("gcp-unassigned", true) => axum::Json(json!({
                                "allowedTiers": [{ "id": "standard-tier", "isDefault": true, "usesGcpTos": true }],
                                "ineligibleTiers": [{
                                    "reasonCode": "GOOGLE_TOS_NOT_SUPPORTED_BY_CLIENT",
                                    "tierId": "free-tier"
                                }],
                                "isWorkspaceUser": false
                            })),
                            ("unified", true) => axum::Json(json!({
                                "cloudaicompanionProject": "aicode-consumers",
                                "currentTier": { "id": "free-tier", "name": "Antigravity" },
                                "paidTier": { "id": "g1-pro-tier", "name": "Google AI Pro" },
                                "allowedTiers": [{ "id": "free-tier" }, { "id": "standard-tier" }],
                                "isWorkspaceUser": false
                            })),
                            ("workspace", true) => axum::Json(json!({
                                "cloudaicompanionProject": "aicode-consumers",
                                "isWorkspaceUser": true,
                                "paidTier": { "id": "ws-gemini-teams-standard-tier" },
                                "currentTier": { "id": "free-tier" }
                            })),
                            ("corp", false) => axum::Json(json!({
                                "cloudaicompanionProject": "corp-gcp-project",
                                "currentTier": { "id": "standard-tier" }
                            })),
                            _ => panic!("unexpected loadCodeAssist call: {case}, consumer={is_consumer}"),
                        }
                    }
                }),
            )
            .route(
                "/:call",
                axum::routing::get(|Path(call): Path<String>| async move {
                    match call.as_str() {
                        "unlicensed:fetchLicenses" => Ok(axum::Json(json!({ "licenses": [] }))),
                        "licensed:fetchLicenses" => Ok(axum::Json(json!({ "licenses": [{
                            "userTier": "gcp-ge-plus-tier",
                            "projectId": "licensed-project",
                            "location": "global"
                        }]}))),
                        _ => Err(axum::http::StatusCode::SERVICE_UNAVAILABLE),
                    }
                }),
            )
            .route(
                "/models",
                post(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers
                            .get("x-aicode-account-track")
                            .and_then(|v| v.to_str().ok()),
                        Some("consumer")
                    );
                    axum::Json(json!({
                        "models": {
                            "gemini-4-neon-high": {
                                "model": "MODEL_PLACEHOLDER_M421",
                                "quotaInfo": {
                                    "remainingFraction": 0.96,
                                    "resetTime": "2026-12-23T06:32:37Z"
                                }
                            }
                        }
                    }))
                }),
            )
            .route(
                "/summary",
                post(|headers: HeaderMap| async move {
                    assert_eq!(
                        headers
                            .get("x-aicode-account-track")
                            .and_then(|v| v.to_str().ok()),
                        Some("consumer")
                    );
                    axum::Json(json!({
                        "groups": [{
                            "displayName": "Gemini Models",
                            "buckets": [
                                {
                                    "bucketId": "gemini-weekly",
                                    "window": "weekly",
                                    "remainingFraction": 0.52,
                                    "resetTime": "2026-12-28T05:48:40Z"
                                },
                                {
                                    "bucketId": "gemini-5h",
                                    "window": "5h",
                                    "remainingFraction": 0.96,
                                    "resetTime": "2026-12-23T06:32:37Z"
                                }
                            ]
                        }]
                    }))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let health =
            crate::proxy::upstream::client::EndpointHealthTracker::new(Duration::from_secs(60));

        let unlicensed = format!("http://{addr}/unlicensed");

        let result = tokio::time::timeout(Duration::from_secs(12), async {
            let unified_url = format!("http://{addr}/load/unified");
            let (project, tier, raw_tier) = fetch_project_from_endpoints(
                &client,
                &health,
                &[&unified_url],
                "fixture-token",
                "unified@example.invalid",
                false,
                &unlicensed,
                None,
            )
            .await;
            assert_eq!(project.as_deref(), Some("aicode-consumers"));
            assert_eq!(tier.as_deref(), Some("PRO"));
            assert_eq!(raw_tier.as_deref(), Some("g1-pro-tier"));
            assert_eq!(consumer_load_calls.load(Ordering::SeqCst), 1);

            let models_url = format!("http://{addr}/models");
            let summary_url = format!("http://{addr}/summary");
            let (quota, resolved_project) = fetch_quota_from_endpoints(
                &client,
                &health,
                &[&models_url],
                &[&summary_url],
                "fixture-token",
                "unified@example.invalid",
                None,
                project,
                tier,
                raw_tier,
            )
            .await
            .unwrap();
            assert_eq!(resolved_project.as_deref(), Some("aicode-consumers"));
            assert_eq!(quota.subscription_tier.as_deref(), Some("PRO"));
            assert_eq!(quota.quota_groups.as_ref().unwrap().len(), 1);
            assert_eq!(
                quota.quota_groups.as_ref().unwrap()[0].display_name,
                "Gemini Models"
            );

            let ws_url = format!("http://{addr}/load/workspace");
            let (ws_project, ws_tier, ws_raw) = fetch_project_from_endpoints(
                &client,
                &health,
                &[&ws_url],
                "fixture-token",
                "workspace@example.invalid",
                false,
                &unlicensed,
                None,
            )
            .await;
            assert_eq!(ws_project.as_deref(), Some("aicode-consumers"));
            assert_eq!(ws_tier.as_deref(), Some("TEAMS STANDARD"));
            assert_eq!(ws_raw.as_deref(), Some("ws-gemini-teams-standard-tier"));
            assert_eq!(consumer_load_calls.load(Ordering::SeqCst), 2);

            let corp_url = format!("http://{addr}/load/corp");
            let (corp_project, corp_tier, _) = fetch_project_from_endpoints(
                &client,
                &health,
                &[&corp_url],
                "fixture-token",
                "corp@example.invalid",
                false,
                &unlicensed,
                None,
            )
            .await;
            assert_eq!(corp_project.as_deref(), Some("corp-gcp-project"));
            assert_eq!(corp_tier.as_deref(), Some("ENTERPRISE"));
            assert_eq!(consumer_load_calls.load(Ordering::SeqCst), 2);

            let unassigned_url = format!("http://{addr}/load/gcp-unassigned");
            let (unassigned_project, unassigned_tier, _) = fetch_project_from_endpoints(
                &client,
                &health,
                &[&unassigned_url],
                "fixture-token",
                "unassigned@example.invalid",
                false,
                &unlicensed,
                None,
            )
            .await;
            assert_eq!(unassigned_project, None);
            assert_eq!(unassigned_tier.as_deref(), Some("FREE"));
            assert_eq!(consumer_load_calls.load(Ordering::SeqCst), 3);

            // The consumer track would accept this account, so only the license keeps it enterprise.
            let resolve = |license_api: &'static str, bound: Option<&'static str>| {
                let (client, health, url) = (&client, &health, &unified_url);
                async move {
                    fetch_project_from_endpoints(
                        client,
                        health,
                        &[url.as_str()],
                        "fixture-token",
                        "licensed@example.invalid",
                        false,
                        &format!("http://{addr}/{license_api}"),
                        bound,
                    )
                    .await
                }
            };
            for bound in [None, Some("licensed-project")] {
                let (project, tier, raw_tier) = resolve("licensed", bound).await;
                assert_eq!(project.as_deref(), Some("licensed-project"));
                assert_eq!(tier.as_deref(), Some("ENTERPRISE"));
                assert_eq!(raw_tier.as_deref(), Some("ENTERPRISE"));
            }
            assert_eq!(consumer_load_calls.load(Ordering::SeqCst), 3);

            // A failed lookup never replaces an explicit GCP project ...
            let (project, _, _) = resolve("failing", Some("licensed-project")).await;
            assert_eq!(project, None);
            assert_eq!(consumer_load_calls.load(Ordering::SeqCst), 3);
            // ... but must not block personal accounts from reaching the consumer track.
            let (project, tier, _) = resolve("failing", None).await;
            assert_eq!(project.as_deref(), Some("aicode-consumers"));
            assert_eq!(tier.as_deref(), Some("PRO"));
            assert_eq!(consumer_load_calls.load(Ordering::SeqCst), 4);
        })
        .await;
        server.abort();
        result.expect("quota consumer-track regression test timed out");
    }
    #[tokio::test]
    async fn enterprise_models_replace_legacy_catalog_and_survive_lookup_failures() {
        use axum::{extract::RawQuery, routing::get, Router};

        let app = Router::new()
            .route(
                "/ok/projects/corp/locations/:call",
                get(|RawQuery(query): RawQuery| async move {
                    assert_eq!(
                        query.as_deref(),
                        Some("entitlement.userTier=gcp-ge-plus-tier")
                    );
                    axum::Json(json!({
                        "availableExperiences": [
                            {
                                "name": "gemini-4-carbon-medium",
                                "model": {
                                    "displayName": "Gemini Carbon (Medium)",
                                    "inputTokenLimit": 1048576,
                                    "outputTokenLimit": 65536,
                                    "supportedFeatures": ["IMAGE_INPUT", "THINKING"],
                                    "supportedMimeTypes": ["image/png"]
                                },
                                "surfaceConfig": { "clientModelEnumName": "MODEL_PLACEHOLDER_M437" }
                            },
                            { "name": "gemini-3.8-flash-high" },
                            { "name": "gemini-2.5-pro" },
                            { "unexpected": true }
                        ],
                        "agySurfaceConfig": {
                            "agentExperiences": { "experienceNames": ["gemini-4-carbon-medium"] }
                        }
                    }))
                }),
            )
            .route(
                "/empty/projects/corp/locations/:call",
                get(|| async { axum::Json(json!({})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let license = business_ai_code::EnterpriseLicense {
            project_id: "corp".into(),
            user_tier: "gcp-ge-plus-tier".into(),
            location: "global".into(),
        };
        let model = |name: &str, percentage: i32| crate::models::quota::ModelQuota {
            name: name.into(),
            percentage,
            reset_time: "2026-12-28T05:48:40Z".into(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        };
        let refresh = |api: &'static str, previous: Vec<crate::models::quota::ModelQuota>| {
            let (client, license, model) = (&client, &license, &model);
            async move {
                let mut quota = QuotaData::new();
                quota.add_model(model("gemini-3.8-flash-high", 40));
                quota.add_model(model("claude-opus-5-5-medium", 90));
                apply_enterprise_models(
                    client,
                    &format!("http://{addr}/{api}"),
                    "fixture-token",
                    "corp@example.invalid",
                    license,
                    previous,
                    &mut quota,
                )
                .await;
                quota.models
            }
        };
        let names = |models: &[crate::models::quota::ModelQuota]| {
            models.iter().map(|m| m.name.clone()).collect::<Vec<_>>()
        };

        let models = refresh("ok", vec![]).await;
        assert_eq!(
            names(&models),
            ["gemini-4-carbon-medium", "gemini-3.8-flash-high"]
        );
        let carbon = &models[0];
        assert_eq!(carbon.percentage, 100);
        assert_eq!(carbon.max_tokens, Some(1048576));
        assert_eq!(carbon.supports_images, Some(true));
        assert_eq!(carbon.recommended, Some(true));
        assert_eq!(carbon.model.as_deref(), Some("MODEL_PLACEHOLDER_M437"));
        assert_eq!(models[1].percentage, 40, "known quota must be kept");
        assert_eq!(models[1].recommended, Some(false));

        for unavailable in ["empty", "missing"] {
            let kept = refresh(unavailable, vec![model("gemini-4-carbon-medium", 70)]).await;
            assert_eq!(names(&kept), ["gemini-4-carbon-medium"]);
            assert_eq!(kept[0].percentage, 70);
            assert_eq!(
                names(&refresh(unavailable, vec![]).await),
                ["gemini-3.8-flash-high", "claude-opus-5-5-medium"]
            );
        }
        server.abort();
    }

    #[tokio::test]
    async fn enterprise_quota_replaces_personal_groups_and_survives_failures() {
        use axum::{extract::RawQuery, http::StatusCode, routing::get, Router};

        let reset = (chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339();
        let fixture_reset = reset.clone();
        let app = Router::new()
            .route(
                "/ok/projects/corp/locations/global:fetchQuotaStatus",
                get(move |RawQuery(query): RawQuery| {
                    let reset = fixture_reset.clone();
                    async move {
                        if query.as_deref() != Some("entitlement.userTier=gcp-ge-plus-tier") {
                            return Err(StatusCode::BAD_REQUEST);
                        }
                        Ok(axum::Json(json!({
                            "groups": [{
                                "displayName": "Gemini Enterprise Quota",
                                "description": "Your project's weekly Gemini Enterprise base quota.",
                                "buckets": [{
                                    "bucketId": "gemini-enterprise-weekly",
                                    "displayName": "Weekly",
                                    "window": "weekly",
                                    "resetTime": reset,
                                    "remainingFraction": 0.0027403308
                                }]
                            }],
                            "overageInfo": { "enabled": true, "prepaidBalanceState": "AVAILABLE" }
                        })))
                    }
                }),
            )
            .route(
                "/empty/projects/corp/locations/global:fetchQuotaStatus",
                get(|| async { axum::Json(json!({ "groups": [] })) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let license = business_ai_code::EnterpriseLicense {
            project_id: "corp".into(),
            user_tier: "gcp-ge-plus-tier".into(),
            location: "global".into(),
        };
        let group = |name: &str, bucket_id: &str, fraction: f64, reset: &str| {
            crate::models::quota::QuotaGroup {
                display_name: name.into(),
                description: None,
                buckets: vec![crate::models::quota::QuotaBucket {
                    bucket_id: bucket_id.into(),
                    window: "weekly".into(),
                    remaining_fraction: fraction,
                    reset_time: reset.into(),
                    observed_at: Some(1),
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            }
        };
        let personal = group("Gemini Models", "gemini-weekly", 1.0, &reset);
        let enterprise = |reset: &str| {
            group(
                "Gemini Enterprise Quota",
                "gemini-enterprise-weekly",
                0.42,
                reset,
            )
        };
        let refresh = |api: &'static str, previous: Vec<crate::models::quota::QuotaGroup>| {
            let (client, license, personal) = (&client, &license, &personal);
            async move {
                let mut quota = QuotaData::new();
                quota.quota_groups = Some(vec![personal.clone()]);
                quota.models = serde_json::from_value(json!([
                    { "name": "gemini-4-carbon-medium", "percentage": 100, "reset_time": "" }
                ]))
                .unwrap();
                apply_enterprise_quota(
                    client,
                    &format!("http://{addr}/{api}"),
                    "fixture-token",
                    "corp@example.invalid",
                    license,
                    previous,
                    &mut quota,
                )
                .await;
                quota
            }
        };

        let fresh = refresh("ok", vec![personal.clone()]).await;
        let groups = fresh.quota_groups.as_ref().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].buckets[0].bucket_id, "gemini-enterprise-weekly");
        assert_eq!(groups[0].buckets[0].remaining_fraction, 0.0027403308);
        assert_eq!(
            fresh.models[0].percentage, 1,
            "a sliver of quota must stay schedulable"
        );
        assert_eq!(fresh.models[0].reset_time, reset);

        for unavailable in ["empty", "missing"] {
            let kept = refresh(unavailable, vec![personal.clone(), enterprise(&reset)]).await;
            let groups = kept.quota_groups.unwrap();
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].buckets[0].remaining_fraction, 0.42);
            assert_eq!(kept.models[0].percentage, 42);

            for stale in [personal.clone(), enterprise("2020-01-01T00:00:00Z")] {
                let unknown = refresh(unavailable, vec![stale]).await;
                assert!(unknown.quota_groups.is_none());
                assert_eq!(unknown.models[0].known_percentage(), None);
                assert!(unknown.models[0].reset_time.is_empty());
            }
        }
        server.abort();
    }

    /// 从刷新到保存的完整链路：企业配额查询失败时，落盘结果不得包含个人通道分组、
    /// 过期的企业桶，也不得把未知写成具体百分比。
    #[tokio::test]
    async fn enterprise_quota_failure_never_persists_personal_or_expired_quota() {
        use axum::{routing::get, Router};

        let app = Router::new().route(
            "/empty/projects/corp/locations/global:fetchQuotaStatus",
            get(|| async { axum::Json(json!({ "groups": [] })) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let license = business_ai_code::EnterpriseLicense {
            project_id: "corp".into(),
            user_tier: "gcp-ge-plus-tier".into(),
            location: "global".into(),
        };
        let active = (chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339();
        let expired = "2020-01-01T00:00:00Z".to_string();
        let group =
            |name: &str, buckets: &[(&str, f64, &String)]| crate::models::quota::QuotaGroup {
                display_name: name.into(),
                description: None,
                buckets: buckets
                    .iter()
                    .map(|(id, fraction, reset)| crate::models::quota::QuotaBucket {
                        bucket_id: (*id).into(),
                        window: "weekly".into(),
                        remaining_fraction: *fraction,
                        reset_time: (*reset).clone(),
                        observed_at: Some(1),
                        cycle_tokens: None,
                        display_name: None,
                        description: None,
                    })
                    .collect(),
            };
        let personal = group("Gemini Models", &[("gemini-weekly", 1.0, &active)]);
        let mixed = group(
            "Gemini Enterprise Quota",
            &[
                ("gemini-enterprise-old", 0.0, &expired),
                ("gemini-enterprise-weekly", 0.42, &active),
            ],
        );
        let all_expired = group(
            "Gemini Enterprise Quota",
            &[("gemini-enterprise-weekly", 0.0, &expired)],
        );

        for unavailable in ["empty", "missing"] {
            for (stored, expected_buckets, expected_percentage) in [
                (vec![personal.clone()], vec![], None),
                (vec![all_expired.clone()], vec![], None),
                (
                    vec![personal.clone(), mixed.clone()],
                    vec!["gemini-enterprise-weekly"],
                    Some(42),
                ),
            ] {
                let mut account = crate::models::Account::new(
                    "acc-corp".to_string(),
                    "corp@example.invalid".to_string(),
                    crate::models::TokenData::new(
                        "at".into(),
                        "rt".into(),
                        3600,
                        None,
                        None,
                        None,
                        true,
                        None,
                    ),
                );
                let mut snapshot = QuotaData::new();
                snapshot.models = vec![make_test_model_quota("gemini-4-carbon-medium", 100)];
                snapshot.quota_groups = Some(stored.clone());
                account.quota = Some(snapshot);

                // 许可证刚被识别：本次刷新先从 `cloudcode-pa` 拿到个人分组和 100% 的模型。
                let mut refreshed = QuotaData::new();
                refreshed.models = vec![make_test_model_quota("gemini-4-carbon-medium", 100)];
                refreshed.quota_groups = Some(vec![personal.clone()]);
                apply_enterprise_quota(
                    &client,
                    &format!("http://{addr}/{unavailable}"),
                    "fixture-token",
                    "corp@example.invalid",
                    &license,
                    stored,
                    &mut refreshed,
                )
                .await;
                account.update_quota(refreshed);

                // 与真实保存一致：经过 JSON 往返后再检查。
                let saved: QuotaData =
                    serde_json::from_value(serde_json::to_value(account.quota.unwrap()).unwrap())
                        .unwrap();
                let buckets: Vec<_> = saved
                    .quota_groups
                    .iter()
                    .flatten()
                    .flat_map(|g| g.buckets.iter().map(|b| b.bucket_id.as_str()))
                    .collect();
                assert_eq!(buckets, expected_buckets, "{unavailable}");
                assert_eq!(
                    saved.models[0].known_percentage(),
                    expected_percentage,
                    "{unavailable}"
                );
                if expected_percentage.is_none() {
                    assert!(saved.quota_groups.is_none());
                }
            }
        }
        server.abort();
    }

    #[test]
    fn enterprise_model_percentage_only_reports_zero_when_exhausted() {
        for (fraction, expected) in [(1.0, 100), (0.426, 43), (0.0027, 1), (0.001, 0), (0.0, 0)] {
            assert_eq!(
                enterprise_model_percentage(fraction),
                expected,
                "{fraction}"
            );
        }
    }

    #[tokio::test]
    async fn enterprise_ban_probe_uses_the_licensed_endpoint_and_an_available_model() {
        use axum::{extract::Path, http::StatusCode, routing::get, Json, Router};

        // `/:api` selects the catalog; only experiences in it may be used for the probe.
        let app = Router::new().route(
            "/:api/projects/corp/locations/:call",
            get(|Path((api, _)): Path<(String, String)>| async move {
                if api == "down" {
                    return Err(StatusCode::SERVICE_UNAVAILABLE);
                }
                Ok(Json(json!({
                    "availableExperiences": [
                        { "name": "gemini-3-pro-image" },
                        { "name": "gemini-4-carbon-medium" },
                        { "name": "gemini-3.8-flash-low" }
                    ],
                    "agySurfaceConfig": { "agentExperiences": {
                        "experienceNames": ["gemini-4-carbon-medium", "gemini-3.8-flash-low"]
                    }}
                })))
            })
            .post(
                |Path((_, call)): Path<(String, String)>, Json(body): Json<serde_json::Value>| async move {
                    assert_eq!(call, "global:generateContent");
                    assert!(body.get("request").is_none(), "envelope must be converted");
                    assert_eq!(body["entitlement"]["userTier"], "gcp-ge-plus-tier");
                    match body["aicode"]["experience"].as_str() {
                        Some("gemini-4-carbon-medium" | "gemini-3.8-flash-low") => {
                            Ok(Json(json!({ "candidates": [] })))
                        }
                        _ => Err((
                            StatusCode::FORBIDDEN,
                            Json(json!({ "error": { "code": 403, "status": "PERMISSION_DENIED" } })),
                        )),
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let license = business_ai_code::EnterpriseLicense {
            project_id: "corp".into(),
            user_tier: "gcp-ge-plus-tier".into(),
            location: "global".into(),
        };
        let probe = |api: &'static str, model: &'static str| {
            let (client, license) = (&client, &license);
            async move {
                probe_enterprise_ban(
                    client,
                    &format!("http://{addr}/{api}"),
                    "fixture-token",
                    None,
                    license,
                    json!({ "model": model, "project": "corp", "request": { "contents": [] } }),
                )
                .await
            }
        };

        for (api, model, healthy) in [
            ("up", "gemini-3.8-flash-low", true),
            ("up", "not-licensed", true),
            ("down", "gemini-3.8-flash-low", true),
            // A plain 403 is still inconclusive and must never unlock an account.
            ("down", "not-licensed", false),
        ] {
            let outcome = probe(api, model).await;
            assert_eq!(
                matches!(outcome, BanProbeOutcome::Healthy),
                healthy,
                "{api}/{model}: {outcome:?}"
            );
        }
        server.abort();
    }
}
