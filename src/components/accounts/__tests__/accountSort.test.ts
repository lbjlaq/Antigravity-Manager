/**
 * Unit tests for granular Accounts quota sorting logic.
 * Run: npx tsx src/components/accounts/__tests__/accountSort.test.ts
 */
import type { Account } from '../../../types/account';
import {
    nextSortStateOnMetricChange,
    nextSortStateOnToggle,
    sortAccounts,
    type AccountSortState,
} from '../../../utils/accountSort';

let passed = 0;
let failed = 0;

function test(description: string, fn: () => void): void {
    try {
        fn();
        passed += 1;
        console.log(`  ok  ${description}`);
    } catch (err) {
        failed += 1;
        console.error(`  FAIL  ${description}`);
        console.error(err);
    }
}

function assertEqual<T>(actual: T, expected: T): void {
    if (actual !== expected) {
        throw new Error(`expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

function assertDeepEqual(actual: unknown, expected: unknown): void {
    const left = JSON.stringify(actual);
    const right = JSON.stringify(expected);
    if (left !== right) {
        throw new Error(`expected ${right}, got ${left}`);
    }
}

function makeAccount(
    id: string,
    opts: {
        gemini5h?: number;
        gemini5hReset?: string;
        geminiWeekly?: number;
        geminiWeeklyReset?: string;
        claude5h?: number;
        claude5hReset?: string;
        claudeWeekly?: number;
        claudeWeeklyReset?: string;
        lastUsed?: number;
        noQuota?: boolean;
    } = {}
): Account {
    const base: Account = {
        id,
        email: `${id}@example.com`,
        token: {
            access_token: 'tok',
            refresh_token: 'ref',
            expires_in: 3600,
            expiry_timestamp: 9999999999,
            token_type: 'Bearer',
        },
        created_at: 1700000000,
        last_used: opts.lastUsed ?? 1700000000,
    };

    if (opts.noQuota) {
        return base;
    }

    const geminiBuckets = [];
    if (typeof opts.gemini5h === 'number') {
        geminiBuckets.push({
            window: '5H',
            bucket_id: 'gemini_5h',
            remaining_fraction: opts.gemini5h / 100,
            reset_time: opts.gemini5hReset ?? '2026-11-29T18:00:00Z',
        });
    }
    if (typeof opts.geminiWeekly === 'number') {
        geminiBuckets.push({
            window: 'WEEKLY',
            bucket_id: 'gemini_weekly',
            remaining_fraction: opts.geminiWeekly / 100,
            reset_time: opts.geminiWeeklyReset ?? '2026-12-03T12:00:00Z',
        });
    }

    const claudeBuckets = [];
    if (typeof opts.claude5h === 'number') {
        claudeBuckets.push({
            window: '5H',
            bucket_id: 'claude_5h',
            remaining_fraction: opts.claude5h / 100,
            reset_time: opts.claude5hReset ?? '2026-11-29T18:00:00Z',
        });
    }
    if (typeof opts.claudeWeekly === 'number') {
        claudeBuckets.push({
            window: 'WEEKLY',
            bucket_id: 'claude_weekly',
            remaining_fraction: opts.claudeWeekly / 100,
            reset_time: opts.claudeWeeklyReset ?? '2026-12-03T12:00:00Z',
        });
    }

    base.quota = {
        subscription_tier: 'PRO',
        last_updated: 1700000000,
        models: [
            { name: 'gemini-3.8-flash-high', percentage: opts.gemini5h ?? 100, reset_time: opts.gemini5hReset ?? '2026-11-29T18:00:00Z' },
            { name: 'claude-sonnet-4-6', percentage: opts.claude5h ?? 100, reset_time: opts.claude5hReset ?? '2026-11-29T18:00:00Z' },
        ],
        quota_groups: [
            { display_name: 'Gemini Models', buckets: geminiBuckets },
            { display_name: 'Claude and GPT Models', buckets: claudeBuckets },
        ],
    };

    return base;
}

const sampleAccounts = [
    makeAccount('acc-56w', { gemini5h: 100, geminiWeekly: 56, claude5h: 100, claudeWeekly: 100 }),
    makeAccount('acc-33w', { gemini5h: 100, geminiWeekly: 33, claude5h: 40, claudeWeekly: 50 }),
    makeAccount('acc-missing', { noQuota: true }),
    makeAccount('acc-21w', { gemini5h: 8, geminiWeekly: 21, claude5h: 100, claudeWeekly: 58 }),
    makeAccount('acc-46w', { gemini5h: 100, geminiWeekly: 46, claude5h: 100, claudeWeekly: 51 }),
];

test('unsorted state preserves input order verbatim', () => {
    const state: AccountSortState = { key: null, direction: null, quotaMetric: 'gemini_weekly' };
    const result = sortAccounts(sampleAccounts, state).map(a => a.id);
    assertDeepEqual(result, ['acc-56w', 'acc-33w', 'acc-missing', 'acc-21w', 'acc-46w']);
});

test('nextSortStateOnMetricChange activates quota sort with desc for percentages and asc for reset_time', () => {
    const initial: AccountSortState = { key: null, direction: null, quotaMetric: 'gemini_5h' };
    const toWeekly = nextSortStateOnMetricChange(initial, 'gemini_weekly');
    assertDeepEqual(toWeekly, { key: 'quota', direction: 'desc', quotaMetric: 'gemini_weekly' });

    const switchedWhileActive = nextSortStateOnMetricChange(
        { key: 'quota', direction: 'asc', quotaMetric: 'gemini_weekly' },
        'claude_5h'
    );
    assertDeepEqual(switchedWhileActive, { key: 'quota', direction: 'asc', quotaMetric: 'claude_5h' });

    const toResetTime = nextSortStateOnMetricChange(initial, 'reset_time');
    assertDeepEqual(toResetTime, { key: 'quota', direction: 'asc', quotaMetric: 'reset_time' });
});

test('nextSortStateOnToggle cycles desc -> asc -> null for percentage metrics and asc -> desc -> null for reset_time', () => {
    const start: AccountSortState = { key: null, direction: null, quotaMetric: 'claude_weekly' };
    const s1 = nextSortStateOnToggle(start, 'quota');
    assertDeepEqual(s1, { key: 'quota', direction: 'desc', quotaMetric: 'claude_weekly' });
    const s2 = nextSortStateOnToggle(s1, 'quota');
    assertDeepEqual(s2, { key: 'quota', direction: 'asc', quotaMetric: 'claude_weekly' });
    const s3 = nextSortStateOnToggle(s2, 'quota');
    assertDeepEqual(s3, { key: null, direction: null, quotaMetric: 'claude_weekly' });

    const resetStart: AccountSortState = { key: null, direction: null, quotaMetric: 'reset_time' };
    const r1 = nextSortStateOnToggle(resetStart, 'quota');
    assertDeepEqual(r1, { key: 'quota', direction: 'asc', quotaMetric: 'reset_time' });
    const r2 = nextSortStateOnToggle(r1, 'quota');
    assertDeepEqual(r2, { key: 'quota', direction: 'desc', quotaMetric: 'reset_time' });
    const r3 = nextSortStateOnToggle(r2, 'quota');
    assertDeepEqual(r3, { key: null, direction: null, quotaMetric: 'reset_time' });
});

test('sorting by gemini_weekly orders desc and asc with missing-quota accounts at bottom', () => {
    const descOrder = sortAccounts(sampleAccounts, {
        key: 'quota',
        direction: 'desc',
        quotaMetric: 'gemini_weekly',
    }).map(a => a.id);
    assertDeepEqual(descOrder, ['acc-56w', 'acc-46w', 'acc-33w', 'acc-21w', 'acc-missing']);

    const ascOrder = sortAccounts(sampleAccounts, {
        key: 'quota',
        direction: 'asc',
        quotaMetric: 'gemini_weekly',
    }).map(a => a.id);
    assertDeepEqual(ascOrder, ['acc-21w', 'acc-33w', 'acc-46w', 'acc-56w', 'acc-missing']);
});

test('sorting by claude_5h sorts by Claude window and breaks percentage ties by earlier resetTime', () => {
    const tiedAccounts = [
        makeAccount('late-reset', {
            gemini5h: 10,
            claude5h: 100,
            claude5hReset: '2026-11-29T20:00:00Z',
        }),
        makeAccount('low-claude', {
            gemini5h: 100,
            claude5h: 40,
            claude5hReset: '2026-11-29T16:00:00Z',
        }),
        makeAccount('early-reset', {
            gemini5h: 20,
            claude5h: 100,
            claude5hReset: '2026-11-29T15:00:00Z',
        }),
    ];

    const sorted = sortAccounts(tiedAccounts, {
        key: 'quota',
        direction: 'desc',
        quotaMetric: 'claude_5h',
    }).map(a => a.id);
    assertDeepEqual(sorted, ['early-reset', 'late-reset', 'low-claude']);
});

test('sorting by reset_time asc orders earliest reset timestamp first and missing last', () => {
    const resetAccounts = [
        makeAccount('later', { gemini5h: 90, gemini5hReset: '2026-11-30T10:00:00Z', claude5hReset: '2026-12-01T10:00:00Z' }),
        makeAccount('missing', { noQuota: true }),
        makeAccount('soonest', { gemini5h: 10, gemini5hReset: '2026-11-29T15:00:00Z', claude5hReset: '2026-12-01T10:00:00Z' }),
    ];

    const sorted = sortAccounts(resetAccounts, {
        key: 'quota',
        direction: 'asc',
        quotaMetric: 'reset_time',
    }).map(a => a.id);
    assertEqual(sorted[0], 'soonest');
    assertEqual(sorted[1], 'later');
    assertEqual(sorted[2], 'missing');
});

console.log(`\nResult: ${passed} passed, ${failed} failed`);
if (failed > 0) {
    throw new Error(`${failed} test(s) failed`);
}
