use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn default_is_gcp_tos() -> bool {
    false
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokenData {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub expiry_timestamp: i64,
    pub token_type: String,
    pub email: Option<String>,
    /// Google Cloud 项目ID，用于 API 请求标识
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// OAuth client key used to obtain/refresh this token
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>, // 新增：Antigravity sessionId
    #[serde(default = "default_is_gcp_tos")]
    pub is_gcp_tos: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_tokens: Option<BTreeMap<String, ChannelToken>>,
}

impl TokenData {
    pub fn new(
        access_token: String,
        refresh_token: String,
        expires_in: i64,
        email: Option<String>,
        project_id: Option<String>,
        session_id: Option<String>,
        is_gcp_tos: bool,
        id_token: Option<String>,
    ) -> Self {
        let expiry_timestamp = chrono::Utc::now().timestamp() + expires_in;
        Self {
            access_token,
            refresh_token,
            expires_in,
            expiry_timestamp,
            token_type: "Bearer".to_string(),
            email,
            project_id,
            oauth_client_key: None,
            session_id,
            is_gcp_tos,
            id_token,
            channel_tokens: None,
        }
    }

    pub fn with_oauth_client_key(mut self, oauth_client_key: Option<String>) -> Self {
        self.oauth_client_key = oauth_client_key;
        self
    }
}

// AM stores a non-recursive snapshot per OAuth key. Project and session belong
// to the account and must never be copied into a different channel.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelToken {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub expiry_timestamp: i64,
    pub token_type: String,
    pub is_gcp_tos: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

impl ChannelToken {
    pub fn same_grant(&self, other: &Self) -> bool {
        !self.refresh_token.trim().is_empty() && self.refresh_token == other.refresh_token
    }

    pub fn copy_credentials(&mut self, src: &Self) {
        self.access_token.clone_from(&src.access_token);
        self.refresh_token.clone_from(&src.refresh_token);
        self.expires_in = src.expires_in;
        self.expiry_timestamp = src.expiry_timestamp;
        self.token_type.clone_from(&src.token_type);
        self.id_token.clone_from(&src.id_token);
    }
}

impl TokenData {
    pub fn key(&self) -> &str {
        self.oauth_client_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
            .unwrap_or("antigravity")
    }

    pub fn snapshot(&self) -> ChannelToken {
        ChannelToken {
            access_token: self.access_token.clone(),
            refresh_token: self.refresh_token.clone(),
            expires_in: self.expires_in,
            expiry_timestamp: self.expiry_timestamp,
            token_type: self.token_type.clone(),
            is_gcp_tos: self.is_gcp_tos,
            id_token: self.id_token.clone(),
            ..Default::default()
        }
    }

    pub fn set_primary(&mut self, value: &ChannelToken) {
        self.access_token.clone_from(&value.access_token);
        self.refresh_token.clone_from(&value.refresh_token);
        self.expires_in = value.expires_in;
        self.expiry_timestamp = value.expiry_timestamp;
        self.token_type.clone_from(&value.token_type);
        self.id_token.clone_from(&value.id_token);
    }

    pub fn matches_refresh_token(&self, rt: &str) -> bool {
        !rt.trim().is_empty()
            && (self.refresh_token == rt
                || self
                    .channel_tokens
                    .iter()
                    .flat_map(|m| m.values())
                    .any(|c| c.refresh_token == rt))
    }

    pub fn has_independent_channel(&self) -> bool {
        self.channel_tokens
            .iter()
            .flat_map(|m| m.values())
            .any(|c| !c.refresh_token.trim().is_empty() && c.refresh_token != self.refresh_token)
    }

    pub fn merge_authorization(&mut self, previous: &Self) {
        if self.channel_tokens.is_none()
            && previous.channel_tokens.is_none()
            && self.oauth_client_key == previous.oauth_client_key
        {
            return;
        }
        let mut channels = previous.channel_tokens.clone().unwrap_or_default();
        channels
            .entry(previous.key().to_owned())
            .or_insert_with(|| previous.snapshot());
        if let Some(incoming) = self.channel_tokens.take() {
            channels.extend(incoming);
        }
        let primary = self.snapshot();
        let slot = channels.entry(self.key().to_owned()).or_default();
        slot.copy_credentials(&primary);
        slot.is_gcp_tos = primary.is_gcp_tos;
        self.channel_tokens = Some(channels);
    }

    /// A switch only projects a personal grant into the transient client view.
    /// Never replace a user-selected GCP project or a custom OAuth client.
    pub(crate) fn classic_channel(&self, modern: bool) -> Option<(&str, &ChannelToken)> {
        let legacy = [
            "antigravity",
            "antigravity_enterprise",
            "antigravity_personal",
        ];
        if self.is_gcp_tos || (!legacy.contains(&self.key()) && self.key() != "antigravity_unified")
        {
            return None;
        }
        if modern {
            return self.unified_channel();
        }
        if legacy.contains(&self.key()) {
            return None;
        }
        let channels = self.channel_tokens.as_ref()?;
        legacy.into_iter().find_map(|key| {
            channels
                .get(key)
                .filter(|c| !c.is_gcp_tos && !c.refresh_token.trim().is_empty())
                .map(|c| (key, c))
        })
    }

    pub fn unified_channel(&self) -> Option<(&str, &ChannelToken)> {
        let keys = ["antigravity_unified", "antigravity_gcp"];
        if keys.contains(&self.key()) {
            return None;
        }
        let channels = self.channel_tokens.as_ref()?;
        keys.into_iter().find_map(|key| {
            channels
                .get(key)
                .filter(|c| !c.refresh_token.is_empty())
                .map(|c| (key, c))
        })
    }
}
