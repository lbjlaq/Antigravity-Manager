import { resolveLocalUsageRange, type LocalUsageRange } from '../localUsageRange';

// This test runs in Node, but is also type-checked by the DOM-only app config.
declare const process: { env: { TZ?: string } };

function assertRange(actual: LocalUsageRange | null, expected: LocalUsageRange | null) {
    const matches = actual === null || expected === null
        ? actual === expected
        : actual.startTsMs === expected.startTsMs && actual.endTsMs === expected.endTsMs;
    if (!matches) throw new Error(`Expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
}

// Use explicit offsets so the expectations are independent of date arithmetic in the UI.
process.env.TZ = 'America/New_York';
const now = new Date('2026-11-02T10:00:00-05:00');
assertRange(resolveLocalUsageRange('custom', '2026-11-01', '2026-11-01', now), {
    startTsMs: Date.parse('2026-11-01T00:00:00-04:00'),
    endTsMs: Date.parse('2026-11-02T00:00:00-05:00') - 1,
});
assertRange(resolveLocalUsageRange('custom', '', '2026-03-08', now), {
    startTsMs: null,
    endTsMs: Date.parse('2026-03-09T00:00:00-04:00') - 1,
});
assertRange(resolveLocalUsageRange('week', '', '', now), {
    startTsMs: Date.parse('2026-10-27T00:00:00-04:00'),
    endTsMs: null,
});
assertRange(resolveLocalUsageRange('today', '', '', now), {
    startTsMs: Date.parse('2026-11-02T00:00:00-05:00'),
    endTsMs: null,
});
assertRange(resolveLocalUsageRange('all', '', '', now), { startTsMs: null, endTsMs: null });
assertRange(resolveLocalUsageRange('custom', '2026-11-02', '2026-11-01', now), null);
assertRange(resolveLocalUsageRange('custom', '2026-02-30', '', now), null);
assertRange(resolveLocalUsageRange('custom', '', '', now), null);

// In Santiago the repeated hour is at the *end* of April 4, not near midnight's start.
process.env.TZ = 'America/Santiago';
assertRange(resolveLocalUsageRange('custom', '2026-04-04', '2026-04-04'), {
    startTsMs: Date.parse('2026-04-04T00:00:00-03:00'),
    endTsMs: Date.parse('2026-04-04T23:59:59.999-04:00'),
});
console.log('9 local usage range checks passed');
