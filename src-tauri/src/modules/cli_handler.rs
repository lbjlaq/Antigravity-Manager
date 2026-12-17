//! CLI Handler Module
//! Handles CLI subcommands (switch, list, current) for frictionless terminal workflows.

use crate::modules::account;
use crate::modules::integration::CliIntegration;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const KNOWN_SUBCOMMANDS: &[&str] = &[
    "switch", "import", "export", "list", "accounts", "current", "whoami", "sync", "help",
];

const MAX_CLI_PREFLIGHT_PROBES: usize = 6;
const MAX_CLI_PREFLIGHT_TOTAL_BUDGET: Duration = Duration::from_secs(20);
const HISTORY_JSONL_TAIL_BYTES: u64 = 2 * 1024 * 1024;
const LOCAL_API_CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const LOCAL_API_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Attempts to handle CLI arguments. Returns Ok(true) if a CLI command was handled, Ok(false) otherwise.
pub async fn try_handle_cli(args: &[String]) -> Result<bool, String> {
    if args.len() < 2 {
        return Ok(false);
    }

    let subcmd = args[1].as_str();

    if subcmd == "--help" {
        print_cli_help();
        return Ok(true);
    }

    // Preserve GUI / headless server launch flags, OS arguments, and deep links.
    // Note: `-h` at top level is left as Ok(false) so `antigravity-server -h <host>` still works.
    if subcmd.starts_with('-')
        || subcmd.starts_with('/')
        || subcmd.contains("://")
        || Path::new(subcmd).is_absolute()
    {
        return Ok(false);
    }

    match subcmd {
        "switch" | "s" => {
            handle_switch_command(&args[2..]).await?;
            Ok(true)
        }
        "import" | "im" => {
            handle_import_command(&args[2..]).await?;
            Ok(true)
        }
        "export" | "ex" => {
            handle_export_command(&args[2..]).await?;
            Ok(true)
        }
        "list" | "ls" | "accounts" => {
            handle_list_command().await?;
            Ok(true)
        }
        "current" | "whoami" => {
            handle_current_command().await?;
            Ok(true)
        }
        "sync" => {
            handle_sync_command(&args[2..]).await?;
            Ok(true)
        }
        "help" => {
            print_cli_help();
            Ok(true)
        }
        other => {
            if let Some(suggestion) = suggest_subcommand(other) {
                Err(format!(
                    "未知 CLI 子命令 / Unknown CLI subcommand: '{}'。你是不是想输入 / Did you mean: `{}`? 运行 `antigravity-tools help` 查看用法 / Run `antigravity-tools help` for usage.",
                    other, suggestion
                ))
            } else {
                Err(format!(
                    "未知 CLI 子命令 / Unknown CLI subcommand: '{}'。运行 `antigravity-tools help` 查看用法 / Run `antigravity-tools help` for usage.",
                    other
                ))
            }
        }
    }
}

fn suggest_subcommand(input: &str) -> Option<&'static str> {
    let normalized = input.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }

    KNOWN_SUBCOMMANDS
        .iter()
        .filter_map(|&cmd| {
            let dist = levenshtein_distance(&normalized, cmd);
            (dist <= 2).then_some((dist, cmd))
        })
        .min_by_key(|(dist, _)| *dist)
        .map(|(_, cmd)| cmd)
}

fn levenshtein_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() {
        return b_chars.len();
    }
    if b_chars.is_empty() {
        return a_chars.len();
    }

    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0usize; b_chars.len() + 1];

    for (i, ca) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b_chars.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[b_chars.len()]
}

fn print_cli_help() {
    println!(
        "\x1b[1mAntigravity Tools CLI\x1b[0m\n\n\
        Usage: antigravity-tools <command> [options]\n\n\
        Commands:\n  \
          switch [account]   Switch current account (supports email, index, name, or auto round-robin)\n  \
          import <file>      High-performance batch import accounts from JSON (with auto-backup)\n  \
          export [file]      Fast export all accounts to JSON (default: accounts_export.json)\n  \
          list, ls           List all accounts with active status and quota\n  \
          current, whoami    Show currently active accounts across clients (IDE / agy CLI)\n  \
          sync [app]         One-click sync proxy URL and API key to Agent tools (dsh, claude, codex, etc.)\n  \
          help               Show this help message\n\n\
        Flags:\n  \
          --headless         Run as a background headless proxy daemon (no GUI / Wayland display required)\n  \
          --silent-mode      Disable periodic background network probes (also via ABV_SILENT_MODE=1)\n\n\
        Options for `switch`:\n  \
          --target <target>         Target client: 'agy' (default), 'acp' ('plugin'), 'ide', or 'classic'\n  \
          -c, --continue            Resume the current workspace's latest free agy conversation (or start fresh in cwd if locked/new)\n  \
          -r, --resume, --conversation <id>\n                            Resume a specific agy conversation by ID after switch\n  \
          --reuse, --sticky         Prefer resetting/reusing earlier healthy accounts (#1..#N) instead of round-robin\n  \
          --strategy <mode>         Selection strategy: 'round-robin' (default) or 'reuse'\n  \
          --proxy <url>             Override outbound proxy URL for launched `agy` (`HTTPS_PROXY` etc.)\n  \
          --no-proxy                Launch `agy` directly without injecting an account/pool proxy\n  \
          --strict-proxy            Fail if the account has no valid bound/pool/upstream proxy\n  \
          -h, --help                Show detailed help for `switch`\n  \
          -- <agy-args>...          Extra arguments forwarded to `agy` when `-c` or `-r` is used\n\n\
        Environment:\n  \
          AGY_CLI_PATH              Override the agy executable used by `switch -c` (fallback: AGY_BIN)\n  \
          AGY_SWITCH_STRATEGY       Default selection strategy ('round-robin' or 'reuse')\n  \
          AGY_SWITCH_PROXY          Default outbound proxy URL override for launched `agy`\n  \
          AGY_NO_ACCOUNT_PROXY      Set to 1/true to skip per-account proxy injection\n\n\
        Options for `sync`:\n  \
          [app]              Target Agent tool: 'dsh' / 'deepseek-harness' (default), 'claude', 'codex', 'gemini', 'opencode', 'jeikcode', 'grok', or 'all'\n  \
          --model <model>    Default model to sync (default: gemini-3.8-flash-high)\n\n\
        Examples:\n  \
          antigravity-tools switch                     # Auto round-robin to next normal account\n  \
          antigravity-tools switch 1                   # Switch to account #1\n  \
          antigravity-tools switch work@gmail.com      # Switch by email or prefix\n  \
          antigravity-tools switch -c                  # Switch and resume current workspace session\n  \
          antigravity-tools switch 2 -c -- --effort high\n  \
          antigravity-tools switch -r <id>             # Switch and resume a specific conversation\n  \
          antigravity-tools sync dsh                   # Sync to DeepSeek Harness (Web GUI & CLI)\n  \
          antigravity-tools sync dsh --model gemini-3.8-flash\n  \
          antigravity-tools sync all                   # Sync to all detected Agent tools\n  \
          antigravity-tools --headless                 # Start headless proxy server (systemd friendly)\n"
    );
}

fn print_switch_help() {
    println!(
        "\x1b[1mAntigravity Tools CLI — `switch`\x1b[0m\n\n\
        Usage:\n  \
          antigravity-tools switch [account] [options] [-- <agy-args>...]\n  \
          antigravity-tools s [account] [options] [-- <agy-args>...]\n\n\
        Arguments:\n  \
          [account]                 Optional 1-based index, UUID, email/prefix, or alias.\n                            \
          Omit to auto round-robin to the next eligible healthy account.\n\n\
        Options:\n  \
          --target, --ide <target>  Target client: 'agy' (default), 'acp' ('plugin'), 'ide', or 'classic'\n  \
          -c, --continue            Resume the current workspace's latest unlocked agy conversation\n                            \
          via `--conversation <id>` (starts fresh in cwd if workspace sessions are locked/absent; falls back to `--continue` only if index unavailable)\n  \
          -r, --resume, --conversation <id>\n                            \
          Resume a specific agy conversation ID after switching\n  \
          --reuse, --sticky         Prefer resetting/reusing earlier healthy accounts (#1..#N) instead of cycling all slots\n  \
          --strategy <mode>         Selection strategy: 'round-robin' (default) or 'reuse'\n  \
          --proxy <url>             Override outbound proxy URL injected into launched `agy` (`-c`/`-r`)\n  \
          --no-proxy                Disable outbound proxy injection when launching `agy` (`-c`/`-r`)\n  \
          --strict-proxy            Require a valid bound/pool/upstream proxy before switching or launching `agy`\n  \
          -h, --help                Show this help message\n  \
          -- <agy-args>...          Extra flags/args passed directly to `agy` (requires `-c` or `-r`)\n\n\
        Environment:\n  \
          AGY_CLI_PATH              Override the agy executable used by `-c`/`-r` (fallback: AGY_BIN)\n  \
          AGY_SWITCH_STRATEGY       Default selection strategy ('round-robin' or 'reuse'; fallback: ANTIGRAVITY_SWITCH_STRATEGY)\n  \
          AGY_SWITCH_PROXY          Default outbound proxy URL override for launched `agy`\n  \
          AGY_NO_ACCOUNT_PROXY      Set to 1/true to disable automatic per-account proxy injection\n"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateTier {
    Fresh,
    ResetReady,
    Depleted,
    ProxyDisabled,
    ValidationReprobe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgyExecutableSource {
    EnvOverride,
    AppConfig,
    UserWrapper,
    Path,
    SystemFallback,
}

impl AgyExecutableSource {
    fn label(self) -> &'static str {
        match self {
            Self::EnvOverride => "AGY_CLI_PATH",
            Self::AppConfig => "app config",
            Self::UserWrapper => "user wrapper",
            Self::Path => "PATH",
            Self::SystemFallback => "system fallback",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AgyExecutable {
    path: PathBuf,
    source: AgyExecutableSource,
}

fn resolve_agy_executable() -> Result<AgyExecutable, String> {
    let env_override = std::env::var_os("AGY_CLI_PATH")
        .filter(|value| !value.as_os_str().is_empty())
        .or_else(|| std::env::var_os("AGY_BIN").filter(|value| !value.as_os_str().is_empty()));
    let configured_path = crate::modules::config::load_app_config()
        .ok()
        .and_then(|cfg| cfg.antigravity_cli_executable)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let path_var = std::env::var_os("PATH");
    let home_dir = dirs::home_dir();
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);

    resolve_agy_executable_in(
        env_override.as_deref(),
        configured_path.as_deref(),
        path_var.as_deref(),
        home_dir.as_deref(),
        local_app_data.as_deref(),
    )
}

fn resolve_agy_executable_in(
    override_path: Option<&OsStr>,
    configured_path: Option<&Path>,
    path_var: Option<&OsStr>,
    home_dir: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Result<AgyExecutable, String> {
    if let Some(raw_override) = override_path {
        let candidate = PathBuf::from(raw_override);
        if !is_executable_file(&candidate) {
            return Err(format!(
                "AGY_CLI_PATH / AGY_BIN 指向的文件不存在或不可执行 / AGY_CLI_PATH / AGY_BIN does not point to an executable file: {}",
                candidate.display()
            ));
        }
        return Ok(AgyExecutable {
            path: candidate,
            source: AgyExecutableSource::EnvOverride,
        });
    }

    if let Some(cfg_path) = configured_path {
        if is_executable_file(cfg_path) {
            return Ok(AgyExecutable {
                path: cfg_path.to_path_buf(),
                source: AgyExecutableSource::AppConfig,
            });
        }
    }

    if let Some(home) = home_dir {
        let local_agy = home.join(".local").join("bin").join("agy");
        if is_executable_file(&local_agy) && is_script_file(&local_agy) {
            return Ok(AgyExecutable {
                path: local_agy,
                source: AgyExecutableSource::UserWrapper,
            });
        }
    }

    if let Some(paths) = path_var {
        if let Some(candidate) = find_executable_on_path("agy", paths) {
            return Ok(AgyExecutable {
                path: candidate,
                source: AgyExecutableSource::Path,
            });
        }
    }

    for candidate in fallback_agy_candidates(home_dir, local_app_data) {
        if is_executable_file(&candidate) {
            return Ok(AgyExecutable {
                path: candidate,
                source: AgyExecutableSource::SystemFallback,
            });
        }
    }

    Err(
        "未找到可执行的 agy CLI（已搜索 AGY_CLI_PATH、应用配置、PATH、~/.local/bin 与常见系统路径）。请先安装 agy，或设置 AGY_CLI_PATH=/path/to/agy。 / agy CLI executable not found (searched AGY_CLI_PATH, app config, PATH, ~/.local/bin, and standard system paths). Install agy first, or set AGY_CLI_PATH=/path/to/agy."
            .to_string(),
    )
}

fn fallback_agy_candidates(home_dir: Option<&Path>, local_app_data: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(home) = home_dir {
        let local_bin = home.join(".local").join("bin");
        candidates.extend(executable_candidate_paths(&local_bin, "agy"));
        candidates.extend(executable_candidate_paths(&local_bin, "agy_cli"));

        let cli_bin = home.join(".gemini").join("antigravity-cli").join("bin");
        candidates.extend(executable_candidate_paths(&cli_bin, "agy"));
    }

    #[cfg(not(windows))]
    {
        let _ = local_app_data;
        candidates.push(PathBuf::from("/opt/homebrew/bin/agy"));
        candidates.push(PathBuf::from("/usr/local/bin/agy"));
    }

    #[cfg(windows)]
    if let Some(local_data) = local_app_data {
        candidates.push(
            local_data
                .join("Programs")
                .join("antigravity-cli")
                .join("agy.exe"),
        );
        candidates.push(
            local_data
                .join("Microsoft")
                .join("WinGet")
                .join("Links")
                .join("agy.exe"),
        );
    }

    candidates
}

fn find_executable_on_path(program: &str, path_var: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_var).find_map(|dir| {
        executable_candidate_paths(&dir, program)
            .into_iter()
            .find(|candidate| is_executable_file(candidate))
    })
}

#[cfg(windows)]
fn executable_candidate_paths(dir: &Path, program: &str) -> Vec<PathBuf> {
    let mut candidates = vec![dir.join(program)];
    if Path::new(program).extension().is_none() {
        for extension in ["exe", "cmd", "bat", "com"] {
            candidates.push(dir.join(format!("{}.{}", program, extension)));
        }
    }
    candidates
}

#[cfg(not(windows))]
fn executable_candidate_paths(dir: &Path, program: &str) -> Vec<PathBuf> {
    vec![dir.join(program)]
}

fn is_script_file(path: &Path) -> bool {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return false,
    };
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic).is_ok() && magic == *b"#!"
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

fn resolve_effective_working_dir() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok();
    #[cfg(target_os = "linux")]
    {
        let mounted_cwd = cwd
            .as_ref()
            .is_some_and(|dir| dir.to_string_lossy().starts_with("/tmp/.mount_"));
        if mounted_cwd || cwd.is_none() {
            if let Some(owd) = std::env::var_os("OWD").filter(|v| !v.is_empty()) {
                let owd_path = PathBuf::from(owd);
                if owd_path.is_dir() {
                    return Some(owd_path);
                }
            }
        }
    }
    cwd
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwitchOrderStrategy {
    RoundRobin,
    Reuse,
}

fn parse_switch_strategy(raw: &str) -> Result<SwitchOrderStrategy, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "round-robin" | "round_robin" | "roundrobin" | "rr" => Ok(SwitchOrderStrategy::RoundRobin),
        "reuse" | "sticky" | "compact" | "priority" => Ok(SwitchOrderStrategy::Reuse),
        other => Err(format!(
            "未知选择策略 / Unknown selection strategy: '{}'。支持 / Supported: round-robin, reuse",
            other
        )),
    }
}

fn parse_bool_env(key: &str) -> bool {
    std::env::var(key).ok().is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn resolve_env_switch_strategy() -> SwitchOrderStrategy {
    let raw = std::env::var("AGY_SWITCH_STRATEGY")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("ANTIGRAVITY_SWITCH_STRATEGY")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    match raw {
        Some(val) => match parse_switch_strategy(&val) {
            Ok(strategy) => strategy,
            Err(err) => {
                tracing::warn!(
                    strategy = %val,
                    "Invalid switch strategy env var ({}); falling back to round-robin",
                    err
                );
                SwitchOrderStrategy::RoundRobin
            }
        },
        None => SwitchOrderStrategy::RoundRobin,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SwitchCliAction {
    Help,
    Run(SwitchCliOptions),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SwitchCliOptions {
    query: Option<String>,
    target_ide: &'static str,
    auto_continue: bool,
    explicit_conversation_id: Option<String>,
    strategy: Option<SwitchOrderStrategy>,
    proxy_override: Option<String>,
    no_proxy: bool,
    strict_proxy: bool,
    passthrough_agy_args: Vec<String>,
}

fn validate_proxy_override_arg(flag: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "选项 {} 的代理地址不能为空 / Proxy URL for {} cannot be empty",
            flag, flag
        ));
    }
    Ok(trimmed.to_string())
}

fn parse_switch_args(args: &[String]) -> Result<SwitchCliAction, String> {
    let mut query: Option<String> = None;
    let mut target_ide: &'static str = "agy";
    let mut auto_continue = false;
    let mut explicit_conversation_id: Option<String> = None;
    let mut strategy: Option<SwitchOrderStrategy> = None;
    let mut proxy_override: Option<String> = None;
    let mut no_proxy = false;
    let mut strict_proxy = false;
    let mut passthrough_agy_args: Vec<String> = Vec::new();
    let mut in_passthrough = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if in_passthrough {
            passthrough_agy_args.push(args[i].clone());
            i += 1;
            continue;
        }

        if arg == "--" {
            in_passthrough = true;
        } else if arg == "-h" || arg == "--help" {
            return Ok(SwitchCliAction::Help);
        } else if arg == "-c" || arg == "--continue" {
            auto_continue = true;
        } else if arg == "--reuse" || arg == "--sticky" {
            strategy = Some(SwitchOrderStrategy::Reuse);
        } else if arg == "--strategy" {
            i += 1;
            if i >= args.len() {
                return Err(
                    "选项 --strategy 缺少策略值 / Option --strategy requires a value ('round-robin' or 'reuse')"
                        .to_string(),
                );
            }
            strategy = Some(parse_switch_strategy(&args[i])?);
        } else if let Some(value) = arg.strip_prefix("--strategy=") {
            strategy = Some(parse_switch_strategy(value)?);
        } else if arg == "--proxy" {
            i += 1;
            if i >= args.len() {
                return Err(
                    "选项 --proxy 缺少代理地址 / Option --proxy requires a proxy URL".to_string(),
                );
            }
            proxy_override = Some(validate_proxy_override_arg("--proxy", &args[i])?);
        } else if let Some(value) = arg.strip_prefix("--proxy=") {
            proxy_override = Some(validate_proxy_override_arg("--proxy", value)?);
        } else if arg == "--no-proxy" {
            no_proxy = true;
        } else if arg == "--strict-proxy" {
            strict_proxy = true;
        } else if arg == "-r" || arg == "--resume" || arg == "--conversation" {
            i += 1;
            if i >= args.len() {
                return Err(format!(
                    "选项 {} 缺少会话 ID / Option {} requires a conversation ID",
                    arg, arg
                ));
            }
            explicit_conversation_id = Some(validate_conversation_id_arg(arg, &args[i])?);
            auto_continue = true;
        } else if let Some(value) = arg.strip_prefix("--resume=") {
            explicit_conversation_id = Some(validate_conversation_id_arg("--resume", value)?);
            auto_continue = true;
        } else if let Some(value) = arg.strip_prefix("--conversation=") {
            explicit_conversation_id = Some(validate_conversation_id_arg("--conversation", value)?);
            auto_continue = true;
        } else if arg == "--target" || arg == "--ide" {
            i += 1;
            if i >= args.len() {
                return Err(format!(
                    "选项 {} 缺少目标值 / Option {} requires a target value",
                    arg, arg
                ));
            }
            target_ide = normalize_switch_target(&args[i])?;
        } else if let Some(value) = arg.strip_prefix("--target=") {
            target_ide = normalize_switch_target(value)?;
        } else if let Some(value) = arg.strip_prefix("--ide=") {
            target_ide = normalize_switch_target(value)?;
        } else if arg.starts_with('-') {
            return Err(format!(
                "未知 switch 选项 / Unknown switch option: '{}'。运行 `antigravity-tools switch --help` 查看用法，或使用 `-- {}` 透传给 agy / Run `antigravity-tools switch --help` for usage, or pass `-- {}` to forward flags to agy.",
                arg, arg, arg
            ));
        } else if query.is_none() {
            query = Some(arg.to_string());
        } else {
            return Err(format!(
                "switch 只接受一个账号查询参数，收到多余参数 / switch accepts only one account query, unexpected extra argument: '{}'",
                arg
            ));
        }
        i += 1;
    }

    if no_proxy && (proxy_override.is_some() || strict_proxy) {
        return Err(
            "--no-proxy 不能与 --proxy 或 --strict-proxy 同时使用 / --no-proxy cannot be combined with --proxy or --strict-proxy."
                .to_string(),
        );
    }

    if !passthrough_agy_args.is_empty() && !auto_continue {
        return Err(
            "使用 `-- <agy-args>...` 透传参数时必须同时指定 `-c`/`--continue` 或 `-r`/`--conversation <id>`。 / Forwarding `-- <agy-args>...` requires `-c`/`--continue` or `-r`/`--conversation <id>`."
                .to_string(),
        );
    }

    if auto_continue && target_ide != "agy" {
        return Err(format!(
            "-c/--continue 和 -r/--conversation 只能与 agy 目标一起使用，当前目标为 '{}'. 请先切换 agy，或分开执行其他目标切换。 / -c/--continue and -r/--conversation only apply to the agy target; current target is '{}'. Switch agy first, or run the other target switch separately.",
            target_ide, target_ide
        ));
    }

    if (proxy_override.is_some() || no_proxy) && (!auto_continue || target_ide != "agy") {
        return Err(
            "--proxy 和 --no-proxy 仅在使用 `-c`/`--continue` 或 `-r`/`--conversation <id>` 启动 agy 时生效。 / --proxy and --no-proxy only apply when launching agy with `-c`/`--continue` or `-r`/`--conversation <id>`."
                .to_string(),
        );
    }

    Ok(SwitchCliAction::Run(SwitchCliOptions {
        query,
        target_ide,
        auto_continue,
        explicit_conversation_id,
        strategy,
        proxy_override,
        no_proxy,
        strict_proxy,
        passthrough_agy_args,
    }))
}

fn validate_conversation_id_arg(flag: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!(
            "选项 {} 的会话 ID 不能为空 / Conversation ID for {} cannot be empty",
            flag, flag
        ));
    }
    Ok(trimmed.to_string())
}

fn normalize_switch_target(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "agy" => Ok("agy"),
        "acp" | "plugin" | "ide-plugin" => Ok("acp"),
        "ide" => Ok("ide"),
        "classic" => Ok("classic"),
        other => Err(format!(
            "未知目标客户端 / Unknown target client: '{}'。支持 / Supported: agy, acp, plugin, ide, classic",
            other
        )),
    }
}

fn snapshot_cli_processes() -> sysinfo::System {
    let mut system = sysinfo::System::new();
    let kind = sysinfo::ProcessRefreshKind::new()
        .with_exe(sysinfo::UpdateKind::OnlyIfNotSet)
        .with_cmd(sysinfo::UpdateKind::OnlyIfNotSet);
    system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, kind);
    system
}

fn is_standalone_agy_cli_process(proc: &sysinfo::Process, self_pid: u32) -> bool {
    if proc.pid().as_u32() == self_pid {
        return false;
    }

    let name_lower = proc.name().to_string_lossy().to_ascii_lowercase();
    let exe_stem = proc
        .exe()
        .and_then(|p| p.file_stem())
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    let is_agy_name = matches!(
        name_lower.as_str(),
        "agy" | "agy_cli" | "agy.exe" | "agy_cli.exe"
    ) || matches!(exe_stem.as_str(), "agy" | "agy_cli");
    if !is_agy_name {
        return false;
    }

    if name_lower.contains("acp")
        || proc
            .exe()
            .is_some_and(|p| p.to_string_lossy().to_ascii_lowercase().contains("acp"))
    {
        return false;
    }

    for arg in proc.cmd().iter().skip(1) {
        let lower = arg.to_string_lossy().to_ascii_lowercase();
        if lower == "--hub"
            || lower.starts_with("--hub=")
            || lower.starts_with("--hub-port")
            || lower == "acp"
            || lower.starts_with("acp=")
        {
            return false;
        }
    }

    true
}

#[cfg(unix)]
fn poll_pids_released(pids: &[sysinfo::Pid], timeout: Duration) -> Vec<sysinfo::Pid> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        // Construct a fresh System per poll: in sysinfo 0.31 on macOS, update_process()
        // never updates p.process_status (pbi_status) on cached entries, and
        // ProcessesToUpdate::Some sets remove_processes=false so exited PIDs stay cached.
        let mut probe = sysinfo::System::new();
        probe.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(pids),
            sysinfo::ProcessRefreshKind::new(),
        );
        let remaining: Vec<sysinfo::Pid> = pids
            .iter()
            .copied()
            .filter(|pid| match probe.process(*pid) {
                None => false,
                Some(proc) => !matches!(
                    proc.status(),
                    sysinfo::ProcessStatus::Zombie | sysinfo::ProcessStatus::Dead
                ),
            })
            .collect();
        if remaining.is_empty() || std::time::Instant::now() >= deadline {
            return remaining;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
fn terminate_stopped_pids(stopped_pids: &[sysinfo::Pid]) {
    if stopped_pids.is_empty() {
        return;
    }

    // Phase 1: attempt graceful exit via SIGTERM + SIGCONT.
    for pid in stopped_pids {
        let raw_pid = pid.as_u32() as libc::pid_t;
        unsafe {
            libc::kill(raw_pid, libc::SIGTERM);
            libc::kill(raw_pid, libc::SIGCONT);
        }
    }

    // Phase 2: raw-mode TUIs (e.g. BubbleTea) often re-stop with SIGTTOU when touching
    // the TTY from a background process group. Escalate to SIGKILL so the kernel
    // terminates them immediately and closes presence/*.lock + SQLite file descriptors.
    let remaining = poll_pids_released(stopped_pids, Duration::from_millis(150));
    if !remaining.is_empty() {
        for pid in &remaining {
            let raw_pid = pid.as_u32() as libc::pid_t;
            unsafe {
                libc::kill(raw_pid, libc::SIGKILL);
            }
        }
        let _ = poll_pids_released(&remaining, Duration::from_millis(850));
    }
}

#[cfg(unix)]
fn cleanup_suspended_agy_in_current_shell() -> usize {
    let self_pid = std::process::id();
    let shell_pid = sysinfo::Pid::from_u32(unsafe { libc::getppid() as u32 });
    let self_sid = unsafe { libc::getsid(0) };
    let system = snapshot_cli_processes();

    let stopped_pids: Vec<sysinfo::Pid> = system
        .processes()
        .values()
        .filter(|proc| {
            is_standalone_agy_cli_process(proc, self_pid)
                && proc.status() == sysinfo::ProcessStatus::Stop
                && (proc.parent() == Some(shell_pid)
                    || (self_sid > 0
                        && unsafe { libc::getsid(proc.pid().as_u32() as libc::pid_t) } == self_sid))
        })
        .map(|proc| proc.pid())
        .collect();

    if stopped_pids.is_empty() {
        return 0;
    }

    println!(
        "\x1b[33m[Antigravity CLI]\x1b[0m 检测到当前终端存在 {} 个已挂起 (Ctrl+Z) 的 agy 会话，正在清理以释放会话锁与旧凭据... / Found {} suspended (Ctrl+Z) agy session(s) in this shell; terminating to release conversation lock and stale credentials...",
        stopped_pids.len(),
        stopped_pids.len()
    );

    terminate_stopped_pids(&stopped_pids);

    stopped_pids.len()
}

#[cfg(not(unix))]
fn cleanup_suspended_agy_in_current_shell() -> usize {
    0
}

fn warn_if_running_agy_sessions() {
    let self_pid = std::process::id();
    let system = snapshot_cli_processes();
    let active_count = system
        .processes()
        .values()
        .filter(|proc| {
            is_standalone_agy_cli_process(proc, self_pid)
                && !matches!(
                    proc.status(),
                    sysinfo::ProcessStatus::Stop
                        | sysinfo::ProcessStatus::Zombie
                        | sysinfo::ProcessStatus::Dead
                )
        })
        .count();

    if active_count > 0 {
        println!(
            "\x1b[33m[Antigravity CLI]\x1b[0m 提示: 另有 {} 个其他终端的 agy 会话正在运行（仍使用切换前凭据）。 / Note: {} active agy session(s) in other terminals remain on their previous credentials.",
            active_count, active_count
        );
    }
}

const OUTBOUND_PROXY_ENV_KEYS: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum AgyProxyEnvMode {
    Inherit,
    DirectStripInherited,
    Inject(crate::proxy::proxy_pool::ResolvedOutboundProxy),
}

fn resolve_agy_proxy_env_mode(
    options: &SwitchCliOptions,
    outbound_proxy: Option<crate::proxy::proxy_pool::ResolvedOutboundProxy>,
) -> AgyProxyEnvMode {
    if options.no_proxy {
        AgyProxyEnvMode::DirectStripInherited
    } else if let Some(proxy) = outbound_proxy {
        AgyProxyEnvMode::Inject(proxy)
    } else {
        AgyProxyEnvMode::Inherit
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AgyResumeTarget {
    ExplicitConversation { id: String },
    WorkspaceConversation { id: String, title: Option<String> },
    FreshWorkspaceSession { locked_count: usize },
    FallbackContinue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AgyLaunchPlan {
    executable: AgyExecutable,
    target: AgyResumeTarget,
    passthrough_args: Vec<String>,
    working_dir: Option<PathBuf>,
    proxy_env: AgyProxyEnvMode,
}

impl AgyLaunchPlan {
    fn cli_args(&self) -> Vec<String> {
        let mut args = match &self.target {
            AgyResumeTarget::ExplicitConversation { id }
            | AgyResumeTarget::WorkspaceConversation { id, .. } => {
                vec!["--conversation".to_string(), id.clone()]
            }
            AgyResumeTarget::FreshWorkspaceSession { .. } => Vec::new(),
            AgyResumeTarget::FallbackContinue => vec!["--continue".to_string()],
        };
        args.extend(self.passthrough_args.iter().cloned());
        args
    }
}

fn resolve_agy_app_data_dir(home_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(override_dir) =
        std::env::var_os("ANTIGRAVITY_CLI_APP_DATA_DIR").filter(|v| !v.is_empty())
    {
        return Some(PathBuf::from(override_dir));
    }
    home_dir.map(|h| h.join(".gemini").join("antigravity-cli"))
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{}", rest));
        }
        if let Some(rest) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

fn clean_lexical_path(path: &Path) -> PathBuf {
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !cleaned.pop() {
                    cleaned.push(component);
                }
            }
            _ => cleaned.push(component),
        }
    }
    if cleaned.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        cleaned
    }
}

fn normalize_path_for_match(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path)
        .map(|p| strip_windows_verbatim_prefix(&p))
        .unwrap_or_else(|_| clean_lexical_path(path));

    #[cfg(windows)]
    {
        let s = resolved.to_string_lossy().to_ascii_lowercase();
        return PathBuf::from(s);
    }

    #[cfg(not(windows))]
    resolved
}

fn file_uri_to_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("file://") {
        url::Url::parse(trimmed)
            .ok()
            .and_then(|u| u.to_file_path().ok())
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn parse_agy_timestamp_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("0001-") {
        return None;
    }

    let iso = if let Some(space_idx) = trimmed.find(' ') {
        if trimmed.as_bytes().get(10) == Some(&b' ') && space_idx == 10 {
            let mut s = trimmed.to_string();
            s.replace_range(10..11, "T");
            s
        } else {
            trimmed.to_string()
        }
    } else {
        trimmed.to_string()
    };

    let dt = chrono::DateTime::parse_from_rfc3339(&iso).ok()?;
    let ms = dt.timestamp_millis();
    (ms > 0).then_some(ms)
}

fn is_pbtxt_archived(content: &str) -> bool {
    let bytes = content.as_bytes();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }

        if b == b'"' {
            in_quotes = true;
            i += 1;
            continue;
        }

        if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        if content[i..].starts_with("archived") {
            let prev_ok = i == 0 || {
                let prev = bytes[i - 1];
                !(prev.is_ascii_alphanumeric() || prev == b'_')
            };
            if prev_ok {
                let mut rest = content[i + "archived".len()..].trim_start();
                if let Some(after_colon) = rest.strip_prefix(':') {
                    rest = after_colon.trim_start();
                    if let Some(after_true) = rest.strip_prefix("true") {
                        let next_ok = after_true
                            .as_bytes()
                            .first()
                            .is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_'));
                        if next_ok {
                            return true;
                        }
                    }
                }
            }
        }

        i += 1;
    }

    false
}

#[cfg(unix)]
fn is_presence_lock_held(lock_path: &Path) -> bool {
    use std::os::unix::io::AsRawFd;

    let Ok(file) = std::fs::File::open(lock_path) else {
        return false;
    };
    let fd = file.as_raw_fd();
    let rc = unsafe { libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) };
    if rc == 0 {
        unsafe {
            libc::flock(fd, libc::LOCK_UN);
        }
        false
    } else {
        matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
        )
    }
}

#[cfg(windows)]
fn is_presence_lock_held(lock_path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;

    match std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(lock_path)
    {
        Ok(_) => false,
        Err(err) => matches!(err.raw_os_error(), Some(32 | 33)),
    }
}

#[cfg(not(any(unix, windows)))]
fn is_presence_lock_held(_lock_path: &Path) -> bool {
    false
}

#[derive(Default)]
struct ConversationCandidate {
    title: Option<String>,
    workspaces: HashSet<PathBuf>,
    activity_ms: i64,
    from_db: bool,
}

fn match_workspace_specificity(
    cwd: &Path,
    ws: &Path,
    norm_home: Option<&Path>,
) -> Option<(u8, usize)> {
    let ws_depth = ws.components().count();
    if ws == cwd {
        return Some((3, ws_depth));
    }

    let is_home_ws = norm_home.is_some_and(|home| ws == home);
    if cwd.starts_with(ws) && !is_home_ws && ws.parent().is_some() {
        return Some((2, ws_depth));
    }

    let cwd_is_home = norm_home.is_some_and(|home| cwd == home);
    if !cwd_is_home && cwd.parent().is_some() && ws.starts_with(cwd) {
        return Some((1, usize::MAX - ws_depth));
    }

    None
}

fn load_candidates_from_summaries_db(
    db_path: &Path,
    candidates: &mut HashMap<String, ConversationCandidate>,
    disqualified_ids: &mut HashSet<String>,
) {
    use rusqlite::{Connection, OpenFlags};

    let Ok(conn) = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return;
    };
    let _ = conn.busy_timeout(Duration::from_millis(250));

    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, title, workspace_uris, parent_conversation_id, nesting_depth, killed, last_modified_time, last_user_input_time FROM conversation_summaries",
    ) else {
        return;
    };

    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, String>(7)?,
        ))
    }) else {
        return;
    };

    for row in rows.flatten() {
        let (
            conv_id,
            title,
            workspace_uris_json,
            parent_id,
            nesting_depth,
            killed,
            last_modified_time,
            last_user_input_time,
        ) = row;

        let conv_id = conv_id.trim().to_string();
        if conv_id.is_empty() {
            continue;
        }

        if !parent_id.trim().is_empty() || nesting_depth > 0 || killed != 0 {
            disqualified_ids.insert(conv_id);
            continue;
        }

        let entry = candidates.entry(conv_id).or_default();
        entry.from_db = true;
        let trimmed_title = title.trim();
        if !trimmed_title.is_empty() && entry.title.is_none() {
            entry.title = Some(trimmed_title.to_string());
        }

        if let Ok(uris) = serde_json::from_str::<Vec<String>>(&workspace_uris_json) {
            for uri in uris {
                if let Some(path) = file_uri_to_path(&uri) {
                    entry.workspaces.insert(normalize_path_for_match(&path));
                }
            }
        }

        if let Some(ms) = parse_agy_timestamp_ms(&last_modified_time) {
            entry.activity_ms = entry.activity_ms.max(ms);
        }
        if let Some(ms) = parse_agy_timestamp_ms(&last_user_input_time) {
            entry.activity_ms = entry.activity_ms.max(ms);
        }
    }
}

fn read_history_jsonl_tail(history_path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(history_path).ok()?;
    let len = file.metadata().ok()?.len();
    if len <= HISTORY_JSONL_TAIL_BYTES {
        let mut buf = String::new();
        file.read_to_string(&mut buf).ok()?;
        return Some(buf);
    }

    let offset = len - HISTORY_JSONL_TAIL_BYTES;
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::with_capacity(HISTORY_JSONL_TAIL_BYTES as usize);
    file.read_to_end(&mut bytes).ok()?;
    let lossy = String::from_utf8_lossy(&bytes);
    // Align to the next complete JSONL line when starting mid-file.
    if let Some(nl_idx) = lossy.find('\n') {
        Some(lossy[nl_idx + 1..].to_string())
    } else {
        Some(String::new())
    }
}

fn load_candidates_from_history_jsonl(
    history_path: &Path,
    app_data_dir: &Path,
    candidates: &mut HashMap<String, ConversationCandidate>,
    disqualified_ids: &HashSet<String>,
) {
    let Some(content) = read_history_jsonl_tail(history_path) else {
        return;
    };

    let conversations_dir = app_data_dir.join("conversations");
    let has_conversations_dir = conversations_dir.is_dir();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let Some(conv_id) = val
            .get("conversationId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        if disqualified_ids.contains(conv_id) {
            continue;
        }

        let Some(ws_raw) = val
            .get("workspace")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let existing = candidates.contains_key(conv_id);
        if !existing && has_conversations_dir {
            let db_file = conversations_dir.join(format!("{}.db", conv_id));
            let pb_file = conversations_dir.join(format!("{}.pb", conv_id));
            if !db_file.exists() && !pb_file.exists() {
                continue;
            }
        }

        let entry = candidates.entry(conv_id.to_string()).or_default();
        if let Some(ws_path) = file_uri_to_path(ws_raw) {
            let norm_ws = normalize_path_for_match(&ws_path);
            if entry.from_db && !entry.workspaces.is_empty() {
                // Keep conversation_summaries.db workspace_uris authoritative so a prompt
                // typed while inside another directory cannot hijack unrelated repos.
                if entry
                    .workspaces
                    .iter()
                    .any(|db_ws| norm_ws == *db_ws || norm_ws.starts_with(db_ws))
                {
                    if let Some(ts) = val.get("timestamp").and_then(|v| v.as_i64()) {
                        entry.activity_ms = entry.activity_ms.max(ts);
                    }
                }
            } else {
                entry.workspaces.insert(norm_ws);
                if let Some(ts) = val.get("timestamp").and_then(|v| v.as_i64()) {
                    entry.activity_ms = entry.activity_ms.max(ts);
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum WorkspaceConversationResolution {
    Matched { id: String, title: Option<String> },
    AllWorkspaceMatchesLocked { locked_count: usize },
    NoWorkspaceMatchInPopulatedIndex { indexed_count: usize },
    IndexUnavailable,
}

fn resolve_workspace_conversation_state(
    cwd: &Path,
    app_data_dir: &Path,
    home_dir: Option<&Path>,
) -> WorkspaceConversationResolution {
    let norm_cwd = normalize_path_for_match(cwd);
    let norm_home = home_dir.map(normalize_path_for_match);

    let mut candidates: HashMap<String, ConversationCandidate> = HashMap::new();
    let mut disqualified_ids: HashSet<String> = HashSet::new();

    let db_path = app_data_dir.join("conversation_summaries.db");
    if db_path.is_file() {
        load_candidates_from_summaries_db(&db_path, &mut candidates, &mut disqualified_ids);
    }

    let history_path = app_data_dir.join("history.jsonl");
    if history_path.is_file() {
        load_candidates_from_history_jsonl(
            &history_path,
            app_data_dir,
            &mut candidates,
            &disqualified_ids,
        );
    }

    let indexed_count = candidates.len();
    let annotations_dir = app_data_dir.join("annotations");
    let presence_dir = app_data_dir.join("presence");

    #[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
    struct BestRank {
        tier: u8,
        depth_tiebreak: usize,
        activity_ms: i64,
        conv_id: String,
    }

    let mut best: Option<(BestRank, Option<String>)> = None;
    let mut locked_workspace_matches = 0usize;

    for (conv_id, candidate) in candidates {
        let best_ws_score = candidate
            .workspaces
            .iter()
            .filter_map(|ws| match_workspace_specificity(&norm_cwd, ws, norm_home.as_deref()))
            .max();

        let Some((tier, depth_tiebreak)) = best_ws_score else {
            continue;
        };

        let pbtxt_path = annotations_dir.join(format!("{}.pbtxt", conv_id));
        if let Ok(pbtxt) = std::fs::read_to_string(&pbtxt_path) {
            if is_pbtxt_archived(&pbtxt) {
                continue;
            }
        }

        let lock_path = presence_dir.join(format!("{}.lock", conv_id));
        if lock_path.exists() && is_presence_lock_held(&lock_path) {
            locked_workspace_matches += 1;
            continue;
        }

        let rank = BestRank {
            tier,
            depth_tiebreak,
            activity_ms: candidate.activity_ms,
            conv_id,
        };
        if best.as_ref().is_none_or(|(best_rank, _)| &rank > best_rank) {
            best = Some((rank, candidate.title));
        }
    }

    if let Some((rank, title)) = best {
        WorkspaceConversationResolution::Matched {
            id: rank.conv_id,
            title,
        }
    } else if locked_workspace_matches > 0 {
        WorkspaceConversationResolution::AllWorkspaceMatchesLocked {
            locked_count: locked_workspace_matches,
        }
    } else if indexed_count > 0 {
        WorkspaceConversationResolution::NoWorkspaceMatchInPopulatedIndex { indexed_count }
    } else {
        WorkspaceConversationResolution::IndexUnavailable
    }
}

#[cfg(test)]
fn resolve_workspace_conversation(
    cwd: &Path,
    app_data_dir: &Path,
    home_dir: Option<&Path>,
) -> Option<(String, Option<String>)> {
    match resolve_workspace_conversation_state(cwd, app_data_dir, home_dir) {
        WorkspaceConversationResolution::Matched { id, title } => Some((id, title)),
        _ => None,
    }
}

fn is_rfc3339_expired(raw: &str, now: i64) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    chrono::DateTime::parse_from_rfc3339(trimmed)
        .map(|dt| dt.timestamp() <= now)
        .unwrap_or(false)
}

fn has_expired_depleted_quota(account: &crate::models::Account, now: i64) -> bool {
    let Some(ref q) = account.quota else {
        return false;
    };

    if q.models
        .iter()
        .any(|m| m.percentage <= 0 && is_rfc3339_expired(&m.reset_time, now))
    {
        return true;
    }

    q.quota_groups
        .iter()
        .flatten()
        .flat_map(|group| group.buckets.iter())
        .any(|bucket| bucket.remaining_fraction <= 0.0 && bucket.is_expired(now))
}

fn target_current_account_id<'a>(
    index: &'a crate::models::AccountIndex,
    target_ide: &str,
) -> Option<&'a str> {
    match target_ide {
        "agy" => index
            .current_agy_account_id
            .as_deref()
            .or(index.current_account_id.as_deref()),
        "acp" | "plugin" | "ide-plugin" => index
            .current_acp_account_id
            .as_deref()
            .or(index.current_account_id.as_deref()),
        "ide" => index
            .current_ide_account_id
            .as_deref()
            .or(index.current_account_id.as_deref()),
        "classic" => index
            .current_classic_account_id
            .as_deref()
            .or(index.current_account_id.as_deref()),
        _ => index.current_account_id.as_deref(),
    }
}

#[derive(Default)]
struct TieredCandidateBuckets {
    ready_unified: Vec<(crate::models::AccountSummary, CandidateTier)>,
    fresh: Vec<crate::models::AccountSummary>,
    reset_ready: Vec<crate::models::AccountSummary>,
    depleted: Vec<crate::models::AccountSummary>,
    proxy_disabled: Vec<crate::models::AccountSummary>,
    validation_reprobe: Vec<crate::models::AccountSummary>,
}

impl TieredCandidateBuckets {
    fn push(
        &mut self,
        tier: CandidateTier,
        summary: crate::models::AccountSummary,
        strategy: SwitchOrderStrategy,
    ) {
        match tier {
            CandidateTier::Fresh if strategy == SwitchOrderStrategy::Reuse => {
                self.ready_unified.push((summary, CandidateTier::Fresh));
            }
            CandidateTier::ResetReady if strategy == SwitchOrderStrategy::Reuse => {
                self.ready_unified
                    .push((summary, CandidateTier::ResetReady));
            }
            CandidateTier::Fresh => self.fresh.push(summary),
            CandidateTier::ResetReady => self.reset_ready.push(summary),
            CandidateTier::Depleted => self.depleted.push(summary),
            CandidateTier::ProxyDisabled => self.proxy_disabled.push(summary),
            CandidateTier::ValidationReprobe => self.validation_reprobe.push(summary),
        }
    }

    fn into_queued(
        self,
        is_current_active: bool,
    ) -> Vec<(crate::models::AccountSummary, CandidateTier, bool)> {
        self.ready_unified
            .into_iter()
            .map(|(s, tier)| (s, tier, is_current_active))
            .chain(
                self.fresh
                    .into_iter()
                    .map(|s| (s, CandidateTier::Fresh, is_current_active)),
            )
            .chain(
                self.reset_ready
                    .into_iter()
                    .map(|s| (s, CandidateTier::ResetReady, is_current_active)),
            )
            .chain(
                self.depleted
                    .into_iter()
                    .map(|s| (s, CandidateTier::Depleted, is_current_active)),
            )
            .chain(
                self.proxy_disabled
                    .into_iter()
                    .map(|s| (s, CandidateTier::ProxyDisabled, is_current_active)),
            )
            .chain(
                self.validation_reprobe
                    .into_iter()
                    .map(|s| (s, CandidateTier::ValidationReprobe, is_current_active)),
            )
            .collect()
    }
}

fn classify_round_robin_candidate(
    summary: &crate::models::AccountSummary,
    acc: Option<&crate::models::Account>,
    now: i64,
) -> Option<CandidateTier> {
    if summary.disabled {
        return None;
    }

    match acc {
        Some(acc) => {
            if acc.disabled || acc.banned || acc.validation_blocked {
                return None;
            }
            let is_proxy_disabled = summary.proxy_disabled || acc.proxy_disabled;
            let is_forbidden = acc.quota.as_ref().is_some_and(|q| q.is_forbidden);
            if is_forbidden {
                // 验证锁到重探冷却后只允许进入在线预检，绝不在本地判定为健康。
                return None;
            }
            if is_proxy_disabled {
                Some(CandidateTier::ProxyDisabled)
            } else if crate::modules::auto_switch::is_account_depleted(acc, 0, &[]) {
                if has_expired_depleted_quota(acc, now) {
                    Some(CandidateTier::ResetReady)
                } else {
                    Some(CandidateTier::Depleted)
                }
            } else {
                Some(CandidateTier::Fresh)
            }
        }
        None => {
            if summary.proxy_disabled {
                Some(CandidateTier::ProxyDisabled)
            } else {
                Some(CandidateTier::Fresh)
            }
        }
    }
}

fn ordered_candidates_for_strategy(
    index: &crate::models::AccountIndex,
    target_ide: &str,
    active_email: Option<&str>,
    strategy: SwitchOrderStrategy,
) -> Vec<crate::models::AccountSummary> {
    match strategy {
        SwitchOrderStrategy::RoundRobin => {
            account::ordered_round_robin_candidates_in_index(index, Some(target_ide), active_email)
        }
        SwitchOrderStrategy::Reuse => index.accounts.clone(),
    }
}

fn build_candidate_queue_with_strategy(
    ordered: Vec<crate::models::AccountSummary>,
    accounts_by_id: &HashMap<String, crate::models::Account>,
    active_id: Option<&str>,
    now: i64,
    strategy: SwitchOrderStrategy,
) -> Vec<(crate::models::AccountSummary, CandidateTier, bool)> {
    let mut non_current = TieredCandidateBuckets::default();
    let mut current_active = TieredCandidateBuckets::default();

    for summary in ordered {
        let Some(tier) =
            classify_round_robin_candidate(&summary, accounts_by_id.get(&summary.id), now)
        else {
            continue;
        };

        if active_id.is_some_and(|id| id == summary.id) {
            current_active.push(tier, summary, strategy);
        } else {
            non_current.push(tier, summary, strategy);
        }
    }

    let mut queue = non_current.into_queued(false);
    queue.extend(current_active.into_queued(true));
    queue
}

#[cfg(test)]
fn build_round_robin_candidate_queue(
    ordered: Vec<crate::models::AccountSummary>,
    accounts_by_id: &HashMap<String, crate::models::Account>,
    active_id: Option<&str>,
    now: i64,
) -> Vec<(crate::models::AccountSummary, CandidateTier, bool)> {
    build_candidate_queue_with_strategy(
        ordered,
        accounts_by_id,
        active_id,
        now,
        SwitchOrderStrategy::RoundRobin,
    )
}

fn resolve_cli_launch_proxy_with_env(
    account_id: &str,
    options: &SwitchCliOptions,
    app_cfg: Option<&crate::models::AppConfig>,
    env_no_proxy: bool,
    env_proxy_override: Option<&str>,
) -> Result<Option<crate::proxy::proxy_pool::ResolvedOutboundProxy>, String> {
    if options.no_proxy {
        return Ok(None);
    }

    if let Some(ref raw_url) = options.proxy_override {
        return crate::proxy::proxy_pool::format_raw_outbound_proxy_url(raw_url, "cli --proxy")
            .map(Some);
    }

    if env_no_proxy {
        if options.strict_proxy {
            return Err(
                "AGY_NO_ACCOUNT_PROXY=1 与 --strict-proxy 冲突 / AGY_NO_ACCOUNT_PROXY=1 conflicts with --strict-proxy."
                    .to_string(),
            );
        }
        return Ok(None);
    }

    if let Some(env_url) = env_proxy_override.map(str::trim).filter(|s| !s.is_empty()) {
        return crate::proxy::proxy_pool::format_raw_outbound_proxy_url(
            env_url,
            "AGY_SWITCH_PROXY",
        )
        .map(Some);
    }

    let default_pool = crate::proxy::config::ProxyPoolConfig::default();
    let pool_cfg = app_cfg
        .map(|cfg| &cfg.proxy.proxy_pool)
        .unwrap_or(&default_pool);
    let upstream_proxy = app_cfg.map(|cfg| &cfg.proxy.upstream_proxy);

    crate::proxy::proxy_pool::resolve_outbound_proxy_for_account_with_config(
        Some(account_id),
        pool_cfg,
        upstream_proxy,
        options.strict_proxy,
    )
}

fn resolve_cli_launch_proxy(
    account_id: &str,
    options: &SwitchCliOptions,
    app_cfg: Option<&crate::models::AppConfig>,
) -> Result<Option<crate::proxy::proxy_pool::ResolvedOutboundProxy>, String> {
    let env_no_proxy = parse_bool_env("AGY_NO_ACCOUNT_PROXY");
    let env_proxy = std::env::var("AGY_SWITCH_PROXY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    resolve_cli_launch_proxy_with_env(
        account_id,
        options,
        app_cfg,
        env_no_proxy,
        env_proxy.as_deref(),
    )
}

async fn resolve_switch_candidate_with_strategy(
    target_ide: &str,
    strategy: SwitchOrderStrategy,
    options: &SwitchCliOptions,
) -> Result<crate::models::AccountSummary, String> {
    let index = account::load_account_index()?;
    if index.accounts.is_empty() {
        return Err("当前无可用账号 / No accounts available".to_string());
    }

    let active_email = account::detect_active_clients_status()
        .ok()
        .and_then(|s| account::active_email_for_target_ide(&s, Some(target_ide)));
    let active_id = active_email
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .and_then(|email| {
            index
                .accounts
                .iter()
                .find(|a| a.email.eq_ignore_ascii_case(email))
                .map(|a| a.id.clone())
        })
        .or_else(|| target_current_account_id(&index, target_ide).map(str::to_string));

    let ordered =
        ordered_candidates_for_strategy(&index, target_ide, active_email.as_deref(), strategy);

    let now = chrono::Utc::now().timestamp();
    let mut accounts_by_id = HashMap::new();
    for summary in &ordered {
        if let Ok(acc) = account::load_account(&summary.id) {
            accounts_by_id.insert(summary.id.clone(), acc);
        }
    }

    let queue = build_candidate_queue_with_strategy(
        ordered.clone(),
        &accounts_by_id,
        active_id.as_deref(),
        now,
        strategy,
    );

    // 验证锁账号不参与正常候选队列；仅在冷却到期后进入独立的有界重探通道。
    let validation_reprobe_queue: Vec<_> = ordered
        .into_iter()
        .filter(|summary| {
            accounts_by_id.get(&summary.id).is_some_and(|acc| {
                acc.validation_blocked
                    && acc.is_validation_reprobe_due(now)
                    && !acc.disabled
                    && !acc.banned
            })
        })
        .map(|summary| {
            let is_current_active = active_id.as_deref() == Some(summary.id.as_str());
            (summary, CandidateTier::ValidationReprobe, is_current_active)
        })
        .collect();

    if queue.is_empty() && validation_reprobe_queue.is_empty() {
        return Err("未找到可用的健康账号（所有账号均已禁用、需验证、403 受限或已封禁）。请运行 `antigravity-tools list` 查看详情。 / No eligible healthy account found (all accounts are disabled, require verification, 403-restricted, or banned). Run `antigravity-tools list` for details.".to_string());
    }

    let app_cfg = crate::modules::config::load_app_config().ok();
    let env_no_proxy = parse_bool_env("AGY_NO_ACCOUNT_PROXY");
    let env_proxy = std::env::var("AGY_SWITCH_PROXY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let per_account_strict_filter = !options.no_proxy
        && options.proxy_override.is_none()
        && !env_no_proxy
        && env_proxy.is_none()
        && (options.strict_proxy
            || app_cfg.as_ref().is_some_and(|c| {
                crate::proxy::config::effective_proxy_pool_strict_mode(&c.proxy.proxy_pool)
            }));

    let started_at = std::time::Instant::now();
    let mut live_depleted_fallback: Option<crate::models::AccountSummary> = None;
    let mut probes_run = 0usize;
    let mut revalidation_attempts = 0usize;

    for (candidate, tier, is_current_active) in queue
        .into_iter()
        .chain(validation_reprobe_queue.into_iter())
    {
        // 一旦进入非 Fresh/ResetReady 分组（或兜底回当前账号）且已有同轮先探测到的 0% 健康降级候选，直接返回它以保持顺延并避免原地切回当前账号
        if is_current_active || !matches!(tier, CandidateTier::Fresh | CandidateTier::ResetReady) {
            if let Some(fallback) = live_depleted_fallback {
                return Ok(fallback);
            }
        }

        if per_account_strict_filter {
            if let Err(proxy_err) =
                resolve_cli_launch_proxy(&candidate.id, options, app_cfg.as_ref())
            {
                println!(
                    "\x1b[33m[Antigravity CLI]\x1b[0m 跳过无有效严格代理账号 {} ({}) / Skipping account {} without valid strict proxy ({})",
                    candidate.email,
                    truncate_str(&proxy_err, 60),
                    candidate.email,
                    truncate_str(&proxy_err, 60)
                );
                continue;
            }
        }

        if probes_run >= MAX_CLI_PREFLIGHT_PROBES
            || started_at.elapsed() >= MAX_CLI_PREFLIGHT_TOTAL_BUDGET
        {
            if tier == CandidateTier::ValidationReprobe {
                // 验证锁到期不是恢复证据；预算耗尽时不得盲切。
                break;
            }
            let chosen = live_depleted_fallback.unwrap_or(candidate);
            println!(
                "\x1b[33m[Antigravity CLI]\x1b[0m 在线预检已达上限 ({} 次 / {}s)，按本地状态切换账号 {} / Live preflight budget reached ({} probes / {}s), falling back to local candidate {}",
                probes_run,
                MAX_CLI_PREFLIGHT_TOTAL_BUDGET.as_secs(),
                chosen.email,
                probes_run,
                MAX_CLI_PREFLIGHT_TOTAL_BUDGET.as_secs(),
                chosen.email
            );
            return Ok(chosen);
        }

        probes_run += 1;
        if tier == CandidateTier::ValidationReprobe {
            revalidation_attempts += 1;
            if revalidation_attempts > 1 {
                break;
            }
            let remaining = MAX_CLI_PREFLIGHT_TOTAL_BUDGET
                .checked_sub(started_at.elapsed())
                .unwrap_or_default();
            if remaining.is_zero() {
                break;
            }
            let outcome =
                tokio::time::timeout(remaining, account::probe_validation_recovery(&candidate.id))
                    .await
                    .unwrap_or_else(|_| Err("validation re-probe timed out".to_string()));
            match outcome {
                Ok(true) => {
                    let refreshed = account::load_account(&candidate.id)?;
                    if account::is_account_cli_switch_eligible(
                        &refreshed,
                        chrono::Utc::now().timestamp(),
                        false,
                    ) {
                        return Ok(candidate);
                    }
                }
                Ok(false) => {}
                Err(err) => {
                    println!(
                        "\x1b[33m[Antigravity CLI] 验证重探失败 {} / Validation re-probe failed ({})\x1b[0m",
                        candidate.email,
                        truncate_str(&err, 60)
                    );
                }
            }
            continue;
        }
        match account::preflight_account_for_cli_switch(&candidate.id).await {
            Ok(refreshed) => {
                let check_now = chrono::Utc::now().timestamp();
                if let Some(reason) = describe_cli_account_ineligibility(&refreshed, check_now) {
                    println!(
                        "\x1b[33m[Antigravity CLI]\x1b[0m 跳过不可用账号 {} ({})，继续顺延 / Skipping ineligible account {} ({}), trying next...",
                        candidate.email, reason, candidate.email, reason
                    );
                    if let Some(url) = refreshed
                        .validation_url
                        .as_deref()
                        .or(refreshed.ban_appeal_url.as_deref())
                    {
                        println!("  ↳ 验证/申诉链接 / Verification or appeal URL: {}", url);
                    }
                    continue;
                }
                if matches!(tier, CandidateTier::Fresh | CandidateTier::ResetReady)
                    && crate::modules::auto_switch::is_account_depleted(&refreshed, 0, &[])
                {
                    println!(
                        "\x1b[33m[Antigravity CLI]\x1b[0m 账号 {} 配额已耗尽，优先尝试其他有余量账号 / Quota depleted for {}, trying other accounts...",
                        candidate.email, candidate.email
                    );
                    if live_depleted_fallback.is_none() {
                        live_depleted_fallback = Some(candidate);
                    }
                    continue;
                }
                return Ok(candidate);
            }
            Err(err) => {
                // 网络离线或超时时按本地状态放行（优先已验证过的实时耗尽健康账号），不阻断离线切换
                // 网络离线或超时时按本地状态放行（优先已验证过的实时耗尽健康账号），不阻断离线切换
                let err_short = truncate_str(&err, 60);
                let chosen = live_depleted_fallback.unwrap_or(candidate);
                println!(
                    "\x1b[33m[Antigravity CLI]\x1b[0m 在线预检未完成 ({})，按本地状态切换账号 {} / Live preflight skipped ({}), switching locally to {}",
                    err_short, chosen.email, err_short, chosen.email
                );
                return Ok(chosen);
            }
        }
    }

    live_depleted_fallback.ok_or_else(|| {
        "未找到可用的健康账号（所有候选账号均需验证、已封禁、403 受限或已禁用）。请运行 `antigravity-tools list` 查看详情。 / No eligible healthy account found (all candidates require verification, are banned, 403-restricted, or disabled). Run `antigravity-tools list` for details.".to_string()
    })
}

async fn handle_switch_command(args: &[String]) -> Result<(), String> {
    let options = match parse_switch_args(args)? {
        SwitchCliAction::Help => {
            print_switch_help();
            return Ok(());
        }
        SwitchCliAction::Run(opts) => opts,
    };

    let continuation_executable = if options.auto_continue {
        Some(resolve_agy_executable()?)
    } else {
        None
    };

    println!("\x1b[34m[Antigravity CLI]\x1b[0m 正在检索目标账号 / Resolving target account...");

    let strategy = options.strategy.unwrap_or_else(resolve_env_switch_strategy);

    // 指定账号时按查询匹配；无参自动顺延时执行在线资格预检并跳过不可用账号
    let target_summary = if options
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some()
    {
        let resolved =
            account::resolve_account_summary(options.query.as_deref(), Some(options.target_ide))?;
        if let Ok(full) = account::load_account(&resolved.id) {
            if let Some(reason) =
                describe_cli_account_ineligibility(&full, chrono::Utc::now().timestamp())
            {
                println!(
                    "\x1b[33m[Antigravity CLI]\x1b[0m 警告: 目标账号 {} 当前标记为 [{}] / Warning: target account {} is marked [{}]",
                    resolved.email, reason, resolved.email, reason
                );
                if let Some(url) = full
                    .validation_url
                    .as_deref()
                    .or(full.ban_appeal_url.as_deref())
                {
                    println!("  ↳ 验证/申诉链接 / Verification or appeal URL: {}", url);
                }
            }
        }
        resolved
    } else {
        resolve_switch_candidate_with_strategy(options.target_ide, strategy, &options).await?
    };

    // Validate outbound proxy requirements BEFORE mutating active credentials or stopping agy jobs
    let app_cfg = crate::modules::config::load_app_config().ok();
    let outbound_proxy = if options.auto_continue || options.strict_proxy {
        resolve_cli_launch_proxy(&target_summary.id, &options, app_cfg.as_ref())?
    } else {
        None
    };

    // 优先尝试通过本地运行的 Manager API 切换（同步刷新内存与全量状态）
    match try_switch_via_local_api(&target_summary.id, options.target_ide).await {
        LocalApiSwitchOutcome::Switched => {}
        LocalApiSwitchOutcome::RemoteError(err) => return Err(err),
        LocalApiSwitchOutcome::FallbackLocal => {
            // 离线降级方案：直接调用本地核心与 CliIntegration 写系统凭据
            let integration = CliIntegration;
            account::switch_account(&target_summary.id, Some(options.target_ide), &integration)
                .await?;
        }
    }

    let name_str = target_summary
        .name
        .map(|n| format!(" ({})", n))
        .unwrap_or_default();
    println!(
        "\x1b[32m✔ 成功切换账号 / Switched account!\x1b[0m 目标/Target: \x1b[1m{}\x1b[0m | 邮箱/Email: \x1b[36m{}{}\x1b[0m",
        options.target_ide, target_summary.email, name_str
    );

    if let Some(executable) = continuation_executable {
        let _ = cleanup_suspended_agy_in_current_shell();
        warn_if_running_agy_sessions();

        let proxy_env = resolve_agy_proxy_env_mode(&options, outbound_proxy);
        let working_dir = resolve_effective_working_dir();
        let home_dir = dirs::home_dir();
        let target = if let Some(id) = options.explicit_conversation_id {
            AgyResumeTarget::ExplicitConversation { id }
        } else if let (Some(cwd), Some(app_data_dir)) = (
            working_dir.as_deref(),
            resolve_agy_app_data_dir(home_dir.as_deref()),
        ) {
            match resolve_workspace_conversation_state(cwd, &app_data_dir, home_dir.as_deref()) {
                WorkspaceConversationResolution::Matched { id, title } => {
                    AgyResumeTarget::WorkspaceConversation { id, title }
                }
                WorkspaceConversationResolution::AllWorkspaceMatchesLocked { locked_count } => {
                    AgyResumeTarget::FreshWorkspaceSession { locked_count }
                }
                WorkspaceConversationResolution::NoWorkspaceMatchInPopulatedIndex { .. } => {
                    AgyResumeTarget::FreshWorkspaceSession { locked_count: 0 }
                }
                WorkspaceConversationResolution::IndexUnavailable => {
                    AgyResumeTarget::FallbackContinue
                }
            }
        } else {
            AgyResumeTarget::FallbackContinue
        };

        let plan = AgyLaunchPlan {
            executable,
            target,
            passthrough_args: options.passthrough_agy_args,
            working_dir,
            proxy_env,
        };

        match &plan.proxy_env {
            AgyProxyEnvMode::Inject(ref proxy) => {
                println!(
                    "\x1b[34m[Antigravity CLI]\x1b[0m 代理出口 / Outbound proxy: {} ({})",
                    proxy.label, proxy.redacted_url
                );
            }
            AgyProxyEnvMode::DirectStripInherited => {
                println!(
                    "\x1b[34m[Antigravity CLI]\x1b[0m 代理出口 / Outbound proxy: direct (--no-proxy)"
                );
            }
            AgyProxyEnvMode::Inherit => {}
        }

        match &plan.target {
            AgyResumeTarget::ExplicitConversation { id } => {
                println!(
                    "\x1b[34m[Antigravity CLI]\x1b[0m 正在无缝接续指定会话 / Resuming specified conversation: `{} {}` (resolved via {})\n",
                    plan.executable.path.display(),
                    plan.cli_args().join(" "),
                    plan.executable.source.label()
                );
                let _ = id;
            }
            AgyResumeTarget::WorkspaceConversation { id, title } => {
                let title_suffix = title
                    .as_deref()
                    .filter(|t| !t.is_empty())
                    .map(|t| format!(" — \"{}\"", truncate_str(t, 48)))
                    .unwrap_or_default();
                println!(
                    "\x1b[34m[Antigravity CLI]\x1b[0m 已匹配当前工作区会话{title_suffix} / Matched workspace conversation ({id}){title_suffix}: `{} {}` (resolved via {})\n",
                    plan.executable.path.display(),
                    plan.cli_args().join(" "),
                    plan.executable.source.label()
                );
            }
            AgyResumeTarget::FreshWorkspaceSession { locked_count } => {
                let args_preview = plan.cli_args().join(" ");
                let cmd_display = if args_preview.is_empty() {
                    plan.executable.path.display().to_string()
                } else {
                    format!("{} {}", plan.executable.path.display(), args_preview)
                };
                if *locked_count > 0 {
                    println!(
                        "\x1b[34m[Antigravity CLI]\x1b[0m 当前工作区 {} 个匹配会话均在其他终端运行，将在当前工作区启动新会话 / All {} workspace conversation(s) are active in other terminals; starting a fresh agy session: `{}` (resolved via {})\n",
                        locked_count,
                        locked_count,
                        cmd_display,
                        plan.executable.source.label()
                    );
                } else {
                    println!(
                        "\x1b[34m[Antigravity CLI]\x1b[0m 当前工作区暂无历史会话，将在当前工作区启动新会话 / No existing conversation in this workspace; starting a fresh agy session: `{}` (resolved via {})\n",
                        cmd_display,
                        plan.executable.source.label()
                    );
                }
            }
            AgyResumeTarget::FallbackContinue => {
                println!(
                    "\x1b[34m[Antigravity CLI]\x1b[0m 未找到当前工作区可用空闲会话，回退默认接续 / No unlocked workspace conversation found; falling back to `{} {}` (resolved via {})\n",
                    plan.executable.path.display(),
                    plan.cli_args().join(" "),
                    plan.executable.source.label()
                );
            }
        }

        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        execute_agy_launch(&plan)?;
    }

    Ok(())
}

async fn handle_list_command() -> Result<(), String> {
    let index = account::load_account_index()?;
    let status = account::detect_active_clients_status().unwrap_or_default();
    let now = chrono::Utc::now().timestamp();

    println!("\n\x1b[1m当前激活账号状态 / Active Client Accounts:\x1b[0m");
    println!(
        "  • agy CLI (Keychain):  \x1b[36m{}\x1b[0m",
        status.agy_email.as_deref().unwrap_or("未设置 / None")
    );
    println!(
        "  • IDE Plugin (ACP):    \x1b[36m{}\x1b[0m",
        status.acp_email.as_deref().unwrap_or("未设置 / None")
    );
    println!(
        "  • Antigravity IDE:     \x1b[36m{}\x1b[0m",
        status.ide_email.as_deref().unwrap_or("未设置 / None")
    );
    println!(
        "  • Antigravity Classic: \x1b[36m{}\x1b[0m\n",
        status.classic_email.as_deref().unwrap_or("未设置 / None")
    );

    println!("序号/# | 激活/Act | 邮箱 / Email                 | 别名 / Name  | 状态 / Status");
    println!(
        "-------+----------+------------------------------+--------------+------------------------"
    );

    for (i, acc) in index.accounts.iter().enumerate() {
        let is_active = if status.agy_email.as_deref() == Some(&acc.email) {
            "    👉   "
        } else {
            "         "
        };
        let email = format!("{:<28}", truncate_str(&acc.email, 28));
        let name = format!(
            "{:<12}",
            truncate_str(acc.name.as_deref().unwrap_or("-"), 12)
        );
        let full = account::load_account(&acc.id).ok();
        let state = format_cli_account_status_badge(acc, full.as_ref(), now);
        println!(
            "{:<6} | {} | {} | {} | {}",
            i + 1,
            is_active,
            email,
            name,
            state
        );
    }

    println!("\n提示 / Tip: 运行 `antigravity-tools switch` 自动顺延 (auto round-robin)，或 `antigravity-tools switch <序号/邮箱 | index/email>`。\n");
    Ok(())
}

fn describe_cli_account_ineligibility(
    acc: &crate::models::Account,
    now: i64,
) -> Option<&'static str> {
    if acc.banned {
        Some("已封禁 / Banned")
    } else if acc.is_validation_block_active(now) {
        Some("需验证 / Verify Required")
    } else if acc.disabled {
        Some("已禁用 / Disabled")
    } else if acc.quota.as_ref().is_some_and(|q| q.is_forbidden) {
        Some("403受限 / 403 Forbidden")
    } else if acc.token.needs_aicode_reauth() {
        // Antigravity 2.39+ signs this account out right after the switch.
        Some("需重新授权 / Re-auth Required")
    } else {
        None
    }
}

fn format_cli_account_status_badge(
    summary: &crate::models::AccountSummary,
    full: Option<&crate::models::Account>,
    now: i64,
) -> &'static str {
    if summary.disabled || full.is_some_and(|a| a.disabled) {
        "\x1b[31m已禁用 / Disabled\x1b[0m"
    } else if full.is_some_and(|a| a.banned) {
        "\x1b[31m已封禁 / Banned\x1b[0m"
    } else if full.is_some_and(|a| a.is_validation_block_active(now)) {
        "\x1b[31m需验证 / Verify Required\x1b[0m"
    } else if full.is_some_and(|a| a.quota.as_ref().is_some_and(|q| q.is_forbidden)) {
        "\x1b[31m403受限 / 403 Forbidden\x1b[0m"
    } else if full.is_some_and(|a| a.token.needs_aicode_reauth()) {
        "\x1b[31m需重新授权 / Re-auth Required\x1b[0m"
    } else if summary.proxy_disabled || full.is_some_and(|a| a.proxy_disabled) {
        "\x1b[33m代理停用 / Proxy Off\x1b[0m"
    } else if full.is_some_and(|a| crate::modules::auto_switch::is_account_depleted(a, 0, &[])) {
        "\x1b[33m配额耗尽 / Quota Depleted\x1b[0m"
    } else {
        "\x1b[32m正常 / Normal\x1b[0m"
    }
}

async fn handle_current_command() -> Result<(), String> {
    let status = account::detect_active_clients_status().unwrap_or_default();
    println!(
        "agy: {}\nacp: {}\nide: {}\nclassic: {}",
        status.agy_email.as_deref().unwrap_or("none"),
        status.acp_email.as_deref().unwrap_or("none"),
        status.ide_email.as_deref().unwrap_or("none"),
        status.classic_email.as_deref().unwrap_or("none")
    );
    Ok(())
}

fn truncate_str(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        let mut res: String = s.chars().take(max_len.saturating_sub(3)).collect();
        res.push_str("...");
        res
    }
}

fn read_proxy_port_and_raw_json() -> Option<(u16, serde_json::Value)> {
    let data_dir = account::get_data_dir().ok()?;
    let cfg_path = data_dir.join("gui_config.json");
    let content = std::fs::read_to_string(cfg_path).ok()?;
    let val = serde_json::from_str::<serde_json::Value>(&content).ok()?;
    let port = val
        .get("proxy")
        .and_then(|p| p.get("port"))
        .and_then(|v| v.as_u64())
        .unwrap_or(8045) as u16;
    Some((port, val))
}

fn read_proxy_port_and_api_key() -> (u16, Option<String>) {
    if let Ok(cfg) = crate::modules::config::load_app_config() {
        let key = (!cfg.proxy.api_key.trim().is_empty()).then_some(cfg.proxy.api_key);
        return (cfg.proxy.port, key);
    }

    if let Some((port, val)) = read_proxy_port_and_raw_json() {
        let key = val
            .get("proxy")
            .and_then(|p| p.get("api_key"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        return (port, key);
    }

    (8045, None)
}

fn read_proxy_port_and_admin_secret() -> (u16, Option<String>) {
    if let Ok(cfg) = crate::modules::config::load_app_config() {
        let secret = cfg
            .proxy
            .admin_password
            .filter(|p| !p.is_empty())
            .or_else(|| (!cfg.proxy.api_key.is_empty()).then_some(cfg.proxy.api_key));
        return (cfg.proxy.port, secret);
    }

    if let Some((port, val)) = read_proxy_port_and_raw_json() {
        let proxy = val.get("proxy");
        let secret = proxy
            .and_then(|p| p.get("admin_password"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                proxy
                    .and_then(|p| p.get("api_key"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            })
            .map(|s| s.to_string());
        return (port, secret);
    }

    (8045, None)
}

/// 一键同步 Agent 工具配置命令（CLI 与 Headless 环境）
async fn handle_sync_command(args: &[String]) -> Result<(), String> {
    let mut target_app = "dsh".to_string();
    let mut model: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--model" || arg == "-m" {
            if i + 1 < args.len() {
                model = Some(args[i + 1].clone());
                i += 1;
            }
        } else if !arg.starts_with('-') {
            target_app = arg.to_lowercase();
        }
        i += 1;
    }

    let (port, api_key_opt) = read_proxy_port_and_api_key();
    let api_key = api_key_opt.unwrap_or_default();
    let proxy_url = format!("http://127.0.0.1:{}", port);

    println!(
        "\x1b[34m[Antigravity CLI]\x1b[0m 正在一键同步 Agent 工具配置 / Syncing Agent config (目标/Target: \x1b[1m{}\x1b[0m)...",
        target_app
    );

    use crate::proxy::cli_sync::{sync_config, CliApp};

    let target_model = model.unwrap_or_else(|| "gemini-3.8-flash-high".to_string());

    match target_app.as_str() {
        "dsh" | "deepseek" | "deepseek-harness" | "deepseek_harness" => {
            sync_config(
                &CliApp::DeepSeekHarness,
                &proxy_url,
                &api_key,
                Some(&target_model),
            )?;
            println!(
                "\x1b[32m✔ 成功同步配置到 DeepSeek Harness / Synced to DeepSeek Harness!\x1b[0m"
            );
            println!("  • 适配模式 / Mode: \x1b[36mWeb GUI (dsh web) & CLI (dsh)\x1b[0m");
            println!("  • 接口地址 / Base URL: \x1b[36m{}/v1\x1b[0m", proxy_url);
            println!(
                "  • 默认模型 / Default Model: \x1b[36m{}\x1b[0m",
                target_model
            );
            println!("  • 配置文件 / Config Files:");
            println!("    - ~/.dsh/profiles/desktop/cordis.patch.yml (CLI & Desktop)");
            println!("    - ~/.dsh/profiles/web/cordis.patch.yml (Web GUI)");
            println!("    - ~/.dsh/.credentials.yaml");
        }
        "claude" | "claude-code" | "claudecode" => {
            sync_config(&CliApp::Claude, &proxy_url, &api_key, Some(&target_model))?;
            println!(
                "\x1b[32m✔ 成功同步配置到 Claude Code / Synced to Claude Code!\x1b[0m (模型/Model: {})",
                target_model
            );
        }
        "codex" => {
            let codex_url = format!("{}/v1", proxy_url);
            sync_config(&CliApp::Codex, &codex_url, &api_key, Some(&target_model))?;
            println!(
                "\x1b[32m✔ 成功同步配置到 Codex AI / Synced to Codex AI!\x1b[0m (模型/Model: {})",
                target_model
            );
        }
        "gemini" | "agy" => {
            sync_config(&CliApp::Gemini, &proxy_url, &api_key, Some(&target_model))?;
            println!(
                "\x1b[32m✔ 成功同步配置到 Antigravity CLI (agy) / Synced to Antigravity CLI!\x1b[0m (模型/Model: {})",
                target_model
            );
        }
        "opencode" => {
            let opencode_url = format!("{}/v1", proxy_url);
            sync_config(
                &CliApp::OpenCode,
                &opencode_url,
                &api_key,
                Some(&target_model),
            )?;
            println!("\x1b[32m✔ 成功同步配置到 OpenCode / Synced to OpenCode!\x1b[0m");
        }
        "jeikcode" => {
            let jeik_url = format!("{}/v1", proxy_url);
            sync_config(&CliApp::JeikCode, &jeik_url, &api_key, Some(&target_model))?;
            println!(
                "\x1b[32m✔ 成功同步配置到 JeikCode / Synced to JeikCode!\x1b[0m (模型/Model: {})",
                target_model
            );
        }
        "grok" | "grokbuild" => {
            let grok_url = format!("{}/v1", proxy_url);
            sync_config(&CliApp::GrokBuild, &grok_url, &api_key, Some(&target_model))?;
            println!(
                "\x1b[32m✔ 成功同步配置到 Grok Build / Synced to Grok Build!\x1b[0m (模型/Model: {})",
                target_model
            );
        }
        "all" => {
            let apps = [
                (
                    CliApp::DeepSeekHarness,
                    "DeepSeek Harness (Web GUI & CLI)",
                    true,
                ),
                (CliApp::Claude, "Claude Code", false),
                (CliApp::Codex, "Codex AI", true),
                (CliApp::Gemini, "Antigravity CLI (agy)", false),
                (CliApp::OpenCode, "OpenCode", true),
                (CliApp::JeikCode, "JeikCode", true),
                (CliApp::GrokBuild, "Grok Build", true),
            ];
            for (app, name, needs_v1) in apps {
                let url = if needs_v1 {
                    format!("{}/v1", proxy_url)
                } else {
                    proxy_url.clone()
                };
                if let Err(e) = sync_config(&app, &url, &api_key, Some(&target_model)) {
                    eprintln!(
                        "  \x1b[31m✘\x1b[0m 同步 {} 失败 / Failed to sync {}: {}",
                        name, name, e
                    );
                } else {
                    println!("  \x1b[32m✔\x1b[0m 已同步 / Synced {}", name);
                }
            }
            println!("\x1b[32m🎉 全部 Agent 工具配置同步完成 / All Agent configs synced!\x1b[0m");
        }
        other => {
            return Err(format!(
                "未知的 Agent 工具 / Unknown Agent tool: '{}'。支持 / Supported: dsh, claude, codex, gemini, opencode, jeikcode, grok, all",
                other
            ));
        }
    }

    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LocalApiSwitchOutcome {
    Switched,
    FallbackLocal,
    RemoteError(String),
}

async fn try_switch_via_local_api(account_id: &str, target_ide: &str) -> LocalApiSwitchOutcome {
    let (port, admin_secret) = read_proxy_port_and_admin_secret();
    let base_url = format!("http://127.0.0.1:{}", port);
    try_switch_via_local_api_at(&base_url, admin_secret.as_deref(), account_id, target_ide).await
}

async fn try_switch_via_local_api_at(
    base_url: &str,
    admin_secret: Option<&str>,
    account_id: &str,
    target_ide: &str,
) -> LocalApiSwitchOutcome {
    let client = match reqwest::Client::builder()
        .connect_timeout(LOCAL_API_CONNECT_TIMEOUT)
        .timeout(LOCAL_API_REQUEST_TIMEOUT)
        .no_proxy()
        .build()
    {
        Ok(c) => c,
        Err(_) => return LocalApiSwitchOutcome::FallbackLocal,
    };

    let url = format!("{}/api/accounts/switch", base_url.trim_end_matches('/'));
    let mut req = client.post(&url).json(&serde_json::json!({
        "accountId": account_id,
        "targetIde": target_ide,
    }));

    if let Some(secret) = admin_secret.filter(|s| !s.is_empty()) {
        req = req.header("Authorization", format!("Bearer {}", secret));
    }

    let res = match req.send().await {
        Ok(res) => res,
        Err(_) => return LocalApiSwitchOutcome::FallbackLocal,
    };

    let status = res.status();
    if status.is_success() {
        return LocalApiSwitchOutcome::Switched;
    }

    if matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED
            | reqwest::StatusCode::FORBIDDEN
            | reqwest::StatusCode::NOT_FOUND
    ) {
        return LocalApiSwitchOutcome::FallbackLocal;
    }

    let body = res.text().await.unwrap_or_default();
    let parsed_error = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .filter(|s| !s.trim().is_empty());

    if let Some(err_msg) = parsed_error {
        if status == reqwest::StatusCode::INTERNAL_SERVER_ERROR
            && err_msg.to_ascii_lowercase().contains("headless mode")
        {
            return LocalApiSwitchOutcome::FallbackLocal;
        }
        return LocalApiSwitchOutcome::RemoteError(err_msg);
    }

    LocalApiSwitchOutcome::FallbackLocal
}

fn merge_no_proxy_with_localhost(existing: Option<&OsStr>) -> String {
    let mut entries: Vec<String> = existing
        .map(|s| s.to_string_lossy())
        .into_iter()
        .flat_map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();

    for required in ["localhost", "127.0.0.1", "::1"] {
        if !entries.iter().any(|e| e.eq_ignore_ascii_case(required)) {
            entries.push(required.to_string());
        }
    }

    entries.join(",")
}

fn prepare_agy_command_with_no_proxy(
    plan: &AgyLaunchPlan,
    existing_no_proxy: Option<&OsStr>,
) -> Command {
    let mut cmd = Command::new(&plan.executable.path);
    #[cfg(target_os = "linux")]
    crate::modules::process::clean_appimage_env(&mut cmd);
    if let Some(ref dir) = plan.working_dir {
        cmd.current_dir(dir);
    }
    match &plan.proxy_env {
        AgyProxyEnvMode::Inject(proxy) => {
            for key in OUTBOUND_PROXY_ENV_KEYS {
                cmd.env(key, &proxy.url);
            }
            let merged_no_proxy = merge_no_proxy_with_localhost(existing_no_proxy);
            cmd.env("NO_PROXY", &merged_no_proxy);
            cmd.env("no_proxy", &merged_no_proxy);
        }
        AgyProxyEnvMode::DirectStripInherited => {
            for key in OUTBOUND_PROXY_ENV_KEYS {
                cmd.env_remove(key);
            }
        }
        AgyProxyEnvMode::Inherit => {}
    }
    cmd.args(plan.cli_args());
    cmd
}

fn prepare_agy_command(plan: &AgyLaunchPlan) -> Command {
    let existing_no_proxy = std::env::var_os("NO_PROXY").or_else(|| std::env::var_os("no_proxy"));
    prepare_agy_command_with_no_proxy(plan, existing_no_proxy.as_deref())
}

#[cfg(unix)]
fn execute_agy_launch(plan: &AgyLaunchPlan) -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    let mut cmd = prepare_agy_command(plan);
    let err = cmd.exec();
    Err(format!(
        "启动 agy 失败 / Failed to launch agy ({}): {}",
        plan.executable.path.display(),
        err
    ))
}

#[cfg(windows)]
fn execute_agy_launch(plan: &AgyLaunchPlan) -> Result<(), String> {
    let mut cmd = prepare_agy_command(plan);
    let status = cmd.status().map_err(|err| {
        format!(
            "启动 agy 失败 / Failed to launch agy ({}): {}",
            plan.executable.path.display(),
            err
        )
    })?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// [NEW #3726] CLI 批量高性能导入命令
async fn handle_import_command(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("用法 / Usage: antigravity-tools import <file.json>".to_string());
    }

    let file_path = PathBuf::from(&args[0]);
    if !file_path.exists() {
        return Err(format!("文件不存在 / File not found: {:?}", file_path));
    }

    let content = std::fs::read_to_string(&file_path)
        .map_err(|e| format!("读取导入文件失败 / Failed to read import file: {}", e))?;

    // 自动为源文件创建 <filename>-backup 备份文件，确保失败随时可重新导入
    let backup_path = format!("{}-backup", file_path.to_string_lossy());
    if let Err(e) = std::fs::write(&backup_path, &content) {
        eprintln!(
            "\x1b[33m[Warning]\x1b[0m 无法创建源文件备份 / Failed to create backup: {}",
            e
        );
    } else {
        println!(
            "\x1b[32m✔\x1b[0m 已自动备份源文件至 / Backed up source file to: \x1b[1m{}\x1b[0m",
            backup_path
        );
    }

    let entries = account::parse_import_entries_from_str(&content);
    if entries.is_empty() {
        return Err(
            "未从文件中解析出有效的 refresh_token 凭据 / No valid refresh_token found in file"
                .to_string(),
        );
    }

    println!(
        "\x1b[34m[Antigravity CLI]\x1b[0m 发现 {} 个有效账号凭据，正在以流式并发 (6路) 导入 / Found {} credentials, importing concurrently...",
        entries.len(),
        entries.len()
    );

    let start = std::time::Instant::now();
    let result = account::batch_import_accounts_logic(None, entries).await?;
    let duration = start.elapsed();

    println!(
        "\x1b[32m🎉 批量导入完成 / Import complete!\x1b[0m 成功/OK: \x1b[32m{}\x1b[0m | 失败/Failed: \x1b[31m{}\x1b[0m | 耗时/Elapsed: {:.2}s",
        result.success,
        result.failed,
        duration.as_secs_f64()
    );

    if !result.errors.is_empty() {
        eprintln!("\n\x1b[33m部分失败明细 / Failure details:\x1b[0m");
        for (i, err) in result.errors.iter().take(5).enumerate() {
            eprintln!("  {}. {}", i + 1, err);
        }
        if result.errors.len() > 5 {
            eprintln!(
                "  ... 其余 {} 条错误已忽略 / {} more errors omitted",
                result.errors.len() - 5,
                result.errors.len() - 5
            );
        }
    }

    Ok(())
}

/// [NEW #3726] CLI 极速导出所有账号命令
async fn handle_export_command(args: &[String]) -> Result<(), String> {
    let out_path = if !args.is_empty() {
        PathBuf::from(&args[0])
    } else {
        PathBuf::from("antigravity_accounts_export.json")
    };

    println!("\x1b[34m[Antigravity CLI]\x1b[0m 正在极速导出所有账号 / Exporting all accounts...");
    let response = account::export_accounts_by_ids(&[])?;
    let content = serde_json::to_string_pretty(&response.accounts)
        .map_err(|e| format!("序列化失败 / Serialization failed: {}", e))?;

    std::fs::write(&out_path, content.as_bytes())
        .map_err(|e| format!("写入导出文件失败 / Failed to write export file: {}", e))?;

    println!(
        "\x1b[32m✔ 成功导出 {} 个账号至 / Exported {} accounts to: \x1b[1m{:?}\x1b[0m",
        response.accounts.len(),
        response.accounts.len(),
        out_path
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use tempfile::TempDir;

    fn make_test_summary(
        id: &str,
        email: &str,
        disabled: bool,
        proxy_disabled: bool,
    ) -> crate::models::AccountSummary {
        crate::models::AccountSummary {
            id: id.to_string(),
            email: email.to_string(),
            name: None,
            disabled,
            proxy_disabled,
            protected_models: HashSet::new(),
            created_at: 1,
            last_used: 1,
        }
    }

    fn make_test_account(id: &str, email: &str) -> crate::models::Account {
        crate::models::Account::new(
            id.to_string(),
            email.to_string(),
            crate::models::TokenData::new(
                "tok".to_string(),
                "ref".to_string(),
                3600,
                Some(email.to_string()),
                None,
                None,
                false,
                None,
            ),
        )
    }

    fn make_executable(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(path, perms).unwrap();
        }
    }

    fn create_test_summaries_db(db_path: &Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                preview TEXT NOT NULL DEFAULT '',
                step_count INTEGER NOT NULL DEFAULT 0,
                last_modified_time DATETIME NOT NULL,
                workspace_uris TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT '',
                project_id TEXT NOT NULL DEFAULT '',
                agent_name TEXT NOT NULL DEFAULT '',
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                nesting_depth INTEGER NOT NULL DEFAULT 0,
                battle_id TEXT NOT NULL DEFAULT '',
                winning_conversation_id TEXT NOT NULL DEFAULT '',
                not_fully_idle NUMERIC NOT NULL DEFAULT false,
                killed NUMERIC NOT NULL DEFAULT false,
                last_user_input_time DATETIME NOT NULL,
                last_user_input_step_index INTEGER NOT NULL DEFAULT -1,
                app_data_dir TEXT NOT NULL DEFAULT '',
                raw_summary BLOB,
                group_id TEXT NOT NULL DEFAULT ''
            );",
        )
        .unwrap();
        conn
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_summary_row(
        conn: &rusqlite::Connection,
        id: &str,
        title: &str,
        workspaces: &[&Path],
        parent_id: &str,
        nesting_depth: i64,
        killed: i64,
        last_modified_time: &str,
        last_user_input_time: &str,
    ) {
        let uris: Vec<String> = workspaces
            .iter()
            .map(|p| url::Url::from_file_path(p).unwrap().to_string())
            .collect();
        let uris_json = serde_json::to_string(&uris).unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (
                conversation_id, title, workspace_uris, parent_conversation_id,
                nesting_depth, killed, last_modified_time, last_user_input_time
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                id,
                title,
                uris_json,
                parent_id,
                nesting_depth,
                killed,
                last_modified_time,
                last_user_input_time
            ],
        )
        .unwrap();
    }

    #[test]
    fn test_truncate_str() {
        assert_eq!(truncate_str("short", 10), "short");
        assert_eq!(
            truncate_str("verylongemailaddress@gmail.com", 15),
            "verylongemai..."
        );
    }

    #[tokio::test]
    async fn test_try_handle_cli_skips_gui_and_headless() {
        let args = vec!["antigravity-tools".to_string()];
        assert!(!try_handle_cli(&args).await.unwrap());

        let args = vec!["antigravity-tools".to_string(), "--headless".to_string()];
        assert!(!try_handle_cli(&args).await.unwrap());

        let args = vec![
            "antigravity-tools".to_string(),
            "--unknown-flag".to_string(),
        ];
        assert!(!try_handle_cli(&args).await.unwrap());

        let args = vec!["antigravity-server".to_string(), "-h".to_string()];
        assert!(!try_handle_cli(&args).await.unwrap());

        let args = vec!["antigravity-tools".to_string(), "/minimized".to_string()];
        assert!(!try_handle_cli(&args).await.unwrap());

        let args = vec![
            "antigravity-tools".to_string(),
            "antigravity://open".to_string(),
        ];
        assert!(!try_handle_cli(&args).await.unwrap());
    }

    #[tokio::test]
    async fn test_try_handle_cli_rejects_unknown_subcommand_with_typo_suggestion() {
        let args = vec![
            "antigravity-tools".to_string(),
            "swich".to_string(),
            "-c".to_string(),
        ];
        let err = try_handle_cli(&args).await.unwrap_err();
        assert!(err.contains("swich"));
        assert!(err.contains("switch"));

        let args = vec!["antigravity-tools".to_string(), "frobnicate".to_string()];
        let err = try_handle_cli(&args).await.unwrap_err();
        assert!(err.contains("frobnicate"));
        assert!(!err.contains("Did you mean"));
    }

    #[test]
    fn test_parse_switch_args_supports_help_resume_target_and_passthrough() {
        let help = parse_switch_args(&["-h".to_string()]).unwrap();
        assert_eq!(help, SwitchCliAction::Help);

        let help_long = parse_switch_args(&["2".to_string(), "--help".to_string()]).unwrap();
        assert_eq!(help_long, SwitchCliAction::Help);

        let parsed = parse_switch_args(&[
            "2".to_string(),
            "-c".to_string(),
            "--target=agy".to_string(),
            "--".to_string(),
            "--effort".to_string(),
            "high".to_string(),
        ])
        .unwrap();
        assert_eq!(
            parsed,
            SwitchCliAction::Run(SwitchCliOptions {
                query: Some("2".to_string()),
                target_ide: "agy",
                auto_continue: true,
                explicit_conversation_id: None,
                strategy: None,
                proxy_override: None,
                no_proxy: false,
                strict_proxy: false,
                passthrough_agy_args: vec!["--effort".to_string(), "high".to_string()],
            })
        );

        let resumed = parse_switch_args(&["--resume=conv-123".to_string()]).unwrap();
        assert_eq!(
            resumed,
            SwitchCliAction::Run(SwitchCliOptions {
                query: None,
                target_ide: "agy",
                auto_continue: true,
                explicit_conversation_id: Some("conv-123".to_string()),
                strategy: None,
                proxy_override: None,
                no_proxy: false,
                strict_proxy: false,
                passthrough_agy_args: Vec::new(),
            })
        );

        let resumed_space = parse_switch_args(&[
            "-r".to_string(),
            "conv-456".to_string(),
            "--".to_string(),
            "--help".to_string(),
        ])
        .unwrap();
        assert_eq!(
            resumed_space,
            SwitchCliAction::Run(SwitchCliOptions {
                query: None,
                target_ide: "agy",
                auto_continue: true,
                explicit_conversation_id: Some("conv-456".to_string()),
                strategy: None,
                proxy_override: None,
                no_proxy: false,
                strict_proxy: false,
                passthrough_agy_args: vec!["--help".to_string()],
            })
        );

        let non_agy_err =
            parse_switch_args(&["--target".to_string(), "ide".to_string(), "-c".to_string()])
                .unwrap_err();
        assert!(non_agy_err.contains("ide"));

        let passthrough_err =
            parse_switch_args(&["--".to_string(), "--effort".to_string(), "high".to_string()])
                .unwrap_err();
        assert!(passthrough_err.contains("-- <agy-args>"));

        let unknown_err = parse_switch_args(&["--bogus".to_string()]).unwrap_err();
        assert!(unknown_err.contains("--bogus"));
        assert!(unknown_err.contains("-- --bogus"));
    }

    #[test]
    fn test_resolve_agy_executable_precedence_and_fail_closed_override() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let path_dir = dir.path().join("bin");
        let cfg_bin = dir.path().join("custom/agy");
        let override_bin = dir.path().join("override/agy");
        let wrapper = home.join(".local/bin/agy");
        let path_bin = path_dir.join("agy");
        let fallback_cli = home.join(".local/bin/agy_cli");

        make_executable(&override_bin, "#!/bin/sh\n");
        make_executable(&cfg_bin, "#!/bin/sh\n");
        make_executable(&wrapper, "#!/bin/sh\n");
        make_executable(&path_bin, "\x7fELF");
        make_executable(&fallback_cli, "\x7fELF");

        let joined_path = std::env::join_paths([&path_dir]).unwrap();

        // 1. Explicit env override wins
        let res = resolve_agy_executable_in(
            Some(override_bin.as_os_str()),
            Some(&cfg_bin),
            Some(&joined_path),
            Some(&home),
            None,
        )
        .unwrap();
        assert_eq!(res.source, AgyExecutableSource::EnvOverride);
        assert_eq!(res.path, override_bin);

        // 2. Invalid env override fails closed instead of falling back
        let missing = dir.path().join("missing/agy");
        let err = resolve_agy_executable_in(
            Some(missing.as_os_str()),
            Some(&cfg_bin),
            Some(&joined_path),
            Some(&home),
            None,
        )
        .unwrap_err();
        assert!(err.contains("AGY_CLI_PATH"));

        // 3. AppConfig wins over user wrapper and PATH
        let res =
            resolve_agy_executable_in(None, Some(&cfg_bin), Some(&joined_path), Some(&home), None)
                .unwrap();
        assert_eq!(res.source, AgyExecutableSource::AppConfig);
        assert_eq!(res.path, cfg_bin);

        // 4. User wrapper script wins over PATH binary
        let res =
            resolve_agy_executable_in(None, None, Some(&joined_path), Some(&home), None).unwrap();
        assert_eq!(res.source, AgyExecutableSource::UserWrapper);
        assert_eq!(res.path, wrapper);

        // 5. PATH wins when wrapper is not a script (or absent)
        std::fs::remove_file(&wrapper).unwrap();
        let res =
            resolve_agy_executable_in(None, None, Some(&joined_path), Some(&home), None).unwrap();
        assert_eq!(res.source, AgyExecutableSource::Path);
        assert_eq!(res.path, path_bin);

        // 6. SystemFallback catches ~/.local/bin/agy_cli when PATH misses
        let res =
            resolve_agy_executable_in(None, None, Some(&OsString::from("")), Some(&home), None)
                .unwrap();
        assert_eq!(res.source, AgyExecutableSource::SystemFallback);
        assert_eq!(res.path, fallback_cli);
    }

    #[test]
    fn test_resolve_workspace_conversation_prevents_home_bleed_and_skips_locked_archived_subagents()
    {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let project = home.join("projects/repo");
        let subdir = project.join("src/nested");
        let app_data = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&subdir).unwrap();
        std::fs::create_dir_all(app_data.join("annotations")).unwrap();
        std::fs::create_dir_all(app_data.join("presence")).unwrap();
        std::fs::create_dir_all(app_data.join("conversations")).unwrap();

        let db_path = app_data.join("conversation_summaries.db");
        let conn = create_test_summaries_db(&db_path);

        // Newer $HOME conversation must NOT hijack a repo subdirectory
        insert_summary_row(
            &conn,
            "home-newest",
            "Home General Chat",
            &[&home],
            "",
            0,
            0,
            "2026-12-02 10:00:00+00:00",
            "2026-12-02 09:59:00+00:00",
        );

        // Archived conversation in exact project dir -> skipped
        insert_summary_row(
            &conn,
            "proj-archived",
            "Archived Repo Chat",
            &[&project],
            "",
            0,
            0,
            "2026-12-02 09:30:00+00:00",
            "2026-12-02 09:30:00+00:00",
        );
        std::fs::write(
            app_data.join("annotations/proj-archived.pbtxt"),
            "title:\"Archived Repo Chat\" archived: true\n",
        )
        .unwrap();

        // Subagent conversation -> skipped
        insert_summary_row(
            &conn,
            "proj-subagent",
            "Subagent",
            &[&project],
            "proj-target",
            1,
            0,
            "2026-12-02 09:45:00+00:00",
            "0001-01-01 00:00:00+00:00",
        );

        // Killed conversation -> skipped
        insert_summary_row(
            &conn,
            "proj-killed",
            "Killed",
            &[&project],
            "",
            0,
            1,
            "2026-12-02 09:40:00+00:00",
            "2026-12-02 09:40:00+00:00",
        );

        // Eligible project conversation
        insert_summary_row(
            &conn,
            "proj-target",
            "Fix CLI Switch",
            &[&project],
            "",
            0,
            0,
            "2026-12-01 08:00:00+00:00",
            "2026-12-01 08:00:00+00:00",
        );

        // Unlocked subdir match resolves to enclosing project conversation, NOT home-newest
        let resolved = resolve_workspace_conversation(&subdir, &app_data, Some(&home)).unwrap();
        assert_eq!(resolved.0, "proj-target");
        assert_eq!(resolved.1.as_deref(), Some("Fix CLI Switch"));

        // Running directly in $HOME still resolves home-newest
        let home_resolved = resolve_workspace_conversation(&home, &app_data, Some(&home)).unwrap();
        assert_eq!(home_resolved.0, "home-newest");

        // history.jsonl newer timestamp picks newer eligible conversation in same workspace
        insert_summary_row(
            &conn,
            "proj-older-db",
            "Updated via History",
            &[&project],
            "",
            0,
            0,
            "2026-11-30 08:00:00+00:00",
            "2026-11-30 08:00:00+00:00",
        );
        let history_entry = serde_json::json!({
            "display": "hello",
            "timestamp": 1_900_000_000_000_i64,
            "workspace": project,
            "conversationId": "proj-older-db"
        });
        std::fs::write(
            app_data.join("history.jsonl"),
            format!("{}\n", history_entry),
        )
        .unwrap();

        let after_history =
            resolve_workspace_conversation(&project, &app_data, Some(&home)).unwrap();
        assert_eq!(after_history.0, "proj-older-db");

        // Locked conversation via presence/*.lock is skipped in favor of next unlocked one
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let lock_path = app_data.join("presence/proj-older-db.lock");
            let lock_file = std::fs::File::create(&lock_path).unwrap();
            let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            assert_eq!(rc, 0);

            let unlocked =
                resolve_workspace_conversation(&project, &app_data, Some(&home)).unwrap();
            assert_eq!(unlocked.0, "proj-target");
        }
    }

    #[test]
    fn test_resolve_workspace_conversation_missing_db_falls_back_cleanly() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let project = home.join("repo");
        let app_data = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&app_data).unwrap();

        assert_eq!(
            resolve_workspace_conversation(&project, &app_data, Some(&home)),
            None
        );

        let plan = AgyLaunchPlan {
            executable: AgyExecutable {
                path: PathBuf::from("/usr/local/bin/agy"),
                source: AgyExecutableSource::Path,
            },
            target: AgyResumeTarget::FallbackContinue,
            passthrough_args: vec!["--effort".to_string(), "high".to_string()],
            working_dir: Some(project),
            proxy_env: AgyProxyEnvMode::Inherit,
        };
        assert_eq!(plan.cli_args(), vec!["--continue", "--effort", "high"]);
    }

    #[test]
    fn test_round_robin_queue_deprioritizes_active_and_promotes_reset_ready() {
        let now = 1_700_000_000i64;
        let past_reset = chrono::DateTime::from_timestamp(now - 60, 0)
            .unwrap()
            .to_rfc3339();
        let future_reset = chrono::DateTime::from_timestamp(now + 3600, 0)
            .unwrap()
            .to_rfc3339();

        let s_active = make_test_summary("acc-active", "active@test.com", false, false);
        let s_depleted = make_test_summary("acc-dep", "depleted@test.com", false, false);
        let s_reset_ready = make_test_summary("acc-reset", "reset@test.com", false, false);

        let mut acc_active = make_test_account("acc-active", "active@test.com");
        let mut q_active = crate::models::QuotaData::new();
        q_active.add_model(crate::models::quota::ModelQuota {
            name: "gemini-3.8-flash".to_string(),
            percentage: 80,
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
        });
        acc_active.quota = Some(q_active);

        let mut acc_depleted = make_test_account("acc-dep", "depleted@test.com");
        let mut q_dep = crate::models::QuotaData::new();
        q_dep.add_model(crate::models::quota::ModelQuota {
            name: "gemini-3.8-flash".to_string(),
            percentage: 0,
            reset_time: future_reset,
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
        acc_depleted.quota = Some(q_dep);

        let mut acc_reset_ready = make_test_account("acc-reset", "reset@test.com");
        let mut q_reset = crate::models::QuotaData::new();
        q_reset.add_model(crate::models::quota::ModelQuota {
            name: "gemini-3.8-flash".to_string(),
            percentage: 0,
            reset_time: past_reset,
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
        acc_reset_ready.quota = Some(q_reset);

        let mut map = HashMap::new();
        map.insert("acc-active".to_string(), acc_active);
        map.insert("acc-dep".to_string(), acc_depleted);
        map.insert("acc-reset".to_string(), acc_reset_ready);

        // Even though acc-active looks Fresh locally and acc-dep comes before acc-reset in index order,
        // ResetReady must lead, followed by Depleted, with acc-active demoted to final fallback.
        let ordered = vec![s_depleted, s_reset_ready, s_active];
        let queue = build_round_robin_candidate_queue(ordered, &map, Some("acc-active"), now);
        let ids: Vec<(&str, CandidateTier, bool)> = queue
            .iter()
            .map(|(s, tier, is_cur)| (s.id.as_str(), *tier, *is_cur))
            .collect();

        assert_eq!(
            ids,
            vec![
                ("acc-reset", CandidateTier::ResetReady, false),
                ("acc-dep", CandidateTier::Depleted, false),
                ("acc-active", CandidateTier::Fresh, true),
            ]
        );
    }

    #[tokio::test]
    async fn test_try_switch_via_local_api_at_handles_slow_200_auth_headless_and_remote_errors() {
        use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct MockState {
            mode: Arc<Mutex<(&'static str, Option<String>)>>,
        }

        async fn handler(
            State(state): State<MockState>,
            headers: axum::http::HeaderMap,
        ) -> (StatusCode, Json<serde_json::Value>) {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let mode = {
                let mut guard = state.mode.lock().unwrap();
                guard.1 = auth;
                guard.0
            };

            match mode {
                "slow_ok" => {
                    tokio::time::sleep(Duration::from_millis(1700)).await;
                    (StatusCode::OK, Json(serde_json::json!({})))
                }
                "headless_500" => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": "Switching to the agy CLI is not supported in headless mode (no host keyring access)."
                    })),
                ),
                "conflict_409" => (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({
                        "error": "Another switch operation is already in progress"
                    })),
                ),
                "unauth_401" => (
                    StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({"error": "unauthorized"})),
                ),
                _ => (StatusCode::OK, Json(serde_json::json!({}))),
            }
        }

        let state = MockState {
            mode: Arc::new(Mutex::new(("slow_ok", None))),
        };
        let app = Router::new()
            .route("/api/accounts/switch", post(handler))
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base_url = format!("http://{}", addr);

        // 1. Slow >1.5s switch succeeds and forwards admin secret
        let outcome =
            try_switch_via_local_api_at(&base_url, Some("admin-pw"), "acc-1", "agy").await;
        assert_eq!(outcome, LocalApiSwitchOutcome::Switched);
        assert_eq!(
            state.mode.lock().unwrap().1.as_deref(),
            Some("Bearer admin-pw")
        );

        // 2. Headless 500 falls back to local CliIntegration
        state.mode.lock().unwrap().0 = "headless_500";
        let outcome = try_switch_via_local_api_at(&base_url, None, "acc-1", "agy").await;
        assert_eq!(outcome, LocalApiSwitchOutcome::FallbackLocal);

        // 3. 401 unauthorized falls back to local CliIntegration
        state.mode.lock().unwrap().0 = "unauth_401";
        let outcome = try_switch_via_local_api_at(&base_url, None, "acc-1", "agy").await;
        assert_eq!(outcome, LocalApiSwitchOutcome::FallbackLocal);

        // 4. 409 conflict surfaces RemoteError instead of double-switching
        state.mode.lock().unwrap().0 = "conflict_409";
        let outcome = try_switch_via_local_api_at(&base_url, None, "acc-1", "agy").await;
        assert_eq!(
            outcome,
            LocalApiSwitchOutcome::RemoteError(
                "Another switch operation is already in progress".to_string()
            )
        );

        server.abort();
    }

    #[test]
    fn test_cli_account_status_badge_and_ineligibility_classification() {
        let now = 1_700_000_000i64;
        let summary = make_test_summary("id-1", "u@test.com", false, false);
        let mut acc = make_test_account("id-1", "u@test.com");

        assert_eq!(describe_cli_account_ineligibility(&acc, now), None);
        let badge_normal = format_cli_account_status_badge(&summary, Some(&acc), now);
        assert!(badge_normal.contains("正常") && badge_normal.contains("Normal"));

        acc.validation_blocked = true;
        acc.validation_blocked_until = Some(now + 600);
        assert_eq!(
            describe_cli_account_ineligibility(&acc, now),
            Some("需验证 / Verify Required")
        );
        let badge_verify = format_cli_account_status_badge(&summary, Some(&acc), now);
        assert!(badge_verify.contains("需验证") && badge_verify.contains("Verify Required"));

        acc.validation_blocked = false;
        acc.validation_blocked_until = None;
        acc.token.granted_scope =
            Some("openid https://www.googleapis.com/auth/cloud-platform".to_string());
        assert_eq!(
            describe_cli_account_ineligibility(&acc, now),
            Some("需重新授权 / Re-auth Required")
        );
        let badge_reauth = format_cli_account_status_badge(&summary, Some(&acc), now);
        assert!(badge_reauth.contains("需重新授权") && badge_reauth.contains("Re-auth Required"));
        acc.token.granted_scope = None;
        assert_eq!(describe_cli_account_ineligibility(&acc, now), None);

        let mut q_forb = crate::models::QuotaData::new();
        q_forb.is_forbidden = true;
        acc.quota = Some(q_forb);
        assert_eq!(
            describe_cli_account_ineligibility(&acc, now),
            Some("403受限 / 403 Forbidden")
        );
        let badge_forbidden = format_cli_account_status_badge(&summary, Some(&acc), now);
        assert!(badge_forbidden.contains("403受限") && badge_forbidden.contains("403 Forbidden"));

        acc.banned = true;
        assert_eq!(
            describe_cli_account_ineligibility(&acc, now),
            Some("已封禁 / Banned")
        );
        let badge_banned = format_cli_account_status_badge(&summary, Some(&acc), now);
        assert!(badge_banned.contains("已封禁") && badge_banned.contains("Banned"));
    }

    #[cfg(unix)]
    #[test]
    fn test_terminate_stopped_pids_escalates_sigkill_and_releases_flock() {
        use std::os::unix::process::CommandExt;

        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("stopped-session.lock");
        let c_lock_path =
            std::ffi::CString::new(lock_path.to_string_lossy().as_bytes().to_vec()).unwrap();

        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg("trap '' TERM; kill -STOP $$; exec sleep 30");
        unsafe {
            cmd.pre_exec(move || {
                let fd = libc::open(c_lock_path.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600);
                if fd < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = cmd.spawn().unwrap();
        let pid = sysinfo::Pid::from_u32(child.id());

        let ready_deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut observed_stopped_locked = false;
        while std::time::Instant::now() < ready_deadline {
            let mut probe = sysinfo::System::new();
            probe.refresh_processes_specifics(
                sysinfo::ProcessesToUpdate::Some(&[pid]),
                sysinfo::ProcessRefreshKind::new(),
            );
            let is_stopped = probe
                .process(pid)
                .is_some_and(|p| p.status() == sysinfo::ProcessStatus::Stop);
            if is_stopped && is_presence_lock_held(&lock_path) {
                observed_stopped_locked = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        if !observed_stopped_locked {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child process did not enter stopped+locked state within 3s");
        }

        terminate_stopped_pids(&[pid]);
        assert!(
            !is_presence_lock_held(&lock_path),
            "SIGKILL escalation must release flock immediately even before parent wait()"
        );

        let _ = child.wait();
    }

    #[test]
    fn test_history_jsonl_does_not_poison_authoritative_db_workspace_uris() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let project = home.join("projects/repo");
        let app_data = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&app_data).unwrap();

        let db_path = app_data.join("conversation_summaries.db");
        let conn = create_test_summaries_db(&db_path);

        insert_summary_row(
            &conn,
            "home-chat",
            "Home General Chat",
            &[&home],
            "",
            0,
            0,
            "2026-12-01 15:02:05+00:00",
            "2026-12-01 14:35:36+00:00",
        );
        insert_summary_row(
            &conn,
            "repo-chat",
            "Repo Task",
            &[&project],
            "",
            0,
            0,
            "2026-12-01 13:12:54+00:00",
            "0001-01-01 00:00:00+00:00",
        );

        // Simulate a hijacked prompt logged under project CWD while using home-chat.
        let history_entry = serde_json::json!({
            "display": "/usage",
            "timestamp": 1_900_000_000_000_i64,
            "workspace": project,
            "conversationId": "home-chat"
        });
        std::fs::write(
            app_data.join("history.jsonl"),
            format!("{}\n", history_entry),
        )
        .unwrap();

        let resolved = resolve_workspace_conversation(&project, &app_data, Some(&home)).unwrap();
        assert_eq!(resolved.0, "repo-chat");
        assert_eq!(resolved.1.as_deref(), Some("Repo Task"));
    }

    #[test]
    fn test_parse_switch_args_proxy_reuse_and_conflict_validation() {
        let parsed = parse_switch_args(&[
            "-c".to_string(),
            "--reuse".to_string(),
            "--proxy=socks5://10.0.0.1:1080".to_string(),
            "--strict-proxy".to_string(),
        ])
        .unwrap();
        assert_eq!(
            parsed,
            SwitchCliAction::Run(SwitchCliOptions {
                query: None,
                target_ide: "agy",
                auto_continue: true,
                explicit_conversation_id: None,
                strategy: Some(SwitchOrderStrategy::Reuse),
                proxy_override: Some("socks5://10.0.0.1:1080".to_string()),
                no_proxy: false,
                strict_proxy: true,
                passthrough_agy_args: Vec::new(),
            })
        );

        let via_strategy = parse_switch_args(&[
            "-c".to_string(),
            "--strategy=reuse".to_string(),
            "--no-proxy".to_string(),
        ])
        .unwrap();
        assert_eq!(
            via_strategy,
            SwitchCliAction::Run(SwitchCliOptions {
                query: None,
                target_ide: "agy",
                auto_continue: true,
                explicit_conversation_id: None,
                strategy: Some(SwitchOrderStrategy::Reuse),
                proxy_override: None,
                no_proxy: true,
                strict_proxy: false,
                passthrough_agy_args: Vec::new(),
            })
        );

        let conflict_strict = parse_switch_args(&[
            "-c".to_string(),
            "--no-proxy".to_string(),
            "--strict-proxy".to_string(),
        ])
        .unwrap_err();
        assert!(conflict_strict.contains("--no-proxy"));

        let conflict_proxy = parse_switch_args(&[
            "-c".to_string(),
            "--no-proxy".to_string(),
            "--proxy".to_string(),
            "http://127.0.0.1:8080".to_string(),
        ])
        .unwrap_err();
        assert!(conflict_proxy.contains("--no-proxy"));

        let missing_launch =
            parse_switch_args(&["--proxy".to_string(), "http://127.0.0.1:8080".to_string()])
                .unwrap_err();
        assert!(missing_launch.contains("--continue"));
    }

    #[test]
    fn test_reuse_strategy_keeps_reset_ready_ahead_of_later_fresh_accounts() {
        let now = 1_700_000_000i64;
        let past_reset = chrono::DateTime::from_timestamp(now - 60, 0)
            .unwrap()
            .to_rfc3339();
        let future_reset = chrono::DateTime::from_timestamp(now + 3600, 0)
            .unwrap()
            .to_rfc3339();

        let s1 = make_test_summary("acc-1", "a1@test.com", false, false);
        let s2 = make_test_summary("acc-2", "a2@test.com", false, false);
        let s3 = make_test_summary("acc-3", "a3@test.com", false, false);

        let make_with_quota = |id: &str, email: &str, pct: i32, reset: &str| {
            let mut acc = make_test_account(id, email);
            let mut q = crate::models::QuotaData::new();
            q.add_model(crate::models::quota::ModelQuota {
                name: "gemini-3.8-flash".to_string(),
                percentage: pct,
                reset_time: reset.to_string(),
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
            acc.quota = Some(q);
            acc
        };

        let mut map = HashMap::new();
        map.insert(
            "acc-1".to_string(),
            make_with_quota("acc-1", "a1@test.com", 0, &past_reset),
        );
        map.insert(
            "acc-2".to_string(),
            make_with_quota("acc-2", "a2@test.com", 50, &future_reset),
        );
        map.insert(
            "acc-3".to_string(),
            make_with_quota("acc-3", "a3@test.com", 100, &future_reset),
        );

        let index = crate::models::AccountIndex {
            version: "1".to_string(),
            accounts: vec![s1, s2, s3],
            current_account_id: Some("acc-2".to_string()),
            current_target_ide: Some("agy".to_string()),
            current_classic_account_id: None,
            current_ide_account_id: None,
            current_agy_account_id: Some("acc-2".to_string()),
            current_acp_account_id: None,
        };

        let reuse_ordered = ordered_candidates_for_strategy(
            &index,
            "agy",
            Some("a2@test.com"),
            SwitchOrderStrategy::Reuse,
        );
        let reuse_queue = build_candidate_queue_with_strategy(
            reuse_ordered,
            &map,
            Some("acc-2"),
            now,
            SwitchOrderStrategy::Reuse,
        );
        let reuse_ids: Vec<&str> = reuse_queue.iter().map(|(s, _, _)| s.id.as_str()).collect();
        assert_eq!(reuse_ids, vec!["acc-1", "acc-3", "acc-2"]);

        let rr_ordered = ordered_candidates_for_strategy(
            &index,
            "agy",
            Some("a2@test.com"),
            SwitchOrderStrategy::RoundRobin,
        );
        let rr_queue = build_candidate_queue_with_strategy(
            rr_ordered,
            &map,
            Some("acc-2"),
            now,
            SwitchOrderStrategy::RoundRobin,
        );
        let rr_ids: Vec<&str> = rr_queue.iter().map(|(s, _, _)| s.id.as_str()).collect();
        assert_eq!(rr_ids, vec!["acc-3", "acc-1", "acc-2"]);
    }

    #[test]
    fn test_prepare_agy_command_injects_proxy_env_and_merges_localhost_no_proxy() {
        let plan = AgyLaunchPlan {
            executable: AgyExecutable {
                path: PathBuf::from("/usr/local/bin/agy"),
                source: AgyExecutableSource::Path,
            },
            target: AgyResumeTarget::FreshWorkspaceSession { locked_count: 0 },
            passthrough_args: vec!["--effort".to_string(), "high".to_string()],
            working_dir: None,
            proxy_env: AgyProxyEnvMode::Inject(crate::proxy::proxy_pool::ResolvedOutboundProxy {
                url: "http://alice:s3cr3t@10.0.0.10:8080".to_string(),
                redacted_url: "http://10.0.0.10:8080/".to_string(),
                label: "bound: US-ISP-1 (p1)".to_string(),
            }),
        };

        let cmd = prepare_agy_command_with_no_proxy(
            &plan,
            Some(OsStr::new("corp.internal, LOCALHOST, 10.0.0.0/8")),
        );
        let envs: HashMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                v.map(|val| {
                    (
                        k.to_string_lossy().to_string(),
                        val.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();

        for key in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            assert_eq!(
                envs.get(key).map(String::as_str),
                Some("http://alice:s3cr3t@10.0.0.10:8080"),
                "missing or wrong value for {}",
                key
            );
        }

        let no_proxy = envs.get("NO_PROXY").unwrap();
        assert_eq!(envs.get("no_proxy"), Some(no_proxy));
        assert!(no_proxy.contains("corp.internal"));
        assert!(no_proxy.contains("10.0.0.0/8"));
        assert!(no_proxy.contains("127.0.0.1"));
        assert!(no_proxy.contains("::1"));
        // Preserves case-insensitive localhost without duplicating it
        assert_eq!(
            no_proxy
                .split(',')
                .filter(|item| item.eq_ignore_ascii_case("localhost"))
                .count(),
            1
        );
    }

    #[test]
    fn test_workspace_resolution_starts_fresh_when_all_locked_or_other_repos_only() {
        let dir = TempDir::new().unwrap();
        let home = dir.path().join("home");
        let repo_a = home.join("projects/repo_a");
        let repo_b = home.join("projects/repo_b");
        let app_data = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();
        std::fs::create_dir_all(app_data.join("presence")).unwrap();

        // 1. Index unavailable / empty -> falls back to FallbackContinue (--continue)
        assert_eq!(
            resolve_workspace_conversation_state(&repo_b, &app_data, Some(&home)),
            WorkspaceConversationResolution::IndexUnavailable
        );

        let db_path = app_data.join("conversation_summaries.db");
        let conn = create_test_summaries_db(&db_path);
        insert_summary_row(
            &conn,
            "repo-a-chat",
            "Repo A Chat",
            &[&repo_a],
            "",
            0,
            0,
            "2026-12-06 10:00:00+00:00",
            "2026-12-06 10:00:00+00:00",
        );

        // 2. Populated index with no match for repo_b -> FreshWorkspaceSession (no --continue bleed)
        let repo_b_res = resolve_workspace_conversation_state(&repo_b, &app_data, Some(&home));
        assert_eq!(
            repo_b_res,
            WorkspaceConversationResolution::NoWorkspaceMatchInPopulatedIndex { indexed_count: 1 }
        );
        let fresh_plan = AgyLaunchPlan {
            executable: AgyExecutable {
                path: PathBuf::from("/usr/local/bin/agy"),
                source: AgyExecutableSource::Path,
            },
            target: AgyResumeTarget::FreshWorkspaceSession { locked_count: 0 },
            passthrough_args: vec!["--effort".to_string(), "high".to_string()],
            working_dir: Some(repo_b),
            proxy_env: AgyProxyEnvMode::Inherit,
        };
        assert_eq!(fresh_plan.cli_args(), vec!["--effort", "high"]);

        // 3. Locked matching conversation for repo_a -> AllWorkspaceMatchesLocked -> FreshWorkspaceSession
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let lock_path = app_data.join("presence/repo-a-chat.lock");
            let lock_file = std::fs::File::create(&lock_path).unwrap();
            let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            assert_eq!(rc, 0);

            let locked_res = resolve_workspace_conversation_state(&repo_a, &app_data, Some(&home));
            assert_eq!(
                locked_res,
                WorkspaceConversationResolution::AllWorkspaceMatchesLocked { locked_count: 1 }
            );
        }
    }

    #[test]
    fn test_prepare_agy_command_no_proxy_strips_inherited_proxy_env_vars() {
        static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

        struct EnvRestoreGuard {
            saved: Vec<(&'static str, Option<OsString>)>,
        }

        impl Drop for EnvRestoreGuard {
            fn drop(&mut self) {
                for (key, val) in self.saved.drain(..) {
                    match val {
                        Some(v) => std::env::set_var(key, v),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }

        let _lock = ENV_MUTEX.lock().unwrap_or_else(|p| p.into_inner());
        let keys: Vec<&'static str> = OUTBOUND_PROXY_ENV_KEYS
            .iter()
            .copied()
            .chain(std::iter::once("AGY_TEST_KEEP_VAR"))
            .collect();
        let saved = keys
            .iter()
            .map(|&k| (k, std::env::var_os(k)))
            .collect::<Vec<_>>();
        let _restore = EnvRestoreGuard { saved };

        for key in OUTBOUND_PROXY_ENV_KEYS {
            std::env::set_var(key, "http://inherited-proxy.example:8888");
        }
        std::env::set_var("AGY_TEST_KEEP_VAR", "preserved_value");

        let SwitchCliAction::Run(opts) =
            parse_switch_args(&["-c".to_string(), "--no-proxy".to_string()]).unwrap()
        else {
            panic!("expected Run action");
        };
        let outbound =
            resolve_cli_launch_proxy_with_env("acc-1", &opts, None, false, None).unwrap();
        let mode = resolve_agy_proxy_env_mode(&opts, outbound);
        assert_eq!(mode, AgyProxyEnvMode::DirectStripInherited);

        let dir = TempDir::new().unwrap();
        #[cfg(unix)]
        let probe_path = {
            let p = dir.path().join("probe.sh");
            make_executable(
                &p,
                "#!/bin/sh\nprintf 'HTTPS=%s|https=%s|HTTP=%s|http=%s|ALL=%s|all=%s|KEEP=%s' \"${HTTPS_PROXY-}\" \"${https_proxy-}\" \"${HTTP_PROXY-}\" \"${http_proxy-}\" \"${ALL_PROXY-}\" \"${all_proxy-}\" \"${AGY_TEST_KEEP_VAR-}\"\n",
            );
            p
        };
        #[cfg(windows)]
        let probe_path = {
            let p = dir.path().join("probe.cmd");
            make_executable(
                &p,
                "@echo off\r\necho HTTPS=%HTTPS_PROXY%^|HTTP=%HTTP_PROXY%^|ALL=%ALL_PROXY%^|KEEP=%AGY_TEST_KEEP_VAR%\r\n",
            );
            p
        };

        let plan_strip = AgyLaunchPlan {
            executable: AgyExecutable {
                path: probe_path.clone(),
                source: AgyExecutableSource::EnvOverride,
            },
            target: AgyResumeTarget::FreshWorkspaceSession { locked_count: 0 },
            passthrough_args: Vec::new(),
            working_dir: None,
            proxy_env: mode,
        };

        let mut cmd_strip = prepare_agy_command(&plan_strip);
        let env_overrides: Vec<(String, Option<String>)> = cmd_strip
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().to_string(),
                    v.map(|val| val.to_string_lossy().to_string()),
                )
            })
            .collect();

        #[cfg(unix)]
        for key in OUTBOUND_PROXY_ENV_KEYS {
            assert!(
                env_overrides.iter().any(|(k, v)| k == key && v.is_none()),
                "expected explicit env_remove for {}",
                key
            );
        }
        #[cfg(windows)]
        for key in ["HTTPS_PROXY", "HTTP_PROXY", "ALL_PROXY"] {
            assert!(
                env_overrides
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case(key) && v.is_none()),
                "expected explicit env_remove for {}",
                key
            );
        }

        let out_strip = cmd_strip.output().unwrap();
        assert!(out_strip.status.success());
        let stdout_strip = String::from_utf8_lossy(&out_strip.stdout);
        assert!(
            !stdout_strip.contains("inherited-proxy.example"),
            "child process retained inherited proxy var: {}",
            stdout_strip
        );
        #[cfg(unix)]
        assert_eq!(
            stdout_strip,
            "HTTPS=|https=|HTTP=|http=|ALL=|all=|KEEP=preserved_value"
        );
        #[cfg(windows)]
        assert_eq!(
            stdout_strip.trim(),
            "HTTPS=|HTTP=|ALL=|KEEP=preserved_value"
        );

        // Control assertion: without --no-proxy (Inherit mode), the child does see the seeded proxy env vars
        let plan_inherit = AgyLaunchPlan {
            executable: AgyExecutable {
                path: probe_path,
                source: AgyExecutableSource::EnvOverride,
            },
            target: AgyResumeTarget::FreshWorkspaceSession { locked_count: 0 },
            passthrough_args: Vec::new(),
            working_dir: None,
            proxy_env: AgyProxyEnvMode::Inherit,
        };
        let out_inherit = prepare_agy_command(&plan_inherit).output().unwrap();
        assert!(out_inherit.status.success());
        let stdout_inherit = String::from_utf8_lossy(&out_inherit.stdout);
        assert!(stdout_inherit.contains("inherited-proxy.example"));
    }
}
