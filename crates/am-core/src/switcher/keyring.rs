use super::SwitchEngine;
use anyhow::{Context, Result};
use std::fs;
use std::time::Duration;

pub(super) fn uses_unified_app_keyring(version: &str) -> bool {
    crate::version::compare_version(version, "2.40.0") != std::cmp::Ordering::Less
}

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

fn unified_app_payload(raw: &str, account: &crate::types::Account) -> Result<String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let raw = raw.trim();
    let encoded = raw.starts_with("go-keyring-base64:");
    let decoded = if let Some(value) = raw.strip_prefix("go-keyring-base64:") {
        String::from_utf8(STANDARD.decode(value.trim())?)?
    } else {
        raw.to_owned()
    };
    let mut value: serde_json::Value = serde_json::from_str(&decoded)?;
    let object = value
        .as_object_mut()
        .context("Unified credential is not an object")?;
    let token = object
        .get_mut("token")
        .and_then(|v| v.as_object_mut())
        .context("Unified credential has no token object")?;
    let effective_channel = account
        .token
        .oauth_client_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_ascii_lowercase)
        .filter(|k| is_unified_key(k))
        .is_none()
        .then(|| {
            account.token.channel_tokens.as_ref().and_then(|map| {
                map.get(crate::auth::BUILTIN_UNIFIED_CLIENT_KEY)
                    .or_else(|| map.get(crate::auth::BUILTIN_GCP_CLIENT_KEY))
                    .or_else(|| {
                        map.iter()
                            .find(|(k, _)| is_unified_key(&k.to_ascii_lowercase()))
                            .map(|(_, v)| v)
                    })
            })
        })
        .flatten();

    let raw_expiry = effective_channel
        .and_then(|c| c.expiry_timestamp)
        .or(account.token.expiry_timestamp)
        .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
    let expiry = if raw_expiry > 10_000_000_000 {
        raw_expiry / 1000
    } else {
        raw_expiry
    };
    let expiry = chrono::DateTime::from_timestamp(expiry, 0)
        .context("Invalid token expiry")?
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let access_token = effective_channel
        .map(|c| c.access_token.as_str())
        .unwrap_or(account.token.access_token.as_str());
    let refresh_token = effective_channel
        .map(|c| c.refresh_token.as_str())
        .unwrap_or(account.token.refresh_token.as_str());
    let id_token = effective_channel
        .and_then(|c| c.id_token.as_deref())
        .or(account.token.id_token.as_deref());
    token.insert("access_token".into(), access_token.into());
    token.insert("refresh_token".into(), refresh_token.into());
    token.insert("token_type".into(), "Bearer".into());
    token.insert("expiry".into(), expiry.into());
    token.insert("expires_in".into(), 3599.into());
    object.insert("id_token_email".into(), account.email.clone().into());
    object.insert("id_token".into(), serde_json::to_value(&id_token)?);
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

fn is_unified_key(key: &str) -> bool {
    key == crate::auth::BUILTIN_GCP_CLIENT_KEY
        || key == crate::auth::BUILTIN_UNIFIED_CLIENT_KEY
        || key.contains("unified")
        || key.contains("gcp")
        || key.contains("vertex")
}

pub fn is_unified_compatible_account(account: &crate::types::Account) -> bool {
    let key = account
        .token
        .oauth_client_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_ascii_lowercase);
    if let Some(ref k) = key {
        if is_unified_key(k) {
            return true;
        }
        if k == "antigravity_enterprise" || k == crate::auth::BUILTIN_STANDARD_CLIENT_KEY {
            return account
                .token
                .channel_tokens
                .as_ref()
                .map(|m| m.keys().any(|ck| is_unified_key(&ck.to_ascii_lowercase())))
                .unwrap_or(false);
        }
    }
    if let Some(id_token) = account.token.id_token.as_deref() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        if let Some(payload) = id_token.split('.').nth(1) {
            if let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')) {
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                    if let Some(azp) = val.get("azp").and_then(|v| v.as_str()) {
                        if azp == crate::auth::GCP_CLIENT_ID {
                            return true;
                        }
                    }
                }
            }
        }
    }
    account
        .token
        .channel_tokens
        .as_ref()
        .map(|m| m.keys().any(|ck| is_unified_key(&ck.to_ascii_lowercase())))
        .unwrap_or(false)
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
    if marker_exists && !is_unified_compatible_account(account) {
        tracing::warn!(
            "该账号（{}）使用旧版个人通道授权，在 Antigravity 2.40+ 下约 1 小时续期时会因 unauthorized_client 退出登录；建议重新使用企业/Unified 通道授权",
            account.email
        );
    }
    let old = match read()? {
        Some(existing) => existing,
        None => {
            if !marker_exists {
                return Ok(());
            }
            let template = serde_json::json!({
                "auth_method": "consumer",
                "unified": true,
                "id_token_email": account.email,
                "token": {}
            })
            .to_string();
            #[cfg(target_os = "macos")]
            {
                use base64::{engine::general_purpose::STANDARD, Engine as _};
                format!("go-keyring-base64:{}", STANDARD.encode(template))
            }
            #[cfg(not(target_os = "macos"))]
            {
                template
            }
        }
    };
    let updated =
        unified_app_payload(&old, account).context("Unsupported unified credential format")?;
    write(&updated)?;
    let actual = read()?.context("Unified Keychain credential disappeared after writing")?;
    if actual.trim() != updated {
        anyhow::bail!("Unified Keychain credential verification failed");
    }
    Ok(())
}

impl SwitchEngine {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub(super) fn sync_unified_app_keyring(account: &crate::types::Account) -> Result<()> {
        let marker = dirs::home_dir()
            .map(|home| home.join(".gemini/antigravity-unified-session").exists())
            .unwrap_or(false);
        let version = match crate::version::get_antigravity_version(crate::types::TargetHost::App) {
            Ok(version) => Some(version.short_version),
            Err(error) => {
                if marker {
                    tracing::warn!(
                        "Cannot determine Antigravity version while antigravity-unified-session marker exists; refusing an unverified legacy fallback: {}",
                        error
                    );
                }
                None
            }
        };
        let requires_unified = version
            .as_deref()
            .map(uses_unified_app_keyring)
            .unwrap_or(marker);
        if requires_unified {
            if let Some(home) = dirs::home_dir() {
                let marker_path = home.join(".gemini/antigravity-unified-session");
                if !marker_path.exists() {
                    if let Some(parent) = marker_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = std::fs::OpenOptions::new()
                        .create(true)
                        .write(true)
                        .open(&marker_path);
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            Self::sync_unified_app_keyring_in(account, requires_unified, false, None)
        }
        #[cfg(target_os = "windows")]
        {
            Self::sync_unified_app_keyring_windows(account, requires_unified)
        }
    }

    #[cfg(target_os = "windows")]
    fn sync_unified_app_keyring_windows(
        account: &crate::types::Account,
        marker: bool,
    ) -> Result<()> {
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
            fn CredFree(buffer: *mut std::ffi::c_void);
        }

        let target = "gemini:antigravity-unified";
        let user = "antigravity-unified";
        let target_wide: Vec<u16> = std::ffi::OsStr::new(target)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let user_wide: Vec<u16> = std::ffi::OsStr::new(user)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let read = || -> Result<Option<String>> {
            let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
            let ok =
                unsafe { CredReadW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr) };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_NOT_FOUND) {
                    return Ok(None);
                }
                anyhow::bail!("Cannot read unified Windows credential: {}", err);
            }
            if cred_ptr.is_null() {
                return Ok(None);
            }
            let result = unsafe {
                let cred = &*cred_ptr;
                let bytes = if cred.credential_blob.is_null() || cred.credential_blob_size == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(
                        cred.credential_blob,
                        cred.credential_blob_size as usize,
                    )
                };
                String::from_utf8(bytes.to_vec())
                    .context("Unified Windows credential is not valid UTF-8")
            };
            unsafe {
                CredFree(cred_ptr as *mut std::ffi::c_void);
            }
            result.map(Some)
        };

        let write = |value: &str| -> Result<()> {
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
                anyhow::bail!("Cannot update unified Windows credential: {}", err);
            }
            Ok(())
        };

        sync_unified_with(account, marker, false, read, write)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn sync_unified_app_keyring_in(
        account: &crate::types::Account,
        marker: bool,
        credential_user_scope: bool,
        keychain: Option<&std::path::Path>,
    ) -> Result<()> {
        let read = || -> Result<Option<String>> {
            let mut cmd = std::process::Command::new("security");
            cmd.args([
                "find-generic-password",
                "-s",
                "gemini",
                "-a",
                "antigravity-unified",
                "-w",
            ]);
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
                "Cannot read unified Keychain credential (status {:?})",
                output.status.code()
            )
        };
        let write = |value: &str| -> Result<()> {
            let escaped = value
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\r', "")
                .replace('\n', "");
            let path = keychain
                .map(|p| {
                    format!(
                        " \"{}\"",
                        p.to_string_lossy()
                            .replace('\\', "\\\\")
                            .replace('"', "\\\"")
                    )
                })
                .unwrap_or_default();
            let input = format!(
                "add-generic-password -U -s \"gemini\" -a \"antigravity-unified\" -w \"{}\"{}\n",
                escaped, path
            );
            let mut cmd = std::process::Command::new("security");
            cmd.arg("-i");
            let output = security_output(cmd, Some(input.as_bytes()))?;
            if !output.status.success() {
                anyhow::bail!(
                    "Cannot update unified Keychain credential (status {:?})",
                    output.status.code()
                );
            }
            Ok(())
        };
        sync_unified_with(account, marker, credential_user_scope, read, write)
    }
    /// 写入系统凭据存储区 (macOS Keychain / Linux Secret Service)
    pub fn write_to_system_keyring(account: &crate::types::Account) -> Result<()> {
        let raw_expiry = account
            .token
            .expiry_timestamp
            .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
        let expiry_secs = if raw_expiry > 10_000_000_000 {
            raw_expiry / 1000
        } else {
            raw_expiry
        };
        let expiry_datetime =
            chrono::DateTime::from_timestamp(expiry_secs, 0).unwrap_or_else(|| chrono::Utc::now());
        let expiry_str = expiry_datetime.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);

        let payload_json = serde_json::json!({
            "token": {
                "access_token": account.token.access_token,
                "token_type": "Bearer",
                "refresh_token": account.token.refresh_token,
                "expiry": expiry_str,
                "expires_in": 3599
            },
            "auth_method": "consumer",
            "id_token_email": account.email,
            "id_token": account.token.id_token
        });

        #[cfg(target_os = "macos")]
        {
            use base64::{engine::general_purpose::STANDARD, Engine as _};
            let encoded_payload = STANDARD.encode(payload_json.to_string());
            let full_keyring_value = format!("go-keyring-base64:{}", encoded_payload);

            // 删除旧凭据
            let _ = std::process::Command::new("security")
                .args([
                    "delete-generic-password",
                    "-s",
                    "gemini",
                    "-a",
                    "antigravity",
                ])
                .output();

            // 通过 `security -i` 的 stdin 管道写入新凭据，避免敏感 Token 暴露在进程命令行参数 (argv / ps) 中
            use std::io::Write;
            let mut child = std::process::Command::new("security")
                .arg("-i")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .context("Failed to spawn macOS security command")?;

            if let Some(mut stdin) = child.stdin.take() {
                let escaped = full_keyring_value
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\r', "")
                    .replace('\n', "");
                let cmd_line = format!(
                    "add-generic-password -U -s \"gemini\" -a \"antigravity\" -w \"{}\" -A\n",
                    escaped
                );
                let _ = stdin.write_all(cmd_line.as_bytes());
            }

            let output = child
                .wait_with_output()
                .context("Failed to wait for macOS security command")?;

            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                tracing::warn!("[Keyring] macOS security command notice: {}", err.trim());
            }
        }

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::ffi::OsStrExt;
            use std::ptr;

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
                fn CredWriteW(credential: *const CREDENTIALW, flags: u32) -> i32;
                fn CredDeleteW(target_name: *const u16, type_: u32, flags: u32) -> i32;
            }

            let target = "gemini:antigravity";
            let user = "antigravity";
            let payload_str = payload_json.to_string();
            let secret = payload_str.as_bytes();

            let target_wide: Vec<u16> = std::ffi::OsStr::new(target)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let user_wide: Vec<u16> = std::ffi::OsStr::new(user)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let cred = CREDENTIALW {
                flags: 0,
                cred_type: 1, // CRED_TYPE_GENERIC
                target_name: target_wide.as_ptr(),
                comment: ptr::null(),
                last_written: FILETIME {
                    dw_low_date_time: 0,
                    dw_high_date_time: 0,
                },
                credential_blob_size: secret.len() as u32,
                credential_blob: secret.as_ptr(),
                persist: 2, // CRED_PERSIST_LOCAL_MACHINE
                attribute_count: 0,
                attributes: ptr::null(),
                target_alias: ptr::null(),
                user_name: user_wide.as_ptr(),
            };

            unsafe {
                let _ = CredDeleteW(target_wide.as_ptr(), 1, 0);
                if CredWriteW(&cred, 0) == 0 {
                    let err = std::io::Error::last_os_error();
                    tracing::warn!("[Keyring] Windows CredWriteW failed: {}", err);
                }
            }
        }

        #[cfg(target_os = "linux")]
        {
            use std::io::Write;
            use std::sync::mpsc;

            let payload_bytes = payload_json.to_string().into_bytes();
            let store_to_collection = |collection_opt: Option<&str>| -> Result<()> {
                let mut cmd = std::process::Command::new("secret-tool");
                cmd.arg("store");
                if let Some(col) = collection_opt {
                    cmd.arg(format!("--collection={}", col));
                    cmd.arg("--label=Password for 'antigravity' on 'gemini'");
                } else {
                    cmd.arg("--label=gemini");
                }
                cmd.args(["service", "gemini", "username", "antigravity"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());

                let mut child = cmd.spawn().context("Failed to spawn secret-tool")?;
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(&payload_bytes);
                }
                let child_pid = child.id();
                let (tx, rx) = mpsc::channel();
                std::thread::spawn(move || {
                    let _ = tx.send(child.wait_with_output());
                });

                match rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(Ok(output)) if output.status.success() => Ok(()),
                    Ok(Ok(output)) => {
                        let err = String::from_utf8_lossy(&output.stderr);
                        anyhow::bail!("secret-tool failed: {}", err.trim())
                    }
                    Ok(Err(e)) => Err(e.into()),
                    Err(_) => {
                        let _ = std::process::Command::new("kill")
                            .args(["-9", &child_pid.to_string()])
                            .output();
                        anyhow::bail!("secret-tool store timed out after 10s (D-Bus unreachable)")
                    }
                }
            };

            if let Err(e) = store_to_collection(Some("/org/freedesktop/secrets/collection/login")) {
                tracing::warn!("[Keyring] Linux login collection write notice: {}", e);
            }
            if let Err(e) = store_to_collection(None) {
                tracing::warn!("[Keyring] Linux default collection write notice: {}", e);
            }
        }

        Ok(())
    }

    /// 写入本地文件凭据回退：
    /// - `sync_agy_cli = false`（切换 App / IDE）：仅写入 `jetski-standalone-oauth-token`，严禁触碰 CLI 专属凭据与 Gemini CLI 凭据
    /// - `sync_agy_cli = true`（切换 CLI）：同步写入 `antigravity-cli/antigravity-oauth-token`、`oauth_creds.json`、`google_accounts.json`、`antigravity/active_account.json`
    pub fn write_to_file_credentials(
        account: &crate::types::Account,
        sync_agy_cli: bool,
    ) -> Result<()> {
        let home = dirs::home_dir().context("No home dir")?;
        Self::write_to_file_credentials_in_dir(&home.join(".gemini"), account, sync_agy_cli)
    }

    pub(super) fn write_to_file_credentials_in_dir(
        gemini_dir: &std::path::Path,
        account: &crate::types::Account,
        sync_agy_cli: bool,
    ) -> Result<()> {
        if !gemini_dir.exists() {
            let _ = fs::create_dir_all(gemini_dir);
        }

        let raw_expiry = account
            .token
            .expiry_timestamp
            .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
        let expiry_secs = if raw_expiry > 10_000_000_000 {
            raw_expiry / 1000
        } else {
            raw_expiry
        };
        let expiry_datetime =
            chrono::DateTime::from_timestamp(expiry_secs, 0).unwrap_or_else(|| chrono::Utc::now());
        let expiry_str = expiry_datetime.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);

        // 1. jetski-standalone-oauth-token (经典版与 IDE 语言服务独立降级回退)
        let jetski_payload = serde_json::json!({
            "token": {
                "access_token": account.token.access_token,
                "token_type": "Bearer",
                "refresh_token": account.token.refresh_token,
                "expiry": expiry_str,
                "expires_in": 3599
            },
            "auth_method": "consumer",
            "id_token_email": account.email,
            "id_token": account.token.id_token
        });
        // 仅在切换 App / IDE (sync_agy_cli = false) 时写入；切换 CLI 时严禁覆写，避免影响桌面端账号。
        if !sync_agy_cli {
            let standalone_token_path = gemini_dir.join("jetski-standalone-oauth-token");
            let _ = crate::storage::atomic_write_secure(
                &standalone_token_path,
                &serde_json::to_string_pretty(&jetski_payload)?,
            );
        }

        // 2. [FIX #3728] 以下文件全部归属 CLI 体系（agy CLI + Gemini CLI），仅在显式切换 CLI 时写入，
        // 严禁切 App / IDE 时顺手覆写破坏多端账号隔离。
        if sync_agy_cli {
            // 2.1 Antigravity CLI (agy) 专属目录 ~/.gemini/antigravity-cli/antigravity-oauth-token
            let agy_cli_dir = gemini_dir.join("antigravity-cli");
            if !agy_cli_dir.exists() {
                let _ = fs::create_dir_all(&agy_cli_dir);
            }
            let agy_token_path = agy_cli_dir.join("antigravity-oauth-token");
            let _ = crate::storage::atomic_write_secure(
                &agy_token_path,
                &serde_json::to_string_pretty(&jetski_payload)?,
            );

            // 2.2 Gemini CLI 凭据 ~/.gemini/oauth_creds.json
            let oauth_creds = serde_json::json!({
                "access_token": account.token.access_token,
                "refresh_token": account.token.refresh_token,
                "token_type": "Bearer",
                "expiry_date": expiry_secs * 1000,
                "id_token": account.token.id_token,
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
                "access_token": account.token.access_token,
                "refresh_token": account.token.refresh_token,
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

    /// 热切号文件凭据落盘保障（Fixes #4026 对齐主分支）
    ///
    /// 在热切号路径终止 language_server 子进程之前调用，确认
    /// `~/.gemini/jetski-standalone-oauth-token` 已被操作系统真实持久化并可读。
    pub fn ensure_file_credentials_flushed(account: &crate::types::Account) {
        let gemini_dir = match dirs::home_dir() {
            Some(h) => h.join(".gemini"),
            None => return,
        };
        let token_path = gemini_dir.join("jetski-standalone-oauth-token");

        let verified = fs::read_to_string(&token_path)
            .ok()
            .filter(|s| !s.is_empty() && s.contains(&account.email))
            .is_some();

        if !verified {
            tracing::warn!("[Desktop] Hot switch: jetski-standalone-oauth-token not yet flushed; retrying write before kill.");
            let _ = Self::write_to_file_credentials(account, false);
            std::thread::sleep(Duration::from_millis(100));
        } else {
            tracing::info!(
                "[Desktop] Hot switch: jetski-standalone-oauth-token confirmed flushed for {}; safe to terminate language_server.",
                account.email
            );
        }
    }

    /// 清理 2.34.0+ 客户端在会话切换时的陈旧缓存（解决 Issue #4026 / #4281）
    pub fn clean_stale_session_caches() {
        if let Some(home) = dirs::home_dir() {
            let gemini_dir = home.join(".gemini");
            let _ = fs::remove_file(gemini_dir.join("credential-user-scope"));
            let _ = fs::remove_file(gemini_dir.join("needs-auth-cache.json"));
            let agy_dir = gemini_dir.join("antigravity");
            let _ = fs::remove_file(agy_dir.join("needs-auth-cache.json"));
            let _ = fs::remove_file(agy_dir.join("credential-user-scope"));
        }
        if let Some(data_dir) = dirs::data_dir() {
            let _ = fs::remove_file(data_dir.join("Antigravity/credential-user-scope"));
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
        #[cfg(target_os = "macos")]
        {
            let output = std::process::Command::new("security")
                .args(["find-generic-password", "-s", service, "-a", account, "-w"])
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            let raw = String::from_utf8_lossy(&output.stdout);
            return Self::parse_credential_payload(&raw);
        }

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::ffi::OsStrExt;
            use std::ptr;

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
                credential_blob: *mut u8,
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
                fn CredFree(buffer: *mut std::ffi::c_void);
            }

            let target = format!("{}:{}", service, account);
            let target_wide: Vec<u16> = std::ffi::OsStr::new(&target)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
            unsafe {
                if CredReadW(target_wide.as_ptr(), 1, 0, &mut cred_ptr) != 0 && !cred_ptr.is_null()
                {
                    let cred = &*cred_ptr;
                    let slice = std::slice::from_raw_parts(
                        cred.credential_blob,
                        cred.credential_blob_size as usize,
                    );
                    let raw = String::from_utf8_lossy(slice).into_owned();
                    CredFree(cred_ptr as *mut std::ffi::c_void);
                    return Self::parse_credential_payload(&raw);
                }
            }
            return None;
        }

        #[cfg(target_os = "linux")]
        {
            use std::sync::mpsc;

            let child = std::process::Command::new("secret-tool")
                .args(["lookup", "service", service, "username", account])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;

            let child_pid = child.id();
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(child.wait_with_output());
            });

            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(output)) if output.status.success() => {
                    let raw = String::from_utf8_lossy(&output.stdout);
                    return Self::parse_credential_payload(&raw);
                }
                Ok(_) => return None,
                Err(_) => {
                    let _ = std::process::Command::new("kill")
                        .args(["-9", &child_pid.to_string()])
                        .output();
                    return None;
                }
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (service, account);
            None
        }
    }

    /// 跨平台仅读取系统级钥匙串/凭据管理器中的 `(refresh_token, email)`（不回退文件，对齐主分支 2.0+ 经典款与 CLI 探测）
    pub fn read_system_keyring_credential() -> Option<(Option<String>, Option<String>)> {
        Self::read_keyring_entry("gemini", "antigravity-unified")
            .or_else(|| Self::read_keyring_entry("gemini", "antigravity"))
    }

    /// 读取桌面端文件凭据回退 `~/.gemini/jetski-standalone-oauth-token`（当系统 Keyring 不可用或被拒访问时使用）
    pub fn read_jetski_standalone_credential() -> Option<(Option<String>, Option<String>)> {
        let home = dirs::home_dir()?;
        let path = home.join(".gemini").join("jetski-standalone-oauth-token");
        if path.exists() {
            if let Ok(content) = fs::read_to_string(&path) {
                return Self::parse_credential_payload(&content);
            }
        }
        None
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
