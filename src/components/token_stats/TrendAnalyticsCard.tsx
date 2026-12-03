import React, { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
    ResponsiveContainer,
    BarChart,
    Bar,
    AreaChart,
    Area,
    XAxis,
    YAxis,
    CartesianGrid,
    Tooltip,
} from 'recharts';
import { BarChart3, LineChart as LineChartIcon, Table2 } from 'lucide-react';
import { TimeRange, formatTokenStatsAxisTick } from '../../utils/tokenStatsRange';
import {
    ChartViewType,
    DimensionMode,
    MetricType,
    TokenStatsAggregated,
    formatAxisNumber,
    formatCompactNumber,
    formatCurrency,
} from './tokenStatsCompute';
import { buildEntityColorMap, getChartChrome } from './chartPalette';

interface TrendAnalyticsCardProps {
    dimension: DimensionMode;
    metricType: MetricType;
    chartType: ChartViewType;
    onChartTypeChange: (next: ChartViewType) => void;
    timeRange: TimeRange;
    seriesKeys: string[];
    trendData: Record<string, any>[];
    timelineData: TokenStatsAggregated[];
    otherLabel: string;
    isDark: boolean;
    isRefetching: boolean;
}

/** Custom stacked bar shape so only the topmost active segment gets 4px rounded corners, with a 2px surface gap */
const RoundedSegmentBar: React.FC<any> = (props) => {
    const { x, y, width, height, fill, surfaceColor, isTopSegment } = props;
    if (!height || height <= 0 || !width || width <= 0) return null;

    const r = isTopSegment ? Math.min(4, width / 2, height) : 0;
    const drawY = y;
    const drawH = Math.max(0, height);

    if (r <= 0) {
        return (
            <rect
                x={x}
                y={drawY}
                width={width}
                height={drawH}
                fill={fill}
                stroke={surfaceColor}
                strokeWidth={2}
            />
        );
    }

    const d = [
        `M ${x},${drawY + drawH}`,
        `L ${x},${drawY + r}`,
        `Q ${x},${drawY} ${x + r},${drawY}`,
        `L ${x + width - r},${drawY}`,
        `Q ${x + width},${drawY} ${x + width},${drawY + r}`,
        `L ${x + width},${drawY + drawH}`,
        'Z',
    ].join(' ');

    return <path d={d} fill={fill} stroke={surfaceColor} strokeWidth={2} />;
};

export const TrendAnalyticsCard: React.FC<TrendAnalyticsCardProps> = ({
    dimension,
    metricType,
    chartType,
    onChartTypeChange,
    timeRange,
    seriesKeys,
    trendData,
    timelineData,
    otherLabel,
    isDark,
    isRefetching,
}) => {
    const { t } = useTranslation();
    const [showTable, setShowTable] = useState(false);
    const [focusedSeries, setFocusedSeries] = useState<string | null>(null);
    const chrome = getChartChrome(isDark);

    const isAggregateUserView = dimension === 'user_tokens';

    const effectiveSeriesKeys = useMemo(() => {
        if (isAggregateUserView) {
            return ['input', 'output', 'cached'];
        }
        return seriesKeys.slice(0, 8);
    }, [isAggregateUserView, seriesKeys]);

    const colorMap = useMemo(() => {
        if (isAggregateUserView) {
            return {
                input: isDark ? '#338ced' : '#257de0',
                output: isDark ? '#9887ef' : '#6a4ce2',
                cached: isDark ? '#00a888' : '#00b894',
            } as Record<string, string>;
        }
        return buildEntityColorMap(effectiveSeriesKeys, otherLabel, isDark);
    }, [isAggregateUserView, effectiveSeriesKeys, otherLabel, isDark]);

    const activeSeriesSet = useMemo(() => {
        if (!focusedSeries || !effectiveSeriesKeys.includes(focusedSeries)) {
            return null;
        }
        return focusedSeries;
    }, [focusedSeries, effectiveSeriesKeys]);

    // Determine chart rows and request counts by period
    const requestCountByPeriod = useMemo(() => {
        const m = new Map<string, number>();
        for (const item of timelineData) {
            m.set(item.period, item.request_count);
        }
        return m;
    }, [timelineData]);

    const chartRows: Record<string, any>[] = useMemo(() => {
        if (isAggregateUserView) {
            return timelineData.map((pt) => ({
                period: pt.period,
                input: pt.uncached_input_tokens ?? Math.max(0, pt.total_input_tokens - pt.total_cached_tokens),
                output: pt.total_output_tokens,
                cached: pt.total_cached_tokens,
                request_count: pt.request_count,
            }));
        }
        return trendData.map((row) => ({
            ...row,
            request_count: requestCountByPeriod.get(row.period) ?? 0,
        }));
    }, [isAggregateUserView, timelineData, trendData, requestCountByPeriod]);

    // Pre-compute top active series per period for 4px top rounded bar caps
    const topSeriesByPeriod = useMemo(() => {
        const topMap = new Map<string, string>();
        for (const row of chartRows) {
            let topKey = '';
            for (const key of effectiveSeriesKeys) {
                if ((row[key] || 0) > 0) {
                    topKey = key;
                }
            }
            if (topKey) topMap.set(row.period, topKey);
        }
        return topMap;
    }, [chartRows, effectiveSeriesKeys]);

    const formatSeriesDisplayName = (key: string): string => {
        if (isAggregateUserView) {
            if (key === 'input') return t('token_stats.uncached_input', '非缓存输入');
            if (key === 'output') return t('token_stats.output', '输出');
            if (key === 'cached') return t('token_stats.cached_token', '缓存命中');
        }
        if (dimension === 'account' && key !== otherLabel && key.includes('@')) {
            return key.split('@')[0];
        }
        return key;
    };

    const formatValue = (val: number): string => {
        if (metricType === 'cost' && !isAggregateUserView) {
            return formatCurrency(val);
        }
        return formatCompactNumber(val);
    };

    const titleText = useMemo(() => {
        if (isAggregateUserView) return t('token_stats.usage_trend', 'Token 消耗趋势');
        if (dimension === 'model') {
            return metricType === 'cost'
                ? t('token_stats.model_cost_trend', '模型费用趋势')
                : t('token_stats.model_trend', '模型消耗趋势');
        }
        return metricType === 'cost'
            ? t('token_stats.account_cost_trend', '账号费用趋势')
            : t('token_stats.account_trend', '账号消耗趋势');
    }, [dimension, metricType, isAggregateUserView, t]);

    const hasRows = chartRows.length > 0;

    const CustomTooltip = ({ active, payload, label }: any) => {
        if (!active || !payload || !payload.length) return null;
        const row = payload[0]?.payload;
        const sorted = [...payload]
            .filter((item) => (item.value || 0) > 0)
            .sort((a, b) => (b.value || 0) - (a.value || 0));

        const totalSum = sorted.reduce((s, item) => s + (Number(item.value) || 0), 0);
        const reqs = row?.request_count || 0;

        return (
            <div className="bg-white/95 dark:bg-[#1a1c23]/95 backdrop-blur-md px-3 py-2.5 rounded-xl shadow-lg border border-black/10 dark:border-white/10 text-xs min-w-[200px] pointer-events-none">
                <div className="flex items-center justify-between gap-4 pb-1.5 mb-1.5 border-b border-black/10 dark:border-white/10">
                    <span className="font-semibold text-gray-900 dark:text-gray-100 [font-variant-numeric:tabular-nums]">
                        {label || ''}
                    </span>
                    {reqs > 0 && (
                        <span className="text-[11px] text-gray-500 dark:text-gray-400 [font-variant-numeric:tabular-nums]">
                            {reqs.toLocaleString()} {t('token_stats.requests_unit', '次')}
                        </span>
                    )}
                </div>

                {sorted.length === 0 ? (
                    <div className="text-gray-500 dark:text-gray-400 py-1">0</div>
                ) : (
                    <div className="space-y-1 max-h-[210px] overflow-y-auto">
                        {sorted.map((entry: any) => (
                            <div key={entry.dataKey} className="flex items-center justify-between gap-4">
                                <span className="font-semibold text-gray-900 dark:text-gray-100 [font-variant-numeric:tabular-nums] shrink-0">
                                    {formatValue(Number(entry.value) || 0)}
                                </span>
                                <div className="flex items-center gap-1.5 min-w-0">
                                    <span
                                        className="w-3 h-[2px] rounded-full shrink-0"
                                        style={{ backgroundColor: colorMap[entry.dataKey] || entry.color }}
                                    />
                                    <span
                                        className="text-gray-600 dark:text-gray-300 truncate max-w-[140px]"
                                        title={String(entry.dataKey)}
                                    >
                                        {formatSeriesDisplayName(String(entry.dataKey))}
                                    </span>
                                </div>
                            </div>
                        ))}
                        {sorted.length > 1 && (
                            <div className="flex items-center justify-between gap-4 pt-1 mt-1 border-t border-black/10 dark:border-white/10">
                                <span className="font-semibold text-gray-900 dark:text-gray-100 [font-variant-numeric:tabular-nums]">
                                    {formatValue(totalSum)}
                                </span>
                                <span className="text-gray-500 dark:text-gray-400">
                                    {t('token_stats.total', '合计')}
                                </span>
                            </div>
                        )}
                    </div>
                )}
            </div>
        );
    };

    return (
        <div className={`bg-white dark:bg-base-200 rounded-2xl p-4 sm:p-5 border border-black/10 dark:border-white/10 shadow-xs transition-opacity duration-200 ${isRefetching ? 'opacity-65' : 'opacity-100'}`}>
            {/* Card Header */}
            <div className="flex flex-wrap items-center justify-between gap-3 mb-4">
                <div className="min-w-0">
                    <h2 className="text-sm font-semibold text-gray-900 dark:text-gray-100">
                        {titleText}
                    </h2>
                    <p className="text-[11px] text-gray-500 dark:text-gray-400 mt-0.5">
                        {isAggregateUserView
                            ? t('token_stats.token_composition_subtitle', '输入、输出与缓存命中构成随时间分布')
                            : metricType === 'cost'
                                ? t('token_stats.cost_trend_subtitle', '按配置单价估算的分时段费用分布')
                                : t('token_stats.trend_subtitle', '单纵轴对比分时段消耗变化，悬停或切换表格查看精确数值')}
                    </p>
                </div>

                {/* Chart presentation controls: Bar/Area + Chart/Table Twin */}
                <div className="flex items-center gap-2">
                    {!showTable && (
                        <div className="flex items-center bg-gray-100 dark:bg-base-300 rounded-lg p-0.5 border border-black/5 dark:border-white/5">
                            <button
                                type="button"
                                onClick={() => onChartTypeChange('bar')}
                                className={`px-2 py-1 rounded-md text-xs font-medium flex items-center gap-1 transition-all ${
                                    chartType === 'bar'
                                        ? 'bg-white dark:bg-base-200 text-gray-900 dark:text-gray-100 shadow-xs'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                                }`}
                            >
                                <BarChart3 className="w-3.5 h-3.5" />
                                <span className="hidden sm:inline">{t('token_stats.chart_bar', '柱状')}</span>
                            </button>
                            <button
                                type="button"
                                onClick={() => onChartTypeChange('area')}
                                className={`px-2 py-1 rounded-md text-xs font-medium flex items-center gap-1 transition-all ${
                                    chartType === 'area'
                                        ? 'bg-white dark:bg-base-200 text-gray-900 dark:text-gray-100 shadow-xs'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                                }`}
                            >
                                <LineChartIcon className="w-3.5 h-3.5" />
                                <span className="hidden sm:inline">{t('token_stats.chart_line', '折线')}</span>
                            </button>
                        </div>
                    )}

                    <button
                        type="button"
                        onClick={() => setShowTable((prev) => !prev)}
                        aria-pressed={showTable}
                        className={`px-2.5 py-1 rounded-lg text-xs font-medium flex items-center gap-1.5 border transition-all ${
                            showTable
                                ? 'bg-gray-900 text-white border-gray-900 dark:bg-gray-100 dark:text-gray-900 dark:border-gray-100'
                                : 'bg-gray-100 dark:bg-base-300 text-gray-600 dark:text-gray-300 border-black/5 dark:border-white/5 hover:text-gray-900 dark:hover:text-white'
                        }`}
                    >
                        <Table2 className="w-3.5 h-3.5" />
                        <span>{showTable ? t('token_stats.view_chart', '图表') : t('token_stats.view_table', '数据表')}</span>
                    </button>
                </div>
            </div>

            {!hasRows ? (
                <div className="h-[260px] flex items-center justify-center text-xs text-gray-500 dark:text-gray-400">
                    {t('token_stats.no_data', '暂无数据')}
                </div>
            ) : showTable ? (
                /* Accessible Table Twin */
                <div className="overflow-x-auto max-h-[320px] overflow-y-auto border border-black/5 dark:border-white/10 rounded-xl">
                    <table className="w-full text-xs [font-variant-numeric:tabular-nums]">
                        <thead className="sticky top-0 bg-gray-50 dark:bg-base-300 border-b border-black/10 dark:border-white/10 text-gray-500 dark:text-gray-400">
                            <tr>
                                <th className="text-left py-2 px-3 font-medium">{t('token_stats.period', '时段')}</th>
                                {effectiveSeriesKeys.map((key) => (
                                    <th key={key} className="text-right py-2 px-3 font-medium whitespace-nowrap">
                                        <span className="inline-flex items-center gap-1.5">
                                            <span
                                                className="w-2 h-2 rounded-xs inline-block"
                                                style={{ backgroundColor: colorMap[key] }}
                                            />
                                            <span title={key}>{formatSeriesDisplayName(key)}</span>
                                        </span>
                                    </th>
                                ))}
                                <th className="text-right py-2 px-3 font-semibold text-gray-700 dark:text-gray-200">
                                    {t('token_stats.total', '合计')}
                                </th>
                            </tr>
                        </thead>
                        <tbody className="divide-y divide-black/5 dark:divide-white/5">
                            {chartRows.slice().reverse().map((row) => {
                                const rowTotal = effectiveSeriesKeys.reduce((s, k) => s + (Number(row[k]) || 0), 0);
                                return (
                                    <tr key={row.period} className="hover:bg-gray-50/70 dark:hover:bg-white/[0.03]">
                                        <td className="py-2 px-3 text-gray-800 dark:text-gray-200 whitespace-nowrap font-medium">
                                            {row.period}
                                        </td>
                                        {effectiveSeriesKeys.map((key) => (
                                            <td key={key} className="py-2 px-3 text-right text-gray-600 dark:text-gray-300">
                                                {formatValue(Number(row[key]) || 0)}
                                            </td>
                                        ))}
                                        <td className="py-2 px-3 text-right font-semibold text-gray-900 dark:text-gray-100">
                                            {formatValue(rowTotal)}
                                        </td>
                                    </tr>
                                );
                            })}
                        </tbody>
                    </table>
                </div>
            ) : (
                <>
                    {/* Legend (always present for >= 2 series; text wears text tokens, never series hue) */}
                    {effectiveSeriesKeys.length >= 2 && (
                        <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 mb-3">
                            {effectiveSeriesKeys.map((key) => {
                                const isDimmed = activeSeriesSet !== null && activeSeriesSet !== key;
                                return (
                                    <button
                                        key={key}
                                        type="button"
                                        onClick={() => setFocusedSeries((prev) => (prev === key ? null : key))}
                                        aria-pressed={focusedSeries === key}
                                        className={`inline-flex items-center gap-1.5 text-xs transition-opacity ${
                                            isDimmed ? 'opacity-35' : 'opacity-100'
                                        } hover:opacity-100 text-gray-700 dark:text-gray-300`}
                                        title={key}
                                    >
                                        {chartType === 'area' ? (
                                            <span
                                                className="w-3 h-[2.5px] rounded-full shrink-0"
                                                style={{ backgroundColor: colorMap[key] }}
                                            />
                                        ) : (
                                            <span
                                                className="w-2.5 h-2.5 rounded-[3px] shrink-0"
                                                style={{ backgroundColor: colorMap[key] }}
                                            />
                                        )}
                                        <span className="truncate max-w-[160px] font-medium">
                                            {formatSeriesDisplayName(key)}
                                        </span>
                                    </button>
                                );
                            })}
                        </div>
                    )}

                    {/* Chart Plot (explicit container height includes X-axis band) */}
                    <div className="w-full h-[270px] min-w-0">
                        <ResponsiveContainer width="100%" height="100%">
                            {chartType === 'bar' ? (
                                <BarChart data={chartRows} margin={{ top: 8, right: 8, left: 0, bottom: 4 }}>
                                    <CartesianGrid vertical={false} stroke={chrome.gridline} strokeWidth={1} />
                                    <XAxis
                                        dataKey="period"
                                        tickFormatter={(val) => formatTokenStatsAxisTick(val, timeRange)}
                                        tick={{ fontSize: 11, fill: chrome.textSecondary }}
                                        axisLine={{ stroke: chrome.axis, strokeWidth: 1 }}
                                        tickLine={false}
                                        minTickGap={22}
                                    />
                                    <YAxis
                                        tickFormatter={(val) =>
                                            metricType === 'cost' && !isAggregateUserView
                                                ? formatCurrency(Number(val))
                                                : formatAxisNumber(Number(val))
                                        }
                                        tick={{ fontSize: 11, fill: chrome.textSecondary }}
                                        axisLine={false}
                                        tickLine={false}
                                        width={54}
                                    />
                                    <Tooltip
                                        content={<CustomTooltip />}
                                        cursor={{ fill: isDark ? 'rgba(255,255,255,0.04)' : 'rgba(15,23,42,0.04)' }}
                                    />
                                    {effectiveSeriesKeys.map((key) => {
                                        const isDimmed = activeSeriesSet !== null && activeSeriesSet !== key;
                                        return (
                                            <Bar
                                                key={key}
                                                dataKey={key}
                                                stackId="trend"
                                                fill={colorMap[key]}
                                                fillOpacity={isDimmed ? 0.2 : 1}
                                                maxBarSize={24}
                                                isAnimationActive={false}
                                                shape={(barProps: any) => (
                                                    <RoundedSegmentBar
                                                        {...barProps}
                                                        surfaceColor={chrome.surface}
                                                        isTopSegment={
                                                            topSeriesByPeriod.get(barProps?.payload?.period) === key
                                                        }
                                                    />
                                                )}
                                            />
                                        );
                                    })}
                                </BarChart>
                            ) : (
                                <AreaChart data={chartRows} margin={{ top: 8, right: 8, left: 0, bottom: 4 }}>
                                    <CartesianGrid vertical={false} stroke={chrome.gridline} strokeWidth={1} />
                                    <XAxis
                                        dataKey="period"
                                        tickFormatter={(val) => formatTokenStatsAxisTick(val, timeRange)}
                                        tick={{ fontSize: 11, fill: chrome.textSecondary }}
                                        axisLine={{ stroke: chrome.axis, strokeWidth: 1 }}
                                        tickLine={false}
                                        minTickGap={22}
                                    />
                                    <YAxis
                                        tickFormatter={(val) =>
                                            metricType === 'cost' && !isAggregateUserView
                                                ? formatCurrency(Number(val))
                                                : formatAxisNumber(Number(val))
                                        }
                                        tick={{ fontSize: 11, fill: chrome.textSecondary }}
                                        axisLine={false}
                                        tickLine={false}
                                        width={54}
                                    />
                                    <Tooltip
                                        content={<CustomTooltip />}
                                        cursor={{ stroke: chrome.axis, strokeWidth: 1 }}
                                    />
                                    {effectiveSeriesKeys.map((key) => {
                                        const isDimmed = activeSeriesSet !== null && activeSeriesSet !== key;
                                        const color = colorMap[key];
                                        return (
                                            <Area
                                                key={key}
                                                type="monotone"
                                                dataKey={key}
                                                stroke={color}
                                                strokeWidth={activeSeriesSet === key ? 2.5 : 2}
                                                strokeOpacity={isDimmed ? 0.2 : 1}
                                                fill={color}
                                                fillOpacity={isDimmed ? 0.02 : 0.1}
                                                dot={false}
                                                activeDot={{ r: 4, stroke: chrome.surface, strokeWidth: 2, fill: color }}
                                                isAnimationActive={false}
                                            />
                                        );
                                    })}
                                </AreaChart>
                            )}
                        </ResponsiveContainer>
                    </div>
                </>
            )}
        </div>
    );
};
