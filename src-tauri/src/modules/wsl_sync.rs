use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::collections::HashMap;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "windows")]
use std::sync::{LazyLock, Mutex};
#[cfg(target_os = "windows")]
use std::time::Instant;

/// 提取 UNC 路径中的 WSL 分发版名称
/// 支持 \\wsl.localhost\<distro> 和 \\wsl$\<distro>
pub fn extract_wsl_distro(path: &str) -> Option<String> {
    let normalized = path.replace('/', "\\");
    let unc = normalized
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{}", rest))
        .unwrap_or(normalized);

    for host in [r"\\wsl.localhost\", r"\\wsl$\"] {
        if let Some(rest) = unc.strip_prefix(host) {
            let distro = rest.split('\\').next().unwrap_or("");
            if !distro.is_empty() {
                return Some(distro.to_string());
            }
        }
    }
    None
}

/// 解析 wsl.exe --list --running --quiet 的原始输出，判断特定分发版是否运行中
pub fn parse_running_wsl_output(stdout: &[u8], target_distro: &str) -> bool {
    if stdout.is_empty() || target_distro.is_empty() {
        return false;
    }

    // 1. 尝试按 UTF-16LE 解析 (Windows 控制台默认 Unicode 输出格式)
    if stdout.len() >= 2 && stdout.len() % 2 == 0 {
        let u16s: Vec<u16> = stdout
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect();
        if let Ok(text) = String::from_utf16(&u16s) {
            let clean = text.trim_start_matches('\u{feff}');
            if clean.lines().any(|line| {
                line.trim_matches(|c: char| c.is_whitespace() || c == '\0')
                    .eq_ignore_ascii_case(target_distro)
            }) {
                return true;
            }
        }
    }

    // 2. 尝试按 UTF-8 解析
    if let Ok(text) = std::str::from_utf8(stdout) {
        let clean = text.trim_start_matches('\u{feff}');
        if clean.lines().any(|line| {
            line.trim_matches(|c: char| c.is_whitespace() || c == '\0')
                .eq_ignore_ascii_case(target_distro)
        }) {
            return true;
        }
    }

    false
}

/// 解析 wsl.exe 输出中所有处于运行中的分发版名称
pub fn extract_distro_names_from_output(stdout: &[u8]) -> Vec<String> {
    let mut names = Vec::new();

    // 1. 尝试按 UTF-16LE 解析
    if stdout.len() >= 2 && stdout.len() % 2 == 0 {
        let u16s: Vec<u16> = stdout
            .chunks_exact(2)
            .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
            .collect();
        if let Ok(text) = String::from_utf16(&u16s) {
            let clean = text.trim_start_matches('\u{feff}');
            for line in clean.lines() {
                let name = line.trim_matches(|c: char| c.is_whitespace() || c == '\0');
                if !name.is_empty() {
                    names.push(name.to_string());
                }
            }
            if !names.is_empty() {
                return names;
            }
        }
    }

    // 2. 尝试按 UTF-8 解析
    if let Ok(text) = std::str::from_utf8(stdout) {
        let clean = text.trim_start_matches('\u{feff}');
        for line in clean.lines() {
            let name = line.trim_matches(|c: char| c.is_whitespace() || c == '\0');
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
    }

    names
}

fn cleanup_bounded_child(
    child: &mut std::process::Child,
    stdout_rx: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    stdout_handle: std::thread::JoinHandle<()>,
) {
    let _ = child.kill();
    let _ = child.wait();
    if stdout_rx.recv_timeout(Duration::from_millis(200)).is_ok() {
        let _ = stdout_handle.join();
    }
}

pub(crate) fn run_command_bounded_observing_pid(
    cmd: &mut std::process::Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    mut on_spawn: impl FnMut(u32),
) -> Result<std::process::Output, String> {
    use std::io::{Read, Write};
    use std::sync::mpsc;

    if stdin_bytes.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    } else {
        cmd.stdin(std::process::Stdio::null());
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn command: {}", e))?;
    on_spawn(child.id());

    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "failed to capture child stdout".to_string())?;
    let (stdout_tx, stdout_rx) = mpsc::channel();
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout_pipe.read_to_end(&mut buf).map(|_| buf);
        let _ = stdout_tx.send(res);
    });

    let stdin_rx = stdin_bytes.and_then(|bytes| {
        child.stdin.take().map(|mut stdin| {
            let bytes = bytes.to_vec();
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(stdin.write_all(&bytes));
            });
            rx
        })
    });

    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if let Some(rx) = &stdin_rx {
                    if status.success()
                        && !matches!(rx.recv_timeout(Duration::from_millis(100)), Ok(Ok(())))
                    {
                        cleanup_bounded_child(&mut child, stdout_rx, stdout_handle);
                        return Err("failed to deliver command stdin".to_string());
                    }
                }
                let stdout = match stdout_rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(Ok(bytes)) => {
                        let _ = stdout_handle.join();
                        bytes
                    }
                    Ok(Err(e)) => {
                        let _ = stdout_handle.join();
                        return Err(format!("failed to read command stdout: {}", e));
                    }
                    Err(_) => Vec::new(),
                };
                return Ok(std::process::Output {
                    status,
                    stdout,
                    stderr: Vec::new(),
                });
            }
            Ok(None) => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    cleanup_bounded_child(&mut child, stdout_rx, stdout_handle);
                    return Err(format!("command timed out after {:?}", timeout));
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            Err(e) => {
                cleanup_bounded_child(&mut child, stdout_rx, stdout_handle);
                return Err(format!("command wait failed: {}", e));
            }
        }
    }
}

pub(crate) fn run_command_bounded(
    cmd: &mut std::process::Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<std::process::Output, String> {
    run_command_bounded_observing_pid(cmd, stdin_bytes, timeout, |_| {})
}

#[cfg(target_os = "windows")]
fn run_command_with_timeout(
    cmd: &mut std::process::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    run_command_bounded(cmd, None, timeout).ok()
}

/// 检测特定 WSL 分发版当前是否处于 running 状态。
/// 包含负向缓存与 2 秒硬超时保护，严禁阻塞主线程或访问 stopped 的 UNC 路径。
#[cfg(target_os = "windows")]
pub fn is_wsl_distro_running(distro: &str) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    if distro.is_empty() {
        return false;
    }

    static NEGATIVE_CACHE: LazyLock<Mutex<HashMap<String, Instant>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    if let Ok(mut cache) = NEGATIVE_CACHE.try_lock() {
        cache.retain(|_, at| at.elapsed() < Duration::from_secs(5));
        if cache.contains_key(distro) {
            return false;
        }
    }

    static PROBE_RUNNING: AtomicBool = AtomicBool::new(false);
    if PROBE_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }

    struct ProbeGuard;
    impl Drop for ProbeGuard {
        fn drop(&mut self) {
            PROBE_RUNNING.store(false, Ordering::Release);
        }
    }
    let _guard = ProbeGuard;

    let mut cmd = std::process::Command::new("wsl.exe");
    cmd.args(["--list", "--running", "--quiet"]);
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = run_command_with_timeout(&mut cmd, Duration::from_secs(2));

    let running = match output {
        Some(out) if out.status.success() => parse_running_wsl_output(&out.stdout, distro),
        _ => false,
    };

    if !running {
        if let Ok(mut cache) = NEGATIVE_CACHE.lock() {
            cache.insert(distro.to_string(), Instant::now());
        }
    }

    running
}

#[cfg(not(target_os = "windows"))]
pub fn is_wsl_distro_running(_distro: &str) -> bool {
    false
}

/// 获取当前所有处于运行中的 WSL 分发版名称
#[cfg(target_os = "windows")]
pub fn get_running_wsl_distros() -> Vec<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let mut cmd = std::process::Command::new("wsl.exe");
    cmd.args(["--list", "--running", "--quiet"]);
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Some(out) = run_command_with_timeout(&mut cmd, Duration::from_secs(2)) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }

    extract_distro_names_from_output(&out.stdout)
}

#[cfg(not(target_os = "windows"))]
pub fn get_running_wsl_distros() -> Vec<String> {
    Vec::new()
}

fn collect_distro_user_homes(prefixes: &[PathBuf]) -> Vec<PathBuf> {
    for home_base in prefixes {
        let mut homes = Vec::new();
        if let Ok(entries) = std::fs::read_dir(home_base) {
            for entry in entries.flatten() {
                let user_dir = entry.path();
                if user_dir.is_dir() {
                    let file_name = entry.file_name().to_string_lossy().to_string();
                    if !file_name.starts_with('.') && file_name != "lost+found" {
                        homes.push(user_dir);
                    }
                }
            }
        }
        // 同一个分发版只需通过一种 UNC 前缀写入一次，避免对同一 state.vscdb 重复注入并覆盖备份
        if !homes.is_empty() {
            return homes;
        }
    }
    Vec::new()
}

/// Shared target-scope decision used by both `resolve_wsl_home_dirs` (write/reload path)
/// and `auto_switch` pre-flight WSL active-`agy` probing so custom-home vs fallback-to-all-running
/// semantics stay identical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WslSyncTarget {
    CustomWslHome { distro: String, path: PathBuf },
    CustomLocalPath(PathBuf),
    AllRunningDistros,
}

/// 解析自定义 WSL 主目录目标范围或回退至全部运行中发行版。
pub fn resolve_wsl_sync_target_with<FRun, FExists>(
    custom_home: Option<&str>,
    is_distro_running: FRun,
    path_exists: FExists,
) -> WslSyncTarget
where
    FRun: Fn(&str) -> bool,
    FExists: Fn(&std::path::Path) -> bool,
{
    if let Some(custom) = custom_home {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if let Some(distro) = extract_wsl_distro(trimmed) {
                if is_distro_running(&distro) && path_exists(&p) {
                    return WslSyncTarget::CustomWslHome { distro, path: p };
                }
            } else if path_exists(&p) {
                return WslSyncTarget::CustomLocalPath(p);
            }
        }
    }
    WslSyncTarget::AllRunningDistros
}

/// Verified WSL sync scope captured during pre-flight active-`agy` probing.
///
/// Automated callers (such as `auto_switch`) must pass `Some(...)`:
/// - `PinnedCustomHome` / `VerifiedDistrosOnly`: pre-flight approved syncing only within that
///   verified scope.
/// - `Denied`: automated pre-flight did not approve WSL writes (e.g. `wsl_sync_enabled` was
///   `false` during pre-flight). `wsl_sync` must never treat this like a manual `None` call and
///   fall back to unrestricted disk-config sync if `wsl_sync_enabled` flips before write time.
///
/// `Option::None` is reserved strictly for manual switch callers, which are allowed to sync per the
/// current disk configuration without pre-flight scope pinning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifiedWslSyncScope {
    /// Pre-flight probe resolved a specific custom home (`CustomWslHome` or `CustomLocalPath`)
    /// and verified its target distro(s) as `SafeIdle`. Sync may only touch this exact path;
    /// any fallback to other homes or unverified distros aborts conservatively.
    PinnedCustomHome {
        path: PathBuf,
        verified_distros_lower: HashSet<String>,
    },
    /// Pre-flight probe fell back to enumerating all running distros and verified each one as
    /// `SafeIdle`. Sync may only touch WSL UNC homes whose distro is in this verified set.
    VerifiedDistrosOnly(HashSet<String>),
    /// Automated caller did not approve WSL writes during pre-flight checks.
    Denied { reason: String },
}

/// 校验本次待同步的 WSL 主目录列表是否仍完全落在预检放行的作用域内。
pub fn validate_wsl_homes_against_verified_scope(
    target_homes: &[PathBuf],
    scope: &VerifiedWslSyncScope,
) -> Result<(), String> {
    match scope {
        VerifiedWslSyncScope::Denied { reason } => Err(format!(
            "WSL sync was not approved by pre-flight check: {}",
            reason
        )),
        VerifiedWslSyncScope::PinnedCustomHome {
            path,
            verified_distros_lower,
        } => {
            for home in target_homes {
                if home != path {
                    return Err(format!(
                        "resolved WSL home '{}' drifted from pinned custom home '{}'",
                        home.display(),
                        path.display()
                    ));
                }
                if let Some(distro) = extract_wsl_distro(&home.to_string_lossy()) {
                    let lower = distro.to_ascii_lowercase();
                    if !verified_distros_lower.contains(&lower) {
                        return Err(format!(
                            "resolved WSL distro '{}' was not verified in pinned custom scope",
                            distro
                        ));
                    }
                }
            }
            Ok(())
        }
        VerifiedWslSyncScope::VerifiedDistrosOnly(verified_distros_lower) => {
            for home in target_homes {
                let Some(distro) = extract_wsl_distro(&home.to_string_lossy()) else {
                    return Err(format!(
                        "resolved non-WSL home '{}' drifted outside verified running WSL distro set",
                        home.display()
                    ));
                };
                let lower = distro.to_ascii_lowercase();
                if !verified_distros_lower.contains(&lower) {
                    return Err(format!(
                        "resolved WSL distro '{}' was not verified idle by pre-flight probe",
                        distro
                    ));
                }
            }
            Ok(())
        }
    }
}

/// 解析有效的 WSL 用户主目录路径（供凭据写入）
pub fn resolve_wsl_home_dirs(custom_home: Option<&str>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    // 1. 优先使用用户自定义的 WSL 主目录路径
    match resolve_wsl_sync_target_with(custom_home, is_wsl_distro_running, |p| p.exists()) {
        WslSyncTarget::CustomWslHome { path, .. } | WslSyncTarget::CustomLocalPath(path) => {
            candidates.push(path);
            return candidates;
        }
        WslSyncTarget::AllRunningDistros => {}
    }

    // 2. 自动枚举当前处于运行中的 WSL 分发版
    for distro in get_running_wsl_distros() {
        let prefixes = [
            PathBuf::from(format!(r"\\wsl.localhost\{}\home", distro)),
            PathBuf::from(format!(r"\\wsl$\{}\home", distro)),
        ];
        candidates.extend(collect_distro_user_homes(&prefixes));

        // WSL 默认用户为 root 时主目录不在 \home 下，而是 <distro>\root
        // （例如 Antigravity 2.x Hub Remote-WSL 常以 root 运行，凭据在 /root/.gemini）
        for prefix in [r"\\wsl.localhost\", r"\\wsl$\"] {
            let root_home = PathBuf::from(format!("{}{}\\root", prefix, distro));
            if root_home.exists() {
                candidates.push(root_home);
                break;
            }
        }
    }

    candidates.sort();
    candidates.dedup();
    candidates
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
const WSL_HOT_SWITCH_SCRIPT: &str = include_str!("wsl_hot_switch.py");

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn wsl_home_identity(home: &std::path::Path) -> Result<(String, String, String), String> {
    let raw = home.to_string_lossy().replace('/', "\\");
    let distro = extract_wsl_distro(&raw).ok_or("not a WSL home")?;
    let normalized = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|p| format!(r"\\{}", p))
        .unwrap_or(raw);
    let parts: Vec<_> = normalized.split('\\').filter(|s| !s.is_empty()).collect();
    let (user, linux_home) = match parts.as_slice() {
        [_, _, "home", user] => (*user, format!("/home/{user}")),
        [_, _, "root"] => ("root", "/root".to_string()),
        _ => return Err("WSL target must be a user home".to_string()),
    };
    if user.is_empty()
        || matches!(user, "." | "..")
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        return Err("invalid WSL user name".to_string());
    }
    Ok((distro, user.to_string(), linux_home))
}

#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
fn build_wsl_language_server_reload_args(distro: &str, user: &str, home: &str) -> Vec<String> {
    let prefix = regex::escape(home);
    let pattern = format!(
        r"^{prefix}/(\.gemini/bin/agy([[:space:]].*)?[[:space:]](--hub([[:space:]].*)?[[:space:]]--app_data_dir(=|[[:space:]])antigravity|--app_data_dir(=|[[:space:]])antigravity([[:space:]].*)?[[:space:]]--hub)([[:space:]]|$)|((\.antigravity-server|\.config/Antigravity( IDE)?)/|\.vscode-server/.*([Aa]ntigravity|[Gg]eminicodeassist)).*/(language_server[^ /]*|agy)([[:space:]]|$))"
    );
    let script = r#"set -eu
home=$1
pattern=$2
[ "$HOME" = "$home" ] && [ "$(id -u)" = "$(stat -c %u "$home")" ] || exit 2
[ ! -L "$home/.gemini" ] || exit 2
umask 077
mkdir -p "$home/.gemini"
[ ! -L "$home/.gemini/.antigravity-tools-wsl-sync.lock" ] || exit 2
exec 9>"$home/.gemini/.antigravity-tools-wsl-sync.lock"
flock -w 2 -x 9 || exit 3
tmp=$(mktemp "$home/.gemini/.jetski-switch-XXXXXX")
trap 'rm -f "$tmp"' EXIT
cat >"$tmp"
chmod 600 "$tmp"
uid=$(id -u)
status=0
pkill -TERM -u "$uid" -f "$pattern" || status=$?
[ "$status" -le 1 ] || exit 4
n=0
while pgrep -u "$uid" -f "$pattern" >/dev/null; do
  n=$((n+1))
  [ "$n" -lt 40 ] || exit 5
  sleep 0.05
done
mv -f "$tmp" "$home/.gemini/jetski-standalone-oauth-token"
if [ "$status" -eq 0 ]; then
  printf '%s\n' '{"method":"restart","reason":"python_unavailable"}'
else
  printf '%s\n' '{"method":"written","reason":"no_matching_process"}'
fi"#;
    [
        "-d", distro, "--user", user, "--", "sh", "-c", script, "wsl-sync", home, &pattern,
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn sync_wsl_home_credentials(
    account: &crate::models::Account,
    home: &std::path::Path,
) -> Result<(), String> {
    if cfg!(target_os = "windows") && extract_wsl_distro(&home.to_string_lossy()).is_some() {
        #[cfg(target_os = "windows")]
        use std::os::windows::process::CommandExt;
        let (distro, user, linux_home) = wsl_home_identity(home)?;
        let payload = String::from_utf8(
            crate::modules::integration::serialize_standalone_credentials(account)?,
        )
        .map_err(|e| e.to_string())?;
        let request = serde_json::to_vec(&serde_json::json!({
            "home": linux_home, "payload": payload, "email": account.email,
        }))
        .map_err(|e| e.to_string())?;
        if request.len() >= 1_048_576 {
            return Err("WSL credential payload is too large".to_string());
        }
        let mut cmd = std::process::Command::new("wsl.exe");
        cmd.args([
            "-d",
            &distro,
            "--user",
            &user,
            "--",
            "sh",
            "-c",
            "command -v python3 >/dev/null 2>&1 || exit 127; exec python3 -c \"$1\"",
            "wsl-sync",
            WSL_HOT_SWITCH_SCRIPT,
        ]);
        #[cfg(target_os = "windows")]
        cmd.creation_flags(0x08000000);
        let mut output = run_command_bounded(&mut cmd, Some(&request), Duration::from_secs(18))?;
        if output.status.code() == Some(127) {
            let mut fallback = std::process::Command::new("wsl.exe");
            fallback.args(build_wsl_language_server_reload_args(
                &distro,
                &user,
                &linux_home,
            ));
            #[cfg(target_os = "windows")]
            fallback.creation_flags(0x08000000);
            output = run_command_bounded(
                &mut fallback,
                Some(payload.as_bytes()),
                Duration::from_secs(6),
            )?;
        }
        let result: serde_json::Value = serde_json::from_slice(&output.stdout)
            .map_err(|_| "WSL helper returned no valid result".to_string())?;
        let method = result["method"].as_str().unwrap_or("failed");
        if !output.status.success() || !matches!(method, "hot" | "restart" | "written") {
            return Err(format!(
                "WSL credential sync failed: {}",
                result["reason"].as_str().unwrap_or("unknown")
            ));
        }
        let message = format!(
            "[WSL Sync] method={} home={} reason={}",
            method,
            home.display(),
            result["reason"].as_str().unwrap_or("verified_live_account")
        );
        if method == "hot" {
            crate::modules::logger::log_info(&message);
        } else {
            crate::modules::logger::log_warn(&message);
        }
        return crate::modules::integration::write_to_file_credentials_to_dir(
            &home.join(".gemini"),
            account,
            crate::modules::integration::FileCredentialTarget::WslCompanions,
        );
    }
    crate::modules::integration::write_to_file_credentials_to_dir(
        &home.join(".gemini"),
        account,
        crate::modules::integration::FileCredentialTarget::Shared,
    )
}

/// 在确认 `target_homes` 不超出预检放行范围后，执行 WSL 凭据写入、DB 注入与进程重载。
pub(crate) fn sync_account_to_wsl_with_resolved_homes(
    account: &crate::models::Account,
    target_homes: &[PathBuf],
    verified_scope: Option<&VerifiedWslSyncScope>,
) -> bool {
    sync_account_to_wsl_with_writer(
        account,
        target_homes,
        verified_scope,
        sync_wsl_home_credentials,
    )
}

fn sync_account_to_wsl_with_writer(
    account: &crate::models::Account,
    target_homes: &[PathBuf],
    verified_scope: Option<&VerifiedWslSyncScope>,
    mut sync_credentials: impl FnMut(&crate::models::Account, &std::path::Path) -> Result<(), String>,
) -> bool {
    static SYNC_IN_PROGRESS: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    use std::sync::atomic::Ordering;
    if SYNC_IN_PROGRESS
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        crate::modules::logger::log_warn("[WSL Sync] Another WSL switch is still running; refusing overlapping credential writes.");
        return false;
    }
    struct SyncGuard;
    impl Drop for SyncGuard {
        fn drop(&mut self) {
            SYNC_IN_PROGRESS.store(false, Ordering::Release);
        }
    }
    let _guard = SyncGuard;
    if let Some(scope) = verified_scope {
        if let Err(reason) = validate_wsl_homes_against_verified_scope(target_homes, scope) {
            crate::modules::logger::log_warn(&format!(
                "[WSL Sync] Aborting WSL sync due to target scope drift between pre-flight probe and sync: {}",
                reason
            ));
            return false;
        }
    }

    if target_homes.is_empty() {
        crate::modules::logger::log_info(
            "[WSL Sync] WSL account sync is enabled, but no running WSL user home was found.",
        );
        return false;
    }

    let mut succeeded = true;
    for wsl_home in target_homes {
        crate::modules::logger::log_info(&format!(
            "[WSL Sync] Syncing account credentials to WSL home: {}",
            wsl_home.display()
        ));

        // 1. 同步写入 WSL 下的 .gemini 凭据
        let wsl_gemini_dir = wsl_home.join(".gemini");
        if let Err(e) = sync_credentials(account, wsl_home) {
            succeeded = false;
            crate::modules::logger::log_warn(&format!(
                "[WSL Sync] Failed to write file credentials to {}: {}",
                wsl_gemini_dir.display(),
                e
            ));
            continue;
        } else {
            crate::modules::logger::log_info(&format!(
                "[WSL Sync] Successfully synced .gemini credentials to {}",
                wsl_gemini_dir.display()
            ));
        }

        // 2. 检查并注入 WSL 远程 VS Code / Antigravity Server 的 state.vscdb
        let candidate_dbs = [
            wsl_home.join(".vscode-server/data/User/globalStorage/state.vscdb"),
            wsl_home.join(".antigravity-server/data/User/globalStorage/state.vscdb"),
            wsl_home.join(".config/Antigravity/User/globalStorage/state.vscdb"),
            wsl_home.join(".config/Antigravity IDE/User/globalStorage/state.vscdb"),
        ];

        for db_path in &candidate_dbs {
            if db_path.exists() {
                let backup = db_path.with_extension("vscdb.backup");
                let _ = std::fs::copy(db_path, backup);

                if let Err(e) = crate::modules::db::inject_token(
                    db_path,
                    &account.token.access_token,
                    &account.token.refresh_token,
                    account.token.expiry_timestamp,
                    &account.email,
                    account.token.is_gcp_tos,
                    account.token.project_id.as_deref(),
                    account.token.id_token.as_deref(),
                    account.token.oauth_client_key.as_deref(),
                    Some("ide"),
                ) {
                    succeeded = false;
                    crate::modules::logger::log_warn(&format!(
                        "[WSL Sync] Failed to inject token into WSL database {}: {}",
                        db_path.display(),
                        e
                    ));
                } else {
                    crate::modules::logger::log_info(&format!(
                        "[WSL Sync] Successfully injected token into WSL database: {}",
                        db_path.display()
                    ));
                }
            }
        }
    }

    succeeded
}

struct WslSyncJob {
    sequence: u64,
    account: crate::models::Account,
    custom_home: Option<String>,
    verified_scope: Option<VerifiedWslSyncScope>,
}

fn next_wsl_sync_sequence() -> u64 {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn enqueue_wsl_sync(job: WslSyncJob, mut execute: impl FnMut(WslSyncJob)) {
    struct Queue {
        running: bool,
        latest: u64,
        pending: Option<WslSyncJob>,
    }
    static QUEUE: std::sync::Mutex<Queue> = std::sync::Mutex::new(Queue {
        running: false,
        latest: 0,
        pending: None,
    });
    {
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if job.sequence < queue.latest {
            return;
        }
        queue.latest = job.sequence;
        queue.pending = Some(job);
        if queue.running {
            drop(queue);
            crate::modules::logger::log_warn(
                "[WSL Sync] Queued the latest account until the current WSL switch finishes.",
            );
            return;
        }
        queue.running = true;
    }
    loop {
        let job = {
            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            match queue.pending.take() {
                Some(job) => job,
                None => {
                    queue.running = false;
                    return;
                }
            }
        };
        execute(job);
    }
}

fn sync_account_to_wsl_inner(job: WslSyncJob) {
    enqueue_wsl_sync(job, |job| {
        let target_homes = resolve_wsl_home_dirs(job.custom_home.as_deref());
        let _ = sync_account_to_wsl_with_resolved_homes(
            &job.account,
            &target_homes,
            job.verified_scope.as_ref(),
        );
    });
}

/// Loads current disk WSL sync settings and enforces automated caller opt-out (`Denied`) before
/// spawning background sync work. `None` remains unrestricted per disk config for manual callers.
fn load_enabled_wsl_custom_home(
    verified_scope: Option<&VerifiedWslSyncScope>,
) -> Option<Option<String>> {
    let Ok(config) = crate::modules::config::load_app_config() else {
        return None;
    };

    if !config.wsl_sync_enabled {
        return None;
    }

    if let Some(VerifiedWslSyncScope::Denied { reason }) = verified_scope {
        crate::modules::logger::log_warn(&format!(
            "[WSL Sync] Skipping WSL sync because caller did not approve WSL writes: {}",
            reason
        ));
        return None;
    }

    Some(config.wsl_custom_home)
}

/// 将账号凭据有界阻塞同步至 WSL 环境（手动入口保持无范围限制；自动切号路径使用 `_with_scope` 传入预检范围）
pub fn sync_account_to_wsl_blocking(
    account: &crate::models::Account,
    timeout: std::time::Duration,
) {
    sync_account_to_wsl_blocking_with_scope(account, timeout, None);
}

/// 将账号凭据有界阻塞同步至 WSL 环境，并显式传入本次切号预检核准的 WSL 同步作用域（用于桌面端重启重连 WSL 前确保新凭据已落盘）
pub fn sync_account_to_wsl_blocking_with_scope(
    account: &crate::models::Account,
    timeout: std::time::Duration,
    verified_scope: Option<VerifiedWslSyncScope>,
) {
    let Some(custom_home) = load_enabled_wsl_custom_home(verified_scope.as_ref()) else {
        return;
    };

    let job = WslSyncJob {
        sequence: next_wsl_sync_sequence(),
        account: account.clone(),
        custom_home,
        verified_scope,
    };
    let (tx, rx) = std::sync::mpsc::channel();

    std::thread::spawn(move || {
        sync_account_to_wsl_inner(job);
        let _ = tx.send(());
    });

    if rx.recv_timeout(timeout).is_err() {
        crate::modules::logger::log_warn(&format!(
            "[WSL Sync] Timed out waiting {:?} for WSL credential sync before IDE relaunch; continuing host switch.",
            timeout
        ));
    }
}

/// 将账号凭据异步同步至 WSL 环境（手动入口保持无范围限制；自动切号路径使用 `_with_scope` 传入预检范围）
pub fn sync_account_to_wsl(account: &crate::models::Account) {
    sync_account_to_wsl_with_scope(account, None);
}

/// 将账号凭据异步同步至 WSL 环境，并显式传入本次切号预检核准的 WSL 同步作用域（尽力而为，非阻塞）
pub fn sync_account_to_wsl_with_scope(
    account: &crate::models::Account,
    verified_scope: Option<VerifiedWslSyncScope>,
) {
    let Some(custom_home) = load_enabled_wsl_custom_home(verified_scope.as_ref()) else {
        return;
    };

    let job = WslSyncJob {
        sequence: next_wsl_sync_sequence(),
        account: account.clone(),
        custom_home,
        verified_scope,
    };
    std::thread::spawn(move || sync_account_to_wsl_inner(job));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_wsl_distro_cases() {
        assert_eq!(
            extract_wsl_distro(r"\\wsl.localhost\Ubuntu\home\user\.gemini"),
            Some("Ubuntu".to_string())
        );
        assert_eq!(
            extract_wsl_distro(r"\\wsl$\Debian\home\alice"),
            Some("Debian".to_string())
        );
        assert_eq!(
            extract_wsl_distro(r"\\?\UNC\wsl.localhost\Ubuntu-24.04\home\bob"),
            Some("Ubuntu-24.04".to_string())
        );
        assert_eq!(
            extract_wsl_distro("//wsl.localhost/Arch/home/user"),
            Some("Arch".to_string())
        );
        assert_eq!(extract_wsl_distro(r"C:\Users\User\.gemini"), None);
    }

    #[test]
    fn test_parse_running_wsl_output_utf16() {
        // 构造 UTF-16LE 字节流模拟 Windows 下 wsl.exe 输出
        let sample = "\u{feff}Ubuntu\r\nDebian\r\n";
        let utf16_bytes: Vec<u8> = sample
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();

        assert!(parse_running_wsl_output(&utf16_bytes, "Ubuntu"));
        assert!(parse_running_wsl_output(&utf16_bytes, "ubuntu"));
        assert!(parse_running_wsl_output(&utf16_bytes, "Debian"));
        assert!(!parse_running_wsl_output(&utf16_bytes, "Fedora"));
    }

    #[test]
    fn test_parse_running_wsl_output_utf8() {
        let sample = "Ubuntu\nDebian\n";
        assert!(parse_running_wsl_output(sample.as_bytes(), "Ubuntu"));
        assert!(parse_running_wsl_output(sample.as_bytes(), "debian"));
        assert!(!parse_running_wsl_output(sample.as_bytes(), "Arch"));
    }

    #[test]
    fn test_extract_distro_names() {
        let sample = "\u{feff}Ubuntu-22.04\r\nopenSUSE\r\n";
        let utf16_bytes: Vec<u8> = sample
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        let names = extract_distro_names_from_output(&utf16_bytes);
        assert_eq!(names, vec!["Ubuntu-22.04", "openSUSE"]);
    }

    #[test]
    fn test_build_wsl_language_server_reload_args() {
        let args = build_wsl_language_server_reload_args("Ubuntu-24.04", "u", "/home/u");
        assert_eq!(
            &args[..7],
            &["-d", "Ubuntu-24.04", "--user", "u", "--", "sh", "-c"]
        );
        let shell_cmd = &args[7];
        assert!(shell_cmd.contains("pkill -TERM -u"));
        assert!(shell_cmd.contains("flock -w 2"));
        assert!(shell_cmd.contains("mv -f"));
        assert!(!shell_cmd.contains("|| true"));
        assert!(!shell_cmd.contains("killall"));
        let pattern = &args[10];
        let re = regex::Regex::new(pattern).expect("pkill ERE pattern should compile");

        assert!(re.is_match("/home/u/.antigravity-server/bin/1.0/language_server_linux_x64"));
        assert!(re.is_match("/home/u/.config/Antigravity/bin/language_server"));
        assert!(re.is_match("/home/u/.antigravity-server/bin/agy --serve"));
        assert!(re.is_match("/home/u/.antigravity-server/bin/agy"));
        assert!(re.is_match(
            "/home/u/.vscode-server/extensions/google.geminicodeassist-2.0/language_server"
        ));

        assert!(
            re.is_match("/home/u/.gemini/bin/agy --hub --hub-port=123 --app_data_dir=antigravity")
        );
        assert!(
            re.is_match("/home/u/.gemini/bin/agy --app_data_dir=antigravity --hub --hub-port=123")
        );
        assert!(!re.is_match("/home/other/.gemini/bin/agy --hub --app_data_dir=antigravity"));
        assert!(!re.is_match("/home/u/.gemini/bin/agy --serve"));
        assert!(!re.is_match("/home/u/.gemini/bin/agy --hub --app_data_dir=gemini"));
        assert!(!re.is_match("/home/u/.gemini/bin/agy --hub --app_data_dir=antigravity-other"));
        assert!(!re.is_match(shell_cmd));
        assert!(!re.is_match("/home/u/.vscode-server/extensions/elixir-ls/language_server.sh"));
        assert!(!re.is_match("/home/u/antigravity-docs/pedagogy"));
    }

    #[test]
    fn test_collect_distro_user_homes_stops_after_first_matching_prefix() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let first_prefix = tmp.path().join("wsl_localhost_home");
        let second_prefix = tmp.path().join("wsl_dollar_home");

        std::fs::create_dir_all(first_prefix.join("alice")).unwrap();
        std::fs::create_dir_all(first_prefix.join(".cache")).unwrap();
        std::fs::create_dir_all(first_prefix.join("lost+found")).unwrap();
        std::fs::create_dir_all(second_prefix.join("alice")).unwrap();

        let homes = collect_distro_user_homes(&[first_prefix.clone(), second_prefix.clone()]);
        assert_eq!(homes, vec![first_prefix.join("alice")]);

        // Falls back to the second prefix when the first prefix has no valid user dirs.
        let empty_prefix = tmp.path().join("empty_home");
        std::fs::create_dir_all(empty_prefix.join(".hidden")).unwrap();
        let fallback = collect_distro_user_homes(&[empty_prefix, second_prefix.clone()]);
        assert_eq!(fallback, vec![second_prefix.join("alice")]);
    }

    #[test]
    fn test_wsl_home_identity_is_pinned_to_user_home() {
        for path in [
            r"\\wsl.localhost\Ubuntu\home\alice",
            r"\\wsl$\Ubuntu\home\alice",
            r"\\?\UNC\wsl.localhost\Ubuntu\home\alice",
        ] {
            assert_eq!(
                wsl_home_identity(std::path::Path::new(path)).unwrap(),
                (
                    "Ubuntu".to_string(),
                    "alice".to_string(),
                    "/home/alice".to_string()
                )
            );
        }
        assert_eq!(
            wsl_home_identity(std::path::Path::new(r"\\wsl$\Debian\root")).unwrap(),
            (
                "Debian".to_string(),
                "root".to_string(),
                "/root".to_string()
            )
        );
        for path in [
            r"C:\Users\local",
            r"\\wsl$\Ubuntu\home\..",
            r"\\wsl$\Ubuntu\home\alice\project",
            r"\\wsl$\Ubuntu\home\bad;name",
        ] {
            assert!(wsl_home_identity(std::path::Path::new(path)).is_err());
        }
    }

    #[test]
    fn test_resolve_wsl_sync_target_with_custom_and_fallback_rules() {
        use std::cell::Cell;

        let path_checks = Cell::new(0usize);
        let reset_checks = || path_checks.set(0);

        // Blank / missing custom_home -> AllRunningDistros
        assert_eq!(
            resolve_wsl_sync_target_with(None, |_| true, |_| true),
            WslSyncTarget::AllRunningDistros
        );
        assert_eq!(
            resolve_wsl_sync_target_with(Some(""), |_| true, |_| true),
            WslSyncTarget::AllRunningDistros
        );
        assert_eq!(
            resolve_wsl_sync_target_with(Some("   "), |_| true, |_| true),
            WslSyncTarget::AllRunningDistros
        );

        // Running WSL UNC home + existing path -> CustomWslHome
        reset_checks();
        assert_eq!(
            resolve_wsl_sync_target_with(
                Some(r" \\wsl.localhost\Ubuntu-24.04\home\dev "),
                |d| d.eq_ignore_ascii_case("Ubuntu-24.04"),
                |p| {
                    path_checks.set(path_checks.get() + 1);
                    p == std::path::Path::new(r"\\wsl.localhost\Ubuntu-24.04\home\dev")
                }
            ),
            WslSyncTarget::CustomWslHome {
                distro: "Ubuntu-24.04".to_string(),
                path: PathBuf::from(r"\\wsl.localhost\Ubuntu-24.04\home\dev"),
            }
        );
        assert_eq!(path_checks.get(), 1);

        // Stopped WSL UNC home -> AllRunningDistros and never probes UNC path
        reset_checks();
        assert_eq!(
            resolve_wsl_sync_target_with(
                Some(r"\\wsl.localhost\StoppedDistro\home\dev"),
                |d| d.eq_ignore_ascii_case("RunningDistro"),
                |_| {
                    path_checks.set(path_checks.get() + 1);
                    true
                }
            ),
            WslSyncTarget::AllRunningDistros
        );
        assert_eq!(
            path_checks.get(),
            0,
            "stopped WSL distro UNC path must never be probed"
        );

        // Running WSL UNC home + missing path -> falls back to AllRunningDistros
        reset_checks();
        assert_eq!(
            resolve_wsl_sync_target_with(
                Some(r"\\wsl.localhost\Ubuntu-24.04\home\missing"),
                |d| d.eq_ignore_ascii_case("Ubuntu-24.04"),
                |_| {
                    path_checks.set(path_checks.get() + 1);
                    false
                }
            ),
            WslSyncTarget::AllRunningDistros
        );
        assert_eq!(path_checks.get(), 1);

        // Non-WSL local path -> CustomLocalPath when existing, AllRunningDistros when missing
        assert_eq!(
            resolve_wsl_sync_target_with(Some(r"C:\Temp\wsl_home"), |_| false, |_| true),
            WslSyncTarget::CustomLocalPath(PathBuf::from(r"C:\Temp\wsl_home"))
        );
        assert_eq!(
            resolve_wsl_sync_target_with(Some(r"C:\Temp\missing_home"), |_| true, |_| false),
            WslSyncTarget::AllRunningDistros
        );
    }

    #[test]
    fn test_validate_wsl_homes_against_verified_scope_blocks_drift() {
        let custom_unc = PathBuf::from(r"\\wsl.localhost\DistroA\home\dev");
        let pinned_unc = VerifiedWslSyncScope::PinnedCustomHome {
            path: custom_unc.clone(),
            verified_distros_lower: HashSet::from(["distroa".to_string()]),
        };
        assert!(validate_wsl_homes_against_verified_scope(&[], &pinned_unc).is_ok());
        assert!(validate_wsl_homes_against_verified_scope(
            std::slice::from_ref(&custom_unc),
            &pinned_unc
        )
        .is_ok());
        assert!(validate_wsl_homes_against_verified_scope(
            &[PathBuf::from(r"\\wsl.localhost\DistroB\home\alice")],
            &pinned_unc
        )
        .is_err());
        assert!(validate_wsl_homes_against_verified_scope(
            &[PathBuf::from(r"\\wsl.localhost\DistroA\home\other")],
            &pinned_unc
        )
        .is_err());
        assert!(validate_wsl_homes_against_verified_scope(
            &[
                custom_unc,
                PathBuf::from(r"\\wsl.localhost\DistroB\home\alice")
            ],
            &pinned_unc
        )
        .is_err());

        let local_custom = PathBuf::from(r"C:\Temp\wsl_home");
        let pinned_local = VerifiedWslSyncScope::PinnedCustomHome {
            path: local_custom.clone(),
            verified_distros_lower: HashSet::new(),
        };
        assert!(validate_wsl_homes_against_verified_scope(&[local_custom], &pinned_local).is_ok());
        assert!(validate_wsl_homes_against_verified_scope(
            &[PathBuf::from(r"\\wsl.localhost\DistroB\home\alice")],
            &pinned_local
        )
        .is_err());
        assert!(validate_wsl_homes_against_verified_scope(
            &[PathBuf::from(r"C:\Temp\other")],
            &pinned_local
        )
        .is_err());

        let verified_set =
            VerifiedWslSyncScope::VerifiedDistrosOnly(HashSet::from(["distroa".to_string()]));
        assert!(validate_wsl_homes_against_verified_scope(
            &[PathBuf::from(r"\\wsl.localhost\DistroA\home\alice")],
            &verified_set
        )
        .is_ok());
        assert!(validate_wsl_homes_against_verified_scope(
            &[
                PathBuf::from(r"\\wsl.localhost\DistroA\home\alice"),
                PathBuf::from(r"\\wsl.localhost\DistroC\home\bob")
            ],
            &verified_set
        )
        .is_err());
        assert!(validate_wsl_homes_against_verified_scope(
            &[PathBuf::from(r"C:\Temp\wsl_home")],
            &verified_set
        )
        .is_err());
    }

    fn test_account() -> crate::models::Account {
        let token = crate::models::TokenData::new(
            "offline_access".to_string(),
            "offline_refresh".to_string(),
            3600,
            Some("offline@example.com".to_string()),
            None,
            None,
            false,
            None,
        )
        .with_oauth_client_key(Some(
            crate::modules::oauth::BUILTIN_UNIFIED_CLIENT_KEY.to_string(),
        ));
        crate::models::Account::new(
            "offline".to_string(),
            "offline@example.com".to_string(),
            token,
        )
    }

    #[test]
    fn test_stateful_sync_rejects_scope_before_writer_and_reports_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let account = test_account();
        let denied = VerifiedWslSyncScope::Denied {
            reason: "offline denial".to_string(),
        };
        assert!(!sync_account_to_wsl_with_writer(
            &account,
            std::slice::from_ref(&home),
            Some(&denied),
            |_, _| panic!("scope rejection must precede RPC and disk writes")
        ));
        assert!(!sync_account_to_wsl_with_writer(
            &account,
            std::slice::from_ref(&home),
            None,
            |_, _| Err("restart failed".to_string())
        ));
        assert!(!home.join(".gemini").exists());
    }

    #[test]
    fn test_stateful_sync_prevents_overlapping_writes_without_waiting() {
        let tmp = tempfile::tempdir().unwrap();
        let account = test_account();
        let homes = vec![tmp.path().to_path_buf()];
        let start = std::time::Instant::now();
        assert!(sync_account_to_wsl_with_writer(
            &account,
            &homes,
            None,
            |_, _| {
                assert!(!sync_account_to_wsl_with_writer(
                    &account,
                    &homes,
                    None,
                    |_, _| panic!("overlapping sync must not write credentials")
                ));
                Ok(())
            }
        ));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(sync_account_to_wsl_with_writer(
            &account,
            &homes,
            None,
            |_, _| Ok(())
        ));
    }

    #[test]
    fn test_stateful_wsl_queue_keeps_latest_request_and_rejects_late_old_workers() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("latest-account");
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let make_job = |sequence, id: &str| {
            let mut account = test_account();
            account.id = id.to_string();
            WslSyncJob {
                sequence,
                account,
                custom_home: None,
                verified_scope: None,
            }
        };
        let first_sequence = next_wsl_sync_sequence();
        let older_sequence = next_wsl_sync_sequence();
        let latest_sequence = next_wsl_sync_sequence();
        let first = make_job(first_sequence, "first");
        let output = path.clone();
        let worker = std::thread::spawn(move || {
            enqueue_wsl_sync(first, |job| {
                if job.sequence == first_sequence {
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                }
                std::fs::write(&output, job.account.id).unwrap();
            });
            done_tx.send(()).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        enqueue_wsl_sync(make_job(latest_sequence, "latest"), |_| {
            panic!("queued work runs on the active worker")
        });
        enqueue_wsl_sync(make_job(older_sequence, "obsolete"), |_| {
            panic!("old worker must not overwrite latest request")
        });
        release_tx.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "latest");
        enqueue_wsl_sync(make_job(first_sequence, "stale"), |_| {
            panic!("completed newer request supersedes stale work")
        });
        enqueue_wsl_sync(make_job(next_wsl_sync_sequence(), "next"), |_| {});
    }

    #[cfg(unix)]
    #[test]
    fn test_wsl_companions_preserve_token_aliases_and_serialization() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let gemini = tmp.path().join(".gemini");
        std::fs::create_dir_all(&gemini).unwrap();
        let account = test_account();
        let payload =
            crate::modules::integration::serialize_standalone_credentials(&account).unwrap();
        let token_path = gemini.join("jetski-standalone-oauth-token");
        std::fs::write(&token_path, &payload).unwrap();
        for alias in [
            "oauth_creds.json",
            "google_accounts.json",
            "plugin-secrets.json",
        ] {
            symlink("jetski-standalone-oauth-token", gemini.join(alias)).unwrap();
        }
        crate::modules::integration::write_to_file_credentials_to_dir(
            &gemini,
            &account,
            crate::modules::integration::FileCredentialTarget::WslCompanions,
        )
        .unwrap();
        assert_eq!(std::fs::read(&token_path).unwrap(), payload);
        for alias in [
            "oauth_creds.json",
            "google_accounts.json",
            "plugin-secrets.json",
        ] {
            assert_eq!(
                std::fs::read_link(gemini.join(alias)).unwrap(),
                PathBuf::from("jetski-standalone-oauth-token")
            );
        }
        let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(value["unified"], true);
        assert!(value.get("id_token").is_none());
        let mut legacy = account.clone();
        legacy.token.oauth_client_key = None;
        let legacy_value: serde_json::Value = serde_json::from_slice(
            &crate::modules::integration::serialize_standalone_credentials(&legacy).unwrap(),
        )
        .unwrap();
        assert!(legacy_value.get("unified").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn test_bounded_command_times_out_when_child_never_reads_credentials() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "exec sleep 5"]);
        let start = std::time::Instant::now();
        assert!(run_command_bounded(
            &mut cmd,
            Some(&vec![b'x'; 1_048_576]),
            Duration::from_millis(150)
        )
        .is_err());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn test_wsl_hot_switch_offline_python_regressions() {
        let mut cmd = std::process::Command::new("python3");
        cmd.env("PYTHONDONTWRITEBYTECODE", "1");
        cmd.arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/wsl_hot_switch_test.py"),
        );
        let output = run_command_bounded(&mut cmd, None, Duration::from_secs(30)).unwrap();
        assert!(
            output.status.success(),
            "offline hot-switch tests failed: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn test_verified_wsl_sync_scope_denied_blocks_sync_even_when_config_enabled() {
        let _sandbox = crate::modules::config::TestDataDirGuard::new("wsl_sync_denied");
        let wsl_home = _sandbox.dir.join("simulated_wsl_home");
        std::fs::create_dir_all(&wsl_home).unwrap();

        let mut cfg = crate::modules::config::load_app_config().unwrap();
        cfg.wsl_sync_enabled = true;
        cfg.wsl_custom_home = Some(wsl_home.to_string_lossy().to_string());
        crate::modules::config::save_app_config(&cfg).unwrap();

        let now = chrono::Utc::now().timestamp();
        let token = crate::models::TokenData {
            channel_tokens: None,
            access_token: "at_denied_test".to_string(),
            refresh_token: "1//rt_denied_test".to_string(),
            expires_in: 3600,
            expiry_timestamp: now + 3600,
            token_type: "Bearer".to_string(),
            email: Some("denied@test.com".to_string()),
            project_id: None,
            oauth_client_key: None,
            session_id: None,
            is_gcp_tos: false,
            id_token: None,
        };
        let account = crate::models::Account::new(
            "denied_test".to_string(),
            "denied@test.com".to_string(),
            token,
        );

        let denied = VerifiedWslSyncScope::Denied {
            reason: "WSL sync was disabled during auto-switch pre-flight".to_string(),
        };
        assert!(validate_wsl_homes_against_verified_scope(
            std::slice::from_ref(&wsl_home),
            &denied
        )
        .is_err());
        assert!(!sync_account_to_wsl_with_resolved_homes(
            &account,
            std::slice::from_ref(&wsl_home),
            Some(&denied)
        ));
        assert!(!wsl_home.join(".gemini").exists());

        // Blocking entrypoint must also refuse to fall back to unrestricted disk config sync.
        sync_account_to_wsl_blocking_with_scope(
            &account,
            std::time::Duration::from_secs(2),
            Some(denied),
        );
        assert!(
            !wsl_home
                .join(".gemini/jetski-standalone-oauth-token")
                .exists(),
            "Denied automated scope must not write WSL credentials when disk config flips enabled"
        );

        // Manual callers pass `None`, which remains permitted to sync per disk config.
        sync_account_to_wsl_blocking_with_scope(&account, std::time::Duration::from_secs(2), None);
        assert!(
            wsl_home
                .join(".gemini/jetski-standalone-oauth-token")
                .exists(),
            "Manual None scope must continue honoring disk wsl_sync_enabled = true"
        );
    }
}
