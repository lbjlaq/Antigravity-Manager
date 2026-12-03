import {
    ModelFamilyTokenStats,
    ModelPricingRule,
    ModelTokenStats,
    ModelTrendPoint,
    getModelFamilyId,
    resolvePricingRule,
} from '../../utils/modelFamily';

export type DimensionMode = 'model' | 'account' | 'user_tokens';
export type ModelPerspective = 'routed' | 'requested';
export type MetricType = 'tokens' | 'cost';
export type ChartViewType = 'bar' | 'area';

export interface TokenStatsAggregated {
    period: string;
    total_input_tokens: number;
    total_output_tokens: number;
    total_cached_tokens: number;
    total_reasoning_tokens?: number;
    uncached_input_tokens?: number;
    total_tokens: number;
    request_count: number;
}

export interface AccountTokenStats {
    account_email: string;
    total_input_tokens: number;
    total_output_tokens: number;
    total_cached_tokens: number;
    total_reasoning_tokens?: number;
    total_tokens: number;
    request_count: number;
}

export interface TokenStatsSummary {
    total_input_tokens: number;
    total_output_tokens: number;
    total_cached_tokens: number;
    total_reasoning_tokens?: number;
    total_tokens: number;
    total_requests: number;
    unique_accounts: number;
    avg_ttft_ms?: number;
}

export interface AccountTrendPoint {
    period: string;
    account_data: Record<string, number>;
}

export interface UserTokenRankItem {
    id: string;
    username: string;
    token: string;
    total_tokens: number;
    input_tokens: number;
    output_tokens: number;
    requests: number;
    percentage: number;
}

export interface ComputedSummaryMetrics {
    totalTokens: number;
    inputTokens: number;
    outputTokens: number;
    cachedTokens: number;
    uncachedInputTokens: number;
    reasoningTokens: number;
    cacheHitRate: number;
    estimatedCostUsd: number;
    cacheSavingsUsd: number;
    cacheSavingsRatePct: number;
    effectiveCostPerMillion: number;
    avgTokensPerRequest: number;
    avgTtftMs: number | null;
    totalRequests: number;
    uniqueAccounts: number;
    uniqueModelFamilies: number;
    rawModelCount: number;
    inputSharePct: number;
    outputSharePct: number;
    reasoningSharePct: number;
}

export const PRICING_STORAGE_KEY = 'antigravity_model_pricing_v2026';

export const DEFAULT_PRICING: Record<string, ModelPricingRule> = {
    // Google Gemini family
    'gemini-flash': { input: 0.75, output: 3.75, cached: 0.075 },
    'gemini-pro': { input: 2.00, output: 12.00, cached: 0.20 },
    'gemini-2.0-flash': { input: 0.10, output: 0.40, cached: 0.025 },
    'gemini-4-neon': { input: 2.00, output: 12.00, cached: 0.20 },
    'gemini-4-carbon': { input: 2.00, output: 12.00, cached: 0.20 },
    'gemini-4-argon': { input: 2.00, output: 12.00, cached: 0.20 },
    'gemini-4-hydrogen': { input: 0.75, output: 3.75, cached: 0.075 },
    'gemini-pro-orchestrator': { input: 2.00, output: 12.00, cached: 0.20 },
    // Anthropic Claude family
    'claude-sonnet': { input: 3.00, output: 15.00, cached: 0.30 },
    'claude-opus': { input: 5.00, output: 25.00, cached: 0.50 },
    'claude-haiku': { input: 0.80, output: 4.00, cached: 0.08 },
    'claude-fable': { input: 5.00, output: 25.00, cached: 0.50 },
    // OpenAI family
    'gpt-4o': { input: 2.50, output: 10.00, cached: 1.25 },
    'gpt-4o-mini': { input: 0.15, output: 0.60, cached: 0.075 },
    'gpt-5': { input: 2.50, output: 10.00, cached: 1.25 },
    'o3-mini': { input: 1.10, output: 4.40, cached: 0.55 },
    'o1': { input: 15.00, output: 60.00, cached: 7.50 },
    // Fallback default
    'default': { input: 1.00, output: 5.00, cached: 0.10 },
};

export function formatCompactNumber(num: number): string {
    if (!Number.isFinite(num) || num <= 0) return '0';
    if (num >= 1_000_000_000) return `${(num / 1_000_000_000).toFixed(1)}B`;
    if (num >= 1_000_000) return `${(num / 1_000_000).toFixed(1)}M`;
    if (num >= 1_000) return `${(num / 1_000).toFixed(1)}K`;
    return Math.round(num).toLocaleString();
}

export function formatAxisNumber(num: number): string {
    if (!Number.isFinite(num) || num === 0) return '0';
    if (Math.abs(num) >= 1_000_000_000) return `${(num / 1_000_000_000).toFixed(1)}B`;
    if (Math.abs(num) >= 1_000_000) return `${(num / 1_000_000).toFixed(1)}M`;
    if (Math.abs(num) >= 10_000) return `${(num / 1_000).toFixed(0)}K`;
    return Math.round(num).toLocaleString();
}

export function formatCurrency(val: number): string {
    if (!Number.isFinite(val) || val <= 0) return '$0';
    if (val >= 1_000_000) return `$${(val / 1_000_000).toFixed(2)}M`;
    if (val >= 1_000) return `$${(val / 1_000).toFixed(1)}K`;
    if (val >= 100) return `$${val.toFixed(1)}`;
    if (val >= 1) return `$${val.toFixed(2)}`;
    return `$${val.toFixed(3)}`;
}

export function formatLatency(ms?: number | null): string {
    if (!ms || !Number.isFinite(ms) || ms <= 0) return '-';
    if (ms < 1000) return `${Math.round(ms)} ms`;
    return `${(ms / 1000).toFixed(2)} s`;
}

export function calculateModelCost(
    m: ModelTokenStats,
    getPricing: (modelName: string) => ModelPricingRule
): number {
    const p = getPricing(m.model);
    const cached = m.total_cached_tokens || 0;
    const uncachedInput = (cached > 0 && m.total_input_tokens < cached)
        ? m.total_input_tokens
        : Math.max(0, m.total_input_tokens - cached);
    const inputCost = (uncachedInput * p.input) / 1_000_000;
    const cacheCost = (cached * p.cached) / 1_000_000;
    const outputCost = (m.total_output_tokens * p.output) / 1_000_000;
    return inputCost + cacheCost + outputCost;
}

/**
 * Calculates exact USD saved by prompt caching relative to uncached input pricing
 * for each model, using resolved pricing rules instead of hardcoded constants.
 */
export function calculateModelCacheSavings(
    m: ModelTokenStats,
    getPricing: (modelName: string) => ModelPricingRule
): number {
    const cached = m.total_cached_tokens || 0;
    if (cached <= 0) return 0;
    const p = getPricing(m.model);
    const deltaPerMillion = Math.max(0, p.input - p.cached);
    return (cached * deltaPerMillion) / 1_000_000;
}

export function computeSummaryMetrics(
    summary: TokenStatsSummary | null,
    modelData: ModelTokenStats[],
    modelFamilyGroups: ModelFamilyTokenStats[],
    accountData: AccountTokenStats[],
    pricing: Record<string, ModelPricingRule>
): ComputedSummaryMetrics {
    const getPricing = (name: string) => resolvePricingRule(name, pricing);

    const inputTokens = summary?.total_input_tokens ?? 0;
    const outputTokens = summary?.total_output_tokens ?? 0;
    const cachedTokens = summary?.total_cached_tokens ?? 0;
    const reasoningTokens = summary?.total_reasoning_tokens ?? 0;
    const totalTokens = summary?.total_tokens ?? 0;
    const totalRequests = summary?.total_requests ?? 0;
    const uniqueAccounts = summary?.unique_accounts ?? accountData.length;

    const uncachedInputTokens = (cachedTokens > 0 && inputTokens < cachedTokens)
        ? inputTokens
        : Math.max(0, inputTokens - cachedTokens);

    const cacheHitRate = inputTokens > 0
        ? Math.min(100, (cachedTokens / inputTokens) * 100)
        : 0;

    const estimatedCostUsd = modelData.reduce(
        (sum, m) => sum + calculateModelCost(m, getPricing),
        0
    );
    const cacheSavingsUsd = modelData.reduce(
        (sum, m) => sum + calculateModelCacheSavings(m, getPricing),
        0
    );
    const uncachedBaselineCost = estimatedCostUsd + cacheSavingsUsd;
    const cacheSavingsRatePct = uncachedBaselineCost > 0
        ? Math.min(100, (cacheSavingsUsd / uncachedBaselineCost) * 100)
        : 0;

    const effectiveCostPerMillion = totalTokens > 0
        ? (estimatedCostUsd / totalTokens) * 1_000_000
        : 0;
    const avgTokensPerRequest = totalRequests > 0
        ? totalTokens / totalRequests
        : 0;

    const avgTtftMs = summary?.avg_ttft_ms && summary.avg_ttft_ms > 0
        ? summary.avg_ttft_ms
        : null;

    const denom = Math.max(1, totalTokens);
    const inputSharePct = (inputTokens / denom) * 100;
    const outputSharePct = (outputTokens / denom) * 100;
    const reasoningSharePct = (reasoningTokens / denom) * 100;

    return {
        totalTokens,
        inputTokens,
        outputTokens,
        cachedTokens,
        uncachedInputTokens,
        reasoningTokens,
        cacheHitRate,
        estimatedCostUsd,
        cacheSavingsUsd,
        cacheSavingsRatePct,
        effectiveCostPerMillion,
        avgTokensPerRequest,
        avgTtftMs,
        totalRequests,
        uniqueAccounts,
        uniqueModelFamilies: modelFamilyGroups.length,
        rawModelCount: modelData.length,
        inputSharePct,
        outputSharePct,
        reasoningSharePct,
    };
}

/**
 * Caps account trend series to Top N accounts + "Other" so charts stay within the 8-color
 * categorical ceiling and remain legible with many accounts.
 */
export function aggregateAccountTrends(
    accountTrend: AccountTrendPoint[],
    topN: number = 6,
    otherLabel: string = 'Other'
): {
    transformedTrend: Record<string, any>[];
    displayAccountKeys: string[];
} {
    const accountTotals: Record<string, number> = {};
    const accountsSet = new Set<string>();

    for (const point of accountTrend) {
        for (const [acc, val] of Object.entries(point.account_data)) {
            accountsSet.add(acc);
            accountTotals[acc] = (accountTotals[acc] || 0) + val;
        }
    }

    const sortedAccounts = Array.from(accountsSet).sort(
        (a, b) => (accountTotals[b] || 0) - (accountTotals[a] || 0)
    );
    const topAccounts = sortedAccounts.slice(0, topN);
    const hasOther = sortedAccounts.length > topN;
    const displayAccountKeys = hasOther ? [...topAccounts, otherLabel] : topAccounts;

    const transformedTrend = accountTrend.map((point) => {
        const row: Record<string, any> = { period: point.period };
        let otherSum = 0;
        for (const [acc, val] of Object.entries(point.account_data)) {
            if (topAccounts.includes(acc)) {
                row[acc] = val;
            } else {
                otherSum += val;
            }
        }
        if (hasOther) {
            row[otherLabel] = otherSum;
        }
        return row;
    });

    return { transformedTrend, displayAccountKeys };
}

/**
 * Computes per-bucket estimated USD spending using model trend breakdowns and resolved
 * model effective rates, falling back smoothly to aggregate effective cost per token.
 */
export function buildPeriodCostSeries(
    timelineData: TokenStatsAggregated[],
    modelTrend: ModelTrendPoint[],
    modelFamilyGroups: ModelFamilyTokenStats[],
    modelData: ModelTokenStats[],
    pricing: Record<string, ModelPricingRule>,
    totalEstimatedCost: number,
    totalTokens: number
): number[] {
    const getPricing = (name: string) => resolvePricingRule(name, pricing);
    const familyRateMap = new Map<string, number>();
    for (const fam of modelFamilyGroups) {
        if (fam.total_tokens > 0) {
            familyRateMap.set(fam.familyId, fam.cost / fam.total_tokens);
        }
    }
    const rawRateMap = new Map<string, number>();
    for (const m of modelData) {
        if (m.total_tokens > 0) {
            rawRateMap.set(m.model, calculateModelCost(m, getPricing) / m.total_tokens);
        }
    }

    const globalFallbackRate = totalTokens > 0
        ? totalEstimatedCost / totalTokens
        : ((DEFAULT_PRICING['default'].input + DEFAULT_PRICING['default'].output) / 2) / 1_000_000;

    if (modelTrend.length > 0) {
        const recent = modelTrend.slice(-16);
        return recent.map((point) => {
            let bucketCost = 0;
            for (const [modelName, tokens] of Object.entries(point.model_data)) {
                const famId = getModelFamilyId(modelName);
                const rate = rawRateMap.get(modelName)
                    ?? familyRateMap.get(famId)
                    ?? globalFallbackRate;
                bucketCost += tokens * rate;
            }
            return bucketCost;
        });
    }

    if (timelineData.length > 0) {
        return timelineData.slice(-16).map((point) => point.total_tokens * globalFallbackRate);
    }

    return [];
}

export interface HeatmapDayCell {
    date: string;
    totalTokens: number;
    requestCount: number;
    inputTokens: number;
    outputTokens: number;
    cachedTokens: number;
    level: 0 | 1 | 2 | 3 | 4;
    isFuture: boolean;
}

export interface HeatmapSummary {
    weeks: HeatmapDayCell[][];
    monthMarkers: { label: string; weekIndex: number }[];
    activeDays: number;
    totalTokens91d: number;
    totalRequests91d: number;
    peakDay: { date: string; totalTokens: number } | null;
    currentStreakDays: number;
    recentActiveRows: HeatmapDayCell[];
}

export function formatLocalDateIso(date: Date): string {
    const y = date.getFullYear();
    const m = String(date.getMonth() + 1).padStart(2, '0');
    const d = String(date.getDate()).padStart(2, '0');
    return `${y}-${m}-${d}`;
}

export function buildHeatmapGrid(
    dailyData: TokenStatsAggregated[],
    now: Date = new Date()
): HeatmapSummary {
    const dataMap = new Map<string, TokenStatsAggregated>();
    for (const item of dailyData) {
        dataMap.set(item.period, item);
    }

    const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
    const todayIso = formatLocalDateIso(today);

    // Build 13 weeks (91 days) ending on Saturday of the current week so columns stay aligned Sun..Sat
    const endOfGrid = new Date(today);
    const daysUntilSaturday = 6 - today.getDay();
    endOfGrid.setDate(today.getDate() + daysUntilSaturday);

    const startOfGrid = new Date(endOfGrid);
    startOfGrid.setDate(endOfGrid.getDate() - 90); // 91 days inclusive

    const rawCells: Omit<HeatmapDayCell, 'level'>[] = [];
    let maxTokens = 0;
    let totalTokens91d = 0;
    let totalRequests91d = 0;
    let activeDays = 0;
    let peakDay: { date: string; totalTokens: number } | null = null;

    for (let i = 0; i < 91; i++) {
        const d = new Date(startOfGrid);
        d.setDate(startOfGrid.getDate() + i);
        const iso = formatLocalDateIso(d);
        const isFuture = iso > todayIso;
        const entry = !isFuture ? dataMap.get(iso) : undefined;
        const tokens = entry?.total_tokens ?? 0;
        const requests = entry?.request_count ?? 0;

        if (!isFuture && tokens > 0) {
            activeDays++;
            totalTokens91d += tokens;
            totalRequests91d += requests;
            if (tokens > maxTokens) maxTokens = tokens;
            if (!peakDay || tokens > peakDay.totalTokens) {
                peakDay = { date: iso, totalTokens: tokens };
            }
        }

        rawCells.push({
            date: iso,
            totalTokens: tokens,
            requestCount: requests,
            inputTokens: entry?.total_input_tokens ?? 0,
            outputTokens: entry?.total_output_tokens ?? 0,
            cachedTokens: entry?.total_cached_tokens ?? 0,
            isFuture,
        });
    }

    const toLevel = (tokens: number, isFuture: boolean): 0 | 1 | 2 | 3 | 4 => {
        if (isFuture || tokens <= 0 || maxTokens <= 0) return 0;
        const ratio = tokens / maxTokens;
        if (ratio >= 0.75) return 4;
        if (ratio >= 0.45) return 3;
        if (ratio >= 0.2) return 2;
        return 1;
    };

    const weeks: HeatmapDayCell[][] = [];
    const monthMarkers: { label: string; weekIndex: number }[] = [];
    let lastMonth = '';

    for (let w = 0; w < 13; w++) {
        const weekSlice: HeatmapDayCell[] = [];
        for (let dow = 0; dow < 7; dow++) {
            const cell = rawCells[w * 7 + dow];
            weekSlice.push({ ...cell, level: toLevel(cell.totalTokens, cell.isFuture) });
            if (dow === 0) {
                const monthKey = cell.date.slice(0, 7);
                if (monthKey !== lastMonth) {
                    lastMonth = monthKey;
                    const monthIdx = Number(cell.date.slice(5, 7));
                    monthMarkers.push({ label: `${monthIdx}`, weekIndex: w });
                }
            }
        }
        weeks.push(weekSlice);
    }

    // Current consecutive active streak ending today (or yesterday if today has 0 so far)
    let currentStreakDays = 0;
    const checkDate = new Date(today);
    const todayEntry = dataMap.get(todayIso);
    if (!todayEntry || todayEntry.total_tokens === 0) {
        checkDate.setDate(checkDate.getDate() - 1);
    }
    while (true) {
        const iso = formatLocalDateIso(checkDate);
        const entry = dataMap.get(iso);
        if (entry && entry.total_tokens > 0) {
            currentStreakDays++;
            checkDate.setDate(checkDate.getDate() - 1);
        } else {
            break;
        }
    }

    const recentActiveRows = rawCells
        .filter((c) => !c.isFuture && (c.totalTokens > 0 || c.requestCount > 0))
        .map((c) => ({ ...c, level: toLevel(c.totalTokens, false) }))
        .sort((a, b) => b.date.localeCompare(a.date));

    return {
        weeks,
        monthMarkers,
        activeDays,
        totalTokens91d,
        totalRequests91d,
        peakDay,
        currentStreakDays,
        recentActiveRows,
    };
}

export interface HourlyRhythmSlot {
    hourIndex: number;
    label: string;
    totalTokens: number;
    inputTokens: number;
    outputTokens: number;
    cachedTokens: number;
    requestCount: number;
    isPeak: boolean;
    level: 0 | 1 | 2 | 3 | 4;
}

export interface HourlyRhythmSummary {
    slots: HourlyRhythmSlot[];
    totalTokens24h: number;
    totalRequests24h: number;
    peakSlot: HourlyRhythmSlot | null;
}

export function buildHourlyRhythm(hourlyData: TokenStatsAggregated[]): HourlyRhythmSummary {
    const slotsMap = new Array<Omit<HourlyRhythmSlot, 'isPeak' | 'level'>>(24);
    for (let h = 0; h < 24; h++) {
        slotsMap[h] = {
            hourIndex: h,
            label: `${String(h).padStart(2, '0')}:00`,
            totalTokens: 0,
            inputTokens: 0,
            outputTokens: 0,
            cachedTokens: 0,
            requestCount: 0,
        };
    }

    for (const item of hourlyData) {
        const timePart = item.period.split(' ')[1] || item.period;
        const hourNum = parseInt(timePart.slice(0, 2), 10);
        if (Number.isInteger(hourNum) && hourNum >= 0 && hourNum <= 23) {
            slotsMap[hourNum].totalTokens += item.total_tokens;
            slotsMap[hourNum].inputTokens += item.total_input_tokens;
            slotsMap[hourNum].outputTokens += item.total_output_tokens;
            slotsMap[hourNum].cachedTokens += item.total_cached_tokens;
            slotsMap[hourNum].requestCount += item.request_count;
        }
    }

    let maxTokens = 0;
    let peakHourIndex = -1;
    let totalTokens24h = 0;
    let totalRequests24h = 0;

    for (const slot of slotsMap) {
        totalTokens24h += slot.totalTokens;
        totalRequests24h += slot.requestCount;
        if (slot.totalTokens > maxTokens) {
            maxTokens = slot.totalTokens;
            peakHourIndex = slot.hourIndex;
        }
    }

    const slots: HourlyRhythmSlot[] = slotsMap.map((slot) => {
        let level: 0 | 1 | 2 | 3 | 4 = 0;
        if (slot.totalTokens > 0 && maxTokens > 0) {
            const ratio = slot.totalTokens / maxTokens;
            if (ratio >= 0.75) level = 4;
            else if (ratio >= 0.45) level = 3;
            else if (ratio >= 0.2) level = 2;
            else level = 1;
        }
        return {
            ...slot,
            isPeak: slot.hourIndex === peakHourIndex && maxTokens > 0,
            level,
        };
    });

    const peakSlot = peakHourIndex >= 0 ? slots[peakHourIndex] : null;

    return {
        slots,
        totalTokens24h,
        totalRequests24h,
        peakSlot,
    };
}
