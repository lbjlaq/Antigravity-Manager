/**
 * Unit tests for countdown formatting and weekly (< 24h) highlight classification.
 * Run via esbuild + node.
 */
import {
    formatTimeRemaining,
    getTimeRemainingColor,
    getWeeklyResetHighlight,
} from '../format';

let passed = 0;
let failed = 0;

function assertEqual<T>(actual: T, expected: T, label?: string): void {
    if (actual !== expected) {
        throw new Error(`${label ? `${label}: ` : ''}expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

function test(name: string, fn: () => void): void {
    try {
        fn();
        passed++;
        console.log(`  ok  ${name}`);
    } catch (err) {
        failed++;
        console.error(`  FAIL  ${name}:`, err);
    }
}

const nowMs = Date.UTC(2026, 11, 13, 0, 0, 0);
const isoAfter = (ms: number): string => new Date(nowMs + ms).toISOString();

test('getWeeklyResetHighlight flags weekly reset < 24h with remaining quota as expiring_quota', () => {
    assertEqual(
        getWeeklyResetHighlight(isoAfter((17 * 60 + 30) * 60 * 1000), 55, nowMs),
        'expiring_quota',
        '17h 30m with 55% left'
    );
    assertEqual(
        getWeeklyResetHighlight(isoAfter((23 * 60 + 59) * 60 * 1000), 1, nowMs),
        'expiring_quota',
        '23h 59m with 1% left'
    );
});

test('getWeeklyResetHighlight flags weekly reset < 24h with 0% quota as refreshing_soon', () => {
    assertEqual(
        getWeeklyResetHighlight(isoAfter((8 * 60 + 15) * 60 * 1000), 0, nowMs),
        'refreshing_soon',
        '8h 15m with 0% left'
    );
});

test('getWeeklyResetHighlight returns none at exact 24h boundary and >= 1d countdowns', () => {
    assertEqual(
        getWeeklyResetHighlight(isoAfter(24 * 3600 * 1000), 55, nowMs),
        'none',
        'exact 24h renders as 1d 0h so no <24h highlight'
    );
    assertEqual(
        getWeeklyResetHighlight(isoAfter((6 * 24 + 23) * 3600 * 1000), 55, nowMs),
        'none',
        '6d 23h'
    );
});

test('getWeeklyResetHighlight returns none for past, zero-diff, empty, undefined, or invalid dates', () => {
    assertEqual(getWeeklyResetHighlight(isoAfter(-5 * 60 * 1000), 55, nowMs), 'none', 'past -5m');
    assertEqual(getWeeklyResetHighlight(isoAfter(0), 55, nowMs), 'none', 'exact now (0 diff)');
    assertEqual(getWeeklyResetHighlight('', 55, nowMs), 'none', 'empty string');
    assertEqual(getWeeklyResetHighlight(undefined, 55, nowMs), 'none', 'undefined');
    assertEqual(getWeeklyResetHighlight('not-a-date', 55, nowMs), 'none', 'invalid date');
});

test('getWeeklyResetHighlight supports numeric Unix timestamp strings', () => {
    const unixSeconds = Math.floor((nowMs + 5 * 3600 * 1000) / 1000).toString();
    assertEqual(
        getWeeklyResetHighlight(unixSeconds, 40, nowMs),
        'expiring_quota',
        'unix seconds 5h ahead'
    );
});

test('formatTimeRemaining and getTimeRemainingColor keep expected formatting', () => {
    assertEqual(formatTimeRemaining('invalid'), '0h 0m', 'invalid time fallback');
    assertEqual(getTimeRemainingColor(undefined), 'gray', 'undefined time color');
});

console.log(`\nFormat tests: ${passed} passed, ${failed} failed`);
if (failed > 0) {
    throw new Error(`Format tests failed: ${failed}`);
}
