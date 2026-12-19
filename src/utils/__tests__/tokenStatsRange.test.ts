/**
 * Unit tests for Token Stats time-range resolution and axis tick formatting.
 * Run: npx tsx src/utils/__tests__/tokenStatsRange.test.ts
 */
import {
    startOfLocalDaySeconds,
    resolveTokenStatsRange,
    formatTokenStatsAxisTick,
    createLatestRequestGuard,
} from '../tokenStatsRange';

let passed = 0;
let failed = 0;

async function test(description: string, fn: () => void | Promise<void>): Promise<void> {
    try {
        await fn();
        passed++;
        console.log(`  PASS: ${description}`);
    } catch (err) {
        failed++;
        console.error(`  FAIL: ${description} — ${(err as Error).message}`);
    }
}

function assertEqual<T>(actual: T, expected: T, msg?: string): void {
    if (actual !== expected) {
        throw new Error(`${msg ? msg + ': ' : ''}expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

function assertTrue(condition: boolean, msg: string): void {
    if (!condition) {
        throw new Error(msg);
    }
}

async function runTests() {
    console.log('--- Starting Token Stats Range Unit Tests ---');

    const fixedNow = new Date(2026, 10, 30, 18, 21, 11); // 2026-11-30 18:21:11 local
    const nowSec = Math.floor(fixedNow.getTime() / 1000);

    await test('1. minute + 1h resolves to rolling past 1 hour with 1m bucket', () => {
        const res = resolveTokenStatsRange('minute', '1h', fixedNow);
        assertEqual(res.startTs, nowSec - 3600, 'startTs');
        assertEqual(res.bucket, 'minute', 'bucket');
        assertEqual(res.stepMinutes, 1, 'stepMinutes');
        assertEqual(res.minutes, 60, 'minutes');
        assertEqual(res.hours, 1, 'hours');
        assertEqual(res.days, 1, 'days');
    });

    await test('2. minute + 24h resolves to rolling past 24 hours with 5m bucket', () => {
        const res = resolveTokenStatsRange('minute', '24h', fixedNow);
        assertEqual(res.startTs, nowSec - 86400, 'startTs');
        assertEqual(res.bucket, 'minute', 'bucket');
        assertEqual(res.stepMinutes, 5, 'stepMinutes');
        assertEqual(res.minutes, 1440, 'minutes');
        assertEqual(res.hours, 24, 'hours');
        assertEqual(res.days, 1, 'days');
    });

    await test('3. daily resolves to local midnight 2026-11-30 00:00:00 and hourly bucket', () => {
        const res = resolveTokenStatsRange('daily', '1h', fixedNow);
        const expectedMidnight = Math.floor(new Date(2026, 10, 30, 0, 0, 0, 0).getTime() / 1000);
        assertEqual(res.startTs, expectedMidnight, 'startTs');
        assertEqual(res.bucket, 'hourly', 'bucket');
        assertEqual(res.hours, 24, 'hours');
        assertEqual(res.days, 1, 'days');

        const hourlyRes = resolveTokenStatsRange('hourly', '1h', fixedNow);
        assertTrue(res.startTs !== hourlyRes.startTs, 'daily and hourly should have distinct startTs at 18:21:11');
    });

    await test('4. hourly resolves to rolling past 24 hours and hourly bucket', () => {
        const res = resolveTokenStatsRange('hourly', '1h', fixedNow);
        assertEqual(res.startTs, nowSec - 86400, 'startTs');
        assertEqual(res.bucket, 'hourly', 'bucket');
        assertEqual(res.hours, 24, 'hours');
        assertEqual(res.days, 1, 'days');
    });

    await test('5. weekly resolves to local midnight 7 calendar days incl. today (2026-11-24 00:00:00)', () => {
        const res = resolveTokenStatsRange('weekly', '1h', fixedNow);
        const expectedStart = Math.floor(new Date(2026, 10, 24, 0, 0, 0, 0).getTime() / 1000);
        assertEqual(res.startTs, expectedStart, 'startTs');
        assertEqual(startOfLocalDaySeconds(fixedNow, 6), expectedStart, 'startOfLocalDaySeconds(now, 6)');
        assertEqual(res.bucket, 'daily', 'bucket');
        assertEqual(res.days, 7, 'days');
        assertEqual(res.hours, 168, 'hours');
    });

    await test('6. all resolves to startTs = 0 and daily bucket', () => {
        const res = resolveTokenStatsRange('all', '1h', fixedNow);
        assertEqual(res.startTs, 0, 'startTs');
        assertEqual(res.bucket, 'daily', 'bucket');
        assertEqual(res.hours, 0, 'hours');
        assertEqual(res.days, 0, 'days');
    });

    await test('7. Monotonicity: minute(1h) >= daily >= hourly > weekly > all for afternoon timestamp', () => {
        const m1h = resolveTokenStatsRange('minute', '1h', fixedNow);
        const daily = resolveTokenStatsRange('daily', '1h', fixedNow);
        const hourly = resolveTokenStatsRange('hourly', '1h', fixedNow);
        const weekly = resolveTokenStatsRange('weekly', '1h', fixedNow);
        const all = resolveTokenStatsRange('all', '1h', fixedNow);

        assertTrue(m1h.startTs >= daily.startTs, 'minute(1h) >= daily');
        assertTrue(daily.startTs >= hourly.startTs, 'daily >= hourly');
        assertTrue(hourly.startTs > weekly.startTs, 'hourly > weekly');
        assertTrue(weekly.startTs > all.startTs, 'weekly > all');
    });

    await test('8. formatTokenStatsAxisTick formats ticks for all 5 TimeRange values', () => {
        assertEqual(formatTokenStatsAxisTick('2026-11-30 18:21', 'minute'), '18:21', 'minute');
        assertEqual(formatTokenStatsAxisTick('2026-11-30 18:00', 'daily'), '18:00', 'daily');
        assertEqual(formatTokenStatsAxisTick('2026-11-30 18:00', 'hourly'), '18:00', 'hourly');
        assertEqual(formatTokenStatsAxisTick('2026-11-30', 'weekly'), '11/30', 'weekly');
        assertEqual(formatTokenStatsAxisTick('2026-11-30', 'all'), '11/30', 'all');
        assertEqual(formatTokenStatsAxisTick(0, 'hourly'), '0', 'numeric tick coercion');
        assertEqual(formatTokenStatsAxisTick('', 'daily'), '', 'empty tick');
    });

    await test('9. createLatestRequestGuard drops out-of-order stale response when newer request completes first', async () => {
        const guard = createLatestRequestGuard();
        let committedValue = 'initial';
        let loading = false;

        async function runFetch(label: string, delayMs: number): Promise<void> {
            const token = guard.next();
            loading = true;
            await new Promise(resolve => setTimeout(resolve, delayMs));
            if (!guard.isCurrent(token)) {
                return;
            }
            committedValue = label;
            loading = false;
        }

        const slowReq = runFetch('daily-stale', 40);
        const fastReq = runFetch('weekly-latest', 5);
        await fastReq;
        assertEqual(committedValue, 'weekly-latest', 'fast request commits latest state');
        assertEqual(loading, false, 'latest request clears loading when finished');

        await slowReq;
        assertEqual(committedValue, 'weekly-latest', 'stale request must not overwrite newer state');
    });

    await test('10. createLatestRequestGuard.invalidate cancels in-flight fetch on unmount/tab switch and allows future requests', async () => {
        const guard = createLatestRequestGuard();
        let committed = 0;

        const token1 = guard.next();
        assertTrue(guard.isCurrent(token1), 'newly issued token is current');

        guard.invalidate();
        assertEqual(guard.isCurrent(token1), false, 'invalidate marks in-flight token stale');

        if (guard.isCurrent(token1)) {
            committed++;
        }
        assertEqual(committed, 0, 'cancelled token must not commit');

        const token2 = guard.next();
        assertTrue(guard.isCurrent(token2), 'new token after invalidate becomes current');
        assertEqual(guard.isCurrent(token1), false, 'older token remains stale');
    });

    console.log(`\nToken Stats Range Tests Summary: ${passed} passed, ${failed} failed.\n`);
    if (failed > 0) {
        throw new Error(`Token Stats Range tests failed: ${failed}`);
    }
}

runTests();
