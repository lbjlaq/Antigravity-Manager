use crate::models::{Account, ActiveClientsStatus, QuotaData};
use crate::modules::{account, config, logger, process};
use once_cell::sync::Lazy;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Instant;

/// 自动热切换防抖/冷却时间：60 秒（按目标客户端独立计冷却）
const AUTO_SWITCH_COOLDOWN_SECS: u64 = 60;

/// 记录各目标客户端上次自动热切换时间戳，避免因瞬时错误或网络波动引发震荡连续换号
static LAST_AUTO_SWITCH_BY_TARGET: Lazy<Mutex<HashMap<String, Instant>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static AUTO_SWITCH_RUN_LOCK: Lazy<tokio::sync::Mutex<()>> =
    Lazy::new(|| tokio::sync::Mutex::new(()));

/// 规范化自动切换目标客户端列表，保底顺序 classic -> ide -> acp -> agy，空配置回退 ["classic"]
pub fn normalize_auto_switch_targets(raw: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    for item in raw {
        match item.trim().to_lowercase().as_str() {
            "classic" => {
                seen.insert("classic");
            }
            "ide" => {
                seen.insert("ide");
            }
            "acp" | "plugin" | "ide-plugin" => {
                seen.insert("acp");
            }
            "agy" | "cli" => {
                seen.insert("agy");
            }
            _ => {}
        }
    }
    if seen.is_empty() {
        return crate::models::config::default_classic_auto_switch_targets();
    }
    ["classic", "ide", "acp", "agy"]
        .into_iter()
        .filter(|t| seen.contains(t))
        .map(str::to_string)
        .collect()
}

fn target_display_name(target: &str) -> &'static str {
    match target {
        "classic" => "经典款",
        "ide" => "Antigravity IDE",
        "acp" => "IDE 插件 (ACP)",
        "agy" => "agy CLI",
        _ => "Antigravity",
    }
}

fn is_target_cooldown_active(target: &str) -> bool {
    let guard = LAST_AUTO_SWITCH_BY_TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard
        .get(target)
        .is_some_and(|t| t.elapsed().as_secs() < AUTO_SWITCH_COOLDOWN_SECS)
}

fn record_target_switch_now(target: &str) {
    let mut guard = LAST_AUTO_SWITCH_BY_TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert(target.to_string(), Instant::now());
}

#[cfg(test)]
type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum WslAgyStatus {
    SafeIdle(crate::modules::wsl_sync::VerifiedWslSyncScope),
    ActiveInDistro(String),
    ProbeUnavailable(String),
}

#[cfg(test)]
type PreWriteCheckFn = Box<
    dyn FnOnce() -> Result<Option<crate::modules::wsl_sync::VerifiedWslSyncScope>, String> + Send,
>;

#[cfg(test)]
trait AutoSwitchTestSeam: Send + Sync {
    fn load_app_config(&self) -> Result<crate::models::AppConfig, String>;
    fn is_antigravity_running(&self, client: Option<&str>) -> bool;
    fn is_process_running_by_name(&self, name: &str) -> bool;
    fn probe_wsl_agy_status(&self, _custom_home: Option<&str>) -> WslAgyStatus {
        WslAgyStatus::SafeIdle(
            crate::modules::wsl_sync::VerifiedWslSyncScope::VerifiedDistrosOnly(HashSet::new()),
        )
    }
    fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String>;
    fn list_accounts(&self) -> Result<Vec<Account>, String>;
    fn switch_account<'a>(
        &'a self,
        account_id: &'a str,
        target: Option<&'a str>,
        integration: &'a crate::modules::integration::SystemManager,
        pre_write_check: PreWriteCheckFn,
    ) -> BoxFuture<'a, Result<(), String>>;
}

#[cfg(test)]
static TEST_AUTO_SWITCH_SEAM: Lazy<Mutex<Option<std::sync::Arc<dyn AutoSwitchTestSeam>>>> =
    Lazy::new(|| Mutex::new(None));

#[cfg(test)]
fn clear_target_cooldowns_for_test() {
    let mut guard = LAST_AUTO_SWITCH_BY_TARGET
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.clear();
}

#[cfg(test)]
struct TestSeamGuard;

#[cfg(test)]
impl Drop for TestSeamGuard {
    fn drop(&mut self) {
        let mut guard = TEST_AUTO_SWITCH_SEAM
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = None;
        clear_target_cooldowns_for_test();
    }
}

#[cfg(test)]
fn install_test_seam(seam: std::sync::Arc<dyn AutoSwitchTestSeam>) -> TestSeamGuard {
    clear_target_cooldowns_for_test();
    let mut guard = TEST_AUTO_SWITCH_SEAM
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(seam);
    TestSeamGuard
}

#[cfg(not(test))]
#[derive(Clone)]
struct RuntimeEnv;

#[cfg(not(test))]
impl RuntimeEnv {
    #[inline]
    fn current() -> Self {
        Self
    }

    #[inline]
    fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
        config::load_app_config()
    }

    #[inline]
    fn is_antigravity_running(&self, client: Option<&str>) -> bool {
        process::is_antigravity_running(client)
    }

    #[inline]
    fn is_process_running_by_name(&self, name: &str) -> bool {
        process::is_process_running_by_name(name)
    }

    #[inline]
    fn probe_wsl_agy_status(&self, custom_home: Option<&str>) -> WslAgyStatus {
        probe_wsl_agy_status_live(custom_home)
    }

    #[inline]
    fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
        account::detect_active_clients_status()
    }

    #[inline]
    fn list_accounts(&self) -> Result<Vec<Account>, String> {
        account::list_accounts()
    }

    #[inline]
    async fn switch_account<F>(
        &self,
        account_id: &str,
        target: Option<&str>,
        integration: &crate::modules::integration::SystemManager,
        pre_write_check: F,
    ) -> Result<(), String>
    where
        F: FnOnce() -> Result<Option<crate::modules::wsl_sync::VerifiedWslSyncScope>, String>
            + Send,
    {
        account::switch_account_with_pre_write_check(
            account_id,
            target,
            integration,
            pre_write_check,
        )
        .await
    }
}

#[cfg(test)]
#[derive(Clone)]
struct RuntimeEnv {
    seam: Option<std::sync::Arc<dyn AutoSwitchTestSeam>>,
}

#[cfg(test)]
impl RuntimeEnv {
    fn current() -> Self {
        let seam = TEST_AUTO_SWITCH_SEAM
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Self { seam }
    }

    fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
        match self.seam {
            Some(ref seam) => seam.load_app_config(),
            None => config::load_app_config(),
        }
    }

    fn is_antigravity_running(&self, client: Option<&str>) -> bool {
        match self.seam {
            Some(ref seam) => seam.is_antigravity_running(client),
            None => process::is_antigravity_running(client),
        }
    }

    fn is_process_running_by_name(&self, name: &str) -> bool {
        match self.seam {
            Some(ref seam) => seam.is_process_running_by_name(name),
            None => process::is_process_running_by_name(name),
        }
    }

    fn probe_wsl_agy_status(&self, custom_home: Option<&str>) -> WslAgyStatus {
        match self.seam {
            Some(ref seam) => seam.probe_wsl_agy_status(custom_home),
            None => probe_wsl_agy_status_live(custom_home),
        }
    }

    fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
        match self.seam {
            Some(ref seam) => seam.detect_active_clients_status(),
            None => account::detect_active_clients_status(),
        }
    }

    fn list_accounts(&self) -> Result<Vec<Account>, String> {
        match self.seam {
            Some(ref seam) => seam.list_accounts(),
            None => account::list_accounts(),
        }
    }

    async fn switch_account<F>(
        &self,
        account_id: &str,
        target: Option<&str>,
        integration: &crate::modules::integration::SystemManager,
        pre_write_check: F,
    ) -> Result<(), String>
    where
        F: FnOnce() -> Result<Option<crate::modules::wsl_sync::VerifiedWslSyncScope>, String>
            + Send
            + 'static,
    {
        match self.seam {
            Some(ref seam) => {
                seam.switch_account(account_id, target, integration, Box::new(pre_write_check))
                    .await
            }
            None => {
                account::switch_account_with_pre_write_check(
                    account_id,
                    target,
                    integration,
                    pre_write_check,
                )
                .await
            }
        }
    }
}

fn target_touches_shared_agy_keyring(target: &str) -> bool {
    // In `modules/integration.rs`, `classic` (v2.0+ / default Keyring path), `ide` (2.6.0+ Keyring
    // sync), and `agy` all write to the shared system credential store (`gemini` / `antigravity`
    // across macOS Keychain, Windows Credential Manager, and Linux Secret Service). Only `acp`
    // uses isolated `acp_token.json` (and macOS `antigravity-acp`).
    matches!(target, "classic" | "ide" | "agy")
}

fn target_conflicts_with_active_agy_for_os(
    target: &str,
    wsl_sync_enabled: bool,
    is_windows: bool,
) -> bool {
    // On Windows with `wsl_sync_enabled = true`, `account::switch_account(..., Some("acp"), ...)`
    // sees `handles_wsl_sync(Some("acp")) == false` and falls back to `wsl_sync::sync_account_to_wsl`,
    // which writes `.gemini/jetski-standalone-oauth-token`, `antigravity/antigravity-oauth-token`,
    // `oauth_creds.json`, `google_accounts.json`, injects WSL IDE `state.vscdb`, and reloads WSL
    // `language_server` / `agy` processes (intersecting #4240).
    target_touches_shared_agy_keyring(target) || (is_windows && wsl_sync_enabled && target == "acp")
}

fn target_conflicts_with_active_agy(target: &str, wsl_sync_enabled: bool) -> bool {
    target_conflicts_with_active_agy_for_os(target, wsl_sync_enabled, cfg!(target_os = "windows"))
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const WSL_AGY_PROC_PROBE_SCRIPT: &str = "for p in /proc/[0-9]*; do [ \"$p\" = \"/proc/$$\" ] && continue; c=$(cat \"$p/comm\" 2>/dev/null) || continue; [ \"$c\" = \"agy\" ] && exit 0; a0=$(tr '\\0' '\\n' < \"$p/cmdline\" 2>/dev/null | head -n 1); case \"$a0\" in agy|*/agy) exit 0 ;; esac; done; exit 1\n";

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn normalize_running_wsl_distros(running_distros: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for distro in running_distros {
        let trimmed = distro.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("docker-desktop-data") {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            normalized.push(trimmed.to_string());
        }
    }
    normalized
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
enum WslDistroProbeOutcome {
    SafeIdle,
    ActiveInDistro(String),
    ProbeUnavailable(String),
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn resolve_wsl_probe_plan_with<FExists>(
    running_distros: &[String],
    custom_home: Option<&str>,
    path_exists: FExists,
) -> (Vec<String>, crate::modules::wsl_sync::VerifiedWslSyncScope)
where
    FExists: Fn(&std::path::Path) -> bool,
{
    let normalized = normalize_running_wsl_distros(running_distros);
    let normalized_lower: HashSet<String> =
        normalized.iter().map(|d| d.to_ascii_lowercase()).collect();
    let target = crate::modules::wsl_sync::resolve_wsl_sync_target_with(
        custom_home,
        |distro| {
            normalized
                .iter()
                .any(|running| running.eq_ignore_ascii_case(distro))
        },
        path_exists,
    );

    match target {
        crate::modules::wsl_sync::WslSyncTarget::CustomWslHome { distro, path } => {
            if let Some(canonical) = normalized
                .iter()
                .find(|running| running.eq_ignore_ascii_case(&distro))
                .cloned()
            {
                let mut verified_distros_lower = HashSet::new();
                verified_distros_lower.insert(canonical.to_ascii_lowercase());
                return (
                    vec![canonical],
                    crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
                        path,
                        verified_distros_lower,
                    },
                );
            }
            (
                normalized,
                crate::modules::wsl_sync::VerifiedWslSyncScope::VerifiedDistrosOnly(
                    normalized_lower,
                ),
            )
        }
        crate::modules::wsl_sync::WslSyncTarget::CustomLocalPath(path) => (
            normalized,
            crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
                path,
                verified_distros_lower: normalized_lower,
            },
        ),
        crate::modules::wsl_sync::WslSyncTarget::AllRunningDistros => (
            normalized,
            crate::modules::wsl_sync::VerifiedWslSyncScope::VerifiedDistrosOnly(normalized_lower),
        ),
    }
}

#[cfg(test)]
fn select_wsl_distros_to_probe_with<FExists>(
    running_distros: &[String],
    custom_home: Option<&str>,
    path_exists: FExists,
) -> Vec<String>
where
    FExists: Fn(&std::path::Path) -> bool,
{
    resolve_wsl_probe_plan_with(running_distros, custom_home, path_exists).0
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn interpret_wsl_distro_probe_outcome(
    distro: &str,
    exit_code: Option<i32>,
) -> WslDistroProbeOutcome {
    match exit_code {
        Some(0) => WslDistroProbeOutcome::ActiveInDistro(distro.to_string()),
        Some(1) => WslDistroProbeOutcome::SafeIdle,
        Some(code) => WslDistroProbeOutcome::ProbeUnavailable(format!(
            "WSL process probe exited with status {} in distro '{}'",
            code, distro
        )),
        None => WslDistroProbeOutcome::ProbeUnavailable(format!(
            "WSL process probe timed out or terminated in distro '{}'",
            distro
        )),
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn probe_wsl_agy_status_with<FList, FExists, FProbe>(
    custom_home: Option<&str>,
    list_running_distros: FList,
    path_exists: FExists,
    mut probe_distro: FProbe,
) -> WslAgyStatus
where
    FList: FnOnce() -> Result<Vec<String>, String>,
    FExists: Fn(&std::path::Path) -> bool,
    FProbe: FnMut(&str) -> Result<Option<i32>, String>,
{
    let running = match list_running_distros() {
        Ok(distros) => distros,
        Err(e) => return WslAgyStatus::ProbeUnavailable(e),
    };

    let (targets, verified_scope) = resolve_wsl_probe_plan_with(&running, custom_home, path_exists);

    for distro in targets {
        let outcome = match probe_distro(&distro) {
            Ok(code) => interpret_wsl_distro_probe_outcome(&distro, code),
            Err(e) => {
                WslDistroProbeOutcome::ProbeUnavailable(format!("distro '{}': {}", distro, e))
            }
        };
        match outcome {
            WslDistroProbeOutcome::SafeIdle => {}
            WslDistroProbeOutcome::ActiveInDistro(active_distro) => {
                return WslAgyStatus::ActiveInDistro(active_distro);
            }
            WslDistroProbeOutcome::ProbeUnavailable(reason) => {
                return WslAgyStatus::ProbeUnavailable(reason);
            }
        }
    }

    WslAgyStatus::SafeIdle(verified_scope)
}

#[cfg(target_os = "windows")]
fn run_wsl_command_bounded(
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    timeout: std::time::Duration,
) -> Result<std::process::Output, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let mut cmd = std::process::Command::new("wsl.exe");
    cmd.args(args);
    cmd.creation_flags(CREATE_NO_WINDOW);
    crate::modules::wsl_sync::run_command_bounded(&mut cmd, stdin_bytes, timeout)
        .map_err(|e| format!("wsl.exe {}", e))
}

#[cfg(target_os = "windows")]
fn probe_wsl_agy_status_live(custom_home: Option<&str>) -> WslAgyStatus {
    probe_wsl_agy_status_with(
        custom_home,
        || {
            let list_out = run_wsl_command_bounded(
                &["--list", "--running", "--quiet"],
                None,
                std::time::Duration::from_secs(2),
            )?;
            if !list_out.status.success() {
                return Err(format!(
                    "wsl.exe --list --running exited with status {:?}",
                    list_out.status.code()
                ));
            }
            Ok(crate::modules::wsl_sync::extract_distro_names_from_output(
                &list_out.stdout,
            ))
        },
        |p| p.exists(),
        |distro| {
            let out = run_wsl_command_bounded(
                &["-d", distro, "--", "sh", "-s"],
                Some(WSL_AGY_PROC_PROBE_SCRIPT.as_bytes()),
                std::time::Duration::from_millis(1500),
            )?;
            Ok(out.status.code())
        },
    )
}

#[cfg(not(target_os = "windows"))]
fn probe_wsl_agy_status_live(_custom_home: Option<&str>) -> WslAgyStatus {
    WslAgyStatus::SafeIdle(
        crate::modules::wsl_sync::VerifiedWslSyncScope::VerifiedDistrosOnly(HashSet::new()),
    )
}

const PRE_WRITE_ABORT_PREFIX: &str = "__AUTO_SWITCH_PRE_WRITE_ABORT__:";

fn check_active_agy_block_reason(
    runtime: &RuntimeEnv,
    target: &str,
    wsl_sync_enabled: bool,
    wsl_custom_home: Option<&str>,
) -> Result<crate::modules::wsl_sync::VerifiedWslSyncScope, String> {
    if target_conflicts_with_active_agy(target, wsl_sync_enabled)
        && runtime.is_process_running_by_name("agy")
    {
        return Err("active host agy CLI session detected".to_string());
    }

    // Fail closed when WSL sync is enabled: Windows host `sysinfo` cannot reliably observe Linux
    // `agy` processes running inside WSL distros, yet switching writes WSL credentials / IDE DBs
    // and sends reload signals (`pkill`) to WSL processes.
    if wsl_sync_enabled {
        match runtime.probe_wsl_agy_status(wsl_custom_home) {
            WslAgyStatus::SafeIdle(verified_scope) => return Ok(verified_scope),
            WslAgyStatus::ActiveInDistro(distro) => {
                return Err(format!(
                    "active agy CLI session detected inside WSL distro '{}'",
                    distro
                ));
            }
            WslAgyStatus::ProbeUnavailable(reason) => {
                return Err(format!(
                    "WSL sync is enabled and WSL active-agy safety check is unavailable ({}); conservatively skipping auto-switch",
                    reason
                ));
            }
        }
    }

    Ok(crate::modules::wsl_sync::VerifiedWslSyncScope::Denied {
        reason: "WSL sync was disabled during auto-switch pre-flight".to_string(),
    })
}

fn active_account_id_for_target(
    target: &str,
    status: &ActiveClientsStatus,
    classic_running: bool,
    ide_running: bool,
) -> Option<String> {
    match target {
        "classic" if classic_running => status.classic_account_id.clone(),
        "ide" if ide_running => status.ide_account_id.clone(),
        "acp" => status.acp_account_id.clone(),
        "agy" => status.agy_account_id.clone(),
        _ => None,
    }
}

/// 为指定目标客户端挑选最佳候选账号；当目标与运行中的同钥匙串桌面端共享凭据时，优先对齐同钥匙串健康账号避免互相顶号
pub fn select_candidate_for_target(
    target: &str,
    current_id: &str,
    accounts: &[Account],
    threshold: i32,
    monitored_models: &[String],
    running_desktop_account_ids: &[&str],
) -> Option<Account> {
    if target_touches_shared_agy_keyring(target) {
        let now_ts = chrono::Utc::now().timestamp();
        for &desktop_id in running_desktop_account_ids {
            if desktop_id == current_id {
                continue;
            }
            if let Some(acc) = accounts.iter().find(|acc| {
                acc.id == desktop_id
                    && !acc.disabled
                    && !acc.banned
                    && !acc.is_validation_block_active(now_ts)
                    && !is_account_depleted(acc, threshold, monitored_models)
            }) {
                return Some(acc.clone());
            }
        }
    }
    find_best_candidate(current_id, accounts, threshold, monitored_models)
}

fn fraction_to_pct_floor(fraction: f64) -> i32 {
    ((fraction * 100.0) + 1e-6).floor().clamp(0.0, 100.0) as i32
}

fn collect_known_g4_codenames(quota: &QuotaData) -> Vec<String> {
    quota
        .models
        .iter()
        .filter_map(|m| {
            let nl = m.name.trim().to_lowercase();
            if nl.contains("-disabled") || nl.ends_with("_disabled") {
                None
            } else {
                crate::proxy::common::model_mapping::extract_gemini4_codename(&nl)
            }
        })
        .collect()
}

fn effective_group_percentage(
    group: &crate::models::quota::QuotaGroup,
    now_ts: i64,
    weekly_fuse_fraction: f64,
) -> Option<i32> {
    // 周配额熔断检查：未过期的周额度 <= weekly_fuse_fraction 视为枯竭
    let weekly_bucket = group.buckets.iter().find(|b| {
        let win = format!("{} {}", b.window, b.bucket_id).to_lowercase();
        (win.contains("week") || win.contains("7d")) && !b.is_expired(now_ts)
    });
    if let Some(b) = weekly_bucket {
        if b.remaining_fraction <= weekly_fuse_fraction {
            return Some(0);
        }
    }

    // 5H 滚动桶
    let five_hour_bucket = group.buckets.iter().find(|b| {
        let win = format!("{} {}", b.window, b.bucket_id).to_lowercase();
        (win.contains("5h") || win.contains("hour")) && !b.is_expired(now_ts)
    });

    let weekly_pct = weekly_bucket.map(|b| fraction_to_pct_floor(b.remaining_fraction));
    let five_hour_pct = five_hour_bucket.map(|b| fraction_to_pct_floor(b.remaining_fraction));

    match (weekly_pct, five_hour_pct) {
        (Some(w), Some(f)) => Some(w.min(f)),
        (Some(w), None) => Some(w),
        (None, Some(f)) => Some(f),
        (None, None) => None,
    }
}

fn find_general_gemini_group_in<'a>(
    groups: &'a [crate::models::quota::QuotaGroup],
    known_codenames: &[String],
) -> Option<&'a crate::models::quota::QuotaGroup> {
    groups
        .iter()
        .find(|g| {
            g.dedicated_g4_codename(known_codenames).is_none()
                && !g.is_third_party()
                && (g.display_name.to_lowercase().contains("gemini")
                    || g.buckets
                        .iter()
                        .any(|b| b.bucket_id.to_lowercase().contains("gemini")))
        })
        .or_else(|| {
            groups
                .iter()
                .find(|g| g.dedicated_g4_codename(known_codenames).is_none() && !g.is_third_party())
        })
}

/// 提取指定模型大类（Gemini 或 第三方模型/Claude）的有效可用配额百分比 (0-100)
pub fn get_category_percentage(quota: &QuotaData, category: &str) -> Option<i32> {
    let cat = category.to_lowercase();
    let is_claude = cat.contains("claude") || cat.contains("gpt") || cat.contains("third");
    let is_gemini = cat.contains("gemini") || (!is_claude && cat == "gemini");

    // 1. 优先从双窗口 quota_groups 提取，综合周配额与 5H 配额取较短板 min(weekly, 5h)
    if let Some(ref groups) = quota.quota_groups {
        let known_codenames = collect_known_g4_codenames(quota);
        let now_ts = chrono::Utc::now().timestamp();
        let target_group = if is_claude {
            groups
                .iter()
                .find(|g| g.dedicated_g4_codename(&known_codenames).is_none() && g.is_third_party())
        } else if is_gemini {
            find_general_gemini_group_in(groups, &known_codenames)
        } else {
            None
        };

        if let Some(group) = target_group {
            if let Some(pct) = effective_group_percentage(group, now_ts, 0.05) {
                return Some(pct);
            }
        }
    }

    // 2. 回退到单模型 models 列表（取同类别未禁用模型的最低可用配额，避免单模型虚高遮蔽短板）
    if is_gemini {
        if let Some(min_pct) = quota
            .models
            .iter()
            .filter(|m| {
                let nl = m.name.trim().to_lowercase();
                !nl.contains("-disabled") && !nl.ends_with("_disabled") && nl.contains("gemini")
            })
            .map(|m| m.percentage)
            .min()
        {
            return Some(min_pct);
        }
    } else if is_claude {
        if let Some(min_pct) = quota
            .models
            .iter()
            .filter(|m| {
                let nl = m.name.trim().to_lowercase();
                !nl.contains("-disabled")
                    && !nl.ends_with("_disabled")
                    && (nl.contains("claude") || nl.contains("gpt"))
            })
            .map(|m| m.percentage)
            .min()
        {
            return Some(min_pct);
        }
    }

    None
}

/// 查找指定模型在配额中的有效剩余百分比 (0-100)
pub fn find_model_percentage(quota: &QuotaData, model_pattern: &str) -> Option<i32> {
    let pat = model_pattern.to_lowercase();

    // 0. 若为大类分类（gemini 或 claude/third_party），直接按算力池大类聚合计算
    if pat == "gemini" || pat == "claude" || pat == "third_party" || pat == "third" {
        return get_category_percentage(quota, &pat);
    }

    // 1. 双窗口配额约束（周配额 + 5H 取短板；若周配额 <= 1% 直接熔断归零）。
    //    专用 G4 分组（如 Gemini 4 Argon）仅约束对应代号模型；非专用模式回退至所属通用分组，不混用无关专用组。
    let group_constraint = quota.quota_groups.as_ref().and_then(|groups| {
        let now_ts = chrono::Utc::now().timestamp();
        let is_gemini_pat = pat.contains("gemini");
        let is_claude_pat = pat.contains("claude") || pat.contains("gpt") || pat.contains("3p");
        let pat_codename = crate::proxy::common::model_mapping::extract_gemini4_codename(&pat);
        let known_codenames = collect_known_g4_codenames(quota);

        let matched_group = if let Some(ref code) = pat_codename {
            groups
                .iter()
                .find(|g| {
                    g.dedicated_g4_codename(&known_codenames).as_deref() == Some(code.as_str())
                })
                .or_else(|| find_general_gemini_group_in(groups, &known_codenames))
        } else if is_claude_pat {
            groups
                .iter()
                .find(|g| g.dedicated_g4_codename(&known_codenames).is_none() && g.is_third_party())
        } else if is_gemini_pat {
            find_general_gemini_group_in(groups, &known_codenames)
        } else {
            None
        };

        matched_group.and_then(|g| effective_group_percentage(g, now_ts, 0.01))
    });

    if group_constraint == Some(0) {
        return Some(0);
    }

    // 2. 查找模型列表中的百分比，并与所属算力池双窗口约束取最小值
    // 2.1 精确匹配
    let model_pct = if let Some(m) = quota.models.iter().find(|m| m.name.to_lowercase() == pat) {
        Some(m.percentage)
    // 2.2 子串包含匹配 (如 model_pattern = "gemini-3.8-flash" 匹配 "gemini-3.8-flash-high")
    } else if let Some(m) = quota
        .models
        .iter()
        .find(|m| m.name.to_lowercase().contains(&pat))
    {
        Some(m.percentage)
    // 2.3 反向包含匹配 (如 model.name = "gemini-3.8-flash" 包含在 "gemini-3.8-flash-tiered" 中)
    } else {
        quota
            .models
            .iter()
            .find(|m| pat.contains(&m.name.to_lowercase()))
            .map(|m| m.percentage)
    };

    if let Some(pct) = model_pct {
        return Some(match group_constraint {
            Some(g_pct) => pct.min(g_pct),
            None => pct,
        });
    }

    if quota.models.is_empty() {
        return group_constraint;
    }

    None
}

/// 判断账号是否已被判定为“配额耗尽/不可用”
///
/// * `threshold`: 触发阈值百分比 (0-99)。当监控模型配额 <= threshold 时判定为耗尽
/// * `monitored_models`: 监控模型列表。若非空，任一监控模型低于阈值即判定为耗尽；若为空，则全部核心模型归零才触发
pub fn is_account_depleted(account: &Account, threshold: i32, monitored_models: &[String]) -> bool {
    // 1. 禁用或封禁；验证锁只有权威探针成功或用户显式解除才能清除。
    if account.disabled
        || account.banned
        || account.is_validation_block_active(chrono::Utc::now().timestamp())
    {
        return true;
    }

    // 2. 无配额数据时不盲目判定为耗尽，避免未初始化时被误切
    let Some(ref q) = account.quota else {
        return false;
    };

    // 3. 403 访问被拒
    if q.is_forbidden {
        return true;
    }

    // 4. 模型级 403：只有所有监控模型都被冻结时才判定整号耗尽；
    //    未配置监控模型时不因单个模型冻结而整号判死。
    if !account.forbidden_models.is_empty()
        && !monitored_models.is_empty()
        && monitored_models
            .iter()
            .all(|model| account.is_model_forbidden(model))
    {
        return true;
    }

    // 5. 用户指定了监控模型：任一监控模型额度 <= threshold 即触发
    if !monitored_models.is_empty() {
        for model_id in monitored_models {
            if let Some(pct) = find_model_percentage(q, model_id) {
                if pct <= threshold {
                    return true;
                }
            }
        }
        return false;
    }

    // 6. 默认回退逻辑：未指定监控模型时，检查所有 Gemini 核心模型
    let gemini_models: Vec<_> = q
        .models
        .iter()
        .filter(|m| {
            let name = m.name.to_lowercase();
            name.contains("gemini")
        })
        .collect();

    if !gemini_models.is_empty() {
        let has_available_gemini = gemini_models.iter().any(|m| {
            find_model_percentage(q, &m.name).is_some_and(|percentage| percentage > threshold)
        });
        if !has_available_gemini {
            return true;
        }
    } else if !q.models.is_empty() {
        let has_any = q.models.iter().any(|m| {
            find_model_percentage(q, &m.name).is_some_and(|percentage| percentage > threshold)
        });
        if !has_any {
            return true;
        }
    } else if let Some(pct) = get_category_percentage(q, "gemini") {
        if pct <= threshold {
            return true;
        }
    }

    false
}

/// 计算候选账号的优选评分（分值越高越优先）
/// 权重层级：订阅等级 (50k-200k) > 有效剩余配额 (0-10000, 每 1% = +100) > LRU 空闲破局 (0-24)
pub fn calculate_candidate_score(account: &Account, monitored_models: &[String]) -> i64 {
    let mut score: i64 = 0;

    // 1. 订阅等级梯队 (Tier Priority)
    if let Some(ref q) = account.quota {
        if let Some(ref tier) = q.subscription_tier {
            match tier.to_uppercase().as_str() {
                "ULTRA" => score += 200_000,
                "PRO" | "ENTERPRISE" => score += 100_000,
                "PLUS" => score += 50_000,
                _ => {}
            }
        }
    }

    // 2. 监控模型配额加权评分（每 1% 权重 100，严格压过最多 24 小时的 LRU 破局分）
    if let Some(ref q) = account.quota {
        if !monitored_models.is_empty() {
            let mut monitored_sum = 0i64;
            let mut count = 0i64;
            for model_id in monitored_models {
                if let Some(pct) = find_model_percentage(q, model_id) {
                    monitored_sum += pct as i64;
                    count += 1;
                }
            }
            if count > 0 {
                score += (monitored_sum / count) * 100;
            } else {
                let max_pct = q
                    .models
                    .iter()
                    .map(|m| m.percentage)
                    .max()
                    .or_else(|| get_category_percentage(q, "gemini"))
                    .unwrap_or(0);
                score += (max_pct as i64) * 100;
            }
        } else {
            let max_pct = q
                .models
                .iter()
                .map(|m| m.percentage)
                .max()
                .or_else(|| get_category_percentage(q, "gemini"))
                .unwrap_or(0);
            score += (max_pct as i64) * 100;
        }
    }

    // 3. LRU 破局机制：同配额下优先选择最久未使用的账号（上限 24 分）
    let last_used = account.last_used;
    let now = chrono::Utc::now().timestamp();
    let idle_hours = ((now - last_used).max(0) / 3600).min(24);
    score += idle_hours;

    score
}

/// 从所有账号中挑选当前最适合经典款切换的候选账号
pub fn find_best_candidate(
    current_id: &str,
    accounts: &[Account],
    threshold: i32,
    monitored_models: &[String],
) -> Option<Account> {
    let now = chrono::Utc::now().timestamp();
    accounts
        .iter()
        .filter(|acc| {
            acc.id != current_id
                && !acc.disabled
                && !acc.banned
                && !acc.is_validation_block_active(now)
                && !is_account_depleted(acc, threshold, monitored_models)
        })
        .max_by_key(|acc| calculate_candidate_score(acc, monitored_models))
        .cloned()
}

/// 检查并执行已启用客户端（经典款 / IDE / ACP / agy CLI）的配额耗尽自动切号
pub async fn check_and_auto_switch_all(
    proxy_state: &crate::commands::proxy::ProxyServiceState,
    app_handle: Option<&tauri::AppHandle>,
) -> Result<Vec<(String, String)>, String> {
    let _run_guard = AUTO_SWITCH_RUN_LOCK.lock().await;
    let runtime = RuntimeEnv::current();

    // 1. 配置检查
    let Ok(cfg) = runtime.load_app_config() else {
        return Ok(Vec::new());
    };

    let wsl_sync_enabled = cfg.wsl_sync_enabled;
    let wsl_custom_home = cfg.wsl_custom_home.clone();
    let switch_config = if cfg.classic_auto_switch.enabled {
        cfg.classic_auto_switch
    } else if cfg.auto_switch_classic_depleted {
        // 兼容旧版单一布尔字段
        crate::models::config::ClassicAutoSwitchConfig {
            enabled: true,
            threshold_percentage: 0,
            monitored_models: vec![
                "gemini-3.8-flash".to_string(),
                "claude".to_string(),
                "gemini-3.1-pro-high".to_string(),
            ],
            targets: crate::models::config::default_classic_auto_switch_targets(),
        }
    } else {
        return Ok(Vec::new());
    };

    let threshold = switch_config.threshold_percentage as i32;
    let monitored_models = &switch_config.monitored_models;
    let targets = normalize_auto_switch_targets(&switch_config.targets);

    let classic_running = runtime.is_antigravity_running(None);
    let ide_running = runtime.is_antigravity_running(Some("ide"));
    let status = runtime.detect_active_clients_status()?;
    let accounts = runtime.list_accounts()?;

    let integration = match app_handle {
        Some(h) => crate::modules::integration::SystemManager::Desktop(h.clone()),
        None => crate::modules::integration::SystemManager::Headless,
    };

    let mut effective_classic_id = status.classic_account_id.clone();
    let mut effective_ide_id = status.ide_account_id.clone();
    let mut switched: Vec<(String, String)> = Vec::new();

    for target in targets {
        if is_target_cooldown_active(&target) {
            logger::log_info(&format!(
                "[AutoSwitch] Cooldown active for target '{}', skipping check.",
                target
            ));
            continue;
        }

        // 遵循 #3509 并保护共享系统钥匙串与 Windows WSL 同步路径：按目标逐次现查宿主机及 WSL 活跃 `agy` 状态，
        // 无法确认 WSL 安全时采取保守跳过（fail-closed）并输出可观测原因。
        if let Err(reason) = check_active_agy_block_reason(
            &runtime,
            &target,
            wsl_sync_enabled,
            wsl_custom_home.as_deref(),
        ) {
            logger::log_warn(&format!(
                "[AutoSwitch] Skipping '{}' auto-switch: {}.",
                target, reason
            ));
            continue;
        }

        let Some(current_id) =
            active_account_id_for_target(&target, &status, classic_running, ide_running)
        else {
            continue;
        };

        let current_acc = accounts.iter().find(|a| a.id == current_id);
        let is_depleted = match current_acc {
            Some(acc) => is_account_depleted(acc, threshold, monitored_models),
            None => true, // 当前绑定的账号在本地索引不存在，视为异常需切号
        };

        if !is_depleted {
            continue;
        }

        let current_email = current_acc
            .map(|a| a.email.clone())
            .unwrap_or_else(|| current_id.clone());
        logger::log_warn(&format!(
            "[AutoSwitch] Target '{}' account {} fell below threshold (<= {}%). Searching for replacement...",
            target, current_email, threshold
        ));

        let mut peer_running_desktop_ids = Vec::new();
        if target != "classic" && classic_running {
            if let Some(ref id) = effective_classic_id {
                peer_running_desktop_ids.push(id.as_str());
            }
        }
        if target != "ide" && ide_running {
            if let Some(ref id) = effective_ide_id {
                peer_running_desktop_ids.push(id.as_str());
            }
        }

        let Some(candidate) = select_candidate_for_target(
            &target,
            &current_id,
            &accounts,
            threshold,
            monitored_models,
            &peer_running_desktop_ids,
        ) else {
            logger::log_warn(&format!(
                "[AutoSwitch] All available accounts in pool are depleted for target '{}'! Circuit breaker engaged.",
                target
            ));
            continue;
        };

        // Run final active-`agy`/WSL safety gate inside `switch_account_with_pre_write_check` after
        // async account preparation (token refresh / project resolution / fingerprint setup) completes
        // and strictly before any client credential, index pointer, or WSL write occurs.
        // Auto-switch always passes `Some(VerifiedWslSyncScope)` (using `Denied` when `wsl_sync_enabled`
        // was `false`) so `wsl_sync` never falls back to manual unrestricted sync if config flips.
        let pre_write_check = {
            let runtime = runtime.clone();
            let target = target.clone();
            let wsl_custom_home = wsl_custom_home.clone();
            move || match check_active_agy_block_reason(
                &runtime,
                &target,
                wsl_sync_enabled,
                wsl_custom_home.as_deref(),
            ) {
                Ok(scope) => Ok(Some(scope)),
                Err(reason) => Err(format!("{}{}", PRE_WRITE_ABORT_PREFIX, reason)),
            }
        };

        logger::log_info(&format!(
            "[AutoSwitch] Auto-switching target '{}' from {} to candidate {} (ID: {})",
            target, current_email, candidate.email, candidate.id
        ));

        let switch_result = runtime
            .switch_account(
                &candidate.id,
                Some(target.as_str()),
                &integration,
                pre_write_check,
            )
            .await;

        match switch_result {
            Ok(()) => {
                record_target_switch_now(&target);
                if target == "classic" {
                    effective_classic_id = Some(candidate.id.clone());
                } else if target == "ide" {
                    effective_ide_id = Some(candidate.id.clone());
                }

                if app_handle.is_some() {
                    let display = target_display_name(&target);
                    let msg = format!(
                        "{}当前账号配额低于预设阈值 ({}%)，已自动为您切换至 {}",
                        display, threshold, candidate.email
                    );
                    integration
                        .show_notification(&format!("Antigravity {}自动切换", display), &msg);
                }

                switched.push((target, candidate.email));
            }
            Err(e) => {
                if let Some(reason) = e.strip_prefix(PRE_WRITE_ABORT_PREFIX) {
                    logger::log_warn(&format!(
                        "[AutoSwitch] Aborting '{}' switch before credential write: {}.",
                        target, reason
                    ));
                } else {
                    logger::log_error(&format!(
                        "[AutoSwitch] Failed to switch target '{}' from {} to {}: {}",
                        target, current_email, candidate.email, e
                    ));
                }
            }
        }
    }

    if !switched.is_empty() {
        // 同步反代（如果已启动，同时涵盖 instance 与 admin_server）
        for tm in proxy_state.active_token_managers().await {
            let _ = tm.reload_all_accounts().await;
        }

        if let Some(handle) = app_handle {
            use tauri::Emitter;
            let _ = handle.emit("accounts://switched", ());
            let _ = crate::modules::tray::update_tray_menus(handle);
        }
    }

    Ok(switched)
}

/// 检查并执行经典款（及兼容调用方）配额耗尽自动热切换
pub async fn check_and_auto_switch_classic(
    proxy_state: &crate::commands::proxy::ProxyServiceState,
    app_handle: Option<&tauri::AppHandle>,
) -> Result<Option<String>, String> {
    let switched = check_and_auto_switch_all(proxy_state, app_handle).await?;
    Ok(switched
        .iter()
        .find(|(t, _)| t == "classic")
        .or_else(|| switched.first())
        .map(|(_, email)| email.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::quota::{ModelQuota, QuotaBucket, QuotaData, QuotaGroup};
    use crate::models::{Account, TokenData};

    fn make_test_account(
        id: &str,
        email: &str,
        flash_pct: i32,
        claude_pct: i32,
        tier: Option<&str>,
    ) -> Account {
        let mut q = QuotaData::new();
        q.subscription_tier = tier.map(String::from);
        q.models.push(ModelQuota {
            name: "gemini-3.8-flash".to_string(),
            percentage: flash_pct,
            reset_time: "".to_string(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        });
        q.models.push(ModelQuota {
            name: "claude-sonnet-4-6".to_string(),
            percentage: claude_pct,
            reset_time: "".to_string(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        });

        let mut acc = Account::new(
            id.to_string(),
            email.to_string(),
            TokenData::new(
                "test_access".to_string(),
                "test_refresh".to_string(),
                3600,
                Some(email.to_string()),
                None,
                None,
                false,
                None,
            ),
        );
        acc.quota = Some(q);
        acc.last_used = 1000;
        acc
    }

    #[test]
    fn test_is_account_depleted_with_custom_threshold() {
        let acc = make_test_account("acc1", "a1@test.com", 15, 80, None);
        let monitored = vec!["gemini-3.8-flash".to_string()];

        // 阈值 20%: 15% <= 20% -> 判定为耗尽
        assert!(is_account_depleted(&acc, 20, &monitored));

        // 阈值 10%: 15% > 10% -> 未耗尽
        assert!(!is_account_depleted(&acc, 10, &monitored));
    }

    #[test]
    fn test_is_account_depleted_specific_model_trigger() {
        let acc = make_test_account("acc1", "a1@test.com", 90, 5, None);

        // 如果用户只监控 claude，5% <= 10% -> 触发耗尽
        let monitored_claude = vec!["claude".to_string()];
        assert!(is_account_depleted(&acc, 10, &monitored_claude));

        // 如果用户只监控 flash，90% > 10% -> 不触发
        let monitored_flash = vec!["gemini-3.8-flash".to_string()];
        assert!(!is_account_depleted(&acc, 10, &monitored_flash));
    }

    #[test]
    fn test_is_account_depleted_model_forbidden_only_when_all_monitored_models_frozen() {
        let mut acc = make_test_account("acc1", "a1@test.com", 90, 90, None);
        acc.forbidden_models.insert("gemini-3.8-flash".to_string());

        // 只监控被冻结的 Gemini 模型 -> 耗尽
        assert!(is_account_depleted(
            &acc,
            10,
            &["gemini-3.8-flash".to_string()]
        ));
        // 监控未被冻结的 Claude -> 不判死
        assert!(!is_account_depleted(&acc, 10, &["claude".to_string()]));
        // 同时监控两者：并非全部冻结 -> 不整号判死
        assert!(!is_account_depleted(
            &acc,
            10,
            &["gemini-3.8-flash".to_string(), "claude".to_string()]
        ));
    }

    #[test]
    fn test_find_best_candidate_satisfies_threshold() {
        let current = make_test_account("current", "cur@test.com", 5, 5, None);
        // candidate 1 has low claude (8%), so with threshold 10% it's depleted for claude
        let cand1 = make_test_account("cand1", "c1@test.com", 80, 8, Some("PRO"));
        // candidate 2 has both high (60%, 70%)
        let cand2 = make_test_account("cand2", "c2@test.com", 60, 70, Some("FREE"));

        let monitored = vec!["claude".to_string()];
        let accounts = vec![current, cand1, cand2.clone()];

        let best = find_best_candidate("current", &accounts, 10, &monitored);
        assert!(best.is_some());
        assert_eq!(best.unwrap().id, "cand2");
    }

    #[test]
    fn test_find_best_candidate_keeps_accounts_missing_aicode_scope() {
        let current = make_test_account("current", "cur@test.com", 5, 5, None);
        let mut no_aicode = make_test_account("no_aicode", "n@test.com", 90, 90, Some("ULTRA"));
        no_aicode.token = no_aicode.token.clone().with_granted_scope(Some(
            "openid https://www.googleapis.com/auth/cloud-platform".to_string(),
        ));
        let mut ok = make_test_account("ok", "ok@test.com", 60, 60, Some("FREE"));
        ok.token = ok.token.clone().with_granted_scope(Some(
            "openid https://www.googleapis.com/auth/aicode".to_string(),
        ));
        let unknown = make_test_account("unknown", "u@test.com", 50, 50, Some("FREE"));

        let monitored = vec!["claude".to_string()];
        let mut accounts = vec![current, no_aicode, ok, unknown];

        let best = find_best_candidate("current", &accounts, 10, &monitored).unwrap();
        assert_eq!(best.id, "no_aicode");

        // A real verification block still takes precedence over quota and tier.
        accounts[1].validation_blocked = true;
        let best = find_best_candidate("current", &accounts, 10, &monitored).unwrap();
        assert_eq!(best.id, "ok");

        // Accounts whose scopes are not known yet stay eligible.
        let only_unknown = vec![
            make_test_account("current", "cur@test.com", 5, 5, None),
            make_test_account("unknown", "u@test.com", 50, 50, Some("FREE")),
        ];
        let best = find_best_candidate("current", &only_unknown, 10, &monitored).unwrap();
        assert_eq!(best.id, "unknown");
    }

    #[test]
    fn test_calculate_candidate_score_tier_hierarchy() {
        let monitored = vec!["claude".to_string()];
        let ultra = make_test_account("u", "u@test.com", 50, 50, Some("ULTRA"));
        let pro = make_test_account("p", "p@test.com", 50, 50, Some("PRO"));
        let enterprise = make_test_account("e", "e@test.com", 50, 50, Some("ENTERPRISE"));
        let plus = make_test_account("pl", "pl@test.com", 50, 50, Some("PLUS"));
        let free = make_test_account("f", "f@test.com", 50, 50, Some("FREE"));

        let s_ultra = calculate_candidate_score(&ultra, &monitored);
        let s_pro = calculate_candidate_score(&pro, &monitored);
        let s_ent = calculate_candidate_score(&enterprise, &monitored);
        let s_plus = calculate_candidate_score(&plus, &monitored);
        let s_free = calculate_candidate_score(&free, &monitored);

        assert!(s_ultra > s_pro);
        assert_eq!(s_pro, s_ent);
        assert!(s_pro > s_plus);
        assert!(s_plus > s_free);
    }

    #[test]
    fn test_is_account_depleted_category_gemini_and_claude() {
        let acc = make_test_account("acc1", "a1@test.com", 8, 90, None);

        // 监控 gemini (此时 flash 为 8%)，阈值 10% -> 触发耗尽
        assert!(is_account_depleted(&acc, 10, &["gemini".to_string()]));

        // 监控 claude (此时 claude 为 90%)，阈值 10% -> 未耗尽
        assert!(!is_account_depleted(&acc, 10, &["claude".to_string()]));

        // 两者都监控，任一低于阈值即触发 -> 触发耗尽
        assert!(is_account_depleted(
            &acc,
            10,
            &["gemini".to_string(), "claude".to_string()]
        ));
    }

    #[test]
    fn test_is_account_depleted_with_empty_models_quota_groups_fallback() {
        // 当 q.models 为空时，通过 q.quota_groups 回退判定
        let mut q = QuotaData::new();
        q.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: vec![
                QuotaBucket {
                    bucket_id: "gemini-5h".to_string(),
                    window: "5h".to_string(),
                    remaining_fraction: 0.05, // 5% <= 10% 耗尽阈值
                    reset_time: "".to_string(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                },
                QuotaBucket {
                    bucket_id: "gemini-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: 0.80,
                    reset_time: "".to_string(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                },
            ],
        }]);

        let mut acc = Account::new(
            "acc_empty_models".to_string(),
            "empty@test.com".to_string(),
            TokenData::new(
                "test_access".to_string(),
                "test_refresh".to_string(),
                3600,
                Some("empty@test.com".to_string()),
                None,
                None,
                false,
                None,
            ),
        );
        acc.quota = Some(q);

        // 默认监控空列表时使用 gemini 类别，5% <= 10% -> 耗尽
        assert!(is_account_depleted(&acc, 10, &[]));

        // 监控 gemini，5% <= 10% -> 耗尽
        assert!(is_account_depleted(&acc, 10, &["gemini".to_string()]));

        // 阈值降至 3% 时，5% > 3% -> 未耗尽
        assert!(!is_account_depleted(&acc, 3, &["gemini".to_string()]));
    }

    #[test]
    fn test_find_model_percentage_isolates_dedicated_g4_argon_and_matches_3p_bucket_id() {
        let now = chrono::Utc::now().timestamp();
        let future_reset = chrono::DateTime::from_timestamp(now + 7200, 0)
            .unwrap()
            .to_rfc3339();
        let mut q = QuotaData::new();
        q.models = vec![
            crate::models::quota::ModelQuota {
                name: "gemini-4-neon".to_string(),
                percentage: 85,
                reset_time: future_reset.clone(),
                display_name: None,
                supports_images: None,
                supports_thinking: None,
                thinking_budget: None,
                recommended: None,
                max_tokens: None,
                max_output_tokens: None,
                model: None,
                supported_mime_types: None,
            },
            crate::models::quota::ModelQuota {
                name: "claude-opus-5-5-high".to_string(),
                percentage: 70,
                reset_time: future_reset.clone(),
                display_name: None,
                supports_images: None,
                supports_thinking: None,
                thinking_budget: None,
                recommended: None,
                max_tokens: None,
                max_output_tokens: None,
                model: None,
                supported_mime_types: None,
            },
        ];
        q.quota_groups = Some(vec![
            QuotaGroup {
                display_name: "Gemini Models".to_string(),
                description: None,
                buckets: vec![QuotaBucket {
                    bucket_id: "gemini-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: 0.85,
                    reset_time: future_reset.clone(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            },
            QuotaGroup {
                display_name: "Gemini 4 Argon".to_string(),
                description: None,
                buckets: vec![QuotaBucket {
                    bucket_id: "gemini-argon-wtu-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: 0.0,
                    reset_time: future_reset.clone(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            },
            QuotaGroup {
                display_name: "Third Party Pool".to_string(),
                description: None,
                buckets: vec![QuotaBucket {
                    bucket_id: "3p-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: 0.0,
                    reset_time: future_reset,
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                }],
            },
        ]);

        // Zeroed Argon group must NOT zero out gemini-4-neon
        assert_eq!(find_model_percentage(&q, "gemini-4-neon"), Some(85));
        // Exhausted 3p-weekly bucket (matched via bucket_id even without "claude" in display_name) MUST zero out claude
        assert_eq!(find_model_percentage(&q, "claude-opus-5-5-high"), Some(0));
    }

    fn make_dual_bucket_quota(weekly: f64, five_hour: f64) -> QuotaData {
        let now = chrono::Utc::now().timestamp();
        let future_reset = chrono::DateTime::from_timestamp(now + 7200, 0)
            .unwrap()
            .to_rfc3339();
        let mut q = QuotaData::new();
        q.subscription_tier = Some("PRO".to_string());
        q.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: vec![
                QuotaBucket {
                    bucket_id: "gemini-weekly".to_string(),
                    window: "weekly".to_string(),
                    remaining_fraction: weekly,
                    reset_time: future_reset.clone(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                },
                QuotaBucket {
                    bucket_id: "gemini-5h".to_string(),
                    window: "5h".to_string(),
                    remaining_fraction: five_hour,
                    reset_time: future_reset,
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                },
            ],
        }]);
        q
    }

    #[test]
    fn test_get_category_percentage_uses_min_of_weekly_and_5h_with_floor() {
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.1918, 1.0), "gemini"),
            Some(19)
        );
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.7107, 1.0), "gemini"),
            Some(71)
        );
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.7941, 0.2563), "gemini"),
            Some(25)
        );
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.80, 0.006), "gemini"),
            Some(0)
        );
        assert_eq!(
            get_category_percentage(&make_dual_bucket_quota(0.05, 1.0), "gemini"),
            Some(0)
        );
    }

    #[test]
    fn test_calculate_candidate_score_quota_outranks_stale_lru() {
        let now = chrono::Utc::now().timestamp();
        let monitored = vec!["gemini".to_string()];

        let mut high_recent = make_test_account("high", "high@test.com", 71, 100, Some("PRO"));
        high_recent.quota = Some(make_dual_bucket_quota(0.7107, 1.0));
        high_recent.last_used = now - 3600;

        let mut low_stale = make_test_account("low", "low@test.com", 19, 100, Some("PRO"));
        low_stale.quota = Some(make_dual_bucket_quota(0.1918, 1.0));
        low_stale.last_used = now - 100 * 3600;

        assert!(
            calculate_candidate_score(&high_recent, &monitored)
                > calculate_candidate_score(&low_stale, &monitored)
        );
    }

    #[test]
    fn test_normalize_auto_switch_targets_defaults_and_aliases() {
        assert_eq!(
            normalize_auto_switch_targets(&[]),
            vec!["classic".to_string()]
        );
        assert_eq!(
            normalize_auto_switch_targets(&[
                "cli".to_string(),
                "plugin".to_string(),
                "IDE".to_string(),
                "agy".to_string()
            ]),
            vec!["ide".to_string(), "acp".to_string(), "agy".to_string()]
        );
    }

    #[test]
    fn test_select_candidate_aligns_agy_with_healthy_running_desktop_account() {
        let forbidden_agy = make_test_account("agy_cur", "agy@test.com", 0, 0, Some("PRO"));
        let desktop_cur = make_test_account("desk_cur", "desk@test.com", 40, 100, Some("PRO"));
        let higher_pool = make_test_account("pool_hi", "pool@test.com", 90, 100, Some("PRO"));
        let accounts = vec![forbidden_agy, desktop_cur, higher_pool];
        let monitored = vec!["gemini".to_string()];

        // Even though pool_hi has higher quota (90% > 40%), agy aligns with running desktop account
        // to avoid overwriting the shared system keyring under the running desktop client.
        let picked =
            select_candidate_for_target("agy", "agy_cur", &accounts, 10, &monitored, &["desk_cur"])
                .unwrap();
        assert_eq!(picked.id, "desk_cur");

        // When no desktop client is running, agy picks the highest-quota pool candidate.
        let picked_no_desktop =
            select_candidate_for_target("agy", "agy_cur", &accounts, 10, &monitored, &[]).unwrap();
        assert_eq!(picked_no_desktop.id, "pool_hi");
    }

    #[test]
    fn test_select_candidate_aligns_with_running_desktop_regardless_of_aicode() {
        let monitored = vec!["gemini".to_string()];
        let agy_cur = make_test_account("agy_cur", "agy@test.com", 0, 0, Some("PRO"));
        let mut desk = make_test_account("desk", "desk@test.com", 40, 100, Some("PRO"));
        desk.token = desk.token.clone().with_granted_scope(Some(
            "openid https://www.googleapis.com/auth/cloud-platform".to_string(),
        ));
        let pool = make_test_account("pool", "pool@test.com", 30, 100, Some("PRO"));
        let mut accounts = vec![agy_cur, desk, pool];

        // A working desktop session can be using the CCPA fallback.
        let picked =
            select_candidate_for_target("agy", "agy_cur", &accounts, 10, &monitored, &["desk"])
                .unwrap();
        assert_eq!(picked.id, "desk");

        // Granting aicode does not change the choice.
        accounts[1].token = accounts[1].token.clone().with_granted_scope(Some(
            "openid https://www.googleapis.com/auth/aicode".to_string(),
        ));
        let picked =
            select_candidate_for_target("agy", "agy_cur", &accounts, 10, &monitored, &["desk"])
                .unwrap();
        assert_eq!(picked.id, "desk");
    }

    static TEST_SCHEDULER_LOCK: Lazy<tokio::sync::Mutex<()>> =
        Lazy::new(|| tokio::sync::Mutex::new(()));

    struct MockSchedulerEnv {
        config: Mutex<crate::models::AppConfig>,
        classic_running: std::sync::atomic::AtomicBool,
        ide_running: std::sync::atomic::AtomicBool,
        agy_running: std::sync::atomic::AtomicBool,
        flip_agy_on_list_accounts: std::sync::atomic::AtomicBool,
        flip_agy_on_classic_switch: std::sync::atomic::AtomicBool,
        status: Mutex<ActiveClientsStatus>,
        accounts: Mutex<Vec<Account>>,
        fail_first_acp: std::sync::atomic::AtomicBool,
        recorded_switches: Mutex<Vec<(String, String)>>,
        config_loads: std::sync::atomic::AtomicUsize,
        in_flight: std::sync::atomic::AtomicUsize,
        max_in_flight: std::sync::atomic::AtomicUsize,
        entered_notify: Option<std::sync::Arc<tokio::sync::Notify>>,
        release_notify: Option<std::sync::Arc<tokio::sync::Notify>>,
        credential_dir: Option<std::path::PathBuf>,
    }

    impl MockSchedulerEnv {
        fn new(
            config: crate::models::AppConfig,
            classic_running: bool,
            ide_running: bool,
            agy_running: bool,
            status: ActiveClientsStatus,
            accounts: Vec<Account>,
        ) -> Self {
            Self {
                config: Mutex::new(config),
                classic_running: std::sync::atomic::AtomicBool::new(classic_running),
                ide_running: std::sync::atomic::AtomicBool::new(ide_running),
                agy_running: std::sync::atomic::AtomicBool::new(agy_running),
                flip_agy_on_list_accounts: std::sync::atomic::AtomicBool::new(false),
                flip_agy_on_classic_switch: std::sync::atomic::AtomicBool::new(false),
                status: Mutex::new(status),
                accounts: Mutex::new(accounts),
                fail_first_acp: std::sync::atomic::AtomicBool::new(false),
                recorded_switches: Mutex::new(Vec::new()),
                config_loads: std::sync::atomic::AtomicUsize::new(0),
                in_flight: std::sync::atomic::AtomicUsize::new(0),
                max_in_flight: std::sync::atomic::AtomicUsize::new(0),
                entered_notify: None,
                release_notify: None,
                credential_dir: None,
            }
        }
    }

    impl AutoSwitchTestSeam for MockSchedulerEnv {
        fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
            self.config_loads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.config.lock().unwrap().clone())
        }

        fn is_antigravity_running(&self, client: Option<&str>) -> bool {
            match client {
                Some("ide") => self.ide_running.load(std::sync::atomic::Ordering::SeqCst),
                _ => self
                    .classic_running
                    .load(std::sync::atomic::Ordering::SeqCst),
            }
        }

        fn is_process_running_by_name(&self, name: &str) -> bool {
            name == "agy" && self.agy_running.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
            Ok(self.status.lock().unwrap().clone())
        }

        fn list_accounts(&self) -> Result<Vec<Account>, String> {
            let list = self.accounts.lock().unwrap().clone();
            if self
                .flip_agy_on_list_accounts
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                self.agy_running
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(list)
        }

        fn switch_account<'a>(
            &'a self,
            account_id: &'a str,
            target: Option<&'a str>,
            _integration: &'a crate::modules::integration::SystemManager,
            pre_write_check: PreWriteCheckFn,
        ) -> BoxFuture<'a, Result<(), String>> {
            let target_name = target.unwrap_or("classic").to_string();
            let account_id_owned = account_id.to_string();
            Box::pin(async move {
                let current = self
                    .in_flight
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1;
                let mut prev_max = self.max_in_flight.load(std::sync::atomic::Ordering::SeqCst);
                while current > prev_max {
                    match self.max_in_flight.compare_exchange(
                        prev_max,
                        current,
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::SeqCst,
                    ) {
                        Ok(_) => break,
                        Err(actual) => prev_max = actual,
                    }
                }

                if let Some(ref entered) = self.entered_notify {
                    entered.notify_one();
                }
                if let Some(ref release) = self.release_notify {
                    release.notified().await;
                }

                let _verified_wsl_scope = match pre_write_check() {
                    Ok(scope) => scope,
                    Err(err) => {
                        self.in_flight
                            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        return Err(err);
                    }
                };

                if let Some(ref cred_dir) = self.credential_dir {
                    let acc = self
                        .accounts
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|a| a.id == account_id_owned)
                        .cloned()
                        .ok_or_else(|| format!("Account not found: {}", account_id_owned))?;
                    crate::modules::integration::write_to_file_credentials_to_dir(
                        cred_dir,
                        &acc,
                        crate::modules::integration::FileCredentialTarget::Shared,
                    )?;
                }

                self.recorded_switches
                    .lock()
                    .unwrap()
                    .push((target_name.clone(), account_id_owned));
                if target_name == "classic"
                    && self
                        .flip_agy_on_classic_switch
                        .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    self.agy_running
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                self.in_flight
                    .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);

                if target_name == "acp"
                    && self
                        .fail_first_acp
                        .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    return Err("simulated acp failure".to_string());
                }
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_dispatches_enabled_targets_aligns_agy_and_enforces_cooldown(
    ) {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = true;
        cfg.classic_auto_switch.threshold_percentage = 10;
        cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        cfg.classic_auto_switch.targets = vec![
            "classic".to_string(),
            "ide".to_string(),
            "acp".to_string(),
            "agy".to_string(),
        ];

        let status = ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ide_account_id: Some("ide_cur".to_string()),
            ide_email: Some("ide@test.com".to_string()),
            agy_account_id: Some("agy_cur".to_string()),
            agy_email: Some("agy@test.com".to_string()),
            acp_account_id: Some("acp_cur".to_string()),
            acp_email: Some("acp@test.com".to_string()),
        };

        let accounts = vec![
            make_test_account("classic_cur", "classic@test.com", 5, 100, Some("PRO")),
            make_test_account("ide_cur", "ide@test.com", 5, 100, Some("PRO")),
            make_test_account("acp_cur", "acp@test.com", 5, 100, Some("PRO")),
            make_test_account("agy_cur", "agy@test.com", 0, 100, Some("PRO")),
            make_test_account("cand_best", "best@test.com", 85, 100, Some("PRO")),
            make_test_account("cand_second", "second@test.com", 70, 100, Some("PRO")),
        ];

        let mock = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg, true, false, false, status, accounts,
        ));
        mock.fail_first_acp
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _seam_guard = install_test_seam(mock.clone());
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        // Run 1: ide is skipped (not running), classic switches, acp error is isolated without
        // blocking agy, and agy switches/aligns to cand_best.
        let switched_1 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all run 1 timed out")
        .unwrap();

        assert_eq!(
            switched_1,
            vec![
                ("classic".to_string(), "best@test.com".to_string()),
                ("agy".to_string(), "best@test.com".to_string()),
            ]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![
                ("classic".to_string(), "cand_best".to_string()),
                ("acp".to_string(), "cand_best".to_string()),
                ("agy".to_string(), "cand_best".to_string()),
            ]
        );

        // Run 2 immediately: classic and agy are guarded by 60s cooldown; failed acp retries cleanly.
        let switched_2 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all run 2 timed out")
        .unwrap();

        assert_eq!(
            switched_2,
            vec![("acp".to_string(), "best@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![
                ("classic".to_string(), "cand_best".to_string()),
                ("acp".to_string(), "cand_best".to_string()),
                ("agy".to_string(), "cand_best".to_string()),
                ("acp".to_string(), "cand_best".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_keeps_candidate_before_and_after_optional_reauth() {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = true;
        cfg.classic_auto_switch.threshold_percentage = 10;
        cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        cfg.classic_auto_switch.targets = vec!["classic".to_string()];

        let status = ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ..Default::default()
        };
        let mut legacy = make_test_account("legacy", "legacy@test.com", 90, 100, Some("PRO"));
        legacy.token = legacy.token.clone().with_granted_scope(Some(
            "openid https://www.googleapis.com/auth/cloud-platform".to_string(),
        ));
        let accounts = vec![
            make_test_account("classic_cur", "classic@test.com", 5, 100, Some("PRO")),
            legacy,
        ];

        let mock = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg, true, false, false, status, accounts,
        ));
        let _seam_guard = install_test_seam(mock.clone());
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        // Missing scope alone must never remove the only eligible candidate.
        let switched = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("run before re-authorization timed out")
        .unwrap();
        assert_eq!(
            switched,
            vec![("classic".to_string(), "legacy@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![("classic".to_string(), "legacy".to_string())]
        );
        mock.recorded_switches.lock().unwrap().clear();
        clear_target_cooldowns_for_test();

        // Re-authorization replaces the token; the new grant includes aicode.
        {
            let mut accounts = mock.accounts.lock().unwrap();
            let legacy = accounts.iter_mut().find(|a| a.id == "legacy").unwrap();
            legacy.token = legacy.token.clone().with_granted_scope(Some(
                "openid https://www.googleapis.com/auth/aicode".to_string(),
            ));
        }

        let switched = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("run after re-authorization timed out")
        .unwrap();
        assert_eq!(
            switched,
            vec![("classic".to_string(), "legacy@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![("classic".to_string(), "legacy".to_string())]
        );
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_running_ide_and_running_agy_guard() {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = true;
        cfg.classic_auto_switch.threshold_percentage = 10;
        cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        cfg.classic_auto_switch.targets = vec![
            "classic".to_string(),
            "ide".to_string(),
            "acp".to_string(),
            "agy".to_string(),
        ];

        let status = ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ide_account_id: Some("ide_cur".to_string()),
            ide_email: Some("ide@test.com".to_string()),
            agy_account_id: Some("agy_cur".to_string()),
            agy_email: Some("agy@test.com".to_string()),
            acp_account_id: Some("acp_cur".to_string()),
            acp_email: Some("acp@test.com".to_string()),
        };

        let accounts = vec![
            make_test_account("classic_cur", "classic@test.com", 0, 100, Some("PRO")),
            make_test_account("ide_cur", "ide@test.com", 0, 100, Some("PRO")),
            make_test_account("acp_cur", "acp@test.com", 0, 100, Some("PRO")),
            make_test_account("agy_cur", "agy@test.com", 0, 100, Some("PRO")),
            make_test_account("cand_best", "best@test.com", 80, 100, Some("PRO")),
        ];

        let mock = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg, true, true, true, status, accounts,
        ));
        let _seam_guard = install_test_seam(mock.clone());
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        // Run 1: while agy CLI is running, classic, ide, and agy are ALL skipped to protect the
        // shared system keyring; isolated acp still switches cleanly.
        let switched_1 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all run 1 timed out")
        .unwrap();

        assert_eq!(
            switched_1,
            vec![("acp".to_string(), "best@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![("acp".to_string(), "cand_best".to_string())]
        );

        // Run 2: agy CLI is now idle and classic/ide are healthy at cand_best (80%) while a
        // higher-quota pool candidate exists; acp is guarded by cooldown, and agy aligns to the
        // healthy running desktop account (cand_best, 80%) instead of overwriting shared keyring
        // with cand_higher (95%).
        mock.agy_running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        {
            let mut st = mock.status.lock().unwrap();
            st.classic_account_id = Some("cand_best".to_string());
            st.ide_account_id = Some("cand_best".to_string());
        }
        mock.accounts.lock().unwrap().push(make_test_account(
            "cand_higher",
            "higher@test.com",
            95,
            100,
            Some("PRO"),
        ));

        let switched_2 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all run 2 timed out")
        .unwrap();

        assert_eq!(
            switched_2,
            vec![("agy".to_string(), "best@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![
                ("acp".to_string(), "cand_best".to_string()),
                ("agy".to_string(), "cand_best".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_serializes_concurrent_invocations() {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = true;
        cfg.classic_auto_switch.threshold_percentage = 10;
        cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        cfg.classic_auto_switch.targets = vec!["classic".to_string()];

        let status = ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ide_account_id: None,
            ide_email: None,
            agy_account_id: None,
            agy_email: None,
            acp_account_id: None,
            acp_email: None,
        };

        let accounts = vec![
            make_test_account("classic_cur", "classic@test.com", 0, 100, Some("PRO")),
            make_test_account("cand_best", "best@test.com", 80, 100, Some("PRO")),
        ];

        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let mut mock_env = MockSchedulerEnv::new(cfg, true, false, false, status, accounts);
        mock_env.entered_notify = Some(entered.clone());
        mock_env.release_notify = Some(release.clone());

        let mock = std::sync::Arc::new(mock_env);
        let _seam_guard = install_test_seam(mock.clone());
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        let p1 = proxy_state.clone();
        let h1 = tokio::spawn(async move { check_and_auto_switch_all(&p1, None).await });

        tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
            .await
            .expect("task 1 did not enter switch_account in time");

        let p2 = proxy_state.clone();
        let h2 = tokio::spawn(async move { check_and_auto_switch_all(&p2, None).await });

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            mock.config_loads.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(mock.in_flight.load(std::sync::atomic::Ordering::SeqCst), 1);

        release.notify_one();

        let r1 = tokio::time::timeout(std::time::Duration::from_secs(5), h1)
            .await
            .expect("task 1 timed out")
            .unwrap()
            .unwrap();
        let r2 = tokio::time::timeout(std::time::Duration::from_secs(5), h2)
            .await
            .expect("task 2 timed out")
            .unwrap()
            .unwrap();

        assert_eq!(
            mock.max_in_flight.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            mock.config_loads.load(std::sync::atomic::Ordering::SeqCst),
            2
        );
        assert_eq!(
            r1,
            vec![("classic".to_string(), "best@test.com".to_string())]
        );
        assert!(r2.is_empty());
        assert_eq!(mock.recorded_switches.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_legacy_bool_fallback_defaults_to_classic_only() {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = false;
        cfg.auto_switch_classic_depleted = true;
        cfg.classic_auto_switch.targets =
            vec!["classic".to_string(), "acp".to_string(), "agy".to_string()];

        let status = ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ide_account_id: None,
            ide_email: None,
            agy_account_id: Some("agy_cur".to_string()),
            agy_email: Some("agy@test.com".to_string()),
            acp_account_id: Some("acp_cur".to_string()),
            acp_email: Some("acp@test.com".to_string()),
        };

        let accounts = vec![
            make_test_account("classic_cur", "classic@test.com", 0, 0, Some("PRO")),
            make_test_account("acp_cur", "acp@test.com", 0, 0, Some("PRO")),
            make_test_account("agy_cur", "agy@test.com", 0, 0, Some("PRO")),
            make_test_account("cand_best", "best@test.com", 90, 90, Some("PRO")),
        ];

        let mock = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg, true, false, false, status, accounts,
        ));
        let _seam_guard = install_test_seam(mock.clone());
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        let switched = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("check_and_auto_switch_all legacy timed out")
        .unwrap();

        assert_eq!(
            switched,
            vec![("classic".to_string(), "best@test.com".to_string())]
        );
        assert_eq!(
            *mock.recorded_switches.lock().unwrap(),
            vec![("classic".to_string(), "cand_best".to_string())]
        );
    }

    fn make_grouped_test_quota(
        model_pct: i32,
        gemini_weekly: f64,
        gemini_5h: f64,
        argon_weekly: f64,
        argon_5h: f64,
        third_party_weekly: f64,
        third_party_5h: f64,
    ) -> QuotaData {
        let now = chrono::Utc::now().timestamp();
        let future_reset = chrono::DateTime::from_timestamp(now + 7200, 0)
            .unwrap()
            .to_rfc3339();
        let make_model = |name: &str| crate::models::quota::ModelQuota {
            name: name.to_string(),
            percentage: model_pct,
            reset_time: future_reset.clone(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        };
        let make_bucket = |id: &str, window: &str, frac: f64| QuotaBucket {
            bucket_id: id.to_string(),
            window: window.to_string(),
            remaining_fraction: frac,
            reset_time: future_reset.clone(),
            observed_at: None,
            cycle_tokens: None,
            display_name: None,
            description: None,
        };

        let mut q = QuotaData::new();
        q.subscription_tier = Some("PRO".to_string());
        q.models = vec![
            make_model("gemini-3.8-flash"),
            make_model("gemini-3.1-pro-high"),
            make_model("gemini-4-neon"),
            make_model("gemini-4-argon"),
            make_model("claude-sonnet-4-6"),
        ];
        q.quota_groups = Some(vec![
            QuotaGroup {
                display_name: "Gemini Models".to_string(),
                description: None,
                buckets: vec![
                    make_bucket("gemini-weekly", "weekly", gemini_weekly),
                    make_bucket("gemini-5h", "5h", gemini_5h),
                ],
            },
            QuotaGroup {
                display_name: "Gemini 4 Argon".to_string(),
                description: None,
                buckets: vec![
                    make_bucket("gemini-argon-weekly", "weekly", argon_weekly),
                    make_bucket("gemini-argon-5h", "5h", argon_5h),
                ],
            },
            QuotaGroup {
                display_name: "Third Party Pool".to_string(),
                description: None,
                buckets: vec![
                    make_bucket("3p-weekly", "weekly", third_party_weekly),
                    make_bucket("3p-5h", "5h", third_party_5h),
                ],
            },
        ]);
        q
    }

    #[test]
    fn test_find_model_percentage_applies_dual_window_bucket_without_mixing_dedicated_groups() {
        let q1 = make_grouped_test_quota(90, 0.19, 0.90, 0.85, 0.90, 0.70, 0.90);
        assert_eq!(find_model_percentage(&q1, "gemini-3.8-flash"), Some(19));
        assert_eq!(find_model_percentage(&q1, "gemini-3.1-pro-high"), Some(19));
        assert_eq!(find_model_percentage(&q1, "gemini-4-neon"), Some(19));
        assert_eq!(find_model_percentage(&q1, "gemini-4-argon"), Some(85));
        assert_eq!(find_model_percentage(&q1, "claude-sonnet-4-6"), Some(70));

        let q2 = make_grouped_test_quota(90, 0.85, 0.90, 0.15, 0.90, 0.80, 0.90);
        assert_eq!(find_model_percentage(&q2, "gemini-4-argon"), Some(15));
        assert_eq!(find_model_percentage(&q2, "gemini-3.8-flash"), Some(85));
        assert_eq!(find_model_percentage(&q2, "gemini-4-neon"), Some(85));
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_default_monitored_models_weekly_constraint_and_dedicated_isolation(
    ) {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        let make_status = || ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ide_account_id: None,
            ide_email: None,
            agy_account_id: None,
            agy_email: None,
            acp_account_id: None,
            acp_email: None,
        };

        // Case A: default ClassicAutoSwitchConfig monitored_models (["gemini", "claude"]) at 20%:
        // matching weekly bucket 19% + models 90% triggers switch; exhausted dedicated Argon group
        // on candidate does not block selection.
        let mut cfg_default = crate::models::AppConfig::new();
        cfg_default.classic_auto_switch.enabled = true;
        cfg_default.classic_auto_switch.threshold_percentage = 20;
        assert_eq!(
            cfg_default.classic_auto_switch.monitored_models,
            vec!["gemini".to_string(), "claude".to_string()]
        );

        let mut cur_low_weekly =
            make_test_account("classic_cur", "cur@test.com", 90, 90, Some("PRO"));
        cur_low_weekly.quota = Some(make_grouped_test_quota(
            90, 0.19, 0.90, 0.0, 0.0, 0.80, 0.90,
        ));
        let mut cand_healthy = make_test_account("cand_ok", "ok@test.com", 90, 90, Some("PRO"));
        cand_healthy.quota = Some(make_grouped_test_quota(
            90, 0.80, 0.90, 0.0, 0.0, 0.80, 0.90,
        ));

        let mock_a = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg_default,
            true,
            false,
            false,
            make_status(),
            vec![cur_low_weekly.clone(), cand_healthy.clone()],
        ));
        let _seam_a = install_test_seam(mock_a.clone());

        let switched_a = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("default monitored models run timed out")
        .unwrap();
        assert_eq!(
            switched_a,
            vec![("classic".to_string(), "ok@test.com".to_string())]
        );
        drop(_seam_a);

        // Case B: specific model patterns (legacy default list) at 20%: weekly 19% + models 90%
        // still switches instead of staying above threshold.
        let mut cfg_specific = crate::models::AppConfig::new();
        cfg_specific.classic_auto_switch.enabled = true;
        cfg_specific.classic_auto_switch.threshold_percentage = 20;
        cfg_specific.classic_auto_switch.monitored_models = vec![
            "gemini-3.8-flash".to_string(),
            "claude".to_string(),
            "gemini-3.1-pro-high".to_string(),
        ];

        let mock_b = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg_specific.clone(),
            true,
            false,
            false,
            make_status(),
            vec![cur_low_weekly, cand_healthy.clone()],
        ));
        let _seam_b = install_test_seam(mock_b);

        let switched_b = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("specific monitored models weekly run timed out")
        .unwrap();
        assert_eq!(
            switched_b,
            vec![("classic".to_string(), "ok@test.com".to_string())]
        );
        drop(_seam_b);

        // Case C: general Gemini pool healthy (85%), dedicated Argon exhausted (0%), specific
        // default monitored models do not mix the unrelated Argon group into general Gemini checks.
        let mut cur_argon_only_zero =
            make_test_account("classic_cur", "cur@test.com", 90, 90, Some("PRO"));
        cur_argon_only_zero.quota = Some(make_grouped_test_quota(
            90, 0.85, 0.90, 0.0, 0.0, 0.80, 0.90,
        ));
        let mock_c = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg_specific,
            true,
            false,
            false,
            make_status(),
            vec![cur_argon_only_zero, cand_healthy],
        ));
        let _seam_c = install_test_seam(mock_c.clone());

        let switched_c = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("dedicated group isolation run timed out")
        .unwrap();
        assert!(switched_c.is_empty());
        assert!(mock_c.recorded_switches.lock().unwrap().is_empty());
    }

    struct TempDirGuard(std::path::PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct EnvVarGuard {
        key: &'static str,
        prev: Option<String>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &std::path::Path) -> Self {
            let prev = std::env::var(key).ok();
            std::env::set_var(key, value);
            Self { key, prev }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.prev {
                Some(ref val) => std::env::set_var(self.key, val),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn make_account_with_refresh(
        id: &str,
        email: &str,
        refresh_token: &str,
        flash_pct: i32,
        claude_pct: i32,
    ) -> Account {
        let now = chrono::Utc::now().timestamp();
        let mut acc = make_test_account(id, email, flash_pct, claude_pct, Some("PRO"));
        acc.token = TokenData::new(
            format!("access_{}", id),
            refresh_token.to_string(),
            3600,
            Some(email.to_string()),
            None,
            None,
            false,
            None,
        );
        acc.token.expiry_timestamp = now + 3600;
        acc.device_profile = Some(crate::modules::device::generate_profile());
        acc
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_classic_and_ide_coexistence_converges_shared_credential(
    ) {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();
        let tmp_dir =
            std::env::temp_dir().join(format!("abv_auto_switch_coexist_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let _tmp_guard = TempDirGuard(tmp_dir.clone());

        let mut cfg = crate::models::AppConfig::new();
        cfg.classic_auto_switch.enabled = true;
        cfg.classic_auto_switch.threshold_percentage = 10;
        cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        cfg.classic_auto_switch.targets = vec!["classic".to_string(), "ide".to_string()];

        let make_status = |classic_id: &str, ide_id: &str| ActiveClientsStatus {
            classic_account_id: Some(classic_id.to_string()),
            classic_email: None,
            ide_account_id: Some(ide_id.to_string()),
            ide_email: None,
            agy_account_id: None,
            agy_email: None,
            acp_account_id: None,
            acp_email: None,
        };
        let standalone_path = tmp_dir.join("jetski-standalone-oauth-token");

        // Case 1: Classic healthy (acc_a, 70%), IDE depleted (acc_b, 0%), pool has cand_c (95%).
        // IDE aligns to running Classic (acc_a) so shared credentials do not diverge to cand_c.
        let mut mock1 = MockSchedulerEnv::new(
            cfg.clone(),
            true,
            true,
            false,
            make_status("acc_a", "acc_b"),
            vec![
                make_account_with_refresh("acc_a", "a@test.com", "rt_acc_a", 70, 100),
                make_account_with_refresh("acc_b", "b@test.com", "rt_acc_b", 0, 100),
                make_account_with_refresh("cand_c", "c@test.com", "rt_cand_c", 95, 100),
            ],
        );
        mock1.credential_dir = Some(tmp_dir.clone());
        let mock1 = std::sync::Arc::new(mock1);
        let _seam1 = install_test_seam(mock1.clone());

        let switched1 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("coexistence case 1 timed out")
        .unwrap();
        assert_eq!(
            switched1,
            vec![("ide".to_string(), "a@test.com".to_string())]
        );
        let cred1 = std::fs::read_to_string(&standalone_path).unwrap();
        assert!(cred1.contains("rt_acc_a"));
        assert!(!cred1.contains("rt_cand_c"));
        drop(_seam1);

        // Case 2: Classic depleted (acc_a, 0%), IDE healthy (acc_b, 70%), pool has cand_c (95%).
        // Classic aligns to running IDE (acc_b) instead of overwriting shared credentials with cand_c.
        let mut mock2 = MockSchedulerEnv::new(
            cfg.clone(),
            true,
            true,
            false,
            make_status("acc_a", "acc_b"),
            vec![
                make_account_with_refresh("acc_a", "a@test.com", "rt_acc_a", 0, 100),
                make_account_with_refresh("acc_b", "b@test.com", "rt_acc_b", 70, 100),
                make_account_with_refresh("cand_c", "c@test.com", "rt_cand_c", 95, 100),
            ],
        );
        mock2.credential_dir = Some(tmp_dir.clone());
        let mock2 = std::sync::Arc::new(mock2);
        let _seam2 = install_test_seam(mock2.clone());

        let switched2 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("coexistence case 2 timed out")
        .unwrap();
        assert_eq!(
            switched2,
            vec![("classic".to_string(), "b@test.com".to_string())]
        );
        let cred2 = std::fs::read_to_string(&standalone_path).unwrap();
        assert!(cred2.contains("rt_acc_b"));
        assert!(!cred2.contains("rt_cand_c"));
        drop(_seam2);

        // Case 3: Both Classic (acc_a, 0%) and IDE (acc_b, 0%) depleted, pool has cand_c (95%)
        // and cand_d (80%). Classic picks cand_c and IDE converges onto cand_c in the same pass.
        let mut mock3 = MockSchedulerEnv::new(
            cfg,
            true,
            true,
            false,
            make_status("acc_a", "acc_b"),
            vec![
                make_account_with_refresh("acc_a", "a@test.com", "rt_acc_a", 0, 100),
                make_account_with_refresh("acc_b", "b@test.com", "rt_acc_b", 0, 100),
                make_account_with_refresh("cand_c", "c@test.com", "rt_cand_c", 95, 100),
                make_account_with_refresh("cand_d", "d@test.com", "rt_cand_d", 80, 100),
            ],
        );
        mock3.credential_dir = Some(tmp_dir.clone());
        let mock3 = std::sync::Arc::new(mock3);
        let _seam3 = install_test_seam(mock3.clone());

        let switched3 = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("coexistence case 3 timed out")
        .unwrap();
        assert_eq!(
            switched3,
            vec![
                ("classic".to_string(), "c@test.com".to_string()),
                ("ide".to_string(), "c@test.com".to_string()),
            ]
        );
        assert_eq!(
            *mock3.recorded_switches.lock().unwrap(),
            vec![
                ("classic".to_string(), "cand_c".to_string()),
                ("ide".to_string(), "cand_c".to_string()),
            ]
        );
        let cred3 = std::fs::read_to_string(&standalone_path).unwrap();
        assert!(cred3.contains("rt_cand_c"));
    }

    #[tokio::test]
    async fn test_check_and_auto_switch_all_rechecks_agy_before_each_shared_switch() {
        let _scheduler_guard = TEST_SCHEDULER_LOCK.lock().await;
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        let status = ActiveClientsStatus {
            classic_account_id: Some("classic_cur".to_string()),
            classic_email: Some("classic@test.com".to_string()),
            ide_account_id: Some("ide_cur".to_string()),
            ide_email: Some("ide@test.com".to_string()),
            agy_account_id: None,
            agy_email: None,
            acp_account_id: None,
            acp_email: None,
        };
        let accounts = vec![
            make_test_account("classic_cur", "classic@test.com", 0, 100, Some("PRO")),
            make_test_account("ide_cur", "ide@test.com", 0, 100, Some("PRO")),
            make_test_account("cand_best", "best@test.com", 85, 100, Some("PRO")),
        ];

        // Subcase A: agy starts concurrently while `classic` is switching; `ide` sees the fresh
        // per-target agy status and aborts before writing shared credentials.
        let mut cfg_ab = crate::models::AppConfig::new();
        cfg_ab.classic_auto_switch.enabled = true;
        cfg_ab.classic_auto_switch.threshold_percentage = 10;
        cfg_ab.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        cfg_ab.classic_auto_switch.targets = vec!["classic".to_string(), "ide".to_string()];

        let mock_cross = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg_ab.clone(),
            true,
            true,
            false,
            status.clone(),
            accounts.clone(),
        ));
        mock_cross
            .flip_agy_on_classic_switch
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _seam_cross = install_test_seam(mock_cross.clone());

        let switched_cross = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("cross-target agy recheck timed out")
        .unwrap();
        assert_eq!(
            switched_cross,
            vec![("classic".to_string(), "best@test.com".to_string())]
        );
        assert_eq!(
            *mock_cross.recorded_switches.lock().unwrap(),
            vec![("classic".to_string(), "cand_best".to_string())]
        );
        drop(_seam_cross);

        // Subcase B: agy starts after the initial loop guard passed (triggered during `list_accounts`),
        // and the pre-switch fresh re-check catches it before calling `switch_account` for `ide`.
        cfg_ab.classic_auto_switch.targets = vec!["ide".to_string()];
        let mock_same = std::sync::Arc::new(MockSchedulerEnv::new(
            cfg_ab, true, true, false, status, accounts,
        ));
        mock_same
            .flip_agy_on_list_accounts
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _seam_same = install_test_seam(mock_same.clone());

        let switched_same = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            check_and_auto_switch_all(&proxy_state, None),
        )
        .await
        .expect("pre-switch agy recheck timed out")
        .unwrap();
        assert!(switched_same.is_empty());
        assert!(mock_same.recorded_switches.lock().unwrap().is_empty());
    }

    struct RealDispatchProcessSeam {
        agy_running: std::sync::atomic::AtomicBool,
        wsl_status: Mutex<WslAgyStatus>,
    }

    impl AutoSwitchTestSeam for RealDispatchProcessSeam {
        fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
            config::load_app_config()
        }

        fn is_antigravity_running(&self, _client: Option<&str>) -> bool {
            false
        }

        fn is_process_running_by_name(&self, name: &str) -> bool {
            name == "agy" && self.agy_running.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn probe_wsl_agy_status(&self, _custom_home: Option<&str>) -> WslAgyStatus {
            self.wsl_status.lock().unwrap().clone()
        }

        fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
            account::detect_active_clients_status()
        }

        fn list_accounts(&self) -> Result<Vec<Account>, String> {
            account::list_accounts()
        }

        fn switch_account<'a>(
            &'a self,
            account_id: &'a str,
            target: Option<&'a str>,
            integration: &'a crate::modules::integration::SystemManager,
            pre_write_check: PreWriteCheckFn,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(account::switch_account_with_pre_write_check(
                account_id,
                target,
                integration,
                pre_write_check,
            ))
        }
    }

    #[cfg(target_os = "windows")]
    fn make_bounded_echo_command() -> std::process::Command {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("findstr.exe");
        cmd.args(["/R", "^"]);
        cmd.creation_flags(0x08000000);
        cmd
    }

    #[cfg(not(target_os = "windows"))]
    fn make_bounded_echo_command() -> std::process::Command {
        std::process::Command::new("cat")
    }

    #[cfg(target_os = "windows")]
    fn make_bounded_sleep_command() -> std::process::Command {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("ping.exe");
        cmd.args(["-n", "31", "127.0.0.1"]);
        cmd.creation_flags(0x08000000);
        cmd
    }

    #[cfg(not(target_os = "windows"))]
    fn make_bounded_sleep_command() -> std::process::Command {
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("30");
        cmd
    }

    #[test]
    fn test_wsl_agy_probe_outcome_and_distro_selection_fail_closed() {
        use std::cell::Cell;

        assert_eq!(
            interpret_wsl_distro_probe_outcome("ubuntu-f", Some(0)),
            WslDistroProbeOutcome::ActiveInDistro("ubuntu-f".to_string())
        );
        assert_eq!(
            interpret_wsl_distro_probe_outcome("ubuntu-f", Some(1)),
            WslDistroProbeOutcome::SafeIdle
        );
        assert!(matches!(
            interpret_wsl_distro_probe_outcome("ubuntu-f", None),
            WslDistroProbeOutcome::ProbeUnavailable(_)
        ));
        assert!(matches!(
            interpret_wsl_distro_probe_outcome("ubuntu-f", Some(127)),
            WslDistroProbeOutcome::ProbeUnavailable(_)
        ));

        let running = vec![
            "docker-desktop-data".to_string(),
            "Ubuntu-24.04".to_string(),
            "ubuntu-24.04".to_string(),
            "Debian".to_string(),
        ];
        assert_eq!(
            select_wsl_distros_to_probe_with(&running, None, |_| true),
            vec!["Ubuntu-24.04".to_string(), "Debian".to_string()]
        );
        assert_eq!(
            select_wsl_distros_to_probe_with(
                &running,
                Some(r"\\wsl.localhost\ubuntu-24.04\home\dev"),
                |_| true
            ),
            vec!["Ubuntu-24.04".to_string()]
        );

        // Stopped custom distro A must fall back to all running distros without touching A's UNC path.
        let probe_calls = Cell::new(0usize);
        assert_eq!(
            select_wsl_distros_to_probe_with(
                &running,
                Some(r"\\wsl.localhost\StoppedDistro\home\dev"),
                |_| {
                    probe_calls.set(probe_calls.get() + 1);
                    true
                }
            ),
            vec!["Ubuntu-24.04".to_string(), "Debian".to_string()]
        );
        assert_eq!(probe_calls.get(), 0);

        // Running custom distro whose custom_home path does not exist also falls back to all running distros.
        assert_eq!(
            select_wsl_distros_to_probe_with(
                &running,
                Some(r"\\wsl.localhost\ubuntu-24.04\home\missing"),
                |_| false
            ),
            vec!["Ubuntu-24.04".to_string(), "Debian".to_string()]
        );

        // Non-WSL local custom path conservatively probes all running distros.
        assert_eq!(
            select_wsl_distros_to_probe_with(&running, Some(r"C:\Custom\wsl_home"), |_| true),
            vec!["Ubuntu-24.04".to_string(), "Debian".to_string()]
        );

        // End-to-end probe orchestration: DistroA stopped + DistroB active agy -> ActiveInDistro("DistroB").
        assert_eq!(
            probe_wsl_agy_status_with(
                Some(r"\\wsl.localhost\DistroA\home\dev"),
                || Ok(vec!["DistroB".to_string()]),
                |_| true,
                |d| Ok(Some(if d == "DistroB" { 0 } else { 1 })),
            ),
            WslAgyStatus::ActiveInDistro("DistroB".to_string())
        );

        // DistroA running (idle) with missing custom path + DistroB active -> ActiveInDistro("DistroB").
        assert_eq!(
            probe_wsl_agy_status_with(
                Some(r"\\wsl.localhost\DistroA\home\missing"),
                || Ok(vec!["DistroA".to_string(), "DistroB".to_string()]),
                |_| false,
                |d| Ok(Some(if d == "DistroB" { 0 } else { 1 })),
            ),
            WslAgyStatus::ActiveInDistro("DistroB".to_string())
        );

        // DistroA running (idle) with valid existing custom path -> pinned strictly to DistroA.
        assert_eq!(
            probe_wsl_agy_status_with(
                Some(r"\\wsl.localhost\DistroA\home\dev"),
                || Ok(vec!["DistroA".to_string(), "DistroB".to_string()]),
                |_| true,
                |d| Ok(Some(if d == "DistroB" { 0 } else { 1 })),
            ),
            WslAgyStatus::SafeIdle(
                crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
                    path: std::path::PathBuf::from(r"\\wsl.localhost\DistroA\home\dev"),
                    verified_distros_lower: HashSet::from(["distroa".to_string()]),
                }
            )
        );

        // Failure to enumerate running distros fails closed.
        assert!(matches!(
            probe_wsl_agy_status_with(
                None,
                || Err("wsl failed".to_string()),
                |_| true,
                |_| Ok(Some(1))
            ),
            WslAgyStatus::ProbeUnavailable(_)
        ));

        let env_unavailable = RuntimeEnv {
            seam: Some(std::sync::Arc::new(RealDispatchProcessSeam {
                agy_running: std::sync::atomic::AtomicBool::new(false),
                wsl_status: Mutex::new(WslAgyStatus::ProbeUnavailable("timeout".to_string())),
            })),
        };
        assert_eq!(
            check_active_agy_block_reason(&env_unavailable, "acp", false, None),
            Ok(crate::modules::wsl_sync::VerifiedWslSyncScope::Denied {
                reason: "WSL sync was disabled during auto-switch pre-flight".to_string(),
            })
        );
        assert!(check_active_agy_block_reason(&env_unavailable, "acp", true, None).is_err());
    }

    #[test]
    fn test_run_command_bounded_kills_and_reaps_child_on_timeout() {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

        // 1. Verify normal completion with piped stdin and stdout capture.
        let mut ok_cmd = make_bounded_echo_command();
        let ok_out = crate::modules::wsl_sync::run_command_bounded(
            &mut ok_cmd,
            Some(b"bounded_ok\n"),
            std::time::Duration::from_secs(3),
        )
        .expect("bounded ok command failed");
        assert!(ok_out.status.success());
        assert!(String::from_utf8_lossy(&ok_out.stdout).contains("bounded_ok"));

        // 2. Verify repeated timeouts forcefully kill and reap the spawned child without lingering processes.
        let mut system = System::new();
        for iter in 0..3 {
            let mut timeout_cmd = make_bounded_sleep_command();
            let mut observed_pid: Option<u32> = None;
            let started = std::time::Instant::now();
            let res = crate::modules::wsl_sync::run_command_bounded_observing_pid(
                &mut timeout_cmd,
                None,
                std::time::Duration::from_millis(150),
                |pid| observed_pid = Some(pid),
            );
            let elapsed = started.elapsed();

            let err = res.expect_err("expected bounded command to time out");
            assert!(
                err.contains("timed out"),
                "unexpected error on iter {}: {}",
                iter,
                err
            );
            assert!(
                elapsed < std::time::Duration::from_secs(2),
                "timeout cleanup took too long on iter {}: {:?}",
                iter,
                elapsed
            );

            let pid_u32 = observed_pid.expect("expected child PID to be recorded");
            let sys_pid = Pid::from_u32(pid_u32);
            let reap_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            loop {
                system.refresh_processes_specifics(
                    ProcessesToUpdate::Some(&[sys_pid]),
                    ProcessRefreshKind::new(),
                );
                if system.process(sys_pid).is_none() || std::time::Instant::now() >= reap_deadline {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(
                system.process(sys_pid).is_none(),
                "timed-out child PID {} still exists after kill+reap (iter {})",
                pid_u32,
                iter
            );
        }
    }

    #[test]
    fn test_check_and_auto_switch_all_aborts_wsl_sync_when_scope_drifts_between_probe_and_sync() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _scheduler_guard = TEST_SCHEDULER_LOCK.blocking_lock();

        let root_tmp =
            std::env::temp_dir().join(format!("abv_wsl_scope_drift_{}", uuid::Uuid::new_v4()));
        let tmp_data = root_tmp.join("data");
        let tmp_gemini = root_tmp.join("gemini");
        let distro_a_home = root_tmp.join("distro_a_home");
        let distro_b_home = root_tmp.join("distro_b_home");
        std::fs::create_dir_all(tmp_data.join("accounts")).unwrap();
        std::fs::create_dir_all(&tmp_gemini).unwrap();
        std::fs::create_dir_all(distro_a_home.join(".vscode-server/data/User/globalStorage"))
            .unwrap();
        std::fs::create_dir_all(distro_b_home.join(".vscode-server/data/User/globalStorage"))
            .unwrap();
        for db_dir in [&distro_a_home, &distro_b_home] {
            let db_path = db_dir.join(".vscode-server/data/User/globalStorage/state.vscdb");
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT);",
                [],
            )
            .unwrap();
        }
        let _root_guard = TempDirGuard(root_tmp);
        let _abv_guard = EnvVarGuard::set("ABV_DATA_DIR", &tmp_data);
        let _gemini_guard = EnvVarGuard::set("GEMINI_HOME", &tmp_gemini);

        #[derive(Clone, Copy)]
        enum DriftScenario {
            UncDistroAFlipsStoppedFallbackToActiveB,
            WritableHomeDriftsToOtherDir,
        }

        struct ScopeDriftSeam {
            scenario: Mutex<DriftScenario>,
            distro_a_home: std::path::PathBuf,
            distro_b_home: std::path::PathBuf,
            observed_aborts: std::sync::atomic::AtomicUsize,
            observed_valid_syncs: std::sync::atomic::AtomicUsize,
        }

        impl AutoSwitchTestSeam for ScopeDriftSeam {
            fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
                config::load_app_config()
            }

            fn is_antigravity_running(&self, _client: Option<&str>) -> bool {
                false
            }

            fn is_process_running_by_name(&self, _name: &str) -> bool {
                false
            }

            fn probe_wsl_agy_status(&self, custom_home: Option<&str>) -> WslAgyStatus {
                let scenario = *self.scenario.lock().unwrap();
                match scenario {
                    DriftScenario::UncDistroAFlipsStoppedFallbackToActiveB => {
                        probe_wsl_agy_status_with(
                            custom_home,
                            || Ok(vec!["DistroA".to_string(), "DistroB".to_string()]),
                            |_| true,
                            |distro| Ok(Some(if distro == "DistroB" { 0 } else { 1 })),
                        )
                    }
                    DriftScenario::WritableHomeDriftsToOtherDir => probe_wsl_agy_status_with(
                        custom_home,
                        || Ok(vec!["DistroB".to_string()]),
                        |p| p == self.distro_a_home,
                        |_| Ok(Some(1)),
                    ),
                }
            }

            fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
                account::detect_active_clients_status()
            }

            fn list_accounts(&self) -> Result<Vec<Account>, String> {
                account::list_accounts()
            }

            fn switch_account<'a>(
                &'a self,
                account_id: &'a str,
                target: Option<&'a str>,
                _integration: &'a crate::modules::integration::SystemManager,
                pre_write_check: PreWriteCheckFn,
            ) -> BoxFuture<'a, Result<(), String>> {
                Box::pin(async move {
                    let verified_wsl_scope = pre_write_check()?;
                    let acc = account::load_account(account_id)?;
                    let scenario = *self.scenario.lock().unwrap();

                    match scenario {
                        DriftScenario::UncDistroAFlipsStoppedFallbackToActiveB => {
                            // Pre-flight verified DistroA (custom_home present & running) without probing
                            // DistroB (active agy). Suppose during sync DistroA is treated as stopped/
                            // unavailable and re-resolution falls back to AllRunningDistros -> DistroB.
                            assert!(matches!(
                                verified_wsl_scope,
                                Some(crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome { .. })
                            ));
                            let second_target =
                                crate::modules::wsl_sync::resolve_wsl_sync_target_with(
                                    Some(r"\\wsl.localhost\DistroA\home\dev"),
                                    |d| d.eq_ignore_ascii_case("DistroB"),
                                    |_| true,
                                );
                            assert_eq!(
                                second_target,
                                crate::modules::wsl_sync::WslSyncTarget::AllRunningDistros
                            );
                            let drifted_homes = vec![std::path::PathBuf::from(
                                r"\\wsl.localhost\DistroB\home\alice",
                            )];
                            let synced =
                                crate::modules::wsl_sync::sync_account_to_wsl_with_resolved_homes(
                                    &acc,
                                    &drifted_homes,
                                    verified_wsl_scope.as_ref(),
                                );
                            assert!(!synced, "drifted fallback onto DistroB must abort");
                            self.observed_aborts
                                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        DriftScenario::WritableHomeDriftsToOtherDir => {
                            assert_eq!(
                                verified_wsl_scope.as_ref(),
                                Some(
                                    &crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
                                        path: self.distro_a_home.clone(),
                                        verified_distros_lower: HashSet::from([
                                            "distrob".to_string()
                                        ]),
                                    }
                                )
                            );
                            // If second resolution drifts to distro_b_home, abort before any write or DB injection.
                            let synced_drifted =
                                crate::modules::wsl_sync::sync_account_to_wsl_with_resolved_homes(
                                    &acc,
                                    std::slice::from_ref(&self.distro_b_home),
                                    verified_wsl_scope.as_ref(),
                                );
                            assert!(!synced_drifted);
                            self.observed_aborts
                                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

                            // Matching the pinned custom home proceeds normally.
                            let synced_matching =
                                crate::modules::wsl_sync::sync_account_to_wsl_with_resolved_homes(
                                    &acc,
                                    std::slice::from_ref(&self.distro_a_home),
                                    verified_wsl_scope.as_ref(),
                                );
                            assert!(synced_matching);
                            self.observed_valid_syncs
                                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    }

                    let _ = target;
                    Ok(())
                })
            }
        }

        let seam = std::sync::Arc::new(ScopeDriftSeam {
            scenario: Mutex::new(DriftScenario::UncDistroAFlipsStoppedFallbackToActiveB),
            distro_a_home: distro_a_home.clone(),
            distro_b_home: distro_b_home.clone(),
            observed_aborts: std::sync::atomic::AtomicUsize::new(0),
            observed_valid_syncs: std::sync::atomic::AtomicUsize::new(0),
        });
        let _seam_guard = install_test_seam(seam.clone());

        let mut app_cfg = crate::models::AppConfig::new();
        app_cfg.wsl_sync_enabled = true;
        app_cfg.wsl_custom_home = Some(r"\\wsl.localhost\DistroA\home\dev".to_string());
        app_cfg.classic_auto_switch.enabled = true;
        app_cfg.classic_auto_switch.threshold_percentage = 10;
        app_cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        app_cfg.classic_auto_switch.targets = vec!["acp".to_string()];
        config::save_app_config(&app_cfg).unwrap();

        let acp_cur =
            make_account_with_refresh("acp_cur", "acp_cur@test.com", "rt_acp_cur", 0, 100);
        let cand_ok =
            make_account_with_refresh("cand_ok", "cand_ok@test.com", "rt_cand_ok", 80, 100);
        account::save_account(&acp_cur).unwrap();
        account::save_account(&cand_ok).unwrap();

        let to_summary = |acc: &Account| crate::models::AccountSummary {
            id: acc.id.clone(),
            email: acc.email.clone(),
            name: None,
            disabled: false,
            proxy_disabled: false,
            protected_models: HashSet::new(),
            created_at: acc.created_at,
            last_used: acc.last_used,
        };
        let index = crate::models::AccountIndex {
            version: "2.0".to_string(),
            accounts: vec![to_summary(&acp_cur), to_summary(&cand_ok)],
            current_account_id: None,
            current_target_ide: None,
            current_classic_account_id: None,
            current_ide_account_id: None,
            current_agy_account_id: None,
            current_acp_account_id: Some("acp_cur".to_string()),
        };
        account::save_account_index(&index).unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        let _ = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("UNC drift check timed out")
            .unwrap();
        assert_eq!(
            seam.observed_aborts
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        clear_target_cooldowns_for_test();
        *seam.scenario.lock().unwrap() = DriftScenario::WritableHomeDriftsToOtherDir;
        app_cfg.wsl_custom_home = Some(distro_a_home.to_string_lossy().to_string());
        config::save_app_config(&app_cfg).unwrap();

        let _ = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("writable drift check timed out")
            .unwrap();
        assert_eq!(
            seam.observed_aborts
                .load(std::sync::atomic::Ordering::SeqCst),
            2
        );
        assert_eq!(
            seam.observed_valid_syncs
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // Drifted distro_b_home must remain completely untouched, while pinned distro_a_home synced.
        assert!(!distro_b_home
            .join(".gemini/jetski-standalone-oauth-token")
            .exists());
        assert!(!distro_b_home
            .join(".vscode-server/data/User/globalStorage/state.vscdb.backup")
            .exists());
        assert!(distro_a_home
            .join(".gemini/jetski-standalone-oauth-token")
            .exists());
        assert!(distro_a_home
            .join(".vscode-server/data/User/globalStorage/state.vscdb.backup")
            .exists());
    }

    #[test]
    fn test_check_and_auto_switch_all_concurrent_manual_switch_does_not_inherit_auto_wsl_scope() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _scheduler_guard = TEST_SCHEDULER_LOCK.blocking_lock();

        let root_tmp = std::env::temp_dir().join(format!(
            "abv_concurrent_manual_wsl_{}",
            uuid::Uuid::new_v4()
        ));
        let tmp_data = root_tmp.join("data");
        let tmp_gemini = root_tmp.join("gemini");
        let drifted_wsl_home = root_tmp.join("drifted_wsl_home");
        let manual_wsl_home = root_tmp.join("manual_wsl_home");
        std::fs::create_dir_all(tmp_data.join("accounts")).unwrap();
        std::fs::create_dir_all(&tmp_gemini).unwrap();
        for home_dir in [&drifted_wsl_home, &manual_wsl_home] {
            let db_dir = home_dir.join(".vscode-server/data/User/globalStorage");
            std::fs::create_dir_all(&db_dir).unwrap();
            let conn = rusqlite::Connection::open(db_dir.join("state.vscdb")).unwrap();
            conn.execute(
                "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT);",
                [],
            )
            .unwrap();
        }
        let _root_guard = TempDirGuard(root_tmp);
        let _abv_guard = EnvVarGuard::set("ABV_DATA_DIR", &tmp_data);
        let _gemini_guard = EnvVarGuard::set("GEMINI_HOME", &tmp_gemini);

        struct ManualProbeIntegration {
            manual_wsl_home: std::path::PathBuf,
            recorded_scopes: Mutex<Vec<Option<crate::modules::wsl_sync::VerifiedWslSyncScope>>>,
            synced_results: Mutex<Vec<bool>>,
        }

        impl crate::modules::integration::SystemIntegration for ManualProbeIntegration {
            async fn on_account_switch(
                &self,
                _account: &Account,
                _target_ide: Option<&str>,
            ) -> Result<(), String> {
                Err("expected on_account_switch_with_wsl_scope to be invoked".to_string())
            }

            async fn on_account_switch_with_wsl_scope(
                &self,
                account: &Account,
                _target_ide: Option<&str>,
                verified_wsl_scope: Option<crate::modules::wsl_sync::VerifiedWslSyncScope>,
            ) -> Result<(), String> {
                self.recorded_scopes
                    .lock()
                    .unwrap()
                    .push(verified_wsl_scope.clone());
                let synced = crate::modules::wsl_sync::sync_account_to_wsl_with_resolved_homes(
                    account,
                    std::slice::from_ref(&self.manual_wsl_home),
                    verified_wsl_scope.as_ref(),
                );
                self.synced_results.lock().unwrap().push(synced);
                Ok(())
            }

            fn update_tray(&self) {}
            fn show_notification(&self, _title: &str, _body: &str) {}

            fn handles_wsl_sync(&self, target_ide: Option<&str>) -> bool {
                target_ide != Some("agy") && !crate::modules::integration::is_acp_target(target_ide)
            }
        }

        struct OverlappingAutoSeam {
            auto_in_switch: std::sync::Arc<tokio::sync::Notify>,
            manual_done: std::sync::Arc<tokio::sync::Notify>,
            drifted_wsl_home: std::path::PathBuf,
            auto_aborts: std::sync::atomic::AtomicUsize,
        }

        impl AutoSwitchTestSeam for OverlappingAutoSeam {
            fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
                config::load_app_config()
            }

            fn is_antigravity_running(&self, _client: Option<&str>) -> bool {
                false
            }

            fn is_process_running_by_name(&self, _name: &str) -> bool {
                false
            }

            fn probe_wsl_agy_status(&self, custom_home: Option<&str>) -> WslAgyStatus {
                probe_wsl_agy_status_with(
                    custom_home,
                    || Ok(vec!["DistroA".to_string(), "DistroB".to_string()]),
                    |_| true,
                    |distro| Ok(Some(if distro == "DistroB" { 0 } else { 1 })),
                )
            }

            fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
                account::detect_active_clients_status()
            }

            fn list_accounts(&self) -> Result<Vec<Account>, String> {
                account::list_accounts()
            }

            fn switch_account<'a>(
                &'a self,
                account_id: &'a str,
                _target: Option<&'a str>,
                _integration: &'a crate::modules::integration::SystemManager,
                pre_write_check: PreWriteCheckFn,
            ) -> BoxFuture<'a, Result<(), String>> {
                Box::pin(async move {
                    let verified_wsl_scope = pre_write_check()?;
                    let expected_auto_scope =
                        crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
                            path: std::path::PathBuf::from(r"\\wsl.localhost\DistroA\home\dev"),
                            verified_distros_lower: HashSet::from(["distroa".to_string()]),
                        };
                    assert_eq!(verified_wsl_scope.as_ref(), Some(&expected_auto_scope));

                    // Pause auto-switch mid-await and wake the concurrent manual switch.
                    self.auto_in_switch.notify_one();
                    self.manual_done.notified().await;

                    let acc = account::load_account(account_id)?;
                    // Drifted UNC DistroB fallback aborts.
                    assert!(
                        !crate::modules::wsl_sync::sync_account_to_wsl_with_resolved_homes(
                            &acc,
                            &[std::path::PathBuf::from(
                                r"\\wsl.localhost\DistroB\home\alice"
                            )],
                            verified_wsl_scope.as_ref(),
                        )
                    );
                    // Drifted writable home also aborts and writes zero files.
                    assert!(
                        !crate::modules::wsl_sync::sync_account_to_wsl_with_resolved_homes(
                            &acc,
                            std::slice::from_ref(&self.drifted_wsl_home),
                            verified_wsl_scope.as_ref(),
                        )
                    );
                    self.auto_aborts
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                })
            }
        }

        let auto_in_switch = std::sync::Arc::new(tokio::sync::Notify::new());
        let manual_done = std::sync::Arc::new(tokio::sync::Notify::new());
        let seam = std::sync::Arc::new(OverlappingAutoSeam {
            auto_in_switch: auto_in_switch.clone(),
            manual_done: manual_done.clone(),
            drifted_wsl_home: drifted_wsl_home.clone(),
            auto_aborts: std::sync::atomic::AtomicUsize::new(0),
        });
        let _seam_guard = install_test_seam(seam.clone());

        let mut app_cfg = crate::models::AppConfig::new();
        app_cfg.wsl_sync_enabled = true;
        app_cfg.wsl_custom_home = Some(r"\\wsl.localhost\DistroA\home\dev".to_string());
        app_cfg.classic_auto_switch.enabled = true;
        app_cfg.classic_auto_switch.threshold_percentage = 10;
        app_cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        app_cfg.classic_auto_switch.targets = vec!["acp".to_string()];
        config::save_app_config(&app_cfg).unwrap();

        let acp_cur =
            make_account_with_refresh("acp_cur", "acp_cur@test.com", "rt_acp_cur", 0, 100);
        let cand_ok =
            make_account_with_refresh("cand_ok", "cand_ok@test.com", "rt_cand_ok", 80, 100);
        let manual_acc =
            make_account_with_refresh("manual_acc", "manual@test.com", "rt_manual_acc", 90, 100);
        account::save_account(&acp_cur).unwrap();
        account::save_account(&cand_ok).unwrap();
        account::save_account(&manual_acc).unwrap();

        let to_summary = |acc: &Account| crate::models::AccountSummary {
            id: acc.id.clone(),
            email: acc.email.clone(),
            name: None,
            disabled: false,
            proxy_disabled: false,
            protected_models: HashSet::new(),
            created_at: acc.created_at,
            last_used: acc.last_used,
        };
        let index = crate::models::AccountIndex {
            version: "2.0".to_string(),
            accounts: vec![
                to_summary(&acp_cur),
                to_summary(&cand_ok),
                to_summary(&manual_acc),
            ],
            current_account_id: None,
            current_target_ide: None,
            current_classic_account_id: None,
            current_ide_account_id: None,
            current_agy_account_id: None,
            current_acp_account_id: Some("acp_cur".to_string()),
        };
        account::save_account_index(&index).unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();
        let manual_integration = ManualProbeIntegration {
            manual_wsl_home: manual_wsl_home.clone(),
            recorded_scopes: Mutex::new(Vec::new()),
            synced_results: Mutex::new(Vec::new()),
        };

        let (auto_res, manual_res) = rt
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    let auto_fut = check_and_auto_switch_all(&proxy_state, None);
                    let manual_fut = async {
                        auto_in_switch.notified().await;
                        let res = account::switch_account(
                            "manual_acc",
                            Some("classic"),
                            &manual_integration,
                        )
                        .await;
                        manual_done.notify_one();
                        res
                    };
                    tokio::join!(auto_fut, manual_fut)
                })
                .await
            })
            .expect("concurrent auto + manual switch timed out");

        assert!(auto_res.is_ok());
        assert!(manual_res.is_ok());
        assert_eq!(
            seam.auto_aborts.load(std::sync::atomic::Ordering::SeqCst),
            1
        );

        // Concurrent manual switch received verified_wsl_scope = None (did not inherit auto scope)
        // and completed its own WSL write.
        assert_eq!(
            *manual_integration.recorded_scopes.lock().unwrap(),
            vec![None]
        );
        assert_eq!(
            *manual_integration.synced_results.lock().unwrap(),
            vec![true]
        );

        // Verify drifted_wsl_home remained untouched while manual_wsl_home received credentials.
        assert!(!drifted_wsl_home
            .join(".gemini/jetski-standalone-oauth-token")
            .exists());
        assert!(!drifted_wsl_home
            .join(".vscode-server/data/User/globalStorage/state.vscdb.backup")
            .exists());
        let manual_token_path = manual_wsl_home.join(".gemini/jetski-standalone-oauth-token");
        assert!(manual_token_path.exists());
        assert!(std::fs::read_to_string(&manual_token_path)
            .unwrap()
            .contains("rt_manual_acc"));
        assert!(manual_wsl_home
            .join(".vscode-server/data/User/globalStorage/state.vscdb.backup")
            .exists());

        // Also confirm explicit `switch_account_with_wsl_scope` propagates `Some(scope)` while
        // `switch_account` propagates `None` through `account` -> `SystemIntegration`.
        let explicit_scope = crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
            path: manual_wsl_home.clone(),
            verified_distros_lower: HashSet::new(),
        };
        let explicit_res = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    account::switch_account_with_wsl_scope(
                        "manual_acc",
                        Some("classic"),
                        &manual_integration,
                        Some(explicit_scope.clone()),
                    ),
                )
                .await
            })
            .expect("explicit scope switch timed out");
        assert!(explicit_res.is_ok());
        assert_eq!(
            *manual_integration.recorded_scopes.lock().unwrap(),
            vec![None, Some(explicit_scope)]
        );
        assert_eq!(
            *manual_integration.synced_results.lock().unwrap(),
            vec![true, true]
        );
    }

    #[test]
    fn test_check_and_auto_switch_all_wsl_custom_home_fallback_blocks_when_other_distro_active() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _scheduler_guard = TEST_SCHEDULER_LOCK.blocking_lock();

        let root_tmp =
            std::env::temp_dir().join(format!("abv_wsl_custom_fallback_{}", uuid::Uuid::new_v4()));
        let tmp_data = root_tmp.join("data");
        let tmp_gemini = root_tmp.join("gemini");
        std::fs::create_dir_all(tmp_data.join("accounts")).unwrap();
        std::fs::create_dir_all(&tmp_gemini).unwrap();
        let _root_guard = TempDirGuard(root_tmp);
        let _abv_guard = EnvVarGuard::set("ABV_DATA_DIR", &tmp_data);
        let _gemini_guard = EnvVarGuard::set("GEMINI_HOME", &tmp_gemini);

        struct FallbackWslProbeSeam {
            running_distros: Mutex<Vec<String>>,
            custom_path_exists: std::sync::atomic::AtomicBool,
            distro_b_agy_active: std::sync::atomic::AtomicBool,
        }

        impl AutoSwitchTestSeam for FallbackWslProbeSeam {
            fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
                config::load_app_config()
            }

            fn is_antigravity_running(&self, _client: Option<&str>) -> bool {
                false
            }

            fn is_process_running_by_name(&self, _name: &str) -> bool {
                false
            }

            fn probe_wsl_agy_status(&self, custom_home: Option<&str>) -> WslAgyStatus {
                let running = self.running_distros.lock().unwrap().clone();
                let path_exists = self
                    .custom_path_exists
                    .load(std::sync::atomic::Ordering::SeqCst);
                let b_active = self
                    .distro_b_agy_active
                    .load(std::sync::atomic::Ordering::SeqCst);

                probe_wsl_agy_status_with(
                    custom_home,
                    || Ok(running),
                    |_| path_exists,
                    |distro| {
                        Ok(Some(if distro == "DistroB" && b_active {
                            0
                        } else {
                            1
                        }))
                    },
                )
            }

            fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
                account::detect_active_clients_status()
            }

            fn list_accounts(&self) -> Result<Vec<Account>, String> {
                account::list_accounts()
            }

            fn switch_account<'a>(
                &'a self,
                account_id: &'a str,
                target: Option<&'a str>,
                integration: &'a crate::modules::integration::SystemManager,
                pre_write_check: PreWriteCheckFn,
            ) -> BoxFuture<'a, Result<(), String>> {
                Box::pin(account::switch_account_with_pre_write_check(
                    account_id,
                    target,
                    integration,
                    pre_write_check,
                ))
            }
        }

        let seam = std::sync::Arc::new(FallbackWslProbeSeam {
            running_distros: Mutex::new(vec!["DistroB".to_string()]),
            custom_path_exists: std::sync::atomic::AtomicBool::new(true),
            distro_b_agy_active: std::sync::atomic::AtomicBool::new(true),
        });
        let _seam_guard = install_test_seam(seam.clone());

        let mut app_cfg = crate::models::AppConfig::new();
        app_cfg.wsl_sync_enabled = true;
        app_cfg.wsl_custom_home = Some(r"\\wsl.localhost\DistroA\home\dev".to_string());
        app_cfg.classic_auto_switch.enabled = true;
        app_cfg.classic_auto_switch.threshold_percentage = 10;
        app_cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        app_cfg.classic_auto_switch.targets = vec!["acp".to_string()];
        config::save_app_config(&app_cfg).unwrap();

        let acp_cur =
            make_account_with_refresh("acp_cur", "acp_cur@test.com", "rt_acp_cur", 0, 100);
        let cand_ok =
            make_account_with_refresh("cand_ok", "cand_ok@test.com", "rt_cand_ok", 80, 100);
        account::save_account(&acp_cur).unwrap();
        account::save_account(&cand_ok).unwrap();

        let to_summary = |acc: &Account| crate::models::AccountSummary {
            id: acc.id.clone(),
            email: acc.email.clone(),
            name: None,
            disabled: false,
            proxy_disabled: false,
            protected_models: HashSet::new(),
            created_at: acc.created_at,
            last_used: acc.last_used,
        };
        let index = crate::models::AccountIndex {
            version: "2.0".to_string(),
            accounts: vec![to_summary(&acp_cur), to_summary(&cand_ok)],
            current_account_id: None,
            current_target_ide: None,
            current_classic_account_id: None,
            current_ide_account_id: None,
            current_agy_account_id: None,
            current_acp_account_id: Some("acp_cur".to_string()),
        };
        account::save_account_index(&index).unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();
        let host_acp_token = tmp_gemini.join("antigravity-acp").join("acp_token.json");

        // Subcase 1: Custom home points to stopped DistroA while DistroB is running agy.
        // Because resolve_wsl_home_dirs falls back to running DistroB, probe must detect
        // DistroB and skip switching.
        let blocked_stopped_a = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("stopped custom distro fallback check timed out")
            .unwrap();
        assert!(blocked_stopped_a.is_empty());
        assert!(!host_acp_token.exists());

        // Subcase 2: DistroA is running, yet its custom_home path does not exist, while DistroB
        // has active agy. Fallback must also probe DistroB and block switching.
        *seam.running_distros.lock().unwrap() = vec!["DistroA".to_string(), "DistroB".to_string()];
        seam.custom_path_exists
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let blocked_missing_path = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("missing custom path fallback check timed out")
            .unwrap();
        assert!(blocked_missing_path.is_empty());
        assert!(!host_acp_token.exists());

        // Subcase 3: Once DistroB agy exits, ACP auto-switch proceeds cleanly.
        // Clear wsl_custom_home first so real account::switch_account does not hit UNC timeout
        // on nonexistent test distro names.
        app_cfg.wsl_custom_home = Some(root_tmp_local_placeholder(&tmp_gemini));
        config::save_app_config(&app_cfg).unwrap();
        seam.custom_path_exists
            .store(true, std::sync::atomic::Ordering::SeqCst);
        seam.distro_b_agy_active
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let switched_idle = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("idle distro switch timed out")
            .unwrap();
        assert_eq!(
            switched_idle,
            vec![("acp".to_string(), "cand_ok@test.com".to_string())]
        );
        assert!(host_acp_token.exists());
    }

    fn root_tmp_local_placeholder(dir: &std::path::Path) -> String {
        let local_wsl = dir.join("mock_wsl_home");
        let _ = std::fs::create_dir_all(&local_wsl);
        local_wsl.to_string_lossy().to_string()
    }

    #[test]
    fn test_check_and_auto_switch_all_acp_full_dispatch_and_windows_wsl_sync() {
        assert!(target_conflicts_with_active_agy_for_os("acp", true, true));
        assert!(!target_conflicts_with_active_agy_for_os("acp", true, false));
        assert!(!target_conflicts_with_active_agy_for_os("acp", false, true));
        assert!(!crate::modules::integration::SystemManager::Headless.handles_wsl_sync(Some("acp")));

        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _scheduler_guard = TEST_SCHEDULER_LOCK.blocking_lock();

        let root_tmp =
            std::env::temp_dir().join(format!("abv_acp_full_dispatch_{}", uuid::Uuid::new_v4()));
        let tmp_data = root_tmp.join("data");
        let tmp_gemini = root_tmp.join("gemini");
        let tmp_wsl_home = root_tmp.join("wsl_home");
        std::fs::create_dir_all(tmp_data.join("accounts")).unwrap();
        std::fs::create_dir_all(&tmp_gemini).unwrap();
        let wsl_db_dir = tmp_wsl_home.join(".vscode-server/data/User/globalStorage");
        std::fs::create_dir_all(&wsl_db_dir).unwrap();
        let wsl_db_path = wsl_db_dir.join("state.vscdb");
        {
            let conn = rusqlite::Connection::open(&wsl_db_path).unwrap();
            conn.execute(
                "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT);",
                [],
            )
            .unwrap();
        }
        let _root_guard = TempDirGuard(root_tmp);
        let _abv_guard = EnvVarGuard::set("ABV_DATA_DIR", &tmp_data);
        let _gemini_guard = EnvVarGuard::set("GEMINI_HOME", &tmp_gemini);

        let mut app_cfg = crate::models::AppConfig::new();
        app_cfg.wsl_sync_enabled = true;
        app_cfg.wsl_custom_home = Some(tmp_wsl_home.to_string_lossy().to_string());
        app_cfg.classic_auto_switch.enabled = true;
        app_cfg.classic_auto_switch.threshold_percentage = 10;
        app_cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        app_cfg.classic_auto_switch.targets = vec!["acp".to_string()];
        config::save_app_config(&app_cfg).unwrap();

        let acp_cur =
            make_account_with_refresh("acp_cur", "acp_cur@test.com", "rt_acp_cur", 0, 100);
        let cand_ok =
            make_account_with_refresh("cand_ok", "cand_ok@test.com", "rt_cand_ok", 80, 100);
        account::save_account(&acp_cur).unwrap();
        account::save_account(&cand_ok).unwrap();

        let to_summary = |acc: &Account| crate::models::AccountSummary {
            id: acc.id.clone(),
            email: acc.email.clone(),
            name: None,
            disabled: false,
            proxy_disabled: false,
            protected_models: HashSet::new(),
            created_at: acc.created_at,
            last_used: acc.last_used,
        };
        let index = crate::models::AccountIndex {
            version: "2.0".to_string(),
            accounts: vec![to_summary(&acp_cur), to_summary(&cand_ok)],
            current_account_id: None,
            current_target_ide: None,
            current_classic_account_id: None,
            current_ide_account_id: None,
            current_agy_account_id: None,
            current_acp_account_id: Some("acp_cur".to_string()),
        };
        account::save_account_index(&index).unwrap();

        let seam = std::sync::Arc::new(RealDispatchProcessSeam {
            agy_running: std::sync::atomic::AtomicBool::new(false),
            wsl_status: Mutex::new(WslAgyStatus::ActiveInDistro("Ubuntu-24.04".to_string())),
        });
        let _seam_guard = install_test_seam(seam.clone());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        let host_acp_token = tmp_gemini.join("antigravity-acp").join("acp_token.json");
        let wsl_standalone = tmp_wsl_home
            .join(".gemini")
            .join("jetski-standalone-oauth-token");

        // Subcase 1: Host has no agy.exe, yet agy is active inside WSL while wsl_sync_enabled=true.
        // Auto-switch must skip ACP cleanly without writing host acp_token.json or WSL files.
        let blocked_wsl_agy = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("WSL active agy guarded run timed out")
            .unwrap();
        assert!(blocked_wsl_agy.is_empty());
        assert!(!host_acp_token.exists());
        assert!(!wsl_standalone.exists());

        // Subcase 2: WSL probe fails / times out while wsl_sync_enabled=true.
        // Must fail closed (conservatively skip) without touching host ACP or WSL files.
        *seam.wsl_status.lock().unwrap() =
            WslAgyStatus::ProbeUnavailable("wsl --list --running timed out".to_string());
        let blocked_probe_err = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("WSL probe unavailable fail-closed run timed out")
            .unwrap();
        assert!(blocked_probe_err.is_empty());
        assert!(!host_acp_token.exists());
        assert!(!wsl_standalone.exists());

        // Subcase 3: Even when WSL probe confirms SafeIdle, if Windows host has agy.exe running
        // and wsl_sync_enabled=true, ACP is still skipped on Windows.
        *seam.wsl_status.lock().unwrap() = WslAgyStatus::SafeIdle(
            crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
                path: tmp_wsl_home.clone(),
                verified_distros_lower: HashSet::new(),
            },
        );
        #[cfg(target_os = "windows")]
        {
            seam.agy_running
                .store(true, std::sync::atomic::Ordering::SeqCst);
            let blocked_host_agy = rt
                .block_on(async {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        check_and_auto_switch_all(&proxy_state, None),
                    )
                    .await
                })
                .expect("Windows host agy guarded ACP run timed out")
                .unwrap();
            assert!(blocked_host_agy.is_empty());
            assert!(!host_acp_token.exists());
            assert!(!wsl_standalone.exists());

            seam.agy_running
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }

        // Subcase 4: Both host and WSL confirm no active agy; full ACP dispatch proceeds.
        let switched = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("full ACP dispatch timed out")
            .unwrap();
        assert_eq!(
            switched,
            vec![("acp".to_string(), "cand_ok@test.com".to_string())]
        );

        assert!(host_acp_token.exists());
        assert!(std::fs::read_to_string(&host_acp_token)
            .unwrap()
            .contains("rt_cand_ok"));
        let updated_idx = account::load_account_index().unwrap();
        assert_eq!(
            updated_idx.current_acp_account_id.as_deref(),
            Some("cand_ok")
        );

        #[cfg(target_os = "windows")]
        {
            let wsl_oauth_creds = tmp_wsl_home.join(".gemini").join("oauth_creds.json");
            let wsl_google_accounts = tmp_wsl_home.join(".gemini").join("google_accounts.json");
            let wsl_db_backup = wsl_db_path.with_extension("vscdb.backup");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);

            let mut user_state = None;
            while std::time::Instant::now() < deadline {
                if wsl_standalone.exists()
                    && wsl_oauth_creds.exists()
                    && wsl_google_accounts.exists()
                    && wsl_db_backup.exists()
                {
                    if let Ok(conn) = rusqlite::Connection::open(&wsl_db_path) {
                        if let Ok(val) = conn.query_row(
                            "SELECT value FROM ItemTable WHERE key = 'cloudcode.userState'",
                            [],
                            |row| row.get::<_, String>(0),
                        ) {
                            user_state = Some(val);
                            break;
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }

            assert!(wsl_standalone.exists(), "expected WSL standalone token");
            assert!(std::fs::read_to_string(&wsl_standalone)
                .unwrap()
                .contains("rt_cand_ok"));
            assert!(wsl_oauth_creds.exists(), "expected WSL oauth_creds.json");
            assert!(
                wsl_google_accounts.exists(),
                "expected WSL google_accounts.json"
            );
            assert!(wsl_db_backup.exists(), "expected WSL state.vscdb backup");

            let user_state = user_state.expect("expected WSL state.vscdb cloudcode.userState");
            assert!(user_state.contains("cand_ok@test.com"));

            assert!(!tmp_wsl_home
                .join(".gemini")
                .join("antigravity-cli")
                .join("antigravity-oauth-token")
                .exists());
            assert!(!tmp_wsl_home
                .join(".gemini")
                .join("antigravity-acp")
                .join("acp_token.json")
                .exists());
        }
    }

    #[cfg(target_os = "windows")]
    #[ignore = "Requires live WSL2 distro on Windows host (set ABV_WSL_TEST_DISTRO, defaults to ubuntu-f)"]
    #[test]
    fn test_real_windows_wsl2_active_agy_blocks_acp_sync_until_idle() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _scheduler_guard = TEST_SCHEDULER_LOCK.blocking_lock();

        let distro = std::env::var("ABV_WSL_TEST_DISTRO")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "ubuntu-f".to_string());
        let tag = uuid::Uuid::new_v4().to_string();
        let wsl_verify_root = format!("/tmp/abv_wsl_verify_{}", tag);
        let wsl_home_posix = format!("{}/home", wsl_verify_root);
        let wsl_custom_home_unc = format!(
            r"\\wsl.localhost\{}\tmp\abv_wsl_verify_{}\home",
            distro, tag
        );

        struct WslVerifyCleanup {
            distro: String,
            wsl_root: String,
            pid: Option<u32>,
        }

        impl Drop for WslVerifyCleanup {
            fn drop(&mut self) {
                let mut cmd_str = String::new();
                if let Some(pid) = self.pid {
                    cmd_str.push_str(&format!("kill -TERM {} 2>/dev/null || true; ", pid));
                }
                cmd_str.push_str(&format!("rm -rf '{}'\n", self.wsl_root));
                let _ = run_wsl_command_bounded(
                    &["-d", &self.distro, "--", "sh", "-s"],
                    Some(cmd_str.as_bytes()),
                    std::time::Duration::from_secs(5),
                );
            }
        }

        let mut wsl_cleanup = WslVerifyCleanup {
            distro: distro.clone(),
            wsl_root: wsl_verify_root.clone(),
            pid: None,
        };

        let prep_cmd = format!(
            "mkdir -p '{home}/.vscode-server/data/User/globalStorage' '{root}/bin' && cp /bin/sleep '{root}/bin/agy' && chmod +x '{root}/bin/agy'\n",
            home = wsl_home_posix,
            root = wsl_verify_root
        );
        let prep_out = run_wsl_command_bounded(
            &["-d", &distro, "--", "sh", "-s"],
            Some(prep_cmd.as_bytes()),
            std::time::Duration::from_secs(25),
        )
        .expect("prepare isolated WSL2 temp dirs failed");
        assert!(
            prep_out.status.success(),
            "WSL2 prep failed with status {:?}",
            prep_out.status.code()
        );

        let wsl_db_posix = format!(
            "{}/.vscode-server/data/User/globalStorage/state.vscdb",
            wsl_home_posix
        );
        let init_db_cmd = format!(
            "python3 -c \"import sqlite3; c=sqlite3.connect('{}'); c.execute('CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT)'); c.commit(); c.close()\"\n",
            wsl_db_posix
        );
        let init_db_out = run_wsl_command_bounded(
            &["-d", &distro, "--", "sh", "-s"],
            Some(init_db_cmd.as_bytes()),
            std::time::Duration::from_secs(5),
        )
        .expect("init isolated WSL state.vscdb failed");
        assert!(init_db_out.status.success());
        let wsl_db_unc = std::path::PathBuf::from(&wsl_custom_home_unc)
            .join(".vscode-server/data/User/globalStorage/state.vscdb");

        let spawn_cmd = format!(
            "python3 -c \"import subprocess; p=subprocess.Popen(['{root}/bin/agy','60'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True); print(p.pid)\"\n",
            root = wsl_verify_root
        );
        let spawn_out = run_wsl_command_bounded(
            &["-d", &distro, "--", "sh", "-s"],
            Some(spawn_cmd.as_bytes()),
            std::time::Duration::from_secs(5),
        )
        .expect("spawn dummy WSL agy process failed");
        assert!(spawn_out.status.success());
        let spawned_pid: u32 = String::from_utf8_lossy(&spawn_out.stdout)
            .trim()
            .parse()
            .expect("parse WSL agy PID");
        wsl_cleanup.pid = Some(spawned_pid);

        let root_tmp =
            std::env::temp_dir().join(format!("abv_real_wsl_host_{}", uuid::Uuid::new_v4()));
        let tmp_data = root_tmp.join("data");
        let tmp_gemini = root_tmp.join("gemini");
        std::fs::create_dir_all(tmp_data.join("accounts")).unwrap();
        std::fs::create_dir_all(&tmp_gemini).unwrap();
        let _root_guard = TempDirGuard(root_tmp);
        let _abv_guard = EnvVarGuard::set("ABV_DATA_DIR", &tmp_data);
        let _gemini_guard = EnvVarGuard::set("GEMINI_HOME", &tmp_gemini);

        // Isolate only host `agy` process snapshot (`agy.exe --bg-updater` may appear transiently on
        // the developer host), while delegating WSL probe, config, account, and wsl_sync to real
        // host + WSL2 implementations.
        struct LiveWslNoHostAgySeam;

        impl AutoSwitchTestSeam for LiveWslNoHostAgySeam {
            fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
                config::load_app_config()
            }

            fn is_antigravity_running(&self, _client: Option<&str>) -> bool {
                false
            }

            fn is_process_running_by_name(&self, _name: &str) -> bool {
                false
            }

            fn probe_wsl_agy_status(&self, custom_home: Option<&str>) -> WslAgyStatus {
                probe_wsl_agy_status_live(custom_home)
            }

            fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
                account::detect_active_clients_status()
            }

            fn list_accounts(&self) -> Result<Vec<Account>, String> {
                account::list_accounts()
            }

            fn switch_account<'a>(
                &'a self,
                account_id: &'a str,
                target: Option<&'a str>,
                integration: &'a crate::modules::integration::SystemManager,
                pre_write_check: PreWriteCheckFn,
            ) -> BoxFuture<'a, Result<(), String>> {
                Box::pin(account::switch_account_with_pre_write_check(
                    account_id,
                    target,
                    integration,
                    pre_write_check,
                ))
            }
        }

        let _seam_guard = install_test_seam(std::sync::Arc::new(LiveWslNoHostAgySeam));

        let mut app_cfg = crate::models::AppConfig::new();
        app_cfg.wsl_sync_enabled = true;
        app_cfg.wsl_custom_home = Some(wsl_custom_home_unc.clone());
        app_cfg.classic_auto_switch.enabled = true;
        app_cfg.classic_auto_switch.threshold_percentage = 10;
        app_cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        app_cfg.classic_auto_switch.targets = vec!["acp".to_string()];
        config::save_app_config(&app_cfg).unwrap();

        let acp_cur =
            make_account_with_refresh("acp_cur", "acp_cur@test.com", "rt_acp_cur", 0, 100);
        let cand_ok =
            make_account_with_refresh("cand_ok", "cand_ok@test.com", "rt_cand_ok", 80, 100);
        account::save_account(&acp_cur).unwrap();
        account::save_account(&cand_ok).unwrap();
        let to_summary = |acc: &Account| crate::models::AccountSummary {
            id: acc.id.clone(),
            email: acc.email.clone(),
            name: None,
            disabled: false,
            proxy_disabled: false,
            protected_models: HashSet::new(),
            created_at: acc.created_at,
            last_used: acc.last_used,
        };
        let index = crate::models::AccountIndex {
            version: "2.0".to_string(),
            accounts: vec![to_summary(&acp_cur), to_summary(&cand_ok)],
            current_account_id: None,
            current_target_ide: None,
            current_classic_account_id: None,
            current_ide_account_id: None,
            current_agy_account_id: None,
            current_acp_account_id: Some("acp_cur".to_string()),
        };
        account::save_account_index(&index).unwrap();

        let host_sees_agy = process::is_process_running_by_name("agy");
        let wsl_probe_active = probe_wsl_agy_status_live(Some(&wsl_custom_home_unc));
        let wsl_probe_stopped_fallback =
            probe_wsl_agy_status_live(Some(r"\\wsl.localhost\StoppedDistroA\home\dev"));
        let missing_custom_unc = format!(r"\\wsl.localhost\{}\tmp\abv_missing_{}", distro, tag);
        let wsl_probe_missing_path_fallback = probe_wsl_agy_status_live(Some(&missing_custom_unc));
        println!(
            "[WSL_VERIFY] distro={} wsl_agy_pid={} host_sysinfo_agy={} live_wsl_probe={:?} live_stopped_a_fallback={:?} live_missing_path_fallback={:?}",
            distro,
            spawned_pid,
            host_sees_agy,
            wsl_probe_active,
            wsl_probe_stopped_fallback,
            wsl_probe_missing_path_fallback
        );
        assert_eq!(
            wsl_probe_active,
            WslAgyStatus::ActiveInDistro(distro.clone())
        );
        assert_eq!(
            wsl_probe_stopped_fallback,
            WslAgyStatus::ActiveInDistro(distro.clone())
        );
        assert_eq!(
            wsl_probe_missing_path_fallback,
            WslAgyStatus::ActiveInDistro(distro.clone())
        );

        let rt = tokio::runtime::Runtime::new().unwrap();
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();
        let host_acp_token = tmp_gemini.join("antigravity-acp").join("acp_token.json");
        let wsl_home_unc_path = std::path::PathBuf::from(&wsl_custom_home_unc);
        let wsl_standalone = wsl_home_unc_path.join(".gemini/jetski-standalone-oauth-token");
        let wsl_db_backup = wsl_db_unc.with_extension("vscdb.backup");

        let blocked = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("live WSL blocked run timed out")
            .unwrap();
        println!("[WSL_VERIFY] while_wsl_agy_active switched={:?}", blocked);
        assert!(blocked.is_empty());
        assert!(!host_acp_token.exists());
        assert!(!wsl_standalone.exists());
        assert!(!wsl_db_backup.exists());

        let alive_cmd = format!("kill -0 {} && echo ALIVE\n", spawned_pid);
        let alive_out = run_wsl_command_bounded(
            &["-d", &distro, "--", "sh", "-s"],
            Some(alive_cmd.as_bytes()),
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        assert!(
            String::from_utf8_lossy(&alive_out.stdout).contains("ALIVE"),
            "WSL agy process must stay alive when auto-switch skipped"
        );

        // Terminate the dummy WSL agy session cleanly and confirm probe turns SafeIdle.
        let kill_cmd = format!(
            "kill -TERM {} 2>/dev/null || true; for i in $(seq 1 40); do kill -0 {} 2>/dev/null || break; sleep 0.05; done\n",
            spawned_pid, spawned_pid
        );
        let _ = run_wsl_command_bounded(
            &["-d", &distro, "--", "sh", "-s"],
            Some(kill_cmd.as_bytes()),
            std::time::Duration::from_secs(5),
        );
        wsl_cleanup.pid = None;

        let wsl_probe_idle = probe_wsl_agy_status_live(Some(&wsl_custom_home_unc));
        println!(
            "[WSL_VERIFY] after_wsl_agy_exit live_wsl_probe={:?}",
            wsl_probe_idle
        );
        assert!(matches!(
            wsl_probe_idle,
            WslAgyStatus::SafeIdle(
                crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
                    ref path,
                    ref verified_distros_lower,
                }
            ) if path == &wsl_home_unc_path
                && verified_distros_lower.contains(&distro.to_ascii_lowercase())
        ));

        let switched = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("live WSL idle switch run timed out")
            .unwrap();
        println!("[WSL_VERIFY] while_wsl_agy_idle switched={:?}", switched);
        assert_eq!(
            switched,
            vec![("acp".to_string(), "cand_ok@test.com".to_string())]
        );
        assert!(std::fs::read_to_string(&host_acp_token)
            .unwrap()
            .contains("rt_cand_ok"));

        let wsl_oauth_creds = wsl_home_unc_path.join(".gemini/oauth_creds.json");
        let wsl_google_accounts = wsl_home_unc_path.join(".gemini/google_accounts.json");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            if wsl_standalone.exists()
                && wsl_oauth_creds.exists()
                && wsl_google_accounts.exists()
                && wsl_db_backup.exists()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        assert!(
            wsl_standalone.exists(),
            "expected live WSL standalone token"
        );
        assert!(
            wsl_oauth_creds.exists(),
            "expected live WSL oauth_creds.json"
        );
        assert!(
            wsl_google_accounts.exists(),
            "expected live WSL google_accounts.json"
        );
        assert!(
            wsl_db_backup.exists(),
            "expected live WSL state.vscdb.backup"
        );
        let query_db_cmd = format!(
            "python3 -c \"import sqlite3; c=sqlite3.connect('{}'); r=c.execute(\\\"SELECT value FROM ItemTable WHERE key='cloudcode.userState'\\\").fetchone(); print(r[0] if r else 'MISSING')\"\n",
            wsl_db_posix
        );
        let query_out = run_wsl_command_bounded(
            &["-d", &distro, "--", "sh", "-s"],
            Some(query_db_cmd.as_bytes()),
            std::time::Duration::from_secs(5),
        )
        .expect("query isolated WSL state.vscdb failed");
        let user_state = String::from_utf8_lossy(&query_out.stdout)
            .trim()
            .to_string();
        println!(
            "[WSL_VERIFY] wsl_db_backup_exists={} wsl_db_user_state={}",
            wsl_db_backup.exists(),
            user_state
        );
        drop(_seam_guard);
    }

    fn make_weekly_exhausted_account(id: &str, email: &str, tier: &str) -> Account {
        let mut exhausted = make_test_account(id, email, 100, 80, Some(tier));
        let reset_time = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
        let quota = exhausted.quota.as_mut().unwrap();
        quota.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: [("5h", 1.0), ("weekly", 0.0)]
                .into_iter()
                .map(|(window, remaining_fraction)| QuotaBucket {
                    bucket_id: format!("gemini-{window}"),
                    window: window.to_string(),
                    remaining_fraction,
                    reset_time: reset_time.clone(),
                    observed_at: None,
                    cycle_tokens: None,
                    display_name: None,
                    description: None,
                })
                .collect(),
        }]);
        exhausted
    }

    #[test]
    fn test_find_best_candidate_rejects_exhausted_weekly_quota_without_monitored_models() {
        let exhausted = make_weekly_exhausted_account("exhausted", "empty@example.test", "PRO");
        let available = make_test_account("available", "ok@example.test", 40, 40, Some("FREE"));

        let candidate = find_best_candidate("current", &[exhausted, available], 0, &[]).unwrap();
        assert_eq!(candidate.id, "available");
    }

    #[test]
    fn test_classic_auto_switch_respects_weekly_quota_for_current_and_candidates() {
        struct ClassicWeeklyQuotaSeam;

        impl AutoSwitchTestSeam for ClassicWeeklyQuotaSeam {
            fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
                config::load_app_config()
            }

            fn is_antigravity_running(&self, client: Option<&str>) -> bool {
                client != Some("ide")
            }

            fn is_process_running_by_name(&self, _name: &str) -> bool {
                false
            }

            fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
                let index = account::load_account_index()?;
                Ok(ActiveClientsStatus {
                    classic_account_id: index.current_classic_account_id,
                    classic_email: None,
                    ide_account_id: None,
                    ide_email: None,
                    agy_account_id: None,
                    agy_email: None,
                    acp_account_id: None,
                    acp_email: None,
                })
            }

            fn list_accounts(&self) -> Result<Vec<Account>, String> {
                account::list_accounts()
            }

            fn switch_account<'a>(
                &'a self,
                account_id: &'a str,
                target: Option<&'a str>,
                _integration: &'a crate::modules::integration::SystemManager,
                pre_write_check: PreWriteCheckFn,
            ) -> BoxFuture<'a, Result<(), String>> {
                let account_id = account_id.to_string();
                let target = target.map(str::to_string);
                Box::pin(async move {
                    let _verified_wsl_scope = pre_write_check()?;
                    assert_eq!(target.as_deref(), Some("classic"));
                    account::set_current_account_id_with_target(&account_id, target.as_deref())
                })
            }
        }

        let _sandbox = config::TestDataDirGuard::new("classic_weekly_quota");
        let _scheduler_guard = TEST_SCHEDULER_LOCK.blocking_lock();
        let _seam_guard = install_test_seam(std::sync::Arc::new(ClassicWeeklyQuotaSeam));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        let current = make_weekly_exhausted_account("current", "current@example.test", "PRO");
        let exhausted = make_weekly_exhausted_account("exhausted", "empty@example.test", "ULTRA");
        let available = make_test_account("available", "ok@example.test", 40, 40, Some("FREE"));
        let [current_id, _, available_id] = [current, exhausted, available].map(|fixture| {
            let mut saved = account::add_account(fixture.email, None, fixture.token).unwrap();
            saved.quota = fixture.quota;
            account::save_account(&saved).unwrap();
            saved.id
        });

        for monitored_models in [vec!["gemini".to_string(), "claude".to_string()], vec![]] {
            account::set_current_account_id_with_target(&current_id, Some("classic")).unwrap();
            let mut cfg = config::load_app_config().unwrap();
            cfg.classic_auto_switch.enabled = true;
            cfg.classic_auto_switch.threshold_percentage = 0;
            cfg.classic_auto_switch.monitored_models = monitored_models.clone();
            cfg.classic_auto_switch.targets = vec!["classic".to_string()];
            cfg.wsl_sync_enabled = false;
            config::save_generic_app_config(cfg).unwrap();
            clear_target_cooldowns_for_test();

            let switched = rt
                .block_on(async {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        check_and_auto_switch_all(&proxy_state, None),
                    )
                    .await
                })
                .expect("Classic switch timed out")
                .unwrap();

            assert_eq!(
                switched,
                vec![("classic".to_string(), "ok@example.test".to_string())],
                "monitored_models={monitored_models:?}",
            );
            let index = account::load_account_index().unwrap();
            assert_eq!(
                index.current_classic_account_id.as_ref(),
                Some(&available_id)
            );
            assert_eq!(index.current_target_ide.as_deref(), Some("classic"));
        }
    }

    #[test]
    fn test_check_and_auto_switch_all_config_flips_wsl_enabled_between_preflight_and_write_stays_denied(
    ) {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _scheduler_guard = TEST_SCHEDULER_LOCK.blocking_lock();

        let root_tmp =
            std::env::temp_dir().join(format!("abv_cfg_flip_wsl_{}", uuid::Uuid::new_v4()));
        let tmp_data = root_tmp.join("data");
        let tmp_gemini = root_tmp.join("gemini");
        let unverified_wsl_home = root_tmp.join("unverified_wsl_home");
        std::fs::create_dir_all(tmp_data.join("accounts")).unwrap();
        std::fs::create_dir_all(&tmp_gemini).unwrap();
        std::fs::create_dir_all(unverified_wsl_home.join(".vscode-server/data/User/globalStorage"))
            .unwrap();
        let wsl_db = unverified_wsl_home.join(".vscode-server/data/User/globalStorage/state.vscdb");
        let conn = rusqlite::Connection::open(&wsl_db).unwrap();
        conn.execute(
            "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT);",
            [],
        )
        .unwrap();
        let _root_guard = TempDirGuard(root_tmp);
        let _abv_guard = EnvVarGuard::set("ABV_DATA_DIR", &tmp_data);
        let _gemini_guard = EnvVarGuard::set("GEMINI_HOME", &tmp_gemini);

        let seam = std::sync::Arc::new(RealDispatchProcessSeam {
            agy_running: std::sync::atomic::AtomicBool::new(false),
            wsl_status: Mutex::new(WslAgyStatus::ActiveInDistro("Ubuntu".to_string())),
        });
        let _seam_guard = install_test_seam(seam);

        let mut app_cfg = crate::models::AppConfig::new();
        app_cfg.wsl_sync_enabled = false;
        app_cfg.classic_auto_switch.enabled = true;
        app_cfg.classic_auto_switch.threshold_percentage = 10;
        app_cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        app_cfg.classic_auto_switch.targets = vec!["acp".to_string()];
        config::save_app_config(&app_cfg).unwrap();

        let acp_cur =
            make_account_with_refresh("acp_cur", "acp_cur@test.com", "rt_acp_cur", 0, 100);
        let cand_ok =
            make_account_with_refresh("cand_ok", "cand_ok@test.com", "rt_cand_ok", 80, 100);
        account::save_account(&acp_cur).unwrap();
        account::save_account(&cand_ok).unwrap();
        let to_summary = |acc: &Account| crate::models::AccountSummary {
            id: acc.id.clone(),
            email: acc.email.clone(),
            name: None,
            disabled: false,
            proxy_disabled: false,
            protected_models: HashSet::new(),
            created_at: acc.created_at,
            last_used: acc.last_used,
        };
        let index = crate::models::AccountIndex {
            version: "2.0".to_string(),
            accounts: vec![to_summary(&acp_cur), to_summary(&cand_ok)],
            current_account_id: None,
            current_target_ide: None,
            current_classic_account_id: None,
            current_ide_account_id: None,
            current_agy_account_id: None,
            current_acp_account_id: Some("acp_cur".to_string()),
        };
        account::save_account_index(&index).unwrap();

        let wsl_home_str = unverified_wsl_home.to_string_lossy().to_string();
        let hook_triggered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hook_triggered_clone = hook_triggered.clone();
        let _hook_guard = account::install_post_prepare_test_hook(move |acc_id, _target| {
            if acc_id == "cand_ok" {
                let mut flipped = config::load_app_config().unwrap();
                flipped.wsl_sync_enabled = true;
                flipped.wsl_custom_home = Some(wsl_home_str.clone());
                config::save_app_config(&flipped).unwrap();
                hook_triggered_clone.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });

        let rt = tokio::runtime::Runtime::new().unwrap();
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();
        let switched = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("config flip transition timed out")
            .unwrap();
        assert_eq!(
            switched,
            vec![("acp".to_string(), "cand_ok@test.com".to_string())]
        );
        assert!(hook_triggered.load(std::sync::atomic::Ordering::SeqCst));

        // Give any background WSL thread time to flush if a fallback regression ever occurred.
        std::thread::sleep(std::time::Duration::from_millis(250));

        let host_acp_token = tmp_gemini.join("antigravity-acp").join("acp_token.json");
        assert!(host_acp_token.exists());
        assert!(std::fs::read_to_string(&host_acp_token)
            .unwrap()
            .contains("rt_cand_ok"));

        let wsl_standalone = unverified_wsl_home.join(".gemini/jetski-standalone-oauth-token");
        let wsl_db_backup = wsl_db.with_extension("vscdb.backup");
        assert!(!wsl_standalone.exists());
        assert!(!wsl_db_backup.exists());

        // Cross-platform verification of writer enforcement when disk config flipped enabled:
        // automated `Denied` stays blocked, while manual `None` syncs normally.
        crate::modules::wsl_sync::sync_account_to_wsl_blocking_with_scope(
            &cand_ok,
            std::time::Duration::from_secs(2),
            Some(crate::modules::wsl_sync::VerifiedWslSyncScope::Denied {
                reason: "WSL sync was disabled during auto-switch pre-flight".to_string(),
            }),
        );
        assert!(!wsl_standalone.exists());
        assert!(!wsl_db_backup.exists());

        crate::modules::wsl_sync::sync_account_to_wsl_blocking_with_scope(
            &cand_ok,
            std::time::Duration::from_secs(2),
            None,
        );
        assert!(wsl_standalone.exists());
        assert!(wsl_db_backup.exists());
    }

    #[test]
    fn test_check_and_auto_switch_all_aborts_before_credential_write_when_agy_becomes_active_during_prepare(
    ) {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _scheduler_guard = TEST_SCHEDULER_LOCK.blocking_lock();
        clear_target_cooldowns_for_test();

        let root_tmp =
            std::env::temp_dir().join(format!("abv_prepare_busy_abort_{}", uuid::Uuid::new_v4()));
        let tmp_data = root_tmp.join("data");
        let tmp_gemini = root_tmp.join("gemini");
        let wsl_home = root_tmp.join("wsl_home");
        std::fs::create_dir_all(tmp_data.join("accounts")).unwrap();
        std::fs::create_dir_all(&tmp_gemini).unwrap();
        std::fs::create_dir_all(wsl_home.join(".vscode-server/data/User/globalStorage")).unwrap();
        let wsl_db = wsl_home.join(".vscode-server/data/User/globalStorage/state.vscdb");
        let conn = rusqlite::Connection::open(&wsl_db).unwrap();
        conn.execute(
            "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT);",
            [],
        )
        .unwrap();
        let _root_guard = TempDirGuard(root_tmp);
        let _abv_guard = EnvVarGuard::set("ABV_DATA_DIR", &tmp_data);
        let _gemini_guard = EnvVarGuard::set("GEMINI_HOME", &tmp_gemini);

        let seam = std::sync::Arc::new(RealDispatchProcessSeam {
            agy_running: std::sync::atomic::AtomicBool::new(false),
            wsl_status: Mutex::new(WslAgyStatus::SafeIdle(
                crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
                    path: wsl_home.clone(),
                    verified_distros_lower: HashSet::new(),
                },
            )),
        });
        let _seam_guard = install_test_seam(seam.clone());

        let mut app_cfg = crate::models::AppConfig::new();
        app_cfg.wsl_sync_enabled = true;
        app_cfg.wsl_custom_home = Some(wsl_home.to_string_lossy().to_string());
        app_cfg.classic_auto_switch.enabled = true;
        app_cfg.classic_auto_switch.threshold_percentage = 10;
        app_cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
        app_cfg.classic_auto_switch.targets = vec!["acp".to_string()];
        config::save_app_config(&app_cfg).unwrap();

        let acp_cur =
            make_account_with_refresh("acp_cur", "acp_cur@test.com", "rt_acp_cur", 0, 100);
        let cand_ok =
            make_account_with_refresh("cand_ok", "cand_ok@test.com", "rt_cand_ok", 80, 100);
        account::save_account(&acp_cur).unwrap();
        account::save_account(&cand_ok).unwrap();
        let to_summary = |acc: &Account| crate::models::AccountSummary {
            id: acc.id.clone(),
            email: acc.email.clone(),
            name: None,
            disabled: false,
            proxy_disabled: false,
            protected_models: HashSet::new(),
            created_at: acc.created_at,
            last_used: acc.last_used,
        };
        let index = crate::models::AccountIndex {
            version: "2.0".to_string(),
            accounts: vec![to_summary(&acp_cur), to_summary(&cand_ok)],
            current_account_id: None,
            current_target_ide: None,
            current_classic_account_id: None,
            current_ide_account_id: None,
            current_agy_account_id: None,
            current_acp_account_id: Some("acp_cur".to_string()),
        };
        account::save_account_index(&index).unwrap();

        let host_acp_token = tmp_gemini.join("antigravity-acp").join("acp_token.json");
        let wsl_standalone = wsl_home.join(".gemini/jetski-standalone-oauth-token");
        let wsl_db_backup = wsl_db.with_extension("vscdb.backup");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        // Subcase A: On Windows, host `agy` turns active during async account preparation.
        // ACP only conflicts with host `agy` there when its fallback WSL sync is enabled;
        // on other platforms ACP credentials are isolated and no WSL write path exists.
        #[cfg(target_os = "windows")]
        {
            let seam_a = seam.clone();
            let _hook_a = account::install_post_prepare_test_hook(move |acc_id, _| {
                if acc_id == "cand_ok" {
                    seam_a
                        .agy_running
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
            });
            let switched = rt
                .block_on(async {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        check_and_auto_switch_all(&proxy_state, None),
                    )
                    .await
                })
                .expect("subcase A timed out")
                .unwrap();
            assert!(switched.is_empty());
            assert!(!host_acp_token.exists());
            assert!(!wsl_standalone.exists());
            assert!(!wsl_db_backup.exists());
            assert_eq!(
                account::load_account_index()
                    .unwrap()
                    .current_acp_account_id
                    .as_deref(),
                Some("acp_cur")
            );
        }

        // Subcase B: WSL distro turns busy during async account preparation.
        seam.agy_running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        {
            let seam_b = seam.clone();
            let _hook_b = account::install_post_prepare_test_hook(move |acc_id, _| {
                if acc_id == "cand_ok" {
                    *seam_b.wsl_status.lock().unwrap() =
                        WslAgyStatus::ActiveInDistro("Ubuntu".to_string());
                }
            });
            let switched = rt
                .block_on(async {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        check_and_auto_switch_all(&proxy_state, None),
                    )
                    .await
                })
                .expect("subcase B timed out")
                .unwrap();
            assert!(switched.is_empty());
            assert!(!host_acp_token.exists());
            assert!(!wsl_standalone.exists());
            assert!(!wsl_db_backup.exists());
            assert_eq!(
                account::load_account_index()
                    .unwrap()
                    .current_acp_account_id
                    .as_deref(),
                Some("acp_cur")
            );
        }

        // Subcase C: Recovery once idle confirms aborts did not record a target cooldown.
        *seam.wsl_status.lock().unwrap() = WslAgyStatus::SafeIdle(
            crate::modules::wsl_sync::VerifiedWslSyncScope::PinnedCustomHome {
                path: wsl_home,
                verified_distros_lower: HashSet::new(),
            },
        );
        let switched_ok = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("subcase C timed out")
            .unwrap();
        assert_eq!(
            switched_ok,
            vec![("acp".to_string(), "cand_ok@test.com".to_string())]
        );
        assert!(host_acp_token.exists());
        assert_eq!(
            account::load_account_index()
                .unwrap()
                .current_acp_account_id
                .as_deref(),
            Some("cand_ok")
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "Requires Windows host with a running WSL2 distro (e.g. ubuntu-f)"]
    fn test_real_windows_wsl2_transition_config_flip_and_busy_during_prepare() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _scheduler_guard = TEST_SCHEDULER_LOCK.blocking_lock();

        let distro = std::env::var("ABV_WSL_TEST_DISTRO")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "ubuntu-f".to_string());
        let tag = uuid::Uuid::new_v4().to_string();
        let wsl_verify_root = format!("/tmp/abv_wsl_transition_{}", tag);
        let wsl_home_posix = format!("{}/home", wsl_verify_root);
        let wsl_custom_home_unc = format!(
            r"\\wsl.localhost\{}\tmp\abv_wsl_transition_{}\home",
            distro, tag
        );

        struct WslTransitionCleanup {
            distro: String,
            wsl_root: String,
            pid: std::sync::Arc<Mutex<Option<u32>>>,
        }

        impl Drop for WslTransitionCleanup {
            fn drop(&mut self) {
                let mut cmd_str = String::new();
                if let Some(pid) = *self.pid.lock().unwrap() {
                    cmd_str.push_str(&format!("kill -TERM {} 2>/dev/null || true; ", pid));
                }
                cmd_str.push_str(&format!("rm -rf '{}'\n", self.wsl_root));
                let _ = run_wsl_command_bounded(
                    &["-d", &self.distro, "--", "sh", "-s"],
                    Some(cmd_str.as_bytes()),
                    std::time::Duration::from_secs(5),
                );
            }
        }

        let live_pid = std::sync::Arc::new(Mutex::new(None));
        let _wsl_cleanup = WslTransitionCleanup {
            distro: distro.clone(),
            wsl_root: wsl_verify_root.clone(),
            pid: live_pid.clone(),
        };

        let prep_cmd = format!(
            "mkdir -p '{home}/.vscode-server/data/User/globalStorage' '{root}/bin' && cp /bin/sleep '{root}/bin/agy' && chmod +x '{root}/bin/agy'\n",
            home = wsl_home_posix,
            root = wsl_verify_root
        );
        let prep_out = run_wsl_command_bounded(
            &["-d", &distro, "--", "sh", "-s"],
            Some(prep_cmd.as_bytes()),
            std::time::Duration::from_secs(25),
        )
        .expect("prepare isolated WSL2 transition dirs failed");
        assert!(prep_out.status.success());

        let wsl_db_posix = format!(
            "{}/.vscode-server/data/User/globalStorage/state.vscdb",
            wsl_home_posix
        );
        let init_db_cmd = format!(
            "python3 -c \"import sqlite3; c=sqlite3.connect('{}'); c.execute('CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value TEXT)'); c.commit(); c.close()\"\n",
            wsl_db_posix
        );
        assert!(run_wsl_command_bounded(
            &["-d", &distro, "--", "sh", "-s"],
            Some(init_db_cmd.as_bytes()),
            std::time::Duration::from_secs(5),
        )
        .expect("init isolated WSL state.vscdb failed")
        .status
        .success());
        let wsl_db_unc = std::path::PathBuf::from(&wsl_custom_home_unc)
            .join(".vscode-server/data/User/globalStorage/state.vscdb");

        let root_tmp =
            std::env::temp_dir().join(format!("abv_real_wsl_transition_{}", uuid::Uuid::new_v4()));
        let tmp_data = root_tmp.join("data");
        let tmp_gemini = root_tmp.join("gemini");
        std::fs::create_dir_all(tmp_data.join("accounts")).unwrap();
        std::fs::create_dir_all(&tmp_gemini).unwrap();
        let _root_guard = TempDirGuard(root_tmp);
        let _abv_guard = EnvVarGuard::set("ABV_DATA_DIR", &tmp_data);
        let _gemini_guard = EnvVarGuard::set("GEMINI_HOME", &tmp_gemini);

        struct LiveWslTransitionSeam;

        impl AutoSwitchTestSeam for LiveWslTransitionSeam {
            fn load_app_config(&self) -> Result<crate::models::AppConfig, String> {
                config::load_app_config()
            }

            fn is_antigravity_running(&self, _client: Option<&str>) -> bool {
                false
            }

            fn is_process_running_by_name(&self, _name: &str) -> bool {
                false
            }

            fn probe_wsl_agy_status(&self, custom_home: Option<&str>) -> WslAgyStatus {
                probe_wsl_agy_status_live(custom_home)
            }

            fn detect_active_clients_status(&self) -> Result<ActiveClientsStatus, String> {
                account::detect_active_clients_status()
            }

            fn list_accounts(&self) -> Result<Vec<Account>, String> {
                account::list_accounts()
            }

            fn switch_account<'a>(
                &'a self,
                account_id: &'a str,
                target: Option<&'a str>,
                integration: &'a crate::modules::integration::SystemManager,
                pre_write_check: PreWriteCheckFn,
            ) -> BoxFuture<'a, Result<(), String>> {
                Box::pin(account::switch_account_with_pre_write_check(
                    account_id,
                    target,
                    integration,
                    pre_write_check,
                ))
            }
        }

        let _seam_guard = install_test_seam(std::sync::Arc::new(LiveWslTransitionSeam));

        let spawn_wsl_agy = || -> u32 {
            let spawn_cmd = format!(
                "python3 -c \"import subprocess; p=subprocess.Popen(['{root}/bin/agy','60'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True); print(p.pid)\"\n",
                root = wsl_verify_root
            );
            let out = run_wsl_command_bounded(
                &["-d", &distro, "--", "sh", "-s"],
                Some(spawn_cmd.as_bytes()),
                std::time::Duration::from_secs(5),
            )
            .expect("spawn dummy WSL agy process failed");
            assert!(out.status.success());
            let pid: u32 = String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse()
                .expect("parse WSL agy PID");
            *live_pid.lock().unwrap() = Some(pid);
            pid
        };

        let kill_wsl_agy = |pid: u32| {
            let kill_cmd = format!(
                "kill -TERM {} 2>/dev/null || true; for i in $(seq 1 40); do kill -0 {} 2>/dev/null || break; sleep 0.05; done\n",
                pid, pid
            );
            let _ = run_wsl_command_bounded(
                &["-d", &distro, "--", "sh", "-s"],
                Some(kill_cmd.as_bytes()),
                std::time::Duration::from_secs(5),
            );
            *live_pid.lock().unwrap() = None;
        };

        let is_wsl_pid_alive = |pid: u32| -> bool {
            let cmd = format!("kill -0 {} && echo ALIVE\n", pid);
            let out = run_wsl_command_bounded(
                &["-d", &distro, "--", "sh", "-s"],
                Some(cmd.as_bytes()),
                std::time::Duration::from_secs(5),
            )
            .unwrap();
            String::from_utf8_lossy(&out.stdout).contains("ALIVE")
        };

        let acp_cur =
            make_account_with_refresh("acp_cur", "acp_cur@test.com", "rt_acp_cur", 0, 100);
        let cand_ok =
            make_account_with_refresh("cand_ok", "cand_ok@test.com", "rt_cand_ok", 80, 100);
        account::save_account(&acp_cur).unwrap();
        account::save_account(&cand_ok).unwrap();
        let to_summary = |acc: &Account| crate::models::AccountSummary {
            id: acc.id.clone(),
            email: acc.email.clone(),
            name: None,
            disabled: false,
            proxy_disabled: false,
            protected_models: HashSet::new(),
            created_at: acc.created_at,
            last_used: acc.last_used,
        };
        let reset_state = |wsl_enabled: bool| {
            let mut app_cfg = crate::models::AppConfig::new();
            app_cfg.wsl_sync_enabled = wsl_enabled;
            app_cfg.wsl_custom_home = Some(wsl_custom_home_unc.clone());
            app_cfg.classic_auto_switch.enabled = true;
            app_cfg.classic_auto_switch.threshold_percentage = 10;
            app_cfg.classic_auto_switch.monitored_models = vec!["gemini".to_string()];
            app_cfg.classic_auto_switch.targets = vec!["acp".to_string()];
            config::save_app_config(&app_cfg).unwrap();
            let index = crate::models::AccountIndex {
                version: "2.0".to_string(),
                accounts: vec![to_summary(&acp_cur), to_summary(&cand_ok)],
                current_account_id: None,
                current_target_ide: None,
                current_classic_account_id: None,
                current_ide_account_id: None,
                current_agy_account_id: None,
                current_acp_account_id: Some("acp_cur".to_string()),
            };
            account::save_account_index(&index).unwrap();
            clear_target_cooldowns_for_test();
        };

        let host_acp_token = tmp_gemini.join("antigravity-acp").join("acp_token.json");
        let wsl_home_unc_path = std::path::PathBuf::from(&wsl_custom_home_unc);
        let wsl_standalone = wsl_home_unc_path.join(".gemini/jetski-standalone-oauth-token");
        let wsl_db_backup = wsl_db_unc.with_extension("vscdb.backup");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let proxy_state = crate::commands::proxy::ProxyServiceState::new();

        // Transition 1: Disk `wsl_sync_enabled` flips false -> true between pre-flight and write
        // while live WSL2 `agy` runs in `ubuntu-f`. Automated `Denied` stays blocked (no WSL writes).
        let pid_t1 = spawn_wsl_agy();
        reset_state(false);
        {
            let custom_home_clone = wsl_custom_home_unc.clone();
            let _hook_t1 = account::install_post_prepare_test_hook(move |acc_id, _| {
                if acc_id == "cand_ok" {
                    let mut flipped = config::load_app_config().unwrap();
                    flipped.wsl_sync_enabled = true;
                    flipped.wsl_custom_home = Some(custom_home_clone.clone());
                    config::save_app_config(&flipped).unwrap();
                }
            });
            let switched_t1 = rt
                .block_on(async {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        check_and_auto_switch_all(&proxy_state, None),
                    )
                    .await
                })
                .expect("transition 1 timed out")
                .unwrap();
            println!("[WSL_TRANSITION] config_flip switched={:?}", switched_t1);
            assert_eq!(
                switched_t1,
                vec![("acp".to_string(), "cand_ok@test.com".to_string())]
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(std::fs::read_to_string(&host_acp_token)
            .unwrap()
            .contains("rt_cand_ok"));
        assert!(!wsl_standalone.exists());
        assert!(!wsl_db_backup.exists());
        assert!(is_wsl_pid_alive(pid_t1));
        kill_wsl_agy(pid_t1);

        // Transition 2: Pre-flight sees WSL2 SafeIdle, then live WSL2 `agy` spawns during
        // account preparation in `account.rs` before `pre_write_check` runs.
        let _ = std::fs::remove_file(&host_acp_token);
        reset_state(true);
        assert!(matches!(
            probe_wsl_agy_status_live(Some(&wsl_custom_home_unc)),
            WslAgyStatus::SafeIdle(_)
        ));
        {
            let distro_c = distro.clone();
            let root_c = wsl_verify_root.clone();
            let pid_slot = live_pid.clone();
            let _hook_t2 = account::install_post_prepare_test_hook(move |acc_id, _| {
                if acc_id == "cand_ok" {
                    let spawn_cmd = format!(
                        "python3 -c \"import subprocess; p=subprocess.Popen(['{root}/bin/agy','60'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True); print(p.pid)\"\n",
                        root = root_c
                    );
                    let out = run_wsl_command_bounded(
                        &["-d", &distro_c, "--", "sh", "-s"],
                        Some(spawn_cmd.as_bytes()),
                        std::time::Duration::from_secs(5),
                    )
                    .expect("hook spawn WSL agy failed");
                    assert!(out.status.success());
                    let pid: u32 = String::from_utf8_lossy(&out.stdout)
                        .trim()
                        .parse()
                        .expect("parse hook WSL agy PID");
                    *pid_slot.lock().unwrap() = Some(pid);
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
            });

            let switched_t2 = rt
                .block_on(async {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        check_and_auto_switch_all(&proxy_state, None),
                    )
                    .await
                })
                .expect("transition 2 timed out")
                .unwrap();
            println!(
                "[WSL_TRANSITION] idle_to_busy_during_prepare switched={:?}",
                switched_t2
            );
            assert!(switched_t2.is_empty());
        }
        assert!(!host_acp_token.exists());
        assert!(!wsl_standalone.exists());
        assert!(!wsl_db_backup.exists());
        assert_eq!(
            account::load_account_index()
                .unwrap()
                .current_acp_account_id
                .as_deref(),
            Some("acp_cur")
        );
        let pid_t2 = live_pid.lock().unwrap().expect("expected hook spawned PID");
        assert!(is_wsl_pid_alive(pid_t2));

        // Cleanup WSL2 `agy` and confirm subsequent run completes cleanly.
        kill_wsl_agy(pid_t2);
        let recovered = rt
            .block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    check_and_auto_switch_all(&proxy_state, None),
                )
                .await
            })
            .expect("transition recovery timed out")
            .unwrap();
        println!(
            "[WSL_TRANSITION] recovery_after_idle switched={:?}",
            recovered
        );
        assert_eq!(
            recovered,
            vec![("acp".to_string(), "cand_ok@test.com".to_string())]
        );
        assert!(std::fs::read_to_string(&host_acp_token)
            .unwrap()
            .contains("rt_cand_ok"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            if wsl_standalone.exists() && wsl_db_backup.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(wsl_standalone.exists());
        assert!(wsl_db_backup.exists());
    }
}
