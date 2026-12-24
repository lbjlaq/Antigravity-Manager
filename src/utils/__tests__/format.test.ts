/**
 * Unit tests for countdown formatting and weekly (< 24h) highlight classification.
 * Run via esbuild + node.
 */
import {
    formatTimeRemaining,
    getTimeRemainingColor,
    getWeeklyResetHighlight,
} from '../format';
import { getLiveLimitState } from '../liveLimit';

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

test('formatTimeRemaining and getTimeRemainingColor advance smoothly with explicit nowMs', () => {
    const targetIso = isoAfter(65 * 60 * 1000); // 1h 5m after nowMs
    assertEqual(formatTimeRemaining(targetIso, nowMs), '1h 5m', 'initial 1h 5m');
    assertEqual(getTimeRemainingColor(targetIso, nowMs), 'warning', '1-6h is warning');

    // Advance 10 minutes -> 55m left (< 1h becomes success)
    const laterMs = nowMs + 10 * 60 * 1000;
    assertEqual(formatTimeRemaining(targetIso, laterMs), '0h 55m', '55m left');
    assertEqual(getTimeRemainingColor(targetIso, laterMs), 'success', '<1h is success');

    // Advance past reset -> clamps to 0h 0m
    const expiredMs = nowMs + 70 * 60 * 1000;
    assertEqual(formatTimeRemaining(targetIso, expiredMs), '0h 0m', 'expired clamps to 0h 0m');
    assertEqual(getTimeRemainingColor(targetIso, expiredMs), 'success', 'expired stays success');
});

test('getLiveLimitState advances remaining seconds with explicit nowMs', () => {
    const baseSec = Math.floor(nowMs / 1000);
    const status = {
        model: 'gemini-3.1-flash-image',
        status: 429,
        reason: 'QuotaExhausted',
        until: baseSec + 120,
        detected_at: baseSec - 30,
    };

    const s0 = getLiveLimitState(status, nowMs);
    assertEqual(s0.isActive, true, 'active at t0');
    assertEqual(s0.secondsRemaining, 120, '120s remaining at t0');

    const s1 = getLiveLimitState(status, nowMs + 60 * 1000);
    assertEqual(s1.isActive, true, 'still active after 60s');
    assertEqual(s1.secondsRemaining, 60, '60s remaining after 60s');

    const s2 = getLiveLimitState(status, nowMs + 130 * 1000);
    assertEqual(s2.isActive, false, 'inactive after expiry');
    assertEqual(s2.secondsRemaining, 0, '0s remaining after expiry');
    assertEqual(s2.shouldShow, true, 'still shown within 10m grace after detection');
});

console.log(`\nFormat tests: ${passed} passed, ${failed} failed`);
if (failed > 0) {
    throw new Error(`Format tests failed: ${failed}`);
}
