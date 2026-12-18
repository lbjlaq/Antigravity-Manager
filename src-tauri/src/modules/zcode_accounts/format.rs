//! ZCode account format & Cockpit Tools JSON compatibility.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const MAX_IMPORT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ACCOUNTS: usize = 500;

pub(crate) const ZAI_API_BASE_URL: &str = "https://api.z.ai/api/anthropic";
pub(crate) const BIGMODEL_API_BASE_URL: &str = "https://open.bigmodel.cn/api/anthropic";
pub(crate) const ZCODE_PLAN_API_BASE_URL: &str = "https://zcode.z.ai/api/v1/zcode-plan/anthropic";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CatalogModel {
    pub slug: String,
    pub display_name: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    #[default]
    Oauth,
    ApiKey,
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
    pub auth_mode: AuthMode,
    pub provider: String,
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub access_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub zcode_jwt_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_raw: Option<Value>,
    pub token_updated_at: Option<i64>,
    pub token_generation: u64,
    pub requires_reauth: bool,
    pub created_at: i64,
    pub last_used: i64,
    #[serde(flatten)]
    pub(super) extra: Map<String, Value>,
}

impl Default for Record {
    fn default() -> Self {
        let now = chrono::Utc::now().timestamp();
        Self {
            id: String::new(),
            auth_mode: AuthMode::Oauth,
            provider: "zai".into(),
            email: String::new(),
            user_id: None,
            display_name: None,
            access_token: String::new(),
            refresh_token: None,
            zcode_jwt_token: String::new(),
            api_key: None,
            expires_at: None,
            plan_type: None,
            subscription_raw: None,
            token_updated_at: None,
            token_generation: 0,
            requires_reauth: false,
            created_at: now,
            last_used: now,
            extra: Map::new(),
        }
    }
}

pub(super) fn normalize_provider(raw: Option<&str>) -> Result<String, &'static str> {
    match raw.unwrap_or("zai").trim().to_ascii_lowercase().as_str() {
        "" | "zai" | "z.ai" | "z_ai" => Ok("zai".to_string()),
        "bigmodel" | "zhipu" | "bigmodel.cn" => Ok("bigmodel".to_string()),
        _ => Err("Unsupported ZCode provider (expected 'zai' or 'bigmodel')"),
    }
}

pub(super) fn valid_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 * 1024 && value.bytes().all(|b| b.is_ascii_graphic())
}

pub(super) fn normalize_unix_seconds(ts: i64) -> i64 {
    if ts > 20_000_000_000 {
        ts / 1000
    } else {
        ts
    }
}

fn clean_opt(value: Option<String>) -> Option<String> {
    value.and_then(|v| {
        let trimmed = v.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

fn short_hash(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    let digest = hasher.finalize();
    digest[..12].iter().map(|b| format!("{b:02x}")).collect()
}

impl Record {
    pub(super) fn effective_base_url(&self) -> &'static str {
        if self.auth_mode == AuthMode::Oauth {
            ZCODE_PLAN_API_BASE_URL
        } else if self.provider.eq_ignore_ascii_case("bigmodel") {
            BIGMODEL_API_BASE_URL
        } else {
            ZAI_API_BASE_URL
        }
    }

    pub(super) fn has_inference_credential(&self) -> bool {
        match self.auth_mode {
            AuthMode::ApiKey => self
                .api_key
                .as_deref()
                .map(str::trim)
                .is_some_and(valid_token),
            AuthMode::Oauth => valid_token(self.zcode_jwt_token.trim()),
        }
    }

    pub(super) fn can_replace(&self, existing: &Record) -> bool {
        if self.token_generation != existing.token_generation {
            return self.token_generation > existing.token_generation;
        }
        match (self.token_updated_at, existing.token_updated_at) {
            (Some(a), Some(b)) if a != b => a > b,
            _ => self.has_inference_credential() && !existing.has_inference_credential(),
        }
    }
}

pub(super) fn account_from_record(
    mut record: Record,
    enabled: bool,
) -> Result<Account, &'static str> {
    record.provider = normalize_provider(Some(&record.provider))?;
    record.email = record.email.trim().to_string();
    record.user_id = clean_opt(record.user_id);
    record.display_name = clean_opt(record.display_name);
    record.zcode_jwt_token = record.zcode_jwt_token.trim().to_string();
    record.access_token = record.access_token.trim().to_string();
    record.refresh_token = clean_opt(record.refresh_token);
    record.api_key = clean_opt(record.api_key);
    record.expires_at = record.expires_at.map(normalize_unix_seconds);

    if record.auth_mode == AuthMode::ApiKey {
        if record.api_key.as_deref().is_none_or(|k| !valid_token(k)) {
            return Err("ZCode API Key account is missing a valid api_key");
        }
    } else if !valid_token(&record.zcode_jwt_token) {
        return Err("ZCode OAuth account is missing a valid zcode_jwt_token");
    }

    if record.email.is_empty() {
        record.email = if let Some(ref api_key) = record.api_key {
            let suffix: String = api_key
                .chars()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            format!("{} ••••{}", record.provider, suffix)
        } else {
            record
                .display_name
                .clone()
                .or_else(|| record.user_id.clone())
                .unwrap_or_else(|| format!("zcode-{}@zcode.local", record.provider))
        };
    }

    let key = if !record.id.trim().is_empty() {
        record.id.trim().to_string()
    } else if record.auth_mode == AuthMode::ApiKey {
        let api_key = record.api_key.as_deref().unwrap_or("");
        format!("zcode_apikey_{}", short_hash(&[&record.provider, api_key]))
    } else {
        let identity = record.user_id.as_deref().unwrap_or(record.email.as_str());
        format!("zcode_{}", short_hash(&[&record.provider, identity]))
    };
    record.id = key.clone();
    if record.token_updated_at.is_none() {
        record.token_updated_at = Some(chrono::Utc::now().timestamp());
    }

    Ok(Account {
        key,
        enabled,
        models: Vec::new(),
        record,
    })
}

pub(super) fn parse(json_content: &str) -> Result<(Vec<Account>, Vec<String>), String> {
    if json_content.len() > MAX_IMPORT_BYTES {
        return Err("ZCode import payload exceeds 8 MiB".to_string());
    }
    let value: Value = serde_json::from_str(json_content.trim())
        .map_err(|_| "Invalid ZCode JSON payload".to_string())?;

    let items: Vec<Value> = match value {
        Value::Array(arr) => arr,
        Value::Object(_) => vec![value],
        _ => return Err("ZCode JSON must be an object or array".to_string()),
    };

    if items.len() > MAX_ACCOUNTS {
        return Err(format!(
            "Cannot import more than {MAX_ACCOUNTS} ZCode accounts at once"
        ));
    }

    let mut accounts = Vec::new();
    let mut rejected = Vec::new();

    for (idx, item) in items.into_iter().enumerate() {
        // Support both Cockpit Tools flat ZcodeAccount and Antigravity-Manager wrapped { key, enabled, record }
        let (enabled, record_val) = if let Some(rec) = item.get("record") {
            let enabled = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            (enabled, rec.clone())
        } else {
            (true, item)
        };
        match serde_json::from_value::<Record>(record_val) {
            Ok(record) => match account_from_record(record, enabled) {
                Ok(account) => accounts.push(account),
                Err(reason) => rejected.push(format!("Item #{}: {reason}", idx + 1)),
            },
            Err(err) => rejected.push(format!("Item #{}: invalid format ({err})", idx + 1)),
        }
    }

    Ok((accounts, rejected))
}
