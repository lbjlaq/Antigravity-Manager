//! Freepi account format & credentials JSON compatibility.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const MAX_IMPORT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ACCOUNTS: usize = 500;
pub(crate) const DEFAULT_ISSUER: &str = "https://api.freepi.ai";
pub(crate) const INFERENCE_ISSUER: &str = "https://inference.freepi.ai";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CatalogModel {
    pub slug: String,
    pub display_name: String,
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
        alias = "access_token",
        alias = "accessToken",
        alias = "apiKey",
        alias = "api_key"
    )]
    pub token: String,
    #[serde(default = "default_issuer")]
    pub issuer: String,
    #[serde(alias = "userId", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(alias = "remainingCreditsToday", skip_serializing_if = "Option::is_none")]
    pub remaining_credits_today: Option<f64>,
    #[serde(alias = "allowanceCredits", skip_serializing_if = "Option::is_none")]
    pub allowance_credits: Option<f64>,
    #[serde(alias = "remainingUsdToday", skip_serializing_if = "Option::is_none")]
    pub remaining_usd_today: Option<f64>,
    #[serde(alias = "capUsdToday", skip_serializing_if = "Option::is_none")]
    pub cap_usd_today: Option<f64>,
    #[serde(alias = "creditUsd", skip_serializing_if = "Option::is_none")]
    pub credit_usd: Option<f64>,
    #[serde(alias = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(alias = "sessionId")]
    pub session_id: String,
    pub requires_reauth: bool,
    pub created_at: i64,
    pub last_used: i64,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn default_issuer() -> String {
    DEFAULT_ISSUER.to_string()
}

impl Default for Record {
    fn default() -> Self {
        let now = chrono::Utc::now().timestamp();
        Self {
            id: String::new(),
            token: String::new(),
            issuer: default_issuer(),
            user_id: None,
            handle: None,
            tier: None,
            remaining_credits_today: None,
            allowance_credits: None,
            remaining_usd_today: None,
            cap_usd_today: None,
            credit_usd: None,
            expires_at: None,
            session_id: uuid::Uuid::new_v4().to_string(),
            requires_reauth: false,
            created_at: now,
            last_used: now,
            extra: Map::new(),
        }
    }
}

pub(super) fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128 * 1024
        && value.bytes().all(|b| b.is_ascii_graphic())
}

pub(super) fn normalize_unix_seconds(ts: i64) -> i64 {
    if ts > 20_000_000_000 {
        ts / 1000
    } else {
        ts
    }
}

pub(super) fn is_trusted_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    lower == "freepi.ai" || lower.ends_with(".freepi.ai")
}

pub(super) fn validate_issuer(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_ISSUER.to_string());
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| "Freepi issuer must be a valid HTTP(S) URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "Freepi issuer must use HTTP(S) without embedded credentials, query, or fragment"
                .into(),
        );
    }
    let host = url.host_str().unwrap_or("");
    let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
    if url.scheme() != "https" && !is_loopback {
        return Err("Freepi issuer must use HTTPS".into());
    }
    if !is_trusted_host(host) && !is_loopback {
        return Err("Freepi issuer host must belong to freepi.ai".into());
    }
    let mut origin = format!("{}://{}", url.scheme(), host.to_ascii_lowercase());
    if let Some(port) = url.port() {
        origin.push_str(&format!(":{port}"));
    }
    Ok(origin)
}

pub(super) fn normalize_issuer(raw: Option<&str>) -> String {
    let candidate = raw.unwrap_or("").trim();
    if candidate.is_empty() {
        return DEFAULT_ISSUER.to_string();
    }
    validate_issuer(candidate).unwrap_or_else(|_| DEFAULT_ISSUER.to_string())
}

pub(super) fn looks_like_jwt(token: &str) -> bool {
    let mut parts = token.trim().split('.');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(a), Some(b), Some(c), None)
            if !a.is_empty() && !b.is_empty() && !c.is_empty()
    )
}

pub(crate) fn decode_jwt_claims(token: &str) -> (Option<String>, Option<i64>) {
    let mut parts = token.trim().split('.');
    let (_header, Some(payload_b64), _sig, None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return (None, None);
    };
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload_b64));
    let Ok(bytes) = decoded else {
        return (None, None);
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return (None, None);
    };
    let sub = map
        .get("sub")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let exp = map
        .get("exp")
        .and_then(Value::as_i64)
        .map(normalize_unix_seconds);
    (sub, exp)
}

impl Record {
    pub(crate) fn effective_issuer(&self) -> String {
        normalize_issuer(Some(&self.issuer))
    }

    pub(crate) fn is_inference_api(&self) -> bool {
        self.effective_issuer().contains("inference.freepi.ai")
    }

    pub(super) fn ensure_session_id(&mut self) {
        if self.session_id.trim().is_empty() {
            self.session_id = uuid::Uuid::new_v4().to_string();
        }
    }

    pub(super) fn can_replace(&self, old: &Self) -> bool {
        if self.token != old.token || (old.requires_reauth && !self.requires_reauth) {
            return true;
        }
        self.handle != old.handle
            || self.user_id != old.user_id
            || self.tier != old.tier
            || self.remaining_credits_today != old.remaining_credits_today
            || self.allowance_credits != old.allowance_credits
            || self.remaining_usd_today != old.remaining_usd_today
            || self.cap_usd_today != old.cap_usd_today
            || self.credit_usd != old.credit_usd
            || self.expires_at != old.expires_at
            || self.issuer != old.issuer
    }
}

pub(super) fn stable_key(
    user_id: Option<&str>,
    handle: Option<&str>,
    issuer: &str,
    token: &str,
) -> String {
    let seed = if let Some(uid) = user_id.map(str::trim).filter(|u| !u.is_empty()) {
        format!("uid:{uid}\0{issuer}")
    } else if let Some(h) = handle.map(str::trim).filter(|h| !h.is_empty()) {
        format!("handle:{h}\0{issuer}")
    } else {
        format!("tok:{token}\0{issuer}")
    };
    let digest = format!("{:x}", Sha256::digest(seed.as_bytes()));
    digest[..32].to_string()
}

pub(super) fn account_from_token_and_issuer(token: String, issuer: String) -> Account {
    let (jwt_sub, jwt_exp) = decode_jwt_claims(&token);
    let now = chrono::Utc::now().timestamp();
    let key = stable_key(jwt_sub.as_deref(), None, &issuer, &token);
    let record = Record {
        id: format!("freepi_{key}"),
        token,
        issuer,
        user_id: jwt_sub,
        expires_at: jwt_exp,
        session_id: uuid::Uuid::new_v4().to_string(),
        requires_reauth: false,
        created_at: now,
        last_used: now,
        ..Default::default()
    };
    Account {
        key,
        enabled: true,
        models: Vec::new(),
        record,
    }
}

fn decode_account(value: Value) -> Result<Account, &'static str> {
    let Value::Object(obj) = value else {
        return Err("expected a Freepi account object");
    };
    let mut record: Record = serde_json::from_value(Value::Object(obj))
        .map_err(|_| "invalid Freepi account fields")?;
    record.token = record.token.trim().to_owned();
    if !valid_token(&record.token) {
        return Err("missing or invalid Freepi token");
    }
    record.issuer = if record.issuer.trim().is_empty() {
        if looks_like_jwt(&record.token) {
            DEFAULT_ISSUER.to_string()
        } else {
            INFERENCE_ISSUER.to_string()
        }
    } else {
        normalize_issuer(Some(&record.issuer))
    };
    let (jwt_sub, jwt_exp) = decode_jwt_claims(&record.token);
    if record.user_id.as_deref().is_none_or(|s| s.trim().is_empty()) {
        record.user_id = jwt_sub;
    }
    if let Some(exp) = record.expires_at {
        record.expires_at = Some(normalize_unix_seconds(exp));
    } else {
        record.expires_at = jwt_exp;
    }
    record.ensure_session_id();
    let issuer = record.effective_issuer();
    let key = stable_key(
        record.user_id.as_deref(),
        record.handle.as_deref(),
        &issuer,
        &record.token,
    );
    if record.id.trim().is_empty() {
        record.id = format!("freepi_{key}");
    }
    record.requires_reauth = false;
    Ok(Account {
        key,
        enabled: true,
        models: Vec::new(),
        record,
    })
}

pub(super) fn parse_import_json(content: &str) -> Result<(Vec<Account>, Vec<String>), String> {
    if content.len() > MAX_IMPORT_BYTES {
        return Err("Freepi import files may be up to 8 MiB".into());
    }
    let value: Value = serde_json::from_str(content.trim_start_matches('\u{feff}'))
        .map_err(|_| "Choose a valid Freepi credentials JSON or exported account JSON".to_string())?;
    let items = match value {
        Value::Array(items) => items,
        Value::Object(mut obj) => {
            if let Some(Value::Array(items)) = obj.remove("accounts") {
                items
            } else if let Some(Value::Array(items)) = obj.remove("data") {
                items
            } else {
                vec![Value::Object(obj)]
            }
        }
        _ => return Err("Expected a Freepi account object or a list of accounts".into()),
    };
    if items.is_empty() || items.len() > MAX_ACCOUNTS {
        return Err("The export must contain between 1 and 500 accounts".into());
    }
    let mut valid = Vec::new();
    let mut failures = Vec::new();
    for (index, item) in items.into_iter().enumerate() {
        match decode_account(item) {
            Ok(account) => valid.push(account),
            Err(error) => failures.push(format!("Account {}: {error}", index + 1)),
        }
    }
    Ok((valid, failures))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_jwt(sub: &str, exp: i64) -> String {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(json!({"sub": sub, "iat": 1_797_468_744, "exp": exp}).to_string());
        format!("{header}.{payload}.sig123")
    }

    #[test]
    fn parses_local_credentials_json_and_extracts_jwt_claims() {
        let jwt = sample_jwt("18b2018d-fb06-47bb-9657-46a06f2e434b", 1_805_244_744);
        let raw = json!({
            "token": jwt,
            "issuer": "https://api.freepi.ai"
        })
        .to_string();
        let (accounts, rejected) = parse_import_json(&raw).unwrap();
        assert!(rejected.is_empty());
        assert_eq!(accounts.len(), 1);
        let acc = &accounts[0];
        assert_eq!(
            acc.record.user_id.as_deref(),
            Some("18b2018d-fb06-47bb-9657-46a06f2e434b")
        );
        assert_eq!(acc.record.expires_at, Some(1_805_244_744));
        assert_eq!(acc.record.effective_issuer(), "https://api.freepi.ai");
        assert!(!acc.record.is_inference_api());
        assert!(!acc.record.session_id.is_empty());
    }

    #[test]
    fn decodes_jwt_claims_safely_on_non_jwt_tokens() {
        assert_eq!(decode_jwt_claims("fp_live_abc123"), (None, None));
        assert_eq!(decode_jwt_claims("a.!!!.c"), (None, None));
    }

    #[test]
    fn parses_array_and_wrapper_exports_and_preserves_session_id() {
        let jwt = sample_jwt("user-1", 1_805_000_000);
        let raw = json!({
            "accounts": [
                {
                    "token": jwt,
                    "issuer": "https://api.freepi.ai",
                    "handle": "tester",
                    "tier": "new",
                    "remaining_credits_today": 4000,
                    "allowance_credits": 4000,
                    "session_id": "fixed-session-uuid-1"
                },
                {
                    "token": "fp-inference-key-1",
                    "issuer": "https://inference.freepi.ai/v1"
                },
                {
                    "handle": "missing-token"
                }
            ]
        })
        .to_string();
        let (accounts, rejected) = parse_import_json(&raw).unwrap();
        assert_eq!(accounts.len(), 2);
        assert_eq!(rejected.len(), 1);
        assert_eq!(accounts[0].record.session_id, "fixed-session-uuid-1");
        assert_eq!(accounts[1].record.effective_issuer(), "https://inference.freepi.ai");
        assert!(accounts[1].record.is_inference_api());
    }
}
