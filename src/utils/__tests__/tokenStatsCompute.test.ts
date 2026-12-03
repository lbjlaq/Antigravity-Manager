/**
 * Unit tests for refactored Token Stats computation and data-viz palette utilities.
 * Run: npx tsx src/utils/__tests__/tokenStatsCompute.test.ts
 */
import {
    DEFAULT_PRICING,
    aggregateAccountTrends,
    buildHeatmapGrid,
    buildHourlyRhythm,
    buildPeriodCostSeries,
    calculateModelCacheSavings,
    calculateModelCost,
    computeSummaryMetrics,
} from '../../components/token_stats/tokenStatsCompute';
import {
    buildEntityColorMap,
    CATEGORICAL_DARK,
    CATEGORICAL_LIGHT,
} from '../../components/token_stats/chartPalette';
import { groupModelTokenStatsByFamily, resolvePricingRule } from '../modelFamily';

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

function assertNear(actual: number, expected: number, eps = 1e-6, msg?: string): void {
    if (Math.abs(actual - expected) > eps) {
        throw new Error(`${msg ? msg + ': ' : ''}expected ~${expected}, got ${actual}`);
    }
}

async function runTests() {
    console.log('--- Starting Token Stats Compute Unit Tests ---');

    await test('1. Exact model-aware cost and cache savings replace hardcoded $1.50/$2.00 rates', () => {
        const getPricing = (m: string) => resolvePricingRule(m, DEFAULT_PRICING);
        // claude-opus: input $5.00, output $25.00, cached $0.50 -> savings = (5.00 - 0.50) * 1M = $4.50
        const claudeOpus = {
            model: 'claude-opus-5-5',
            total_input_tokens: 2_000_000, // 1M uncached + 1M cached
            total_output_tokens: 500_000,
            total_cached_tokens: 1_000_000,
            total_reasoning_tokens: 100_000,
            total_tokens: 2_500_000,
            request_count: 10,
        };
        assertNear(calculateModelCost(claudeOpus, getPricing), 5.0 + 0.5 + 12.5, 1e-6, 'claude cost');
        assertNear(calculateModelCacheSavings(claudeOpus, getPricing), 4.5, 1e-6, 'claude cache savings');

        // gemini-2.0-flash: input $0.10, cached $0.025 -> savings = (0.10 - 0.025) * 1M = $0.075
        const flash20 = {
            model: 'gemini-2.0-flash',
            total_input_tokens: 1_000_000,
            total_output_tokens: 0,
            total_cached_tokens: 1_000_000,
            total_reasoning_tokens: 0,
            total_tokens: 1_000_000,
            request_count: 5,
        };
        assertNear(calculateModelCacheSavings(flash20, getPricing), 0.075, 1e-6, 'flash 2.0 cache savings');
    });

    await test('2. computeSummaryMetrics aggregates cost, savings, hit rate, and shares consistently', () => {
        const getPricing = (m: string) => resolvePricingRule(m, DEFAULT_PRICING);
        const models = [
            {
                model: 'claude-sonnet-4-6',
                total_input_tokens: 1_000_000,
                total_output_tokens: 200_000,
                total_cached_tokens: 800_000,
                total_reasoning_tokens: 50_000,
                total_tokens: 1_200_000,
                request_count: 20,
                avg_ttft_ms: 420,
            },
        ];
        const families = groupModelTokenStatsByFamily(models, (m) => calculateModelCost(m, getPricing));
        const summary = {
            total_input_tokens: 1_000_000,
            total_output_tokens: 200_000,
            total_cached_tokens: 800_000,
            total_reasoning_tokens: 50_000,
            total_tokens: 1_200_000,
            total_requests: 20,
            unique_accounts: 2,
            avg_ttft_ms: 420,
        };
        const metrics = computeSummaryMetrics(summary, models, families, [], DEFAULT_PRICING);
        // Cost: 0.2M * 3 + 0.8M * 0.3 + 0.2M * 15 = 0.6 + 0.24 + 3.0 = 3.84
        assertNear(metrics.estimatedCostUsd, 3.84, 1e-6, 'estimatedCostUsd');
        // Savings: 0.8M * (3.0 - 0.3) = 2.16
        assertNear(metrics.cacheSavingsUsd, 2.16, 1e-6, 'cacheSavingsUsd');
        assertNear(metrics.cacheHitRate, 80.0, 1e-6, 'cacheHitRate');
        assertEqual(metrics.avgTtftMs, 420);
        assertEqual(metrics.uniqueModelFamilies, 1);
    });

    await test('3. aggregateAccountTrends caps series at topN + Other (<= 8 categorical colors)', () => {
        const trend = [
            {
                period: '10:00',
                account_data: {
                    a1: 100, a2: 90, a3: 80, a4: 70, a5: 60, a6: 50, a7: 40, a8: 30, a9: 20,
                },
            },
        ];
        const res = aggregateAccountTrends(trend, 6, 'Other');
        assertEqual(res.displayAccountKeys.length, 7, '6 named + Other');
        assertEqual(res.displayAccountKeys[6], 'Other');
        assertEqual(res.transformedTrend[0].Other, 90, '40 + 30 + 20');
    });

    await test('4. buildPeriodCostSeries reflects true model-weighted cost instead of input tokens', () => {
        const getPricing = (m: string) => resolvePricingRule(m, DEFAULT_PRICING);
        const models = [
            {
                model: 'claude-opus-5-5',
                total_input_tokens: 1_000_000,
                total_output_tokens: 1_000_000,
                total_cached_tokens: 0,
                total_tokens: 2_000_000,
                request_count: 10,
            },
        ];
        const families = groupModelTokenStatsByFamily(models, (m) => calculateModelCost(m, getPricing));
        const modelTrend = [
            { period: '10:00', model_data: { 'claude-opus-5-5': 1_000_000 } },
            { period: '11:00', model_data: { 'claude-opus-5-5': 2_000_000 } },
        ];
        const series = buildPeriodCostSeries([], modelTrend, families, models, DEFAULT_PRICING, 30, 2_000_000);
        assertEqual(series.length, 2);
        assertNear(series[0], 15.0, 1e-6, 'first bucket cost');
        assertNear(series[1], 30.0, 1e-6, 'second bucket cost');
    });

    await test('5. buildEntityColorMap keeps entity colors stable across subsets', () => {
        const full = ['claude-opus-5-5', 'gemini-3.8-flash', 'gpt-4o', 'Other'];
        const filtered = ['claude-opus-5-5', 'gpt-4o'];
        const fullMap = buildEntityColorMap(full, 'Other', false);
        const filteredMap = buildEntityColorMap(filtered, 'Other', false);
        assertEqual(filteredMap['claude-opus-5-5'], fullMap['claude-opus-5-5'], 'claude keeps same color');
        assertEqual(filteredMap['gpt-4o'], fullMap['gpt-4o'], 'gpt-4o keeps same color');
        assertEqual(CATEGORICAL_LIGHT.includes(fullMap['claude-opus-5-5'] as any), true);
        const darkMap = buildEntityColorMap(full, 'Other', true);
        assertEqual(CATEGORICAL_DARK.includes(darkMap['claude-opus-5-5'] as any), true);
    });

    await test('6. buildHeatmapGrid computes 13x7 weeks, active days, peak day, and streak', () => {
        const now = new Date(2026, 11, 3, 12, 0, 0); // 2026-12-03 (Thursday)
        const daily = [
            { period: '2026-12-01', total_input_tokens: 100, total_output_tokens: 50, total_cached_tokens: 0, total_tokens: 150, request_count: 1 },
            { period: '2026-12-02', total_input_tokens: 400, total_output_tokens: 100, total_cached_tokens: 0, total_tokens: 500, request_count: 3 },
            { period: '2026-12-03', total_input_tokens: 200, total_output_tokens: 100, total_cached_tokens: 0, total_tokens: 300, request_count: 2 },
        ];
        const grid = buildHeatmapGrid(daily, now);
        assertEqual(grid.weeks.length, 13, '13 weeks');
        assertEqual(grid.weeks[0].length, 7, '7 days per week');
        assertEqual(grid.activeDays, 3);
        assertEqual(grid.currentStreakDays, 3);
        assertEqual(grid.peakDay?.date, '2026-12-02');
        assertEqual(grid.totalTokens91d, 950);
    });

    await test('7. buildHourlyRhythm maps 24 hour slots and marks peak hour', () => {
        const hourly = [
            { period: '2026-12-03 09:00', total_input_tokens: 100, total_output_tokens: 50, total_cached_tokens: 0, total_tokens: 150, request_count: 2 },
            { period: '2026-12-03 14:00', total_input_tokens: 900, total_output_tokens: 300, total_cached_tokens: 0, total_tokens: 1200, request_count: 8 },
        ];
        const rhythm = buildHourlyRhythm(hourly);
        assertEqual(rhythm.slots.length, 24);
        assertEqual(rhythm.peakSlot?.hourIndex, 14);
        assertEqual(rhythm.peakSlot?.isPeak, true);
        assertEqual(rhythm.totalTokens24h, 1350);
        assertEqual(rhythm.totalRequests24h, 10);
    });

    console.log(`\nToken Stats Compute Tests Summary: ${passed} passed, ${failed} failed.\n`);
    if (failed > 0) {
        throw new Error(`Token Stats Compute tests failed: ${failed}`);
    }
}

runTests();
