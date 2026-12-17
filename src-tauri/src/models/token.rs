use serde::{Deserialize, Serialize};

/// OAuth scope that Antigravity 2.39+ requires on personal accounts.
/// Without it the IDE signs the account out right after start, and a refresh
/// token cannot gain the scope later: the account needs a new Google consent.
pub const AICODE_SCOPE: &str = "https://www.googleapis.com/auth/aicode";

/// Scope of the Antigravity 2.40+ Unified Google Session OAuth client. Those sessions
/// are not signed out by the aicode check, so tokens carrying it are never flagged.
pub const UNIFIED_SESSION_SCOPE: &str = "https://www.googleapis.com/auth/flexible-api";

fn default_is_gcp_tos() -> bool {
    false
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// Space-separated scopes Google reports for this token (token response or tokeninfo).
    /// `None` means not checked yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_scope: Option<String>,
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
            granted_scope: None,
        }
    }

    pub fn with_oauth_client_key(mut self, oauth_client_key: Option<String>) -> Self {
        self.oauth_client_key = oauth_client_key;
        self
    }

    pub fn with_granted_scope(mut self, granted_scope: Option<String>) -> Self {
        self.granted_scope = granted_scope.filter(|s| !s.trim().is_empty());
        self
    }

    /// `Some(true/false)` once the granted scopes are known, `None` before that.
    pub fn has_aicode_scope(&self) -> Option<bool> {
        self.granted_scope
            .as_deref()
            .map(|scopes| scopes.split_whitespace().any(|s| s == AICODE_SCOPE))
    }

    /// Personal account whose token is known to lack the aicode scope.
    /// Antigravity 2.39+ signs such accounts out; they need a new Google authorization.
    /// GCP / enterprise tokens and Unified Google Session tokens are not affected.
    pub fn needs_aicode_reauth(&self) -> bool {
        let unified = self.granted_scope.as_deref().is_some_and(|scopes| {
            scopes
                .split_whitespace()
                .any(|s| s == UNIFIED_SESSION_SCOPE)
        });
        !self.is_gcp_tos
            && !unified
            && !crate::modules::oauth::is_gcp_enterprise_client(self.oauth_client_key.as_deref())
            && self.has_aicode_scope() == Some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(scope: Option<&str>) -> TokenData {
        TokenData::new("a".into(), "r".into(), 3600, None, None, None, false, None)
            .with_granted_scope(scope.map(str::to_string))
    }

    #[test]
    fn aicode_scope_detection() {
        assert_eq!(token(None).has_aicode_scope(), None);
        assert_eq!(token(Some("  ")).has_aicode_scope(), None);
        assert_eq!(
            token(Some(
                "openid https://www.googleapis.com/auth/cloud-platform"
            ))
            .has_aicode_scope(),
            Some(false)
        );
        assert_eq!(
            token(Some("openid https://www.googleapis.com/auth/aicode")).has_aicode_scope(),
            Some(true)
        );
        // A scope that merely starts with the aicode URL must not count.
        assert_eq!(
            token(Some("https://www.googleapis.com/auth/aicode.readonly")).has_aicode_scope(),
            Some(false)
        );
    }

    #[test]
    fn reauth_flag_only_for_known_missing_scope_on_personal_accounts() {
        let missing = Some("openid https://www.googleapis.com/auth/cloud-platform");
        assert!(token(missing).needs_aicode_reauth());
        assert!(!token(None).needs_aicode_reauth());
        assert!(!token(Some(AICODE_SCOPE)).needs_aicode_reauth());

        let mut gcp = token(missing);
        gcp.is_gcp_tos = true;
        assert!(!gcp.needs_aicode_reauth());

        let enterprise = token(missing).with_oauth_client_key(Some("antigravity_gcp".into()));
        assert!(!enterprise.needs_aicode_reauth());

        let unified = token(Some("openid https://www.googleapis.com/auth/flexible-api"));
        assert!(!unified.needs_aicode_reauth());
    }

    #[test]
    fn granted_scope_is_optional_in_saved_json() {
        let json = r#"{"access_token":"a","refresh_token":"r","expires_in":1,"expiry_timestamp":1,"token_type":"Bearer","email":null}"#;
        let t: TokenData = serde_json::from_str(json).unwrap();
        assert_eq!(t.granted_scope, None);
        let out = serde_json::to_string(&t).unwrap();
        assert!(!out.contains("granted_scope"));
    }
}
