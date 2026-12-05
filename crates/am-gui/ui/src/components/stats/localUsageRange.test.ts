import { resolveLocalUsageRange } from './localUsageRange.ts';

declare const process: { env: { TZ?: string } };

function assertBounds(actual: ReturnType<typeof resolveLocalUsageRange>, start: string, end?: string) {
  const expected = { startTsMs: Date.parse(start), endTsMs: end ? Date.parse(end) : null };
  if (actual.startTsMs !== expected.startTsMs || actual.endTsMs !== expected.endTsMs) {
    throw new Error(`Expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
  }
}

process.env.TZ = 'America/Santiago';
assertBounds(resolveLocalUsageRange('custom', '2026-04-04', '2026-04-04'),
  '2026-04-04T00:00:00-03:00', '2026-04-04T23:59:59.999-04:00');
assertBounds(resolveLocalUsageRange('today', '', '', new Date('2026-04-04T23:55:00-04:00')),
  '2026-04-04T00:00:00-03:00');
assertBounds(resolveLocalUsageRange('today', '', '', new Date('2026-04-05T00:05:00-04:00')),
  '2026-04-05T00:00:00-04:00');
