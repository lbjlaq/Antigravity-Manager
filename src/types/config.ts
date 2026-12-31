export interface UpstreamProxyConfig {
    enabled: boolean;
    url: string;
    use_system_proxy?: boolean;
}

export type ModelBindingPolicy = 'exclusive' | 'priority';

export interface ModelAccountBinding {
    id: string;
    pattern: string;
    account_ids: string[];
    policy: ModelBindingPolicy;
    enabled: boolean;
}

export interface ProxyConfig {
    enabled: boolean;
    model_bindings?: ModelAccountBinding[];
    allow_lan_access?: boolean;
    auth_mode?: 'off' | 'strict' | 'all_except_health' | 'auto';
    port: number;
    api_key: string;
    admin_password?: string;
    auto_start: boolean;
    custom_mapping?: Record<string, string>;
    custom_mapping_expose?: Record<string, boolean>;
    builtin_mapping_version?: number;
    request_timeout: number;
    enable_logging: boolean;
    capture_health_logs?: boolean;
    log_retention?: LogRetentionConfig;
    internal_error_log_retention?: InternalErrorLogRetentionConfig;
    debug_logging?: DebugLoggingConfig;
    upstream_proxy: UpstreamProxyConfig;
    preferred_account_id?: string | null;
    scheduling?: StickySessionConfig;
    experimental?: ExperimentalConfig;
    user_agent_override?: string;
    saved_user_agent?: string;
    hub_version?: string;
    hub_cl?: string;
    hub_platform?: 'windows' | 'linux';
    thinking_budget?: ThinkingBudgetConfig;
    global_system_prompt?: GlobalSystemPromptConfig;
    prompt_rewrite?: PromptRewriteConfig;
    image_thinking_mode?: 'enabled' | 'disabled'; // [NEW] 图像思维模式开关
    only_raw_quota_models?: boolean; // [NEW] 是否只暴露真实配额模型
    hide_unlisted_official_models?: boolean; // [Issue #4358] 隐藏/禁止调用官方客户端未展示模型
    blocked_models?: string[]; // [Issue #4358] 自定义隐藏/禁止调用模型黑名单
    proxy_pool?: ProxyPoolConfig;
    multimodal?: MultimodalConfig;
    stream_timeouts?: StreamTimeoutConfig;
    upload_timeouts?: UploadTimeoutConfig;
    text_scheduler?: TextSchedulerConfig;
    qos_auto_jail?: boolean; // [NEW] 遇到限流账号自动进小黑屋 (QoS 降速熔断)
}

export interface TextSchedulerConfig {
    per_account_concurrency?: number;
    per_account_rpm?: number;
    per_account_model_rpm?: number;
    saturation_wait_seconds?: number;
}

export interface UploadTimeoutConfig {
    connect_secs?: number;
    min_upload_mbps?: number;
    extra_wait_ratio?: number;
    stall_secs?: number;
    /** @deprecated 已合并进 StreamTimeoutConfig.initial_ttft_secs；新代码不要再读写。 */
    header_wait_secs?: number;
    large_body_threshold_mb?: number;
    large_body_endpoint_attempts?: number;
    http2_keepalive_enabled?: boolean;
}

export interface StreamTimeoutConfig {
    initial_ttft_secs?: number;
    transition_secs?: number;
    streaming_sliding_secs?: number;
    gateway_request_budget_secs?: number;
    allow_extended_ttft_budget?: boolean;
}

export interface MultimodalConfig {
    enable_sliding_window?: boolean;
    strategy?: 'count' | 'memory';
    max_fresh_images?: number;
    strip_remote_urls?: boolean;
    max_total_image_mb?: number;
}

export interface LogRetentionConfig {
    max_body_age_hours: number;
    max_storage_gb: number;
    max_disk_mb?: number;
    max_rows: number;
    max_age_days?: number;
}

export interface InternalErrorLogRetentionConfig {
    max_storage_mb: number;
}


// ============================================================================
// Thinking Budget 配置 (控制 AI 深度思考时的 Token 预算)
// ============================================================================

/** 思考预算控制权归属（仅兼容旧配置；运行期强制 gateway） */
export type ThinkingControlSource = 'gateway' | 'client';

/** Thinking Budget 处理模式 */
export type ThinkingBudgetMode = 'default' | 'custom' | 'auto' | 'passthrough' | 'adaptive';

/** Thinking Effort 等级 (仅 adaptive 模式) */
export type ThinkingEffort = 'low' | 'medium' | 'high';

/** 客户端思考模式映射源键 */
export type ThinkingModeSourceKey =
    | 'default'
    | 'off'
    | 'minimal'
    | 'low'
    | 'medium'
    | 'high'
    | 'xhigh'
    | 'max';

/** 网关侧思考模式映射目标档位 */
export type ThinkingModeTargetValue =
    | 'auto'
    | 'off'
    | 'minimal'
    | 'low'
    | 'medium'
    | 'high'
    | 'xhigh';

/** 跨协议思考模式映射配置 */
export interface ThinkingModeMappingConfig {
    /** 是否启用跨协议思考模式映射 */
    enabled: boolean;
    /** 是否允许显式映射强度覆盖具名档位后缀模型（如 -high -> -xhigh） */
    override_suffixed_models: boolean;
    /** 客户端源模式 -> 网关目标档位映射表 */
    rules: Record<string, ThinkingModeTargetValue | string>;
}

/**
 * Thinking Budget 配置。
 *
 * 官方模型目录已收录的模型完全由官方 thinkingBudget / thinkingLevel 驱动；
 * 这里的数值仅作为「官方目录未收录的实验模型」的兜底，且需 mode = 'custom'。
 * 设置界面已不再暴露这些字段，保留仅为兼容旧配置 round-trip。
 */
export interface ThinkingBudgetConfig {
    /** 控制权大选择（仅兼容旧配置；运行期强制 gateway） */
    control_source?: ThinkingControlSource;

    /** 跨协议思考模式映射配置 */
    mode_mapping?: ThinkingModeMappingConfig;

    // --- Gemini Flash 系列（仅官方未收录模型生效；-1 = 自适应）---
    flash_mode?: ThinkingBudgetMode;
    flash_low?: number;
    flash_medium?: number;
    flash_high?: number;
    flash_tiered?: number;

    // --- Gemini Pro 系列（仅官方未收录模型生效；-1 = 自适应）---
    pro_mode?: ThinkingBudgetMode;
    pro_low?: number;
    pro_high?: number;

    // --- Claude 系列（仅官方未收录模型生效；-1 = 自适应）---
    claude_mode?: ThinkingBudgetMode;
    claude_budget?: number;
    claude_low?: number;
    claude_medium?: number;
    claude_high?: number;

    // --- 旧版兼容字段（仅 custom 模式 + 官方未收录模型生效）---
    mode?: ThinkingBudgetMode;
    /** 历史单值；24576 为「未设置」哨兵 */
    custom_value?: number;
    effort?: ThinkingEffort;
    custom_low?: number;
    custom_medium?: number;
    custom_high?: number;
    custom_tiered?: number;
}

// ============================================================================
// 全局系统提示词配置
// ============================================================================

/** 全局系统提示词配置 */
export interface GlobalSystemPromptConfig {
    /** 是否启用 */
    enabled: boolean;
    /** 提示词内容 */
    content: string;
}

/** 提示词与工具清洗规则的作用范围 */
export type PromptRewriteScope = 'all' | 'prompt' | 'tools';

/** 风控提示词清理规则（行式：匹配内容 → 替换为） */
export interface PromptRewriteRule {
    /** 稳定 ID */
    id: string;
    /** 匹配内容：支持 * 通配符（同一行内任意字符）与 \n / \t / \\ 转义 */
    pattern: string;
    /** 替换内容：留空表示删除匹配内容 */
    replacement: string;
    /** 规则作用范围：'all' (全部) | 'prompt' (仅系统提示词) | 'tools' (仅工具声明描述) */
    scope?: PromptRewriteScope;
    /** 是否启用 */
    enabled: boolean;
}

/** 风控提示词清理方案 */
export interface PromptRewriteConfig {
    enabled: boolean;
    /** 是否启用内置身份归一化（默认 true） */
    normalize_identity?: boolean;
    /** 系统提示词隐身侧载模式：'auto' (非官方身份自动侧载) | 'always' (总是侧载) | 'off' (关闭) */
    sideload_mode?: 'auto' | 'always' | 'off';
    /** 是否对 tools[].description 深度执行脱敏与自定义规则清洗（默认 true） */
    sanitize_tools_description?: boolean;
    rules: PromptRewriteRule[];
}

/** 官方推荐风控预设规则集（经过生产环境与 WAF 实测验证） */
export const RECOMMENDED_PROMPT_REWRITE_PRESETS: PromptRewriteRule[] = [
    {
        id: "preset-opencode",
        pattern: "You are an AI agent running in OpenCode*",
        replacement: "",
        scope: "prompt",
        enabled: true,
    },
    {
        id: "preset-claude-code-agent",
        pattern: "You are an interactive agent that helps users with software engineering tasks*",
        replacement: "",
        scope: "prompt",
        enabled: true,
    },
    {
        id: "preset-opencode-session-move",
        pattern: "*tools.opencode.session*move*",
        replacement: "tools.opencode.session_relocate",
        scope: "all",
        enabled: true,
    },
    {
        id: "preset-dsh-identity",
        pattern: "You are an AI agent powered by DeepSeek Harness*",
        replacement: "",
        scope: "prompt",
        enabled: true,
    },
    {
        id: "preset-dsh-model",
        pattern: "You are a coding agent powered by *gemini*",
        replacement: "",
        scope: "prompt",
        enabled: true,
    },
    {
        id: "preset-dsh-browser-context",
        pattern: "*The browser provides no implicit DOM, route, or screenshot context*",
        replacement: "The browser exposes no DOM tree, route list, or page screenshot context",
        scope: "prompt",
        enabled: true,
    },
    {
        id: "preset-workbuddy",
        pattern: "*WorkBuddy*",
        replacement: "",
        scope: "all",
        enabled: true,
    },
    {
        id: "preset-workbuddy-powered-by",
        pattern: "*This conversation is powered by *",
        replacement: "Selected model: ",
        scope: "prompt",
        enabled: true,
    },
    {
        id: "preset-codex-desktop-context",
        pattern: "*# Codex desktop context*",
        replacement: "# Desktop application context",
        scope: "prompt",
        enabled: true,
    },
    {
        id: "preset-codex-as-role",
        pattern: "*as Codex:*",
        replacement: "as an assistant:",
        scope: "prompt",
        enabled: true,
    },
    {
        id: "preset-codex-intro",
        pattern: "*the codex cli is an open*source project*",
        replacement: "",
        scope: "prompt",
        enabled: true,
    },
    {
        id: "preset-anthropic-billing",
        pattern: "*x-anthropic-billing-header:*",
        replacement: "",
        scope: "prompt",
        enabled: true,
    },
];

export interface DebugLoggingConfig {
    enabled: boolean;
    output_dir?: string;
    max_storage_mb?: number;
    retention_days?: number;
}

export type SchedulingMode = 'CacheFirst' | 'Balance' | 'PerformanceFirst';
export type AffinityScope = 'session' | 'api_key';

export interface StickySessionConfig {
    mode: SchedulingMode;
    max_wait_seconds: number;
    request_429_grace_ms?: number;
    max_spillover_accounts?: number;
    affinity_scope?: AffinityScope;
    cache_settling_delay_ms?: number;
}

export interface ScheduledWarmupConfig {
    enabled: boolean;
    monitored_models: string[];
}

export interface QuotaProtectionConfig {
    enabled: boolean;
    threshold_percentage: number; // 1-99
    monitored_models: string[];
}

export interface PinnedQuotaModelsConfig {
    models: string[];
}

export interface ExperimentalConfig {
    enable_usage_scaling: boolean;
    payload_storage_mode?: 'simple' | 'full';
    request_type_mode?: 'agent' | 'standard' | 'none';
    auto_ban_probe_on_quota?: boolean;
    log_retention_days?: number;
    thinking_store_enabled?: boolean;
    thinking_retention_days?: number;
    thinking_max_memory_turns?: number;
    enable_cowork_auto_compact?: boolean;
    cowork_compact_threshold?: number;
    enable_cowork_manual_compact?: boolean;
    enable_global_compaction_strip?: boolean;
}

export interface CircuitBreakerConfig {
    enabled: boolean;
    backoff_steps: number[];
    lock_on_zero_quota?: boolean;
}

export interface ClassicAutoSwitchConfig {
    enabled: boolean;
    threshold_percentage: number;
    monitored_models: string[];
    targets?: string[];
}

export interface AppConfig {
    config_revision?: number;
    language: string;
    theme: string;
    auto_refresh: boolean;
    refresh_interval: number;
    idle_refresh_interval?: number | null;
    /** 启动完成、账号加载就绪后异步刷新一次全部配额 */
    startup_refresh?: boolean;
    /** 批量配额刷新与启动探测时的同时探测账号数（滑动窗口容量），默认 5，范围 1~20 */
    refresh_concurrency?: number;
    /** 全量配额刷新的滑动窗口延迟（秒）；账号完成后等待该时间再让位给下一个账号 */
    refresh_slide_delay_secs?: number;
    auto_sync: boolean;
    sync_interval: number;
    auto_switch_classic_depleted?: boolean; // [NEW] 兼容旧版开关
    classic_auto_switch?: ClassicAutoSwitchConfig; // [NEW] 经典款配额自动热切换配置
    default_export_path?: string;
    antigravity_executable?: string; // [NEW] 手动指定的反重力程序路径
    antigravity_ide_executable?: string; // [NEW] 手动指定的 Antigravity IDE 程序路径
    antigravity_cli_executable?: string; // [NEW] 手动指定的 Antigravity CLI (agy) 路径
    antigravity_args?: string[]; // [NEW] Antigravity 启动参数
    auto_launch?: boolean; // 开机自动启动
    quiet_autostart?: boolean; // 开机自启时留在托盘。缺省视为开启
    auto_check_update?: boolean; // 自动检查更新
    update_check_interval?: number; // 更新检查间隔（小时）
    update_channel?: 'stable' | 'beta'; // 更新通道：正式版 vs 预览版
    accounts_page_size?: number; // 账号列表每页显示数量,默认 0 表示自动计算
    hidden_menu_items?: string[]; // 隐藏的菜单项路径列表
    scheduled_warmup: ScheduledWarmupConfig;
    quota_protection: QuotaProtectionConfig; // [NEW] 配额保护配置
    pinned_quota_models: PinnedQuotaModelsConfig; // [NEW] 配额关注列表
    circuit_breaker: CircuitBreakerConfig; // [NEW] 熔断器配置
    proxy: ProxyConfig;
    cloudflared: CloudflaredConfig; // [NEW] Cloudflared 配置
    lightweight_mode?: boolean; // [NEW] 轻量模式：关闭到托盘时释放 WebView
    tray_click_action?: 'mini' | 'main'; // [NEW] 托盘左键点击行为：'mini' 为弹出悬浮窗，'main' 为直接打开主控制台
    suggestion_delete_thinking_store?: boolean; // [NEW] 建议删除历史思考块缓存开关
    thinking_cleanup_dismissed?: boolean; // [NEW] 用户是否已确认/忽略该建议
    dismissed_thinking_cleanup_version?: string; // [NEW] 用户已确认或忽略建议的目标版本号
    wsl_sync_enabled?: boolean; // [NEW] 同步更新 WSL 远程环境账号登录状态
    wsl_custom_home?: string; // [NEW] 自定义 WSL 用户主目录路径（例如 \\wsl.localhost\Ubuntu\home\username）
    silent_mode?: boolean; // [NEW] 静默常驻模式：暂停后台自动探测，仅保留手动切号与手动刷新
}

// ============================================================================
// Cloudflared (CF隧道) 类型定义
// ============================================================================

export type TunnelMode = 'quick' | 'auth';

export interface CloudflaredConfig {
    enabled: boolean;
    mode: TunnelMode;
    port: number;
    token?: string;
    use_http2: boolean;
}

export interface CloudflaredStatus {
    installed: boolean;
    version?: string;
    running: boolean;
    url?: string;
    error?: string;
}

// ============================================================================
// 代理池类型定义
// ============================================================================

export interface ProxyAuth {
    username: string;
    password?: string;
}

export interface ProxyEntry {
    id: string;
    name: string;
    url: string;
    skip_tls_verify?: boolean;
    auth?: ProxyAuth;
    enabled: boolean;
    priority: number;
    tags: string[];
    max_accounts?: number;
    health_check_url?: string;
    last_check_time?: number;
    is_healthy: boolean;
    latency?: number; // [NEW] 延迟 (毫秒)
}

// export type ProxyPoolMode = 'global' | 'per_account' | 'hybrid'; // [REMOVED]

export type ProxySelectionStrategy = 'round_robin' | 'random' | 'priority' | 'least_connections' | 'weighted_round_robin';

export interface ProxyPoolConfig {
    enabled: boolean;
    // mode: ProxyPoolMode; // [REMOVED]
    proxies: ProxyEntry[];
    health_check_interval: number;
    auto_failover: boolean;
    strategy: ProxySelectionStrategy;
    strict_mode?: boolean;
    account_bindings?: Record<string, string>;
}

export interface HubFingerprint {
    version: string;
    cl: string;
    user_agent: string;
    source: 'custom' | 'remote' | 'local' | 'baseline';
    latest_remote_version?: string;
    update_available?: boolean;
}

