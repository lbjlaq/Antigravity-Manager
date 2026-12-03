import React, { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Table2 } from 'lucide-react';
import { ModelFamilyTokenStats } from '../../utils/modelFamily';
import {
    AccountTokenStats,
    DimensionMode,
    MetricType,
    UserTokenRankItem,
    formatCompactNumber,
    formatCurrency,
} from './tokenStatsCompute';
import {
    buildEntityColorMap,
    getChartChrome,
    getFillInkColor,
} from './chartPalette';

interface ShareDistributionCardProps {
    dimension: DimensionMode;
    metricType: MetricType;
    modelFamilies: ModelFamilyTokenStats[];
    accountData: AccountTokenStats[];
    userTokenRankings: UserTokenRankItem[];
    otherLabel: string;
    isDark: boolean;
    isRefetching: boolean;
}

interface ShareRow {
    key: string;
    label: string;
    subLabel?: string;
    value: number;
    secondaryLabel: string;
    requests: number;
    pct: number;
}

export const ShareDistributionCard: React.FC<ShareDistributionCardProps> = ({
    dimension,
    metricType,
    modelFamilies,
    accountData,
    userTokenRankings,
    otherLabel,
    isDark,
    isRefetching,
}) => {
    const { t } = useTranslation();
    const [showTable, setShowTable] = useState(false);
    const [hoveredKey, setHoveredKey] = useState<string | null>(null);
    const chrome = getChartChrome(isDark);

    const { rows, segments, totalValue, isCostMode } = useMemo(() => {
        const useCost = dimension === 'model' && metricType === 'cost';
        let items: Omit<ShareRow, 'pct'>[] = [];

        if (dimension === 'model') {
            items = modelFamilies.map((fam) => {
                const val = useCost ? fam.cost : fam.total_tokens;
                return {
                    key: fam.familyId,
                    label: fam.familyId,
                    subLabel: fam.variants.length > 1
                        ? t('token_stats.variants_count', '{{count}} 个档位', { count: fam.variants.length })
                        : undefined,
                    value: val,
                    secondaryLabel: useCost ? formatCompactNumber(fam.total_tokens) : formatCurrency(fam.cost),
                    requests: fam.request_count,
                };
            });
        } else if (dimension === 'account') {
            items = accountData.map((acc) => {
                const hitRate = acc.total_input_tokens > 0
                    ? Math.min(100, (acc.total_cached_tokens / acc.total_input_tokens) * 100)
                    : 0;
                return {
                    key: acc.account_email,
                    label: acc.account_email.includes('@') ? acc.account_email.split('@')[0] : acc.account_email,
                    subLabel: acc.account_email,
                    value: acc.total_tokens,
                    secondaryLabel: `${t('token_stats.cache_short', '缓存')} ${hitRate.toFixed(0)}%`,
                    requests: acc.request_count,
                };
            });
        } else {
            items = userTokenRankings.map((u) => ({
                key: u.id,
                label: u.username || u.token.slice(0, 12),
                subLabel: u.token,
                value: u.total_tokens,
                secondaryLabel: `${u.requests.toLocaleString()} ${t('token_stats.requests_unit', '次')}`,
                requests: u.requests,
            }));
        }

        items.sort((a, b) => b.value - a.value);
        const total = items.reduce((s, r) => s + r.value, 0);

        const withPct: ShareRow[] = items.map((r) => ({
            ...r,
            pct: total > 0 ? (r.value / total) * 100 : 0,
        }));

        // Tall segmented bar caps at 5 named + "Other" (<= 6 parts)
        const top5 = withPct.slice(0, 5);
        const tail = withPct.slice(5);
        const tailVal = tail.reduce((s, r) => s + r.value, 0);
        const tailReqs = tail.reduce((s, r) => s + r.requests, 0);

        const segs: ShareRow[] = tailVal > 0
            ? [
                ...top5,
                {
                    key: otherLabel,
                    label: otherLabel,
                    value: tailVal,
                    secondaryLabel: '',
                    requests: tailReqs,
                    pct: total > 0 ? (tailVal / total) * 100 : 0,
                },
            ]
            : top5;

        return {
            rows: withPct,
            segments: segs.filter((s) => s.value > 0),
            totalValue: total,
            isCostMode: useCost,
        };
    }, [dimension, metricType, modelFamilies, accountData, userTokenRankings, otherLabel, t]);

    const colorMap = useMemo(() => {
        const segKeys = segments.map((s) => s.key);
        return buildEntityColorMap(segKeys, otherLabel, isDark);
    }, [segments, otherLabel, isDark]);

    const maxBarValue = rows.length > 0 ? Math.max(...rows.slice(0, 8).map((r) => r.value), 1) : 1;

    const formatVal = (v: number) => (isCostMode ? formatCurrency(v) : formatCompactNumber(v));

    const cardTitle = dimension === 'model'
        ? t('token_stats.model_share_title', '核心模型份额')
        : dimension === 'account'
            ? t('token_stats.account_share_title', '账号用量分布')
            : t('token_stats.user_token_share_title', 'User Token 分布');

    const activeHoverRow = hoveredKey
        ? [...segments, ...rows].find((r) => r.key === hoveredKey) || null
        : null;

    return (
        <div className={`bg-white dark:bg-base-200 rounded-2xl p-4 sm:p-5 border border-black/10 dark:border-white/10 shadow-xs transition-opacity duration-200 ${isRefetching ? 'opacity-65' : 'opacity-100'}`}>
            <div className="flex items-center justify-between gap-3 mb-4">
                <div>
                    <h2 className="text-sm font-semibold text-gray-900 dark:text-gray-100">{cardTitle}</h2>
                    <p className="text-[11px] text-gray-500 dark:text-gray-400 mt-0.5">
                        {t('token_stats.share_subtitle', '共 {{count}} 项 · 按{{metric}}排序', {
                            count: rows.length,
                            metric: isCostMode ? t('token_stats.metric_cost', '费用') : t('token_stats.metric_tokens', '用量'),
                        })}
                    </p>
                </div>

                <div className="flex items-center gap-2">
                    {activeHoverRow && !showTable && (
                        <div className="hidden sm:flex items-center gap-2 px-2.5 py-1 rounded-lg bg-gray-100 dark:bg-base-300 text-[11px] text-gray-700 dark:text-gray-200 [font-variant-numeric:tabular-nums]">
                            <span
                                className="w-2.5 h-2.5 rounded-[3px] shrink-0"
                                style={{ backgroundColor: colorMap[activeHoverRow.key] || chrome.accent }}
                            />
                            <span className="font-medium truncate max-w-[140px]">{activeHoverRow.label}</span>
                            <span className="font-semibold">{formatVal(activeHoverRow.value)}</span>
                            <span className="text-gray-500 dark:text-gray-400">({activeHoverRow.pct.toFixed(1)}%)</span>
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

            {rows.length === 0 || totalValue <= 0 ? (
                <div className="py-10 text-center text-xs text-gray-500 dark:text-gray-400">
                    {t('token_stats.no_data', '暂无数据')}
                </div>
            ) : showTable ? (
                <div className="overflow-x-auto max-h-[280px] overflow-y-auto border border-black/5 dark:border-white/10 rounded-xl">
                    <table className="w-full text-xs [font-variant-numeric:tabular-nums]">
                        <thead className="sticky top-0 bg-gray-50 dark:bg-base-300 border-b border-black/10 dark:border-white/10 text-gray-500 dark:text-gray-400">
                            <tr>
                                <th className="text-left py-2 px-3 font-medium">#</th>
                                <th className="text-left py-2 px-3 font-medium">{t('token_stats.name', '名称')}</th>
                                <th className="text-right py-2 px-3 font-medium">{t('token_stats.requests', '请求数')}</th>
                                <th className="text-right py-2 px-3 font-medium">
                                    {isCostMode ? t('token_stats.metric_cost', '费用') : t('token_stats.total', '合计')}
                                </th>
                                <th className="text-right py-2 px-3 font-medium">{t('token_stats.percentage', '占比')}</th>
                            </tr>
                        </thead>
                        <tbody className="divide-y divide-black/5 dark:divide-white/5">
                            {rows.map((row, idx) => (
                                <tr key={row.key} className="hover:bg-gray-50/70 dark:hover:bg-white/[0.03]">
                                    <td className="py-2 px-3 text-gray-400">{idx + 1}</td>
                                    <td className="py-2 px-3 font-medium text-gray-900 dark:text-gray-100 max-w-[220px] truncate" title={row.subLabel || row.label}>
                                        {row.label}
                                    </td>
                                    <td className="py-2 px-3 text-right text-gray-600 dark:text-gray-300">
                                        {row.requests.toLocaleString()}
                                    </td>
                                    <td className="py-2 px-3 text-right font-semibold text-gray-900 dark:text-gray-100">
                                        {formatVal(row.value)}
                                    </td>
                                    <td className="py-2 px-3 text-right text-gray-600 dark:text-gray-300">
                                        {row.pct.toFixed(1)}%
                                    </td>
                                </tr>
                            ))}
                        </tbody>
                    </table>
                </div>
            ) : (
                <div className="space-y-4">
                    {/* 1. Tall Segmented Bar (28px height, 4px rounded blocks, 2px gap, <= 6 parts) */}
                    <div>
                        <div
                            className="h-7 w-full flex items-stretch gap-[2px]"
                            role="group"
                            aria-label={cardTitle}
                        >
                            {segments.map((seg) => {
                                const fill = colorMap[seg.key] || chrome.accent;
                                const ink = getFillInkColor(fill);
                                const showPctInside = seg.pct >= 11;
                                const isActive = hoveredKey === null || hoveredKey === seg.key;

                                return (
                                    <button
                                        key={seg.key}
                                        type="button"
                                        onMouseEnter={() => setHoveredKey(seg.key)}
                                        onMouseLeave={() => setHoveredKey(null)}
                                        onFocus={() => setHoveredKey(seg.key)}
                                        onBlur={() => setHoveredKey(null)}
                                        style={{
                                            width: `${Math.max(seg.pct, 1.5)}%`,
                                            backgroundColor: fill,
                                            opacity: isActive ? 1 : 0.45,
                                        }}
                                        className="h-full rounded-[4px] flex items-center px-2 transition-opacity focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                                        aria-label={`${seg.label}: ${formatVal(seg.value)} (${seg.pct.toFixed(1)}%)`}
                                        title={`${seg.label}: ${formatVal(seg.value)} (${seg.pct.toFixed(1)}%)`}
                                    >
                                        {showPctInside && (
                                            <span
                                                className="text-[11px] font-semibold [font-variant-numeric:tabular-nums] whitespace-nowrap"
                                                style={{ color: ink }}
                                            >
                                                {Math.round(seg.pct)}%
                                            </span>
                                        )}
                                    </button>
                                );
                            })}
                        </div>

                        {/* Legend for tall segmented bar */}
                        {segments.length >= 2 && (
                            <div className="flex flex-wrap items-center gap-x-4 gap-y-1 mt-2.5">
                                {segments.map((seg) => (
                                    <button
                                        key={seg.key}
                                        type="button"
                                        onMouseEnter={() => setHoveredKey(seg.key)}
                                        onMouseLeave={() => setHoveredKey(null)}
                                        onFocus={() => setHoveredKey(seg.key)}
                                        onBlur={() => setHoveredKey(null)}
                                        className="inline-flex items-center gap-1.5 text-xs text-gray-700 dark:text-gray-300"
                                    >
                                        <span
                                            className="w-2.5 h-2.5 rounded-[3px] shrink-0"
                                            style={{ backgroundColor: colorMap[seg.key] || chrome.accent }}
                                        />
                                        <span className="truncate max-w-[150px] font-medium" title={seg.subLabel || seg.label}>
                                            {seg.label}
                                        </span>
                                    </button>
                                ))}
                            </div>
                        )}
                    </div>

                    {/* 2. Ranked Horizontal Bars on a single baseline (one hue: accent; <= 24px bar height, 4px rounded right end) */}
                    <div className="space-y-2 pt-2 border-t border-black/5 dark:border-white/5">
                        {rows.slice(0, 7).map((row) => {
                            const barPct = (row.value / maxBarValue) * 100;
                            const isHighlighted = hoveredKey === row.key;
                            return (
                                <button
                                    key={row.key}
                                    type="button"
                                    onMouseEnter={() => setHoveredKey(row.key)}
                                    onMouseLeave={() => setHoveredKey(null)}
                                    onFocus={() => setHoveredKey(row.key)}
                                    onBlur={() => setHoveredKey(null)}
                                    className={`w-full text-left grid grid-cols-[minmax(110px,180px)_1fr_auto] items-center gap-3 py-1 px-1.5 rounded-lg transition-colors ${
                                        isHighlighted
                                            ? 'bg-gray-100/80 dark:bg-white/[0.05]'
                                            : 'hover:bg-gray-50 dark:hover:bg-white/[0.03]'
                                    }`}
                                    aria-label={`${row.label}: ${formatVal(row.value)} (${row.pct.toFixed(1)}%)`}
                                >
                                    <span
                                        className="text-xs font-medium text-gray-800 dark:text-gray-200 truncate"
                                        title={row.subLabel || row.label}
                                    >
                                        {row.label}
                                    </span>

                                    <div className="h-4 w-full flex items-center">
                                        <div
                                            className="h-3.5 rounded-r-[4px] transition-all duration-300"
                                            style={{
                                                width: `${Math.max(barPct, row.value > 0 ? 2 : 0)}%`,
                                                backgroundColor: chrome.accent,
                                                opacity: hoveredKey && !isHighlighted ? 0.55 : 0.9,
                                            }}
                                        />
                                    </div>

                                    <div className="flex items-center gap-2 text-xs [font-variant-numeric:tabular-nums] shrink-0">
                                        <span className="font-semibold text-gray-900 dark:text-gray-100">
                                            {formatVal(row.value)}
                                        </span>
                                        <span className="text-[11px] text-gray-500 dark:text-gray-400 w-10 text-right">
                                            {row.pct.toFixed(1)}%
                                        </span>
                                    </div>
                                </button>
                            );
                        })}
                    </div>
                </div>
            )}
        </div>
    );
};
