export type MinuteSpan = '1h' | '24h';
export type TimeRange = 'minute' | 'hourly' | 'daily' | 'weekly' | 'all';
export type TokenStatsBucket = 'minute' | 'hourly' | 'daily';

export interface ResolvedTokenStatsRange {
    startTs: number;
    hours: number;
    days: number;
    minutes: number;
    stepMinutes: number;
    bucket: TokenStatsBucket;
}

export function startOfLocalDaySeconds(now: Date, daysAgo = 0): number {
    const d = new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo, 0, 0, 0, 0);
    return Math.max(0, Math.floor(d.getTime() / 1000));
}

export function resolveTokenStatsRange(
    timeRange: TimeRange,
    minuteSpan: MinuteSpan,
    now: Date = new Date()
): ResolvedTokenStatsRange {
    const nowSec = Math.floor(now.getTime() / 1000);

    switch (timeRange) {
        case 'minute':
            if (minuteSpan === '1h') {
                return {
                    startTs: Math.max(0, nowSec - 3600),
                    hours: 1,
                    days: 1,
                    minutes: 60,
                    stepMinutes: 1,
                    bucket: 'minute',
                };
            }
            return {
                startTs: Math.max(0, nowSec - 86400),
                hours: 24,
                days: 1,
                minutes: 1440,
                stepMinutes: 5,
                bucket: 'minute',
            };
        case 'daily':
            return {
                startTs: startOfLocalDaySeconds(now, 0),
                hours: 24,
                days: 1,
                minutes: 1440,
                stepMinutes: 60,
                bucket: 'hourly',
            };
        case 'hourly':
            return {
                startTs: Math.max(0, nowSec - 86400),
                hours: 24,
                days: 1,
                minutes: 1440,
                stepMinutes: 60,
                bucket: 'hourly',
            };
        case 'weekly':
            return {
                startTs: startOfLocalDaySeconds(now, 6),
                hours: 168,
                days: 7,
                minutes: 10080,
                stepMinutes: 1440,
                bucket: 'daily',
            };
        case 'all':
            return {
                startTs: 0,
                hours: 0,
                days: 0,
                minutes: 0,
                stepMinutes: 1440,
                bucket: 'daily',
            };
    }
}

export function formatTokenStatsAxisTick(
    val: string | number | null | undefined,
    timeRange: TimeRange
): string {
    if (val === null || val === undefined || val === '') return '';
    const str = String(val);
    switch (timeRange) {
        case 'minute':
        case 'daily':
        case 'hourly':
            return str.split(' ')[1] || str;
        case 'weekly':
        case 'all': {
            const parts = str.split('-');
            return parts.length >= 2 ? parts.slice(1).join('/') : str;
        }
        default:
            return str;
    }
}

export interface LatestRequestGuard {
    next: () => number;
    invalidate: () => void;
    isCurrent: (token: number) => boolean;
}

/**
 * Tracks the latest async request token so out-of-order responses or
 * post-unmount completions cannot commit stale UI state.
 */
export function createLatestRequestGuard(): LatestRequestGuard {
    let activeToken = 0;
    let invalidated = false;
    return {
        next() {
            invalidated = false;
            activeToken += 1;
            return activeToken;
        },
        invalidate() {
            invalidated = true;
            activeToken += 1;
        },
        isCurrent(token: number) {
            return !invalidated && token === activeToken;
        },
    };
}
