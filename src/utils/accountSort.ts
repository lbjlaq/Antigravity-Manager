import { type Account, getAccountTier } from '../types/account';
import { isAccountAbnormal } from './accountStatus';
import { getGroupQuotaSummaries } from './quotaDisplay';

export type QuotaSortMetric =
    | 'gemini_5h'
    | 'gemini_weekly'
    | 'claude_5h'
    | 'claude_weekly'
    | 'argon_weekly'
    | 'weekly_reset_time'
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
    'weekly_reset_time',
    'reset_time',
];

export function isResetTimeSortMetric(metric: QuotaSortMetric): boolean {
    return metric === 'reset_time' || metric === 'weekly_reset_time';
}

export function isValidQuotaSortMetric(val: unknown): val is QuotaSortMetric {
    return typeof val === 'string' && (VALID_METRICS as readonly string[]).includes(val);
}

export function isValidAccountSortKey(val: unknown): val is Exclude<AccountSortKey, null> {
    return val === 'quota' || val === 'last_used';
}

export function isValidSortDirection(val: unknown): val is Exclude<SortDirection, null> {
    return val === 'asc' || val === 'desc';
}

export function parseSavedAccountSortState(
    savedKey: unknown,
    savedDirection: unknown,
    savedMetric: unknown
): AccountSortState {
    const quotaMetric: QuotaSortMetric = isValidQuotaSortMetric(savedMetric)
        ? savedMetric
        : 'gemini_5h';
    if (isValidAccountSortKey(savedKey) && isValidSortDirection(savedDirection)) {
        return {
            key: savedKey,
            direction: savedDirection,
            quotaMetric,
        };
    }
    return {
        key: null,
        direction: null,
        quotaMetric,
    };
}

/**
 * Reorder a full account list given a reordered subset (e.g., current page or active filter).
 * Preserves the exact positions of all accounts outside the subset by refilling only the
 * original slots occupied by the subset IDs.
 */
export function reorderAccountList<T extends { id: string }>(
    accounts: readonly T[],
    reorderedIds: readonly string[]
): T[] {
    if (accounts.length === 0 || reorderedIds.length === 0) {
        return [...accounts];
    }

    const byId = new Map(accounts.map((acc) => [acc.id, acc]));
    const orderedSubset: T[] = [];
    const subsetIdSet = new Set<string>();

    for (const id of reorderedIds) {
        if (subsetIdSet.has(id)) continue;
        const item = byId.get(id);
        if (item) {
            subsetIdSet.add(id);
            orderedSubset.push(item);
        }
    }

    if (orderedSubset.length === 0) {
        return [...accounts];
    }

    let cursor = 0;
    return accounts.map((acc) => {
        if (subsetIdSet.has(acc.id)) {
            return orderedSubset[cursor++];
        }
        return acc;
    });
}

function parseResetMs(resetTime?: string): number | null {
    if (!resetTime) return null;
    const ms = Date.parse(resetTime);
    return Number.isFinite(ms) ? ms : null;
}

/**
 * Picks the earliest timestamp from candidates, preferring active future timestamps (`> nowMs`)
 * over expired/stale timestamps (`<= nowMs`).
 */
function pickEarliestResetMs(timestamps: readonly number[], nowMs: number): number | null {
    let earliestFuture: number | null = null;
    let earliestPast: number | null = null;

    for (const ts of timestamps) {
        if (ts > nowMs) {
            if (earliestFuture === null || ts < earliestFuture) {
                earliestFuture = ts;
            }
        } else if (earliestPast === null || ts < earliestPast) {
            earliestPast = ts;
        }
    }

    return earliestFuture ?? earliestPast;
}

/**
 * Extracts the representative earliest reset timestamp for an account.
 *
 * Uses computed group quota summaries first (so weekly-exhausted accounts reflect
 * their blocking weekly reset time rather than an unused 100% 5H bucket), preferring
 * non-full (`percentage < 100`) buckets and active future timestamps (`> nowMs`).
 */
export function extractAccountResetTime(
    account: Account,
    nowMs: number = Date.now()
): number | null {
    const summaries = getGroupQuotaSummaries(
        account.quota?.quota_groups,
        account.quota?.models,
        getAccountTier(account),
        nowMs
    );

    const depletedTimes: number[] = [];
    const allGroupTimes: number[] = [];

    for (const summary of summaries) {
        for (const bucket of [summary.fiveHour, summary.weekly]) {
            if (!bucket) continue;
            const ms = parseResetMs(bucket.resetTime);
            if (ms === null) continue;
            allGroupTimes.push(ms);
            if (bucket.percentage < 100) {
                depletedTimes.push(ms);
            }
        }
    }

    if (depletedTimes.length > 0) {
        return pickEarliestResetMs(depletedTimes, nowMs);
    }
    if (allGroupTimes.length > 0) {
        return pickEarliestResetMs(allGroupTimes, nowMs);
    }

    const depletedModelTimes: number[] = [];
    const allModelTimes: number[] = [];
    for (const model of account.quota?.models || []) {
        const ms = parseResetMs(model.reset_time);
        if (ms === null) continue;
        allModelTimes.push(ms);
        if (model.percentage < 100) {
            depletedModelTimes.push(ms);
        }
    }

    if (depletedModelTimes.length > 0) {
        return pickEarliestResetMs(depletedModelTimes, nowMs);
    }
    return pickEarliestResetMs(allModelTimes, nowMs);
}

/**
 * Extracts the earliest weekly quota reset/expiration timestamp for an account.
 *
 * Reads only weekly buckets from computed group quota summaries (ignoring 5H windows
 * completely) and prefers active future timestamps (`> nowMs`) over expired ones.
 */
export function extractAccountWeeklyResetTime(
    account: Account,
    nowMs: number = Date.now()
): number | null {
    const summaries = getGroupQuotaSummaries(
        account.quota?.quota_groups,
        account.quota?.models,
        getAccountTier(account),
        nowMs
    );

    const weeklyTimes: number[] = [];
    for (const summary of summaries) {
        const ms = parseResetMs(summary.weekly?.resetTime);
        if (ms !== null) {
            weeklyTimes.push(ms);
        }
    }

    return pickEarliestResetMs(weeklyTimes, nowMs);
}

function defaultDirectionFor(key: 'quota' | 'last_used', metric: QuotaSortMetric): 'asc' | 'desc' {
    if (key === 'quota' && isResetTimeSortMetric(metric)) {
        return 'asc';
    }
    return 'desc';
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
    const wasPercentageMetric = !isResetTimeSortMetric(prev.quotaMetric);
    const isPercentageMetric = !isResetTimeSortMetric(metric);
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
    isAbnormal: boolean;
}

function extractQuotaSortValue(
    account: Account,
    metric: QuotaSortMetric,
    nowMs: number
): SortScalar {
    const abnormal = isAccountAbnormal(account);
    if (metric === 'reset_time') {
        const resetMs = extractAccountResetTime(account, nowMs);
        return { primary: resetMs, tieResetMs: resetMs, isAbnormal: abnormal };
    }
    if (metric === 'weekly_reset_time') {
        const weeklyResetMs = extractAccountWeeklyResetTime(account, nowMs);
        return { primary: weeklyResetMs, tieResetMs: weeklyResetMs, isAbnormal: abnormal };
    }

    const summaries = getGroupQuotaSummaries(
        account.quota?.quota_groups,
        account.quota?.models,
        getAccountTier(account),
        nowMs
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
        isAbnormal: abnormal,
    };
}

/**
 * Compares two reset timestamps, always placing active future timestamps (`> nowMs`)
 * ahead of stale/expired timestamps (`<= nowMs`).
 */
function compareResetTimestamps(
    aMs: number,
    bMs: number,
    nowMs: number,
    dirFactor: 1 | -1
): number {
    const aFuture = aMs > nowMs;
    const bFuture = bMs > nowMs;
    if (aFuture !== bFuture) {
        return aFuture ? -1 : 1;
    }
    return dirFactor * (aMs - bMs);
}

export function sortAccounts(
    accounts: Account[],
    state: AccountSortState,
    nowMs: number = Date.now()
): Account[] {
    if (state.key === null || state.direction === null) {
        return accounts;
    }

    const dirFactor: 1 | -1 = state.direction === 'asc' ? 1 : -1;
    const isQuotaSort = state.key === 'quota';
    const metric = state.quotaMetric;

    // Precompute sort scalars once per account before sorting to avoid repeated summary work.
    const keyed = accounts.map((account, idx) => {
        const val: SortScalar = isQuotaSort
            ? extractQuotaSortValue(account, metric, nowMs)
            : { primary: account.last_used || 0, tieResetMs: null, isAbnormal: false };
        return { account, idx, val };
    });

    keyed.sort((a, b) => {
        // When sorting by quota/reset time, sink abnormal accounts (disabled/banned/
        // validation-blocked/forbidden) below healthy accounts so stale cached quota
        // never outranks usable accounts.
        if (isQuotaSort && a.val.isAbnormal !== b.val.isAbnormal) {
            return a.val.isAbnormal ? 1 : -1;
        }

        const aVal = a.val.primary;
        const bVal = b.val.primary;

        if (aVal === null && bVal === null) return a.idx - b.idx;
        if (aVal === null) return 1;
        if (bVal === null) return -1;

        if (aVal !== bVal) {
            if (isQuotaSort && isResetTimeSortMetric(metric)) {
                return compareResetTimestamps(aVal, bVal, nowMs, dirFactor);
            }
            return dirFactor * (aVal - bVal);
        }

        if (isQuotaSort && !isResetTimeSortMetric(metric)) {
            const aReset = a.val.tieResetMs;
            const bReset = b.val.tieResetMs;
            if (aReset !== null && bReset !== null && aReset !== bReset) {
                return compareResetTimestamps(aReset, bReset, nowMs, 1);
            }
        }

        return a.idx - b.idx;
    });

    return keyed.map((entry) => entry.account);
}
