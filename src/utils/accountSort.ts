import { type Account, getAccountTier } from '../types/account';
import { getGroupQuotaSummaries } from './quotaDisplay';

export type QuotaSortMetric =
    | 'gemini_5h'
    | 'gemini_weekly'
    | 'claude_5h'
    | 'claude_weekly'
    | 'argon_weekly'
    | 'reset_time';

export type AccountSortKey = 'quota' | 'last_used' | null;
export type SortDirection = 'asc' | 'desc' | null;

export interface AccountSortState {
    key: AccountSortKey;
    direction: SortDirection;
    quotaMetric: QuotaSortMetric;
}

const VALID_METRICS: readonly QuotaSortMetric[] = [
    'gemini_5h',
    'gemini_weekly',
    'claude_5h',
    'claude_weekly',
    'argon_weekly',
    'reset_time',
];

export function isValidQuotaSortMetric(val: unknown): val is QuotaSortMetric {
    return typeof val === 'string' && (VALID_METRICS as readonly string[]).includes(val);
}

export function extractAccountResetTime(account: Account): number | null {
    let earliestTime: number | null = null;

    const groups = account.quota?.quota_groups || [];
    for (const group of groups) {
        for (const bucket of group.buckets || []) {
            if (bucket.reset_time) {
                const t = new Date(bucket.reset_time).getTime();
                if (!isNaN(t) && (earliestTime === null || t < earliestTime)) {
                    earliestTime = t;
                }
            }
        }
    }

    const models = account.quota?.models || [];
    for (const model of models) {
        if (model.reset_time) {
            const t = new Date(model.reset_time).getTime();
            if (!isNaN(t) && (earliestTime === null || t < earliestTime)) {
                earliestTime = t;
            }
        }
    }

    return earliestTime;
}

function defaultDirectionFor(key: 'quota' | 'last_used', metric: QuotaSortMetric): 'asc' | 'desc' {
    if (key === 'quota' && metric === 'reset_time') {
        return 'asc';
    }
    return key === 'quota' ? 'desc' : 'asc';
}

export function nextSortStateOnToggle(
    prev: AccountSortState,
    targetKey: 'quota' | 'last_used'
): AccountSortState {
    const firstDir = defaultDirectionFor(targetKey, prev.quotaMetric);
    const secondDir = firstDir === 'desc' ? 'asc' : 'desc';

    if (prev.key !== targetKey) {
        return { ...prev, key: targetKey, direction: firstDir };
    }
    if (prev.direction === firstDir) {
        return { ...prev, key: targetKey, direction: secondDir };
    }
    return { ...prev, key: null, direction: null };
}

export function nextSortStateOnMetricChange(
    prev: AccountSortState,
    metric: QuotaSortMetric
): AccountSortState {
    const wasPercentageMetric = prev.quotaMetric !== 'reset_time';
    const isPercentageMetric = metric !== 'reset_time';
    const preserveDirection =
        prev.key === 'quota' &&
        prev.direction !== null &&
        wasPercentageMetric === isPercentageMetric;

    return {
        key: 'quota',
        direction: preserveDirection ? prev.direction : defaultDirectionFor('quota', metric),
        quotaMetric: metric,
    };
}

export function hasAnyDedicatedArgonQuota(accounts: Account[]): boolean {
    return accounts.some((account) => {
        const summaries = getGroupQuotaSummaries(
            account.quota?.quota_groups,
            account.quota?.models,
            getAccountTier(account)
        );
        return summaries.some((g) => g.key === 'argon');
    });
}

interface SortScalar {
    primary: number | null;
    tieResetMs: number | null;
}

function parseResetMs(resetTime?: string): number | null {
    if (!resetTime) return null;
    const ms = Date.parse(resetTime);
    return Number.isFinite(ms) ? ms : null;
}

function extractQuotaSortValue(account: Account, metric: QuotaSortMetric): SortScalar {
    if (metric === 'reset_time') {
        const resetMs = extractAccountResetTime(account);
        return { primary: resetMs, tieResetMs: resetMs };
    }

    const summaries = getGroupQuotaSummaries(
        account.quota?.quota_groups,
        account.quota?.models,
        getAccountTier(account)
    );

    const groupKey =
        metric === 'argon_weekly'
            ? 'argon'
            : metric.startsWith('claude')
              ? 'claude'
              : 'gemini';
    const group = summaries.find((g) => g.key === groupKey);
    const bucket = metric.endsWith('_weekly') ? group?.weekly : group?.fiveHour;

    return {
        primary: typeof bucket?.percentage === 'number' ? bucket.percentage : null,
        tieResetMs: parseResetMs(bucket?.resetTime),
    };
}

export function sortAccounts(accounts: Account[], state: AccountSortState): Account[] {
    if (state.key === null || state.direction === null) {
        return accounts;
    }

    const dirFactor = state.direction === 'asc' ? 1 : -1;
    const isQuotaSort = state.key === 'quota';
    const metric = state.quotaMetric;

    // Precompute sort scalars once per account before sorting to avoid repeated summary work.
    const keyed = accounts.map((account, idx) => {
        const val: SortScalar = isQuotaSort
            ? extractQuotaSortValue(account, metric)
            : { primary: account.last_used || 0, tieResetMs: null };
        return { account, idx, val };
    });

    keyed.sort((a, b) => {
        const aVal = a.val.primary;
        const bVal = b.val.primary;

        if (aVal === null && bVal === null) return a.idx - b.idx;
        if (aVal === null) return 1;
        if (bVal === null) return -1;

        if (aVal !== bVal) {
            return dirFactor * (aVal - bVal);
        }

        if (isQuotaSort && metric !== 'reset_time') {
            const aReset = a.val.tieResetMs;
            const bReset = b.val.tieResetMs;
            if (aReset !== null && bReset !== null && aReset !== bReset) {
                return aReset - bReset;
            }
        }

        return a.idx - b.idx;
    });

    return keyed.map((entry) => entry.account);
}
