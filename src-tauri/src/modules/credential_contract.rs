//! Shared contract for account track headers, OAuth channel keys, and platform
//! keyring encoding/collection rules.
//!
//! Centralizing these pure rules avoids drift between the quota/probe path,
//! proxy egress path, and platform keyring read/write paths (#4357, #4364).

/// Canonical project ID assigned to consumer Google AI accounts.
pub const CONSUMER_PROJECT_ID: &str = "aicode-consumers";

/// HTTP header selecting the upstream account track.
pub const ACCOUNT_TRACK_HEADER: &str = "X-Aicode-Account-Track";

/// Lowercase header name for `http::HeaderName::from_static`.
pub const ACCOUNT_TRACK_HEADER_LOWER: &str = "x-aicode-account-track";

/// Header value for consumer-track accounts (`aicode-consumers`).
pub const ACCOUNT_TRACK_CONSUMER: &str = "consumer";

/// Prefix used by Go/macOS keyring entries wrapping UTF-8 JSON payloads.
pub const GO_KEYRING_BASE64_PREFIX: &str = "go-keyring-base64:";

/// Secret Service collection path required by `agy` CLI on Linux GNOME Keyring.
pub const LINUX_LOGIN_COLLECTION: &str = "/org/freedesktop/secrets/collection/login";

/// System keyring service/account names shared by Antigravity 2.40+, Antigravity IDE (`agy --hub`),
/// and `agy` CLI via native `slottedTokenStorage` (Slot 0 = legacy `107`, Slot 1 = Unified `884`).
pub const KEYRING_SERVICE: &str = "gemini";
pub const LEGACY_KEYRING_ACCOUNT: &str = "antigravity";
pub const UNIFIED_KEYRING_ACCOUNT: &str = "antigravity-unified";

/// Files under `~/.gemini/` controlling native `slottedTokenStorage` slot selection and fallback.
pub const UNIFIED_SESSION_MARKER: &str = "antigravity-unified-session";
pub const STANDALONE_TOKEN_FILE: &str = "jetski-standalone-oauth-token";
pub const UNIFIED_STANDALONE_TOKEN_FILE: &str = "jetski-standalone-oauth-token-unified";

/// Go `os.UserConfigDir()` scope file written by `language_server` / `agy`.
pub const CREDENTIAL_USER_SCOPE_FILE: &str = "credential-user-scope";

/// Returns `true` when an OAuth client key belongs to the `884354919052` Unified/GCP client
/// used by native `slottedTokenStorage` Slot 1.
pub fn is_unified_oauth_key(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "antigravity_unified" | "antigravity_gcp"
    )
}

/// Returns deduplicated candidate paths for `credential-user-scope`.
///
/// Native `language_server` / `agy` use Go's `os.UserConfigDir() + "antigravity/credential-user-scope"`
/// (lowercase `antigravity` on case-sensitive macOS APFS and `$XDG_CONFIG_HOME` / `~/.config` on Linux).
/// Both `antigravity` and `Antigravity` variants across `config_dir` and `data_dir` are checked.
pub fn credential_user_scope_candidates(
    config_dir: Option<&std::path::Path>,
    data_dir: Option<&std::path::Path>,
) -> Vec<std::path::PathBuf> {
    let mut candidates = Vec::new();
    for base in [config_dir, data_dir].into_iter().flatten() {
        for app_dir in ["antigravity", "Antigravity"] {
            let path = base.join(app_dir).join(CREDENTIAL_USER_SCOPE_FILE);
            if !candidates.contains(&path) {
                candidates.push(path);
            }
        }
    }
    candidates
}

/// Returns `true` when `project_id` represents the consumer account track.
pub fn is_consumer_project(project_id: Option<&str>) -> bool {
    project_id == Some(CONSUMER_PROJECT_ID)
}

/// Returns `true` for consumer Google accounts (Gmail/Googlemail or blank/unknown).
pub fn is_consumer_email(email: &str) -> bool {
    let normalized = email.trim().to_ascii_lowercase();
    normalized.is_empty()
        || normalized.ends_with("@gmail.com")
        || normalized.ends_with("@googlemail.com")
}

/// Returns the consumer fallback project ID for consumer accounts, and `None`
/// for enterprise/Workspace accounts that must resolve their own project.
pub fn fallback_project_id_for_email(email: Option<&str>) -> Option<&'static str> {
    let is_consumer = match email {
        Some(email) => is_consumer_email(email),
        None => true,
    };
    is_consumer.then_some(CONSUMER_PROJECT_ID)
}

/// Returns the required `X-Aicode-Account-Track` header value for a project ID,
/// or `None` when the header must be omitted (e.g., enterprise/GCP accounts).
pub fn account_track_header_value(project_id: Option<&str>) -> Option<&'static str> {
    if is_consumer_project(project_id) {
        Some(ACCOUNT_TRACK_CONSUMER)
    } else {
        None
    }
}

/// Returns `true` when `project_id` is a custom/enterprise GCP project that
/// should be forwarded as `x-goog-user-project` on content requests.
pub fn is_custom_gcp_project(project_id: Option<&str>) -> bool {
    matches!(
        project_id,
        Some(p)
            if !p.is_empty()
                && p != CONSUMER_PROJECT_ID
                && p != "test-project"
                && p != "project-id"
    )
}

/// Encodes a JSON credential payload for platform keyring storage.
///
/// macOS wraps payloads in `go-keyring-base64:<std-b64>`; Windows and Linux
/// store raw UTF-8 JSON.
pub fn encode_keyring_payload(json: &str, use_go_keyring_wrapper: bool) -> String {
    if use_go_keyring_wrapper {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        format!("{GO_KEYRING_BASE64_PREFIX}{}", STANDARD.encode(json))
    } else {
        json.to_owned()
    }
}

/// Decodes a platform keyring payload, stripping `go-keyring-base64:` when
/// present (including historical wrapped entries read on non-macOS hosts).
/// Returns `(decoded_utf8_json, was_wrapped)`.
pub fn decode_keyring_payload(raw: &str) -> Result<(String, bool), String> {
    let trimmed = raw.trim();
    if let Some(encoded) = trimmed.strip_prefix(GO_KEYRING_BASE64_PREFIX) {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let bytes = STANDARD
            .decode(encoded.trim())
            .map_err(|e| format!("Failed to decode keyring base64: {e}"))?;
        let text = String::from_utf8(bytes)
            .map_err(|e| format!("Keyring payload is not valid UTF-8: {e}"))?;
        Ok((text, true))
    } else {
        Ok((trimmed.to_owned(), false))
    }
}

/// Builds `secret-tool store` arguments for either the `login` collection or
/// the default collection.
pub fn linux_secret_tool_store_args(
    collection: Option<&str>,
    login_label: &str,
    default_label: &str,
    attributes: &[&str],
) -> Vec<String> {
    let mut args = vec!["store".to_string()];
    if let Some(col) = collection {
        args.push(format!("--collection={col}"));
        args.push(format!("--label={login_label}"));
    } else {
        args.push(format!("--label={default_label}"));
    }
    args.extend(attributes.iter().map(|s| (*s).to_string()));
    args
}

/// Builds `secret-tool lookup` arguments.
///
/// `libsecret-tools`'s `secret-tool lookup` does not accept `-c`/`--collection`
/// (only `store` and `lock` support it); passing it fails with exit code 2
/// ("Unknown option").
pub fn linux_secret_tool_lookup_args(attributes: &[&str]) -> Vec<String> {
    let mut args = vec!["lookup".to_string()];
    args.extend(attributes.iter().map(|s| (*s).to_string()));
    args
}

/// Builds `secret-tool clear` arguments for removing a keyring slot entry.
pub fn linux_secret_tool_clear_args(attributes: &[&str]) -> Vec<String> {
    let mut args = vec!["clear".to_string()];
    args.extend(attributes.iter().map(|s| (*s).to_string()));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_header_matches_consumer_and_excludes_gcp() {
        assert!(is_consumer_project(Some("aicode-consumers")));
        assert!(!is_consumer_project(Some("my-gcp-project")));
        assert!(!is_consumer_project(None));

        assert_eq!(
            account_track_header_value(Some("aicode-consumers")),
            Some("consumer")
        );
        assert_eq!(account_track_header_value(Some("my-gcp-project")), None);
        assert_eq!(account_track_header_value(None), None);
    }

    #[test]
    fn fallback_project_only_applies_to_consumer_accounts() {
        assert_eq!(
            fallback_project_id_for_email(Some("alice@gmail.com")),
            Some(CONSUMER_PROJECT_ID)
        );
        assert_eq!(
            fallback_project_id_for_email(Some(" Alice@GoogleMail.com ")),
            Some(CONSUMER_PROJECT_ID)
        );
        assert_eq!(
            fallback_project_id_for_email(Some("")),
            Some(CONSUMER_PROJECT_ID)
        );
        assert_eq!(
            fallback_project_id_for_email(None),
            Some(CONSUMER_PROJECT_ID)
        );
        assert_eq!(
            fallback_project_id_for_email(Some("dev@corp.example")),
            None
        );
    }

    #[test]
    fn custom_gcp_project_filters_placeholders_and_consumer() {
        assert!(!is_custom_gcp_project(None));
        assert!(!is_custom_gcp_project(Some("")));
        assert!(!is_custom_gcp_project(Some("aicode-consumers")));
        assert!(!is_custom_gcp_project(Some("test-project")));
        assert!(!is_custom_gcp_project(Some("project-id")));
        assert!(is_custom_gcp_project(Some("acme-prod-123")));
    }

    #[test]
    fn keyring_payload_roundtrip_handles_wrapped_and_raw() {
        let json = r#"{"token":{"access_token":"abc"}}"#;
        let wrapped = encode_keyring_payload(json, true);
        assert!(wrapped.starts_with(GO_KEYRING_BASE64_PREFIX));
        let (decoded, was_wrapped) = decode_keyring_payload(&wrapped).unwrap();
        assert!(was_wrapped);
        assert_eq!(decoded, json);

        let raw = encode_keyring_payload(json, false);
        assert_eq!(raw, json);
        let (decoded_raw, was_wrapped_raw) = decode_keyring_payload(&raw).unwrap();
        assert!(!was_wrapped_raw);
        assert_eq!(decoded_raw, json);

        let err = decode_keyring_payload("go-keyring-base64:!!!invalid!!!").unwrap_err();
        assert!(err.contains("base64"));
    }

    #[test]
    fn linux_secret_tool_args_target_login_or_default() {
        let attrs = ["service", "gemini", "username", "antigravity-unified"];
        let store_login = linux_secret_tool_store_args(
            Some(LINUX_LOGIN_COLLECTION),
            "Password for 'antigravity-unified' on 'gemini'",
            "Antigravity Unified",
            &attrs,
        );
        assert_eq!(store_login[0], "store");
        assert!(store_login.contains(&format!("--collection={LINUX_LOGIN_COLLECTION}")));
        assert!(store_login
            .contains(&"--label=Password for 'antigravity-unified' on 'gemini'".to_string()));
        assert_eq!(&store_login[store_login.len() - 4..], &attrs);

        let store_default = linux_secret_tool_store_args(
            None,
            "Password for 'antigravity-unified' on 'gemini'",
            "Antigravity Unified",
            &attrs,
        );
        assert!(!store_default.iter().any(|a| a.starts_with("--collection=")));
        assert!(store_default.contains(&"--label=Antigravity Unified".to_string()));

        let lookup = linux_secret_tool_lookup_args(&attrs);
        assert_eq!(lookup[0], "lookup");
        assert!(!lookup.iter().any(|a| a.starts_with("--collection")));
        assert_eq!(&lookup[1..], &attrs);

        let clear = linux_secret_tool_clear_args(&attrs);
        assert_eq!(clear[0], "clear");
        assert!(!clear.iter().any(|a| a.starts_with("--collection")));
        assert_eq!(&clear[1..], &attrs);
    }

    #[test]
    fn unified_oauth_key_and_scope_candidates_cover_case_and_xdg_dirs() {
        assert!(is_unified_oauth_key("antigravity_unified"));
        assert!(is_unified_oauth_key(" ANTIGRAVITY_GCP "));
        assert!(!is_unified_oauth_key("antigravity_enterprise"));
        assert!(!is_unified_oauth_key("antigravity"));
        assert!(!is_unified_oauth_key(""));

        let cfg = std::path::Path::new("/tmp/cfg");
        let data = std::path::Path::new("/tmp/data");
        assert_eq!(
            credential_user_scope_candidates(Some(cfg), Some(data)),
            vec![
                cfg.join("antigravity").join(CREDENTIAL_USER_SCOPE_FILE),
                cfg.join("Antigravity").join(CREDENTIAL_USER_SCOPE_FILE),
                data.join("antigravity").join(CREDENTIAL_USER_SCOPE_FILE),
                data.join("Antigravity").join(CREDENTIAL_USER_SCOPE_FILE),
            ]
        );
        // Deduplicate when config_dir == data_dir (e.g. macOS & Windows)
        assert_eq!(
            credential_user_scope_candidates(Some(cfg), Some(cfg)).len(),
            2
        );
    }
}
