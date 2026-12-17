import type { Account } from '../types/account';

/** OAuth scope Antigravity 2.39+ requires on personal accounts. */
export const AICODE_SCOPE = 'https://www.googleapis.com/auth/aicode';
/** Antigravity 2.40+ Unified Google Session scope; such sessions are not signed out. */
export const UNIFIED_SESSION_SCOPE = 'https://www.googleapis.com/auth/flexible-api';

/**
 * Personal account whose token is known to lack the aicode scope.
 *
 * Antigravity 2.39+ signs such accounts out right after start, and a refresh
 * token cannot gain the scope later: the account needs a new Google authorization.
 * Mirrors `TokenData::needs_aicode_reauth` in Rust. Unknown scopes are not flagged;
 * GCP / enterprise and Unified Google Session tokens are not affected.
 */
export function needsAicodeReauth(account: Pick<Account, 'token' | 'needs_aicode_reauth'>): boolean {
    // Web/headless mode: the API computes the flag because it does not return tokens.
    if (typeof account.needs_aicode_reauth === 'boolean') return account.needs_aicode_reauth;
    const token = account.token;
    const scopes = token?.granted_scope?.trim();
    if (!scopes) return false;
    if (token.is_gcp_tos) return false;
    const clientKey = token.oauth_client_key?.trim().toLowerCase();
    if (clientKey && (clientKey === 'antigravity_gcp' || clientKey.includes('gcp') || clientKey.includes('vertex'))) {
        return false;
    }
    const granted = scopes.split(/\s+/);
    return !granted.includes(AICODE_SCOPE) && !granted.includes(UNIFIED_SESSION_SCOPE);
}

export function isValidationBlockActive(
    account: Account,
    _nowSeconds: number = Math.floor(Date.now() / 1000)
): boolean {
    // until 只是自动重探冷却时间，不是恢复时间；只有权威探针成功或用户显式解除才清除。
    return account.validation_blocked === true;
}

/**
 * 账号是否受到上游风控、封禁、验证阻断或 403 锁定。
 *
 * 用于仪表盘风控细分统计（区分“手动/凭据停用”与“上游风控异常”）。
 * 403 代理锁可能尚未写入 quota.is_forbidden（例如旧数据或仅写入 proxy_disabled_reason），
 * 因此同时检查 proxy_disabled_reason。
 */
export function isAccountRestricted(account: Account): boolean {
    const reason = (account.proxy_disabled_reason ?? '').toLowerCase();
    return Boolean(
        account.banned ||
            isValidationBlockActive(account) ||
            account.quota?.is_forbidden ||
            (account.proxy_disabled &&
                (reason.startsWith('forbidden (403)') ||
                    reason.includes('403 forbidden') ||
                    reason.startsWith('banned:')))
    );
}

/**
 * 账号是否处于异常状态（凭据停用或受上游风控/403 限制）。
 *
 * 用于账号页「异常」筛选胶囊与全局异常状态判定；纯手动停用反代 (`proxy_disabled`)
 * 或配额保护不计入异常。
 */
export function isAccountAbnormal(account: Account): boolean {
    return Boolean(account.disabled || isAccountRestricted(account));
}

/**
 * 账号是否处于健康可用状态（未停用且无上游风控限制）。
 */
export function isAccountHealthy(account: Account): boolean {
    return !isAccountAbnormal(account);
}

/** 账号是否有模型级 403 冻结 */
export function hasForbiddenModels(account: Account): boolean {
    return Boolean(account.forbidden_models && account.forbidden_models.length > 0);
}

/**
 * 判定文本是否属于上游地区不支持（假 403 / 代理出口 IP 地区限制错误），
 * 与后端 `models::account::is_location_unsupported_error` 保持一致。
 */
export function isLocationUnsupportedReason(reason?: string | null): boolean {
    const lower = (reason ?? '').toLowerCase();
    return (
        lower.includes('user location is not supported') ||
        lower.includes('location not supported') ||
        lower.includes('location is not supported') ||
        lower.includes('location not allowed') ||
        lower.includes('unsupported_location')
    );
}

/**
 * 判定 `proxy_disabled_reason` 是否由系统 403 / 验证 / 地区限制锁定引起
 * （与后端 `classify_lock_reason` 的 HardForbidden / Validation 及地区限制一致），
 * 排除用户手动停代、批量禁用、配额保护与非 403 隔离原因。
 */
export function isClearableProxyLockReason(reason?: string | null): boolean {
    const lower = (reason ?? '').trim().toLowerCase();
    if (!lower) return false;
    if (lower.startsWith('banned:') || lower === 'quota_protection') {
        return false;
    }
    return (
        lower.startsWith('forbidden (403)') ||
        lower.includes('403 forbidden') ||
        lower.includes('validation_required') ||
        lower.includes('verify your account') ||
        lower.includes('validation_url') ||
        lower.includes('further action is required') ||
        isLocationUnsupportedReason(lower)
    );
}

/**
 * 判定账号是否允许执行「一键清除 403 标记并重新测活」。
 *
 * 严格排除：
 * - 上游确认永久封禁 (`banned`)
 * - 凭据/OAuth 停用 (`disabled`，如 `invalid_grant`，清 403 无法恢复)
 * - 纯手动停代 (`manual_proxy_disabled`) 或非 403/验证原因的 `proxy_disabled`
 */
export function canClearForbiddenLock(account: Account): boolean {
    if (account.banned || account.disabled) {
        return false;
    }

    if (
        account.quota?.is_forbidden ||
        isValidationBlockActive(account) ||
        Boolean(account.validation_blocked) ||
        hasForbiddenModels(account)
    ) {
        return true;
    }

    const rawReason =
        account.validation_blocked_reason ||
        account.quota?.forbidden_reason ||
        account.proxy_disabled_reason ||
        '';
    if (isLocationUnsupportedReason(rawReason)) {
        return true;
    }

    return Boolean(
        account.proxy_disabled &&
            !account.manual_proxy_disabled &&
            isClearableProxyLockReason(account.proxy_disabled_reason)
    );
}

const EXPLICIT_TOS_BAN_CODE_RE =
    /(?:^|[^a-z0-9_])(tos_violation|terms_of_service_violation|account_suspended|account_banned|account_disabled|user_disabled)(?:$|[^a-z0-9_])/;
const EXPLICIT_TOS_BAN_PHRASE_RE =
    /(?:violation of (?:the )?terms of service|terms of service violation|violat(?:ed|ing) (?:the )?terms of service|service has been disabled in this account|account has been suspended|account is suspended|account has been disabled)/;

/**
 * 判定账号是否存在上游确认的 TOS 违规封禁（与 403 PERMISSION_DENIED 权限不足区分）。
 */
export function isAccountTosViolation(
    account: Pick<Account, 'banned'>,
    rawReason?: string | null
): boolean {
    if (account.banned) return true;
    const lower = (rawReason ?? '').trim().toLowerCase();
    if (!lower) return false;
    if (lower.startsWith('banned:')) return true;
    return EXPLICIT_TOS_BAN_CODE_RE.test(lower) || EXPLICIT_TOS_BAN_PHRASE_RE.test(lower);
}

/**
 * 仅在未提取到直接验证/申诉链接且确实属于封禁或 TOS 违规时，才兜底展示 Google 官方申诉表单。
 */
export function shouldOfferFallbackBanAppeal(
    account: Pick<Account, 'banned'>,
    rawReason?: string | null,
    hasExplicitActionUrl = false
): boolean {
    return !hasExplicitActionUrl && isAccountTosViolation(account, rawReason);
}

/**
 * 提取测活/清理失败的真实错误摘要用于前端 Toast 展示，避免吞掉错误原因后一律提示检查代理。
 */
export function formatWarmUpErrorDetail(error: unknown, maxLength: number = 180): string {
    let raw = '';
    if (typeof error === 'string') {
        raw = error;
    } else if (error instanceof Error) {
        raw = error.message;
    } else if (error && typeof error === 'object') {
        const record = error as Record<string, unknown>;
        if (typeof record.error === 'string') {
            raw = record.error;
        } else if (typeof record.message === 'string') {
            raw = record.message;
        } else {
            try {
                raw = JSON.stringify(error);
            } catch {
                raw = String(error);
            }
        }
    } else if (error !== null && error !== undefined) {
        raw = String(error);
    }

    const trimmed = raw.trim();
    if (!trimmed) return '';

    // 若为 JSON 包装错误，优先提取内部 message
    let extracted = trimmed;
    const jsonStart = trimmed.indexOf('{');
    const jsonEnd = trimmed.lastIndexOf('}');
    if (jsonStart >= 0 && jsonEnd > jsonStart) {
        try {
            const parsed = JSON.parse(trimmed.slice(jsonStart, jsonEnd + 1));
            const candidate =
                parsed?.error?.message ||
                (typeof parsed?.error === 'string' ? parsed.error : null) ||
                parsed?.message;
            if (typeof candidate === 'string' && candidate.trim()) {
                extracted = candidate.trim();
            }
        } catch {
            // 保留原始文本
        }
    }

    const compact = extracted.replace(/\s+/g, ' ').trim();
    if (compact.length <= maxLength) {
        return compact;
    }
    return `${compact.slice(0, Math.max(0, maxLength - 3)).trimEnd()}...`;
}
