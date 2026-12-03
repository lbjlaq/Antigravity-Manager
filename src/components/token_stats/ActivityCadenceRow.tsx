import React, { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { CalendarDays, Clock, Table2 } from 'lucide-react';
import {
    HeatmapDayCell,
    HourlyRhythmSlot,
    TokenStatsAggregated,
    buildHeatmapGrid,
    buildHourlyRhythm,
    formatCompactNumber,
} from './tokenStatsCompute';
import { getChartChrome, getSequentialBlue } from './chartPalette';

interface ActivityCadenceRowProps {
    dailyData: TokenStatsAggregated[];
    hourlyData: TokenStatsAggregated[];
    isDark: boolean;
    isRefetching: boolean;
}

export const ActivityCadenceRow: React.FC<ActivityCadenceRowProps> = ({
    dailyData,
    hourlyData,
    isDark,
    isRefetching,
}) => {
    const { t, i18n } = useTranslation();
    const [heatmapTable, setHeatmapTable] = useState(false);
    const [hourlyTable, setHourlyTable] = useState(false);
    const [hoveredCell, setHoveredCell] = useState<HeatmapDayCell | null>(null);
    const [hoveredSlot, setHoveredSlot] = useState<HourlyRhythmSlot | null>(null);

    const chrome = getChartChrome(isDark);
    const seqRamp = getSequentialBlue(isDark);

    const heatmap = useMemo(() => buildHeatmapGrid(dailyData), [dailyData]);
    const hourly = useMemo(() => buildHourlyRhythm(hourlyData), [hourlyData]);

    const getCellColor = (level: 0 | 1 | 2 | 3 | 4, isFuture: boolean): string => {
        if (isFuture) return 'transparent';
        if (level === 0) return chrome.emptyCell;
        return seqRamp[level - 1];
    };

    const formatMonthLabel = (monthNumberStr: string): string => {
        const m = Number(monthNumberStr);
        if (!Number.isFinite(m) || m < 1 || m > 12) return monthNumberStr;
        try {
            const d = new Date(2026, m - 1, 1);
            return new Intl.DateTimeFormat(i18n.language || 'en', { month: 'short' }).format(d);
        } catch {
            return `${m}m`;
        }
    };

    const weekdayLabels = useMemo(() => {
        try {
            const fmt = new Intl.DateTimeFormat(i18n.language || 'en', { weekday: 'narrow' });
            return [0, 1, 2, 3, 4, 5, 6].map((dow) => fmt.format(new Date(2026, 2, 1 + dow))); // 2026-03-01 is Sunday
        } catch {
            return ['S', 'M', 'T', 'W', 'T', 'F', 'S'];
        }
    }, [i18n.language]);

    return (
        <div className={`grid grid-cols-1 lg:grid-cols-12 gap-3 transition-opacity duration-200 ${isRefetching ? 'opacity-65' : 'opacity-100'}`}>
            {/* Left: 91-Day Activity Heatmap (7 columns) */}
            <div className="lg:col-span-7 bg-white dark:bg-base-200 rounded-2xl p-4 sm:p-5 border border-black/10 dark:border-white/10 shadow-xs flex flex-col justify-between gap-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                    <div>
                        <div className="flex items-center gap-2">
                            <CalendarDays className="w-4 h-4 text-gray-500 dark:text-gray-400" />
                            <h3 className="text-sm font-semibold text-gray-900 dark:text-gray-100">
                                {t('token_stats.panorama_91d', '91天活跃热力')}
                            </h3>
                            <span className="text-[11px] font-medium px-2 py-0.5 rounded-md bg-gray-100 dark:bg-base-300 text-gray-600 dark:text-gray-300 [font-variant-numeric:tabular-nums]">
                                {t('token_stats.streak_days', '{{count}} 天连续', { count: heatmap.currentStreakDays })}
                            </span>
                        </div>
                        <p className="text-[11px] text-gray-500 dark:text-gray-400 mt-0.5 [font-variant-numeric:tabular-nums]">
                            {t('token_stats.active_days_summary', '活跃 {{active}} 天 · 累计 {{tokens}}', {
                                active: heatmap.activeDays,
                                tokens: formatCompactNumber(heatmap.totalTokens91d),
                            })}
                            {heatmap.peakDay
                                ? ` · ${t('token_stats.peak_day', '峰值 {{date}}', { date: heatmap.peakDay.date })} (${formatCompactNumber(heatmap.peakDay.totalTokens)})`
                                : ''}
                        </p>
                    </div>

                    <button
                        type="button"
                        onClick={() => setHeatmapTable((p) => !p)}
                        aria-pressed={heatmapTable}
                        className={`px-2.5 py-1 rounded-lg text-xs font-medium flex items-center gap-1.5 border transition-all ${
                            heatmapTable
                                ? 'bg-gray-900 text-white border-gray-900 dark:bg-gray-100 dark:text-gray-900 dark:border-gray-100'
                                : 'bg-gray-100 dark:bg-base-300 text-gray-600 dark:text-gray-300 border-black/5 dark:border-white/5 hover:text-gray-900 dark:hover:text-white'
                        }`}
                    >
                        <Table2 className="w-3.5 h-3.5" />
                        <span>{heatmapTable ? t('token_stats.view_chart', '图表') : t('token_stats.view_table', '数据表')}</span>
                    </button>
                </div>

                {heatmapTable ? (
                    <div className="overflow-x-auto max-h-[190px] overflow-y-auto border border-black/5 dark:border-white/10 rounded-xl">
                        <table className="w-full text-xs [font-variant-numeric:tabular-nums]">
                            <thead className="sticky top-0 bg-gray-50 dark:bg-base-300 border-b border-black/10 dark:border-white/10 text-gray-500 dark:text-gray-400">
                                <tr>
                                    <th className="text-left py-2 px-3 font-medium">{t('token_stats.date', '日期')}</th>
                                    <th className="text-right py-2 px-3 font-medium">{t('token_stats.requests', '请求数')}</th>
                                    <th className="text-right py-2 px-3 font-medium">{t('token_stats.input', '输入')}</th>
                                    <th className="text-right py-2 px-3 font-medium">{t('token_stats.output', '输出')}</th>
                                    <th className="text-right py-2 px-3 font-medium">{t('token_stats.total', '合计')}</th>
                                </tr>
                            </thead>
                            <tbody className="divide-y divide-black/5 dark:divide-white/5">
                                {heatmap.recentActiveRows.length === 0 ? (
                                    <tr>
                                        <td colSpan={5} className="py-6 text-center text-gray-500 dark:text-gray-400">
                                            {t('token_stats.no_activity', '暂无活跃记录')}
                                        </td>
                                    </tr>
                                ) : (
                                    heatmap.recentActiveRows.map((cell) => (
                                        <tr key={cell.date} className="hover:bg-gray-50/70 dark:hover:bg-white/[0.03]">
                                            <td className="py-1.5 px-3 font-medium text-gray-800 dark:text-gray-200">{cell.date}</td>
                                            <td className="py-1.5 px-3 text-right text-gray-600 dark:text-gray-300">{cell.requestCount.toLocaleString()}</td>
                                            <td className="py-1.5 px-3 text-right text-gray-600 dark:text-gray-300">{formatCompactNumber(cell.inputTokens)}</td>
                                            <td className="py-1.5 px-3 text-right text-gray-600 dark:text-gray-300">{formatCompactNumber(cell.outputTokens)}</td>
                                            <td className="py-1.5 px-3 text-right font-semibold text-gray-900 dark:text-gray-100">{formatCompactNumber(cell.totalTokens)}</td>
                                        </tr>
                                    ))
                                )}
                            </tbody>
                        </table>
                    </div>
                ) : (
                    <>
                        <div className="overflow-x-auto pb-1">
                            <div className="min-w-[420px]">
                                {/* Month headers */}
                                <div className="grid grid-cols-[20px_repeat(13,minmax(0,1fr))] gap-1.5 mb-1.5 text-[10px] text-gray-400 dark:text-gray-500">
                                    <span />
                                    {Array.from({ length: 13 }).map((_, wIdx) => {
                                        const marker = heatmap.monthMarkers.find((m) => m.weekIndex === wIdx);
                                        return (
                                            <span key={wIdx} className="truncate leading-none">
                                                {marker ? formatMonthLabel(marker.label) : ''}
                                            </span>
                                        );
                                    })}
                                </div>

                                {/* 7 weekday rows × 13 week columns */}
                                <div className="space-y-1.5">
                                    {[0, 1, 2, 3, 4, 5, 6].map((dow) => (
                                        <div key={dow} className="grid grid-cols-[20px_repeat(13,minmax(0,1fr))] gap-1.5 items-center">
                                            <span className="text-[10px] text-gray-400 dark:text-gray-500 text-right pr-1 leading-none">
                                                {dow === 1 || dow === 3 || dow === 5 ? weekdayLabels[dow] : ''}
                                            </span>
                                            {heatmap.weeks.map((week) => {
                                                const cell = week[dow];
                                                const isHovered = hoveredCell?.date === cell.date;
                                                return (
                                                    <button
                                                        key={cell.date}
                                                        type="button"
                                                        disabled={cell.isFuture}
                                                        onMouseEnter={() => !cell.isFuture && setHoveredCell(cell)}
                                                        onMouseLeave={() => setHoveredCell((prev) => (prev?.date === cell.date ? null : prev))}
                                                        onFocus={() => !cell.isFuture && setHoveredCell(cell)}
                                                        onBlur={() => setHoveredCell((prev) => (prev?.date === cell.date ? null : prev))}
                                                        style={{
                                                            backgroundColor: getCellColor(cell.level, cell.isFuture),
                                                            outline: isHovered ? `2px solid ${chrome.textPrimary}` : 'none',
                                                            outlineOffset: '1px',
                                                        }}
                                                        className={`h-4 w-full rounded-[3px] transition-transform ${
                                                            cell.isFuture
                                                                ? 'pointer-events-none opacity-0'
                                                                : 'cursor-pointer focus:outline-none'
                                                        }`}
                                                        aria-label={`${cell.date}: ${formatCompactNumber(cell.totalTokens)} (${cell.requestCount})`}
                                                        title={`${cell.date}: ${formatCompactNumber(cell.totalTokens)} (${cell.requestCount} ${t('token_stats.requests_unit', '次')})`}
                                                    />
                                                );
                                            })}
                                        </div>
                                    ))}
                                </div>
                            </div>
                        </div>

                        {/* Footer: Hover readout + Sequential scale legend */}
                        <div className="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-black/5 dark:border-white/5 text-[11px] text-gray-500 dark:text-gray-400">
                            <div className="[font-variant-numeric:tabular-nums] min-h-[18px]">
                                {hoveredCell ? (
                                    <span className="text-gray-800 dark:text-gray-200 font-medium">
                                        {hoveredCell.date}:{' '}
                                        <strong className="font-semibold">{formatCompactNumber(hoveredCell.totalTokens)}</strong>{' '}
                                        · {hoveredCell.requestCount.toLocaleString()} {t('token_stats.requests_unit', '次')}
                                    </span>
                                ) : (
                                    <span>{t('token_stats.hover_cell_hint', '悬停或聚焦方格查看每日详情')}</span>
                                )}
                            </div>

                            <div className="flex items-center gap-1.5">
                                <span>{t('token_stats.less', '少')}</span>
                                <span className="w-3 h-3 rounded-[3px]" style={{ backgroundColor: chrome.emptyCell }} />
                                {seqRamp.map((hex) => (
                                    <span key={hex} className="w-3 h-3 rounded-[3px]" style={{ backgroundColor: hex }} />
                                ))}
                                <span>{t('token_stats.more', '多')}</span>
                            </div>
                        </div>
                    </>
                )}
            </div>

            {/* Right: 24-Hour Rhythm (5 columns) */}
            <div className="lg:col-span-5 bg-white dark:bg-base-200 rounded-2xl p-4 sm:p-5 border border-black/10 dark:border-white/10 shadow-xs flex flex-col justify-between gap-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                    <div>
                        <div className="flex items-center gap-2">
                            <Clock className="w-4 h-4 text-gray-500 dark:text-gray-400" />
                            <h3 className="text-sm font-semibold text-gray-900 dark:text-gray-100">
                                {t('token_stats.rhythm_24h', '24小时节律')}
                            </h3>
                        </div>
                        <p className="text-[11px] text-gray-500 dark:text-gray-400 mt-0.5 [font-variant-numeric:tabular-nums]">
                            {t('token_stats.peak_and_total', '峰值: {{peak}} · 近24h: {{total}}', {
                                peak: hourly.peakSlot ? hourly.peakSlot.label : '--:--',
                                total: formatCompactNumber(hourly.totalTokens24h),
                            })}
                        </p>
                    </div>

                    <button
                        type="button"
                        onClick={() => setHourlyTable((p) => !p)}
                        aria-pressed={hourlyTable}
                        className={`px-2.5 py-1 rounded-lg text-xs font-medium flex items-center gap-1.5 border transition-all ${
                            hourlyTable
                                ? 'bg-gray-900 text-white border-gray-900 dark:bg-gray-100 dark:text-gray-900 dark:border-gray-100'
                                : 'bg-gray-100 dark:bg-base-300 text-gray-600 dark:text-gray-300 border-black/5 dark:border-white/5 hover:text-gray-900 dark:hover:text-white'
                        }`}
                    >
                        <Table2 className="w-3.5 h-3.5" />
                        <span>{hourlyTable ? t('token_stats.view_chart', '图表') : t('token_stats.view_table', '数据表')}</span>
                    </button>
                </div>

                {hourlyTable ? (
                    <div className="overflow-x-auto max-h-[190px] overflow-y-auto border border-black/5 dark:border-white/10 rounded-xl">
                        <table className="w-full text-xs [font-variant-numeric:tabular-nums]">
                            <thead className="sticky top-0 bg-gray-50 dark:bg-base-300 border-b border-black/10 dark:border-white/10 text-gray-500 dark:text-gray-400">
                                <tr>
                                    <th className="text-left py-2 px-3 font-medium">{t('token_stats.period', '时段')}</th>
                                    <th className="text-right py-2 px-3 font-medium">{t('token_stats.requests', '请求数')}</th>
                                    <th className="text-right py-2 px-3 font-medium">{t('token_stats.total', '合计')}</th>
                                </tr>
                            </thead>
                            <tbody className="divide-y divide-black/5 dark:divide-white/5">
                                {hourly.slots
                                    .filter((s) => s.totalTokens > 0 || s.requestCount > 0)
                                    .map((slot) => (
                                        <tr key={slot.hourIndex} className="hover:bg-gray-50/70 dark:hover:bg-white/[0.03]">
                                            <td className="py-1.5 px-3 font-medium text-gray-800 dark:text-gray-200">{slot.label}</td>
                                            <td className="py-1.5 px-3 text-right text-gray-600 dark:text-gray-300">{slot.requestCount.toLocaleString()}</td>
                                            <td className="py-1.5 px-3 text-right font-semibold text-gray-900 dark:text-gray-100">{formatCompactNumber(slot.totalTokens)}</td>
                                        </tr>
                                    ))}
                                {hourly.totalTokens24h === 0 && hourly.totalRequests24h === 0 && (
                                    <tr>
                                        <td colSpan={3} className="py-6 text-center text-gray-500 dark:text-gray-400">
                                            {t('token_stats.no_activity', '暂无活跃记录')}
                                        </td>
                                    </tr>
                                )}
                            </tbody>
                        </table>
                    </div>
                ) : (
                    <>
                        {/* 24 hourly columns (max 24px width, 4px rounded top, single baseline) */}
                        <div className="pt-2">
                            <div
                                className="h-[132px] flex items-end gap-[2px] border-b px-0.5"
                                style={{ borderColor: chrome.axis }}
                                role="group"
                                aria-label={t('token_stats.rhythm_24h', '24小时节律')}
                            >
                                {hourly.slots.map((slot) => {
                                    const maxVal = hourly.peakSlot?.totalTokens || 1;
                                    const pct = slot.totalTokens > 0 ? Math.max(6, (slot.totalTokens / maxVal) * 100) : 0;
                                    const isHovered = hoveredSlot?.hourIndex === slot.hourIndex;
                                    const barColor = slot.level === 0
                                        ? chrome.emptyCell
                                        : slot.isPeak
                                            ? chrome.accent
                                            : seqRamp[Math.min(slot.level - 1, 2)];

                                    return (
                                        <button
                                            key={slot.hourIndex}
                                            type="button"
                                            onMouseEnter={() => setHoveredSlot(slot)}
                                            onMouseLeave={() => setHoveredSlot((prev) => (prev?.hourIndex === slot.hourIndex ? null : prev))}
                                            onFocus={() => setHoveredSlot(slot)}
                                            onBlur={() => setHoveredSlot((prev) => (prev?.hourIndex === slot.hourIndex ? null : prev))}
                                            className="flex-1 h-full flex items-end justify-center group focus:outline-none"
                                            aria-label={`${slot.label}: ${formatCompactNumber(slot.totalTokens)} (${slot.requestCount})`}
                                            title={`${slot.label}: ${formatCompactNumber(slot.totalTokens)} (${slot.requestCount} ${t('token_stats.requests_unit', '次')})`}
                                        >
                                            <span
                                                className="w-full max-w-[16px] rounded-t-[4px] transition-all duration-200"
                                                style={{
                                                    height: slot.totalTokens > 0 ? `${pct}%` : '4px',
                                                    backgroundColor: barColor,
                                                    opacity: hoveredSlot && !isHovered ? 0.45 : 1,
                                                }}
                                            />
                                        </button>
                                    );
                                })}
                            </div>

                            {/* Hour axis ticks */}
                            <div className="flex justify-between text-[10px] text-gray-400 dark:text-gray-500 mt-1.5 [font-variant-numeric:tabular-nums]">
                                <span>00</span>
                                <span>06</span>
                                <span>12</span>
                                <span>18</span>
                                <span>23</span>
                            </div>
                        </div>

                        {/* Footer: Hover readout */}
                        <div className="pt-2 border-t border-black/5 dark:border-white/5 text-[11px] text-gray-500 dark:text-gray-400 [font-variant-numeric:tabular-nums] min-h-[26px]">
                            {hoveredSlot ? (
                                <span className="text-gray-800 dark:text-gray-200 font-medium">
                                    {hoveredSlot.label}:{' '}
                                    <strong className="font-semibold">{formatCompactNumber(hoveredSlot.totalTokens)}</strong>{' '}
                                    · {hoveredSlot.requestCount.toLocaleString()} {t('token_stats.requests_unit', '次')}
                                </span>
                            ) : (
                                <span>{t('token_stats.hover_hour_hint', '悬停或聚焦时段柱查看详情')}</span>
                            )}
                        </div>
                    </>
                )}
            </div>
        </div>
    );
};
