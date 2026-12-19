import { isFlagshipModel } from '../utils/modelCategory';
import {
    hasAnyCustomModelPriorities,
    resolveEffectiveModelPriorityDetail,
} from '../utils/modelPriority';

export type ModelPriorityGroup = 'gemini' | 'claude';

export interface ModelPriorities {
    gemini?: number;
    claude?: number;
    [modelId: string]: number | undefined;
}

export type ModelAccessMode = 'all' | 'allow' | 'deny';

export interface ModelAccessRule {
    mode: ModelAccessMode;
    patterns?: string[];
}

export interface Account {
    id: string;
    email: string;
    /** Set by the web/headless API, which does not return tokens. */
    aicode_reauth_available?: boolean;
    /** Legacy PR build. Only used as an optional consent hint. */
    needs_aicode_reauth?: boolean;
    name?: string;
    priority?: number;
    model_priorities?: ModelPriorities;
    model_access?: ModelAccessRule;
    token: TokenData;
    device_profile?: DeviceProfile;
    device_history?: DeviceProfileVersion[];
    quota?: QuotaData;
    disabled?: boolean;
    disabled_reason?: string;
    disabled_at?: number;
    manual_proxy_disabled?: boolean;
    proxy_disabled?: boolean;
    proxy_disabled_reason?: string;
    proxy_disabled_at?: number;
    protected_models?: string[];
    /** 模型级 403 冻结（只影响对应模型，不影响其他模型） */
    forbidden_models?: string[];
    live_limited_models?: Record<string, LiveLimitStatus>;
    custom_label?: string;  // 用户自定义标签
    qos_status?: 'suspicious' | 'jailed' | 'probing' | 'half_open' | null; // 运行时 QoS 状态
    qos_reset_seconds?: number | null; // 运行时 QoS 冷却剩余秒数
    validation_blocked?: boolean;
    /** 验证锁的重探冷却截止时间；到期不会自动恢复，只有权威探针成功或用户显式解除才清除 */
    validation_blocked_until?: number;
    validation_blocked_reason?: string;
    validation_url?: string;
    /** 最近一次数据面推理探针结论；缺失表示未知 */
    probe_state?: 'healthy' | 'validation_required' | 'banned' | 'unknown';
    banned?: boolean;
    banned_code?: string;
    banned_reason?: string;
    banned_at?: number;
    ban_appeal_url?: string;
    created_at: number;
    last_used: number;
}

export interface ActiveClientsStatus {
    classic_account_id?: string | null;
    classic_email?: string | null;
    ide_account_id?: string | null;
    ide_email?: string | null;
    agy_account_id?: string | null;
    agy_email?: string | null;
    acp_account_id?: string | null;
    acp_email?: string | null;
}

export interface LiveLimitStatus {
    model: string;
    status: number;
    reason: string;
    until: number;
    detected_at: number;
    message?: string;
}

export interface TokenData {
    access_token: string;
    refresh_token: string;
    expires_in: number;
    expiry_timestamp: number;
    token_type: string;
    email?: string;
    project_id?: string;
    is_gcp_tos?: boolean;
    oauth_client_key?: string;
    /** Space-separated OAuth scopes Google reports for the token; absent until checked. */
    granted_scope?: string;
}

export type AccountTier = 'ultra' | 'pro' | 'plus' | 'enterprise' | 'free';

export interface QuotaData {
    models: ModelQuota[];
    last_updated: number;
    is_forbidden?: boolean;
    forbidden_reason?: string;
    subscription_tier?: string;  // 订阅类型: FREE/PLUS/PRO/ULTRA/ENTERPRISE
    raw_tier?: string;
    model_forwarding_rules?: Record<string, string>; // 废弃模型转发表
    quota_groups?: QuotaGroup[]; // 按模型组的配额摘要 (weekly + 5h 双窗口)
}

export interface ModelQuota {
    name: string;
    percentage: number;
    reset_time: string;
    display_name?: string;
    supports_images?: boolean;
    supports_thinking?: boolean;
    thinking_budget?: number;
    recommended?: boolean;
    max_tokens?: number;
    max_output_tokens?: number;
    supported_mime_types?: Record<string, boolean>;
}

/** 单个配额桶 (weekly / 5h) */
export interface QuotaBucket {
    bucket_id: string;
    window: string;  // "weekly" | "5h"
    remaining_fraction: number;
    reset_time: string;
    cycle_tokens?: number; // 本实例在该周配额周期记录的 input + output Token
    display_name?: string;
    description?: string;
}

/** 模型组配额 (如 Gemini Models / Claude and GPT models) */
export interface QuotaGroup {
    display_name: string;
    description?: string;
    buckets?: QuotaBucket[];
}

export interface DeviceProfile {
    machine_id: string;
    mac_machine_id: string;
    dev_device_id: string;
    sqm_id: string;
}

export interface DeviceProfileVersion {
    id: string;
    created_at: number;
    label: string;
    profile: DeviceProfile;
    is_current?: boolean;
}

function classifyTierString(value?: string | null): AccountTier | null {
    const lower = value?.trim().toLowerCase();
    if (!lower) return null;

    // 1) Ultra 档（"helium" 是 Ultra 的内部代号：GDP_HELIUM / GOOGLE_ONE_HELIUM）
    if (lower.includes('ultra') || lower.includes('helium')) return 'ultra';
    // 2) 免费档：free-tier / "Antigravity Starter Quota"
    if (lower.includes('free') || lower.includes('starter')) return 'free';
    // 3) 付费档：g1-pro-tier / "Google AI Pro" / premium / advanced
    if (lower.includes('pro') || lower.includes('premium') || lower.includes('advanced')) return 'pro';
    // 4) Google AI Plus：g1-plus-tier / "Google AI Plus"
    if (lower.includes('plus')) return 'plus';
    // 5) 企业 / GCP 档：standard-tier / GCP_* / business / vertex
    if (
        lower.includes('enterprise') ||
        lower.includes('standard') ||
        lower.includes('business') ||
        lower.startsWith('gcp_') ||
        lower.includes('vertex')
    ) {
        return 'enterprise';
    }

    return null;
}

/**
 * 解析账号的订阅等级 ('ultra' | 'pro' | 'plus' | 'enterprise' | 'free')
 *
 * 只依据 `quota.subscription_tier` / `quota.raw_tier`, 即后端 `loadCodeAssist` 回填的权威值。
 * OAuth client key (`antigravity_gcp` 等) 仅决定认证通道，不等价于企业订阅。
 * 关键词表与 Rust 侧 `normalize_subscription_tier` 保持严格一致，避免前后端判定分叉。
 *
 * ⚠️ 不要恢复「模型列表兜底」：实测 `fetchAvailableModels` 对免费号与 Pro 号返回
 * **完全相同的全量目录**（都含 claude-* / gpt-*，且 remainingFraction 恒为 1），
 * 用它推断会把所有免费号判成 Pro (这正是「free 账号被标记成 pro」的根因)。
 */
export function getAccountTier(account: { quota?: QuotaData | null; token?: { is_gcp_tos?: boolean; oauth_client_key?: string } }): AccountTier {
    const primary = classifyTierString(account.quota?.subscription_tier);
    const fallback = classifyTierString(account.quota?.raw_tier);

    // 兼容旧缓存 FREE + raw_tier=g1-plus-tier
    if (primary === 'free' && fallback === 'plus') {
        return 'plus';
    }

    // 未识别：按最低档处理，等待后端回填权威值（绝不猜成 pro 或 enterprise）
    return primary ?? fallback ?? 'free';
}

/**
 * 统一收敛判定：该账号是否具备 Gemini 旗舰代际（Neon / Argon 等）授权能力
 * 涵盖两种套餐的旗舰权威判据：
 * 1. Ultra 旗舰套餐 (Google AI Ultra / Helium) / Enterprise 企业授权：
 *    Ultra 订阅上游全量授权旗舰模型（纳入高阶特权共享池），即便 quota_groups 未拆分独立桶，也原生享有完整权限；
 * 2. Pro 套餐或灰度专属分组 (Google AI Pro)：
 *    上游在真实 quota_groups 中显式下发了专属旗舰配额组（如 gemini-neon-wtu-weekly 或 gemini-argon-wtu-weekly），
 *    或（无 groups 离线兜底时）models 列表中明确包含非禁用的旗舰官方条目；
 * 3. Free / 未授权套餐：
 *    未分配专属分组且非 Ultra/Enterprise，坚决判定为 false（严格防呆隔离，杜绝虚假徽章与卡片）。
 */
export function hasAccountFlagshipCapability(account: { quota?: QuotaData | null }): boolean {
    const tier = getAccountTier(account);
    const groups = account.quota?.quota_groups || [];
    const models = account.quota?.models || [];
    return checkFlagshipEligibility(groups, models, tier);
}

/** 兼容旧接口别名 */
export const hasAccountArgonCapability = hasAccountFlagshipCapability;

/**
 * 依据配额组、模型列表与订阅等级综合校验旗舰准入资格（Neon / Argon 等）
 */
export function checkFlagshipEligibility(
    groups: QuotaGroup[] = [],
    models: ModelQuota[] = [],
    tier?: AccountTier
): boolean {
    // 判据 1: Ultra 旗舰套餐 / Enterprise 企业授权（原生全量支持旗舰模型，共享或内置高阶池）
    if (tier === 'ultra' || tier === 'enterprise') {
        const hasExplicitDisabled = models.some(m => {
            const n = (m?.name || '').toLowerCase();
            return isFlagshipModel(n) && (n.includes('-disabled') || n.endsWith('_disabled') || (m as any)?.disabled);
        });
        if (hasExplicitDisabled) return false;
        return true;
    }

    // 判据 2: Pro 套餐或灰度授权（在真实 quota_groups 中分配了专属旗舰分组/桶，如 neon / argon / carbon）
    const hasFlagshipInGroups = (groups || []).some(group => {
        const groupName = (group?.display_name || '').toLowerCase();
        return /neon|argon|carbon/i.test(groupName)
            || (group?.buckets || []).some(b => /neon|argon|carbon/i.test(`${b?.bucket_id || ''} ${b?.display_name || ''}`));
    });

    if (hasFlagshipInGroups) {
        return true;
    }

    // 判据 2.1: Pro 套餐被上游赋予了 Carbon/Neon 旗舰模型（含 Orchestrator Carbon，共享通用 Gemini 配额池）
    if (tier === 'pro') {
        const hasActiveSharedFlagship = models.some(m => {
            const n = (m?.name || '').toLowerCase();
            return (n.includes('carbon') || n.includes('neon') || n === 'gemini-pro-orchestrator')
                && !n.includes('-disabled')
                && !n.endsWith('_disabled')
                && !(m as any)?.disabled;
        });
        if (hasActiveSharedFlagship) return true;
    }

    // 判据 3: 无 groups 数据时的离线/冷启动兜底（仅当服务端未返回任何 groups，且 models 明确包含非禁用旗舰模型）
    if (!groups || groups.length === 0) {
        return models.some(m => {
            const n = (m?.name || '').toLowerCase();
            return isFlagshipModel(n) && !n.includes('-disabled') && !n.endsWith('_disabled') && !(m as any)?.disabled;
        });
    }

    // 其余情况（如 Free 账号但仅有普通 Gemini 组，无旗舰专属组）：坚决判定为 false (Fixes #3745)
    return false;
}

/** 兼容旧接口别名 */
export const checkArgonEligibility = checkFlagshipEligibility;

/**
 * 订阅等级的展示文案。所有徽标都应使用它，避免直接把后端的原始字符串
 * （如 "Antigravity Starter Quota"）渲染到界面上。
 */
export function getTierLabel(tier: AccountTier): string {
    return tier.toUpperCase();
}

export function getEffectiveModelPriority(
    account: { priority?: number; model_priorities?: ModelPriorities },
    groupOrModel: ModelPriorityGroup | string
): number {
    return resolveEffectiveModelPriorityDetail(account, groupOrModel).priority;
}

export function hasCustomModelPriorities(account: {
    priority?: number;
    model_priorities?: ModelPriorities;
}): boolean {
    return hasAnyCustomModelPriorities(account);
}

export interface ImportAccountEntry {
    email?: string;
    refresh_token: string;
}

export interface BatchImportProgress {
    current: number;
    total: number;
    success: number;
    failed: number;
    current_email?: string;
}

export interface BatchImportResult {
    total: number;
    success: number;
    failed: number;
    errors: string[];
}
