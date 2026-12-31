use crate::proxy::monitor::{ProxyMonitor, ProxyRequestLog, ProxyStats};
use crate::proxy::{ProxyConfig, ProxyPoolConfig, TokenManager};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::State;
use tokio::sync::RwLock;

/// 反代服务状态
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyStatus {
    pub running: bool,
    pub port: u16,
    pub base_url: String,
    pub active_accounts: usize,
}

/// 反代服务全局状态
#[derive(Clone)]
pub struct ProxyServiceState {
    pub instance: Arc<RwLock<Option<ProxyServiceInstance>>>,
    pub monitor: Arc<RwLock<Option<Arc<ProxyMonitor>>>>,
    pub admin_server: Arc<RwLock<Option<AdminServerInstance>>>, // [NEW] 常驻管理服务器
    pub starting: Arc<AtomicBool>, // [NEW] 标识是否正在启动中，防止死锁
}

pub struct AdminServerInstance {
    pub axum_server: crate::proxy::AxumServer,
    pub server_handle: tokio::task::JoinHandle<()>,
}

impl AdminServerInstance {
    async fn finish_stop(self) {
        let mut handle = self.server_handle;
        let _ = tokio::time::timeout(std::time::Duration::from_millis(1000), &mut handle).await;
        if !handle.is_finished() {
            handle.abort();
        }
    }

    /// 优雅停止管理服务器并等待监听任务退出释放端口
    pub async fn stop(self) {
        self.axum_server.stop();
        self.finish_stop().await;
    }

    /// 仅停止监听任务并等待端口释放，保留共享的全局代理池健康检查循环
    pub async fn stop_listener_only(self) {
        self.axum_server.stop_listener_only();
        self.finish_stop().await;
    }
}

/// 反代服务实例
pub struct ProxyServiceInstance {
    pub config: ProxyConfig,
    pub token_manager: Arc<TokenManager>,
    pub axum_server: crate::proxy::AxumServer,
}

impl ProxyServiceState {
    pub fn new() -> Self {
        Self {
            instance: Arc::new(RwLock::new(None)),
            monitor: Arc::new(RwLock::new(None)),
            admin_server: Arc::new(RwLock::new(None)),
            starting: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 获取当前所有活跃 AxumServer（按 TokenManager 指针去重，统一覆盖 instance 与 admin_server）
    pub async fn active_axum_servers(&self) -> Vec<crate::proxy::AxumServer> {
        let mut servers: Vec<crate::proxy::AxumServer> = Vec::new();
        {
            let instance_lock = self.instance.read().await;
            if let Some(instance) = instance_lock.as_ref() {
                servers.push(instance.axum_server.clone());
            }
        }
        {
            let admin_lock = self.admin_server.read().await;
            if let Some(admin) = admin_lock.as_ref() {
                let seen = servers
                    .iter()
                    .any(|s| Arc::ptr_eq(&s.token_manager, &admin.axum_server.token_manager));
                if !seen {
                    servers.push(admin.axum_server.clone());
                }
            }
        }
        servers
    }

    /// 获取主用 AxumServer（优先 instance，其次 admin_server）
    pub async fn primary_axum_server(&self) -> Option<crate::proxy::AxumServer> {
        {
            let instance_lock = self.instance.read().await;
            if let Some(instance) = instance_lock.as_ref() {
                return Some(instance.axum_server.clone());
            }
        }
        {
            let admin_lock = self.admin_server.read().await;
            if let Some(admin) = admin_lock.as_ref() {
                return Some(admin.axum_server.clone());
            }
        }
        None
    }

    /// 获取当前所有去重后的 TokenManager 实例
    pub async fn active_token_managers(&self) -> Vec<Arc<TokenManager>> {
        self.active_axum_servers()
            .await
            .into_iter()
            .map(|s| s.token_manager)
            .collect()
    }
}

/// 启动反代服务 (Tauri 命令)
#[tauri::command]
pub async fn start_proxy_service(
    config: ProxyConfig,
    state: State<'_, ProxyServiceState>,
    cf_state: State<'_, crate::commands::cloudflared::CloudflaredState>,
    app_handle: tauri::AppHandle,
) -> Result<ProxyStatus, String> {
    let result = internal_start_proxy_service(
        config,
        &state,
        crate::modules::integration::SystemManager::Desktop(app_handle),
        Arc::new(cf_state.inner().clone()),
    )
    .await?;

    // [FIX desktop] 对齐 Web/Docker admin_start_proxy_service (#1166):
    // 持久化 auto_start = true，确保重启后自动拉起反代服务
    match crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.auto_start = true;
    }) {
        Ok(_) => tracing::info!("[Desktop] Persisted auto_start=true to gui_config.json"),
        Err(e) => tracing::warn!("[Desktop] Failed to persist auto_start=true: {}", e),
    }

    Ok(result)
}

struct StartingGuard(Arc<AtomicBool>);
impl Drop for StartingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 内部启动反代服务逻辑 (解耦版本)
pub async fn internal_start_proxy_service(
    config: ProxyConfig,
    state: &ProxyServiceState,
    integration: crate::modules::integration::SystemManager,
    cloudflared_state: Arc<crate::commands::cloudflared::CloudflaredState>,
) -> Result<ProxyStatus, String> {
    // 1. 检查状态并加锁
    {
        let instance_lock = state.instance.read().await;
        if instance_lock.is_some() {
            return Err("服务已在运行中".to_string());
        }
    }

    // 2. 检查是否正在启动中 (防止死锁 & 并发启动)
    if state
        .starting
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("服务正在启动中，请稍候...".to_string());
    }

    // 使用自定义 Drop guard 确保无论成功失败都会重置 starting 状态
    let _starting_guard = StartingGuard(state.starting.clone());

    // Ensure monitor exists
    {
        let mut monitor_lock = state.monitor.write().await;
        if monitor_lock.is_none() {
            let app_handle =
                if let crate::modules::integration::SystemManager::Desktop(ref h) = integration {
                    Some(h.clone())
                } else {
                    None
                };
            let monitor = Arc::new(ProxyMonitor::new(1000, app_handle));
            crate::proxy::monitor::register_global_monitor(&monitor);
            *monitor_lock = Some(monitor);
        }
        // Sync enabled state from config
        if let Some(monitor) = monitor_lock.as_ref() {
            monitor.set_enabled(config.enable_logging);
            monitor.set_capture_health_logs(config.capture_health_logs);
        }
    }

    let _monitor = state.monitor.read().await.as_ref().unwrap().clone();

    // 檢查並啟動管理服務器（如果尚未運行）
    ensure_admin_server(
        config.clone(),
        state,
        integration.clone(),
        cloudflared_state.clone(),
    )
    .await?;

    // 2. [FIX] 复用管理服务器的 Token 管理器 (单实例，解决热更新同步问题)
    let token_manager = {
        let admin_lock = state.admin_server.read().await;
        admin_lock
            .as_ref()
            .unwrap()
            .axum_server
            .token_manager
            .clone()
    };

    // 同步配置到运行中的 TokenManager
    token_manager.start_auto_cleanup().await;
    token_manager
        .update_sticky_config(config.scheduling.clone())
        .await;

    // [NEW] 加载熔断配置 (从主配置加载)
    let app_config = crate::modules::config::load_app_config()
        .unwrap_or_else(|_| crate::models::AppConfig::new());
    token_manager.set_silent_mode(crate::modules::config::is_silent_mode_effective(
        &app_config,
    ));
    token_manager
        .update_circuit_breaker_config(app_config.circuit_breaker)
        .await;

    // 🆕 [FIX #820] 恢复固定账号模式设置
    if let Some(ref account_id) = config.preferred_account_id {
        token_manager
            .set_preferred_account(Some(account_id.clone()))
            .await;
        tracing::info!("🔒 [FIX #820] Fixed account mode restored: {}", account_id);
    }

    // 🆕 [FIX #4004] 恢复模型账号绑定设置
    token_manager
        .update_model_bindings(config.model_bindings.clone())
        .await;

    // 3. 加載賬號（即使当前 0 个启用账号也完成反代状态与实例初始化，
    // 避免后续在管理界面启用/刷新账号时陷入 instance=None 的分裂状态）
    let active_accounts = token_manager.load_accounts().await.unwrap_or(0);

    if active_accounts == 0 {
        tracing::warn!(
            "当前没有可用账号，反代服务已就绪但将按第一道门禁返回无可用账号状态，请通过管理界面启用或添加账号。"
        );
    }

    let mut instance_lock = state.instance.write().await;
    let admin_lock = state.admin_server.read().await;
    let axum_server = admin_lock
        .as_ref()
        .expect("admin server must exist after ensure_admin_server")
        .axum_server
        .clone();

    // 创建服务实例（逻辑启动）。不再保存假的 server_handle：
    // 监听任务的真实句柄已由 AdminServerInstance 持有（见 ensure_admin_server）。
    let instance = ProxyServiceInstance {
        config: config.clone(),
        token_manager: token_manager.clone(),
        axum_server: axum_server.clone(),
    };

    // [FIX] Ensure the server is logically running
    axum_server.set_running(true).await;

    *instance_lock = Some(instance);

    // 成功启动后，guard 在这里结束并重置 starting 是 OK 的
    // 但其实我们可以直接手动掉，或者相信 guard
    Ok(ProxyStatus {
        running: true,
        port: config.port,
        base_url: format!("http://127.0.0.1:{}", config.port),
        active_accounts,
    })
}

#[allow(clippy::too_many_arguments)]
async fn start_admin_axum_server(
    host: String,
    port: u16,
    token_manager: Arc<TokenManager>,
    config: &ProxyConfig,
    monitor: Arc<ProxyMonitor>,
    integration: crate::modules::integration::SystemManager,
    cloudflared_state: Arc<crate::commands::cloudflared::CloudflaredState>,
    proxy_pool: crate::proxy::config::ProxyPoolConfig,
) -> Result<(crate::proxy::AxumServer, tokio::task::JoinHandle<()>), String> {
    crate::proxy::AxumServer::start(
        host,
        port,
        token_manager,
        config.custom_mapping.clone(),
        config.request_timeout,
        config.upstream_proxy.clone(),
        config.user_agent_override.clone(),
        crate::proxy::ProxySecurityConfig::from_proxy_config(config),
        monitor,
        config.experimental.clone(),
        config.debug_logging.clone(),
        integration,
        cloudflared_state,
        proxy_pool,
        config.only_raw_quota_models,
        config.image_scheduler.clone(),
        config.text_scheduler,
    )
    .await
    .map_err(|e| format!("启动管理服务器失败: {}", e))
}

/// 确保管理服务器正在运行
pub async fn ensure_admin_server(
    config: ProxyConfig,
    state: &ProxyServiceState,
    integration: crate::modules::integration::SystemManager,
    cloudflared_state: Arc<crate::commands::cloudflared::CloudflaredState>,
) -> Result<(), String> {
    let mut admin_lock = state.admin_server.write().await;
    let desired_host = config.get_bind_address().to_string();

    enum RebindMode {
        Fresh,
        DifferentPort {
            tm: Arc<TokenManager>,
            prev_pool_cfg: crate::proxy::config::ProxyPoolConfig,
        },
        SamePortDifferentHost {
            old_host: String,
            old_port: u16,
            prev_pool_cfg: crate::proxy::config::ProxyPoolConfig,
        },
    }

    let rebind_mode = if let Some(existing) = admin_lock.as_ref() {
        if existing.axum_server.port == config.port && existing.axum_server.host == desired_host {
            return Ok(());
        }
        tracing::info!(
            "Admin server listener config changed ({}:{} -> {}:{}), rebinding...",
            existing.axum_server.host,
            existing.axum_server.port,
            desired_host,
            config.port
        );
        let prev_pool_cfg = existing.axum_server.proxy_pool_state.read().await.clone();
        if existing.axum_server.port != config.port {
            RebindMode::DifferentPort {
                tm: existing.axum_server.token_manager.clone(),
                prev_pool_cfg,
            }
        } else {
            RebindMode::SamePortDifferentHost {
                old_host: existing.axum_server.host.clone(),
                old_port: existing.axum_server.port,
                prev_pool_cfg,
            }
        }
    } else {
        RebindMode::Fresh
    };

    crate::proxy::config::update_global_audit_config(
        config.experimental.payload_storage_mode.clone(),
        config.experimental.log_retention_days,
        config.experimental.thinking_store_enabled,
        config.experimental.thinking_retention_days,
        Some(config.experimental.thinking_max_memory_turns),
        Some(config.experimental.enable_global_compaction_strip),
    );
    crate::proxy::config::set_request_type_mode(&config.experimental.request_type_mode);
    crate::proxy::config::set_auto_ban_probe_on_quota(config.experimental.auto_ban_probe_on_quota);

    // Ensure monitor exists
    let monitor = {
        let mut monitor_lock = state.monitor.write().await;
        if monitor_lock.is_none() {
            let app_handle =
                if let crate::modules::integration::SystemManager::Desktop(ref h) = integration {
                    Some(h.clone())
                } else {
                    None
                };
            let monitor = Arc::new(ProxyMonitor::new(1000, app_handle));
            crate::proxy::monitor::register_global_monitor(&monitor);
            *monitor_lock = Some(monitor);
        }
        monitor_lock.as_ref().unwrap().clone()
    };

    let (axum_server, server_handle) = match rebind_mode {
        RebindMode::Fresh => {
            let app_data_dir = crate::modules::account::get_data_dir()?;
            let tm = Arc::new(TokenManager::new(app_data_dir));
            tm.set_qos_auto_jail(config.qos_auto_jail);
            tm.set_silent_mode(crate::modules::config::is_silent_mode_enabled());
            let _ = tm.load_accounts().await;
            if let Some(ref account_id) = config.preferred_account_id {
                let trimmed = account_id.trim();
                if !trimmed.is_empty() {
                    tm.set_preferred_account(Some(trimmed.to_string())).await;
                }
            }
            start_admin_axum_server(
                desired_host,
                config.port,
                tm,
                &config,
                monitor,
                integration,
                cloudflared_state,
                config.proxy_pool.clone(),
            )
            .await?
        }
        RebindMode::DifferentPort { tm, prev_pool_cfg } => {
            tm.set_qos_auto_jail(config.qos_auto_jail);
            if let Some(ref account_id) = config.preferred_account_id {
                let trimmed = account_id.trim();
                if !trimmed.is_empty() {
                    tm.set_preferred_account(Some(trimmed.to_string())).await;
                }
            }
            // Start the new port first so if bind/start fails, `old` stays live in `admin_lock`.
            match start_admin_axum_server(
                desired_host,
                config.port,
                tm,
                &config,
                monitor,
                integration,
                cloudflared_state,
                config.proxy_pool.clone(),
            )
            .await
            {
                Ok(started) => {
                    if let Some(old) = admin_lock.take() {
                        old.stop_listener_only().await;
                    }
                    started
                }
                Err(e) => {
                    let pool =
                        crate::proxy::proxy_pool::init_or_update_global_proxy_pool(prev_pool_cfg)
                            .await;
                    pool.start_health_check_loop();
                    return Err(e);
                }
            }
        }
        RebindMode::SamePortDifferentHost {
            old_host,
            old_port,
            prev_pool_cfg,
        } => {
            let old = admin_lock.take().expect("admin_lock checked Some");
            let tm = old.axum_server.token_manager.clone();
            tm.set_qos_auto_jail(config.qos_auto_jail);
            if let Some(ref account_id) = config.preferred_account_id {
                let trimmed = account_id.trim();
                if !trimmed.is_empty() {
                    tm.set_preferred_account(Some(trimmed.to_string())).await;
                }
            }
            old.stop().await;

            match start_admin_axum_server(
                desired_host,
                config.port,
                tm.clone(),
                &config,
                monitor.clone(),
                integration.clone(),
                cloudflared_state.clone(),
                config.proxy_pool.clone(),
            )
            .await
            {
                Ok(started) => started,
                Err(e) => {
                    // Roll back to previous listener host/port so WebUI and health loop stay alive
                    if let Ok((rb_server, rb_handle)) = start_admin_axum_server(
                        old_host,
                        old_port,
                        tm,
                        &config,
                        monitor,
                        integration,
                        cloudflared_state,
                        prev_pool_cfg,
                    )
                    .await
                    {
                        *admin_lock = Some(AdminServerInstance {
                            axum_server: rb_server,
                            server_handle: rb_handle,
                        });
                    }
                    return Err(e);
                }
            }
        }
    };

    *admin_lock = Some(AdminServerInstance {
        axum_server,
        server_handle,
    });

    // [NEW] 初始化全局 Thinking Budget 配置
    crate::proxy::update_thinking_budget_config(config.thinking_budget.clone());
    // [NEW] 初始化全局系统提示词配置
    crate::proxy::update_global_system_prompt_config(config.global_system_prompt.clone());
    crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::update_prompt_rewrite_config(
        &config.prompt_rewrite,
    );
    crate::proxy::pipeline::rotation::set_request_429_grace_ms(
        config.scheduling.resolve_request_429_grace_ms(),
    );
    // [NEW] 初始化全局图像思维模式配置
    crate::proxy::update_image_thinking_mode(config.image_thinking_mode.clone());
    crate::proxy::update_multimodal_config(config.multimodal.clone());
    crate::proxy::update_stream_timeout_config(config.stream_timeouts.clone());
    crate::proxy::update_upload_timeout_config(config.upload_timeouts.clone());
    crate::proxy::config::update_global_audit_config(
        config.experimental.payload_storage_mode.clone(),
        config.experimental.log_retention_days,
        config.experimental.thinking_store_enabled,
        config.experimental.thinking_retention_days,
        Some(config.experimental.thinking_max_memory_turns),
        Some(config.experimental.enable_global_compaction_strip),
    );
    crate::proxy::config::set_request_type_mode(&config.experimental.request_type_mode);
    crate::proxy::config::set_auto_ban_probe_on_quota(config.experimental.auto_ban_probe_on_quota);

    Ok(())
}

/// 停止反代服务
#[tauri::command]
pub async fn stop_proxy_service(state: State<'_, ProxyServiceState>) -> Result<(), String> {
    let mut instance_lock = state.instance.write().await;

    // 停止 Axum 服务器 (仅逻辑停止，不杀死进程)
    if let Some(instance) = instance_lock.take() {
        instance.token_manager.abort_background_tasks().await;
        instance.axum_server.set_running(false).await;
        // 已移除 instance.axum_server.stop() 调用，防止杀死 Admin Server
    } else {
        let admin_lock = state.admin_server.read().await;
        let stopped_admin = if let Some(admin) = admin_lock.as_ref() {
            let running = *admin.axum_server.is_running.read().await;
            if running {
                admin
                    .axum_server
                    .token_manager
                    .abort_background_tasks()
                    .await;
                admin.axum_server.set_running(false).await;
                true
            } else {
                false
            }
        } else {
            false
        };
        if !stopped_admin {
            return Err("服务未运行".to_string());
        }
    }

    // [FIX desktop] 对齐 Web/Docker admin_stop_proxy_service (#1166):
    // 持久化 auto_start = false，确保重启后不会自动拉起反代服务
    match crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.auto_start = false;
    }) {
        Ok(_) => tracing::info!("[Desktop] Persisted auto_start=false to gui_config.json"),
        Err(e) => tracing::warn!("[Desktop] Failed to persist auto_start=false: {}", e),
    }

    Ok(())
}

/// 优雅关闭无头模式下的反代与管理服务（用于 SIGINT/SIGTERM）。
/// 绝不修改 `gui_config.json`（保留 `auto_start` 等持久化配置），并释放监听端口与后台任务。
pub async fn shutdown_headless_service(state: &ProxyServiceState) {
    let instance_opt = {
        let mut instance_lock = state.instance.write().await;
        instance_lock.take()
    };
    if let Some(instance) = instance_opt {
        instance.token_manager.abort_background_tasks().await;
        instance.axum_server.set_running(false).await;
    }

    let admin_opt = {
        let mut admin_lock = state.admin_server.write().await;
        admin_lock.take()
    };
    if let Some(admin) = admin_opt {
        admin
            .axum_server
            .token_manager
            .abort_background_tasks()
            .await;
        admin.axum_server.set_running(false).await;
        admin.stop().await;
    }
}

pub(crate) fn snapshot_proxy_status(state: &ProxyServiceState) -> ProxyStatus {
    // 优先检查启动标志，避免被写锁阻塞
    if state.starting.load(Ordering::SeqCst) {
        return ProxyStatus {
            running: false, // 逻辑上还没运行
            port: 0,
            base_url: "starting".to_string(), // 给前端标识
            active_accounts: 0,
        };
    }

    // 使用 try_read 避免在该命令中产生排队延迟
    let lock_res = state.instance.try_read();

    match lock_res {
        Ok(instance_lock) => match instance_lock.as_ref() {
            Some(instance) => ProxyStatus {
                running: true,
                port: instance.config.port,
                base_url: format!("http://127.0.0.1:{}", instance.config.port),
                active_accounts: instance.token_manager.len(),
            },
            None => {
                if let Ok(admin_lock) = state.admin_server.try_read() {
                    if let Some(admin) = admin_lock.as_ref() {
                        let running = admin
                            .axum_server
                            .is_running
                            .try_read()
                            .map(|g| *g)
                            .unwrap_or(false);
                        if running {
                            return ProxyStatus {
                                running: true,
                                port: admin.axum_server.port,
                                base_url: format!("http://127.0.0.1:{}", admin.axum_server.port),
                                active_accounts: admin.axum_server.token_manager.len(),
                            };
                        }
                    }
                }
                ProxyStatus {
                    running: false,
                    port: 0,
                    base_url: String::new(),
                    active_accounts: 0,
                }
            }
        },
        Err(_) => {
            // 如果拿不到锁，说明正在进行写操作（可能是正在启动或停止中）
            ProxyStatus {
                running: false,
                port: 0,
                base_url: "busy".to_string(),
                active_accounts: 0,
            }
        }
    }
}

/// 获取反代服务状态
#[tauri::command]
pub async fn get_proxy_status(state: State<'_, ProxyServiceState>) -> Result<ProxyStatus, String> {
    Ok(snapshot_proxy_status(&state))
}

/// 获取反代服务统计
#[tauri::command]
pub async fn get_proxy_stats(state: State<'_, ProxyServiceState>) -> Result<ProxyStats, String> {
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        Ok(monitor.get_stats().await)
    } else {
        Ok(ProxyStats::default())
    }
}

/// 获取反代请求日志
#[tauri::command]
pub async fn get_proxy_logs(
    state: State<'_, ProxyServiceState>,
    limit: Option<usize>,
) -> Result<Vec<ProxyRequestLog>, String> {
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        Ok(monitor.get_logs(limit.unwrap_or(100)).await)
    } else {
        Ok(Vec::new())
    }
}

/// 设置监控开启状态
#[tauri::command]
pub async fn set_proxy_monitor_enabled(
    state: State<'_, ProxyServiceState>,
    enabled: bool,
) -> Result<(), String> {
    let _publication = crate::modules::config::lock_config_publication().await?;
    crate::modules::config::update_app_config_if(|cfg| {
        if cfg.proxy.enable_logging != enabled {
            cfg.proxy.enable_logging = enabled;
            true
        } else {
            false
        }
    })?;
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        monitor.set_enabled(enabled);
    }
    Ok(())
}

/// 设置捕获健康检查日志状态
#[tauri::command]
pub async fn set_proxy_capture_health_logs(
    state: State<'_, ProxyServiceState>,
    enabled: bool,
) -> Result<(), String> {
    let _publication = crate::modules::config::lock_config_publication().await?;
    crate::modules::config::update_app_config_if(|cfg| {
        if cfg.proxy.capture_health_logs != enabled {
            cfg.proxy.capture_health_logs = enabled;
            true
        } else {
            false
        }
    })?;
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        monitor.set_capture_health_logs(enabled);
    }
    Ok(())
}

/// 清除反代请求日志
#[tauri::command]
pub async fn clear_proxy_logs(state: State<'_, ProxyServiceState>) -> Result<(), String> {
    let monitor_lock = state.monitor.read().await;
    if let Some(monitor) = monitor_lock.as_ref() {
        monitor.clear().await;
    } else {
        tokio::task::spawn_blocking(|| {
            if let Err(e) = crate::modules::proxy_db::clear_logs() {
                tracing::error!("Failed to clear logs in DB: {}", e);
            }
        })
        .await
        .map_err(|e| format!("Spawn blocking failed: {}", e))?;
    }
    Ok(())
}

/// 清空所有思考块缓存与持久化数据 (包含 RAM 内存滑动窗口与 SQLite 数据库，但不删除任何请求日志)
#[tauri::command]
pub async fn clear_thinking_store() -> Result<usize, String> {
    // 1. 清空内存中 ThinkingStore 实例与 SignatureCache
    crate::proxy::thinking_store::ThinkingStore::global().clear();
    crate::proxy::SignatureCache::global().clear();

    // 2. 清空 SQLite 数据库中所有的 thinking_records 与 thinking_sessions
    tokio::task::spawn_blocking(crate::modules::proxy_db::clear_all_thinking_data)
        .await
        .map_err(|e| format!("Spawn blocking failed: {}", e))?
}

/// 签名缓存统计：环境预设 + L1/L2 命中、队列丢弃、pending 删除数。
#[tauri::command]
pub fn get_signature_cache_stats() -> serde_json::Value {
    serde_json::json!({
        "profile": crate::proxy::cache_profile(),
        "stats": crate::proxy::signature_cache::signature_cache_stats(),
        "thinking": crate::proxy::thinking_store::thinking_store_stats(),
    })
}

/// 仅清空签名缓存（L1 + 工具签名 SQLite），不触碰思考块与请求日志。
#[tauri::command]
pub async fn clear_signature_cache() -> Result<usize, String> {
    tokio::task::spawn_blocking(|| {
        let before = crate::proxy::signature_cache::signature_cache_stats().l1_entries;
        crate::proxy::SignatureCache::global().clear();
        before
    })
    .await
    .map_err(|e| format!("Spawn blocking failed: {}", e))
}

/// 获取当前思考块存储的记录总数
#[tauri::command]
pub async fn get_thinking_store_count() -> Result<usize, String> {
    tokio::task::spawn_blocking(crate::modules::proxy_db::get_thinking_records_count)
        .await
        .map_err(|e| format!("Spawn blocking failed: {}", e))?
}

/// 获取反代请求日志 (分页)
#[tauri::command]
pub async fn get_proxy_logs_paginated(
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<Vec<ProxyRequestLog>, String> {
    crate::modules::proxy_db::get_logs_summary(limit.unwrap_or(20), offset.unwrap_or(0))
}

/// 获取单条日志的完整详情
#[tauri::command]
pub async fn get_proxy_log_detail(
    log_id: Option<String>,
    #[allow(non_snake_case)] logId: Option<String>,
) -> Result<ProxyRequestLog, String> {
    let id = log_id
        .or(logId)
        .ok_or_else(|| "Missing log_id parameter".to_string())?;
    crate::modules::proxy_db::get_log_detail(&id)
}

/// 获取日志总数
#[tauri::command]
pub async fn get_proxy_logs_count() -> Result<u64, String> {
    crate::modules::proxy_db::get_logs_count()
}

/// 导出所有日志到指定文件
#[tauri::command]
pub async fn export_proxy_logs(file_path: String) -> Result<usize, String> {
    let logs = crate::modules::proxy_db::get_all_logs_for_export()?;
    let count = logs.len();

    let json = serde_json::to_string_pretty(&logs)
        .map_err(|e| format!("Failed to serialize logs: {}", e))?;

    std::fs::write(&file_path, json).map_err(|e| format!("Failed to write file: {}", e))?;

    Ok(count)
}

/// 导出指定的日志JSON到文件
#[tauri::command]
pub async fn export_proxy_logs_json(file_path: String, json_data: String) -> Result<usize, String> {
    // Parse to count items
    let logs: Vec<serde_json::Value> =
        serde_json::from_str(&json_data).map_err(|e| format!("Failed to parse JSON: {}", e))?;
    let count = logs.len();

    // Pretty print
    let pretty_json =
        serde_json::to_string_pretty(&logs).map_err(|e| format!("Failed to serialize: {}", e))?;

    std::fs::write(&file_path, pretty_json).map_err(|e| format!("Failed to write file: {}", e))?;

    Ok(count)
}

/// 获取带搜索条件的日志数量
#[tauri::command]
pub async fn get_proxy_logs_count_filtered(
    filter: String,
    errors_only: bool,
) -> Result<u64, String> {
    crate::modules::proxy_db::get_logs_count_filtered(&filter, errors_only)
}

/// 获取带搜索条件的分页日志
#[tauri::command]
pub async fn get_proxy_logs_filtered(
    filter: String,
    errors_only: bool,
    limit: usize,
    offset: usize,
) -> Result<Vec<crate::proxy::monitor::ProxyRequestLog>, String> {
    crate::modules::proxy_db::get_logs_filtered(&filter, errors_only, limit, offset)
}

/// 生成 API Key
#[tauri::command]
pub fn generate_api_key() -> String {
    format!("sk-{}", uuid::Uuid::new_v4().simple())
}

/// 重新加载账号（当主应用添加/删除账号时调用）
#[tauri::command]
pub async fn reload_proxy_accounts(state: State<'_, ProxyServiceState>) -> Result<usize, String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }

    let mut latest_count = 0usize;
    for tm in managers {
        // [FIX #820] Clear stale session bindings before reloading accounts
        // This ensures that after switching accounts in the UI, API requests
        // won't be routed to the previously bound (wrong) account
        tm.clear_all_sessions();
        latest_count = tm
            .load_accounts()
            .await
            .map_err(|e| format!("重新加载账号失败: {}", e))?;
    }
    Ok(latest_count)
}

/// 更新模型映射表 (热更新)
#[tauri::command]
pub async fn update_model_mapping(
    config: ProxyConfig,
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    let _publication = crate::modules::config::lock_config_publication().await?;
    let saved = crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.custom_mapping = config.custom_mapping;
        app_config.proxy.custom_mapping_expose = config.custom_mapping_expose;
    })?;
    for server in state.active_axum_servers().await {
        server.update_mapping(&saved.proxy).await;
        tracing::debug!("后端服务已接收全量模型映射配置");
    }

    Ok(())
}

/// 获取当前调度配置
#[tauri::command]
pub async fn get_proxy_scheduling_config(
    state: State<'_, ProxyServiceState>,
) -> Result<crate::proxy::sticky_config::StickySessionConfig, String> {
    if let Some(server) = state.primary_axum_server().await {
        Ok(server.token_manager.get_sticky_config().await)
    } else {
        Ok(crate::proxy::sticky_config::StickySessionConfig::default())
    }
}

/// 更新调度配置
#[tauri::command]
pub async fn update_proxy_scheduling_config(
    state: State<'_, ProxyServiceState>,
    config: crate::proxy::sticky_config::StickySessionConfig,
) -> Result<(), String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行，无法更新实时配置".to_string());
    }
    for tm in managers {
        tm.update_sticky_config(config.clone()).await;
    }
    Ok(())
}

/// 清除所有会话粘性绑定
#[tauri::command]
pub async fn clear_proxy_session_bindings(
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }
    for tm in managers {
        tm.clear_all_sessions();
    }
    Ok(())
}

// ===== [FIX #820] 固定账号模式命令 =====

/// 设置优先使用的账号（固定账号模式）
/// 传入 account_id 启用固定模式，传入 null/空字符串恢复轮询模式
#[tauri::command]
pub async fn set_preferred_account(
    state: State<'_, ProxyServiceState>,
    account_id: Option<String>,
) -> Result<(), String> {
    let _publication = crate::modules::config::lock_config_publication().await?;
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }

    // 过滤空字符串为 None
    let cleaned_id = account_id.filter(|s| !s.trim().is_empty());

    // 1. 先持久化到配置文件，避免写盘失败导致内存状态与磁盘不一致
    let persisted_id = cleaned_id.clone();
    crate::modules::config::update_app_config(|app_config| {
        app_config.proxy.preferred_account_id = persisted_id;
    })
    .map_err(|e| format!("保存配置失败: {}", e))?;

    // 2. 更新内存状态
    for tm in managers {
        tm.set_preferred_account(cleaned_id.clone()).await;
    }

    if let Some(ref id) = cleaned_id {
        tracing::info!(
            "🔒 [FIX #820] Fixed account mode enabled and persisted: {}",
            id
        );
    } else {
        tracing::info!("🔄 [FIX #820] Round-robin mode enabled and persisted");
    }

    Ok(())
}

/// 获取当前优先使用的账号ID
#[tauri::command]
pub async fn get_preferred_account(
    state: State<'_, ProxyServiceState>,
) -> Result<Option<String>, String> {
    if let Some(server) = state.primary_axum_server().await {
        Ok(server.token_manager.get_preferred_account().await)
    } else {
        Ok(None)
    }
}

/// 清除指定账号的限流记录
#[tauri::command]
pub async fn clear_proxy_rate_limit(
    state: State<'_, ProxyServiceState>,
    account_id: String,
) -> Result<bool, String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }
    let mut cleared = false;
    for tm in managers {
        if tm.clear_rate_limit(&account_id) {
            cleared = true;
        }
    }
    Ok(cleared)
}

/// 清除所有限流记录
#[tauri::command]
pub async fn clear_all_proxy_rate_limits(
    state: State<'_, ProxyServiceState>,
) -> Result<(), String> {
    let managers = state.active_token_managers().await;
    if managers.is_empty() {
        return Err("服务未运行".to_string());
    }
    for tm in managers {
        tm.clear_all_rate_limits();
    }
    Ok(())
}

/// 触发所有代理的健康检查，并返回更新后的配置
#[tauri::command]
pub async fn check_proxy_health(
    state: State<'_, ProxyServiceState>,
) -> Result<ProxyPoolConfig, String> {
    if let Some(server) = state.primary_axum_server().await {
        let pool_state = server.proxy_pool_state.clone();
        let manager = crate::proxy::proxy_pool::ProxyPoolManager::new(pool_state.clone());

        manager.health_check().await?;

        // Return the updated config from memory
        let config = pool_state.read().await;
        Ok(config.clone())
    } else {
        Err("服务未运行".to_string())
    }
}

/// 获取当前内存中的代理池状态（若反代未运行，回退读取已保存的磁盘配置）
#[tauri::command]
pub async fn get_proxy_pool_config(
    state: State<'_, ProxyServiceState>,
) -> Result<ProxyPoolConfig, String> {
    if let Some(server) = state.primary_axum_server().await {
        let config = server.proxy_pool_state.read().await;
        Ok(config.clone())
    } else {
        crate::modules::config::load_app_config()
            .map(|c| c.proxy.proxy_pool)
            .map_err(|e| format!("加载代理池配置失败: {}", e))
    }
}

/// 获取日志数据库占用的磁盘大小 (字节)
#[tauri::command]
pub async fn get_proxy_db_disk_size() -> Result<u64, String> {
    crate::modules::proxy_db::get_proxy_db_disk_bytes()
}

/// 测试模型连通性与预热检测
#[tauri::command]
pub async fn test_model_connectivity(
    state: State<'_, ProxyServiceState>,
    model: String,
    target_account_id: Option<String>,
) -> Result<crate::proxy::handlers::warmup::WarmupResponse, String> {
    let port = if let Some(server) = state.primary_axum_server().await {
        if *server.is_running.read().await {
            server.port
        } else {
            return Err("反代服务未运行，请先在代理页面启动反代服务".to_string());
        }
    } else {
        return Err("反代服务未运行，请先在代理页面启动反代服务".to_string());
    };

    let accounts = crate::modules::account::list_accounts().unwrap_or_default();

    let (chosen_account, token, pid) = if let Some(acc_id) = target_account_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        let acc = accounts
            .iter()
            .find(|a| a.id == acc_id)
            .cloned()
            .ok_or_else(|| "未找到指定的账号".to_string())?;
        let (t, p) = crate::modules::quota::get_valid_token_for_warmup(&acc).await?;
        (acc, t, p)
    } else {
        // 自动调度探活严格遵循反代启用状态，避免已禁用账号在“自动调度”下仍返回 200
        let probe = crate::modules::probe::pick_auto_probe_account(&accounts, &model, false)
            .await
            .map_err(|e| e.to_string())?;
        (probe.account, probe.access_token, probe.project_id)
    };

    let warmup_url = format!("http://127.0.0.1:{}/internal/warmup", port);
    let body = serde_json::json!({
        "email": chosen_account.email,
        "model": model,
        "access_token": token,
        "project_id": pid,
        "account_id": chosen_account.id,
        "probe_intent": true
    });

    let client = rquest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .no_proxy()
        .build()
        .map_err(|e| format!("创建客户端失败: {}", e))?;

    let resp = client
        .post(&warmup_url)
        .header("Content-Type", "application/json")
        .header(
            crate::proxy::middleware::auth::INTERNAL_TOKEN_HEADER,
            crate::proxy::middleware::auth::internal_process_token(),
        )
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("发送预热检测请求失败: {}", e))?;

    let result = resp
        .json::<crate::proxy::handlers::warmup::WarmupResponse>()
        .await
        .map_err(|e| format!("解析预热检测结果失败: {}", e))?;

    Ok(result)
}

/// 获取当前生效的官方 Hub 指纹信息
#[tauri::command]
pub async fn get_hub_fingerprint() -> Result<crate::modules::hub_version::HubFingerprint, String> {
    Ok(crate::modules::hub_version::get_current_hub_fingerprint())
}

/// 官方 Hub 版本更新提示（仅提示，**不改变**出站指纹）
#[derive(serde::Serialize)]
pub struct HubUpdateStatus {
    /// 当前硬编码校准版本
    pub current: String,
    /// 官方最新版本（探测失败为 None）
    pub latest: Option<String>,
    /// 官方是否存在比校准值更新的版本
    pub update_available: bool,
}

/// 检查官方 Hub 是否发布了比当前校准基线更新的版本。
///
/// 仅供前端启动时的小提示使用：出站 UA 仍使用硬编码的版本 + CL 配对，
/// 因为 CL 无法从任何公开端点获取，自动跟随版本号只会造成版本/CL 不一致。
#[tauri::command]
pub async fn check_hub_update() -> HubUpdateStatus {
    let current = crate::modules::hub_version::get_current_hub_fingerprint().version;
    let latest = if crate::modules::hub_version::current_hub_platform() == "linux" {
        crate::modules::hub_version::fetch_latest_linux_hub_version(false).await
    } else {
        crate::modules::hub_version::fetch_remote_hub_release()
            .await
            .map(|release| release.version)
    };
    let update_available = latest.as_deref().is_some_and(|latest_version| {
        crate::constants::compare_semver(latest_version, &current) == std::cmp::Ordering::Greater
    });

    HubUpdateStatus {
        current,
        latest,
        update_available,
    }
}

/// 当前生效的首字节（TTFT）预算（秒）
///
/// 前端不再自行维护 150 / 210 / +45 / +60 / -30 一组常量，
/// 统一由后端 `upstream::client::calculate_first_byte_wait_secs` 计算后下发。
#[derive(serde::Serialize)]
pub struct FirstByteTimeouts {
    /// 常规文本
    pub text: u64,
    /// 图片
    pub image: u64,
    /// 视频
    pub video: u64,
    /// 辅助接口（标题生成等）
    pub aux: u64,
    /// 基准硬上限
    pub cap: u64,
}

/// 单个 body 样本在当前配置下实际生效的上传预算。
#[derive(serde::Serialize)]
pub struct EffectiveTimeoutSample {
    pub label: String,
    pub body_len: usize,
    pub upload_budget_secs: u64,
    pub large_body: bool,
    pub endpoint_attempt_limit: usize,
}

/// 超时配置的“配置值 + 生效值 + 来源”快照，供前端显示单一真源。
#[derive(serde::Serialize)]
pub struct EffectiveTimeoutConfig {
    pub upload: crate::proxy::config::UploadTimeoutConfig,
    pub stream: crate::proxy::config::StreamTimeoutConfig,
    /// 被环境变量覆盖的字段名（用于前端提示“界面值 ≠ 生效值”）。
    pub env_overridden: Vec<String>,
    pub samples: Vec<EffectiveTimeoutSample>,
    pub global_budget_secs: u64,
    pub replay_guard_threshold_mb: u64,
}

#[tauri::command]
pub fn get_effective_timeout_config() -> EffectiveTimeoutConfig {
    use crate::proxy::upstream::client::{
        current_upload_throughput_bps, PayloadMediaKind, UpstreamClient,
    };

    let upload = crate::proxy::get_upload_timeout_config();
    let stream = crate::proxy::get_stream_timeout_config();
    let observed = current_upload_throughput_bps();

    let env_keys = [
        ("ANTIGRAVITY_TIMEOUT_CONNECT_SECS", "connect_secs"),
        ("ANTIGRAVITY_TIMEOUT_UPLOAD_MIN_MBPS", "min_upload_mbps"),
        (
            "ANTIGRAVITY_TIMEOUT_UPLOAD_EXTRA_WAIT_RATIO",
            "extra_wait_ratio",
        ),
        ("ANTIGRAVITY_TIMEOUT_UPLOAD_STALL_SECS", "stall_secs"),
        (
            "ANTIGRAVITY_TIMEOUT_LARGE_BODY_MB",
            "large_body_threshold_mb",
        ),
        (
            "ANTIGRAVITY_TIMEOUT_LARGE_BODY_ENDPOINT_ATTEMPTS",
            "large_body_endpoint_attempts",
        ),
        ("ANTIGRAVITY_TIMEOUT_TTFT_SECS", "initial_ttft_secs"),
        ("ANTIGRAVITY_TIMEOUT_TRANSITION_SECS", "transition_secs"),
        (
            "ANTIGRAVITY_TIMEOUT_STREAMING_SECS",
            "streaming_sliding_secs",
        ),
        (
            "ANTIGRAVITY_TIMEOUT_STREAMING_SLIDING_SECS",
            "streaming_sliding_secs",
        ),
        (
            "ANTIGRAVITY_GATEWAY_REQUEST_BUDGET_SECS",
            "gateway_request_budget_secs",
        ),
    ];
    let mut env_overridden: Vec<String> = env_keys
        .iter()
        .filter(|(key, _)| std::env::var(*key).is_ok())
        .map(|(_, field)| (*field).to_string())
        .collect();
    env_overridden.dedup();
    if [
        "ABV_ALLOW_EXTENDED_TTFT_BUDGET",
        "ANTIGRAVITY_ALLOW_EXTENDED_TTFT_BUDGET",
    ]
    .iter()
    .any(|key| {
        std::env::var(key).ok().is_some_and(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on" | "0" | "false" | "no" | "off"
            )
        })
    }) {
        env_overridden.push("allow_extended_ttft_budget".to_string());
    }
    if ["ABV_HTTP2_KEEPALIVE", "ANTIGRAVITY_HTTP2_KEEPALIVE"]
        .iter()
        .any(|key| {
            std::env::var(key).ok().is_some_and(|raw| {
                matches!(
                    raw.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on" | "0" | "false" | "no" | "off"
                )
            })
        })
    {
        env_overridden.push("http2_keepalive_enabled".to_string());
    }

    let samples = [
        ("512KB", 512 * 1024usize),
        ("1MB", 1024 * 1024usize),
        ("2MB", 2 * 1024 * 1024usize),
        ("8MB", 8 * 1024 * 1024usize),
        ("47MB", 47 * 1024 * 1024usize),
    ]
    .into_iter()
    .map(|(label, body_len)| {
        let plan = UpstreamClient::plan_upstream_timeouts_with_observed(
            PayloadMediaKind::TextChat,
            body_len,
            &upload,
            observed,
        );
        EffectiveTimeoutSample {
            label: label.to_string(),
            body_len,
            upload_budget_secs: plan.upload_budget_secs,
            large_body: plan.large_body,
            endpoint_attempt_limit: plan.endpoint_attempt_limit,
        }
    })
    .collect();

    EffectiveTimeoutConfig {
        upload,
        stream,
        env_overridden,
        samples,
        global_budget_secs: crate::proxy::pipeline::budget::gateway_request_budget_secs(),
        replay_guard_threshold_mb: (crate::proxy::pipeline::budget::replay_guard_threshold_bytes()
            / (1024 * 1024)) as u64,
    }
}

#[tauri::command]
pub fn get_effective_first_byte_timeouts() -> FirstByteTimeouts {
    use crate::proxy::upstream::client::{PayloadMediaKind, UpstreamClient};

    let upload_cfg = crate::proxy::get_upload_timeout_config();
    let stream_cfg = crate::proxy::get_stream_timeout_config();
    let calc = |kind: PayloadMediaKind| {
        UpstreamClient::calculate_first_byte_wait_secs(kind, 0, &upload_cfg, &stream_cfg, 0, false)
    };

    let cap = crate::proxy::pipeline::budget::effective_first_byte_caps_for(
        &stream_cfg,
        crate::proxy::pipeline::budget::env_gateway_request_budget_secs(),
    )
    .0;

    FirstByteTimeouts {
        text: calc(PayloadMediaKind::TextChat),
        image: calc(PayloadMediaKind::Image),
        video: calc(PayloadMediaKind::Video),
        aux: calc(PayloadMediaKind::Other),
        cap,
    }
}

/// 强制探测官方远程更新源并返回最新 Hub 指纹信息
#[tauri::command]
pub async fn detect_remote_hub_fingerprint(
    custom_version: Option<String>,
    custom_cl: Option<String>,
    hub_platform: Option<String>,
) -> Result<crate::modules::hub_version::HubFingerprint, String> {
    let fp = crate::modules::hub_version::detect_and_update_hub_fingerprint_with(
        custom_version.as_deref(),
        custom_cl.as_deref(),
        hub_platform.as_deref(),
        true,
    )
    .await;

    Ok(fp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn proxy_service_state_helpers_cover_admin_only_and_deduplicate() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let temp_dir =
            std::env::temp_dir().join(format!("abv_proxy_state_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let mut config = ProxyConfig::default();
        config.port = port;
        let tm = Arc::new(TokenManager::new(temp_dir.clone()));
        let monitor = Arc::new(ProxyMonitor::new_for_test(16));
        let (axum_server, server_handle) = crate::proxy::AxumServer::start(
            "127.0.0.1".to_string(),
            port,
            tm.clone(),
            config.custom_mapping.clone(),
            config.request_timeout,
            config.upstream_proxy.clone(),
            config.user_agent_override.clone(),
            crate::proxy::ProxySecurityConfig::from_proxy_config(&config),
            monitor,
            config.experimental.clone(),
            config.debug_logging.clone(),
            crate::modules::integration::SystemManager::Headless,
            Arc::new(crate::commands::cloudflared::CloudflaredState::new()),
            config.proxy_pool.clone(),
            config.only_raw_quota_models,
            config.image_scheduler.clone(),
            config.text_scheduler,
        )
        .await
        .expect("AxumServer::start on ephemeral port");

        let state = ProxyServiceState::new();
        {
            let mut admin_lock = state.admin_server.write().await;
            *admin_lock = Some(AdminServerInstance {
                axum_server: axum_server.clone(),
                server_handle,
            });
        }

        // 1. admin_server present but is_running=false, instance=None
        assert!(!snapshot_proxy_status(&state).running);
        assert_eq!(state.active_token_managers().await.len(), 1);
        assert!(state.primary_axum_server().await.is_some());

        // 2. Web/Headless starts service via admin_server while instance stays None
        axum_server.set_running(true).await;
        let status = snapshot_proxy_status(&state);
        assert!(status.running);
        assert_eq!(status.port, port);
        assert_eq!(status.active_accounts, 0);

        // 3. When instance shares the same TokenManager (including 0-account startup),
        // helpers deduplicate to 1 manager and keep running=true with active_accounts=0.
        {
            let mut inst_lock = state.instance.write().await;
            *inst_lock = Some(ProxyServiceInstance {
                config: config.clone(),
                token_manager: tm.clone(),
                axum_server: axum_server.clone(),
            });
        }
        assert_eq!(state.active_token_managers().await.len(), 1);
        let status_with_inst = snapshot_proxy_status(&state);
        assert!(status_with_inst.running);
        assert_eq!(status_with_inst.active_accounts, 0);

        if let Some(admin) = state.admin_server.write().await.take() {
            admin.stop().await;
        }
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn ensure_admin_server_rebinds_when_port_changes() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        let prev_data_dir = std::env::var("ABV_DATA_DIR").ok();
        let temp_dir =
            std::env::temp_dir().join(format!("abv_admin_rebind_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::env::set_var("ABV_DATA_DIR", &temp_dir);

        let l1 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port1 = l1.local_addr().unwrap().port();
        drop(l1);

        let l2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port2 = l2.local_addr().unwrap().port();
        drop(l2);

        let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let occupied_port = occupied.local_addr().unwrap().port();

        let state = ProxyServiceState::new();
        let cf_state = Arc::new(crate::commands::cloudflared::CloudflaredState::new());

        let mut cfg = ProxyConfig::default();
        cfg.port = port1;
        ensure_admin_server(
            cfg.clone(),
            &state,
            crate::modules::integration::SystemManager::Headless,
            cf_state.clone(),
        )
        .await
        .expect("start admin server on port1");

        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port1))
            .await
            .is_ok());

        // Failed rebind onto occupied port must preserve existing server on port1
        cfg.port = occupied_port;
        let failed_rebind = ensure_admin_server(
            cfg.clone(),
            &state,
            crate::modules::integration::SystemManager::Headless,
            cf_state.clone(),
        )
        .await;
        assert!(failed_rebind.is_err());
        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", port1))
                .await
                .is_ok(),
            "old listener must remain reachable after failed rebind"
        );
        drop(occupied);

        // Rebind to port2
        cfg.port = port2;
        ensure_admin_server(
            cfg,
            &state,
            crate::modules::integration::SystemManager::Headless,
            cf_state,
        )
        .await
        .expect("rebind admin server to port2");

        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", port2))
                .await
                .is_ok(),
            "new port2 must accept connections"
        );
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port1)).is_ok(),
            "old port1 must be released after rebind"
        );

        let admin_opt = state.admin_server.write().await.take();
        if let Some(admin) = admin_opt {
            admin.stop().await;
        }

        if let Some(prev) = prev_data_dir {
            std::env::set_var("ABV_DATA_DIR", prev);
        } else {
            std::env::remove_var("ABV_DATA_DIR");
        }
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn proxy_start_retries_after_initial_bind_failure() {
        const ISOLATED_DIR: &str = "AM_TEST_PROXY_START_RETRY_DIR";
        let Some(data_dir) = std::env::var_os(ISOLATED_DIR) else {
            let temp = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "commands::proxy::tests::proxy_start_retries_after_initial_bind_failure",
                ])
                .env(ISOLATED_DIR, temp.path())
                .env("ABV_DATA_DIR", temp.path())
                .output()
                .expect("run isolated proxy startup test");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        assert_eq!(std::env::var_os("ABV_DATA_DIR"), Some(data_dir));

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(15), async {
                    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                    let port = occupied.local_addr().unwrap().port();
                    let cfg = ProxyConfig {
                        port,
                        allow_lan_access: false,
                        ..ProxyConfig::default()
                    };
                    let state = ProxyServiceState::new();
                    let system = crate::modules::integration::SystemManager::Headless;
                    let cf = Arc::new(crate::commands::cloudflared::CloudflaredState::new());

                    let result = internal_start_proxy_service(
                        cfg.clone(),
                        &state,
                        system.clone(),
                        cf.clone(),
                    )
                    .await;
                    assert!(result.is_err(), "occupied port must reject startup");
                    assert!(!snapshot_proxy_status(&state).running);
                    assert!(state.admin_server.read().await.is_none());

                    drop(occupied);
                    let started = internal_start_proxy_service(cfg, &state, system, cf)
                        .await
                        .expect("retry after releasing the port must start the proxy");
                    assert!(started.running);
                    assert_eq!(started.port, port);
                    let response = reqwest::Client::builder()
                        .no_proxy()
                        .build()
                        .unwrap()
                        .get(format!("http://127.0.0.1:{port}/health"))
                        .send()
                        .await
                        .expect("running proxy must answer HTTP");
                    assert_eq!(response.status(), reqwest::StatusCode::OK);

                    shutdown_headless_service(&state).await;
                    assert!(!snapshot_proxy_status(&state).running);
                })
                .await
                .expect("proxy startup, retry, and shutdown must finish");
            });
    }

    #[tokio::test]
    async fn test_shutdown_headless_service_does_not_mutate_auto_start() {
        let _config_guard = crate::proxy::config::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _env_guard = crate::modules::account::SHARED_TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        struct EnvRestore(Option<String>, std::path::PathBuf);
        impl Drop for EnvRestore {
            fn drop(&mut self) {
                if let Some(ref prev) = self.0 {
                    std::env::set_var("ABV_DATA_DIR", prev);
                } else {
                    std::env::remove_var("ABV_DATA_DIR");
                }
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }
        let prev_data_dir = std::env::var("ABV_DATA_DIR").ok();
        let temp_dir = std::env::temp_dir().join(format!(
            "ag_headless_shutdown_test_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let mut app_cfg = crate::models::AppConfig::new();
        app_cfg.proxy.auto_start = true;
        // Seed gui_config.json BEFORE publishing temp_dir via ABV_DATA_DIR so no concurrent
        // reader can observe an empty data dir and initialize default auto_start=false.
        std::fs::write(
            temp_dir.join("gui_config.json"),
            serde_json::to_string_pretty(&app_cfg).expect("serialize seeded config"),
        )
        .expect("write seeded config");
        let _restore = EnvRestore(prev_data_dir, temp_dir.clone());
        std::env::set_var("ABV_DATA_DIR", &temp_dir);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let mut cfg = ProxyConfig::default();
        cfg.port = port;
        cfg.allow_lan_access = false;

        let state = ProxyServiceState::new();
        let cf_state = Arc::new(crate::commands::cloudflared::CloudflaredState::new());
        ensure_admin_server(
            cfg.clone(),
            &state,
            crate::modules::integration::SystemManager::Headless,
            cf_state,
        )
        .await
        .expect("start admin server");

        // Populate state.instance (matching internal_start_proxy_service) so shutdown_headless_service
        // exercises both the instance_opt and admin_opt teardown paths.
        let axum_server = {
            let admin_lock = state.admin_server.read().await;
            admin_lock.as_ref().unwrap().axum_server.clone()
        };
        axum_server.set_running(true).await;
        {
            let mut instance_lock = state.instance.write().await;
            *instance_lock = Some(ProxyServiceInstance {
                config: cfg,
                token_manager: axum_server.token_manager.clone(),
                axum_server: axum_server.clone(),
            });
        }
        assert!(state.instance.read().await.is_some());
        assert!(*axum_server.is_running.read().await);

        assert!(
            tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok(),
            "listener should accept connections before shutdown"
        );

        shutdown_headless_service(&state).await;

        assert!(state.admin_server.read().await.is_none());
        assert!(state.instance.read().await.is_none());
        assert!(
            !*axum_server.is_running.read().await,
            "shutdown_headless_service must mark axum_server as not running"
        );
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_ok(),
            "listener port must be released after headless shutdown"
        );
        let after_cfg = crate::modules::config::load_app_config().expect("reload config");
        assert!(
            after_cfg.proxy.auto_start,
            "shutdown_headless_service must not overwrite auto_start in gui_config.json"
        );
    }
}
