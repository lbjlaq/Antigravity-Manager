use super::{is_antigravity_ide_str, SwitchEngine};
use crate::types::TargetHost;
use anyhow::Result;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const ACTIVE_HOSTS_CACHE_TTL: Duration = Duration::from_secs(2);
static ACTIVE_HOSTS_CACHE: OnceLock<Mutex<Option<(Instant, crate::types::ActiveHostStatus)>>> =
    OnceLock::new();

impl SwitchEngine {
    /// 精简跨平台进程刷新：仅按需读取 cmd/exe（及可选 memory），避免拉取全量 env/cwd/disk 元数据，
    /// 显著降低 Windows `OpenProcess` 与 Linux `/proc` 遍历开销
    pub(crate) fn refresh_processes_minimal(sys: &mut System, include_memory: bool) {
        let mut kind = ProcessRefreshKind::new()
            .with_cmd(UpdateKind::OnlyIfNotSet)
            .with_exe(UpdateKind::OnlyIfNotSet);
        if include_memory {
            kind = kind.with_memory();
        }
        sys.refresh_processes_specifics(ProcessesToUpdate::All, kind);
    }

    /// 主动失效宿主进程探活缓存（如切号/杀进程后立即重新探测）
    pub fn invalidate_active_hosts_cache() {
        if let Some(lock) = ACTIVE_HOSTS_CACHE.get() {
            if let Ok(mut guard) = lock.lock() {
                *guard = None;
            }
        }
    }
    /// 排除本管理器/CLI/守护进程自身，防止误判或误杀
    pub(super) fn is_manager_or_tools_process(pid: u32, name: &str, exe: &str, cmd: &str) -> bool {
        if pid == std::process::id() {
            return true;
        }
        name.contains("antigravity-tools")
            || exe.contains("antigravity-tools")
            || name.contains("antigravity-manager")
            || exe.contains("antigravity-manager")
            || name.starts_with("am-gui")
            || name.starts_with("am-cli")
            || name.starts_with("am-daemon")
            || exe.contains("/am-gui")
            || exe.contains("\\am-gui")
            || exe.contains("/am-cli")
            || exe.contains("\\am-cli")
            || cmd.contains("antigravity-tools")
    }

    /// 判定是否为子进程/helper（排除出主进程根列表，确保 language_server 只能作为后代被定位）
    pub(super) fn is_helper_process(name: &str, cmd: &str, exe: &str) -> bool {
        cmd.contains("--type=")
            || name.contains("helper")
            || name.contains("crashpad")
            || name.contains("language_server")
            || exe.contains("language_server")
            || name == "agy"
            || name == "agy.exe"
            || exe.ends_with("/agy")
            || exe.ends_with("\\agy.exe")
    }

    /// 跨平台判定是否为 Antigravity 经典版进程（macOS / Windows / Linux），严格隔离 IDE 与管理器自身
    pub(super) fn is_classic_process(pid: u32, name: &str, exe: &str, cmd: &str) -> bool {
        if Self::is_manager_or_tools_process(pid, name, exe, cmd) {
            return false;
        }
        if is_antigravity_ide_str(name)
            || is_antigravity_ide_str(exe)
            || is_antigravity_ide_str(cmd)
        {
            return false;
        }
        let in_antigravity_dir = exe.contains("\\antigravity\\") || exe.contains("/antigravity/");
        let is_antigravity_subdir_binary = in_antigravity_dir
            && (name.contains("antigravity")
                || name.contains("language_server")
                || name.contains("crashpad")
                || exe.contains("\\antigravity\\resources\\")
                || exe.contains("/antigravity/resources/")
                || exe.contains("\\antigravity\\helpers\\")
                || exe.contains("/antigravity/helpers/"));
        exe.contains("antigravity.app")
            || cmd.contains("antigravity.app")
            || name == "antigravity"
            || name == "antigravity.exe"
            || exe.ends_with("/antigravity")
            || exe.ends_with("\\antigravity.exe")
            || is_antigravity_subdir_binary
    }

    /// 跨平台判定是否为 language_server / agy 语言服务子进程
    pub(super) fn is_language_server_process(
        name: &str,
        exe: &str,
        cmd: &str,
        include_agy: bool,
    ) -> bool {
        if name.contains("language_server") || exe.contains("language_server") {
            return true;
        }
        if include_agy {
            return name == "agy"
                || name == "agy.exe"
                || exe.ends_with("/agy")
                || exe.ends_with("\\agy.exe")
                || cmd.contains("--hub");
        }
        false
    }

    /// 从进程命令行参数中提取 --user-data-dir 路径（支持 `--user-data-dir=PATH` 与 `--user-data-dir PATH`）
    pub(super) fn extract_user_data_dir_from_cmd(args: &[std::ffi::OsString]) -> Option<PathBuf> {
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let s = arg.to_string_lossy();
            if let Some(val) = s.strip_prefix("--user-data-dir=") {
                if !val.trim().is_empty() {
                    return Some(PathBuf::from(val.trim()));
                }
            } else if s == "--user-data-dir" {
                if let Some(next) = iter.next() {
                    let val = next.to_string_lossy();
                    if !val.trim().is_empty() {
                        return Some(PathBuf::from(val.trim()));
                    }
                }
            }
        }
        None
    }

    /// 强制终止单个进程（Windows 用 taskkill /F /PID，Unix 用 kill -9）
    pub(super) fn force_kill_pid(pid: u32) {
        Self::force_kill_pid_impl(pid, false);
    }

    fn force_kill_pid_impl(pid: u32, tree: bool) {
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            let pid_str = pid.to_string();
            let mut args = vec!["/F"];
            if tree {
                args.push("/T");
            }
            args.push("/PID");
            args.push(&pid_str);
            let _ = std::process::Command::new("taskkill")
                .args(&args)
                .creation_flags(0x08000000) // CREATE_NO_WINDOW
                .output();
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = tree;
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid.to_string()])
                .output();
        }
    }

    /// 判定经典版是否正在运行
    pub fn is_classic_running() -> bool {
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        for (pid, process) in sys.processes() {
            let name = process.name().to_string_lossy().to_lowercase();
            let exe = process
                .exe()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let cmd = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");

            if Self::is_classic_process(pid.as_u32(), &name, &exe, &cmd) {
                return true;
            }
        }
        false
    }

    /// 判定 Antigravity IDE 是否正在运行
    pub fn is_ide_running() -> bool {
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        for (pid, process) in sys.processes() {
            let name = process.name().to_string_lossy().to_lowercase();
            let exe = process
                .exe()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let cmd = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");

            if Self::is_manager_or_tools_process(pid.as_u32(), &name, &exe, &cmd) {
                continue;
            }

            if is_antigravity_ide_str(&name)
                || is_antigravity_ide_str(&exe)
                || is_antigravity_ide_str(&cmd)
            {
                return true;
            }
        }
        false
    }

    /// 获取 Antigravity 经典版主进程根 PID（跨平台，排除 helper）
    pub(super) fn get_classic_main_pids(sys: &System) -> Vec<u32> {
        let mut roots = Vec::new();
        for (pid, process) in sys.processes() {
            let pid_u32 = pid.as_u32();
            let name = process.name().to_string_lossy().to_lowercase();
            let exe = process
                .exe()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let cmd = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");

            if Self::is_classic_process(pid_u32, &name, &exe, &cmd)
                && !Self::is_helper_process(&name, &cmd, &exe)
            {
                roots.push(pid_u32);
            }
        }
        roots
    }

    /// 获取 Antigravity IDE 主进程根 PID（跨平台，排除 helper 与管理器自身）
    pub(super) fn get_ide_main_pids(sys: &System) -> Vec<u32> {
        let mut roots = Vec::new();
        for (pid, process) in sys.processes() {
            let pid_u32 = pid.as_u32();
            let name = process.name().to_string_lossy().to_lowercase();
            let exe = process
                .exe()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let cmd = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");

            if Self::is_manager_or_tools_process(pid_u32, &name, &exe, &cmd) {
                continue;
            }

            if (is_antigravity_ide_str(&name)
                || is_antigravity_ide_str(&exe)
                || is_antigravity_ide_str(&cmd))
                && !Self::is_helper_process(&name, &cmd, &exe)
            {
                roots.push(pid_u32);
            }
        }
        roots
    }

    /// 广度优先展开进程后代 PID
    pub(super) fn expand_descendants(sys: &System, roots: &[u32]) -> Vec<u32> {
        let mut descendants = Vec::new();
        let mut frontier = roots.to_vec();
        let mut visited: std::collections::HashSet<u32> = roots.iter().cloned().collect();

        while let Some(parent) = frontier.pop() {
            for (pid, process) in sys.processes() {
                if process.parent().map(|p| p.as_u32()) == Some(parent) {
                    let pid_u32 = pid.as_u32();
                    if visited.insert(pid_u32) {
                        descendants.push(pid_u32);
                        frontier.push(pid_u32);
                    }
                }
            }
        }
        descendants
    }

    /// 热切：终止经典版旗下 language_server 并返回杀死的 PID 列表
    pub fn kill_classic_language_server_and_get_pids() -> Result<Vec<u32>> {
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        let roots = Self::get_classic_main_pids(&sys);
        let descendants = Self::expand_descendants(&sys, &roots);

        let mut killed = Vec::new();
        for pid_u32 in descendants {
            if let Some(process) = sys.process(sysinfo::Pid::from_u32(pid_u32)) {
                let name = process.name().to_string_lossy().to_lowercase();
                let exe = process
                    .exe()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let cmd = process
                    .cmd()
                    .iter()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .collect::<Vec<_>>()
                    .join(" ");

                if Self::is_language_server_process(&name, &exe, &cmd, false) {
                    Self::force_kill_pid(pid_u32);
                    killed.push(pid_u32);
                }
            }
        }

        // 补救扫盲：若进程树断裂未展开，通过精准命令行特征匹配
        if killed.is_empty() {
            for (pid, process) in sys.processes() {
                let pid_u32 = pid.as_u32();
                let name = process.name().to_string_lossy().to_lowercase();
                let exe = process
                    .exe()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let cmd = process
                    .cmd()
                    .iter()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .collect::<Vec<_>>()
                    .join(" ");

                if Self::is_manager_or_tools_process(pid_u32, &name, &exe, &cmd)
                    || is_antigravity_ide_str(&exe)
                    || is_antigravity_ide_str(&cmd)
                {
                    continue;
                }

                if Self::is_language_server_process(&name, &exe, &cmd, false)
                    && (cmd.contains("--override_ide_name antigravity")
                        || cmd.contains("antigravity.app")
                        || exe.contains("antigravity"))
                {
                    Self::force_kill_pid(pid_u32);
                    killed.push(pid_u32);
                }
            }
        }

        Ok(killed)
    }

    /// 热切：终止经典版旗下 language_server
    pub fn kill_classic_language_server() -> Result<usize> {
        Self::kill_classic_language_server_and_get_pids().map(|pids| pids.len())
    }

    /// 热切：终止 IDE 旗下的 language_server 或 agy 并返回杀死的 PID 列表
    pub fn kill_ide_language_server_and_get_pids() -> Result<Vec<u32>> {
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        let roots = Self::get_ide_main_pids(&sys);
        let descendants = Self::expand_descendants(&sys, &roots);

        let mut killed = Vec::new();
        for pid_u32 in descendants {
            if let Some(process) = sys.process(sysinfo::Pid::from_u32(pid_u32)) {
                let name = process.name().to_string_lossy().to_lowercase();
                let exe = process
                    .exe()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let cmd = process
                    .cmd()
                    .iter()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .collect::<Vec<_>>()
                    .join(" ");

                if Self::is_language_server_process(&name, &exe, &cmd, true) {
                    Self::force_kill_pid(pid_u32);
                    killed.push(pid_u32);
                }
            }
        }
        Ok(killed)
    }

    /// 热切：终止 IDE 旗下的 language_server 或 agy
    pub fn kill_ide_language_server() -> Result<usize> {
        Self::kill_ide_language_server_and_get_pids().map(|pids| pids.len())
    }

    /// 等待经典版 language_server 重新拉起 (敏捷 100ms 快速轮询 + 排除旧 PID)
    pub fn wait_for_classic_language_server_respawn_excluding(
        timeout_secs: u64,
        killed_pids: &[u32],
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);
        let roots = Self::get_classic_main_pids(&sys);

        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            Self::refresh_processes_minimal(&mut sys, false);

            let descendants = Self::expand_descendants(&sys, &roots);
            for pid_u32 in &descendants {
                if killed_pids.contains(pid_u32) {
                    continue;
                }
                if let Some(process) = sys.process(sysinfo::Pid::from_u32(*pid_u32)) {
                    let name = process.name().to_string_lossy().to_lowercase();
                    let exe = process
                        .exe()
                        .map(|p| p.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    let cmd = process
                        .cmd()
                        .iter()
                        .map(|s| s.to_string_lossy().to_lowercase())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if Self::is_language_server_process(&name, &exe, &cmd, false) {
                        return true;
                    }
                }
            }

            // 兜底命令行特征扫描新 PID
            for (pid, process) in sys.processes() {
                let pid_u32 = pid.as_u32();
                if killed_pids.contains(&pid_u32) {
                    continue;
                }
                let name = process.name().to_string_lossy().to_lowercase();
                let exe = process
                    .exe()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let cmd = process
                    .cmd()
                    .iter()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .collect::<Vec<_>>()
                    .join(" ");

                if Self::is_manager_or_tools_process(pid_u32, &name, &exe, &cmd)
                    || is_antigravity_ide_str(&exe)
                    || is_antigravity_ide_str(&cmd)
                {
                    continue;
                }

                if Self::is_language_server_process(&name, &exe, &cmd, false)
                    && (cmd.contains("--override_ide_name antigravity")
                        || cmd.contains("antigravity.app")
                        || exe.contains("antigravity"))
                {
                    return true;
                }
            }
        }
        false
    }

    /// 等待经典版 language_server 重新拉起 (有界轮询 15s)
    pub fn wait_for_classic_language_server_respawn(timeout_secs: u64) -> bool {
        Self::wait_for_classic_language_server_respawn_excluding(timeout_secs, &[])
    }

    /// 等待 IDE 语言服务/agy 重新拉起 (敏捷 100ms 快速轮询 + 预缓存主进程 roots + 排除旧 PID)
    pub fn wait_for_ide_language_server_respawn_excluding(
        timeout_secs: u64,
        killed_pids: &[u32],
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);
        let roots = Self::get_ide_main_pids(&sys);

        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            Self::refresh_processes_minimal(&mut sys, false);

            let current_roots = if !roots.is_empty() {
                roots.clone()
            } else {
                Self::get_ide_main_pids(&sys)
            };
            let descendants = Self::expand_descendants(&sys, &current_roots);

            for pid_u32 in descendants {
                if killed_pids.contains(&pid_u32) {
                    continue;
                }
                if let Some(process) = sys.process(sysinfo::Pid::from_u32(pid_u32)) {
                    let name = process.name().to_string_lossy().to_lowercase();
                    let exe = process
                        .exe()
                        .map(|p| p.to_string_lossy().to_lowercase())
                        .unwrap_or_default();
                    let cmd = process
                        .cmd()
                        .iter()
                        .map(|s| s.to_string_lossy().to_lowercase())
                        .collect::<Vec<_>>()
                        .join(" ");

                    if Self::is_language_server_process(&name, &exe, &cmd, true) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// 等待 IDE 语言服务/agy 重新拉起 (有界轮询 15s)
    pub fn wait_for_ide_language_server_respawn(timeout_secs: u64) -> bool {
        Self::wait_for_ide_language_server_respawn_excluding(timeout_secs, &[])
    }

    fn is_ide_process_entry(pid: u32, name: &str, exe: &str, cmd: &str) -> bool {
        if Self::is_manager_or_tools_process(pid, name, exe, cmd) {
            return false;
        }
        is_antigravity_ide_str(name) || is_antigravity_ide_str(exe) || is_antigravity_ide_str(cmd)
    }

    fn kill_matching_processes_and_wait<F>(matcher: F, timeout: Duration)
    where
        F: Fn(u32, &str, &str, &str) -> bool,
    {
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        let collect_targets = |sys_ref: &System| -> (Vec<u32>, Vec<u32>) {
            let mut roots = Vec::new();
            let mut matched = Vec::new();
            for (pid, process) in sys_ref.processes() {
                let pid_u32 = pid.as_u32();
                let name = process.name().to_string_lossy().to_lowercase();
                let exe = process
                    .exe()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let cmd = process
                    .cmd()
                    .iter()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .collect::<Vec<_>>()
                    .join(" ");

                if matcher(pid_u32, &name, &exe, &cmd) {
                    matched.push(pid_u32);
                    if !Self::is_helper_process(&name, &cmd, &exe) {
                        roots.push(pid_u32);
                    }
                }
            }
            for desc_pid in Self::expand_descendants(sys_ref, &roots) {
                if !matched.contains(&desc_pid) {
                    if let Some(p) = sys_ref.process(sysinfo::Pid::from_u32(desc_pid)) {
                        let name = p.name().to_string_lossy().to_lowercase();
                        let exe = p
                            .exe()
                            .map(|v| v.to_string_lossy().to_lowercase())
                            .unwrap_or_default();
                        let cmd = p
                            .cmd()
                            .iter()
                            .map(|s| s.to_string_lossy().to_lowercase())
                            .collect::<Vec<_>>()
                            .join(" ");
                        if !Self::is_manager_or_tools_process(desc_pid, &name, &exe, &cmd) {
                            matched.push(desc_pid);
                        }
                    }
                }
            }
            (roots, matched)
        };

        let (roots, initial_matched) = collect_targets(&sys);
        if initial_matched.is_empty() {
            Self::invalidate_active_hosts_cache();
            return;
        }

        // 先对主进程（Windows 下含 /T 进程树）发起终止，再补齐所有匹配到的子/孤儿进程
        for &root_pid in &roots {
            Self::force_kill_pid_impl(root_pid, true);
        }
        for &pid_u32 in &initial_matched {
            if !roots.contains(&pid_u32) {
                Self::force_kill_pid(pid_u32);
            }
        }

        // 有界轮询，确保主进程、Electron Helper 与 language_server/agy 彻底退出并释放单实例锁
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(80));
            Self::refresh_processes_minimal(&mut sys, false);
            let (rem_roots, remaining) = collect_targets(&sys);
            if remaining.is_empty() {
                break;
            }
            for &root_pid in &rem_roots {
                Self::force_kill_pid_impl(root_pid, true);
            }
            for &pid_u32 in &remaining {
                if !rem_roots.contains(&pid_u32) {
                    Self::force_kill_pid(pid_u32);
                }
            }
        }
        Self::invalidate_active_hosts_cache();
    }

    fn detect_ide_dir_from_running_processes(app_dir: Option<&str>) -> Option<String> {
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        for (pid, process) in sys.processes() {
            let name = process.name().to_string_lossy().to_lowercase();
            if name != "antigravity.exe" && name != "antigravity ide.exe" {
                continue;
            }
            let Some(exe_path) = process.exe() else {
                continue;
            };
            let exe = exe_path.to_string_lossy().to_lowercase();
            let cmd_str = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");

            if Self::is_manager_or_tools_process(pid.as_u32(), &name, &exe, &cmd_str)
                || Self::is_helper_process(&name, &cmd_str, &exe)
                || cmd_str.contains("--type=")
            {
                continue;
            }
            if let Some(app) = app_dir {
                if exe.starts_with(app) {
                    continue;
                }
            }
            if let Some(parent) = exe_path.parent() {
                let mut s = parent.to_string_lossy().to_lowercase();
                if !s.ends_with('\\') && !s.ends_with('/') {
                    s.push(std::path::MAIN_SEPARATOR);
                }
                return Some(s);
            }
        }
        None
    }

    fn resolve_distinct_install_dirs() -> (Option<String>, Option<String>) {
        let cfg = crate::config::AppConfig::load();
        let dir_of = |custom: Option<String>, target: am_proxy::TargetApp| -> Option<String> {
            let p = custom
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.exists())
                .or_else(|| am_proxy::resolve_target_binary(target).ok())?;
            let parent = if p.is_dir() { p.as_path() } else { p.parent()? };
            let mut s = parent.to_string_lossy().to_lowercase();
            if !s.ends_with('\\') && !s.ends_with('/') {
                s.push(std::path::MAIN_SEPARATOR);
            }
            Some(s)
        };
        let app_dir = dir_of(cfg.custom_paths.app, am_proxy::TargetApp::AntigravityApp);
        let ide_dir = dir_of(cfg.custom_paths.ide, am_proxy::TargetApp::AntigravityIde)
            .or_else(|| Self::detect_ide_dir_from_running_processes(app_dir.as_deref()));
        if app_dir.is_some() && app_dir == ide_dir {
            return (None, None);
        }
        (app_dir, ide_dir)
    }

    /// 关闭经典版所有进程并有界等待彻底退出（跨平台避免单实例锁冲突与句柄抢跑）
    pub fn kill_classic_app() {
        let (app_dir, ide_dir) = Self::resolve_distinct_install_dirs();
        Self::kill_matching_processes_and_wait(
            move |pid, name, exe, cmd| {
                if let Some(ref ide) = ide_dir {
                    if exe.starts_with(ide.as_str()) {
                        return false;
                    }
                }
                if let Some(ref app) = app_dir {
                    if !exe.is_empty() && !exe.starts_with(app.as_str()) {
                        return false;
                    }
                }
                Self::is_classic_process(pid, name, exe, cmd)
            },
            Duration::from_secs(4),
        );
    }

    /// 关闭 IDE 所有进程并有界等待彻底退出
    pub fn kill_ide_app() {
        let (app_dir, ide_dir) = Self::resolve_distinct_install_dirs();
        Self::kill_matching_processes_and_wait(
            move |pid, name, exe, cmd| {
                if let Some(ref app) = app_dir {
                    if exe.starts_with(app.as_str()) {
                        return false;
                    }
                }
                if let Some(ref ide) = ide_dir {
                    if exe.starts_with(ide.as_str())
                        && !Self::is_manager_or_tools_process(pid, name, exe, cmd)
                    {
                        return true;
                    }
                }
                Self::is_ide_process_entry(pid, name, exe, cmd)
            },
            Duration::from_secs(4),
        );
    }

    /// 根据特征匹配关闭单个进程（如 agy_acp_server）
    pub fn kill_process_by_pattern(pattern: &str) {
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        let pattern_lower = pattern.to_lowercase();
        for (pid, process) in sys.processes() {
            let pid_u32 = pid.as_u32();
            let name = process.name().to_string_lossy().to_lowercase();
            let exe = process
                .exe()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let cmd = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");

            if Self::is_manager_or_tools_process(pid_u32, &name, &exe, &cmd) {
                continue;
            }

            if name.contains(&pattern_lower)
                || exe.contains(&pattern_lower)
                || cmd.contains(&pattern_lower)
            {
                let _ = process.kill();
            }
        }
        Self::invalidate_active_hosts_cache();
    }

    /// 判定标准 VS Code（非 Antigravity IDE）是否正在运行
    pub(super) fn is_vscode_running() -> bool {
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        for (pid, process) in sys.processes() {
            let name = process.name().to_string_lossy().to_lowercase();
            let exe = process
                .exe()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let cmd = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");

            if Self::is_manager_or_tools_process(pid.as_u32(), &name, &exe, &cmd)
                || Self::is_helper_process(&name, &cmd, &exe)
                || exe.contains("antigravity")
            {
                continue;
            }

            #[cfg(target_os = "windows")]
            if name == "code.exe" {
                return true;
            }

            #[cfg(target_os = "macos")]
            if exe.contains("visual studio code.app")
                || (name == "electron" && exe.contains("/code.app/"))
            {
                return true;
            }

            #[cfg(target_os = "linux")]
            if name == "code" || exe.ends_with("/code") {
                return true;
            }
        }
        false
    }

    /// 终止正在运行的 agy / agy.exe 后端进程（排除管理器自身与内嵌桌面/IDE 辅助进程），
    /// 避免热写凭据时触发 `loadCodeAssist: context canceled` 导致扩展回退到降级 UI
    pub(super) fn kill_running_agy_processes() -> usize {
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        let mut killed = 0usize;
        for (pid, process) in sys.processes() {
            let name = process.name().to_string_lossy().to_lowercase();
            let exe = process
                .exe()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let cmd = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");

            if Self::is_manager_or_tools_process(pid.as_u32(), &name, &exe, &cmd)
                || exe.contains(".app/contents/")
                || exe.contains("/resources/")
                || exe.contains("\\resources\\")
                || is_antigravity_ide_str(&exe)
                || is_antigravity_ide_str(&cmd)
            {
                continue;
            }

            if name == "agy.exe"
                || name == "agy"
                || exe.ends_with("\\agy.exe")
                || exe.ends_with("/agy")
            {
                let pid_u32 = pid.as_u32();
                tracing::info!(
                    "[CLI] Stopping running agy process PID {} for clean credential reload",
                    pid_u32
                );
                Self::force_kill_pid(pid_u32);
                killed += 1;
            }
        }

        if killed > 0 {
            Self::invalidate_active_hosts_cache();
        }
        killed
    }

    /// 仅匹配目标应用的主可执行文件（入参均已 lower-case）
    fn is_main_launch_process(app_name: &str, name: &str, exe: &str) -> bool {
        if app_name.contains("IDE") {
            name == "antigravity ide.exe"
                || name == "antigravity.exe"
                || exe.ends_with("/antigravity ide.app/contents/macos/electron")
                || exe.ends_with("/antigravity-ide")
                || exe.ends_with("/antigravity_ide")
        } else {
            name == "antigravity.exe"
                || exe.ends_with("/antigravity.app/contents/macos/antigravity")
                || exe.ends_with("/antigravity")
        }
    }

    /// 从当前运行中的主进程按严格白名单采集启动参数与真实可执行文件路径
    fn collect_inherited_launch_info(app_name: &str) -> (Vec<String>, Option<PathBuf>) {
        let (app_dir, ide_dir) = Self::resolve_distinct_install_dirs();
        let is_ide = app_name.contains("IDE");
        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);

        let mut captured_exe: Option<PathBuf> = None;
        for (pid, process) in sys.processes() {
            let name = process.name().to_string_lossy().to_lowercase();
            let exe_path = process.exe().map(|p| p.to_path_buf());
            let exe = exe_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let cmd: Vec<String> = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_string())
                .collect();
            if cmd.is_empty() {
                continue;
            }
            let cmd_str = cmd.join(" ").to_lowercase();

            if Self::is_manager_or_tools_process(pid.as_u32(), &name, &exe, &cmd_str) {
                continue;
            }
            if Self::is_helper_process(&name, &cmd_str, &exe)
                || cmd.iter().any(|arg| arg.starts_with("--type="))
            {
                continue;
            }
            if is_ide {
                if let Some(ref app) = app_dir {
                    if exe.starts_with(app.as_str()) {
                        continue;
                    }
                }
            } else if let Some(ref ide) = ide_dir {
                if exe.starts_with(ide.as_str()) {
                    continue;
                }
            }
            if !Self::is_main_launch_process(app_name, &name, &exe) {
                continue;
            }

            if captured_exe.is_none() {
                if let Some(p) = exe_path.filter(|p| p.is_file()) {
                    captured_exe = Some(p);
                }
            }
            let extracted = extract_allowlisted_launch_args(&cmd);
            if !extracted.is_empty() {
                return (extracted, captured_exe);
            }
        }
        (Vec::new(), captured_exe)
    }

    #[cfg(target_os = "macos")]
    fn resolve_macos_bundle_target(app_name: &str, captured_exe: Option<&PathBuf>) -> String {
        if let Some(exe) = captured_exe {
            for ancestor in exe.ancestors() {
                if ancestor.extension().and_then(|e| e.to_str()) == Some("app") && ancestor.exists()
                {
                    return ancestor.to_string_lossy().into_owned();
                }
            }
        }
        if app_name.contains("IDE") {
            "Antigravity IDE.app".to_string()
        } else {
            "Antigravity.app".to_string()
        }
    }

    #[cfg(target_os = "linux")]
    fn resolve_linux_launch_bin(app_name: &str, captured_exe: Option<&PathBuf>) -> String {
        let is_ide = app_name.contains("IDE");
        if let Some(exe) = captured_exe {
            if exe.is_file() {
                return exe.to_string_lossy().into_owned();
            }
        }
        let bin_names: &[&str] = if is_ide {
            &["antigravity-ide", "antigravity_ide"]
        } else {
            &["antigravity", "Antigravity"]
        };
        let resolve_dir_or_file = |path: PathBuf| -> Option<String> {
            if path.is_file() {
                return Some(path.to_string_lossy().into_owned());
            }
            bin_names
                .iter()
                .map(|b| path.join(b))
                .find(|candidate| candidate.is_file())
                .map(|p| p.to_string_lossy().into_owned())
        };

        let cfg = crate::config::AppConfig::load();
        let custom = if is_ide {
            cfg.custom_paths.ide.as_deref()
        } else {
            cfg.custom_paths.app.as_deref()
        };
        if let Some(found) = custom
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .and_then(resolve_dir_or_file)
        {
            return found;
        }
        let target = if is_ide {
            am_proxy::TargetApp::AntigravityIde
        } else {
            am_proxy::TargetApp::AntigravityApp
        };
        if let Ok(resolved) = am_proxy::resolve_target_binary(target) {
            if resolved.is_file() {
                return resolved.to_string_lossy().into_owned();
            }
        }
        let version_target = if is_ide {
            TargetHost::Ide
        } else {
            TargetHost::App
        };
        if let Some(found) =
            crate::version::locate_target_executable(version_target).and_then(resolve_dir_or_file)
        {
            return found;
        }
        bin_names[0].to_string()
    }

    /// 跨平台优雅激活/唤起目标应用窗口至前台 (冷启动或前台聚焦，自动回收子进程防止 `<defunct>` 僵尸)
    pub(super) fn application_launcher(
        app_name: &'static str,
    ) -> Result<impl FnOnce() -> Result<()>> {
        let (inherited_args, captured_exe) = Self::collect_inherited_launch_info(app_name);
        let mut configured_args = crate::config::AppConfig::load().launch_args;
        if let Ok(env_args) = std::env::var("AM_LAUNCH_ARGS") {
            let parsed: Vec<String> = env_args.split_whitespace().map(|s| s.to_string()).collect();
            if !parsed.is_empty() {
                configured_args = parsed;
            }
        }
        let launch_args = merge_launch_args(inherited_args, configured_args);

        #[cfg(windows)]
        let executable = {
            let cfg = crate::config::AppConfig::load();
            let custom_exe = if app_name == "Antigravity IDE" {
                cfg.custom_paths.ide
            } else {
                cfg.custom_paths.app
            }
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_file());

            let valid_captured = captured_exe.filter(|p| {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                let exe = p.to_string_lossy().to_lowercase();
                p.is_file() && Self::is_main_launch_process(app_name, &name, &exe)
            });
            if let Some(exe) = custom_exe.or(valid_captured) {
                exe
            } else {
                let target = if app_name == "Antigravity IDE" {
                    am_proxy::TargetApp::AntigravityIde
                } else {
                    am_proxy::TargetApp::AntigravityApp
                };
                am_proxy::resolve_target_binary(target)?
            }
        };
        Ok(move || {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const DETACHED_PROCESS: u32 = 0x00000008;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;

                let mut cmd = std::process::Command::new(executable);
                cmd.args(&launch_args)
                    .env_remove("ELECTRON_RUN_AS_NODE")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
                    .spawn()?;
            }
            #[cfg(not(windows))]
            Self::activate_application(app_name, &launch_args, captured_exe.as_ref());
            Ok(())
        })
    }

    #[cfg(not(windows))]
    fn activate_application(
        app_name: &str,
        launch_args: &[String],
        captured_exe: Option<&PathBuf>,
    ) {
        #[cfg(target_os = "macos")]
        {
            // macOS 下 `open -a` 本身会唤醒并置前应用；避免再并发异步执行 osascript 触发双拉起竞态或 TCC 权限依赖
            let target_bundle = Self::resolve_macos_bundle_target(app_name, captured_exe);
            let mut cmd = std::process::Command::new("open");
            cmd.env_remove("ELECTRON_RUN_AS_NODE");
            cmd.arg("-a").arg(target_bundle);
            if !launch_args.is_empty() {
                cmd.arg("--args").args(launch_args);
            }
            crate::runtime::spawn_and_reap(cmd);
        }

        #[cfg(target_os = "linux")]
        {
            let bin = Self::resolve_linux_launch_bin(app_name, captured_exe);
            let mut cmd = std::process::Command::new("sh");
            cmd.env_remove("ELECTRON_RUN_AS_NODE")
                .args([
                    "-c",
                    "bin=\"$1\"; shift; nohup \"$bin\" \"$@\" >/dev/null 2>&1 &",
                    "--",
                    &bin,
                ])
                .args(launch_args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let _ = cmd.status();
        }
    }

    /// 判定是否为终端独立运行的 `agy` CLI 进程（严格排除 Gemini.app / Antigravity.app / IDE 内嵌的 Helper 与 Hub 语言服务）
    pub(super) fn is_standalone_agy_cli_process(name: &str, exe: &str, cmd: &str) -> bool {
        let is_agy_bin = name == "agy"
            || name == "agy.exe"
            || exe.ends_with("/agy")
            || exe.ends_with("\\agy.exe");
        if !is_agy_bin {
            return false;
        }
        // 排除 macOS/Windows/Linux 桌面应用包内嵌的 helper / hub 子进程（例如 /Applications/Gemini.app/Contents/Helpers/agy --hub）
        if exe.contains(".app/contents/")
            || exe.contains("/helpers/")
            || exe.contains("\\helpers\\")
            || exe.contains("/resources/")
            || exe.contains("\\resources\\")
            || is_antigravity_ide_str(exe)
            || is_antigravity_ide_str(cmd)
            || cmd.contains("--hub")
            || cmd.contains("--use_host_auth")
            || cmd.contains("--host_bridge_url")
            || cmd.contains("--lsp")
            || cmd.contains("--language-server")
        {
            return false;
        }
        true
    }

    /// 从已刷新的单份 `System` 快照中单遍探测四个宿主的运行状态（避免重复扫描 OS 进程表）
    pub(crate) fn detect_active_hosts_from_sys(sys: &System) -> crate::types::ActiveHostStatus {
        let mut app_running = false;
        let mut ide_running = false;
        let mut plugin_running = false;
        let mut agy_running = false;

        for (pid, process) in sys.processes() {
            if app_running && ide_running && plugin_running && agy_running {
                break;
            }

            let pid_u32 = pid.as_u32();
            let name = process.name().to_string_lossy().to_lowercase();
            let exe = process
                .exe()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            let cmd = process
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");

            if !plugin_running
                && (name.contains("agy_acp_server") || cmd.contains("agy_acp_server"))
            {
                plugin_running = true;
            }

            if !agy_running && Self::is_standalone_agy_cli_process(&name, &exe, &cmd) {
                agy_running = true;
            }

            if (!app_running || !ide_running)
                && !Self::is_manager_or_tools_process(pid_u32, &name, &exe, &cmd)
            {
                if !ide_running
                    && (is_antigravity_ide_str(&name)
                        || is_antigravity_ide_str(&exe)
                        || is_antigravity_ide_str(&cmd))
                {
                    ide_running = true;
                } else if !app_running && Self::is_classic_process(pid_u32, &name, &exe, &cmd) {
                    app_running = true;
                }
            }
        }

        let app_version = crate::version::get_antigravity_version(TargetHost::App)
            .ok()
            .map(|v| v.short_version);
        let ide_version = crate::version::get_antigravity_version(TargetHost::Ide)
            .ok()
            .map(|v| v.short_version);

        crate::types::ActiveHostStatus {
            app_account: None,
            app_running,
            app_version,
            ide_account: None,
            ide_running,
            ide_version,
            plugin_account: None,
            plugin_running,
            agy_account: None,
            agy_running,
        }
    }

    /// 探测各宿主在系统中的实时激活与运行状态 (跨平台：单遍精简扫描 + 2s 短时节流缓存)
    pub fn detect_active_hosts() -> crate::types::ActiveHostStatus {
        let cache = ACTIVE_HOSTS_CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(guard) = cache.lock() {
            if let Some((ts, ref cached)) = *guard {
                if ts.elapsed() < ACTIVE_HOSTS_CACHE_TTL {
                    return cached.clone();
                }
            }
        }

        let mut sys = System::new();
        Self::refresh_processes_minimal(&mut sys, false);
        let status = Self::detect_active_hosts_from_sys(&sys);

        if let Ok(mut guard) = cache.lock() {
            *guard = Some((Instant::now(), status.clone()));
        }
        status
    }
}

const INHERITED_LAUNCH_ARG_PREFIXES: &[&str] = &["--remote-debugging-port", "--user-data-dir"];

/// 从主进程命令行中按白名单提取需要保留的启动参数（支持 `--flag=value` 与 `--flag value` 两种形式）
fn extract_allowlisted_launch_args(cmd: &[String]) -> Vec<String> {
    let mut result = Vec::new();
    let mut i = 1; // 跳过 argv[0] 可执行文件路径
    while i < cmd.len() {
        let arg = cmd[i].trim();
        let mut matched = false;
        for prefix in INHERITED_LAUNCH_ARG_PREFIXES {
            if let Some(rest) = arg.strip_prefix(prefix) {
                if rest.starts_with('=') {
                    result.push(arg.to_string());
                    matched = true;
                    break;
                } else if rest.is_empty() && i + 1 < cmd.len() {
                    result.push(format!("{}={}", prefix, cmd[i + 1].trim()));
                    i += 1;
                    matched = true;
                    break;
                }
            }
        }
        let _ = matched;
        i += 1;
    }
    result
}

/// 合并自动继承参数与显式配置参数，显式配置优先并按 flag 名称去重
fn merge_launch_args(inherited: Vec<String>, configured: Vec<String>) -> Vec<String> {
    let flag_key =
        |arg: &str| -> String { arg.split('=').next().unwrap_or(arg).trim().to_string() };

    let configured_clean: Vec<String> = configured
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let configured_keys: std::collections::HashSet<String> = configured_clean
        .iter()
        .filter(|a| a.starts_with("--"))
        .map(|a| flag_key(a))
        .collect();

    let mut merged: Vec<String> = inherited
        .into_iter()
        .filter(|a| !configured_keys.contains(&flag_key(a)))
        .collect();

    for arg in configured_clean {
        if !merged.contains(&arg) {
            merged.push(arg);
        }
    }
    merged
}

#[cfg(test)]
mod launch_args_tests {
    use super::*;

    #[test]
    fn extracts_allowlisted_flags_only() {
        let cmd = vec![
            "/Applications/Antigravity.app/Contents/MacOS/Antigravity".to_string(),
            "--remote-debugging-port=9222".to_string(),
            "--type=renderer".to_string(),
            "--user-data-dir".to_string(),
            "/tmp/ag-profile".to_string(),
            "--enable-crashpad".to_string(),
        ];
        assert_eq!(
            extract_allowlisted_launch_args(&cmd),
            vec![
                "--remote-debugging-port=9222".to_string(),
                "--user-data-dir=/tmp/ag-profile".to_string(),
            ]
        );
    }

    #[test]
    fn configured_args_override_inherited_by_flag_key() {
        let inherited = vec![
            "--remote-debugging-port=9222".to_string(),
            "--user-data-dir=/tmp/a".to_string(),
        ];
        let configured = vec![
            "--remote-debugging-port=9333".to_string(),
            "--lang=en".to_string(),
        ];
        assert_eq!(
            merge_launch_args(inherited, configured),
            vec![
                "--user-data-dir=/tmp/a".to_string(),
                "--remote-debugging-port=9333".to_string(),
                "--lang=en".to_string(),
            ]
        );
    }

    #[test]
    fn classic_process_ignores_non_app_subdirectories() {
        assert!(!SwitchEngine::is_classic_process(
            99999,
            "node.exe",
            "d:\\antigravity\\runtime\\nodejs\\node.exe",
            "node.exe server.js",
        ));
        assert!(!SwitchEngine::is_classic_process(
            99999,
            "python.exe",
            "d:\\antigravity\\runtime\\local-python\\python.exe",
            "python.exe",
        ));
        assert!(!SwitchEngine::is_classic_process(
            99999,
            "agy.exe",
            "d:\\antigravity\\data\\.gemini\\bin\\agy.exe",
            "agy.exe --hub --hub-port=57165 --app_data_dir=antigravity",
        ));
        assert!(SwitchEngine::is_classic_process(
            99999,
            "agy.exe",
            "d:\\antigravity\\apps\\antigravity\\resources\\bin\\agy.exe",
            "agy.exe --hub",
        ));
        assert!(SwitchEngine::is_classic_process(
            99999,
            "antigravity.exe",
            "d:\\antigravity\\apps\\antigravity\\antigravity.exe",
            "antigravity.exe",
        ));
        assert!(SwitchEngine::is_classic_process(
            99999,
            "language_server_windows_x64.exe",
            "d:\\antigravity\\apps\\antigravity\\resources\\app\\bin\\language_server_windows_x64.exe",
            "language_server_windows_x64.exe",
        ));
    }

    #[test]
    fn main_launch_process_matches_only_main_executables() {
        assert!(!SwitchEngine::is_main_launch_process(
            "Antigravity",
            "am-gui.exe",
            "c:\\program files\\antigravity manager\\am-gui.exe",
        ));
        assert!(!SwitchEngine::is_main_launch_process(
            "Antigravity",
            "language_server_windows_x64.exe",
            "c:\\users\\test\\appdata\\local\\programs\\antigravity\\resources\\bin\\language_server_windows_x64.exe",
        ));
        assert!(!SwitchEngine::is_main_launch_process(
            "Antigravity",
            "crashpad_handler.exe",
            "c:\\users\\test\\appdata\\local\\programs\\antigravity\\crashpad_handler.exe",
        ));
        assert!(!SwitchEngine::is_main_launch_process(
            "Antigravity",
            "agy.exe",
            "c:\\users\\test\\appdata\\local\\programs\\antigravity\\resources\\bin\\agy.exe",
        ));
        assert!(SwitchEngine::is_main_launch_process(
            "Antigravity",
            "antigravity.exe",
            "c:\\users\\test\\appdata\\local\\programs\\antigravity\\antigravity.exe",
        ));
        assert!(SwitchEngine::is_main_launch_process(
            "Antigravity",
            "antigravity.exe",
            "d:\\antigravity\\apps\\antigravity\\antigravity.exe",
        ));
        assert!(SwitchEngine::is_main_launch_process(
            "Antigravity IDE",
            "antigravity ide.exe",
            "d:\\antigravity ide\\antigravity ide.exe",
        ));
        assert!(SwitchEngine::is_main_launch_process(
            "Antigravity IDE",
            "electron",
            "/applications/antigravity ide.app/contents/macos/electron",
        ));
        assert!(!SwitchEngine::is_main_launch_process(
            "Antigravity IDE",
            "language_server_windows_x64.exe",
            "d:\\antigravity ide\\resources\\bin\\language_server_windows_x64.exe",
        ));
    }
}
