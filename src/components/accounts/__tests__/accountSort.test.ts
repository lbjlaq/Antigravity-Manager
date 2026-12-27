/**
 * Unit tests for granular Accounts quota sorting logic.
 * Run: npx tsx src/components/accounts/__tests__/accountSort.test.ts
 */
import type { Account } from '../../../types/account';
import {
    extractAccountResetTime,
    extractAccountWeeklyResetTime,
    nextSortStateOnMetricChange,
    nextSortStateOnToggle,
    parseSavedAccountSortState,
    reorderAccountList,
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
        disabled?: boolean;
        banned?: boolean;
        validationBlocked?: boolean;
        isForbidden?: boolean;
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
        disabled: opts.disabled,
        banned: opts.banned,
        validation_blocked: opts.validationBlocked,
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
        is_forbidden: opts.isForbidden,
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

test('abnormal accounts sink below healthy accounts when sorting by quota or reset_time', () => {
    const nowMs = Date.parse('2026-12-25T00:00:00Z');
    const mixed = [
        makeAccount('disabled-stale-100', {
            disabled: true,
            gemini5h: 100,
            geminiWeekly: 100,
            geminiWeeklyReset: '2026-12-23T16:00:00Z',
        }),
        makeAccount('healthy-48', {
            gemini5h: 0,
            gemini5hReset: '2026-12-25T01:00:00Z',
            geminiWeekly: 48,
            geminiWeeklyReset: '2026-12-30T12:00:00Z',
        }),
        makeAccount('validation-blocked', {
            validationBlocked: true,
            isForbidden: true,
            gemini5h: 100,
            geminiWeekly: 100,
            geminiWeeklyReset: '2026-12-26T00:00:00Z',
        }),
        makeAccount('healthy-96', {
            gemini5h: 86,
            gemini5hReset: '2026-12-25T05:00:00Z',
            geminiWeekly: 96,
            geminiWeeklyReset: '2026-12-31T06:00:00Z',
        }),
        makeAccount('banned-empty', { banned: true, noQuota: true }),
    ];

    const weeklyDesc = sortAccounts(
        mixed,
        { key: 'quota', direction: 'desc', quotaMetric: 'gemini_weekly' },
        nowMs
    ).map(a => a.id);
    assertDeepEqual(weeklyDesc.slice(0, 2), ['healthy-96', 'healthy-48']);
    assertEqual(weeklyDesc[4], 'banned-empty');

    const weeklyAsc = sortAccounts(
        mixed,
        { key: 'quota', direction: 'asc', quotaMetric: 'gemini_weekly' },
        nowMs
    ).map(a => a.id);
    assertDeepEqual(weeklyAsc.slice(0, 2), ['healthy-48', 'healthy-96']);

    const resetAsc = sortAccounts(
        mixed,
        { key: 'quota', direction: 'asc', quotaMetric: 'reset_time' },
        nowMs
    ).map(a => a.id);
    assertDeepEqual(resetAsc.slice(0, 2), ['healthy-48', 'healthy-96']);
});

test('expired reset timestamps sort after active future resets and weekly-exhausted accounts use weekly reset', () => {
    const nowMs = Date.parse('2026-12-25T00:00:00Z');
    const staleFull = makeAccount('stale-expired', {
        gemini5h: 100,
        gemini5hReset: '2026-12-24T07:00:00Z',
        geminiWeekly: 100,
        geminiWeeklyReset: '2026-12-30T17:00:00Z',
    });
    const freshFull = makeAccount('fresh-future', {
        gemini5h: 100,
        gemini5hReset: '2026-12-25T05:00:00Z',
        geminiWeekly: 100,
        geminiWeeklyReset: '2026-12-31T13:00:00Z',
    });
    const cooling5h = makeAccount('cooling-5h', {
        gemini5h: 0,
        gemini5hReset: '2026-12-25T01:00:00Z',
        geminiWeekly: 48,
        geminiWeeklyReset: '2026-12-30T12:00:00Z',
    });
    const weeklyExhausted = makeAccount('weekly-exhausted', {
        gemini5h: 100,
        gemini5hReset: '2026-12-25T04:00:00Z',
        geminiWeekly: 0,
        geminiWeeklyReset: '2026-12-27T06:00:00Z',
        claude5h: 100,
        claude5hReset: '2026-12-25T04:00:00Z',
    });

    // Weekly-exhausted account must report its blocking weekly reset, not the unused 100% 5H reset
    assertEqual(
        extractAccountResetTime(weeklyExhausted, nowMs),
        Date.parse('2026-12-27T06:00:00Z')
    );

    // On gemini_5h tie at 100%, future reset beats stale expired reset
    const tied5h = sortAccounts(
        [staleFull, freshFull],
        { key: 'quota', direction: 'desc', quotaMetric: 'gemini_5h' },
        nowMs
    ).map(a => a.id);
    assertDeepEqual(tied5h, ['fresh-future', 'stale-expired']);

    // On reset_time asc, cooling-5h (+1h) < fresh-future (+5h) < weekly-exhausted (+54h) < stale-expired (expired 5h / +5d weekly)
    const byReset = sortAccounts(
        [staleFull, weeklyExhausted, freshFull, cooling5h],
        { key: 'quota', direction: 'asc', quotaMetric: 'reset_time' },
        nowMs
    ).map(a => a.id);
    assertDeepEqual(byReset, ['cooling-5h', 'fresh-future', 'weekly-exhausted', 'stale-expired']);
});

test('last_used toggle defaults to descending (most recent first) and cycles desc -> asc -> null', () => {
    const start: AccountSortState = { key: null, direction: null, quotaMetric: 'gemini_5h' };
    const s1 = nextSortStateOnToggle(start, 'last_used');
    assertDeepEqual(s1, { key: 'last_used', direction: 'desc', quotaMetric: 'gemini_5h' });
    const s2 = nextSortStateOnToggle(s1, 'last_used');
    assertDeepEqual(s2, { key: 'last_used', direction: 'asc', quotaMetric: 'gemini_5h' });
    const s3 = nextSortStateOnToggle(s2, 'last_used');
    assertDeepEqual(s3, { key: null, direction: null, quotaMetric: 'gemini_5h' });
});

test('parseSavedAccountSortState restores valid persisted sort state and ignores partial values', () => {
    assertDeepEqual(
        parseSavedAccountSortState('quota', 'desc', 'gemini_weekly'),
        { key: 'quota', direction: 'desc', quotaMetric: 'gemini_weekly' }
    );
    assertDeepEqual(
        parseSavedAccountSortState('quota', 'invalid', 'claude_5h'),
        { key: null, direction: null, quotaMetric: 'claude_5h' }
    );
    assertDeepEqual(
        parseSavedAccountSortState(null, null, 'bad_metric'),
        { key: null, direction: null, quotaMetric: 'gemini_5h' }
    );
});

test('reorderAccountList refills only subset slots without moving untouched accounts', () => {
    const full = [{ id: 'a' }, { id: 'b' }, { id: 'c' }, { id: 'd' }, { id: 'e' }];
    // Filtered subset [b, d] dragged to [d, b]
    assertDeepEqual(
        reorderAccountList(full, ['d', 'b']).map(x => x.id),
        ['a', 'd', 'c', 'b', 'e']
    );
    // Page 2 subset [d, e] dragged to [e, d]
    assertDeepEqual(
        reorderAccountList(full, ['e', 'd']).map(x => x.id),
        ['a', 'b', 'c', 'e', 'd']
    );
    // Full list reorder behaves identically to direct order
    assertDeepEqual(
        reorderAccountList(full, ['c', 'a', 'e', 'b', 'd']).map(x => x.id),
        ['c', 'a', 'e', 'b', 'd']
    );
});

test('weekly_reset_time defaults to asc, preserves direction with reset_time, and persists', () => {
    const initial: AccountSortState = { key: null, direction: null, quotaMetric: 'gemini_5h' };
    const toWeeklyReset = nextSortStateOnMetricChange(initial, 'weekly_reset_time');
    assertDeepEqual(toWeeklyReset, {
        key: 'quota',
        direction: 'asc',
        quotaMetric: 'weekly_reset_time',
    });

    const toggledDesc = nextSortStateOnToggle(toWeeklyReset, 'quota');
    assertDeepEqual(toggledDesc, {
        key: 'quota',
        direction: 'desc',
        quotaMetric: 'weekly_reset_time',
    });

    // Switching between weekly_reset_time and reset_time preserves direction
    const switchedToReset = nextSortStateOnMetricChange(toggledDesc, 'reset_time');
    assertDeepEqual(switchedToReset, {
        key: 'quota',
        direction: 'desc',
        quotaMetric: 'reset_time',
    });

    // Switching back to a percentage metric resets to default desc
    const switchedToPct = nextSortStateOnMetricChange(toWeeklyReset, 'gemini_weekly');
    assertDeepEqual(switchedToPct, {
        key: 'quota',
        direction: 'desc',
        quotaMetric: 'gemini_weekly',
    });

    assertDeepEqual(
        parseSavedAccountSortState('quota', 'asc', 'weekly_reset_time'),
        { key: 'quota', direction: 'asc', quotaMetric: 'weekly_reset_time' }
    );
});

test('sorting by weekly_reset_time ignores 5h windows, prefers future weekly resets, and sinks abnormal accounts', () => {
    const nowMs = Date.parse('2026-12-25T04:00:00Z');

    // 100% weekly expiring in 1 day; 5h resets later than cooling5h
    const expiringTomorrow = makeAccount('expiring-tomorrow', {
        gemini5h: 100,
        gemini5hReset: '2026-12-25T09:00:00Z',
        geminiWeekly: 100,
        geminiWeeklyReset: '2026-12-26T04:00:00Z',
        claude5h: 100,
        claude5hReset: '',
        claudeWeekly: 100,
        claudeWeeklyReset: '',
    });

    // 5h is 0% and resets in 1h, but weekly resets in 5 days — weekly_reset_time must ignore 5h
    const cooling5hLateWeekly = makeAccount('cooling-5h-late-weekly', {
        gemini5h: 0,
        gemini5hReset: '2026-12-25T05:00:00Z',
        geminiWeekly: 75,
        geminiWeeklyReset: '2026-12-30T04:00:00Z',
        claude5h: 100,
        claude5hReset: '',
        claudeWeekly: 100,
        claudeWeeklyReset: '',
    });

    // Gemini weekly resets in 6 days, but Claude weekly resets in 2 days -> picks earliest active weekly reset (2 days)
    const earlyClaudeWeekly = makeAccount('early-claude-weekly', {
        gemini5h: 100,
        gemini5hReset: '2026-12-25T08:00:00Z',
        geminiWeekly: 100,
        geminiWeeklyReset: '2026-12-31T04:00:00Z',
        claude5h: 100,
        claude5hReset: '2026-12-25T08:00:00Z',
        claudeWeekly: 90,
        claudeWeeklyReset: '2026-12-27T04:00:00Z',
    });

    // Expired weekly reset timestamp -> ranked after active future weekly resets
    const expiredWeekly = makeAccount('expired-weekly', {
        gemini5h: 100,
        gemini5hReset: '2026-12-25T08:00:00Z',
        geminiWeekly: 100,
        geminiWeeklyReset: '2026-12-23T04:00:00Z',
    });

    // Missing weekly reset timestamp -> ranked at bottom of healthy accounts
    const noWeekly = makeAccount('no-weekly', { noQuota: true });

    // Disabled account with earliest future weekly reset -> must sink below all healthy accounts
    const disabledSoon = {
        ...makeAccount('disabled-soon', {
            gemini5h: 100,
            gemini5hReset: '2026-12-25T06:00:00Z',
            geminiWeekly: 100,
            geminiWeeklyReset: '2026-12-25T12:00:00Z',
        }),
        disabled: true,
    };

    assertEqual(
        extractAccountWeeklyResetTime(cooling5hLateWeekly, nowMs),
        Date.parse('2026-12-30T04:00:00Z')
    );
    assertEqual(
        extractAccountWeeklyResetTime(earlyClaudeWeekly, nowMs),
        Date.parse('2026-12-27T04:00:00Z')
    );
    assertEqual(extractAccountWeeklyResetTime(noWeekly, nowMs), null);

    const input = [
        disabledSoon,
        noWeekly,
        cooling5hLateWeekly,
        expiredWeekly,
        earlyClaudeWeekly,
        expiringTomorrow,
    ];

    const ascOrder = sortAccounts(
        input,
        { key: 'quota', direction: 'asc', quotaMetric: 'weekly_reset_time' },
        nowMs
    ).map(a => a.id);
    assertDeepEqual(ascOrder, [
        'expiring-tomorrow',
        'early-claude-weekly',
        'cooling-5h-late-weekly',
        'expired-weekly',
        'no-weekly',
        'disabled-soon',
    ]);

    const descOrder = sortAccounts(
        input,
        { key: 'quota', direction: 'desc', quotaMetric: 'weekly_reset_time' },
        nowMs
    ).map(a => a.id);
    assertDeepEqual(descOrder, [
        'cooling-5h-late-weekly',
        'early-claude-weekly',
        'expiring-tomorrow',
        'expired-weekly',
        'no-weekly',
        'disabled-soon',
    ]);
});

console.log(`\nResult: ${passed} passed, ${failed} failed`);
if (failed > 0) {
    throw new Error(`${failed} test(s) failed`);
}
