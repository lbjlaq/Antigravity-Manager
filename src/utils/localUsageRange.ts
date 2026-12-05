export type LocalUsagePeriod = 'today' | 'week' | 'all' | 'custom';

export interface LocalUsageRange {
    startTsMs: number | null;
    endTsMs: number | null;
}

function parseDate(value: string): Date | null {
    if (!/^\d{4}-\d{2}-\d{2}$/.test(value)) return null;
    const date = new Date(`${value}T00:00:00`);
    const [year, month, day] = value.split('-').map(Number);
    return date.getFullYear() === year && date.getMonth() === month - 1 && date.getDate() === day
        ? date : null;
}

function localMidnight(year: number, month: number, day: number): number {
    const date = new Date(0);
    date.setHours(0, 0, 0, 0);
    return date.setFullYear(year, month, day);
}

export function resolveLocalUsageRange(
    period: LocalUsagePeriod, from: string, through: string, now = new Date(),
): LocalUsageRange | null {
    if (period === 'all') return { startTsMs: null, endTsMs: null };
    if (period !== 'custom') {
        return {
            startTsMs: localMidnight(now.getFullYear(), now.getMonth(), now.getDate() - (period === 'week' ? 6 : 0)),
            endTsMs: null,
        };
    }

    const start = from ? parseDate(from) : null;
    const end = through ? parseDate(through) : null;
    if ((!from && !through) || (from && !start) || (through && !end) || (from && through && from > through)) return null;
    return {
        startTsMs: start?.getTime() ?? null,
        // Advance by one calendar day: a day may be 23 or 25 hours long.
        endTsMs: end ? localMidnight(end.getFullYear(), end.getMonth(), end.getDate() + 1) - 1 : null,
    };
}
