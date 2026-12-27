use super::SwitchEngine;
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UnifiedVariant {
    Consumer,
    Gcp,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ResolvedChannelSlice<'a> {
    pub access_token: &'a str,
    pub refresh_token: &'a str,
    pub expiry_timestamp: Option<i64>,
    pub id_token: Option<&'a str>,
    pub unified_variant: Option<UnifiedVariant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ActiveSlot {
    Unified,
    Legacy,
}

pub(super) fn uses_unified_app_keyring(version: &str) -> bool {
    crate::version::compare_version(version, "2.40.0") != std::cmp::Ordering::Less
}

#[cfg(test)]
pub(super) fn requires_unified_app_keyring(
    version: Option<&str>,
    marker_exists: bool,
    _scope_exists: bool,
) -> bool {
    // Only ~/.gemini/antigravity-unified-session indicates an active unified session.
    // credential-user-scope is a language_server session cache present since 2.34+ and on
    // unmigrated 2.40.0 installs that still use legacy gemini/antigravity credentials.
    if !marker_exists {
        return false;
    }
    version.map(uses_unified_app_keyring).unwrap_or(true)
}

pub(super) fn unified_session_marker_path(gemini_dir: &Path) -> PathBuf {
    gemini_dir.join("antigravity-unified-session")
}

pub(super) fn standalone_token_file_path(gemini_dir: &Path, unified: bool) -> PathBuf {
    if unified {
        gemini_dir.join("jetski-standalone-oauth-token-unified")
    } else {
        gemini_dir.join("jetski-standalone-oauth-token")
    }
}

fn format_expiry_rfc3339(raw_expiry_opt: Option<i64>) -> Result<String> {
    let raw_expiry = raw_expiry_opt.unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
    let expiry = if raw_expiry > 10_000_000_000 {
        raw_expiry / 1000
    } else {
        raw_expiry
    };
    Ok(chrono::DateTime::from_timestamp(expiry, 0)
        .context("Invalid token expiry")?
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
}

fn is_unified_key(key: &str) -> bool {
    key == crate::auth::BUILTIN_GCP_CLIENT_KEY
        || key == crate::auth::BUILTIN_UNIFIED_CLIENT_KEY
        || key.contains("unified")
        || key.contains("gcp")
        || key.contains("vertex")
}

fn classify_unified_variant(key_lower: Option<&str>, is_gcp_tos: Option<bool>) -> UnifiedVariant {
    if let Some(k) = key_lower {
        if k == crate::auth::BUILTIN_GCP_CLIENT_KEY
            || ((k.contains("gcp") || k.contains("vertex")) && !k.contains("unified"))
        {
            return UnifiedVariant::Gcp;
        }
        if k == crate::auth::BUILTIN_UNIFIED_CLIENT_KEY || k.contains("unified") {
            return if is_gcp_tos == Some(true) {
                UnifiedVariant::Gcp
            } else {
                UnifiedVariant::Consumer
            };
        }
    }
    if is_gcp_tos == Some(true) {
        UnifiedVariant::Gcp
    } else {
        UnifiedVariant::Consumer
    }
}

fn extract_jwt_claims(jwt: &str) -> Option<serde_json::Value> {
    use base64::engine::general_purpose;
    let payload_b64 = jwt.trim().split('.').nth(1)?;
    let decoded = general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .or_else(|_| general_purpose::URL_SAFE.decode(payload_b64))
        .or_else(|_| general_purpose::STANDARD_NO_PAD.decode(payload_b64))
        .or_else(|_| general_purpose::STANDARD.decode(payload_b64))
        .ok()?;
    serde_json::from_slice::<serde_json::Value>(&decoded).ok()
}

fn jwt_has_gcp_client(jwt: &str) -> bool {
    let Some(val) = extract_jwt_claims(jwt) else {
        return false;
    };
    let azp_is_gcp = val
        .get("azp")
        .and_then(|v| v.as_str())
        .is_some_and(|v| v == crate::auth::GCP_CLIENT_ID);
    let aud_is_gcp = val
        .get("aud")
        .and_then(|v| v.as_str())
        .is_some_and(|v| v == crate::auth::GCP_CLIENT_ID);
    azp_is_gcp || aud_is_gcp
}

/// 严格提取目标账号持有的 884 Unified / GCP 通道凭据；绝不把 107 通道作为 fallback
pub(super) fn resolve_unified_channel(
    account: &crate::types::Account,
) -> Option<ResolvedChannelSlice<'_>> {
    let primary_key = account
        .token
        .oauth_client_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_ascii_lowercase);

    if let Some(ref k) = primary_key {
        if is_unified_key(k) && !account.token.refresh_token.trim().is_empty() {
            return Some(ResolvedChannelSlice {
                access_token: account.token.access_token.as_str(),
                refresh_token: account.token.refresh_token.as_str(),
                expiry_timestamp: account.token.expiry_timestamp,
                id_token: account.token.id_token.as_deref(),
                unified_variant: Some(classify_unified_variant(
                    Some(k.as_str()),
                    account.token.is_gcp_tos,
                )),
            });
        }
    } else if let Some(id_token) = account.token.id_token.as_deref() {
        if jwt_has_gcp_client(id_token) && !account.token.refresh_token.trim().is_empty() {
            return Some(ResolvedChannelSlice {
                access_token: account.token.access_token.as_str(),
                refresh_token: account.token.refresh_token.as_str(),
                expiry_timestamp: account.token.expiry_timestamp,
                id_token: Some(id_token),
                unified_variant: Some(classify_unified_variant(None, account.token.is_gcp_tos)),
            });
        }
    }

    if let Some(channels) = account.token.channel_tokens.as_ref() {
        let matched = channels
            .get(crate::auth::BUILTIN_UNIFIED_CLIENT_KEY)
            .filter(|c| !c.refresh_token.trim().is_empty())
            .map(|c| (crate::auth::BUILTIN_UNIFIED_CLIENT_KEY.to_string(), c))
            .or_else(|| {
                channels
                    .get(crate::auth::BUILTIN_GCP_CLIENT_KEY)
                    .filter(|c| !c.refresh_token.trim().is_empty())
                    .map(|c| (crate::auth::BUILTIN_GCP_CLIENT_KEY.to_string(), c))
            })
            .or_else(|| {
                channels.iter().find_map(|(k, c)| {
                    let lk = k.to_ascii_lowercase();
                    (is_unified_key(&lk) && !c.refresh_token.trim().is_empty()).then_some((lk, c))
                })
            });
        if let Some((key_lower, c)) = matched {
            let eff_gcp_tos = c.is_gcp_tos.or(account.token.is_gcp_tos);
            return Some(ResolvedChannelSlice {
                access_token: c.access_token.as_str(),
                refresh_token: c.refresh_token.as_str(),
                expiry_timestamp: c.expiry_timestamp.or(account.token.expiry_timestamp),
                id_token: c.id_token.as_deref().or(account.token.id_token.as_deref()),
                unified_variant: Some(classify_unified_variant(
                    Some(key_lower.as_str()),
                    eff_gcp_tos,
                )),
            });
        }
    }

    None
}

/// 严格提取目标账号持有的 107 传统通道凭据；纯 884 单通道账号返回 `None`
pub(super) fn resolve_legacy_channel(
    account: &crate::types::Account,
) -> Option<ResolvedChannelSlice<'_>> {
    let primary_key = account
        .token
        .oauth_client_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_ascii_lowercase);

    let primary_is_unified = match primary_key.as_deref() {
        Some(k) => is_unified_key(k),
        None => account
            .token
            .id_token
            .as_deref()
            .is_some_and(jwt_has_gcp_client),
    };

    if !primary_is_unified && !account.token.refresh_token.trim().is_empty() {
        return Some(ResolvedChannelSlice {
            access_token: account.token.access_token.as_str(),
            refresh_token: account.token.refresh_token.as_str(),
            expiry_timestamp: account.token.expiry_timestamp,
            id_token: account.token.id_token.as_deref(),
            unified_variant: None,
        });
    }

    if let Some(channels) = account.token.channel_tokens.as_ref() {
        let matched = channels
            .get(crate::auth::BUILTIN_STANDARD_CLIENT_KEY)
            .filter(|c| !c.refresh_token.trim().is_empty())
            .or_else(|| {
                channels
                    .get("antigravity_enterprise")
                    .filter(|c| !c.refresh_token.trim().is_empty())
            })
            .or_else(|| {
                channels.iter().find_map(|(k, c)| {
                    let lk = k.to_ascii_lowercase();
                    (!is_unified_key(&lk) && !c.refresh_token.trim().is_empty()).then_some(c)
                })
            });
        if let Some(c) = matched {
            return Some(ResolvedChannelSlice {
                access_token: c.access_token.as_str(),
                refresh_token: c.refresh_token.as_str(),
                expiry_timestamp: c.expiry_timestamp.or(account.token.expiry_timestamp),
                id_token: c.id_token.as_deref().or(account.token.id_token.as_deref()),
                unified_variant: None,
            });
        }
    }

    None
}

fn new_stored_token_object(
    slice: &ResolvedChannelSlice<'_>,
    email: &str,
    unified: bool,
) -> Result<serde_json::Value> {
    let expiry = format_expiry_rfc3339(slice.expiry_timestamp)?;
    let mut root = serde_json::Map::new();
    root.insert(
        "token".into(),
        serde_json::json!({
            "access_token": slice.access_token,
            "token_type": "Bearer",
            "refresh_token": slice.refresh_token,
            "expiry": expiry,
            "expires_in": 3599
        }),
    );
    if unified {
        root.insert("unified".into(), serde_json::json!(true));
        // Decision 2: 仅消费级 (antigravity_unified 且非 GCP) 在首次新建时写入 "auth_method": "consumer"；
        // antigravity_gcp 新建时不臆造未证实的 auth_method 字面量。
        if slice.unified_variant == Some(UnifiedVariant::Consumer) {
            root.insert("auth_method".into(), serde_json::json!("consumer"));
        }
    } else {
        root.insert("auth_method".into(), serde_json::json!("consumer"));
    }
    root.insert("id_token_email".into(), serde_json::json!(email));
    root.insert("id_token".into(), serde_json::to_value(slice.id_token)?);
    Ok(serde_json::Value::Object(root))
}

fn merge_stored_token_payload(
    existing_raw: Option<&str>,
    slice: &ResolvedChannelSlice<'_>,
    email: &str,
    unified: bool,
    wrap_base64_when_new: bool,
) -> Result<String> {
    let Some(raw) = existing_raw.map(str::trim).filter(|s| !s.is_empty()) else {
        let json = serde_json::to_string(&new_stored_token_object(slice, email, unified)?)?;
        return Ok(if wrap_base64_when_new {
            format!("go-keyring-base64:{}", STANDARD.encode(json))
        } else {
            json
        });
    };

    let encoded = raw.starts_with("go-keyring-base64:");
    let decoded = if let Some(value) = raw.strip_prefix("go-keyring-base64:") {
        String::from_utf8(STANDARD.decode(value.trim())?)?
    } else {
        raw.to_owned()
    };
    let mut value: serde_json::Value = serde_json::from_str(&decoded)?;
    let expiry = format_expiry_rfc3339(slice.expiry_timestamp)?;
    let object = value
        .as_object_mut()
        .context("Credential payload is not an object")?;
    let token = object
        .get_mut("token")
        .and_then(|v| v.as_object_mut())
        .context("Credential payload has no token object")?;
    token.insert("access_token".into(), slice.access_token.into());
    token.insert("refresh_token".into(), slice.refresh_token.into());
    token.insert("token_type".into(), "Bearer".into());
    token.insert("expiry".into(), expiry.into());
    token.insert("expires_in".into(), 3599.into());
    if unified {
        // 保留既有 auth_method / writer_id / user_tier / license_type / wif_provider 等字段
        object.insert("unified".into(), serde_json::json!(true));
    }
    object.insert("id_token_email".into(), email.into());
    object.insert("id_token".into(), serde_json::to_value(slice.id_token)?);
    let json = serde_json::to_string(&value)?;
    Ok(if encoded {
        format!("go-keyring-base64:{}", STANDARD.encode(json))
    } else {
        json
    })
}

#[cfg(target_os = "macos")]
fn security_output(
    mut command: std::process::Command,
    input: Option<&[u8]>,
) -> Result<std::process::Output> {
    use std::io::Write;
    use std::process::Stdio;
    use std::sync::mpsc;
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().context("Failed to start security")?;
    if let Some(input) = input {
        child
            .stdin
            .take()
            .context("Missing security stdin")?
            .write_all(input)?;
    }
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(result) => Ok(result?),
        Err(_) => {
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid.to_string()])
                .status();
            anyhow::bail!("macOS Keychain operation timed out")
        }
    }
}

#[cfg(target_os = "windows")]
mod win_cred {
    use anyhow::Result;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    const CRED_TYPE_GENERIC: u32 = 1;
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    const ERROR_NOT_FOUND: i32 = 1168;

    #[repr(C)]
    struct FILETIME {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    #[repr(C)]
    struct CREDENTIALW {
        flags: u32,
        cred_type: u32,
        target_name: *const u16,
        comment: *const u16,
        last_written: FILETIME,
        credential_blob_size: u32,
        credential_blob: *const u8,
        persist: u32,
        attribute_count: u32,
        attributes: *const std::ffi::c_void,
        target_alias: *const u16,
        user_name: *const u16,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn CredReadW(
            target_name: *const u16,
            type_: u32,
            flags: u32,
            credential: *mut *mut CREDENTIALW,
        ) -> i32;
        fn CredWriteW(credential: *const CREDENTIALW, flags: u32) -> i32;
        fn CredDeleteW(target_name: *const u16, type_: u32, flags: u32) -> i32;
        fn CredFree(buffer: *mut std::ffi::c_void);
    }

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub(super) fn read_utf8(target: &str) -> Result<Option<String>> {
        let target_wide = to_wide(target);
        let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
        let ok = unsafe { CredReadW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NOT_FOUND) {
                return Ok(None);
            }
            anyhow::bail!("Cannot read Windows credential {}: {}", target, err);
        }
        if cred_ptr.is_null() {
            return Ok(None);
        }
        let result = unsafe {
            let cred = &*cred_ptr;
            let bytes = if cred.credential_blob.is_null() || cred.credential_blob_size == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(cred.credential_blob, cred.credential_blob_size as usize)
            };
            String::from_utf8(bytes.to_vec())
                .map_err(|e| anyhow::anyhow!("Windows credential {} is not UTF-8: {}", target, e))
        };
        unsafe {
            CredFree(cred_ptr as *mut std::ffi::c_void);
        }
        result.map(Some)
    }

    pub(super) fn write_utf8(target: &str, user: &str, value: &str) -> Result<()> {
        let target_wide = to_wide(target);
        let user_wide = to_wide(user);
        let secret = value.as_bytes();
        let cred = CREDENTIALW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: target_wide.as_ptr(),
            comment: ptr::null(),
            last_written: FILETIME {
                dw_low_date_time: 0,
                dw_high_date_time: 0,
            },
            credential_blob_size: secret.len() as u32,
            credential_blob: secret.as_ptr(),
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: ptr::null(),
            target_alias: ptr::null(),
            user_name: user_wide.as_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            anyhow::bail!("Cannot write Windows credential {}: {}", target, err);
        }
        Ok(())
    }

    pub(super) fn delete(target: &str) -> Result<()> {
        let target_wide = to_wide(target);
        let ok = unsafe { CredDeleteW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_NOT_FOUND) {
                anyhow::bail!("Cannot delete Windows credential {}: {}", target, err);
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod linux_secret {
    use anyhow::{Context, Result};
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    fn run_with_timeout(
        mut cmd: Command,
        input: Option<&[u8]>,
        secs: u64,
    ) -> Result<std::process::Output> {
        cmd.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        let mut child = cmd.spawn().context("Failed to spawn secret-tool")?;
        if let Some(bytes) = input {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(bytes);
            }
        }
        let pid = child.id();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(child.wait_with_output());
        });
        match rx.recv_timeout(Duration::from_secs(secs)) {
            Ok(res) => Ok(res?),
            Err(_) => {
                let _ = Command::new("kill").args(["-9", &pid.to_string()]).output();
                anyhow::bail!("secret-tool timed out after {}s (D-Bus unreachable)", secs)
            }
        }
    }

    pub(super) fn lookup(service: &str, account: &str) -> Result<Option<String>> {
        let mut cmd = Command::new("secret-tool");
        cmd.args(["lookup", "service", service, "username", account]);
        let output = run_with_timeout(cmd, None, 5)?;
        if !output.status.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()))
    }

    pub(super) fn store(service: &str, account: &str, value: &str) -> Result<()> {
        let payload = value.as_bytes();
        let store_col = |col: Option<&str>| -> Result<()> {
            let mut cmd = Command::new("secret-tool");
            cmd.arg("store");
            if let Some(c) = col {
                cmd.arg(format!("--collection={}", c));
                cmd.arg(format!(
                    "--label=Password for '{}' on '{}'",
                    account, service
                ));
            } else {
                cmd.arg(format!("--label={}", service));
            }
            cmd.args(["service", service, "username", account]);
            let output = run_with_timeout(cmd, Some(payload), 10)?;
            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                anyhow::bail!("secret-tool store failed: {}", err.trim());
            }
            Ok(())
        };

        let login_res = store_col(Some("/org/freedesktop/secrets/collection/login"));
        let default_res = store_col(None);
        if login_res.is_ok() || default_res.is_ok() {
            Ok(())
        } else {
            default_res
        }
    }

    pub(super) fn clear(service: &str, account: &str) -> Result<()> {
        let mut cmd = Command::new("secret-tool");
        cmd.args(["clear", "service", service, "username", account]);
        let output = run_with_timeout(cmd, None, 5)?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!("secret-tool clear failed: {}", err.trim());
        }
        Ok(())
    }
}

pub(super) fn sync_unified_with<F, W>(
    account: &crate::types::Account,
    marker_exists: bool,
    _credential_user_scope_exists: bool,
    read: F,
    write: W,
) -> Result<()>
where
    F: Fn() -> Result<Option<String>>,
    W: Fn(&str) -> Result<()>,
{
    let Some(slice) = resolve_unified_channel(account) else {
        if marker_exists {
            anyhow::bail!(
                "Account {} only holds standard 107 credentials; refusing to write legacy token into antigravity-unified-session slot",
                account.email
            );
        }
        return Ok(());
    };
    let old = match read()? {
        Some(existing) => Some(existing),
        None => {
            if !marker_exists {
                return Ok(());
            }
            None
        }
    };
    let updated = merge_stored_token_payload(
        old.as_deref(),
        &slice,
        &account.email,
        true,
        cfg!(target_os = "macos"),
    )
    .context("Unsupported unified credential format")?;
    write(&updated)?;
    let actual = read()?.context("Unified Keychain credential disappeared after writing")?;
    if actual.trim() != updated {
        anyhow::bail!("Unified Keychain credential verification failed");
    }
    Ok(())
}

/// 根据目标账号通道与本地客户端版本决策桌面端槽位并在测试/运行时执行 `saveUnified` / `removeUnified` 对称状态机：
/// - 持 884 凭据（且宿主机支持 Unified）-> 写 Slot 1 Keyring & 文件 -> 最后写 marker；若同时持 107 则同步 Slot 0，纯 884 则清理旧 Slot 0。
/// - 仅持 107 凭据（或版本 < 2.40.0）-> 写 Slot 0 Keyring & 文件 -> 先删 marker -> 删 `-unified` 文件 -> 删 Slot 1 Keyring。
#[allow(clippy::too_many_arguments)]
pub(super) fn sync_slotted_credentials_with<R, W, D>(
    account: &crate::types::Account,
    supports_unified_client: Option<bool>,
    gemini_dir: &Path,
    touch_standalone_files: bool,
    macos_keyring_encoding: bool,
    keyring_best_effort: bool,
    read_keyring: R,
    write_keyring: W,
    delete_keyring: D,
) -> Result<ActiveSlot>
where
    R: Fn(&str, &str) -> Result<Option<String>>,
    W: Fn(&str, &str, &str) -> Result<()>,
    D: Fn(&str, &str) -> Result<()>,
{
    let marker_path = unified_session_marker_path(gemini_dir);
    let marker_exists = marker_path.exists();
    let unified_slice = resolve_unified_channel(account);
    let legacy_slice = resolve_legacy_channel(account);

    let use_unified = match unified_slice {
        Some(_) => match supports_unified_client {
            Some(true) => true,
            Some(false) => {
                if legacy_slice.is_some() {
                    false
                } else {
                    anyhow::bail!(
                        "Installed Antigravity client (< 2.40.0) does not support 884 Unified-only account {}",
                        account.email
                    );
                }
            }
            None => legacy_slice.is_none() || marker_exists,
        },
        None => {
            if legacy_slice.is_none() {
                anyhow::bail!("Account {} has no valid OAuth refresh token", account.email);
            }
            false
        }
    };

    if !gemini_dir.exists() {
        fs::create_dir_all(gemini_dir)?;
    }

    if use_unified {
        let slice = unified_slice.context("Missing unified channel slice")?;
        // 1. Write Slot 1 Keyring (`gemini:antigravity-unified`), preserving existing metadata (auth_method, writer_id, etc.)
        let kr_res = sync_unified_with(
            account,
            true,
            false,
            || read_keyring("gemini", "antigravity-unified"),
            |val| write_keyring("gemini", "antigravity-unified", val),
        );
        if let Err(err) = kr_res {
            if keyring_best_effort {
                tracing::warn!(
                    "[Keyring] Best-effort Unified keyring write notice for {}: {}",
                    account.email,
                    err
                );
            } else {
                return Err(err);
            }
        } else {
            let _ = fs::remove_file(gemini_dir.join("cache/antigravity-keyring-unavailable"));
        }

        // 2. Write Slot 1 file mirror (`jetski-standalone-oauth-token-unified`), preserving metadata if present
        if touch_standalone_files {
            let unified_file = standalone_token_file_path(gemini_dir, true);
            let existing_file = fs::read_to_string(&unified_file).ok();
            let file_payload = match existing_file.as_deref() {
                Some(raw) => {
                    merge_stored_token_payload(Some(raw), &slice, &account.email, true, false)
                        .or_else(|_| {
                            merge_stored_token_payload(None, &slice, &account.email, true, false)
                        })?
                }
                None => merge_stored_token_payload(None, &slice, &account.email, true, false)?,
            };
            let pretty = serde_json::to_string_pretty(&serde_json::from_str::<serde_json::Value>(
                &file_payload,
            )?)?;
            crate::storage::atomic_write_secure(&unified_file, &pretty)?;
        }

        // 3. Synchronize or clean Slot 0 (`gemini:antigravity` + `jetski-standalone-oauth-token`)
        if let Some(leg) = legacy_slice {
            let slot0_kr = merge_stored_token_payload(
                None,
                &leg,
                &account.email,
                false,
                macos_keyring_encoding,
            )?;
            if let Err(err) = write_keyring("gemini", "antigravity", &slot0_kr) {
                tracing::warn!("[Keyring] Legacy Slot 0 sync warning: {}", err);
            }
            if touch_standalone_files {
                let leg_file = standalone_token_file_path(gemini_dir, false);
                let leg_json = serde_json::to_string_pretty(&new_stored_token_object(
                    &leg,
                    &account.email,
                    false,
                )?)?;
                crate::storage::atomic_write_secure(&leg_file, &leg_json)?;
            }
        } else {
            // Pure 884 account: do not leave previous account's 107 credentials in Slot 0
            if touch_standalone_files {
                let _ = fs::remove_file(standalone_token_file_path(gemini_dir, false));
            }
            let _ = delete_keyring("gemini", "antigravity");
        }

        // 4. Finally create/persist `~/.gemini/antigravity-unified-session` marker (`saveUnified` semantics)
        if !marker_path.exists() {
            crate::storage::atomic_write_secure(&marker_path, "")?;
        }
        return Ok(ActiveSlot::Unified);
    }

    // Legacy Slot 0 path (`removeUnified` semantics)
    let slice = legacy_slice.context("Missing legacy 107 channel slice")?;
    let slot0_kr =
        merge_stored_token_payload(None, &slice, &account.email, false, macos_keyring_encoding)?;
    if let Err(err) = write_keyring("gemini", "antigravity", &slot0_kr) {
        if keyring_best_effort || touch_standalone_files {
            tracing::warn!("[Keyring] Slot 0 keyring write notice: {}", err);
        } else {
            return Err(err);
        }
    } else {
        let _ = fs::remove_file(gemini_dir.join("cache/antigravity-keyring-unavailable"));
    }

    if touch_standalone_files {
        let leg_file = standalone_token_file_path(gemini_dir, false);
        let leg_json =
            serde_json::to_string_pretty(&new_stored_token_object(&slice, &account.email, false)?)?;
        crate::storage::atomic_write_secure(&leg_file, &leg_json)?;
    }

    // removeUnified exact order: marker -> unified file -> unified keyring
    if marker_path.exists() {
        let _ = fs::remove_file(&marker_path);
    }
    let unified_file = standalone_token_file_path(gemini_dir, true);
    if unified_file.exists() {
        let _ = fs::remove_file(&unified_file);
    }
    if let Err(err) = delete_keyring("gemini", "antigravity-unified") {
        tracing::warn!(
            "[Keyring] Best-effort Unified slot cleanup warning: {}",
            err
        );
    }
    if let Err(err) = delete_keyring("gemini", "credential-user-scope") {
        tracing::warn!(
            "[Keyring] Best-effort credential-user-scope cleanup warning: {}",
            err
        );
    }

    Ok(ActiveSlot::Legacy)
}

pub(super) fn collect_stale_session_cache_paths(
    home: Option<&Path>,
    config_dir: Option<&Path>,
    data_dir: Option<&Path>,
    data_local_dir: Option<&Path>,
    custom_app_dir: Option<&Path>,
    custom_ide_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !paths.contains(&p) {
            paths.push(p);
        }
    };

    if let Some(h) = home {
        let gemini_dir = h.join(".gemini");
        push_unique(gemini_dir.join("credential-user-scope"));
        push_unique(gemini_dir.join("needs-auth-cache.json"));
        let agy_dir = gemini_dir.join("antigravity");
        push_unique(agy_dir.join("needs-auth-cache.json"));
        push_unique(agy_dir.join("credential-user-scope"));
    }

    for base in [config_dir, data_dir, data_local_dir].into_iter().flatten() {
        for folder in [
            "antigravity",
            "Antigravity",
            "antigravity-ide",
            "Antigravity IDE",
        ] {
            push_unique(base.join(folder).join("credential-user-scope"));
        }
    }

    for custom in [custom_app_dir, custom_ide_dir].into_iter().flatten() {
        let trimmed = custom.to_string_lossy().trim().to_string();
        if trimmed.is_empty() {
            continue;
        }
        let custom_path = Path::new(&trimmed);
        push_unique(custom_path.join("credential-user-scope"));
        if custom_path
            .file_name()
            .is_some_and(|n| n == "globalStorage")
        {
            if let Some(app_root) = custom_path.parent().and_then(|p| p.parent()) {
                push_unique(app_root.join("credential-user-scope"));
            }
        }
    }

    paths
}

impl SwitchEngine {
    pub(super) fn detect_unified_slot_support(app_folder: &str) -> (Option<bool>, Option<String>) {
        let home_has_agy_bin = dirs::home_dir()
            .map(|h| h.join(".gemini/bin/agy").exists() || h.join(".gemini/bin/agy.exe").exists())
            .unwrap_or(false);

        if app_folder == "Antigravity IDE" || app_folder == "agy" {
            if let Ok(app_ver) =
                crate::version::get_antigravity_version(crate::types::TargetHost::App)
            {
                if uses_unified_app_keyring(&app_ver.short_version) || home_has_agy_bin {
                    return (Some(true), Some(app_ver.short_version));
                }
            }
            if home_has_agy_bin {
                return (Some(true), None);
            }
            if let Ok(ide_ver) =
                crate::version::get_antigravity_version(crate::types::TargetHost::Ide)
            {
                let supported = crate::version::compare_version(&ide_ver.short_version, "2.6.0")
                    != std::cmp::Ordering::Less;
                return (Some(supported), Some(ide_ver.short_version));
            }
            return (Some(true), None);
        }

        match crate::version::get_antigravity_version(crate::types::TargetHost::App) {
            Ok(version) => (
                Some(uses_unified_app_keyring(&version.short_version)),
                Some(version.short_version),
            ),
            Err(error) => {
                if dirs::home_dir()
                    .map(|h| unified_session_marker_path(&h.join(".gemini")).exists())
                    .unwrap_or(false)
                {
                    tracing::warn!(
                        "Cannot determine Antigravity version while antigravity-unified-session marker exists: {}",
                        error
                    );
                }
                (home_has_agy_bin.then_some(true), None)
            }
        }
    }

    pub(super) fn read_keyring_raw_in(
        service: &str,
        account: &str,
        keychain: Option<&Path>,
    ) -> Result<Option<String>> {
        #[cfg(target_os = "macos")]
        {
            let mut cmd = std::process::Command::new("security");
            cmd.args(["find-generic-password", "-s", service, "-a", account, "-w"]);
            if let Some(path) = keychain {
                cmd.arg(path);
            }
            let output = security_output(cmd, None)?;
            if output.status.success() {
                return Ok(Some(String::from_utf8(output.stdout)?));
            }
            if output.status.code() == Some(44) {
                return Ok(None);
            }
            anyhow::bail!(
                "Cannot read macOS Keychain credential {}:{} (status {:?})",
                service,
                account,
                output.status.code()
            )
        }
        #[cfg(target_os = "windows")]
        {
            let _ = keychain;
            let target = format!("{}:{}", service, account);
            win_cred::read_utf8(&target)
        }
        #[cfg(target_os = "linux")]
        {
            let _ = keychain;
            linux_secret::lookup(service, account)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (service, account, keychain);
            Ok(None)
        }
    }

    pub(super) fn write_keyring_raw_in(
        service: &str,
        account: &str,
        value: &str,
        keychain: Option<&Path>,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            // 先删除可能由旧版本不带 `-A` 创建的受限条目，再用 `-A -U` 写入，确保 language_server 可无阻读取
            let _ = Self::delete_keyring_raw_in(service, account, keychain);
            let esc = |s: &str| {
                s.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\r', "")
                    .replace('\n', "")
            };
            let path = keychain
                .map(|p| format!(" \"{}\"", esc(&p.to_string_lossy())))
                .unwrap_or_default();
            let input = format!(
                "add-generic-password -U -s \"{}\" -a \"{}\" -w \"{}\" -A{}\n",
                esc(service),
                esc(account),
                esc(value),
                path
            );
            let mut cmd = std::process::Command::new("security");
            cmd.arg("-i");
            let output = security_output(cmd, Some(input.as_bytes()))?;
            if !output.status.success() {
                anyhow::bail!(
                    "Cannot update macOS Keychain credential {}:{} (status {:?})",
                    service,
                    account,
                    output.status.code()
                );
            }
            Ok(())
        }
        #[cfg(target_os = "windows")]
        {
            let _ = keychain;
            let target = format!("{}:{}", service, account);
            win_cred::write_utf8(&target, account, value)
        }
        #[cfg(target_os = "linux")]
        {
            let _ = keychain;
            linux_secret::store(service, account, value)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (service, account, value, keychain);
            Ok(())
        }
    }

    pub(super) fn delete_keyring_raw_in(
        service: &str,
        account: &str,
        keychain: Option<&Path>,
    ) -> Result<()> {
        #[cfg(target_os = "macos")]
        {
            let mut cmd = std::process::Command::new("security");
            cmd.args(["delete-generic-password", "-s", service, "-a", account]);
            if let Some(path) = keychain {
                cmd.arg(path);
            }
            let output = security_output(cmd, None)?;
            if output.status.success() || output.status.code() == Some(44) {
                return Ok(());
            }
            anyhow::bail!(
                "Cannot delete macOS Keychain credential {}:{} (status {:?})",
                service,
                account,
                output.status.code()
            )
        }
        #[cfg(target_os = "windows")]
        {
            let _ = keychain;
            let target = format!("{}:{}", service, account);
            win_cred::delete(&target)
        }
        #[cfg(target_os = "linux")]
        {
            let _ = keychain;
            linux_secret::clear(service, account)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (service, account, keychain);
            Ok(())
        }
    }

    pub(super) fn sync_desktop_slots_for_host(
        app_folder: &str,
        account: &crate::types::Account,
        touch_standalone_files: bool,
    ) -> Result<ActiveSlot> {
        let home = dirs::home_dir().context("No home dir")?;
        let gemini_dir = home.join(".gemini");
        let (supports_unified, _) = Self::detect_unified_slot_support(app_folder);
        sync_slotted_credentials_with(
            account,
            supports_unified,
            &gemini_dir,
            touch_standalone_files,
            cfg!(target_os = "macos"),
            cfg!(target_os = "linux"),
            |svc, acc| Self::read_keyring_raw_in(svc, acc, None),
            |svc, acc, val| Self::write_keyring_raw_in(svc, acc, val, None),
            |svc, acc| Self::delete_keyring_raw_in(svc, acc, None),
        )
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn sync_unified_app_keyring_in(
        account: &crate::types::Account,
        marker: bool,
        credential_user_scope: bool,
        keychain: Option<&Path>,
    ) -> Result<()> {
        sync_unified_with(
            account,
            marker,
            credential_user_scope,
            || Self::read_keyring_raw_in("gemini", "antigravity-unified", keychain),
            |value| Self::write_keyring_raw_in("gemini", "antigravity-unified", value, keychain),
        )
    }

    /// 写入系统凭据存储区 (Legacy `gemini:antigravity` 槽位)
    pub fn write_to_system_keyring(account: &crate::types::Account) -> Result<()> {
        let Some(slice) = resolve_legacy_channel(account) else {
            return Ok(());
        };
        let payload_val = new_stored_token_object(&slice, &account.email, false)?;
        let value = if cfg!(target_os = "macos") {
            format!(
                "go-keyring-base64:{}",
                STANDARD.encode(payload_val.to_string())
            )
        } else {
            payload_val.to_string()
        };
        if let Err(err) = Self::write_keyring_raw_in("gemini", "antigravity", &value, None) {
            tracing::warn!("[Keyring] Legacy keyring write notice: {}", err);
        }
        Ok(())
    }

    /// 写入本地文件凭据回退：
    /// - `sync_agy_cli = false`（切换 App / IDE）：按账号通道同步 `jetski-standalone-oauth-token` / `jetski-standalone-oauth-token-unified`，严禁触碰 CLI 专属凭据与 Gemini CLI 凭据
    /// - `sync_agy_cli = true`（切换 CLI）：同步写入 `antigravity-cli/antigravity-oauth-token`、`oauth_creds.json`、`google_accounts.json`、`antigravity/active_account.json`
    pub fn write_to_file_credentials(
        account: &crate::types::Account,
        sync_agy_cli: bool,
    ) -> Result<()> {
        let home = dirs::home_dir().context("No home dir")?;
        Self::write_to_file_credentials_in_dir(&home.join(".gemini"), account, sync_agy_cli)
    }

    pub(super) fn write_to_file_credentials_in_dir(
        gemini_dir: &Path,
        account: &crate::types::Account,
        sync_agy_cli: bool,
    ) -> Result<()> {
        if !gemini_dir.exists() {
            let _ = fs::create_dir_all(gemini_dir);
        }

        // 1. 桌面端与 IDE 语言服务独立降级回退文件
        // 仅在切换 App / IDE (sync_agy_cli = false) 时写入；切换 CLI 时严禁覆写，避免影响桌面端账号。
        if !sync_agy_cli {
            if let Some(leg) = resolve_legacy_channel(account) {
                let standalone_token_path = standalone_token_file_path(gemini_dir, false);
                let payload = new_stored_token_object(&leg, &account.email, false)?;
                let _ = crate::storage::atomic_write_secure(
                    &standalone_token_path,
                    &serde_json::to_string_pretty(&payload)?,
                );
            }
            if let Some(uni) = resolve_unified_channel(account) {
                let unified_token_path = standalone_token_file_path(gemini_dir, true);
                let existing = fs::read_to_string(&unified_token_path).ok();
                let merged = merge_stored_token_payload(
                    existing.as_deref(),
                    &uni,
                    &account.email,
                    true,
                    false,
                )?;
                let pretty = serde_json::to_string_pretty(&serde_json::from_str::<
                    serde_json::Value,
                >(&merged)?)?;
                let _ = crate::storage::atomic_write_secure(&unified_token_path, &pretty);
            }
        }

        // 2. [FIX #3728] 以下文件全部归属 CLI 体系（agy CLI + Gemini CLI），仅在显式切换 CLI 时写入，
        // 严禁切 App / IDE 时顺手覆写破坏多端账号隔离。
        if sync_agy_cli {
            let cli_slice = resolve_legacy_channel(account)
                .or_else(|| resolve_unified_channel(account))
                .context("Account has no valid OAuth refresh token for CLI")?;
            let cli_payload = new_stored_token_object(
                &cli_slice,
                &account.email,
                cli_slice.unified_variant.is_some(),
            )?;

            // 2.1 Antigravity CLI (agy) 专属目录 ~/.gemini/antigravity-cli/antigravity-oauth-token
            let agy_cli_dir = gemini_dir.join("antigravity-cli");
            if !agy_cli_dir.exists() {
                let _ = fs::create_dir_all(&agy_cli_dir);
            }
            let agy_token_path = agy_cli_dir.join("antigravity-oauth-token");
            let _ = crate::storage::atomic_write_secure(
                &agy_token_path,
                &serde_json::to_string_pretty(&cli_payload)?,
            );

            let expiry_secs = {
                let raw_expiry = cli_slice
                    .expiry_timestamp
                    .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
                if raw_expiry > 10_000_000_000 {
                    raw_expiry / 1000
                } else {
                    raw_expiry
                }
            };

            // 2.2 Gemini CLI 凭据 ~/.gemini/oauth_creds.json
            let oauth_creds = serde_json::json!({
                "access_token": cli_slice.access_token,
                "refresh_token": cli_slice.refresh_token,
                "token_type": "Bearer",
                "expiry_date": expiry_secs * 1000,
                "id_token": cli_slice.id_token,
                "scope": "https://www.googleapis.com/auth/userinfo.email openid https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.profile"
            });
            let oauth_creds_path = gemini_dir.join("oauth_creds.json");
            let _ = crate::storage::atomic_write_secure(
                &oauth_creds_path,
                &serde_json::to_string_pretty(&oauth_creds)?,
            );

            // 2.3 Gemini CLI 当前活跃账号 ~/.gemini/google_accounts.json
            let google_accounts = serde_json::json!({
                "active": account.email,
                "old": []
            });
            let google_accounts_path = gemini_dir.join("google_accounts.json");
            let _ = crate::storage::atomic_write_secure(
                &google_accounts_path,
                &serde_json::to_string_pretty(&google_accounts)?,
            );

            // 2.4 active_account.json（含明文双 Token，严格走 0600 原子写入）
            let agy_dir = gemini_dir.join("antigravity");
            if !agy_dir.exists() {
                let _ = fs::create_dir_all(&agy_dir);
            }
            let active_payload = serde_json::json!({
                "id": account.id,
                "email": account.email,
                "access_token": cli_slice.access_token,
                "refresh_token": cli_slice.refresh_token,
                "project_id": account.token.project_id,
                "updated_at": chrono::Utc::now().timestamp()
            });
            let _ = crate::storage::atomic_write_secure(
                &agy_dir.join("active_account.json"),
                &serde_json::to_string_pretty(&active_payload)?,
            );
        }

        Ok(())
    }

    /// 热切号文件凭据落盘保障（按当前激活槽位检查 `-unified` 或传统 standalone 凭据文件）
    pub fn ensure_file_credentials_flushed(account: &crate::types::Account) {
        let gemini_dir = match dirs::home_dir() {
            Some(h) => h.join(".gemini"),
            None => return,
        };
        let unified_active = unified_session_marker_path(&gemini_dir).exists()
            && resolve_unified_channel(account).is_some();
        let token_path = standalone_token_file_path(&gemini_dir, unified_active);

        let verified = fs::read_to_string(&token_path)
            .ok()
            .filter(|s| !s.is_empty() && s.contains(&account.email))
            .is_some();

        if !verified {
            tracing::warn!(
                "[Desktop] Hot switch: {} not yet flushed; retrying write before kill.",
                token_path.display()
            );
            let _ = Self::write_to_file_credentials(account, false);
            std::thread::sleep(Duration::from_millis(100));
        } else {
            tracing::info!(
                "[Desktop] Hot switch: {} confirmed flushed for {}; safe to terminate language_server.",
                token_path.display(),
                account.email
            );
        }
    }

    /// 清理 2.34.0+ / 2.40+ 客户端在会话切换时的陈旧作用域缓存（全平台覆盖大小写与 XDG config 路径）
    pub fn clean_stale_session_caches() {
        let cfg = crate::config::AppConfig::load();
        let home = dirs::home_dir();
        let config_dir = dirs::config_dir();
        let data_dir = dirs::data_dir();
        let data_local_dir = dirs::data_local_dir();
        let custom_app = cfg.custom_paths.app.as_deref().map(Path::new);
        let custom_ide = cfg.custom_paths.ide.as_deref().map(Path::new);

        for path in collect_stale_session_cache_paths(
            home.as_deref(),
            config_dir.as_deref(),
            data_dir.as_deref(),
            data_local_dir.as_deref(),
            custom_app,
            custom_ide,
        ) {
            let _ = fs::remove_file(path);
        }
    }

    /// 从 JWT `id_token` 的 payload 段安全提取 `email` 声明（无网络调用、无验签需求）
    pub fn extract_email_from_jwt(jwt: &str) -> Option<String> {
        use base64::{engine::general_purpose, Engine as _};
        let payload_b64 = jwt.trim().split('.').nth(1)?;
        let decoded = general_purpose::URL_SAFE_NO_PAD
            .decode(payload_b64)
            .or_else(|_| general_purpose::URL_SAFE.decode(payload_b64))
            .or_else(|_| general_purpose::STANDARD_NO_PAD.decode(payload_b64))
            .or_else(|_| general_purpose::STANDARD.decode(payload_b64))
            .ok()?;
        let val: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
        val.get("email")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.contains('@'))
            .map(|s| s.to_string())
    }

    /// 解析 Keyring / OAuth JSON 载荷中的 `(refresh_token, email)`
    pub fn parse_credential_payload(raw: &str) -> Option<(Option<String>, Option<String>)> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let json_str = if let Some(b64) = trimmed.strip_prefix("go-keyring-base64:") {
            let bytes = STANDARD.decode(b64.trim()).ok()?;
            String::from_utf8(bytes).ok()?
        } else {
            trimmed.to_string()
        };

        let val: serde_json::Value = serde_json::from_str(&json_str).ok()?;
        let rt = val
            .get("token")
            .and_then(|t| t.get("refresh_token"))
            .and_then(|v| v.as_str())
            .or_else(|| val.get("refresh_token").and_then(|v| v.as_str()))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let email = val
            .get("id_token_email")
            .and_then(|v| v.as_str())
            .or_else(|| val.get("email").and_then(|v| v.as_str()))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                val.get("id_token")
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        val.get("token")
                            .and_then(|t| t.get("id_token"))
                            .and_then(|v| v.as_str())
                    })
                    .and_then(Self::extract_email_from_jwt)
            });

        if rt.is_none() && email.is_none() {
            return None;
        }
        Some((rt, email))
    }

    /// 跨平台读取系统级钥匙串/凭据管理器中指定 `(service, account)` 的 `(refresh_token, email)`
    /// - macOS: Keychain (`security find-generic-password -s <service> -a <account> -w`)
    /// - Windows: Credential Manager (`CredReadW("<service>:<account>")`)
    /// - Linux: Secret Service (`secret-tool lookup service <service> username <account>`, 带 5s 超时保护)
    pub fn read_keyring_entry(
        service: &str,
        account: &str,
    ) -> Option<(Option<String>, Option<String>)> {
        Self::read_keyring_raw_in(service, account, None)
            .ok()
            .flatten()
            .and_then(|raw| Self::parse_credential_payload(&raw))
    }

    pub(super) fn read_active_keyring_in_dir<F>(
        gemini_dir: &Path,
        read_entry: F,
    ) -> Option<(Option<String>, Option<String>)>
    where
        F: Fn(&str, &str) -> Option<(Option<String>, Option<String>)>,
    {
        if unified_session_marker_path(gemini_dir).exists() {
            read_entry("gemini", "antigravity-unified")
                .or_else(|| read_entry("gemini", "antigravity"))
        } else {
            read_entry("gemini", "antigravity")
        }
    }

    pub(super) fn read_active_standalone_in_dir(
        gemini_dir: &Path,
    ) -> Option<(Option<String>, Option<String>)> {
        let unified = unified_session_marker_path(gemini_dir).exists();
        let primary_path = standalone_token_file_path(gemini_dir, unified);
        if primary_path.exists() {
            if let Ok(content) = fs::read_to_string(&primary_path) {
                if let Some(parsed) = Self::parse_credential_payload(&content) {
                    return Some(parsed);
                }
            }
        }
        if unified {
            let legacy_path = standalone_token_file_path(gemini_dir, false);
            if legacy_path.exists() {
                if let Ok(content) = fs::read_to_string(&legacy_path) {
                    return Self::parse_credential_payload(&content);
                }
            }
        }
        None
    }

    /// 跨平台按当前 `antigravity-unified-session` 激活槽位读取系统钥匙串凭据 `(refresh_token, email)`
    pub fn read_system_keyring_credential() -> Option<(Option<String>, Option<String>)> {
        let home = dirs::home_dir()?;
        Self::read_active_keyring_in_dir(&home.join(".gemini"), Self::read_keyring_entry)
    }

    /// 读取当前激活的桌面端文件凭据回退（Unified 激活时读 `-unified`，否则仅读传统文件）
    pub fn read_jetski_standalone_credential() -> Option<(Option<String>, Option<String>)> {
        let home = dirs::home_dir()?;
        Self::read_active_standalone_in_dir(&home.join(".gemini"))
    }

    /// 为本地扫描导入返回 `(refresh_token, client_key_hint)` 列表（按当前激活槽位优先，保留 884 / 107 来源标签）
    pub(crate) fn read_desktop_import_tokens() -> Vec<(String, Option<&'static str>)> {
        let mut results = Vec::new();
        let mut push_token = |rt: Option<String>, hint: &'static str| {
            if let Some(token) = rt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                results.push((token, Some(hint)));
            }
        };

        let unified_active = dirs::home_dir()
            .map(|h| unified_session_marker_path(&h.join(".gemini")).exists())
            .unwrap_or(false);

        if unified_active {
            if let Some((rt, _)) = Self::read_keyring_entry("gemini", "antigravity-unified") {
                push_token(rt, crate::auth::BUILTIN_UNIFIED_CLIENT_KEY);
            }
            if let Some((rt, _)) = Self::read_keyring_entry("gemini", "antigravity") {
                push_token(rt, crate::auth::BUILTIN_STANDARD_CLIENT_KEY);
            }
        } else {
            if let Some((rt, _)) = Self::read_keyring_entry("gemini", "antigravity") {
                push_token(rt, crate::auth::BUILTIN_STANDARD_CLIENT_KEY);
            }
            if let Some((rt, _)) = Self::read_keyring_entry("gemini", "antigravity-unified") {
                push_token(rt, crate::auth::BUILTIN_UNIFIED_CLIENT_KEY);
            }
        }

        if let Some(home) = dirs::home_dir() {
            let gemini_dir = home.join(".gemini");
            let slot_order = if unified_active {
                [
                    (true, crate::auth::BUILTIN_UNIFIED_CLIENT_KEY),
                    (false, crate::auth::BUILTIN_STANDARD_CLIENT_KEY),
                ]
            } else {
                [
                    (false, crate::auth::BUILTIN_STANDARD_CLIENT_KEY),
                    (true, crate::auth::BUILTIN_UNIFIED_CLIENT_KEY),
                ]
            };
            for (is_unified, hint) in slot_order {
                let p = standalone_token_file_path(&gemini_dir, is_unified);
                if p.exists() {
                    if let Ok(content) = fs::read_to_string(&p) {
                        if let Some((rt, _)) = Self::parse_credential_payload(&content) {
                            push_token(rt, hint);
                        }
                    }
                }
            }
        }

        results
    }

    /// 检测本机是否安装/使用过 Antigravity CLI (`~/.gemini/antigravity-cli`)
    pub fn has_antigravity_cli_dir() -> bool {
        dirs::home_dir()
            .map(|h| h.join(".gemini").join("antigravity-cli").is_dir())
            .unwrap_or(false)
    }

    /// 读取 `agy` CLI 独立专属凭据文件 `~/.gemini/antigravity-cli/antigravity-oauth-token`（严格隔离，不混读经典款共享文件）
    pub fn read_cli_exclusive_credential() -> Option<(Option<String>, Option<String>)> {
        let mut candidates = Vec::new();
        let cfg = crate::config::AppConfig::load();
        if let Some(custom) = cfg
            .custom_paths
            .cli
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = std::path::PathBuf::from(custom);
            if p.is_file() {
                candidates.push(p);
            } else {
                candidates.push(p.join("antigravity-oauth-token"));
            }
        }
        if let Some(home) = dirs::home_dir() {
            let cli_dir = home.join(".gemini").join("antigravity-cli");
            candidates.push(cli_dir.join("antigravity-oauth-token"));
            candidates.push(cli_dir.join("antigravity-oauth-token.antigravity.bak"));
            candidates.push(cli_dir.join("antigravity-oauth-token.bak"));
        }
        for path in &candidates {
            if path.exists() {
                if let Ok(content) = fs::read_to_string(path) {
                    if let Some(parsed) = Self::parse_credential_payload(&content) {
                        return Some(parsed);
                    }
                }
            }
        }
        None
    }

    /// 读取 Gemini/Antigravity CLI 回退文件凭据（`~/.gemini/oauth_creds.json` 与 `~/.gemini/google_accounts.json`）
    pub fn read_gemini_cli_fallback_credential() -> Option<(Option<String>, Option<String>)> {
        let home = dirs::home_dir()?;
        let gemini_dir = home.join(".gemini");
        let oauth_creds = gemini_dir.join("oauth_creds.json");
        if oauth_creds.exists() {
            if let Ok(content) = fs::read_to_string(&oauth_creds) {
                if let Some(parsed) = Self::parse_credential_payload(&content) {
                    return Some(parsed);
                }
            }
        }
        let google_accounts = gemini_dir.join("google_accounts.json");
        if google_accounts.exists() {
            if let Ok(content) = fs::read_to_string(&google_accounts) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(active) = val
                        .get("active")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && s.contains('@'))
                    {
                        return Some((None, Some(active.to_string())));
                    }
                }
            }
        }
        None
    }

    /// 读取 ACP 插件专属凭据 `~/.gemini/antigravity-acp/acp_token.json`（跨平台支持系统 Keyring `gemini:antigravity-acp` 回退）
    pub fn read_acp_plugin_credential() -> Option<(Option<String>, Option<String>)> {
        let mut candidates = Vec::new();
        let cfg = crate::config::AppConfig::load();
        if let Some(custom) = cfg
            .custom_paths
            .plugin
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = std::path::PathBuf::from(custom);
            if p.is_file() {
                candidates.push(p);
            } else {
                candidates.push(p.join("acp_token.json"));
            }
        }
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join(".gemini/antigravity-acp/acp_token.json"));
            candidates.push(home.join(".antigravity/acp-daemon.json"));
        }
        for path in &candidates {
            if path.exists() {
                if let Ok(content) = fs::read_to_string(path) {
                    if let Some(parsed) = Self::parse_credential_payload(&content) {
                        return Some(parsed);
                    }
                }
            }
        }

        Self::read_keyring_entry("gemini", "antigravity-acp")
    }
}
