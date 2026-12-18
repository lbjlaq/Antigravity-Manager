//! WorkBuddy AI account format & Cockpit Tools JSON compatibility.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const MAX_IMPORT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ACCOUNTS: usize = 500;
const DEFAULT_DOMAIN: &str = "www.workbuddy.ai";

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
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    #[serde(alias = "enterpriseId", skip_serializing_if = "Option::is_none")]
    pub enterprise_id: Option<String>,
    #[serde(alias = "enterpriseName", skip_serializing_if = "Option::is_none")]
    pub enterprise_name: Option<String>,
    #[serde(alias = "accessToken")]
    pub access_token: String,
    #[serde(alias = "refreshToken", skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(alias = "tokenType", skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(alias = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(alias = "planType", skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    #[serde(alias = "authRaw", skip_serializing_if = "Option::is_none")]
    pub auth_raw: Option<Value>,
    pub token_updated_at: Option<i64>,
    pub token_generation: u64,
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
            email: String::new(),
            uid: None,
            nickname: None,
            enterprise_id: None,
            enterprise_name: None,
            access_token: String::new(),
            refresh_token: None,
            token_type: Some("Bearer".into()),
            expires_at: None,
            domain: Some(DEFAULT_DOMAIN.into()),
            plan_type: None,
            auth_raw: None,
            token_updated_at: None,
            token_generation: 0,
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

pub(super) fn normalize_domain(raw: Option<&str>) -> String {
    let candidate = raw.unwrap_or("").trim();
    if candidate.is_empty() {
        return DEFAULT_DOMAIN.to_string();
    }
    let stripped = candidate
        .strip_prefix("https://")
        .or_else(|| candidate.strip_prefix("http://"))
        .unwrap_or(candidate);
    let host = stripped.split('/').next().unwrap_or("").trim();
    if is_trusted_host(host) {
        host.to_ascii_lowercase()
    } else {
        DEFAULT_DOMAIN.to_string()
    }
}

pub(super) fn is_trusted_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    matches!(
        lower.as_str(),
        "www.workbuddy.ai"
            | "staging.workbuddy.ai"
            | "www.codebuddy.ai"
            | "staging-codebuddy.tencent.com"
            | "www.workbuddy.cn"
            | "www.codebuddy.cn"
            | "copilot.tencent.com"
            | "staging-copilot.tencent.com"
    ) || lower.ends_with(".workbuddy.ai")
        || lower.ends_with(".codebuddy.ai")
        || lower.ends_with(".workbuddy.cn")
        || lower.ends_with(".codebuddy.cn")
}

impl Record {
    pub(super) fn expires_at_secs(&self) -> Option<i64> {
        self.expires_at
            .or_else(|| {
                self.auth_raw
                    .as_ref()
                    .and_then(|v| v.pointer("/auth/expiresAt"))
                    .and_then(Value::as_i64)
            })
            .map(normalize_unix_seconds)
    }

    pub(super) fn effective_domain(&self) -> String {
        normalize_domain(self.domain.as_deref())
    }

    fn token_time(&self) -> Option<i64> {
        self.token_updated_at
            .or(self.expires_at)
            .map(normalize_unix_seconds)
    }

    pub(super) fn can_replace(&self, old: &Self) -> bool {
        if self.access_token == old.access_token {
            return old.requires_reauth
                && !self.requires_reauth
                && self.refresh_token != old.refresh_token;
        }
        match (self.token_time(), old.token_time()) {
            (Some(new), Some(old_t)) if new != old_t => new >= old_t,
            _ => self.token_generation >= old.token_generation,
        }
    }

    pub(super) fn access_matches(&self, token: &str) -> bool {
        self.access_token == token
    }

    pub(super) fn accept_refresh(
        &mut self,
        access: String,
        refresh: Option<String>,
        expires_at_secs: Option<i64>,
        domain: Option<String>,
    ) -> Result<(), &'static str> {
        if !valid_token(&access)
            || refresh.as_deref().is_some_and(|t| !valid_token(t))
        {
            return Err("WorkBuddy returned invalid OAuth credentials");
        }
        self.access_token = access;
        if let Some(refresh) = refresh {
            self.refresh_token = Some(refresh);
        }
        if let Some(exp) = expires_at_secs {
            self.expires_at = Some(normalize_unix_seconds(exp));
        }
        if let Some(dom) = domain.filter(|d| !d.trim().is_empty()) {
            self.domain = Some(normalize_domain(Some(&dom)));
        }
        if let Some(auth_raw) = self.auth_raw.as_mut().and_then(Value::as_object_mut) {
            if let Some(auth_obj) = auth_raw.get_mut("auth").and_then(Value::as_object_mut) {
                auth_obj.insert("accessToken".into(), Value::String(self.access_token.clone()));
                if let Some(rt) = &self.refresh_token {
                    auth_obj.insert("refreshToken".into(), Value::String(rt.clone()));
                }
                if let Some(exp) = self.expires_at {
                    auth_obj.insert("expiresAt".into(), Value::from(exp.saturating_mul(1000)));
                }
                if let Some(dom) = &self.domain {
                    auth_obj.insert("domain".into(), Value::String(dom.clone()));
                }
            }
        }
        self.token_generation = self.token_generation.saturating_add(1);
        self.token_updated_at = Some(chrono::Utc::now().timestamp());
        self.requires_reauth = false;
        Ok(())
    }
}

fn non_empty_str<'a>(val: &'a Value) -> Option<&'a str> {
    val.as_str().map(str::trim).filter(|s| !s.is_empty())
}

pub(super) fn account_from_session(session: &Value) -> Result<Account, &'static str> {
    let auth = session.get("auth").ok_or("missing auth section in session")?;
    let account_obj = session.get("account").unwrap_or(&Value::Null);
    let access_token = non_empty_str(&auth["accessToken"])
        .or_else(|| non_empty_str(&auth["access_token"]))
        .ok_or("missing WorkBuddy accessToken")?
        .to_owned();
    if !valid_token(&access_token) {
        return Err("invalid WorkBuddy accessToken");
    }
    let refresh_token = non_empty_str(&auth["refreshToken"])
        .or_else(|| non_empty_str(&auth["refresh_token"]))
        .map(str::to_owned);
    if refresh_token.as_deref().is_some_and(|t| !valid_token(t)) {
        return Err("invalid WorkBuddy refreshToken");
    }
    let uid = non_empty_str(&account_obj["uid"]).map(str::to_owned);
    let email = non_empty_str(&account_obj["email"])
        .or_else(|| non_empty_str(&account_obj["nickname"]))
        .unwrap_or("")
        .to_owned();
    let nickname = non_empty_str(&account_obj["nickname"]).map(str::to_owned);
    let enterprise_id = non_empty_str(&account_obj["enterpriseId"])
        .or_else(|| non_empty_str(&account_obj["enterprise_id"]))
        .map(str::to_owned);
    let enterprise_name = non_empty_str(&account_obj["enterpriseName"])
        .or_else(|| non_empty_str(&account_obj["enterprise_name"]))
        .map(str::to_owned);
    let plan_type = non_empty_str(&account_obj["editionType"])
        .or_else(|| non_empty_str(&account_obj["planType"]))
        .map(str::to_owned);
    let domain = normalize_domain(non_empty_str(&auth["domain"]));
    let expires_at = auth["expiresAt"]
        .as_i64()
        .or_else(|| auth["expires_at"].as_i64())
        .map(normalize_unix_seconds)
        .or_else(|| {
            auth["expiresIn"]
                .as_i64()
                .map(|secs| chrono::Utc::now().timestamp().saturating_add(secs))
        });

    let key = stable_key(
        uid.as_deref(),
        enterprise_id.as_deref(),
        &email,
        &access_token,
    );
    let now = chrono::Utc::now().timestamp();
    let record = Record {
        id: format!("workbuddy_{key}"),
        email,
        uid,
        nickname,
        enterprise_id,
        enterprise_name,
        access_token,
        refresh_token,
        token_type: non_empty_str(&auth["tokenType"])
            .map(str::to_owned)
            .or_else(|| Some("Bearer".into())),
        expires_at,
        domain: Some(domain),
        plan_type,
        auth_raw: Some(session.clone()),
        token_updated_at: Some(now),
        token_generation: 0,
        requires_reauth: false,
        created_at: now,
        last_used: now,
        extra: Map::new(),
    };
    Ok(Account {
        key,
        enabled: true,
        models: Vec::new(),
        record,
    })
}

fn stable_key(
    uid: Option<&str>,
    enterprise_id: Option<&str>,
    email: &str,
    access_token: &str,
) -> String {
    let seed = if let Some(uid) = uid.filter(|u| !u.trim().is_empty()) {
        format!("{uid}\0{}", enterprise_id.unwrap_or(""))
    } else if !email.trim().is_empty() {
        format!("email:{}\0{}", email.trim(), enterprise_id.unwrap_or(""))
    } else {
        format!("tok:{access_token}")
    };
    let digest = format!("{:x}", Sha256::digest(seed.as_bytes()));
    digest[..32].to_string()
}

fn decode_account(value: Value) -> Result<Account, &'static str> {
    let Value::Object(obj) = value else {
        return Err("expected a WorkBuddy account object");
    };
    if obj.get("auth").is_some_and(Value::is_object)
        && obj["auth"].get("accessToken").or_else(|| obj["auth"].get("access_token")).is_some()
    {
        return account_from_session(&Value::Object(obj));
    }
    let mut record: Record = serde_json::from_value(Value::Object(obj))
        .map_err(|_| "invalid WorkBuddy account fields")?;
    record.access_token = record.access_token.trim().to_owned();
    if record.access_token.is_empty() {
        if let Some(tok) = record
            .auth_raw
            .as_ref()
            .and_then(|raw| non_empty_str(&raw["auth"]["accessToken"]).or_else(|| non_empty_str(&raw["auth"]["access_token"])))
        {
            record.access_token = tok.to_owned();
        }
    }
    record.refresh_token = record
        .refresh_token
        .take()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if !valid_token(&record.access_token)
        || record.refresh_token.as_deref().is_some_and(|t| !valid_token(t))
    {
        return Err("missing or invalid WorkBuddy OAuth tokens");
    }
    if let Some(exp) = record.expires_at {
        record.expires_at = Some(normalize_unix_seconds(exp));
    } else if let Some(exp) = record
        .auth_raw
        .as_ref()
        .and_then(|v| v.pointer("/auth/expiresAt"))
        .and_then(Value::as_i64)
    {
        record.expires_at = Some(normalize_unix_seconds(exp));
    }
    if record.uid.is_none() {
        record.uid = record
            .auth_raw
            .as_ref()
            .and_then(|v| non_empty_str(&v["account"]["uid"]))
            .map(str::to_owned);
    }
    if record.enterprise_id.is_none() {
        record.enterprise_id = record
            .auth_raw
            .as_ref()
            .and_then(|v| non_empty_str(&v["account"]["enterpriseId"]))
            .map(str::to_owned);
    }
    if record.domain.as_deref().is_none_or(|d| d.trim().is_empty()) {
        record.domain = Some(normalize_domain(
            record
                .auth_raw
                .as_ref()
                .and_then(|v| non_empty_str(&v["auth"]["domain"])),
        ));
    } else {
        record.domain = Some(normalize_domain(record.domain.as_deref()));
    }
    if record.email.trim().is_empty() {
        if let Some(nickname) = record.nickname.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            record.email = nickname.to_owned();
        } else if let Some(uid) = record.uid.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            record.email = uid.to_owned();
        }
    }
    let key = stable_key(
        record.uid.as_deref(),
        record.enterprise_id.as_deref(),
        &record.email,
        &record.access_token,
    );
    if record.id.trim().is_empty() {
        record.id = format!("workbuddy_{key}");
    }
    Ok(Account {
        key,
        enabled: true,
        models: Vec::new(),
        record,
    })
}

pub(super) fn parse(content: &str) -> Result<(Vec<Account>, Vec<String>), String> {
    if content.len() > MAX_IMPORT_BYTES {
        return Err("WorkBuddy import files may be up to 8 MiB".into());
    }
    let value: Value = serde_json::from_str(content.trim_start_matches('\u{feff}'))
        .map_err(|_| "Choose a valid WorkBuddy JSON export from Cockpit Tools or session JSON".to_string())?;
    let items = match value {
        Value::Array(items) => items,
        Value::Object(mut obj) => {
            if let Some(Value::Array(items)) = obj.remove("accounts") {
                items
            } else {
                vec![Value::Object(obj)]
            }
        }
        _ => return Err("Expected a WorkBuddy account object or a list of accounts".into()),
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

    #[test]
    fn parses_cockpit_tools_workbuddy_export_and_raw_session() {
        let content = json!([
            {
                "id": "workbuddy_ai_abc123",
                "email": "user1@example.com",
                "uid": "uid-1",
                "nickname": "User One",
                "enterprise_id": "ent-1",
                "access_token": "tok-1",
                "refresh_token": "rt-1",
                "expires_at": 1_800_000_000_000_i64,
                "domain": "www.workbuddy.ai"
            },
            {
                "auth": {
                    "accessToken": "tok-2",
                    "refreshToken": "rt-2",
                    "expiresAt": 1_800_000_500_000_i64,
                    "domain": "www.workbuddy.ai"
                },
                "account": {
                    "uid": "uid-2",
                    "email": "user2@example.com",
                    "enterpriseId": "ent-2",
                    "editionType": "pro"
                }
            },
            {
                "email": "missing-token@example.com"
            }
        ]);
        let (accounts, rejected) = parse(&content.to_string()).unwrap();
        assert_eq!(accounts.len(), 2);
        assert_eq!(rejected.len(), 1);
        assert_eq!(accounts[0].record.expires_at, Some(1_800_000_000));
        assert_eq!(accounts[0].record.effective_domain(), "www.workbuddy.ai");
        assert_eq!(accounts[1].record.plan_type.as_deref(), Some("pro"));
        assert_eq!(accounts[1].record.refresh_token.as_deref(), Some("rt-2"));
        assert_ne!(accounts[0].key, accounts[1].key);
    }

    #[test]
    fn untrusted_domain_falls_back_to_default() {
        assert_eq!(normalize_domain(Some("evil.example.com")), "www.workbuddy.ai");
        assert_eq!(normalize_domain(Some("https://www.workbuddy.ai/foo")), "www.workbuddy.ai");
        assert_eq!(normalize_domain(Some("www.codebuddy.ai")), "www.codebuddy.ai");
    }
}
