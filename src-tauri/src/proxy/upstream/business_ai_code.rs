//! Gemini Enterprise 推理通道（`businessaicode.googleapis.com`）。
//!
//! 持有 Gemini Enterprise 许可证的 GCP 账号在 `cloudcode-pa` 的推理接口上一律返回
//! 403 `The caller does not have permission`，必须改走 Business AI Code 端点。
//! 本模块负责许可证解析、企业模型目录查询，以及把 v1internal 信封转换为该端点的请求体。
//!
//! 端点按 protobuf 严格校验字段，未知字段会直接返回 400，因此请求体按白名单构造。
//! 响应是不带 `response` 外层的标准 Gemini 格式，下游解析器均已兼容。

use crate::models::quota::{ModelQuota, QuotaGroup};
use crate::proxy::common::model_mapping::is_model_compliant_with_baseline;
use dashmap::DashMap;
use once_cell::sync::Lazy;
use rquest::{header, Client};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

pub(crate) const API_BASE_URL: &str = "https://businessaicode.googleapis.com/v1beta";
const CONTROL_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const LICENSE_TTL: Duration = Duration::from_secs(3600);
const NO_LICENSE_TTL: Duration = Duration::from_secs(600);
/// 查询失败只短暂缓存，避免一次网络抖动让账号长时间停留在错误的通道上。
const LICENSE_FAILURE_TTL: Duration = Duration::from_secs(60);

const CONTENT_FIELDS: [&str; 4] = ["contents", "systemInstruction", "labels", "safetySettings"];
const FUNCTION_DECLARATION_FIELDS: [&str; 6] = [
    "name",
    "description",
    "parameters",
    "parametersJsonSchema",
    "response",
    "responseJsonSchema",
];
const GENERATION_CONFIG_FIELDS: [&str; 18] = [
    "candidateCount",
    "stopSequences",
    "maxOutputTokens",
    "temperature",
    "topP",
    "topK",
    "seed",
    "responseMimeType",
    "responseSchema",
    "responseJsonSchema",
    "presencePenalty",
    "frequencyPenalty",
    "thinkingConfig",
    "responseLogprobs",
    "logprobs",
    "responseModalities",
    "mediaResolution",
    "imageConfig",
];
const THINKING_CONFIG_FIELDS: [&str; 4] = [
    "includeThoughts",
    "thinkingBudget",
    "thinkingLevel",
    "minThinkingBudget",
];

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnterpriseLicense {
    pub project_id: String,
    pub user_tier: String,
    pub location: String,
}

#[derive(Debug, Deserialize)]
struct FetchLicensesResponse {
    #[serde(default)]
    licenses: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchConfigResponse {
    #[serde(default)]
    available_experiences: Vec<Value>,
    #[serde(default)]
    agy_surface_config: AgySurfaceConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgySurfaceConfig {
    #[serde(default)]
    agent_experiences: ExperienceGroup,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExperienceGroup {
    #[serde(default)]
    experience_names: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Experience {
    name: String,
    #[serde(default)]
    model: ExperienceModel,
    #[serde(default)]
    surface_config: ExperienceSurfaceConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ExperienceSurfaceConfig {
    client_model_enum_name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ExperienceModel {
    display_name: Option<String>,
    input_token_limit: Option<i32>,
    output_token_limit: Option<i32>,
    supported_features: Vec<String>,
    supported_mime_types: Vec<String>,
}

impl Experience {
    fn into_model_quota(self, recommended: bool) -> ModelQuota {
        let supports = |feature: &str| self.model.supported_features.iter().any(|f| f == feature);
        ModelQuota {
            percentage: 100,
            reset_time: String::new(),
            supports_images: Some(supports("IMAGE_INPUT")),
            supports_thinking: Some(supports("THINKING")),
            thinking_budget: None,
            recommended: Some(recommended),
            max_tokens: self.model.input_token_limit,
            max_output_tokens: self.model.output_token_limit,
            model: self.surface_config.client_model_enum_name,
            supported_mime_types: Some(
                self.model
                    .supported_mime_types
                    .iter()
                    .map(|mime| (mime.clone(), true))
                    .collect(),
            ),
            display_name: self.model.display_name,
            name: self.name,
        }
    }
}

struct CachedLicense {
    /// 重新登录或刷新 token 后指纹变化，缓存随之失效，避免沿用旧凭据的判定结果。
    token_fingerprint: u64,
    license: Option<EnterpriseLicense>,
    expires_at: Instant,
}

static LICENSE_CACHE: Lazy<DashMap<String, CachedLicense>> = Lazy::new(DashMap::new);

/// 解析账号的 Gemini Enterprise 许可证。
///
/// 返回 `None` 表示账号应继续走 `cloudcode-pa`：不可能持有许可证的账号、
/// 没有许可证的 GCP 账号（如 PAYGO），以及从未查到过许可证且本次查询失败的账号。
/// 已知持证的账号查询失败时沿用上次的许可证：退回 `cloudcode-pa` 会得到账号级 403，
/// 进而停用整个账号。
pub async fn resolve_license(
    client: &Client,
    account_id: Option<&str>,
    access_token: &str,
) -> Option<EnterpriseLicense> {
    resolve_license_from(client, API_BASE_URL, account_id, access_token).await
}

async fn resolve_license_from(
    client: &Client,
    api_base_url: &str,
    account_id: Option<&str>,
    access_token: &str,
) -> Option<EnterpriseLicense> {
    let account_id = account_id.map(str::trim).filter(|id| !id.is_empty())?;
    let token_fingerprint = fingerprint(access_token);
    let last_known = match LICENSE_CACHE.get(account_id) {
        Some(cached)
            if cached.token_fingerprint == token_fingerprint
                && cached.expires_at > Instant::now() =>
        {
            return cached.license.clone();
        }
        Some(cached) => cached.license.clone(),
        None => None,
    };

    let account = crate::modules::load_account(account_id).ok()?;
    let (license, ttl) = if !may_hold_license(&account.token) {
        (None, NO_LICENSE_TTL)
    } else {
        let bound_project = account.token.project_id.as_deref();
        match lookup_license(client, api_base_url, access_token, bound_project).await {
            Ok(license) => {
                let ttl = if license.is_some() {
                    LICENSE_TTL
                } else {
                    NO_LICENSE_TTL
                };
                (license, ttl)
            }
            Err(error) => {
                tracing::warn!(
                    account = %account_id,
                    %error,
                    reusing_last_known = last_known.is_some(),
                    "Gemini Enterprise license lookup failed"
                );
                (last_known, LICENSE_FAILURE_TTL)
            }
        }
    };
    LICENSE_CACHE.insert(
        account_id.to_string(),
        CachedLicense {
            token_fingerprint,
            license: license.clone(),
            expires_at: Instant::now() + ttl,
        },
    );
    license
}

/// 直接向上游查询许可证，不读写缓存，也不要求账号已经落盘；`Ok(None)` 表示上游明确没有许可证。
pub(crate) async fn lookup_license(
    client: &Client,
    api_base_url: &str,
    access_token: &str,
    bound_project: Option<&str>,
) -> Result<Option<EnterpriseLicense>, String> {
    let body: FetchLicensesResponse = get_json(
        client,
        &format!("{api_base_url}:fetchLicenses"),
        access_token,
    )
    .await?;
    // 逐条解析：单条许可证缺字段时跳过，不影响其余许可证。
    let licenses = body
        .licenses
        .into_iter()
        .filter_map(|raw| serde_json::from_value::<EnterpriseLicense>(raw).ok())
        .filter(EnterpriseLicense::is_routable)
        .collect();
    Ok(select_license(licenses, bound_project))
}

/// 查询许可证可用的模型目录。
///
/// `cloudcode-pa` 的模型目录不含企业模型，不能用来判断持证账号支持哪些模型。
/// 该接口不返回剩余额度，因此返回的条目一律按满额填写。
pub(crate) async fn fetch_models(
    client: &Client,
    api_base_url: &str,
    access_token: &str,
    license: &EnterpriseLicense,
) -> Result<Vec<ModelQuota>, String> {
    let url = license.control_url(api_base_url, "fetchConfig")?;
    let body: FetchConfigResponse = get_json(client, url.as_str(), access_token).await?;
    let agent_names = body.agy_surface_config.agent_experiences.experience_names;
    Ok(body
        .available_experiences
        .into_iter()
        .filter_map(|raw| serde_json::from_value::<Experience>(raw).ok())
        .filter(|experience| is_model_compliant_with_baseline(&experience.name))
        .map(|experience| {
            let recommended = agent_names.contains(&experience.name);
            experience.into_model_quota(recommended)
        })
        .collect())
}

/// 查询许可证所属项目的剩余配额。
///
/// 返回的是项目级配额；管理员设置的个人用量上限不在其中，仍以推理接口的 429 为准。
pub(crate) async fn fetch_quota_groups(
    client: &Client,
    api_base_url: &str,
    access_token: &str,
    license: &EnterpriseLicense,
) -> Result<Vec<QuotaGroup>, String> {
    let url = license.control_url(api_base_url, "fetchQuotaStatus")?;
    let body: crate::modules::quota::QuotaSummaryResponse =
        get_json(client, url.as_str(), access_token).await?;
    Ok(body.into_groups(chrono::Utc::now().timestamp_millis()))
}

/// 只有 GCP 授权的账号可能持有企业许可证。统一客户端默认服务个人账号，绑定 GCP 项目后才算；
/// `aicode-consumers` 是个人通道的公共项目，即使账号被误标为 GCP 也不查询。
fn may_hold_license(token: &crate::models::TokenData) -> bool {
    use crate::modules::oauth::{BUILTIN_GCP_CLIENT_KEY, BUILTIN_UNIFIED_CLIENT_KEY};
    let is_gcp = token.key() == BUILTIN_GCP_CLIENT_KEY
        || (token.key() == BUILTIN_UNIFIED_CLIENT_KEY && token.is_gcp_tos);
    is_gcp && token.project_id.as_deref().map(str::trim) != Some("aicode-consumers")
}

fn fingerprint(access_token: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    access_token.hash(&mut hasher);
    hasher.finish()
}

async fn get_json<T: serde::de::DeserializeOwned>(
    client: &Client,
    url: &str,
    access_token: &str,
) -> Result<T, String> {
    let response = client
        .get(url)
        .timeout(CONTROL_REQUEST_TIMEOUT)
        .bearer_auth(access_token)
        .header(
            header::USER_AGENT,
            crate::constants::current_egress_user_agent().as_str(),
        )
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    response.json().await.map_err(|e| e.to_string())
}

/// 优先使用账号绑定项目的许可证；绑定项目没有许可证时使用上游返回的第一张。
fn select_license(
    licenses: Vec<EnterpriseLicense>,
    bound_project: Option<&str>,
) -> Option<EnterpriseLicense> {
    let bound_project = bound_project.map(str::trim).unwrap_or_default();
    licenses
        .iter()
        .find(|license| license.project_id == bound_project)
        .or_else(|| licenses.first())
        .cloned()
}

impl EnterpriseLicense {
    /// 项目与区域会拼进 URL 路径，只接受合法的资源名字符。
    fn is_routable(&self) -> bool {
        let is_resource_id = |value: &str| {
            !value.is_empty()
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
        };
        is_resource_id(&self.project_id)
            && is_resource_id(&self.location)
            && !self.user_tier.is_empty()
    }

    pub fn endpoint(&self) -> String {
        self.endpoint_at(API_BASE_URL)
    }

    pub(crate) fn endpoint_at(&self, api_base_url: &str) -> String {
        format!(
            "{api_base_url}/projects/{}/locations/{}",
            self.project_id, self.location
        )
    }

    /// 控制面查询的 URL；缺少 `entitlement` 时上游返回 400。
    fn control_url(&self, api_base_url: &str, method: &str) -> Result<url::Url, String> {
        let mut url = url::Url::parse(&format!("{}:{method}", self.endpoint_at(api_base_url)))
            .map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("entitlement.userTier", &self.user_tier);
        Ok(url)
    }

    /// 把 v1internal 信封转换为 `GenerateContentRequest`。
    pub fn build_request(&self, envelope: &Value) -> Value {
        let request = envelope.get("request").unwrap_or(envelope);
        let mut body = pick(request, &CONTENT_FIELDS);

        if let Some(tools) = request.get("tools").and_then(Value::as_array) {
            let tools = convert_tools(tools);
            if !tools.is_empty() {
                body.insert("tools".into(), Value::Array(tools));
                if let Some(config) = convert_tool_config(request.get("toolConfig")) {
                    body.insert("toolConfig".into(), config);
                }
            }
        }
        if let Some(config) = request.get("generationConfig") {
            body.insert("generationConfig".into(), convert_generation_config(config));
        }

        let model = envelope
            .get("model")
            .or_else(|| request.get("model"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let model = model.strip_prefix("models/").unwrap_or(model);
        body.insert("aicode".into(), json!({ "experience": model }));
        body.insert(
            "entitlement".into(),
            json!({ "userTier": self.user_tier, "licenseLocation": self.location }),
        );
        Value::Object(body)
    }
}

fn pick(source: &Value, fields: &[&str]) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|field| {
            source
                .get(*field)
                .filter(|value| !value.is_null())
                .map(|value| (field.to_string(), value.clone()))
        })
        .collect()
}

/// 该端点只接受函数声明；`googleSearch` 等内建工具没有等价字段，保留会导致整个请求 400。
fn convert_tools(tools: &[Value]) -> Vec<Value> {
    tools
        .iter()
        .filter_map(|tool| {
            let declarations = tool.get("functionDeclarations").and_then(Value::as_array);
            let Some(declarations) = declarations.filter(|items| !items.is_empty()) else {
                tracing::warn!(
                    tool = ?tool.as_object().map(|t| t.keys().cloned().collect::<Vec<_>>()),
                    "Dropping built-in tool unsupported by the Gemini Enterprise endpoint"
                );
                return None;
            };
            let declarations: Vec<Value> = declarations
                .iter()
                .map(|item| Value::Object(pick(item, &FUNCTION_DECLARATION_FIELDS)))
                .collect();
            Some(json!({ "functionDeclarations": declarations }))
        })
        .collect()
}

/// 该端点的 mode 只有 AUTO / ANY / NONE；`VALIDATED` 允许模型自行决定是否调用工具，语义对应 AUTO。
fn convert_tool_config(config: Option<&Value>) -> Option<Value> {
    let calling = config?.get("functionCallingConfig")?;
    let mode = calling
        .get("mode")
        .and_then(Value::as_str)
        .filter(|mode| matches!(*mode, "ANY" | "NONE"))
        .unwrap_or("AUTO");
    let mut converted = json!({ "mode": mode });
    if mode == "ANY" {
        if let Some(names) = calling.get("allowedFunctionNames") {
            converted["allowedFunctionNames"] = names.clone();
        }
    }
    Some(json!({ "functionCallingConfig": converted }))
}

fn convert_generation_config(config: &Value) -> Value {
    let mut converted = pick(config, &GENERATION_CONFIG_FIELDS);
    if let Some(thinking) = converted.remove("thinkingConfig") {
        converted.insert(
            "thinkingConfig".into(),
            Value::Object(pick(&thinking, &THINKING_CONFIG_FIELDS)),
        );
    }
    Value::Object(converted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn license(project_id: &str) -> EnterpriseLicense {
        EnterpriseLicense {
            project_id: project_id.into(),
            user_tier: "gcp-ge-plus-tier".into(),
            location: "global".into(),
        }
    }

    fn save_test_account(id: &str, client_key: &str) {
        let mut token = crate::models::TokenData::new(
            "token".into(),
            "refresh".into(),
            3600,
            None,
            Some("bound-project".into()),
            None,
            true,
            None,
        );
        token.oauth_client_key = Some(client_key.into());
        let account =
            crate::models::Account::new(id.into(), format!("{id}@example.invalid"), token);
        crate::modules::account::save_account(&account).unwrap();
    }

    /// 依次用给定响应应答，并统计实际收到的请求数。
    async fn serve_licenses(
        responses: Vec<(u16, &'static str)>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1beta", listener.local_addr().unwrap());
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let read = stream.read(&mut buf).await.unwrap();
                assert!(buf[..read].starts_with(b"GET /v1beta:fetchLicenses "));
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (base_url, hits)
    }

    #[tokio::test]
    async fn resolves_license_from_saved_account_and_caches_per_token() {
        let _data_dir = crate::proxy::monitor::prompt_log_tests::TestDataDir::new();
        save_test_account("bac-gcp", crate::modules::oauth::BUILTIN_GCP_CLIENT_KEY);
        save_test_account("bac-consumer", "antigravity");
        let client = Client::builder().no_proxy().build().unwrap();
        const LICENSES: &str = r#"{"licenses":[
            {"userTier":"incomplete"},
            {"userTier":"tier-a","projectId":"other-project","location":"global"},
            {"userTier":"tier-b","projectId":"bound-project","location":"us"}
        ]}"#;
        let (base, hits) = serve_licenses(vec![
            (200, LICENSES),
            (503, "{}"),
            (200, r#"{"licenses":[]}"#),
            (503, "{}"),
        ])
        .await;
        let resolve = |id: &'static str, token: &'static str| {
            let (client, base) = (client.clone(), base.clone());
            async move { resolve_license_from(&client, &base, Some(id), token).await }
        };
        let hit_count = || hits.load(std::sync::atomic::Ordering::SeqCst);

        assert_eq!(resolve("bac-consumer", "t1").await, None);
        assert_eq!(resolve("bac-missing", "t1").await, None);
        assert_eq!(hit_count(), 0, "non-GCP accounts must not query licenses");

        let license = resolve("bac-gcp", "t1").await.unwrap();
        assert_eq!(
            license.endpoint(),
            format!("{API_BASE_URL}/projects/bound-project/locations/us")
        );
        assert_eq!(resolve("bac-gcp", "t1").await, Some(license.clone()));
        assert_eq!(hit_count(), 1, "same token must reuse the cached license");

        assert_eq!(
            resolve("bac-gcp", "t2").await,
            Some(license),
            "a failed lookup must keep the last known license"
        );
        assert_eq!(hit_count(), 2, "a new token must be checked again");

        assert_eq!(resolve("bac-gcp", "t3").await, None, "license was revoked");
        assert_eq!(resolve("bac-gcp", "t4").await, None);
        assert_eq!(hit_count(), 4);
    }

    #[test]
    fn only_gcp_grants_may_hold_a_license() {
        let may_hold = |key: &str, is_gcp_tos: bool, project: Option<&str>| {
            let mut token = crate::models::TokenData::new(
                "token".into(),
                "refresh".into(),
                3600,
                None,
                project.map(Into::into),
                None,
                is_gcp_tos,
                None,
            );
            token.oauth_client_key = Some(key.into());
            may_hold_license(&token)
        };
        assert!(may_hold("antigravity_gcp", true, None));
        assert!(may_hold("antigravity_unified", true, Some("corp-project")));
        assert!(!may_hold("antigravity_unified", false, None));
        assert!(!may_hold(
            "antigravity_enterprise",
            true,
            Some("corp-project")
        ));
        assert!(!may_hold("antigravity_gcp", true, Some("aicode-consumers")));
    }

    #[test]
    fn builds_strict_request_from_v1internal_envelope() {
        let envelope = json!({
            "project": "ignored",
            "requestId": "agent/1",
            "model": "gemini-4-carbon-medium",
            "userAgent": "antigravity",
            "requestType": "agent",
            "enabledCreditTypes": ["GOOGLE_ONE_AI"],
            "request": {
                "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
                "systemInstruction": { "parts": [{ "text": "sys" }] },
                "sessionId": "s1",
                "tools": [
                    { "functionDeclarations": [{ "name": "f", "parameters": { "type": "OBJECT" }, "behavior": "X" }] },
                    { "googleSearch": {} }
                ],
                "toolConfig": { "functionCallingConfig": { "mode": "VALIDATED" } },
                "generationConfig": {
                    "maxOutputTokens": 64,
                    "unknownField": 1,
                    "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "LOW", "extra": 1 }
                }
            }
        });

        assert_eq!(
            license("p").build_request(&envelope),
            json!({
                "contents": [{ "role": "user", "parts": [{ "text": "hi" }] }],
                "systemInstruction": { "parts": [{ "text": "sys" }] },
                "tools": [{ "functionDeclarations": [{ "name": "f", "parameters": { "type": "OBJECT" } }] }],
                "toolConfig": { "functionCallingConfig": { "mode": "AUTO" } },
                "generationConfig": {
                    "maxOutputTokens": 64,
                    "thinkingConfig": { "includeThoughts": true, "thinkingLevel": "LOW" }
                },
                "aicode": { "experience": "gemini-4-carbon-medium" },
                "entitlement": { "userTier": "gcp-ge-plus-tier", "licenseLocation": "global" }
            })
        );
    }

    #[test]
    fn omits_tool_config_when_no_supported_tool_remains() {
        let body = license("p").build_request(&json!({
            "model": "models/gemini-4-neon-low",
            "request": {
                "contents": [],
                "tools": [{ "googleSearch": {} }],
                "toolConfig": { "functionCallingConfig": { "mode": "ANY" } }
            }
        }));
        assert!(body.get("tools").is_none());
        assert!(body.get("toolConfig").is_none());
        assert_eq!(body["aicode"]["experience"], "gemini-4-neon-low");
    }

    #[test]
    fn keeps_allowed_function_names_only_for_any_mode() {
        let convert = |mode: &str| {
            convert_tool_config(Some(&json!({
                "functionCallingConfig": { "mode": mode, "allowedFunctionNames": ["f"] }
            })))
            .unwrap()["functionCallingConfig"]
                .clone()
        };
        assert_eq!(
            convert("ANY"),
            json!({ "mode": "ANY", "allowedFunctionNames": ["f"] })
        );
        assert_eq!(convert("AUTO"), json!({ "mode": "AUTO" }));
    }

    #[test]
    fn selects_bound_project_then_first_license() {
        let licenses = vec![license("a"), license("b")];
        let select = |bound| select_license(licenses.clone(), bound).map(|l| l.project_id);
        assert_eq!(select(Some("b")).as_deref(), Some("b"));
        assert_eq!(select(Some("missing")).as_deref(), Some("a"));
        assert_eq!(select(None).as_deref(), Some("a"));
        assert_eq!(select_license(vec![], Some("a")), None);
    }

    #[test]
    fn rejects_license_that_could_alter_the_url_path() {
        assert!(license("my-project").is_routable());
        assert!(!license("p/../../other").is_routable());
        assert!(!license("").is_routable());
    }

    /// 管理员未开放某个模型时，账号必须继续服务其他模型；真正的账号级 403 仍要停用账号。
    #[tokio::test]
    async fn admin_model_denial_freezes_only_that_model() {
        let _data_dir = crate::proxy::monitor::prompt_log_tests::TestDataDir::new();
        save_test_account("bac-denied", crate::modules::oauth::BUILTIN_GCP_CLIENT_KEY);
        let manager = crate::proxy::token_manager::TokenManager::new(
            crate::modules::account::get_data_dir().unwrap(),
        );
        assert_eq!(manager.load_accounts().await.unwrap(), 1);

        let model_denied = r#"{
  "error": {
    "code": 403,
    "message": "Requested model is not allowed by your administrator. Select a different model or reach out to your administrator to enable 'claude-opus-5-5-medium'.",
    "status": "PERMISSION_DENIED",
    "details": [
      {
        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
        "reason": "MODEL_NOT_ALLOWED_BY_ADMIN",
        "domain": "businessaicode.googleapis.com",
        "metadata": { "model_display_name": "claude-opus-5-5-medium", "uiMessage": "true" }
      }
    ]
  }
}"#;
        let model = Some("claude-opus-5-5-medium");
        manager
            .set_forbidden_with_models("bac-denied", model_denied, model, model)
            .await
            .unwrap();

        let account = crate::modules::load_account("bac-denied").unwrap();
        assert!(!account.proxy_disabled);
        assert!(!account.quota.as_ref().is_some_and(|q| q.is_forbidden));
        assert!(account.is_model_forbidden("claude-opus-5-5-medium"));
        assert!(!account.is_model_forbidden("gemini-4-carbon-medium"));
        let token = manager
            .get_token_by_id("bac-denied")
            .expect("account must stay in the pool");
        assert!(token.forbidden_models.contains("claude-opus-5-5"));

        let account_denied = r#"{"error":{"code":403,"message":"The caller does not have permission","status":"PERMISSION_DENIED"}}"#;
        manager
            .set_forbidden_with_models("bac-denied", account_denied, model, model)
            .await
            .unwrap();
        assert!(
            crate::modules::load_account("bac-denied")
                .unwrap()
                .proxy_disabled
        );
        assert!(manager.get_token_by_id("bac-denied").is_none());
    }
}
