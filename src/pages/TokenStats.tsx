import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { motion } from 'framer-motion';
import {
    Calendar,
    CalendarDays,
    Clock,
    Cpu,
    History,
    KeyRound,
    RefreshCw,
    Settings2,
    Users,
    Zap,
} from 'lucide-react';
import { request as invoke } from '../utils/request';
import {
    ModelFamilyTokenStats,
    ModelPricingRule,
    ModelTokenStats,
    ModelTrendPoint,
    aggregateModelTrendsByFamily,
    groupModelTokenStatsByFamily,
    resolvePricingRule,
} from '../utils/modelFamily';
import {
    MinuteSpan,
    TimeRange,
    resolveTokenStatsRange,
} from '../utils/tokenStatsRange';
import { KpiMetricStrip } from '../components/token_stats/KpiMetricStrip';
import { TrendAnalyticsCard } from '../components/token_stats/TrendAnalyticsCard';
import { ShareDistributionCard } from '../components/token_stats/ShareDistributionCard';
import { ActivityCadenceRow } from '../components/token_stats/ActivityCadenceRow';
import { BreakdownTableCard } from '../components/token_stats/BreakdownTableCard';
import { PricingModal } from '../components/token_stats/PricingModal';
import {
    UserTokenStatsModal,
    UserTokenSummaryItem,
} from '../components/user_tokens/UserTokenStatsModal';
import {
    AccountTokenStats,
    AccountTrendPoint,
    ChartViewType,
    DEFAULT_PRICING,
    DimensionMode,
    MetricType,
    ModelPerspective,
    PRICING_STORAGE_KEY,
    TokenStatsAggregated,
    TokenStatsSummary,
    UserTokenRankItem,
    aggregateAccountTrends,
    buildPeriodCostSeries,
    calculateModelCost,
    computeSummaryMetrics,
} from '../components/token_stats/tokenStatsCompute';

const TIME_RANGE_KEY = 'antigravity_token_stats_time_range';
const MINUTE_SPAN_KEY = 'antigravity_token_stats_minute_span';
const VIEW_MODE_KEY = 'antigravity_token_stats_view_mode';
const MODEL_PERSPECTIVE_KEY = 'antigravity_token_stats_model_perspective';
const CHART_TYPE_KEY = 'antigravity_token_stats_chart_type';
const METRIC_TYPE_KEY = 'antigravity_token_stats_metric_type';

function useIsDarkTheme(): boolean {
    const [isDark, setIsDark] = useState<boolean>(() => {
        if (typeof document === 'undefined') return false;
        return document.documentElement.classList.contains('dark');
    });

    useEffect(() => {
        if (typeof document === 'undefined') return;
        const root = document.documentElement;
        const sync = () => setIsDark(root.classList.contains('dark'));
        sync();
        const observer = new MutationObserver(sync);
        observer.observe(root, { attributes: true, attributeFilter: ['class', 'data-theme'] });
        return () => observer.disconnect();
    }, []);

    return isDark;
}

const TokenStats: React.FC = () => {
    const { t } = useTranslation();
    const isDark = useIsDarkTheme();

    const [timeRange, setTimeRange] = useState<TimeRange>(() => {
        try {
            const saved = localStorage.getItem(TIME_RANGE_KEY);
            if (saved === 'minute' || saved === 'hourly' || saved === 'daily' || saved === 'weekly' || saved === 'all') {
                return saved;
            }
        } catch { }
        return 'daily';
    });

    const [minuteSpan, setMinuteSpan] = useState<MinuteSpan>(() => {
        try {
            const saved = localStorage.getItem(MINUTE_SPAN_KEY);
            if (saved === '1h' || saved === '24h') return saved;
        } catch { }
        return '1h';
    });

    const [dimension, setDimension] = useState<DimensionMode>(() => {
        try {
            const saved = localStorage.getItem(VIEW_MODE_KEY);
            if (saved === 'model' || saved === 'account' || saved === 'user_tokens') return saved;
        } catch { }
        return 'model';
    });

    const [modelPerspective, setModelPerspective] = useState<ModelPerspective>(() => {
        try {
            const saved = localStorage.getItem(MODEL_PERSPECTIVE_KEY);
            if (saved === 'routed' || saved === 'requested') return saved;
        } catch { }
        return 'routed';
    });

    const [chartType, setChartType] = useState<ChartViewType>(() => {
        try {
            const saved = localStorage.getItem(CHART_TYPE_KEY);
            if (saved === 'bar' || saved === 'area') return saved;
        } catch { }
        return 'bar';
    });

    const [metricType, setMetricType] = useState<MetricType>(() => {
        try {
            const saved = localStorage.getItem(METRIC_TYPE_KEY);
            if (saved === 'tokens' || saved === 'cost') return saved;
        } catch { }
        return 'tokens';
    });

    const [pricing, setPricing] = useState<Record<string, ModelPricingRule>>(() => {
        try {
            const saved = localStorage.getItem(PRICING_STORAGE_KEY);
            if (saved) return JSON.parse(saved);
        } catch { }
        return DEFAULT_PRICING;
    });

    const [showPricingModal, setShowPricingModal] = useState(false);
    const [selectedUserToken, setSelectedUserToken] = useState<UserTokenSummaryItem | null>(null);

    const [summary, setSummary] = useState<TokenStatsSummary | null>(null);
    const [accountData, setAccountData] = useState<AccountTokenStats[]>([]);
    const [modelData, setModelData] = useState<ModelTokenStats[]>([]);
    const [rawModelTrend, setRawModelTrend] = useState<ModelTrendPoint[]>([]);
    const [rawAccountTrend, setRawAccountTrend] = useState<AccountTrendPoint[]>([]);
    const [timelineData, setTimelineData] = useState<TokenStatsAggregated[]>([]);
    const [daily91Data, setDaily91Data] = useState<TokenStatsAggregated[]>([]);
    const [hourly24Data, setHourly24Data] = useState<TokenStatsAggregated[]>([]);
    const [userTokenRankings, setUserTokenRankings] = useState<UserTokenRankItem[]>([]);

    const [loading, setLoading] = useState(true);
    const [hasLoadedOnce, setHasLoadedOnce] = useState(false);

    const switchTimeRange = useCallback((next: TimeRange) => {
        setTimeRange(next);
        try { localStorage.setItem(TIME_RANGE_KEY, next); } catch { }
    }, []);

    const switchMinuteSpan = useCallback((next: MinuteSpan) => {
        setMinuteSpan(next);
        try { localStorage.setItem(MINUTE_SPAN_KEY, next); } catch { }
    }, []);

    const switchDimension = useCallback((next: DimensionMode) => {
        setDimension(next);
        try { localStorage.setItem(VIEW_MODE_KEY, next); } catch { }
    }, []);

    const switchModelPerspective = useCallback((next: ModelPerspective) => {
        setModelPerspective(next);
        try { localStorage.setItem(MODEL_PERSPECTIVE_KEY, next); } catch { }
    }, []);

    const switchChartType = useCallback((next: ChartViewType) => {
        setChartType(next);
        try { localStorage.setItem(CHART_TYPE_KEY, next); } catch { }
    }, []);

    const switchMetricType = useCallback((next: MetricType) => {
        setMetricType(next);
        try { localStorage.setItem(METRIC_TYPE_KEY, next); } catch { }
    }, []);

    const fetchData = useCallback(async () => {
        setLoading(true);
        try {
            const range = resolveTokenStatsRange(timeRange, minuteSpan);

            const modelTrendPromise = range.bucket === 'minute'
                ? invoke<ModelTrendPoint[]>('get_token_stats_model_trend_minute', {
                    minutes: range.minutes,
                    stepMinutes: range.stepMinutes,
                    startTs: range.startTs,
                    viewMode: modelPerspective,
                })
                : range.bucket === 'hourly'
                    ? invoke<ModelTrendPoint[]>('get_token_stats_model_trend_hourly', {
                        hours: range.hours,
                        startTs: range.startTs,
                        viewMode: modelPerspective,
                    })
                    : invoke<ModelTrendPoint[]>('get_token_stats_model_trend_daily', {
                        days: range.days,
                        startTs: range.startTs,
                        viewMode: modelPerspective,
                    });

            const accountTrendPromise = range.bucket === 'minute'
                ? invoke<AccountTrendPoint[]>('get_token_stats_account_trend_minute', {
                    minutes: range.minutes,
                    stepMinutes: range.stepMinutes,
                    startTs: range.startTs,
                })
                : range.bucket === 'hourly'
                    ? invoke<AccountTrendPoint[]>('get_token_stats_account_trend_hourly', {
                        hours: range.hours,
                        startTs: range.startTs,
                    })
                    : invoke<AccountTrendPoint[]>('get_token_stats_account_trend_daily', {
                        days: range.days,
                        startTs: range.startTs,
                    });

            const timelinePromise = range.bucket === 'minute'
                ? invoke<TokenStatsAggregated[]>('get_token_stats_minute', {
                    minutes: range.minutes,
                    stepMinutes: range.stepMinutes,
                    startTs: range.startTs,
                })
                : range.bucket === 'hourly'
                    ? invoke<TokenStatsAggregated[]>('get_token_stats_hourly', {
                        hours: range.hours,
                        startTs: range.startTs,
                    })
                    : invoke<TokenStatsAggregated[]>('get_token_stats_daily', {
                        days: range.days,
                        startTs: range.startTs,
                    });

            const userRankingPromise = invoke<UserTokenRankItem[]>('get_user_tokens_ranking', {
                timeRange,
                startTs: range.startTs,
            }).catch(() => [] as UserTokenRankItem[]);

            const [
                modelTrendRes,
                accountTrendRes,
                timelineRes,
                accountsRes,
                modelsRes,
                summaryRes,
                daily91Res,
                hourly24Res,
                userRankingRes,
            ] = await Promise.all([
                modelTrendPromise,
                accountTrendPromise,
                timelinePromise,
                invoke<AccountTokenStats[]>('get_token_stats_by_account', {
                    hours: range.hours,
                    startTs: range.startTs,
                }),
                invoke<ModelTokenStats[]>('get_token_stats_by_model', {
                    hours: range.hours,
                    startTs: range.startTs,
                    viewMode: modelPerspective,
                }),
                invoke<TokenStatsSummary>('get_token_stats_summary', {
                    hours: range.hours,
                    startTs: range.startTs,
                }),
                invoke<TokenStatsAggregated[]>('get_token_stats_daily', { days: 91 }),
                invoke<TokenStatsAggregated[]>('get_token_stats_hourly', { hours: 24 }),
                userRankingPromise,
            ]);

            setRawModelTrend(modelTrendRes || []);
            setRawAccountTrend(accountTrendRes || []);
            setTimelineData(
                (timelineRes || []).map((pt) => {
                    const cached = pt.total_cached_tokens || 0;
                    const rawInput = pt.total_input_tokens || 0;
                    const totalInput = cached > 0 && rawInput < cached ? rawInput + cached : rawInput;
                    const uncached = cached > 0 && rawInput < cached ? rawInput : Math.max(0, rawInput - cached);
                    return {
                        ...pt,
                        total_input_tokens: totalInput,
                        total_cached_tokens: cached,
                        uncached_input_tokens: uncached,
                    };
                })
            );
            setAccountData(accountsRes || []);
            setModelData(modelsRes || []);
            setSummary(summaryRes || null);
            setDaily91Data(daily91Res || []);
            setHourly24Data(hourly24Res || []);
            setUserTokenRankings(userRankingRes || []);
            setHasLoadedOnce(true);
        } catch (err) {
            console.error('Failed to fetch token stats:', err);
        } finally {
            setLoading(false);
        }
    }, [timeRange, minuteSpan, modelPerspective]);

    useEffect(() => {
        fetchData();
    }, [fetchData]);

    const getPricing = useCallback(
        (modelName: string) => resolvePricingRule(modelName, pricing),
        [pricing]
    );

    const modelFamilyGroups: ModelFamilyTokenStats[] = useMemo(() => {
        return groupModelTokenStatsByFamily(modelData, (m) => calculateModelCost(m, getPricing));
    }, [modelData, getPricing]);

    const summaryMetrics = useMemo(() => {
        return computeSummaryMetrics(summary, modelData, modelFamilyGroups, accountData, pricing);
    }, [summary, modelData, modelFamilyGroups, accountData, pricing]);

    const otherLabel = t('token_stats.other_models', 'Other');

    // Cap series at Top 6 + Other so categorical encoding stays within 8 hues
    const { transformedTrend: modelTrendTokens, displayModelKeys } = useMemo(() => {
        return aggregateModelTrendsByFamily(rawModelTrend, 6, otherLabel);
    }, [rawModelTrend, otherLabel]);

    const { transformedTrend: accountTrendTokens, displayAccountKeys } = useMemo(() => {
        return aggregateAccountTrends(rawAccountTrend, 6, otherLabel);
    }, [rawAccountTrend, otherLabel]);

    const getModelEffectiveRate = useCallback((modelKey: string): number => {
        const fam = modelFamilyGroups.find((f) => f.familyId === modelKey);
        if (fam && fam.total_tokens > 0) return fam.cost / fam.total_tokens;
        const raw = modelData.find((m) => m.model === modelKey);
        if (raw && raw.total_tokens > 0) return calculateModelCost(raw, getPricing) / raw.total_tokens;
        const p = getPricing(modelKey);
        return ((p.input + p.output) / 2) / 1_000_000;
    }, [modelFamilyGroups, modelData, getPricing]);

    const otherModelsEffectiveRate = useMemo(() => {
        const otherFams = modelFamilyGroups.filter((f) => !displayModelKeys.includes(f.familyId));
        const tokens = otherFams.reduce((s, f) => s + f.total_tokens, 0);
        const cost = otherFams.reduce((s, f) => s + f.cost, 0);
        if (tokens > 0) return cost / tokens;
        return ((DEFAULT_PRICING['default'].input + DEFAULT_PRICING['default'].output) / 2) / 1_000_000;
    }, [modelFamilyGroups, displayModelKeys]);

    const displayModelTrend = useMemo(() => {
        if (metricType === 'tokens') return modelTrendTokens;
        return modelTrendTokens.map((row) => {
            const next: Record<string, any> = { period: row.period };
            for (const key of displayModelKeys) {
                const rate = key === otherLabel ? otherModelsEffectiveRate : getModelEffectiveRate(key);
                next[key] = (Number(row[key]) || 0) * rate;
            }
            return next;
        });
    }, [metricType, modelTrendTokens, displayModelKeys, otherLabel, otherModelsEffectiveRate, getModelEffectiveRate]);

    const displayAccountTrend = useMemo(() => {
        if (metricType === 'tokens') return accountTrendTokens;
        const globalRate = summaryMetrics.totalTokens > 0
            ? summaryMetrics.estimatedCostUsd / summaryMetrics.totalTokens
            : 0;
        return accountTrendTokens.map((row) => {
            const next: Record<string, any> = { period: row.period };
            for (const key of displayAccountKeys) {
                next[key] = (Number(row[key]) || 0) * globalRate;
            }
            return next;
        });
    }, [metricType, accountTrendTokens, displayAccountKeys, summaryMetrics]);

    const tokenSparkline = useMemo(
        () => timelineData.slice(-12).map((d) => d.total_tokens),
        [timelineData]
    );

    const costSparkline = useMemo(
        () => buildPeriodCostSeries(
            timelineData,
            rawModelTrend,
            modelFamilyGroups,
            modelData,
            pricing,
            summaryMetrics.estimatedCostUsd,
            summaryMetrics.totalTokens
        ),
        [timelineData, rawModelTrend, modelFamilyGroups, modelData, pricing, summaryMetrics]
    );

    const isRefetching = loading && hasLoadedOnce;
    const isEmptyWindow = hasLoadedOnce && !loading && (summary?.total_requests ?? 0) === 0 && timeRange !== 'all';

    const handleInspectUserToken = useCallback((item: UserTokenRankItem) => {
        setSelectedUserToken({
            id: item.id,
            token: item.token,
            username: item.username,
            enabled: true,
            expires_type: 'never',
            max_ips: 0,
            total_requests: item.requests,
            total_tokens_used: item.total_tokens,
        });
    }, []);

    return (
        <div className="h-full w-full overflow-y-auto text-gray-900 dark:text-base-content [scrollbar-gutter:stable]">
            <motion.div
                initial={{ opacity: 0, y: 4 }}
                animate={{ opacity: 1, y: 0 }}
                transition={{ duration: 0.15, ease: [0.16, 1, 0.3, 1] }}
                className="w-full max-w-7xl mx-auto p-4 sm:p-5 space-y-4"
            >
                {/* Page Header */}
                <div className="flex flex-wrap items-center justify-between gap-3">
                    <div className="min-w-0">
                        <h1 className="text-lg sm:text-xl font-semibold tracking-tight text-gray-900 dark:text-gray-100">
                            {t('token_stats.title', 'Token 消耗统计')}
                        </h1>
                        <p className="text-xs text-gray-500 dark:text-gray-400 mt-0.5">
                            {t('token_stats.subtitle', '全局令牌消耗脉络、模型成本与活跃度全景')}
                        </p>
                    </div>

                    <div className="flex items-center gap-2">
                        <button
                            type="button"
                            onClick={() => setShowPricingModal(true)}
                            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium bg-white dark:bg-base-200 border border-black/10 dark:border-white/10 text-gray-700 dark:text-gray-200 hover:bg-gray-50 dark:hover:bg-white/[0.06] transition-colors shadow-xs"
                        >
                            <Settings2 className="w-3.5 h-3.5" />
                            <span>{t('token_stats.custom_pricing', '自定义单价')}</span>
                        </button>
                        <button
                            type="button"
                            onClick={fetchData}
                            disabled={loading}
                            className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium bg-blue-600 hover:bg-blue-500 text-white transition-colors disabled:opacity-50 shadow-xs"
                        >
                            <RefreshCw className={`w-3.5 h-3.5 ${loading ? 'animate-spin' : ''}`} />
                            <span>{t('common.refresh', '刷新')}</span>
                        </button>
                    </div>
                </div>

                {/* Single Left-Aligned Filter Bar Scoping Everything Below */}
                <div className="flex flex-wrap items-center gap-2.5">
                    {/* 1. Time Range Presets */}
                    <div className="flex flex-wrap items-center bg-gray-100 dark:bg-base-200 border border-black/10 dark:border-white/10 rounded-xl p-0.5">
                        <button
                            type="button"
                            onClick={() => switchTimeRange('minute')}
                            className={`px-2.5 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1 transition-all ${
                                timeRange === 'minute'
                                    ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                            }`}
                            title={t('token_stats.minute_tip', '按分钟粒度查看近 1 小时 / 24 小时')}
                        >
                            <Zap className="w-3.5 h-3.5" />
                            <span>{t('token_stats.minute', '分钟')}</span>
                        </button>

                        {timeRange === 'minute' && (
                            <div className="flex items-center mx-0.5 bg-gray-200/80 dark:bg-base-100 rounded-md p-0.5">
                                <button
                                    type="button"
                                    onClick={() => switchMinuteSpan('1h')}
                                    className={`px-1.5 py-0.5 rounded text-[11px] font-medium [font-variant-numeric:tabular-nums] transition-all ${
                                        minuteSpan === '1h'
                                            ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                            : 'text-gray-600 dark:text-gray-400'
                                    }`}
                                >
                                    1h
                                </button>
                                <button
                                    type="button"
                                    onClick={() => switchMinuteSpan('24h')}
                                    className={`px-1.5 py-0.5 rounded text-[11px] font-medium [font-variant-numeric:tabular-nums] transition-all ${
                                        minuteSpan === '24h'
                                            ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                            : 'text-gray-600 dark:text-gray-400'
                                    }`}
                                >
                                    24h
                                </button>
                            </div>
                        )}

                        <button
                            type="button"
                            onClick={() => switchTimeRange('daily')}
                            className={`px-2.5 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1 transition-all ${
                                timeRange === 'daily'
                                    ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                            }`}
                            title={t('token_stats.daily_tip', '今日 00:00 至今 (按小时聚合)')}
                        >
                            <Calendar className="w-3.5 h-3.5" />
                            <span>{t('token_stats.daily', '今日')}</span>
                        </button>

                        <button
                            type="button"
                            onClick={() => switchTimeRange('hourly')}
                            className={`px-2.5 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1 transition-all ${
                                timeRange === 'hourly'
                                    ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                            }`}
                            title={t('token_stats.hourly_tip', '近 24 小时滚动统计 (按小时聚合)')}
                        >
                            <Clock className="w-3.5 h-3.5" />
                            <span>{t('token_stats.hourly', '24小时')}</span>
                        </button>

                        <button
                            type="button"
                            onClick={() => switchTimeRange('weekly')}
                            className={`px-2.5 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1 transition-all ${
                                timeRange === 'weekly'
                                    ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                            }`}
                            title={t('token_stats.weekly_tip', '近 7 天含今日 (按日聚合)')}
                        >
                            <CalendarDays className="w-3.5 h-3.5" />
                            <span>{t('token_stats.weekly', '近7天')}</span>
                        </button>

                        <button
                            type="button"
                            onClick={() => switchTimeRange('all')}
                            className={`px-2.5 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1 transition-all ${
                                timeRange === 'all'
                                    ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                            }`}
                            title={t('token_stats.all_time_tip', '全部历史记录 (按日聚合)')}
                        >
                            <History className="w-3.5 h-3.5" />
                            <span>{t('token_stats.all_time', '全部历史')}</span>
                        </button>
                    </div>

                    {/* 2. Dimension Selector */}
                    <div className="flex items-center bg-gray-100 dark:bg-base-200 border border-black/10 dark:border-white/10 rounded-xl p-0.5">
                        <button
                            type="button"
                            onClick={() => switchDimension('model')}
                            className={`px-2.5 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1.5 transition-all ${
                                dimension === 'model'
                                    ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                            }`}
                        >
                            <Cpu className="w-3.5 h-3.5" />
                            <span>{t('token_stats.by_model', '按模型')}</span>
                        </button>
                        <button
                            type="button"
                            onClick={() => switchDimension('account')}
                            className={`px-2.5 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1.5 transition-all ${
                                dimension === 'account'
                                    ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                            }`}
                        >
                            <Users className="w-3.5 h-3.5" />
                            <span>{t('token_stats.by_account', '按账号')}</span>
                        </button>
                        <button
                            type="button"
                            onClick={() => switchDimension('user_tokens')}
                            className={`px-2.5 py-1.5 rounded-lg text-xs font-medium flex items-center gap-1.5 transition-all ${
                                dimension === 'user_tokens'
                                    ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                            }`}
                        >
                            <KeyRound className="w-3.5 h-3.5" />
                            <span>{t('token_stats.by_user_tokens', 'User Tokens')}</span>
                        </button>
                    </div>

                    {/* 3. Model Perspective (Routed vs Requested) */}
                    {dimension === 'model' && (
                        <div className="flex items-center bg-gray-100 dark:bg-base-200 border border-black/10 dark:border-white/10 rounded-xl p-0.5">
                            <button
                                type="button"
                                onClick={() => switchModelPerspective('routed')}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all ${
                                    modelPerspective === 'routed'
                                        ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                                }`}
                                title={t('token_stats.perspective_routed_tip', '按实际路由与转发生效的模型统计消耗')}
                            >
                                {t('token_stats.perspective_routed', '实际路由')}
                            </button>
                            <button
                                type="button"
                                onClick={() => switchModelPerspective('requested')}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all ${
                                    modelPerspective === 'requested'
                                        ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                                }`}
                                title={t('token_stats.perspective_requested_tip', '按客户端发起请求时填写的原始模型统计')}
                            >
                                {t('token_stats.perspective_requested', '请求模型')}
                            </button>
                        </div>
                    )}

                    {/* 4. Metric Toggle (Tokens vs Cost) */}
                    {dimension !== 'user_tokens' && (
                        <div className="flex items-center bg-gray-100 dark:bg-base-200 border border-black/10 dark:border-white/10 rounded-xl p-0.5">
                            <button
                                type="button"
                                onClick={() => switchMetricType('tokens')}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all ${
                                    metricType === 'tokens'
                                        ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                                }`}
                            >
                                {t('token_stats.metric_tokens', '用量')}
                            </button>
                            <button
                                type="button"
                                onClick={() => switchMetricType('cost')}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all ${
                                    metricType === 'cost'
                                        ? 'bg-white dark:bg-base-300 text-gray-900 dark:text-gray-100 shadow-xs font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100'
                                }`}
                            >
                                {t('token_stats.metric_cost', '费用')}
                            </button>
                        </div>
                    )}
                </div>

                {/* Empty Range Helpful Prompt */}
                {isEmptyWindow && (
                    <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5 rounded-xl bg-blue-50/80 dark:bg-blue-950/30 border border-blue-200/80 dark:border-blue-800/50 text-xs text-blue-900 dark:text-blue-200">
                        <span>{t('token_stats.empty_range_hint', '当前时间范围内暂无请求，可切换至 近7天 或 全部历史 查看记录')}</span>
                        <div className="flex items-center gap-1.5">
                            {timeRange !== 'weekly' && (
                                <button
                                    type="button"
                                    onClick={() => switchTimeRange('weekly')}
                                    className="px-2.5 py-1 rounded-lg bg-white dark:bg-base-200 border border-blue-200 dark:border-blue-700/60 font-medium hover:bg-blue-50 dark:hover:bg-blue-900/40 transition-colors"
                                >
                                    {t('token_stats.weekly', '近7天')}
                                </button>
                            )}
                            <button
                                type="button"
                                onClick={() => switchTimeRange('all')}
                                className="px-2.5 py-1 rounded-lg bg-blue-600 text-white font-medium hover:bg-blue-500 transition-colors"
                            >
                                {t('token_stats.all_time', '全部历史')}
                            </button>
                        </div>
                    </div>
                )}

                {/* 1. KPI Metric Strip */}
                <div className={`transition-opacity duration-200 ${isRefetching ? 'opacity-65' : 'opacity-100'}`}>
                    <KpiMetricStrip
                        metrics={summaryMetrics}
                        tokenSparkline={tokenSparkline}
                        costSparkline={costSparkline}
                        isDark={isDark}
                        onOpenPricing={() => setShowPricingModal(true)}
                    />
                </div>

                {/* 2. Primary Time-Series Trend Card */}
                <TrendAnalyticsCard
                    dimension={dimension}
                    metricType={metricType}
                    chartType={chartType}
                    onChartTypeChange={switchChartType}
                    timeRange={timeRange}
                    seriesKeys={dimension === 'model' ? displayModelKeys : displayAccountKeys}
                    trendData={dimension === 'model' ? displayModelTrend : displayAccountTrend}
                    timelineData={timelineData}
                    otherLabel={otherLabel}
                    isDark={isDark}
                    isRefetching={isRefetching}
                />

                {/* 3. Part-to-Whole Share Distribution (Tall Segmented Bar + Ranked Horizontal Bars) */}
                <ShareDistributionCard
                    dimension={dimension}
                    metricType={metricType}
                    modelFamilies={modelFamilyGroups}
                    accountData={accountData}
                    userTokenRankings={userTokenRankings}
                    otherLabel={otherLabel}
                    isDark={isDark}
                    isRefetching={isRefetching}
                />

                {/* 4. 91-Day Activity Heatmap & 24-Hour Rhythm */}
                <ActivityCadenceRow
                    dailyData={daily91Data}
                    hourlyData={hourly24Data}
                    isDark={isDark}
                    isRefetching={isRefetching}
                />

                {/* 5. Searchable, Sortable Breakdown Table */}
                <BreakdownTableCard
                    dimension={dimension}
                    modelFamilies={modelFamilyGroups}
                    accountData={accountData}
                    userTokenRankings={userTokenRankings}
                    totalTokens={summaryMetrics.totalTokens}
                    isRefetching={isRefetching}
                    onInspectUserToken={handleInspectUserToken}
                />

                {/* Pricing Configuration Modal */}
                <PricingModal
                    isOpen={showPricingModal}
                    onClose={() => setShowPricingModal(false)}
                    currentPricing={pricing}
                    onSave={(newRules) => {
                        setPricing(newRules);
                        try {
                            localStorage.setItem(PRICING_STORAGE_KEY, JSON.stringify(newRules));
                        } catch { }
                        setShowPricingModal(false);
                    }}
                />

                {/* User Token Detail Modal */}
                <UserTokenStatsModal
                    isOpen={!!selectedUserToken}
                    onClose={() => setSelectedUserToken(null)}
                    token={selectedUserToken}
                />
            </motion.div>
        </div>
    );
};

export default TokenStats;
