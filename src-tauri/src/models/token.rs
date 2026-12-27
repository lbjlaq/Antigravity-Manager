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

    /// Return the account's authoritative Unified (`884354919052`) grant for
    /// native `slottedTokenStorage` Slot 1 (`gemini:antigravity-unified` and
    /// `~/.gemini/jetski-standalone-oauth-token-unified`).
    ///
    /// Non-negotiable invariant (Ref #4431):
    /// NEVER fall back to a legacy `1071006060591` grant here. Writing a `107`
    /// refresh token into Slot 1 causes Antigravity 2.40+ / `agy` to refresh it
    /// with the `884` client ID and fail with `unauthorized_client`.
    pub(crate) fn select_unified_channel(&self) -> Option<(&str, ChannelToken)> {
        if crate::modules::credential_contract::is_unified_oauth_key(self.key())
            && !self.refresh_token.trim().is_empty()
        {
            return Some((self.key(), self.snapshot()));
        }
        self.unified_channel().map(|(key, ch)| (key, ch.clone()))
    }

    /// Normalize a consumer-track account (`project_id == "aicode-consumers"`) that was
    /// misclassified as `antigravity_gcp` / `is_gcp_tos = true` during unbound `884` discovery.
    ///
    /// Preserves explicit GCP projects, custom OAuth clients, and independent channel grants.
    /// Returns `true` if any field was updated.
    pub fn normalize_consumer_unified_client(&mut self) -> bool {
        let is_consumer = self
            .project_id
            .as_deref()
            .is_some_and(|p| p.trim() == "aicode-consumers");
        if !is_consumer {
            return false;
        }
        let mut changed = false;
        if self.oauth_client_key.as_deref() == Some("antigravity_gcp") {
            self.oauth_client_key = Some("antigravity_unified".to_string());
            changed = true;
        }
        if self.is_gcp_tos && self.oauth_client_key.as_deref() == Some("antigravity_unified") {
            self.is_gcp_tos = false;
            changed = true;
        }
        if let Some(ref mut channels) = self.channel_tokens {
            let move_gcp_slot = channels
                .get("antigravity_gcp")
                .is_some_and(|c| c.refresh_token == self.refresh_token);
            if move_gcp_slot {
                if let Some(mut slot) = channels.remove("antigravity_gcp") {
                    slot.is_gcp_tos = false;
                    channels
                        .entry("antigravity_unified".to_string())
                        .or_insert(slot);
                    changed = true;
                }
            }
            if let Some(unified_slot) = channels.get_mut("antigravity_unified") {
                if unified_slot.is_gcp_tos && unified_slot.refresh_token == self.refresh_token {
                    unified_slot.is_gcp_tos = false;
                    changed = true;
                }
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_consumer_unified_client_heals_misclassified_884_and_preserves_other_grants() {
        let mut consumer = TokenData::new(
            "at".into(),
            "rt-unified".into(),
            3600,
            Some("unified@example.invalid".into()),
            Some("aicode-consumers".into()),
            None,
            true,
            None,
        )
        .with_oauth_client_key(Some("antigravity_gcp".into()));
        let legacy = TokenData::new(
            "at-legacy".into(),
            "rt-legacy".into(),
            3600,
            Some("unified@example.invalid".into()),
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some("antigravity_enterprise".into()));
        consumer.merge_authorization(&legacy);

        assert!(consumer.normalize_consumer_unified_client());
        assert_eq!(
            consumer.oauth_client_key.as_deref(),
            Some("antigravity_unified")
        );
        assert!(!consumer.is_gcp_tos);
        let channels = consumer.channel_tokens.as_ref().unwrap();
        assert!(!channels.contains_key("antigravity_gcp"));
        assert!(!channels["antigravity_unified"].is_gcp_tos);
        assert_eq!(
            channels["antigravity_enterprise"].refresh_token,
            "rt-legacy"
        );
        // Second pass is idempotent.
        assert!(!consumer.normalize_consumer_unified_client());

        // Explicit GCP enterprise projects stay untouched.
        let mut corp = TokenData::new(
            "at".into(),
            "rt-gcp".into(),
            3600,
            Some("corp@example.invalid".into()),
            Some("my-corp-gcp-project".into()),
            None,
            true,
            None,
        )
        .with_oauth_client_key(Some("antigravity_gcp".into()));
        assert!(!corp.normalize_consumer_unified_client());
        assert_eq!(corp.oauth_client_key.as_deref(), Some("antigravity_gcp"));
        assert!(corp.is_gcp_tos);

        // Custom OAuth clients stay untouched even on aicode-consumers.
        let mut custom = TokenData::new(
            "at".into(),
            "rt-custom".into(),
            3600,
            Some("custom@example.invalid".into()),
            Some("aicode-consumers".into()),
            None,
            true,
            None,
        )
        .with_oauth_client_key(Some("custom_corp_oauth".into()));
        assert!(!custom.normalize_consumer_unified_client());
        assert_eq!(
            custom.oauth_client_key.as_deref(),
            Some("custom_corp_oauth")
        );
        assert!(custom.is_gcp_tos);
    }

    #[test]
    fn select_unified_channel_never_returns_legacy_107_grant() {
        let legacy_only = TokenData::new(
            "at-107".into(),
            "rt-107".into(),
            3600,
            Some("legacy@example.invalid".into()),
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some("antigravity_enterprise".into()));
        assert!(legacy_only.select_unified_channel().is_none());

        let implicit_legacy = TokenData::new(
            "at-default".into(),
            "rt-default".into(),
            3600,
            None,
            None,
            None,
            false,
            None,
        );
        assert!(implicit_legacy.select_unified_channel().is_none());

        let primary_unified = TokenData::new(
            "at-884".into(),
            "rt-884".into(),
            3600,
            None,
            None,
            None,
            false,
            Some("id-884".into()),
        )
        .with_oauth_client_key(Some("antigravity_unified".into()));
        let (k, ch) = primary_unified.select_unified_channel().unwrap();
        assert_eq!(k, "antigravity_unified");
        assert_eq!(ch.refresh_token, "rt-884");
        assert_eq!(ch.id_token.as_deref(), Some("id-884"));

        let primary_gcp = TokenData::new(
            "at-gcp".into(),
            "rt-gcp".into(),
            3600,
            None,
            Some("corp-project".into()),
            None,
            true,
            None,
        )
        .with_oauth_client_key(Some("antigravity_gcp".into()));
        let (k, ch) = primary_gcp.select_unified_channel().unwrap();
        assert_eq!(k, "antigravity_gcp");
        assert!(ch.is_gcp_tos);

        let mut dual = legacy_only.clone();
        dual.merge_authorization(&primary_unified);
        let (k, ch) = dual.select_unified_channel().unwrap();
        assert_eq!(k, "antigravity_unified");
        assert_eq!(ch.refresh_token, "rt-884");
    }
}
