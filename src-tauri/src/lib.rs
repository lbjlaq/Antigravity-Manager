pub mod commands;
pub mod constants;
pub mod error;
#[cfg(any(target_os = "linux", test))]
pub mod linux_display_guard;
#[cfg(any(target_os = "linux", test))]
mod linux_graphics;
pub mod models;
pub mod modules;
pub mod proxy; // Proxy service module
pub mod utils;

use modules::logger;
use std::sync::Arc;
use tauri::Manager;
use tracing::{error, info, warn};

#[derive(Clone, Copy)]
struct AppRuntimeFlags {
    tray_enabled: bool,
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn is_wayland_session() -> bool {
    std::env::var("WAYLAND_DISPLAY")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
        || std::env::var("XDG_SESSION_TYPE")
            .map(|v| v.eq_ignore_ascii_case("wayland"))
            .unwrap_or(false)
}

fn should_enable_tray() -> bool {
    if env_flag_enabled("ANTIGRAVITY_DISABLE_TRAY") {
        info!("Tray disabled by ANTIGRAVITY_DISABLE_TRAY");
        return false;
    }

    #[cfg(target_os = "linux")]
    {
        if is_wayland_session() && !env_flag_enabled("ANTIGRAVITY_FORCE_TRAY") {
            // 智能自适应检测：检查系统中是否存在有效的 AppIndicator / StatusNotifier 动态链接库
            let has_appindicator = [
                "/usr/lib/x86_64-linux-gnu/libayatana-appindicator3.so.1",
                "/usr/lib/x86_64-linux-gnu/libappindicator3.so.1",
                "/usr/lib64/libayatana-appindicator3.so.1",
                "/usr/lib64/libappindicator3.so.1",
                "/usr/lib/libayatana-appindicator3.so.1",
                "/usr/lib/libappindicator3.so.1",
            ]
            .iter()
            .any(|path| std::path::Path::new(path).exists());

            if has_appindicator {
                info!("Linux Wayland session detected with valid AppIndicator libraries. Enabling tray automatically.");
                return true;
            }

            warn!(
                "Linux Wayland session detected without AppIndicator libraries; disabling tray by default to avoid GTK crashes. Install libayatana-appindicator3 or set ANTIGRAVITY_FORCE_TRAY=1 to force-enable."
            );
            return false;
        }
    }

    true
}

/// Login-item launches or shortcut flags pass `--minimized`, `--silent`, `--hidden`, or `-s`.
/// Quiet startup applies only to that launch.
fn apply_login_launch_policy(app: &tauri::App) {
    let launched_by_login = std::env::args().any(|arg| {
        let lower = arg.to_lowercase();
        lower == "--minimized"
            || lower == "--silent"
            || lower == "--hidden"
            || lower == "-s"
            || lower == "/minimized"
            || lower.contains("--minimized")
            || lower.contains("--silent")
            || lower.contains("--hidden")
    });
    if !launched_by_login {
        return;
    }

    let config = modules::load_app_config().unwrap_or_default();
    if !config.quiet_autostart {
        info!("Login launch will show the main window because quiet startup is off");
        return;
    }

    let tray_enabled = app
        .try_state::<AppRuntimeFlags>()
        .map(|flags| flags.tray_enabled)
        .unwrap_or(true);
    if !tray_enabled {
        info!("Quiet startup skipped because the tray is unavailable; showing the main window");
        #[cfg(not(target_os = "android"))]
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.show();
        }
        return;
    }

    modules::startup_quiet::arm();
    if config.lightweight_mode {
        info!("Quiet login launch will enter lightweight mode once the event loop is ready");
        modules::startup_quiet::request_lightweight_on_ready();
    } else {
        info!("Quiet login launch will keep the main window hidden in the tray");
        #[cfg(target_os = "macos")]
        {
            let _ = app
                .handle()
                .set_activation_policy(tauri::ActivationPolicy::Accessory);
        }
    }
}

/// Run headless server with optional port, host, and web UI toggles
pub async fn run_headless_server(
    port_override: Option<u16>,
    host_override: Option<String>,
    disable_web_override: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    // If disable_web_override is explicitly true, set ABV_DISABLE_WEB env
    if disable_web_override {
        std::env::set_var("ABV_DISABLE_WEB", "1");
    }

    // Initialize logger
    logger::init_logger();

    // Initialize databases
    if let Err(e) = modules::token_stats::init_db() {
        error!("Failed to initialize token stats database: {}", e);
    }
    if let Err(e) = modules::security_db::init_db() {
        error!("Failed to initialize security database: {}", e);
    }
    if let Err(e) = modules::user_token_db::init_db() {
        error!("Failed to initialize user token database: {}", e);
    }

    info!("Starting in HEADLESS mode...");

    let proxy_state = commands::proxy::ProxyServiceState::new();
    let cf_state = Arc::new(commands::cloudflared::CloudflaredState::new());

    // Load config (only `--host`/`ABV_HOST` and `--port`/`ABV_PORT`/`PORT` stay runtime-only;
    // persistent headless security/hub overrides are synced to disk so WebUI never drifts).
    let mut config = modules::config::load_app_config().unwrap_or_default();
    let disk_port = config.proxy.port;
    let disk_allow_lan = config.proxy.allow_lan_access;
    let mut persist_modified = false;

    let effective_port = port_override.or_else(|| {
        std::env::var("ABV_PORT")
            .or_else(|_| std::env::var("PORT"))
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
    });
    if let Some(port) = effective_port {
        config.proxy.port = port;
    }

    let effective_host = host_override
        .or_else(|| std::env::var("ABV_HOST").ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());

    let has_ephemeral_host = effective_host.is_some();
    if let Some(host) = effective_host {
        let is_loopback = crate::proxy::ProxyConfig::is_loopback_host(&host);
        config.proxy.allow_lan_access = !is_loopback;
        config.proxy.bind_host = Some(host);
    } else {
        // Headless/docker 默认允许 LAN 访问（绑定 0.0.0.0）
        // 若设置 ABV_BIND_LOCAL_ONLY，则仅绑定 127.0.0.1
        let bind_local_only = std::env::var("ABV_BIND_LOCAL_ONLY")
            .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
            .unwrap_or(false);
        config.proxy.bind_host = None;
        let desired_lan = !bind_local_only;
        if config.proxy.allow_lan_access != desired_lan {
            config.proxy.allow_lan_access = desired_lan;
            persist_modified = true;
        }
    }

    // Force auth mode to AllExceptHealth in headless mode if it's Off or Auto
    if matches!(
        config.proxy.auth_mode,
        crate::proxy::ProxyAuthMode::Off | crate::proxy::ProxyAuthMode::Auto
    ) {
        info!("Headless mode: Forcing auth_mode to AllExceptHealth for Web UI security");
        config.proxy.auth_mode = crate::proxy::ProxyAuthMode::AllExceptHealth;
        persist_modified = true;
    }

    // Support API Key override from env
    let env_key = std::env::var("ABV_API_KEY")
        .or_else(|_| std::env::var("API_KEY"))
        .ok();
    if let Some(key) = env_key {
        if !key.trim().is_empty() && config.proxy.api_key != key {
            info!("Using API Key from environment variable");
            config.proxy.api_key = key;
            persist_modified = true;
        }
    }

    // Support Web UI Password override from env
    let env_web_password = std::env::var("ABV_WEB_PASSWORD")
        .or_else(|_| std::env::var("WEB_PASSWORD"))
        .ok();
    if let Some(pwd) = env_web_password {
        if !pwd.trim().is_empty() && config.proxy.admin_password.as_deref() != Some(pwd.as_str()) {
            info!("Using Web UI Password from environment variable");
            config.proxy.admin_password = Some(pwd);
            persist_modified = true;
        }
    }

    // Support Auth Mode override from env
    let env_auth_mode = std::env::var("ABV_AUTH_MODE")
        .or_else(|_| std::env::var("AUTH_MODE"))
        .ok();
    if let Some(mode_str) = env_auth_mode {
        let mode = match mode_str.to_lowercase().as_str() {
            "off" => Some(crate::proxy::ProxyAuthMode::Off),
            "strict" => Some(crate::proxy::ProxyAuthMode::Strict),
            "all_except_health" => Some(crate::proxy::ProxyAuthMode::AllExceptHealth),
            "auto" => Some(crate::proxy::ProxyAuthMode::Auto),
            _ => {
                warn!("Invalid AUTH_MODE: {}, ignoring", mode_str);
                None
            }
        };
        if let Some(m) = mode {
            if std::mem::discriminant(&config.proxy.auth_mode) != std::mem::discriminant(&m) {
                info!("Using Auth Mode from environment variable: {:?}", m);
                config.proxy.auth_mode = m;
                persist_modified = true;
            }
        }
    }

    // Support Hub fingerprint overrides from env
    let env_hub_version = std::env::var("ABV_HUB_VERSION")
        .or_else(|_| std::env::var("HUB_VERSION"))
        .ok();
    let env_hub_cl = std::env::var("ABV_HUB_CL")
        .or_else(|_| std::env::var("HUB_CL"))
        .ok();
    let env_hub_platform = std::env::var("ABV_HUB_PLATFORM")
        .or_else(|_| std::env::var("HUB_PLATFORM"))
        .ok();
    if crate::modules::hub_version::apply_hub_env_overrides(
        &mut config.proxy,
        env_hub_version.as_deref(),
        env_hub_cl.as_deref(),
        env_hub_platform.as_deref(),
    ) {
        info!("Using Hub fingerprint configuration from environment variables");
        persist_modified = true;
    }

    if persist_modified {
        let mut disk_config = config.clone();
        if effective_port.is_some() {
            disk_config.proxy.port = disk_port;
        }
        if has_ephemeral_host {
            disk_config.proxy.allow_lan_access = disk_allow_lan;
        }
        if let Err(e) = modules::config::save_app_config(&disk_config) {
            warn!("Failed to save headless config overrides: {}", e);
        }
    }

    let is_web_disabled = std::env::var("ABV_DISABLE_WEB")
        .map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false);

    let display_host = match config.proxy.get_bind_address() {
        "0.0.0.0" | "::" | "[::]" => "127.0.0.1".to_string(),
        h if h.contains(':') && !h.starts_with('[') => format!("[{}]", h),
        h => h.to_string(),
    };

    info!("--------------------------------------------------");
    info!("🚀 Headless mode proxy service starting...");
    info!(
        "📍 Listen: {}:{}",
        config.proxy.get_bind_address(),
        config.proxy.port
    );
    info!(
        "🔑 Current API Key: {}",
        credential_state(&config.proxy.api_key)
    );
    if is_web_disabled {
        info!("🌐 Web UI: Disabled (--no-web pure proxy mode)");
    } else {
        if let Some(ref pwd) = config.proxy.admin_password {
            info!("🔐 Web UI Password: {}", credential_state(pwd));
        } else {
            info!("🔐 Web UI Password: (Same as API Key)");
        }
        info!(
            "💡 Tips: Access Web UI at http://{}:{}",
            display_host, config.proxy.port
        );
    }
    info!(
        "🤖 API Endpoints: http://{}:{}/v1",
        display_host, config.proxy.port
    );
    info!("--------------------------------------------------");

    crate::modules::hub_version::update_hub_fingerprint(
        config.proxy.hub_version.as_deref(),
        config.proxy.hub_cl.as_deref(),
        config.proxy.hub_platform.as_deref(),
    );

    // Start proxy service
    if let Err(e) = commands::proxy::internal_start_proxy_service(
        config.proxy,
        &proxy_state,
        crate::modules::integration::SystemManager::Headless,
        cf_state.clone(),
    )
    .await
    {
        error!("Failed to start proxy service in headless mode: {}", e);
        return Err(e.into());
    }

    info!("Headless proxy service is running.");

    // Start smart scheduler for 7-day weekly reset warmup
    modules::scheduler::start_scheduler(None, proxy_state.clone());
    info!("Smart scheduler (7-Day Weekly Reset Warmup) started in headless mode.");

    // Start background auto-refresh scheduler for periodic quota maintenance in headless mode (Fixes #3958)
    modules::auto_refresh::start_auto_refresh(None, proxy_state.clone());
    info!("Background auto-refresh scheduler started in headless mode.");

    // 账号在 internal_start_proxy_service 中已完成加载，异步刷新一次全量配额
    modules::startup_refresh::spawn_startup_quota_refresh(None, proxy_state.clone());

    // Wait for Ctrl-C / SIGTERM for clean Docker & systemd shutdown
    let signal_name = wait_for_shutdown_signal().await;
    info!(
        "Headless mode received {}, shutting down proxy service cleanly...",
        signal_name
    );
    commands::proxy::shutdown_headless_service(&proxy_state).await;
    info!("Headless mode shutdown complete");
    Ok(())
}

async fn wait_for_shutdown_signal() -> &'static str {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => "SIGINT",
                    _ = sigterm.recv() => "SIGTERM",
                }
            }
            Err(err) => {
                warn!(
                    "Failed to install SIGTERM handler ({}); falling back to SIGINT only",
                    err
                );
                let _ = tokio::signal::ctrl_c().await;
                "SIGINT"
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "SIGINT"
    }
}

fn credential_state(value: &str) -> &'static str {
    if value.trim().is_empty() {
        "not set"
    } else {
        "set"
    }
}

#[cfg(target_os = "linux")]
fn nvidia_proprietary_loaded() -> bool {
    std::path::Path::new("/dev/nvidia0").exists()
        || std::path::Path::new("/proc/driver/nvidia/version").exists()
        || std::path::Path::new("/sys/module/nvidia").exists()
}

#[cfg(target_os = "linux")]
fn configure_linux_graphics() {
    // 确保 GLib 在未设置 G_MESSAGES_DEBUG 时不过滤底层 Gdk/Gtk 的 debug 日志
    if std::env::var("G_MESSAGES_DEBUG").is_err() {
        std::env::set_var("G_MESSAGES_DEBUG", "Gdk,Gtk");
    }

    linux_display_guard::init_display_guard();

    use linux_graphics::{
        desktop_is_gnome, desktop_is_kde, desktop_is_wlroots_family, is_remote_virtual_desktop,
        should_disable_webkit_dmabuf, should_enable_software_compositing, should_force_x11_backend,
    };

    let is_wayland = is_wayland_session();
    let has_x11_display = std::env::var("DISPLAY")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_else(|_| std::env::var("XDG_SESSION_DESKTOP").unwrap_or_default());
    let force_wayland = env_flag_enabled("ANTIGRAVITY_FORCE_WAYLAND");
    let force_x11 = env_flag_enabled("ANTIGRAVITY_FORCE_X11");
    let gdk_already_set = std::env::var("GDK_BACKEND").is_ok();

    if should_force_x11_backend(
        gdk_already_set,
        force_x11,
        force_wayland,
        is_wayland,
        has_x11_display,
        &desktop,
    ) {
        // Force X11 backend under GNOME/legacy Wayland to avoid a GTK shm crash.
        std::env::set_var("GDK_BACKEND", "x11");
        warn!(
            "Forcing GDK_BACKEND=x11 for stability on Wayland. Set ANTIGRAVITY_FORCE_WAYLAND=1 to keep Wayland backend."
        );
    } else if is_wayland
        && !gdk_already_set
        && (desktop_is_wlroots_family(&desktop)
            || desktop_is_kde(&desktop)
            || desktop_is_gnome(&desktop))
    {
        info!(
            "Keeping native Wayland GDK backend on {} (avoiding Xwayland WebKitGTK frame freeze).",
            desktop
        );
    }

    let webkit_already_set = std::env::var("WEBKIT_DISABLE_DMABUF_RENDERER").is_ok();
    if should_disable_webkit_dmabuf(
        webkit_already_set,
        is_wayland,
        nvidia_proprietary_loaded(),
        &desktop,
    ) {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        info!(
            "WEBKIT_DISABLE_DMABUF_RENDERER=1 (WebKit DMA-BUF workaround on this Wayland setup). Set it yourself to override."
        );
    }

    // [Fix #3752] 针对 xrdp / VNC 等远程虚拟桌面会话，自动启用 WebKitGTK 软件安全合成与渲染
    // 根除客户端断开时由于显存缓冲区交换失败引发的 XIO Error / Broken pipe 崩溃，普通本地桌面不受影响
    let has_xrdp_env = std::env::var("XRDP_SESSION").is_ok()
        || std::env::var("XRDP_SOCKET_PATH").is_ok()
        || std::env::var("XRDP_PULSE_SINK_SOCKET").is_ok();
    let has_vnc_env = std::env::var("VNCDESKTOP").is_ok() || std::env::var("VNC_PORT").is_ok();
    let force_software = env_flag_enabled("ANTIGRAVITY_FORCE_SOFTWARE_RENDER");
    let force_hardware = env_flag_enabled("ANTIGRAVITY_FORCE_HARDWARE_RENDER");
    let is_remote_desktop =
        is_remote_virtual_desktop(has_xrdp_env, has_vnc_env, force_software, force_hardware);

    let compositing_already_disabled = std::env::var("WEBKIT_DISABLE_COMPOSITING_MODE").is_ok();
    if should_enable_software_compositing(compositing_already_disabled, is_remote_desktop) {
        std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        if std::env::var("LIBGL_ALWAYS_SOFTWARE").is_err() {
            std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
        }
        info!(
            "Remote virtual desktop session detected (xrdp/VNC). Enabling safe software compositing to prevent XIO crashes on disconnect."
        );
    }
}

/// Increase file descriptor limit on Unix (macOS/Linux) to prevent "Too many open files" errors
#[cfg(unix)]
fn increase_nofile_limit() {
    unsafe {
        let mut rl = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };

        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 {
            info!(
                "Current open file limit: soft={}, hard={}",
                rl.rlim_cur, rl.rlim_max
            );

            // Attempt to increase to 4096 or maximum hard limit
            let target = 4096.min(rl.rlim_max);
            if rl.rlim_cur < target {
                rl.rlim_cur = target;
                if libc::setrlimit(libc::RLIMIT_NOFILE, &rl) == 0 {
                    info!("Successfully increased hard file limit to {}", target);
                } else {
                    warn!("Failed to increase file descriptor limit");
                }
            }
        }
    }
}

/// Windows FFI calls to disable Efficiency Mode (EcoQoS / Power Throttling)
/// to prevent background freezes when minimized/hidden.
#[cfg(target_os = "windows")]
mod windows_api {
    type Bool = i32;
    type Handle = *mut std::ffi::c_void;

    #[repr(C)]
    struct ProcessPowerThrottlingState {
        version: u32,
        control_mask: u32,
        state_mask: u32,
    }

    #[link(name = "Kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn SetProcessInformation(
            h_process: Handle,
            process_information_class: u32,
            process_information: *mut std::ffi::c_void,
            process_information_size: u32,
        ) -> Bool;
    }

    pub fn disable_efficiency_mode() {
        unsafe {
            let mut state = ProcessPowerThrottlingState {
                version: 1,        // PROCESS_POWER_THROTTLING_STATE::VERSION
                control_mask: 0x1, // PROCESS_POWER_THROTTLING_CURRENT_EXECUTION_SPEED
                state_mask: 0,
            };
            let process_handle = GetCurrentProcess();
            // ProcessPowerThrottling = 4
            let res = SetProcessInformation(
                process_handle,
                4,
                &mut state as *mut _ as *mut std::ffi::c_void,
                std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
            );
            if res == 0 {
                let err = std::io::Error::last_os_error();
                tracing::warn!(
                    "Failed to disable Windows Power Throttling / EcoQoS: {}",
                    err
                );
            } else {
                tracing::info!(
                    "Successfully disabled Windows Power Throttling / EcoQoS for the process."
                );
            }
        }
    }
}

// Test command
#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {}! You've been greeted from Rust!", name)
}

#[cfg(not(target_os = "android"))]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Tune Linux glibc allocator before spawning Tokio worker threads (Issue #4054)
    modules::memory_stats::configure_process_allocator();

    // Record main thread ID on Linux for display disconnection guard
    #[cfg(target_os = "linux")]
    linux_display_guard::record_main_thread_id();

    // Disable Windows background throttling/EcoQoS
    #[cfg(target_os = "windows")]
    windows_api::disable_efficiency_mode();

    // Check for headless mode
    let args: Vec<String> = std::env::args().collect();
    if args
        .iter()
        .any(|arg| arg.eq_ignore_ascii_case("--silent-mode"))
    {
        modules::config::set_cli_silent_mode_override(true);
    }

    // Check for CLI subcommands (switch, list, current, etc.)
    if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        match runtime.block_on(modules::cli_handler::try_handle_cli(&args)) {
            Ok(true) => return,
            Ok(false) => {}
            Err(e) => {
                eprintln!("\x1b[31m[Antigravity CLI Error]\x1b[0m {}", e);
                std::process::exit(1);
            }
        }
    }

    let is_headless = args.iter().any(|arg| arg == "--headless");

    // Increase file descriptor limit (Unix: macOS/Linux)
    #[cfg(unix)]
    increase_nofile_limit();

    // Initialize logger
    logger::init_logger();

    #[cfg(target_os = "linux")]
    configure_linux_graphics();

    // Initialize token stats database
    if let Err(e) = modules::token_stats::init_db() {
        error!("Failed to initialize token stats database: {}", e);
    }

    // Initialize security database
    if let Err(e) = modules::security_db::init_db() {
        error!("Failed to initialize security database: {}", e);
    }

    // Initialize user token database
    if let Err(e) = modules::user_token_db::init_db() {
        error!("Failed to initialize user token database: {}", e);
    }

    if is_headless {
        let rt = tokio::runtime::Runtime::new().expect("Failed to create Tokio runtime");
        if let Err(e) = rt.block_on(run_headless_server(None, None, false)) {
            error!("Headless server exited with error: {}", e);
            std::process::exit(1);
        }
        return;
    }

    let tray_enabled = should_enable_tray();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::all()
                        .difference(tauri_plugin_window_state::StateFlags::VISIBLE),
                )
                // Fixes #3993: 插件在 on_window_ready 中会于 WebviewWindow::build 期间同步 restore_state，
                // 此时 Tauri WindowManager/PluginStore 的非可重入 RwLock 仍被持有；Windows 上
                // SetWindowPos 会同步回派 WM_WINDOWPOSCHANGED 并再次取锁，导致 UI 线程死锁。
                // 跳过 main 的初始恢复，改为构建完成后再恢复（见 setup 与 lightweight::ensure_main_window）。
                .skip_initial_state("main")
                .build(),
        )
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // 统一经工作线程异步投递到主线程，回调立即返回：
            // - Linux/macOS：避免在 zbus/Tokio 非主线程同步建窗触发 window-state 死锁并阻塞单实例 IPC；
            // - Windows：保留 #3993 语义，避免在 WM_COPYDATA UI 回调内联重入。
            let app_handle = app.clone();
            modules::lightweight::defer_on_main_thread(app, move || {
                let _ = modules::lightweight::exit_lightweight_mode(&app_handle);
            });
        }))
        .manage(commands::proxy::ProxyServiceState::new())
        .manage(commands::cloudflared::CloudflaredState::new())
        .manage(AppRuntimeFlags { tray_enabled })
        .setup(|app| {
            info!("Setup starting...");

            // Initialize log bridge with app handle for debug console
            modules::log_bridge::init_log_bridge(app.handle().clone());

            // 为主窗口显式设置应用图标（强制触发 Win32 WM_SETICON，防止透明/覆盖标题栏窗口在任务栏丢失图标）
            #[cfg(not(target_os = "macos"))]
            if let Some(window) = app.get_webview_window("main") {
                let icon_bytes: &[u8] = include_bytes!("../icons/icon.png");
                if let Ok(img) = image::load_from_memory(icon_bytes) {
                    let rgba = img.to_rgba8();
                    let (width, height) = rgba.dimensions();
                    let _ = window.set_icon(tauri::image::Image::new_owned(
                        rgba.into_raw(),
                        width,
                        height,
                    ));
                }
            }

            // Fixes #3993: 已对 main 设置 skip_initial_state，启动窗口的位置/尺寸恢复改在窗口
            // 构建完成后的 setup 中执行，不再嵌套于构建期间（持有 Tauri 内部 RwLock）。
            // Fixes #3985: 初始恢复后执行多显示器边界自愈，杜绝副屏坐标漂移或出界。
            #[cfg(not(target_os = "android"))]
            if let Some(window) = app.get_webview_window("main") {
                use tauri_plugin_window_state::{StateFlags, WindowExt};
                let flags = StateFlags::all().difference(StateFlags::VISIBLE);
                #[cfg(target_os = "windows")]
                {
                    let window_clone = window.clone();
                    modules::lightweight::defer_on_main_thread(app.handle(), move || {
                        let _ = window_clone.restore_state(flags);
                        modules::lightweight::ensure_window_on_visible_screen(&window_clone);
                    });
                }
                #[cfg(not(target_os = "windows"))]
                {
                    let _ = window.restore_state(flags);
                    modules::lightweight::ensure_window_on_visible_screen(&window);
                }
            }

            // Windows: 异步原生自愈桌面与开始菜单历史快捷方式图标缺失，并刷新外壳（零子进程，不调用 powershell）
            #[cfg(target_os = "windows")]
            {
                std::thread::spawn(|| {
                    crate::utils::win_shortcut::heal_shortcuts_native();
                });
            }


            let runtime_flags = app.state::<AppRuntimeFlags>();
            if runtime_flags.tray_enabled {
                modules::tray::create_tray(app.handle())?;
                info!("Tray created");
            } else {
                info!("Tray disabled for this session");
            }

            // 立即启动管理服务器 (8045)，以便 Web 端能访问
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                // Load config
                if let Ok(config) = modules::config::load_app_config() {
                    crate::modules::hub_version::update_hub_fingerprint(
                        config.proxy.hub_version.as_deref(),
                        config.proxy.hub_cl.as_deref(),
                        config.proxy.hub_platform.as_deref(),
                    );
                    let state = handle.state::<commands::proxy::ProxyServiceState>();
                    let cf_state = handle.state::<commands::cloudflared::CloudflaredState>();
                    let integration =
                        crate::modules::integration::SystemManager::Desktop(handle.clone());

                    // 1. 确保管理后台开启
                    if let Err(e) = commands::proxy::ensure_admin_server(
                        config.proxy.clone(),
                        &state,
                        integration.clone(),
                        Arc::new(cf_state.inner().clone()),
                    )
                    .await
                    {
                        error!("Failed to start admin server: {}", e);
                    } else {
                        info!(
                            "Admin server (port {}) started successfully",
                            config.proxy.port
                        );
                    }

                    // 2. 自动启动转发逻辑
                    if config.proxy.auto_start {
                        if let Err(e) = commands::proxy::internal_start_proxy_service(
                            config.proxy,
                            &state,
                            integration,
                            Arc::new(cf_state.inner().clone()),
                        )
                        .await
                        {
                            error!("Failed to auto-start proxy service: {}", e);
                        } else {
                            info!("Proxy service auto-started successfully");
                        }
                    }

                    // 3. 账号加载与代理启动就绪后，异步刷新一次全量配额
                    //    由 startup_refresh 配置开关控制，单进程仅触发一次，避免启动阶段全量轰炸
                    modules::startup_refresh::spawn_startup_quota_refresh(
                        Some(handle.clone()),
                        state.inner().clone(),
                    );
                } else {
                    // 配置加载失败不能再被静默吞掉：否则重启后“服务没起来”时无任何痕迹可查。
                    error!(
                        "Failed to load app config at startup; admin server and proxy service were NOT started. \
                         Fix or reset the config file and restart the app."
                    );
                }
            });

            // Start smart scheduler for 7-day weekly reset warmup
            let scheduler_state = app.handle().state::<commands::proxy::ProxyServiceState>();
            modules::scheduler::start_scheduler(Some(app.handle().clone()), scheduler_state.inner().clone());
            info!("Smart scheduler (7-Day Weekly Reset Warmup) initialized.");

            // Start background auto-refresh scheduler (Fixes #3958)
            modules::auto_refresh::start_auto_refresh(Some(app.handle().clone()), scheduler_state.inner().clone());
            info!("Background auto-refresh scheduler initialized.");

            // [PHASE 1] 已整合至 Axum 端口 (8045)，不再单独启动 19527 端口
            info!("Management API integrated into main proxy server (port 8045)");

            apply_login_launch_policy(app);

            ensure_cli_symlinks();

            #[cfg(target_os = "linux")]
            {
                tauri::async_runtime::spawn(async {
                    use tokio::signal::unix::{signal, SignalKind};
                    let mut sigterm = signal(SignalKind::terminate()).ok();
                    let mut sigint = signal(SignalKind::interrupt()).ok();
                    tokio::select! {
                        _ = async {
                            if let Some(ref mut s) = sigterm {
                                s.recv().await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {},
                        _ = async {
                            if let Some(ref mut s) = sigint {
                                s.recv().await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {},
                    }
                    tracing::info!("[Linux Display Guard] Received termination signal in background mode, shutting down cleanly.");
                    linux_display_guard::mark_user_initiated_exit();
                    // 信号退出不会走 Tauri 事件循环，签名缓存同样需要尽力落盘。
                    crate::proxy::signature_cache::flush_on_exit();
                    std::process::exit(0);
                });
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            match event {
                tauri::WindowEvent::Focused(focused) => {
                    if window.label() == "main" && *focused {
                        #[cfg(target_os = "macos")]
                        {
                            let _ = window
                                .app_handle()
                                .set_activation_policy(tauri::ActivationPolicy::Regular);
                        }
                    } else if !focused && window.label() == "mini" {
                        modules::tray::record_blur();
                        if !modules::tray::is_mini_view_pinned() && modules::tray::is_mini_view_active() {
                            modules::tray::hide_mini_window(window.app_handle());
                        }
                    }
                }
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    if window.label() == "mini" {
                        api.prevent_close();
                        modules::tray::hide_mini_window(window.app_handle());
                        return;
                    }

                    let tray_enabled = window
                        .app_handle()
                        .try_state::<AppRuntimeFlags>()
                        .map(|flags| flags.tray_enabled)
                        .unwrap_or(true);

                    if tray_enabled {
                        api.prevent_close();

                        let is_lightweight = modules::load_app_config()
                            .map(|c| c.lightweight_mode)
                            .unwrap_or(false);

                        if is_lightweight {
                            let _ = modules::lightweight::enter_lightweight_mode(window.app_handle());
                        } else {
                            #[cfg(not(target_os = "android"))]
                            {
                                use tauri_plugin_window_state::{AppHandleExt, StateFlags};
                                let _ = window.app_handle().save_window_state(
                                    StateFlags::all().difference(StateFlags::VISIBLE),
                                );
                            }
                            let _ = window.hide();
                            #[cfg(target_os = "macos")]
                            {
                                use tauri::Manager;
                                window
                                    .app_handle()
                                    .set_activation_policy(tauri::ActivationPolicy::Accessory)
                                    .unwrap_or(());
                            }
                        }
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            greet,
            // Account management commands
            commands::list_accounts,
            commands::add_account,
            commands::batch_import_accounts,
            commands::delete_account,
            commands::delete_accounts,
            commands::release_account_qos_jail,
            commands::remove_account_forbidden_model,
            commands::reorder_accounts,
            commands::switch_account,
            commands::export_accounts,
            // Device fingerprint
            commands::get_device_profiles,
            commands::bind_device_profile,
            commands::bind_device_profile_with_profile,
            commands::preview_generate_profile,
            commands::apply_device_profile,
            commands::restore_original_device,
            commands::list_device_versions,
            commands::restore_device_version,
            commands::delete_device_version,
            commands::open_device_folder,
            commands::get_current_account,
            commands::get_active_clients_status,
            // Quota commands
            commands::fetch_account_quota,
            commands::refresh_all_quotas,
            // Config commands
            commands::load_config,
            commands::get_config,
            commands::save_config,
            // Additional commands
            commands::prepare_oauth_url,
            commands::start_oauth_login,
            commands::complete_oauth_login,
            commands::cancel_oauth_login,
            commands::codex::list_codex_accounts,
            commands::codex::list_codex_models,
            commands::codex::refresh_codex_models,
            commands::codex::import_codex_accounts,
            commands::codex::export_codex_accounts,
            commands::codex::set_codex_account_enabled,
            commands::codex::remove_codex_account,
            commands::workbuddy::list_workbuddy_accounts,
            commands::workbuddy::list_workbuddy_models,
            commands::workbuddy::refresh_workbuddy_models,
            commands::workbuddy::import_workbuddy_accounts,
            commands::workbuddy::add_workbuddy_account_with_token,
            commands::workbuddy::export_workbuddy_accounts,
            commands::workbuddy::set_workbuddy_account_enabled,
            commands::workbuddy::remove_workbuddy_account,
            commands::workbuddy::workbuddy_oauth_login_start,
            commands::workbuddy::workbuddy_oauth_login_complete,
            commands::workbuddy::workbuddy_oauth_login_cancel,
            commands::zcode::list_zcode_accounts,
            commands::zcode::refresh_zcode_accounts,
            commands::zcode::claim_zcode_plan,
            commands::zcode::list_zcode_models,
            commands::zcode::import_zcode_accounts,
            commands::zcode::add_zcode_account_with_api_key,
            commands::zcode::add_zcode_account_with_token,
            commands::zcode::export_zcode_accounts,
            commands::zcode::set_zcode_account_enabled,
            commands::zcode::remove_zcode_account,
            commands::zcode::zcode_oauth_login_start,
            commands::zcode::zcode_oauth_login_complete,
            commands::zcode::zcode_oauth_login_cancel,
            commands::freepi::list_freepi_accounts,
            commands::freepi::list_freepi_models,
            commands::freepi::refresh_freepi_models,
            commands::freepi::import_freepi_accounts,
            commands::freepi::add_freepi_account_with_token,
            commands::freepi::export_freepi_accounts,
            commands::freepi::set_freepi_account_enabled,
            commands::freepi::remove_freepi_account,
            commands::freepi::freepi_oauth_login_start,
            commands::freepi::freepi_oauth_login_complete,
            commands::freepi::freepi_oauth_login_cancel,
            commands::qwen::list_qwen_accounts,
            commands::qwen::list_qwen_models,
            commands::qwen::refresh_qwen_models,
            commands::qwen::import_qwen_accounts,
            commands::qwen::add_qwen_account_with_token,
            commands::qwen::export_qwen_accounts,
            commands::qwen::set_qwen_account_enabled,
            commands::qwen::remove_qwen_account,
            commands::qwen::qwen_oauth_login_start,
            commands::qwen::qwen_oauth_login_complete,
            commands::qwen::qwen_oauth_login_cancel,
            commands::submit_oauth_code,
            commands::list_oauth_clients,
            commands::get_active_oauth_client,
            commands::set_active_oauth_client,
            commands::import_v1_accounts,
            commands::import_from_db,
            commands::import_custom_db,
            commands::sync_account_from_db,
            commands::save_text_file,
            commands::read_text_file,
            commands::clear_log_cache,
            commands::clear_antigravity_cache,
            commands::get_antigravity_cache_paths,
            commands::open_data_folder,
            commands::get_data_dir_path,
            commands::get_internal_error_log_path,
            commands::get_internal_error_log_disk_size,
            commands::set_data_dir,
            commands::migrate_data_dir,
            commands::show_main_window,
            commands::switch_to_main_window,
            commands::show_mini_view,
            commands::hide_mini_view,
            commands::exit_app,
            commands::set_mini_view_pinned,
            commands::is_mini_view_pinned,
            commands::set_mini_view_active,
            commands::update_tray_for_account,
            commands::set_window_theme,
            commands::get_antigravity_path,
            commands::get_antigravity_cli_path,
            commands::get_antigravity_args,
            commands::check_for_updates,
            commands::check_native_update,
            commands::check_homebrew_installation,
            commands::check_appimage_installation,
            commands::brew_upgrade_cask,
            commands::get_update_settings,
            commands::save_update_settings,
            commands::should_check_updates,
            commands::update_last_check_time,
            commands::toggle_proxy_status,
            commands::clear_account_forbidden,
            // Proxy service commands
            commands::proxy::start_proxy_service,
            commands::proxy::stop_proxy_service,
            commands::proxy::get_proxy_status,
            commands::proxy::get_proxy_stats,
            commands::proxy::get_proxy_logs,
            commands::proxy::get_proxy_logs_paginated,
            commands::proxy::get_proxy_log_detail,
            commands::proxy::get_proxy_logs_count,
            commands::proxy::export_proxy_logs,
            commands::proxy::export_proxy_logs_json,
            commands::proxy::get_proxy_logs_count_filtered,
            commands::proxy::get_proxy_logs_filtered,
            commands::proxy::set_proxy_monitor_enabled,
            commands::proxy::set_proxy_capture_health_logs,
            commands::proxy::clear_proxy_logs,
            commands::proxy::clear_thinking_store,
            commands::proxy::get_signature_cache_stats,
            commands::proxy::clear_signature_cache,
            commands::proxy::get_thinking_store_count,
            commands::proxy::get_proxy_db_disk_size,
            commands::proxy::test_model_connectivity,
            commands::proxy::generate_api_key,
            commands::proxy::reload_proxy_accounts,
            commands::proxy::update_model_mapping,
            commands::proxy::check_proxy_health,
            commands::proxy::get_proxy_pool_config,
            commands::proxy::get_proxy_scheduling_config,
            commands::proxy::update_proxy_scheduling_config,
            commands::proxy::clear_proxy_session_bindings,
            commands::proxy::set_preferred_account,
            commands::proxy::get_preferred_account,
            commands::proxy::get_hub_fingerprint,
            commands::proxy::detect_remote_hub_fingerprint,
            commands::proxy::check_hub_update,
            commands::proxy::get_effective_first_byte_timeouts,
            commands::proxy::get_effective_timeout_config,
            commands::proxy::clear_proxy_rate_limit,
            commands::proxy::clear_all_proxy_rate_limits,
            // Proxy Pool Binding commands
            commands::proxy_pool::bind_account_proxy,
            commands::proxy_pool::unbind_account_proxy,
            commands::proxy_pool::get_account_proxy_binding,
            commands::proxy_pool::get_all_account_bindings,
            // Autostart commands
            commands::autostart::toggle_auto_launch,
            commands::autostart::is_auto_launch_enabled,
            // Warmup commands
            commands::warm_up_all_accounts,
            commands::warm_up_account,
            commands::update_account_label,
            commands::update_account_model_access,
            commands::update_account_priority,
            commands::update_account_project_id,
            commands::auto_fetch_account_project_id,
            // Token 统计命令
            commands::get_token_stats_minute,
            commands::get_token_stats_hourly,
            commands::get_token_stats_daily,
            commands::get_token_stats_weekly,
            commands::get_token_stats_by_account,
            commands::get_token_stats_summary,
            commands::get_token_stats_by_model,
            commands::get_token_stats_model_trend_minute,
            commands::get_token_stats_model_trend_hourly,
            commands::get_token_stats_model_trend_daily,
            commands::get_token_stats_account_trend_minute,
            commands::get_token_stats_account_trend_hourly,
            commands::get_token_stats_account_trend_daily,
            proxy::cli_sync::get_cli_sync_status,
            proxy::cli_sync::execute_cli_sync,
            proxy::cli_sync::execute_cli_restore,
            proxy::cli_sync::get_cli_config_content,
            proxy::opencode_sync::get_opencode_sync_status,
            proxy::opencode_sync::get_opencode_providers,
            proxy::opencode_sync::get_canonical_families,
            proxy::opencode_sync::execute_opencode_sync,
            proxy::opencode_sync::execute_opencode_openai_sync,
            proxy::opencode_sync::execute_opencode_remove_provider,
            proxy::opencode_sync::execute_opencode_restore,
            proxy::opencode_sync::get_opencode_config_content,
            proxy::opencode_sync::execute_opencode_clear,
            proxy::hermes_sync::get_hermes_sync_status,
            proxy::hermes_sync::execute_hermes_sync,
            proxy::hermes_sync::execute_hermes_restore,
            proxy::hermes_sync::execute_hermes_clear,
            proxy::hermes_sync::get_hermes_config_content,
            proxy::openclaw_sync::get_openclaw_sync_status,
            proxy::openclaw_sync::execute_openclaw_sync,
            proxy::openclaw_sync::execute_openclaw_restore,
            proxy::openclaw_sync::execute_openclaw_clear,
            proxy::openclaw_sync::get_openclaw_config_content,
            proxy::droid_sync::get_droid_sync_status,
            proxy::droid_sync::execute_droid_sync,
            proxy::droid_sync::execute_droid_restore,
            proxy::droid_sync::get_droid_config_content,
            // Security/IP monitoring commands
            commands::security::get_ip_access_logs,
            commands::security::get_ip_stats,
            commands::security::get_ip_token_stats,
            commands::security::clear_ip_access_logs,
            commands::security::get_ip_blacklist,
            commands::security::add_ip_to_blacklist,
            commands::security::remove_ip_from_blacklist,
            commands::security::clear_ip_blacklist,
            commands::security::check_ip_in_blacklist,
            commands::security::get_ip_whitelist,
            commands::security::add_ip_to_whitelist,
            commands::security::remove_ip_from_whitelist,
            commands::security::clear_ip_whitelist,
            commands::security::check_ip_in_whitelist,
            commands::security::get_security_config,
            commands::security::update_security_config,
            // Cloudflared commands
            commands::cloudflared::cloudflared_check,
            commands::cloudflared::cloudflared_install,
            commands::cloudflared::cloudflared_start,
            commands::cloudflared::cloudflared_stop,
            commands::cloudflared::cloudflared_get_status,
            // Debug console commands
            modules::log_bridge::enable_debug_console,
            modules::log_bridge::disable_debug_console,
            modules::log_bridge::is_debug_console_enabled,
            modules::log_bridge::get_debug_console_logs,
            modules::log_bridge::clear_debug_console_logs,
            // User Token commands
            commands::user_token::list_user_tokens,
            commands::user_token::create_user_token,
            commands::user_token::update_user_token,
            commands::user_token::delete_user_token,
            commands::user_token::renew_user_token,
            commands::user_token::get_token_ip_bindings,
            commands::user_token::get_user_token_summary,
            commands::user_token::get_user_token_stats,
            commands::user_token::get_user_tokens_ranking,
            commands::query_transit_info,
            // Patch commands
            commands::patch_agy_binary,
            commands::list_claude_installations,
            commands::check_claude_cowork_patch,
            commands::apply_claude_cowork_patch,
            commands::revert_claude_cowork_patch,
            commands::is_claude_desktop_running,
            commands::close_claude_desktop,
            commands::launch_claude_desktop,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            match event {
                tauri::RunEvent::Ready => {
                    if modules::startup_quiet::take_lightweight_on_ready() {
                        info!("Entering lightweight mode for quiet login launch");
                        let _ = modules::lightweight::enter_lightweight_mode_without_saving(app_handle);
                    }
                }
                // Prevent app from exiting when window is destroyed in lightweight mode
                tauri::RunEvent::ExitRequested { api, .. } => {
                    let tray_enabled = app_handle
                        .try_state::<AppRuntimeFlags>()
                        .map(|flags| flags.tray_enabled)
                        .unwrap_or(true);

                    if tray_enabled {
                        api.prevent_exit();
                    }
                }
                // Handle app exit - cleanup background tasks and release ports
                tauri::RunEvent::Exit => {
                    tracing::info!("Application exiting, cleaning up background tasks and releasing ports...");
                    // 尽力把签名缓存队列刷入 SQLite，避免直接退出丢失最近写入。
                    crate::proxy::signature_cache::flush_on_exit();
                    if let Some(state) =
                        app_handle.try_state::<crate::commands::proxy::ProxyServiceState>()
                    {
                        let cf_state = app_handle.try_state::<crate::commands::cloudflared::CloudflaredState>();
                        tauri::async_runtime::block_on(async {
                            // 1. 停止 cloudflared 隧道
                            if let Some(cf) = cf_state {
                                let _ = tokio::time::timeout(std::time::Duration::from_millis(500), cf.stop()).await;
                            }

                            // 2. 停止 Admin Server（释放 TCP 监听器和 Socket）
                            if let Ok(mut lock) = tokio::time::timeout(std::time::Duration::from_millis(1000), state.admin_server.write()).await {
                                if let Some(admin) = lock.take() {
                                    admin.stop().await;
                                }
                            }

                            // 3. 停止业务代理实例及后台任务
                            if let Ok(mut lock) = tokio::time::timeout(std::time::Duration::from_millis(1000), state.instance.write()).await {
                                if let Some(instance) = lock.take() {
                                    let _ = tokio::time::timeout(
                                        std::time::Duration::from_millis(500),
                                        instance.token_manager.graceful_shutdown(std::time::Duration::from_millis(400)),
                                    ).await;
                                    instance.axum_server.set_running(false).await;
                                    instance.axum_server.stop();
                                }
                            }
                        });
                    }
                }
                // Handle macOS dock icon click to reopen window
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Reopen { .. } => {
                    let _ = modules::lightweight::exit_lightweight_mode(app_handle);
                }
                _ => {}
            }
        });
}

#[cfg(unix)]
fn ensure_cli_symlinks() {
    if let (Some(home), Ok(current_exe)) = (dirs::home_dir(), std::env::current_exe()) {
        let local_bin = home.join(".local/bin");
        if !local_bin.exists() {
            let _ = std::fs::create_dir_all(&local_bin);
        }
        for name in &["antigravity-tools", "at"] {
            let link = local_bin.join(name);
            if !link.exists() {
                let _ = std::os::unix::fs::symlink(&current_exe, &link);
            }
        }
    }
}

#[cfg(not(unix))]
fn ensure_cli_symlinks() {}
