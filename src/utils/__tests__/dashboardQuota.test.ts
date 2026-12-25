// Run with npx tsx src/utils/__tests__/dashboardQuota.test.ts
import { extractGroupQuotaPercentage } from '../modelCategory';
import { getGroupQuotaSummaries } from '../quotaDisplay';

const bucket = (bucket_id: string, remaining_fraction: number, window = '5h') => ({
    bucket_id, remaining_fraction, window, reset_time: '',
});
const models = [{ name: 'gemini-3-flash', percentage: 20, reset_time: '' }];
const groups = [
    { display_name: 'Gemini Models', buckets: [bucket('pro-5h', 1), bucket('flash-5h', 0.2), bucket('gemini-weekly', 0.6, 'weekly')] },
    { display_name: 'Gemini Models', buckets: [bucket('flash-7d', 0.4, 'rolling')] },
    { display_name: 'Claude & GPT', buckets: [bucket('3p-5h', 0.05)] },
    { display_name: 'Gemini 4 Argon', buckets: [bucket('argon-5h', 0.01)] },
];

// A full bucket must not mask the limiting bucket (#2333), regardless of response order.
for (const quota_groups of [groups, [...groups].reverse().map(g => ({ ...g, buckets: [...g.buckets].reverse() }))]) {
    const quota = { models, quota_groups };
    const detail = getGroupQuotaSummaries(quota_groups, models, 'pro').find(g => g.key === 'gemini');
    for (const [window, expected, shown] of [
        ['5h', 20, detail?.fiveHour?.percentage],
        ['weekly', 40, detail?.weekly?.percentage],
    ] as const) {
        const actual = extractGroupQuotaPercentage(quota, 'gemini', window);
        if (actual !== expected || actual !== shown) {
            throw new Error(window + ': dashboard=' + actual + ', detail=' + shown + ', expected=' + expected);
        }
    }
    if (extractGroupQuotaPercentage(quota, 'claude', '5h') !== 5 || extractGroupQuotaPercentage(quota, 'claude', 'weekly') !== null) {
        throw new Error('Third-party quota windows must remain independent');
    }
}

const exhausted = { quota_groups: [{ buckets: [bucket('first', 1), bucket('last', 0)] }] };
if (extractGroupQuotaPercentage(exhausted, 'gemini', '5h') !== 0) {
    throw new Error('An exhausted quota must not fall back to a full bucket');
}

const explicitNow = Date.UTC(2026, 11, 25, 0, 0, 0);
const explicitResetAt = explicitNow + 7 * 3600 * 1000;
const explicitResetIso = new Date(explicitResetAt).toISOString();
const fallbackModels = [{ name: 'gemini-3.8-flash-low', percentage: 60, reset_time: explicitResetIso }];
const asWeekly = getGroupQuotaSummaries([], fallbackModels, 'pro', explicitNow).find(g => g.key === 'gemini');
if (!asWeekly?.weekly || asWeekly.fiveHour) {
    throw new Error('Fallback model reset > 6h ahead must be classified as weekly using explicit nowMs');
}
const asFiveHour = getGroupQuotaSummaries([], fallbackModels, 'pro', explicitNow + 2 * 3600 * 1000).find(g => g.key === 'gemini');
if (!asFiveHour?.fiveHour || asFiveHour.weekly) {
    throw new Error('Fallback model reset <= 6h ahead must be classified as 5H using explicit nowMs');
}
