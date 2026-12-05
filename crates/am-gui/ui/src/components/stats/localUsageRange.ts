export type TimeRange = 'today' | '7days' | '30days' | 'all' | 'custom';

export function resolveLocalUsageRange(
  range: TimeRange,
  customStart: string,
  customEnd: string,
  now = new Date(),
): { startTsMs: number | null; endTsMs: number | null } {
  if (range === 'custom') {
    const today = `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, '0')}-${String(now.getDate()).padStart(2, '0')}`;
    const start = customStart || today;
    const end = customEnd || start;
    const [first, last] = start <= end ? [start, end] : [end, start];
    const [sy, sm, sd] = first.split('-').map(Number);
    const [ey, em, ed] = last.split('-').map(Number);
    return {
      startTsMs: new Date(sy, sm - 1, sd).getTime(),
      // The last hour can occur twice. End immediately before the next local day.
      endTsMs: new Date(ey, em - 1, ed + 1).getTime() - 1,
    };
  }
  if (range === 'all') return { startTsMs: null, endTsMs: null };
  const daysBack = range === '7days' ? 6 : range === '30days' ? 29 : 0;
  return {
    startTsMs: new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysBack).getTime(),
    endTsMs: null,
  };
}
