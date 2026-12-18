//! Qwen account format: DashScope / Model Studio API keys, `~/.qwen/oauth_creds.json`,
//! and Manager JSON export compatibility.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const MAX_IMPORT_BYTES: usize = 4 * 1024 * 1024;
const MAX_ACCOUNTS: usize = 500;

pub(crate) const DEFAULT_DASHSCOPE_INTL_ORIGIN: &str =
    "https://dashscope-intl.aliyuncs.com/compatible-mode/v1";
pub(crate) const DEFAULT_DASHSCOPE_CN_ORIGIN: &str =
    "https://dashscope.aliyuncs.com/compatible-mode/v1";
pub(crate) const DEFAULT_DASHSCOPE_US_ORIGIN: &str =
    "https://dashscope-us.aliyuncs.com/compatible-mode/v1";
pub(crate) const DEFAULT_OAUTH_ISSUER: &str = "https://chat.qwen.ai";
pub(crate) const DEFAULT_OAUTH_INFERENCE_ORIGIN: &str = "https://portal.qwen.ai/v1";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CatalogModel {
    pub slug: String,
    pub display_name: String,
    #[serde(default)]
    pub context_limit: i64,
    #[serde(default)]
    pub output_limit: i64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Account {
    pub key: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<CatalogModel>,
    pub record: Record,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Record {
    pub id: String,
    #[serde(
        alias = "accessToken",
        alias = "access_token",
        alias = "apiKey",
        alias = "api_key"
    )]
    pub access_token: String,
    #[serde(alias = "refreshToken", skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(alias = "expiresAt", alias = "expiry_date", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(alias = "authMode")]
    pub auth_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    pub issuer: String,
    #[serde(
        alias = "inferenceOrigin",
        alias = "baseUrl",
        alias = "base_url",
        alias = "resource_url",
        alias = "resourceUrl"
    )]
    pub inference_origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(alias = "userId", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(alias = "requiresReauth", default)]
    pub requires_reauth: bool,
    pub created_at: i64,
    pub last_used: i64,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Default for Record {
    fn default() -> Self {
        let now = chrono::Utc::now().timestamp();
        Self {
            id: String::new(),
            access_token: String::new(),
            refresh_token: None,
            expires_at: None,
            auth_mode: "api_key".to_string(),
            region: Some("intl".to_string()),
            issuer: DEFAULT_OAUTH_ISSUER.to_string(),
            inference_origin: DEFAULT_DASHSCOPE_INTL_ORIGIN.to_string(),
            name: None,
            email: None,
            user_id: None,
            requires_reauth: false,
            created_at: now,
            last_used: now,
            extra: Map::new(),
        }
    }
}

impl Record {
    pub(crate) fn is_oauth(&self) -> bool {
        self.auth_mode.eq_ignore_ascii_case("oauth")
    }

    pub(crate) fn effective_issuer(&self) -> String {
        validate_issuer(&self.issuer).unwrap_or_else(|_| DEFAULT_OAUTH_ISSUER.to_string())
    }

    pub(crate) fn effective_inference_origin(&self) -> String {
        let default_origin = if self.is_oauth() {
            DEFAULT_OAUTH_INFERENCE_ORIGIN
        } else {
            DEFAULT_DASHSCOPE_INTL_ORIGIN
        };
        normalize_inference_origin(&self.inference_origin)
            .unwrap_or_else(|_| default_origin.to_string())
    }

    pub(crate) fn effective_region(&self) -> String {
        self.region
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| detect_region(&self.effective_inference_origin()))
    }

    pub(super) fn can_replace(&self, old: &Self) -> bool {
        if self.access_token != old.access_token
            || self.refresh_token != old.refresh_token
            || (old.requires_reauth && !self.requires_reauth)
        {
            return true;
        }
        self.inference_origin != old.inference_origin
            || self.name != old.name
            || self.email != old.email
            || self.user_id != old.user_id
            || self.expires_at != old.expires_at
            || self.region != old.region
    }
}

pub(super) fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 8 * 1024
        && value.bytes().all(|b| b.is_ascii_graphic())
}

pub(super) fn origin_for_region(region: &str) -> Option<&'static str> {
    match region.trim().to_ascii_lowercase().as_str() {
        "intl" | "sg" | "singapore" | "international" => Some(DEFAULT_DASHSCOPE_INTL_ORIGIN),
        "cn" | "china" | "beijing" => Some(DEFAULT_DASHSCOPE_CN_ORIGIN),
        "us" | "virginia" => Some(DEFAULT_DASHSCOPE_US_ORIGIN),
        "portal" => Some(DEFAULT_OAUTH_INFERENCE_ORIGIN),
        _ => None,
    }
}

pub(crate) fn detect_region(inference_origin: &str) -> String {
    let lower = inference_origin.to_ascii_lowercase();
    if let Ok(url) = reqwest::Url::parse(&lower) {
        match url.host_str().unwrap_or("") {
            "dashscope-intl.aliyuncs.com" => return "intl".to_string(),
            "dashscope.aliyuncs.com" => return "cn".to_string(),
            "dashscope-us.aliyuncs.com" => return "us".to_string(),
            "portal.qwen.ai" => return "portal".to_string(),
            _ => {}
        }
    }
    "custom".to_string()
}

pub(crate) fn validate_issuer(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_OAUTH_ISSUER.to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Qwen issuer URL contains invalid characters".into());
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let url = reqwest::Url::parse(&with_scheme)
        .map_err(|_| "Qwen issuer must be a valid HTTP(S) URL".to_string())?;
    check_url_safety(&url, "Qwen issuer")?;
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let mut origin = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        origin.push_str(&format!(":{port}"));
    }
    Ok(origin)
}

pub(crate) fn normalize_inference_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Qwen base URL cannot be empty".into());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Qwen base URL contains invalid characters".into());
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let url = reqwest::Url::parse(&with_scheme)
        .map_err(|_| "Qwen base URL must be a valid URL".to_string())?;
    check_url_safety(&url, "Qwen base URL")?;

    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let mut out = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        out.push_str(&format!(":{port}"));
    }
    let clean_path = url.path().trim_end_matches('/');
    if clean_path.is_empty() {
        out.push_str("/v1");
    } else {
        out.push_str(clean_path);
    }
    Ok(out)
}

fn check_url_safety(url: &reqwest::Url, label: &str) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "{label} must be an HTTP(S) URL without embedded credentials, query, or fragment"
        ));
    }
    let host = url.host_str().unwrap_or("");
    let is_loopback = cfg!(test) && matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    if url.scheme() != "https" && !is_loopback {
        return Err(format!("{label} must use HTTPS"));
    }
    Ok(())
}

pub(crate) fn normalize_expiry_seconds(raw: i64) -> Option<i64> {
    if raw <= 0 {
        return None;
    }
    // `~/.qwen/oauth_creds.json` stores `expiry_date` in epoch milliseconds.
    if raw > 1_000_000_000_000 {
        Some(raw / 1000)
    } else {
        Some(raw)
    }
}

pub(super) fn stable_key(
    user_id: Option<&str>,
    email: Option<&str>,
    auth_mode: &str,
    inference_origin: &str,
    token: &str,
) -> String {
    let identity = user_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| email.map(str::trim).filter(|s| !s.is_empty()));
    let seed = if let Some(ident) = identity {
        format!("{auth_mode}|{inference_origin}|{ident}")
    } else {
        format!("{auth_mode}|{inference_origin}|{token}")
    };
    let digest = Sha256::digest(seed.as_bytes());
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(super) fn build_account(
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<i64>,
    auth_mode: &str,
    region: Option<String>,
    issuer: String,
    inference_origin: String,
    name: Option<String>,
    email: Option<String>,
    user_id: Option<String>,
) -> Account {
    let resolved_region = region
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| detect_region(&inference_origin));
    let key = stable_key(
        user_id.as_deref(),
        email.as_deref(),
        auth_mode,
        &inference_origin,
        &access_token,
    );
    let mut record = Record::default();
    record.id = format!("qwen_{key}");
    record.access_token = access_token;
    record.refresh_token = refresh_token.filter(|s| !s.trim().is_empty());
    record.expires_at = expires_at;
    record.auth_mode = auth_mode.to_owned();
    record.region = Some(resolved_region);
    record.issuer = issuer;
    record.inference_origin = inference_origin;
    record.name = name.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    record.email = email.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    record.user_id = user_id.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    Account {
        key,
        enabled: true,
        models: Vec::new(),
        record,
    }
}

#[derive(Deserialize)]
struct RawImportItem {
    #[serde(
        default,
        alias = "accessToken",
        alias = "access_token",
        alias = "apiKey",
        alias = "api_key",
        alias = "token"
    )]
    access_token: Option<String>,
    #[serde(default, alias = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(default, alias = "expiresAt", alias = "expiry_date")]
    expires_at: Option<i64>,
    #[serde(default, alias = "authMode")]
    auth_mode: Option<String>,
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    issuer: Option<String>,
    #[serde(
        default,
        alias = "inferenceOrigin",
        alias = "baseUrl",
        alias = "base_url",
        alias = "resource_url",
        alias = "resourceUrl"
    )]
    inference_origin: Option<String>,
    #[serde(default, alias = "label")]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default, alias = "userId")]
    user_id: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

pub(super) fn parse_import_content(raw: &str) -> Result<(Vec<Account>, Vec<String>), String> {
    if raw.len() > MAX_IMPORT_BYTES {
        return Err("Import payload exceeds 4 MiB limit".into());
    }
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return Err("Import content is empty".into());
    }

    let parsed: Value = serde_json::from_str(trimmed)
        .map_err(|_| "Import content must be valid Qwen JSON (`~/.qwen/oauth_creds.json`, API key JSON, or exported JSON)".to_string())?;
    let items: Vec<Value> = match parsed {
        Value::Array(arr) => arr,
        Value::Object(obj) => {
            if let Some(arr) = obj.get("accounts").and_then(Value::as_array) {
                arr.clone()
            } else {
                vec![Value::Object(obj)]
            }
        }
        _ => return Err("Import JSON must be an account object or array".into()),
    };

    if items.len() > MAX_ACCOUNTS {
        return Err(format!(
            "Cannot import more than {MAX_ACCOUNTS} accounts at once"
        ));
    }

    let mut accounts = Vec::new();
    let mut rejected = Vec::new();
    for (idx, item) in items.into_iter().enumerate() {
        let entry: RawImportItem = match serde_json::from_value(item) {
            Ok(v) => v,
            Err(err) => {
                rejected.push(format!("Account {}: invalid entry ({err})", idx + 1));
                continue;
            }
        };
        let token = entry
            .access_token
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        if !valid_token(&token) {
            rejected.push(format!("Account {}: missing or invalid token/API key", idx + 1));
            continue;
        }

        let explicit_mode = entry.auth_mode.as_deref().map(str::trim).unwrap_or("");
        let is_oauth = if explicit_mode.eq_ignore_ascii_case("oauth") {
            true
        } else if explicit_mode.eq_ignore_ascii_case("api_key")
            || explicit_mode.eq_ignore_ascii_case("apikey")
        {
            false
        } else {
            entry
                .refresh_token
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
                || entry
                    .inference_origin
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains("portal.qwen.ai"))
        };

        let auth_mode = if is_oauth { "oauth" } else { "api_key" };

        let issuer = match entry.issuer.as_deref() {
            Some(raw_iss) => match validate_issuer(raw_iss) {
                Ok(v) => v,
                Err(e) => {
                    rejected.push(format!("Account {}: {e}", idx + 1));
                    continue;
                }
            },
            None => DEFAULT_OAUTH_ISSUER.to_string(),
        };

        let inference_origin = if let Some(raw_inf) = entry
            .inference_origin
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match normalize_inference_origin(raw_inf) {
                Ok(v) => v,
                Err(e) => {
                    rejected.push(format!("Account {}: {e}", idx + 1));
                    continue;
                }
            }
        } else if let Some(region_url) = entry
            .region
            .as_deref()
            .and_then(origin_for_region)
        {
            region_url.to_string()
        } else if is_oauth {
            DEFAULT_OAUTH_INFERENCE_ORIGIN.to_string()
        } else {
            DEFAULT_DASHSCOPE_INTL_ORIGIN.to_string()
        };

        let expires_at = entry.expires_at.and_then(normalize_expiry_seconds);
        let mut acc = build_account(
            token,
            entry.refresh_token.map(|s| s.trim().to_owned()),
            expires_at,
            auth_mode,
            entry.region,
            issuer,
            inference_origin,
            entry.name,
            entry.email,
            entry.user_id,
        );
        if let Some(enabled) = entry.enabled {
            acc.enabled = enabled;
        }
        accounts.push(acc);
    }

    Ok((accounts, rejected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_qwen_oauth_creds_json() {
        let json = r#"{
            "access_token": "tok_qwen_access_123",
            "refresh_token": "tok_qwen_refresh_456",
            "expiry_date": 1797523421000,
            "resource_url": "portal.qwen.ai",
            "token_type": "Bearer"
        }"#;
        let (accs, rejected) = parse_import_content(json).unwrap();
        assert!(rejected.is_empty());
        assert_eq!(accs.len(), 1);
        let acc = &accs[0];
        assert_eq!(acc.record.auth_mode, "oauth");
        assert!(acc.record.is_oauth());
        assert_eq!(acc.record.inference_origin, "https://portal.qwen.ai/v1");
        assert_eq!(acc.record.expires_at, Some(1797523421));
        assert_eq!(acc.record.region.as_deref(), Some("portal"));
    }

    #[test]
    fn parses_dashscope_api_key_and_manager_export() {
        let raw = r#"[
            {
                "api_key": "sk-dashscope-intl-abc",
                "region": "intl",
                "name": "SG Free Tier"
            },
            {
                "token": "sk-dashscope-cn-xyz",
                "base_url": "https://dashscope.aliyuncs.com/compatible-mode/v1",
                "label": "Beijing"
            }
        ]"#;
        let (accs, rejected) = parse_import_content(raw).unwrap();
        assert!(rejected.is_empty());
        assert_eq!(accs.len(), 2);
        assert_eq!(accs[0].record.auth_mode, "api_key");
        assert_eq!(accs[0].record.inference_origin, DEFAULT_DASHSCOPE_INTL_ORIGIN);
        assert_eq!(accs[0].record.name.as_deref(), Some("SG Free Tier"));
        assert_eq!(accs[1].record.region.as_deref(), Some("cn"));
        assert_eq!(accs[1].record.inference_origin, DEFAULT_DASHSCOPE_CN_ORIGIN);
        assert_eq!(accs[1].record.name.as_deref(), Some("Beijing"));
    }

    #[test]
    fn normalizes_and_rejects_unsafe_urls() {
        assert_eq!(
            normalize_inference_origin("portal.qwen.ai").unwrap(),
            "https://portal.qwen.ai/v1"
        );
        assert_eq!(
            normalize_inference_origin("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/").unwrap(),
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1"
        );
        assert!(normalize_inference_origin("http://portal.qwen.ai/v1").is_err());
        assert!(normalize_inference_origin("https://user:pass@portal.qwen.ai/v1").is_err());
        assert!(normalize_inference_origin("https://portal.qwen.ai/v1?foo=1").is_err());
    }
}
