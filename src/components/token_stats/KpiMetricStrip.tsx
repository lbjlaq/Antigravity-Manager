import React from 'react';
import { useTranslation } from 'react-i18next';
import { Settings2, ShieldCheck, Activity, Layers, DollarSign } from 'lucide-react';
import {
    ComputedSummaryMetrics,
    formatCompactNumber,
    formatCurrency,
    formatLatency,
} from './tokenStatsCompute';
import { getChartChrome } from './chartPalette';

interface KpiMetricStripProps {
    metrics: ComputedSummaryMetrics;
    tokenSparkline: number[];
    costSparkline: number[];
    isDark: boolean;
    onOpenPricing: () => void;
}

const MiniSparkline: React.FC<{
    values: number[];
    accentColor: string;
    mutedColor: string;
    label: string;
}> = ({ values, accentColor, mutedColor, label }) => {
    const pts = values.slice(-12);
    if (pts.length < 2) {
        return <div className="h-7 w-20 shrink-0" aria-hidden="true" />;
    }
    const max = Math.max(...pts, 1);
    const min = Math.min(...pts, 0);
    const span = Math.max(max - min, 1e-9);
    const width = 84;
    const height = 28;
    const pad = 3;

    const coords = pts.map((v, idx) => {
        const x = pad + (idx / (pts.length - 1)) * (width - pad * 2);
        const y = height - pad - ((v - min) / span) * (height - pad * 2);
        return { x, y };
    });

    const pathD = coords
        .map((p, idx) => `${idx === 0 ? 'M' : 'L'} ${p.x.toFixed(1)} ${p.y.toFixed(1)}`)
        .join(' ');
    const last = coords[coords.length - 1];
    const prev = coords[coords.length - 2];

    return (
        <svg
            width={width}
            height={height}
            viewBox={`0 0 ${width} ${height}`}
            className="shrink-0 overflow-visible"
            role="img"
            aria-label={label}
        >
            <path
                d={pathD}
                fill="none"
                stroke={mutedColor}
                strokeWidth={1.75}
                strokeLinecap="round"
                strokeLinejoin="round"
            />
            {prev && last && (
                <line
                    x1={prev.x}
                    y1={prev.y}
                    x2={last.x}
                    y2={last.y}
                    stroke={accentColor}
                    strokeWidth={2}
                    strokeLinecap="round"
                />
            )}
            {last && (
                <circle cx={last.x} cy={last.y} r={3} fill={accentColor} />
            )}
        </svg>
    );
};

export const KpiMetricStrip: React.FC<KpiMetricStripProps> = ({
    metrics,
    tokenSparkline,
    costSparkline,
    isDark,
    onOpenPricing,
}) => {
    const { t } = useTranslation();
    const chrome = getChartChrome(isDark);
    const sparkMuted = isDark ? '#52525b' : '#cbd5e1';

    // Thin segmented bar (input vs output) within total tokens
    const ioDenom = Math.max(1, metrics.inputTokens + metrics.outputTokens);
    const inputBarPct = (metrics.inputTokens / ioDenom) * 100;
    const outputBarPct = (metrics.outputTokens / ioDenom) * 100;

    return (
        <div className="grid grid-cols-1 sm:grid-cols-2 xl:grid-cols-4 gap-3">
            {/* Tile 1: Total Token Consumption */}
            <div className="bg-white dark:bg-base-200 rounded-2xl p-4 border border-black/10 dark:border-white/10 shadow-xs flex flex-col justify-between gap-3">
                <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                        <div className="flex items-center gap-1.5 text-xs font-medium text-gray-500 dark:text-gray-400">
                            <Layers className="w-3.5 h-3.5 shrink-0" />
                            <span className="truncate">{t('token_stats.total_tokens', '总 Token 消耗')}</span>
                        </div>
                        <div className="mt-1.5 text-2xl sm:text-[26px] font-semibold tracking-tight text-gray-900 dark:text-gray-100 leading-none">
                            {formatCompactNumber(metrics.totalTokens)}
                        </div>
                    </div>
                    <MiniSparkline
                        values={tokenSparkline}
                        accentColor={chrome.accent}
                        mutedColor={sparkMuted}
                        label={t('token_stats.usage_trend', 'Token 消耗趋势')}
                    />
                </div>

                <div className="space-y-1.5">
                    {/* Thin segmented bar (8px height, 2px surface gap, fully rounded ends) */}
                    <div
                        className="h-2 w-full flex items-center gap-[2px] rounded-full overflow-hidden bg-gray-100 dark:bg-base-300"
                        role="img"
                        aria-label={`${t('token_stats.input', '输入')} ${metrics.inputSharePct.toFixed(0)}%, ${t('token_stats.output', '输出')} ${metrics.outputSharePct.toFixed(0)}%`}
                    >
                        {metrics.inputTokens > 0 && (
                            <div
                                className="h-full rounded-full transition-all duration-300"
                                style={{ width: `${Math.max(inputBarPct, 4)}%`, backgroundColor: chrome.accent }}
                            />
                        )}
                        {metrics.outputTokens > 0 && (
                            <div
                                className="h-full rounded-full transition-all duration-300"
                                style={{ width: `${Math.max(outputBarPct, 4)}%`, backgroundColor: isDark ? '#9887ef' : '#6a4ce2' }}
                            />
                        )}
                    </div>
                    <div className="flex items-center justify-between text-[11px] text-gray-500 dark:text-gray-400 [font-variant-numeric:tabular-nums]">
                        <span className="flex items-center gap-1.5">
                            <span className="w-2 h-2 rounded-xs inline-block" style={{ backgroundColor: chrome.accent }} />
                            {t('token_stats.input', '输入')} {formatCompactNumber(metrics.inputTokens)}
                        </span>
                        <span className="flex items-center gap-1.5">
                            <span className="w-2 h-2 rounded-xs inline-block" style={{ backgroundColor: isDark ? '#9887ef' : '#6a4ce2' }} />
                            {t('token_stats.output', '输出')} {formatCompactNumber(metrics.outputTokens)}
                        </span>
                    </div>
                </div>
            </div>

            {/* Tile 2: Estimated Spend */}
            <div className="bg-white dark:bg-base-200 rounded-2xl p-4 border border-black/10 dark:border-white/10 shadow-xs flex flex-col justify-between gap-3">
                <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                        <div className="flex items-center gap-1.5 text-xs font-medium text-gray-500 dark:text-gray-400">
                            <DollarSign className="w-3.5 h-3.5 shrink-0" />
                            <span className="truncate">{t('token_stats.estimated_spending', '预估金额')}</span>
                        </div>
                        <div className="mt-1.5 text-2xl sm:text-[26px] font-semibold tracking-tight text-gray-900 dark:text-gray-100 leading-none">
                            {formatCurrency(metrics.estimatedCostUsd)}
                        </div>
                    </div>
                    <MiniSparkline
                        values={costSparkline}
                        accentColor={chrome.good}
                        mutedColor={sparkMuted}
                        label={t('token_stats.model_cost_trend', '费用趋势')}
                    />
                </div>

                <div className="flex items-center justify-between gap-2 text-[11px] text-gray-500 dark:text-gray-400">
                    <span className="[font-variant-numeric:tabular-nums] truncate">
                        {t('token_stats.cost_per_million', '每百万成本')}:{' '}
                        <strong className="font-semibold text-gray-800 dark:text-gray-200">
                            {formatCurrency(metrics.effectiveCostPerMillion)}
                        </strong>
                    </span>
                    <button
                        type="button"
                        onClick={onOpenPricing}
                        className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-[11px] font-medium text-gray-600 dark:text-gray-300 bg-gray-100 hover:bg-gray-200 dark:bg-base-300 dark:hover:bg-white/10 transition-colors shrink-0"
                    >
                        <Settings2 className="w-3 h-3" />
                        <span>{t('token_stats.configure_pricing', '配置单价')}</span>
                    </button>
                </div>
            </div>

            {/* Tile 3: Prompt Cache Efficiency */}
            <div className="bg-white dark:bg-base-200 rounded-2xl p-4 border border-black/10 dark:border-white/10 shadow-xs flex flex-col justify-between gap-3">
                <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                        <div className="flex items-center gap-1.5 text-xs font-medium text-gray-500 dark:text-gray-400">
                            <ShieldCheck className="w-3.5 h-3.5 shrink-0" />
                            <span className="truncate">{t('token_stats.cache_efficiency', '缓存命中率')}</span>
                        </div>
                        <div className="mt-1.5 flex items-baseline gap-2">
                            <span className="text-2xl sm:text-[26px] font-semibold tracking-tight text-gray-900 dark:text-gray-100 leading-none">
                                {metrics.cacheHitRate.toFixed(1)}%
                            </span>
                            {metrics.cacheSavingsUsd > 0 && (
                                <span
                                    className="text-[11px] font-semibold"
                                    style={{ color: isDark ? '#53c556' : '#006c10' }}
                                >
                                    {t('token_stats.saved_funds', '约省 ${{amount}}', {
                                        amount: metrics.cacheSavingsUsd >= 1
                                            ? metrics.cacheSavingsUsd.toFixed(2)
                                            : metrics.cacheSavingsUsd.toFixed(3),
                                    })}
                                </span>
                            )}
                        </div>
                    </div>
                </div>

                <div className="space-y-1.5">
                    {/* Meter: same-ramp track + fill */}
                    <div
                        className="h-2 w-full rounded-full overflow-hidden"
                        style={{ backgroundColor: chrome.accentSoft }}
                        role="progressbar"
                        aria-valuenow={Math.round(metrics.cacheHitRate)}
                        aria-valuemin={0}
                        aria-valuemax={100}
                        aria-label={t('token_stats.cache_efficiency', '缓存命中率')}
                    >
                        <div
                            className="h-full rounded-full transition-all duration-300"
                            style={{
                                width: `${Math.min(100, Math.max(metrics.cacheHitRate, metrics.cachedTokens > 0 ? 3 : 0))}%`,
                                backgroundColor: chrome.accent,
                            }}
                        />
                    </div>
                    <div className="flex items-center justify-between text-[11px] text-gray-500 dark:text-gray-400 [font-variant-numeric:tabular-nums]">
                        <span>
                            {t('token_stats.cached', '缓存')}: {formatCompactNumber(metrics.cachedTokens)}
                        </span>
                        <span>
                            {t('token_stats.reasoning_tokens', '思考')}: {formatCompactNumber(metrics.reasoningTokens)}
                        </span>
                    </div>
                </div>
            </div>

            {/* Tile 4: Active Ecosystem & Latency */}
            <div className="bg-white dark:bg-base-200 rounded-2xl p-4 border border-black/10 dark:border-white/10 shadow-xs flex flex-col justify-between gap-3">
                <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                        <div className="flex items-center gap-1.5 text-xs font-medium text-gray-500 dark:text-gray-400">
                            <Activity className="w-3.5 h-3.5 shrink-0" />
                            <span className="truncate">{t('token_stats.requests', '请求数')}</span>
                        </div>
                        <div className="mt-1.5 flex items-baseline gap-2">
                            <span className="text-2xl sm:text-[26px] font-semibold tracking-tight text-gray-900 dark:text-gray-100 leading-none">
                                {metrics.totalRequests.toLocaleString()}
                            </span>
                            {metrics.avgTtftMs !== null && (
                                <span className="text-[11px] font-medium px-1.5 py-0.5 rounded-md bg-gray-100 dark:bg-base-300 text-gray-700 dark:text-gray-300 [font-variant-numeric:tabular-nums]">
                                    TTFT {formatLatency(metrics.avgTtftMs)}
                                </span>
                            )}
                        </div>
                    </div>
                </div>

                <div className="grid grid-cols-3 gap-2 pt-1 border-t border-black/5 dark:border-white/5 text-[11px] [font-variant-numeric:tabular-nums]">
                    <div>
                        <div className="text-gray-400 dark:text-gray-500 truncate">{t('token_stats.accounts_used', '活跃账号')}</div>
                        <div className="font-semibold text-gray-900 dark:text-gray-100">{metrics.uniqueAccounts}</div>
                    </div>
                    <div>
                        <div className="text-gray-400 dark:text-gray-500 truncate">{t('token_stats.models_used', '使用模型')}</div>
                        <div className="font-semibold text-gray-900 dark:text-gray-100">{metrics.uniqueModelFamilies}</div>
                    </div>
                    <div>
                        <div className="text-gray-400 dark:text-gray-500 truncate">{t('token_stats.avg_per_req', '均次消耗')}</div>
                        <div className="font-semibold text-gray-900 dark:text-gray-100">{formatCompactNumber(metrics.avgTokensPerRequest)}</div>
                    </div>
                </div>
            </div>
        </div>
    );
};
