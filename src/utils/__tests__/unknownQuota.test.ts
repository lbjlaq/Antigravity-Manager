// Run with npx tsx src/utils/__tests__/unknownQuota.test.ts
import type { ModelQuota } from '../../types/account';
import { getKnownPercentage } from '../modelCategory';
import { getGroupQuotaSummaries } from '../quotaDisplay';

const model = (percentage: number): ModelQuota => ({ name: 'gemini-4-carbon-medium', percentage, reset_time: '' });
const gemini = (percentage: number, tier: 'enterprise' | 'pro') =>
    getGroupQuotaSummaries(undefined, [model(percentage)], tier).find(group => group.key === 'gemini');
const check = (label: string, actual: unknown, expected: unknown) => {
    if (actual !== expected) throw new Error(`${label}: expected ${expected}, got ${actual}`);
};

check('unknown percentage', getKnownPercentage(model(-1)), null);
check('exhausted percentage', getKnownPercentage(model(0)), 0);
check('missing model', getKnownPercentage(undefined), null);

// A failed quota query must leave the card empty instead of showing the enterprise 100% fallback or 0%.
for (const tier of ['enterprise', 'pro'] as const) {
    const summary = gemini(-1, tier);
    check(`${tier} 5h`, summary?.fiveHour, undefined);
    check(`${tier} weekly`, summary?.weekly, undefined);
    check(`${tier} exhausted`, summary?.isWeeklyExhausted, false);
}
check('known enterprise quota', gemini(42, 'enterprise')?.fiveHour?.percentage, 42);
console.log('unknown quota display: ok');
