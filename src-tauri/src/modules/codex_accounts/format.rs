//! Codex account JSON compatibility with Cockpit Tools (CC BY-NC-SA 4.0).
//! Source: jlcodes99/cockpit-tools@0f25d63, codex_account_import.rs and models/codex.rs.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const MAX_IMPORT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ACCOUNTS: usize = 500;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Tokens {
    #[serde(alias = "idToken")]
    pub id_token: String,
    #[serde(alias = "accessToken")]
    pub access_token: String,
    #[serde(alias = "refreshToken", skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_id: Option<String>,
}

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
    auth_mode: String,
    pub account_id: Option<String>,
    pub user_id: Option<String>,
    pub plan_type: Option<String>,
    pub account_name: Option<String>,
    pub tokens: Tokens,
    pub token_updated_at: Option<i64>,
    pub token_generation: u64,
    pub requires_reauth: bool,
    created_at: i64,
    last_used: i64,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Default for Record {
    fn default() -> Self {
        let now = chrono::Utc::now().timestamp();
        Self {
            id: String::new(),
            email: String::new(),
            auth_mode: "oauth".into(),
            account_id: None,
            user_id: None,
            plan_type: None,
            account_name: None,
            tokens: Tokens::default(),
            token_updated_at: None,
            token_generation: 0,
            requires_reauth: false,
            created_at: now,
            last_used: now,
            extra: Map::new(),
        }
    }
}

pub(super) fn claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn workspace(claims: &Value) -> Option<&str> {
    let auth = claims.get("https://api.openai.com/auth")?;
    auth["chatgpt_account_id"].as_str().or_else(|| auth["account_id"].as_str())
}

fn user(claims: &Value) -> Option<&str> {
    claims.get("https://api.openai.com/auth")
        .and_then(|auth| auth["chatgpt_user_id"].as_str())
}

fn valid_token(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 * 1024
        && value.bytes().all(|b| b.is_ascii_graphic())
}

impl Record {
    pub(super) fn expires_at(&self) -> Option<i64> {
        claims(&self.tokens.access_token)?["exp"].as_i64()
    }

    fn token_time(&self) -> Option<i64> {
        claims(&self.tokens.access_token).and_then(|claims| claims["iat"].as_i64())
            .or(self.token_updated_at)
            .map(|time| if time > 20_000_000_000 { time / 1000 } else { time })
    }

    pub(super) fn can_replace(&self, old: &Self) -> bool {
        match (self.token_time(), old.token_time()) {
            (Some(new), Some(old)) if new != old => new > old,
            _ if self.tokens.access_token == old.tokens.access_token =>
                old.requires_reauth && !self.requires_reauth
                    && self.token_generation >= old.token_generation
                    && self.tokens.refresh_token != old.tokens.refresh_token,
            _ => self.token_generation >= old.token_generation || self.token_time().is_some(),
        }
    }

    pub(super) fn access_matches(&self, token: &str) -> bool {
        self.tokens.access_token == token
    }

    pub(super) fn accept_refresh(
        &mut self, access: String, id: Option<String>, refresh: Option<String>,
    ) -> Result<(), &'static str> {
        if !valid_token(&access)
            || id.as_deref().is_some_and(|token| !valid_token(token))
            || refresh.as_deref().is_some_and(|token| !valid_token(token))
        {
            return Err("OpenAI returned invalid Codex credentials");
        }
        if let Some(claims) = claims(&access) {
            if let Some(incoming) = workspace(&claims) {
                if self.account_id.as_deref().is_some_and(|saved| saved != incoming) {
                    return Err("OpenAI returned tokens for a different Codex workspace");
                }
                self.account_id = Some(incoming.into());
            }
            if user(&claims).zip(self.user_id.as_deref()).is_some_and(|(new, old)| new != old) {
                return Err("OpenAI returned tokens for a different Codex user");
            }
        }
        self.tokens.access_token = access;
        if let Some(id) = id { self.tokens.id_token = id; }
        if let Some(refresh) = refresh { self.tokens.refresh_token = Some(refresh); }
        self.token_generation = self.token_generation.saturating_add(1);
        self.token_updated_at = Some(chrono::Utc::now().timestamp());
        self.requires_reauth = false;
        Ok(())
    }
}

fn first_string<'a>(map: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| map.get(*key).and_then(Value::as_str)
        .map(str::trim).filter(|s| !s.is_empty()))
}

fn decode_account(value: Value) -> Result<Account, &'static str> {
    let Value::Object(mut raw) = value else { return Err("expected an account object"); };
    if let Some(mode) = first_string(&raw, &["auth_mode", "authMode"]) {
        if !matches!(mode.to_ascii_lowercase().as_str(), "oauth" | "chatgpt" | "chatgptauthtokens" | "chatgpt_auth_tokens") {
            return Err("expected a Codex OAuth account");
        }
    }
    // Cockpit export uses a nested token set. Its importer also accepts the
    // Codex auth.json and the flat token object used by older exports.
    if raw.get("tokens").is_none_or(Value::is_null) {
        let mut tokens = Map::new();
        for (field, alias) in [("access_token", "accessToken"), ("id_token", "idToken"), ("refresh_token", "refreshToken")] {
            if let Some(token) = first_string(&raw, &[field, alias]) {
                tokens.insert(field.into(), Value::String(token.into()));
            }
        }
        raw.insert("tokens".into(), Value::Object(tokens));
    }
    for field in ["access_token", "accessToken", "id_token", "idToken", "refresh_token", "refreshToken",
        "authMode", "OPENAI_API_KEY", "openai_api_key"] {
        raw.remove(field);
    }
    // The Manager brokers only the exported user OAuth session.
    raw.remove("agent_identity");
    raw.remove("agentIdentity");
    raw.remove("egress_proxy_url");
    let mut record: Record = serde_json::from_value(Value::Object(raw))
        .map_err(|_| "invalid Cockpit account fields")?;
    record.auth_mode = "oauth".into();
    record.tokens.access_token = record.tokens.access_token.trim().to_owned();
    record.tokens.id_token = record.tokens.id_token.trim().to_owned();
    record.tokens.refresh_token = record.tokens.refresh_token.take()
        .map(|token| token.trim().to_owned()).filter(|token| !token.is_empty());
    if !valid_token(&record.tokens.access_token)
        || (!record.tokens.id_token.is_empty() && !valid_token(&record.tokens.id_token))
        || record.tokens.refresh_token.as_deref().is_some_and(|token| !valid_token(token))
    {
        return Err("missing or invalid Codex OAuth tokens");
    }
    let access_claims = claims(&record.tokens.access_token).unwrap_or_default();
    let identity_claims = claims(&record.tokens.id_token).unwrap_or_default();
    record.account_id = workspace(&access_claims).map(str::to_owned)
        .or(record.account_id.take()).or_else(|| record.tokens.account_id.take())
        .or_else(|| workspace(&identity_claims).map(str::to_owned))
        .filter(|id| !id.is_empty());
    if record.account_id.as_deref().is_some_and(|id| id.len() > 256 || !valid_token(id)) {
        return Err("invalid Codex workspace ID");
    }
    record.user_id = user(&access_claims).map(str::to_owned).or(record.user_id.take());
    if record.email.trim().is_empty() {
        record.email = identity_claims["email"].as_str()
            .or_else(|| access_claims.pointer("/https:~1~1api.openai.com~1profile/email").and_then(Value::as_str))
            .unwrap_or_default().to_owned();
    }
    if record.plan_type.is_none() {
        record.plan_type = access_claims.get("https://api.openai.com/auth")
            .and_then(|auth| auth["chatgpt_plan_type"].as_str()).map(str::to_owned);
    }
    let owner = record.user_id.as_deref().or_else(|| identity_claims["sub"].as_str())
        .unwrap_or_else(|| if record.email.is_empty() { &record.id } else { &record.email });
    let key = if owner.is_empty() && record.account_id.is_none() {
        format!("{:x}", Sha256::digest(record.tokens.access_token.as_bytes()))
    } else {
        format!("{:x}", Sha256::digest(format!("{owner}\0{}", record.account_id.as_deref().unwrap_or(""))))
    };
    let key = key[..32].to_string();
    if record.id.is_empty() { record.id = format!("codex_{key}"); }
    Ok(Account { key, enabled: true, models: Vec::new(), record })
}

pub(super) fn parse(content: &str) -> Result<(Vec<Account>, Vec<String>), String> {
    if content.len() > MAX_IMPORT_BYTES {
        return Err("Codex import files may be up to 8 MiB".into());
    }
    let value: Value = serde_json::from_str(content.trim_start_matches('\u{feff}'))
        .map_err(|_| "Choose a valid JSON export from Cockpit Tools".to_string())?;
    let items = match value {
        Value::Array(items) => items,
        Value::Object(mut obj) => {
            if let Some(Value::Array(items)) = obj.remove("accounts") {
                items
            } else {
                vec![Value::Object(obj)]
            }
        }
        _ => return Err("Expected a Cockpit Codex account or a list of accounts".into()),
    };
    if items.is_empty() || items.len() > MAX_ACCOUNTS {
        return Err("The export must contain between 1 and 500 accounts".into());
    }
    let mut valid = Vec::new();
    let mut failures = Vec::new();
    for (index, value) in items.into_iter().enumerate() {
        match decode_account(value) {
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

    fn token(iat: u64, workspace_id: &str) -> String {
        let claims = json!({"iat":iat,"exp":iat+3600,
            "https://api.openai.com/auth":{"chatgpt_user_id":"user","chatgpt_account_id":workspace_id}});
        format!("head.{}.signature", URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    #[test]
    fn cockpit_round_trip_keeps_workspace_and_tokens_and_skips_api_keys() {
        let content = json!([
            {"id":"copied","email":"same@example.test","auth_mode":"oauth","quota":{"weekly_percentage":88},
                "tokens":{"access_token":token(200,"team-a"),"id_token":"","refresh_token":"renew-a"}},
            {"email":"same@example.test","auth_mode":"chatgpt","tokens":{"account_id":"team-b","access_token":token(200,"team-b")}},
            {"auth_mode":"apikey","OPENAI_API_KEY":"fixture-key"}
        ]);
        let (accounts, rejected) = parse(&content.to_string()).unwrap();
        assert_eq!(accounts.len(), 2);
        assert_eq!(rejected.len(), 1);
        assert_ne!(accounts[0].key, accounts[1].key);
        let reexported = serde_json::to_value(&accounts[0].record).unwrap();
        assert_eq!(reexported["tokens"]["refresh_token"], "renew-a");
        assert_eq!(reexported["quota"]["weekly_percentage"], 88);
        assert_eq!(reexported["account_id"], "team-a");
        assert_eq!(parse(&reexported.to_string()).unwrap().0[0].key, accounts[0].key);
    }

    #[test]
    fn an_older_cockpit_export_cannot_replace_rotated_credentials() {
        let initial = |iat| json!({"tokens":{"access_token":token(iat,"team-a"),"refresh_token":format!("rt-{iat}")}});
        let old = decode_account(initial(100)).unwrap();
        let mut current = decode_account(initial(200)).unwrap();
        assert!(!old.record.can_replace(&current.record));
        assert!(current.record.accept_refresh(token(300,"another-team"), None, None).is_err());
        current.record.accept_refresh(token(300,"team-a"), None, Some("new-rt".into())).unwrap();
        assert!(!decode_account(initial(200)).unwrap().record.can_replace(&current.record));
        assert!(decode_account(initial(400)).unwrap().record.can_replace(&current.record));
    }

    #[test]
    fn wrapped_accounts_object_is_accepted() {
        let content = json!({
            "accounts": [
                {"email":"a@example.test","auth_mode":"oauth","tokens":{"access_token":token(200,"ws-1"),"id_token":""}}
            ]
        });
        let (accounts, rejected) = parse(&content.to_string()).unwrap();
        assert_eq!(accounts.len(), 1);
        assert!(rejected.is_empty());
        assert_eq!(accounts[0].record.account_id.as_deref(), Some("ws-1"));
    }
}
