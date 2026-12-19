import React, { useEffect, useState, useRef, useCallback, useMemo } from 'react';
import { request as invoke } from '../utils/request';
import { useTranslation } from 'react-i18next';
import {
    BarChart,
    Bar,
    AreaChart,
    Area,
    XAxis,
    YAxis,
    CartesianGrid,
    Tooltip,
    ResponsiveContainer,
    PieChart,
    Pie,
    Cell,
} from 'recharts';
import {
    Clock,
    Calendar,
    CalendarDays,
    History,
    Users,
    Zap,
    TrendingUp,
    RefreshCw,
    Cpu,
    DollarSign,
    Settings2,
    Database,
    BarChart3,
    Sparkles,
    Terminal,
    ChevronRight,
    CornerDownRight,
} from 'lucide-react';
import { motion } from 'framer-motion';
import type { DayUsagePoint } from '../components/token_stats/ActivityHeatmapCard';
import type { HourlyUsagePoint } from '../components/token_stats/HourlyTrendBarCard';
import type { ModelShareItem } from '../components/token_stats/TopModelsShareCard';
import { AppleBentoView } from '../components/token_stats/AppleBentoView';
import { CyberCockpitView } from '../components/token_stats/CyberCockpitView';
import { PricingModal } from '../components/token_stats/PricingModal';
import { LocalUsagePanel } from '../components/token_stats/LocalUsagePanel';
import {
    resolvePricingRule,
    groupModelTokenStatsByFamily,
    getModelFamilyId,
    getTierLabel,
    getTierBadgeClass,
    aggregateModelTrendsByFamily,
    type ModelFamilyTokenStats,
    type ModelPricingRule,
    type ModelTokenStats,
    type ModelTrendPoint,
} from '../utils/modelFamily';
import {
    resolveTokenStatsRange,
    formatTokenStatsAxisTick,
    createLatestRequestGuard,
    type LatestRequestGuard,
    type MinuteSpan,
    type TimeRange,
} from '../utils/tokenStatsRange';

export { getModelFamilyId, getTierLabel, getTierBadgeClass };
export type { ModelPricingRule, ModelTokenStats, ModelFamilyTokenStats, ModelTrendPoint };

export interface TokenStatsAggregated {
    period: string;
    total_input_tokens: number;
    total_output_tokens: number;
    total_cached_tokens: number;
    total_reasoning_tokens?: number;
    total_tokens: number;
    request_count: number;
    uncached_input_tokens?: number;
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

export interface AccountTrendPoint {
    period: string;
    account_data: Record<string, number>;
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

export const DEFAULT_PRICING: Record<string, ModelPricingRule> = {
    // Google Gemini 家族系列
    'gemini-flash': { input: 0.75, output: 3.75, cached: 0.075 },
    'gemini-pro': { input: 2.00, output: 12.00, cached: 0.20 },
    'gemini-2.0-flash': { input: 0.10, output: 0.40, cached: 0.025 },
    'gemini-4-neon': { input: 2.00, output: 12.00, cached: 0.20 },
    'gemini-4-carbon': { input: 2.00, output: 12.00, cached: 0.20 },
    'gemini-4-argon': { input: 2.00, output: 12.00, cached: 0.20 },
    'gemini-4-hydrogen': { input: 0.75, output: 3.75, cached: 0.075 },
    'gemini-pro-orchestrator': { input: 2.00, output: 12.00, cached: 0.20 },
    // Anthropic Claude 家族系列
    'claude-sonnet': { input: 3.00, output: 15.00, cached: 0.30 },
    'claude-opus': { input: 5.00, output: 25.00, cached: 0.50 },
    'claude-haiku': { input: 0.80, output: 4.00, cached: 0.08 },
    'claude-fable': { input: 5.00, output: 25.00, cached: 0.50 },
    // OpenAI 系列
    'gpt-4o': { input: 2.50, output: 10.00, cached: 1.25 },
    'gpt-4o-mini': { input: 0.15, output: 0.60, cached: 0.075 },
    'gpt-5': { input: 2.50, output: 10.00, cached: 1.25 },
    'o3-mini': { input: 1.10, output: 4.40, cached: 0.55 },
    'o1': { input: 15.00, output: 60.00, cached: 7.50 },
    // 默认兜底
    'default': { input: 1.00, output: 5.00, cached: 0.10 },
};

const PRICING_STORAGE_KEY = 'antigravity_model_pricing_v2026';
const DASHBOARD_MODE_KEY = 'antigravity_token_stats_dashboard_mode';
const TIME_RANGE_KEY = 'antigravity_token_stats_time_range';
const MINUTE_SPAN_KEY = 'antigravity_token_stats_minute_span';
const VIEW_MODE_KEY = 'antigravity_token_stats_view_mode';
const MODEL_PERSPECTIVE_KEY = 'antigravity_token_stats_model_perspective';
const CHART_TYPE_KEY = 'antigravity_token_stats_chart_type';
const METRIC_TYPE_KEY = 'antigravity_token_stats_metric_type';

type ViewMode = 'model' | 'account';
type ModelPerspective = 'routed' | 'requested';
type DashboardMode = 'cockpit' | 'insights' | 'classic';
type MetricType = 'tokens' | 'cost';

const TOP_COLORS = ['#d97757', '#4f85e8', '#10a37f', '#a855f7', '#f59e0b', '#71717a'];
const PIE_COLORS = ['#3b82f6', '#8b5cf6', '#ec4899', '#f59e0b', '#10b981', '#06b6d4', '#6366f1', '#f43f5e'];

const formatNumber = (num: number): string => {
    if (num >= 1000000000) return `${(num / 1000000000).toFixed(1)}B`;
    if (num >= 1000000) return `${(num / 1000000).toFixed(1)}M`;
    if (num >= 1000) return `${(num / 1000).toFixed(1)}K`;
    return num.toString();
};

const formatCurrency = (val: number): string => {
    if (val >= 1000000) return `$${(val / 1000000).toFixed(2)}M`;
    if (val >= 1000) return `$${(val / 1000).toFixed(1)}K`;
    if (val >= 100) return `$${val.toFixed(1)}`;
    if (val >= 1) return `$${val.toFixed(2)}`;
    if (val > 0) return `$${val.toFixed(3)}`;
    return '$0';
};


const TokenStats: React.FC = () => {
    const { t } = useTranslation();
    const [statsSource, setStatsSource] = useState<'gateway' | 'local'>('gateway');
    const isGateway = statsSource === 'gateway';

    const [timeRange, setTimeRange] = useState<TimeRange>(() => {
        try {
            const saved = localStorage.getItem(TIME_RANGE_KEY);
            if (saved === 'minute' || saved === 'hourly' || saved === 'daily' || saved === 'weekly' || saved === 'all') return saved;
        } catch (e) { }
        return 'daily';
    });

    const [minuteSpan, setMinuteSpan] = useState<MinuteSpan>(() => {
        try {
            const saved = localStorage.getItem(MINUTE_SPAN_KEY);
            if (saved === '1h' || saved === '24h') return saved;
        } catch (e) { }
        return '1h';
    });
    const [rankingQuery, setRankingQuery] = useState<{ timeRange: TimeRange; startTs: number; seq: number } | null>(null);

    const switchTimeRange = useCallback((range: TimeRange) => {
        setTimeRange(range);
        try {
            localStorage.setItem(TIME_RANGE_KEY, range);
        } catch (e) { }
    }, []);

    const switchMinuteSpan = useCallback((span: MinuteSpan) => {
        setMinuteSpan(span);
        try {
            localStorage.setItem(MINUTE_SPAN_KEY, span);
        } catch (e) { }
    }, []);

    const formatPeriodAxisTick = useCallback(
        (val: string): string => formatTokenStatsAxisTick(val, timeRange),
        [timeRange]
    );

    const [viewMode, setViewMode] = useState<ViewMode>(() => {
        try {
            const saved = localStorage.getItem(VIEW_MODE_KEY);
            if (saved === 'model' || saved === 'account') return saved;
        } catch (e) { }
        return 'model';
    });

    const switchViewMode = useCallback((mode: ViewMode) => {
        setViewMode(mode);
        try {
            localStorage.setItem(VIEW_MODE_KEY, mode);
        } catch (e) { }
    }, []);

    const [modelPerspective, setModelPerspective] = useState<ModelPerspective>(() => {
        try {
            const saved = localStorage.getItem(MODEL_PERSPECTIVE_KEY);
            if (saved === 'routed' || saved === 'requested') return saved;
        } catch (e) { }
        return 'routed';
    });

    const switchModelPerspective = useCallback((perspective: ModelPerspective) => {
        setModelPerspective(perspective);
        try {
            localStorage.setItem(MODEL_PERSPECTIVE_KEY, perspective);
        } catch (e) { }
    }, []);

    const [chartType, setChartType] = useState<'bar' | 'area'>(() => {
        try {
            const saved = localStorage.getItem(CHART_TYPE_KEY);
            if (saved === 'bar' || saved === 'area') return saved;
        } catch (e) { }
        return 'bar';
    });

    const switchChartType = useCallback((type: 'bar' | 'area') => {
        setChartType(type);
        try {
            localStorage.setItem(CHART_TYPE_KEY, type);
        } catch (e) { }
    }, []);

    const [metricType, setMetricType] = useState<MetricType>(() => {
        try {
            const saved = localStorage.getItem(METRIC_TYPE_KEY);
            if (saved === 'tokens' || saved === 'cost') return saved;
        } catch (e) { }
        return 'tokens';
    });

    const switchMetricType = useCallback((metric: MetricType) => {
        setMetricType(metric);
        try {
            localStorage.setItem(METRIC_TYPE_KEY, metric);
        } catch (e) { }
    }, []);

    const [dashboardMode, setDashboardMode] = useState<DashboardMode>(() => {
        try {
            const saved = localStorage.getItem(DASHBOARD_MODE_KEY);
            if (saved === 'cockpit' || saved === 'insights' || saved === 'classic') return saved;
            if (saved === 'apple') return 'insights';
        } catch (e) { }
        return 'cockpit';
    });

    const switchDashboardMode = useCallback((mode: DashboardMode) => {
        setDashboardMode(mode);
        try {
            localStorage.setItem(DASHBOARD_MODE_KEY, mode);
        } catch (e) { }
    }, []);

    const [accountData, setAccountData] = useState<AccountTokenStats[]>([]);
    const [modelData, setModelData] = useState<ModelTokenStats[]>([]);
    const [modelTrendData, setModelTrendData] = useState<any[]>([]);
    const [accountTrendData, setAccountTrendData] = useState<any[]>([]);
    const [allModels, setAllModels] = useState<string[]>([]);
    const [allAccounts, setAllAccounts] = useState<string[]>([]);
    const [summary, setSummary] = useState<TokenStatsSummary | null>(null);
    const [loading, setLoading] = useState(true);

    // 经典模式专属堆叠图数据
    const [classicChartData, setClassicChartData] = useState<TokenStatsAggregated[]>([]);

    // Insights 模式专属热力图与 24 小时紧凑柱状图数据
    const [heatmapData, setHeatmapData] = useState<DayUsagePoint[]>([]);
    const [hourlyTrendData, setHourlyTrendData] = useState<HourlyUsagePoint[]>([]);

    // 价格体系与自定义价格状态
    const [pricing, setPricing] = useState<Record<string, ModelPricingRule>>(() => {
        try {
            const saved = localStorage.getItem(PRICING_STORAGE_KEY);
            if (saved) return JSON.parse(saved);
        } catch (e) { }
        return DEFAULT_PRICING;
    });
    const [showPricingModal, setShowPricingModal] = useState(false);

    const getPricing = useCallback((modelName: string): ModelPricingRule => {
        return resolvePricingRule(modelName, pricing);
    }, [pricing]);

    const calculateModelCost = useCallback((m: ModelTokenStats): number => {
        const p = getPricing(m.model);
        const cached = m.total_cached_tokens || 0;
        const uncachedInput = (cached > 0 && m.total_input_tokens < cached)
            ? m.total_input_tokens
            : Math.max(0, m.total_input_tokens - cached);
        const inputCost = (uncachedInput * p.input) / 1_000_000;
        const cacheCost = (cached * p.cached) / 1_000_000;
        const outputCost = (m.total_output_tokens * p.output) / 1_000_000;
        return inputCost + cacheCost + outputCost;
    }, [getPricing]);

    const totalEstimatedCost = useMemo(() => {
        return modelData.reduce((sum, m) => sum + calculateModelCost(m), 0);
    }, [modelData, calculateModelCost]);

    // 模型家族树形表格展开/折叠状态
    const [expandedFamilies, setExpandedFamilies] = useState<Record<string, boolean>>({});

    const toggleFamily = useCallback((familyId: string) => {
        setExpandedFamilies(prev => ({
            ...prev,
            [familyId]: !prev[familyId],
        }));
    }, []);

    const toggleAllFamilies = useCallback((families: ModelFamilyTokenStats[]) => {
        const anyExpanded = families.some(f => f.variants.length > 1 && expandedFamilies[f.familyId]);
        const next: Record<string, boolean> = {};
        if (!anyExpanded) {
            families.forEach(f => {
                if (f.variants.length > 1) {
                    next[f.familyId] = true;
                }
            });
        }
        setExpandedFamilies(next);
    }, [expandedFamilies]);

    // 模型家族聚合数据（将同一模型的不同思考档位/后缀聚拢）
    const modelFamilyGroups: ModelFamilyTokenStats[] = useMemo(() => {
        return groupModelTokenStatsByFamily(modelData, calculateModelCost);
    }, [modelData, calculateModelCost]);

    // 主力模型列表数据（带单项费用，基于家族级聚合，彻底避免多档位挤占 Top 5 榜单）
    const modelShareItems: ModelShareItem[] = useMemo(() => {
        return modelFamilyGroups.map(fam => ({
            model: fam.familyId,
            total_tokens: fam.total_tokens,
            request_count: fam.request_count,
            total_input_tokens: fam.total_input_tokens,
            total_output_tokens: fam.total_output_tokens,
            total_cached_tokens: fam.total_cached_tokens,
            cost: fam.cost,
            avg_ttft_ms: fam.avg_ttft_ms,
        }));
    }, [modelFamilyGroups]);

    // 经典模式分账号饼图数据
    const pieData = useMemo(() => {
        return accountData.slice(0, 8).map((account, index) => ({
            name: account.account_email.split('@')[0] + '...',
            value: account.total_tokens,
            fullEmail: account.account_email,
            color: PIE_COLORS[index % PIE_COLORS.length],
        }));
    }, [accountData]);

    // 缓存命中率与节约成本估算（防御性归一化：若 cached > 0 且 raw input < cached，还原真实输入上下文）
    const cacheMetrics = useMemo(() => {
        if (!summary || summary.total_tokens === 0) return { hitRate: 0, savings: 0 };
        const cached = summary.total_cached_tokens || 0;
        let totalInput = summary.total_input_tokens || 0;
        if (cached > 0 && totalInput < cached) {
            totalInput = totalInput + cached;
        } else {
            totalInput = Math.max(totalInput, cached);
        }
        const rawRate = totalInput > 0 ? (cached / totalInput) * 100 : 0;
        const hitRate = Math.min(100, Math.max(0, rawRate));
        // 估算节约：假设平均每 1M 缓存相比直接输入节省约 $1.50
        const savings = (cached * 1.5) / 1_000_000;
        return { hitRate, savings };
    }, [summary]);

    const fetchGuardRef = useRef<LatestRequestGuard>(createLatestRequestGuard());

    const fetchData = async () => {
        const reqToken = fetchGuardRef.current.next();
        setLoading(true);
        try {
            const range = resolveTokenStatsRange(timeRange, minuteSpan);
            setRankingQuery(prev => ({
                timeRange,
                startTs: range.startTs,
                seq: (prev?.seq ?? 0) + 1,
            }));
            let modelTrendPromise: Promise<ModelTrendPoint[]>;
            let accountTrendPromise: Promise<AccountTrendPoint[]>;
            let classicDataPromise: Promise<TokenStatsAggregated[]>;

            if (range.bucket === 'minute') {
                modelTrendPromise = invoke<ModelTrendPoint[]>('get_token_stats_model_trend_minute', {
                    minutes: range.minutes,
                    stepMinutes: range.stepMinutes,
                    startTs: range.startTs,
                    viewMode: modelPerspective,
                });
                accountTrendPromise = invoke<AccountTrendPoint[]>('get_token_stats_account_trend_minute', {
                    minutes: range.minutes,
                    stepMinutes: range.stepMinutes,
                    startTs: range.startTs,
                });
                classicDataPromise = invoke<TokenStatsAggregated[]>('get_token_stats_minute', {
                    minutes: range.minutes,
                    stepMinutes: range.stepMinutes,
                    startTs: range.startTs,
                });
            } else if (range.bucket === 'hourly') {
                modelTrendPromise = invoke<ModelTrendPoint[]>('get_token_stats_model_trend_hourly', {
                    hours: range.hours,
                    startTs: range.startTs,
                    viewMode: modelPerspective,
                });
                accountTrendPromise = invoke<AccountTrendPoint[]>('get_token_stats_account_trend_hourly', {
                    hours: range.hours,
                    startTs: range.startTs,
                });
                classicDataPromise = invoke<TokenStatsAggregated[]>('get_token_stats_hourly', {
                    hours: range.hours,
                    startTs: range.startTs,
                });
            } else {
                modelTrendPromise = invoke<ModelTrendPoint[]>('get_token_stats_model_trend_daily', {
                    days: range.days,
                    startTs: range.startTs,
                    viewMode: modelPerspective,
                });
                accountTrendPromise = invoke<AccountTrendPoint[]>('get_token_stats_account_trend_daily', {
                    days: range.days,
                    startTs: range.startTs,
                });
                classicDataPromise = invoke<TokenStatsAggregated[]>('get_token_stats_daily', {
                    days: range.days,
                    startTs: range.startTs,
                });
            }

            // 并行拉取模型趋势、账号趋势、账户统计、模型统计、全局概览、经典看板堆叠数据，以及洞察看板的 91 天热力图与 24 小时柱状图
            const [modelTrend, accountTrend, accounts, models_stats, summaryData, classicData, raw91Days, raw24Hours] = await Promise.all([
                modelTrendPromise,
                accountTrendPromise,
                invoke<AccountTokenStats[]>('get_token_stats_by_account', { hours: range.hours, startTs: range.startTs }),
                invoke<ModelTokenStats[]>('get_token_stats_by_model', { hours: range.hours, startTs: range.startTs, viewMode: modelPerspective }),
                invoke<TokenStatsSummary>('get_token_stats_summary', { hours: range.hours, startTs: range.startTs }),
                classicDataPromise,
                invoke<TokenStatsAggregated[]>('get_token_stats_daily', { days: 91 }),
                invoke<TokenStatsAggregated[]>('get_token_stats_hourly', { hours: 24 }),
            ]);

            if (!fetchGuardRef.current.isCurrent(reqToken)) return;

            // 处理模型趋势数据：按模型家族聚合并提取 Top 5 家族，长尾自动归并到 Other
            const otherModelKey = t('token_stats.other_models', 'Other Models');
            const { transformedTrend, displayModelKeys } = aggregateModelTrendsByFamily(modelTrend, 5, otherModelKey);
            setAllModels(displayModelKeys);
            setModelTrendData(transformedTrend);

            // 处理账号趋势数据
            const accountsSet = new Set<string>();
            accountTrend.forEach(point => {
                Object.keys(point.account_data).forEach(acc => accountsSet.add(acc));
            });
            const accountList = Array.from(accountsSet);
            setAllAccounts(accountList);

            const transformedAccountTrend = accountTrend.map(point => {
                const row: Record<string, any> = { period: point.period };
                accountList.forEach(acc => {
                    row[acc] = point.account_data[acc] || 0;
                });
                return row;
            });
            setAccountTrendData(transformedAccountTrend);

            setAccountData(accounts);
            setModelData(models_stats);
            setSummary(summaryData);

            // 转换经典看板堆叠柱状图数据（防御性归一化 uncached 与 total_input）
            setClassicChartData(
                classicData.map(point => {
                    const cached = point.total_cached_tokens || 0;
                    const rawInput = point.total_input_tokens || 0;
                    const totalInput = (cached > 0 && rawInput < cached) ? rawInput + cached : rawInput;
                    const uncached = (cached > 0 && rawInput < cached) ? rawInput : Math.max(0, rawInput - cached);
                    return {
                        ...point,
                        total_input_tokens: totalInput,
                        total_cached_tokens: cached,
                        uncached_input_tokens: uncached,
                    };
                })
            );

            // 转换 91 天热力图点
            setHeatmapData(
                raw91Days.map(d => ({
                    date: d.period,
                    total_tokens: d.total_tokens,
                    request_count: d.request_count,
                    total_input_tokens: d.total_input_tokens,
                    total_output_tokens: d.total_output_tokens,
                    total_cached_tokens: d.total_cached_tokens,
                }))
            );

            // 转换 24 小时柱状图点
            setHourlyTrendData(
                raw24Hours.map(h => ({
                    hour: h.period,
                    total_tokens: h.total_tokens,
                    input_tokens: h.total_input_tokens,
                    output_tokens: h.total_output_tokens,
                    cached_tokens: h.total_cached_tokens,
                    request_count: h.request_count,
                }))
            );
        } catch (error) {
            if (fetchGuardRef.current.isCurrent(reqToken)) {
                console.error('Failed to fetch token stats:', error);
            }
        } finally {
            if (fetchGuardRef.current.isCurrent(reqToken)) {
                setLoading(false);
            }
        }
    };

    useEffect(() => {
        if (!isGateway) {
            fetchGuardRef.current.invalidate();
            setLoading(false);
            return;
        }
        fetchData();
        return () => {
            fetchGuardRef.current.invalidate();
        };
    }, [isGateway, timeRange, minuteSpan, modelPerspective]);

    // 计算单个模型家族的有效单价 ($ / Token)
    const getModelEffectiveRate = useCallback((modelKey: string): number => {
        const fam = modelFamilyGroups.find(f => f.familyId === modelKey);
        if (fam && fam.total_tokens > 0) {
            return fam.cost / fam.total_tokens;
        }
        const stats = modelData.find(m => m.model === modelKey);
        if (stats && stats.total_tokens > 0) {
            return calculateModelCost(stats) / stats.total_tokens;
        }
        const p = getPricing(modelKey);
        return ((p.input + p.output) / 2) / 1_000_000;
    }, [modelFamilyGroups, modelData, calculateModelCost, getPricing]);

    // 计算“其他模型”的加权平均单价
    const getOtherModelsEffectiveRate = useCallback((): number => {
        const otherFams = modelFamilyGroups.filter(f => !allModels.includes(f.familyId));
        const totalOtherTokens = otherFams.reduce((sum, f) => sum + f.total_tokens, 0);
        const totalOtherCost = otherFams.reduce((sum, f) => sum + f.cost, 0);
        if (totalOtherTokens > 0) {
            return totalOtherCost / totalOtherTokens;
        }
        return (DEFAULT_PRICING['default'].input + DEFAULT_PRICING['default'].output) / 2 / 1_000_000;
    }, [modelFamilyGroups, allModels]);

    // 动态根据 metricType ('tokens' | 'cost') 转换模型趋势数据
    const displayModelTrendData = useMemo(() => {
        if (metricType === 'tokens') return modelTrendData;
        const otherModelKey = t('token_stats.other_models', 'Other Models');
        const otherRate = getOtherModelsEffectiveRate();
        return modelTrendData.map(row => {
            const costRow: Record<string, any> = { period: row.period };
            allModels.forEach(modelKey => {
                const tokenVal = row[modelKey] || 0;
                const rate = modelKey === otherModelKey ? otherRate : getModelEffectiveRate(modelKey);
                costRow[modelKey] = Number((tokenVal * rate).toFixed(4));
            });
            return costRow;
        });
    }, [modelTrendData, metricType, allModels, getModelEffectiveRate, getOtherModelsEffectiveRate, t]);

    // 动态根据 metricType ('tokens' | 'cost') 转换账号趋势数据
    const displayAccountTrendData = useMemo(() => {
        if (metricType === 'tokens') return accountTrendData;
        const avgTokenRate = summary && summary.total_tokens > 0
            ? totalEstimatedCost / summary.total_tokens
            : 1.5 / 1_000_000;
        return accountTrendData.map(row => {
            const costRow: Record<string, any> = { period: row.period };
            allAccounts.forEach(acc => {
                const tokenVal = row[acc] || 0;
                costRow[acc] = Number((tokenVal * avgTokenRate).toFixed(4));
            });
            return costRow;
        });
    }, [accountTrendData, metricType, allAccounts, summary, totalEstimatedCost]);

    const trendChartContainerRef = useRef<HTMLDivElement>(null);
    const [tooltipPosition, setTooltipPosition] = useState<{ x: number; y: number } | undefined>(undefined);

    const handleTrendChartMouseMove = useCallback((e: any) => {
        if (!trendChartContainerRef.current || !e?.activeCoordinate) return;
        const containerRect = trendChartContainerRef.current.getBoundingClientRect();
        const tooltipWidth = 200;
        const rightEdgeThreshold = containerRect.width - tooltipWidth - 20;
        const mouseXInContainer = e.activeCoordinate.x;

        if (mouseXInContainer > rightEdgeThreshold) {
            setTooltipPosition({
                x: e.activeCoordinate.x - tooltipWidth - 15,
                y: e.activeCoordinate.y,
            });
        } else {
            setTooltipPosition(undefined);
        }
    }, []);

    // 趋势图 Tooltip（双主题适配）
    const CustomTrendTooltip = ({ active, payload, label }: any) => {
        if (!active || !payload || !payload.length) return null;
        const sortedPayload = [...payload].sort((a: any, b: any) => b.value - a.value);

        return (
            <div className="bg-white/95 dark:bg-base-100/95 backdrop-blur-md p-3 rounded-xl shadow-xl border border-gray-200 dark:border-base-200 text-xs z-[100] min-w-[190px] pointer-events-none text-gray-900 dark:text-base-content">
                <p className="font-semibold text-gray-800 dark:text-base-content mb-2 border-b border-gray-200 dark:border-base-200 pb-1.5 font-mono text-[11px]">
                    {label || ''}
                </p>
                <div className="max-h-[200px] overflow-y-auto space-y-1.5 pr-1 scrollbar-thin scrollbar-thumb-gray-200 dark:scrollbar-thumb-base-300">
                    {sortedPayload.map((entry: any, index: number) => {
                        const name = entry.name;
                        const displayName = viewMode === 'model' ? name : name.split('@')[0];
                        return (
                            <div key={index} className="flex items-center justify-between gap-4">
                                <div className="flex items-center gap-2 overflow-hidden">
                                    <div className="w-2 h-2 rounded-full flex-shrink-0" style={{ backgroundColor: entry.color }} />
                                    <span className="text-gray-500 dark:text-gray-400 truncate max-w-[120px]" title={name}>
                                        {displayName}
                                    </span>
                                </div>
                                <span className="font-mono font-medium text-gray-800 dark:text-base-content">
                                    {metricType === 'cost' ? formatCurrency(entry.value) : formatNumber(entry.value)}
                                </span>
                            </div>
                        );
                    })}
                </div>
            </div>
        );
    };

    // 经典模式堆叠趋势图 Tooltip
    const UsageTrendTooltip = ({ active, payload, label }: any) => {
        if (!active || !payload || !payload.length) return null;
        const row = payload[0]?.payload;
        if (!row) return null;

        return (
            <div className="bg-white/95 dark:bg-base-100/95 backdrop-blur-md p-2.5 rounded-xl shadow-xl border border-gray-200 dark:border-base-200 text-xs z-[100] min-w-[180px] pointer-events-none text-gray-900 dark:text-base-content">
                <p className="font-semibold text-gray-800 dark:text-base-content mb-1.5 border-b border-gray-200 dark:border-base-200 pb-1.5 font-mono">
                    {label || ''}
                </p>
                <div className="space-y-1">
                    {payload.map((item: any, idx: number) => (
                        <div key={idx} className="flex items-center justify-between gap-4">
                            <div className="flex items-center gap-2">
                                <div className="w-2 h-2 rounded-full" style={{ backgroundColor: item.fill || item.color }} />
                                <span className="text-gray-500 dark:text-white/60">
                                    {item.name}:
                                </span>
                            </div>
                            <span className="font-mono font-medium text-gray-800 dark:text-white">
                                {formatNumber(item.value)}
                            </span>
                        </div>
                    ))}
                    <div className="flex items-center justify-between gap-4 pt-1 border-t border-gray-200 dark:border-white/[0.08]">
                        <span className="text-gray-500 dark:text-white/60">
                            {t('token_stats.requests', '请求数')}:
                        </span>
                        <span className="font-mono font-medium text-gray-800 dark:text-white">
                            {(row.request_count || 0).toLocaleString()}
                        </span>
                    </div>
                </div>
            </div>
        );
    };

    // 经典模式饼图容器与 Tooltip
    const pieChartContainerRef = useRef<HTMLDivElement>(null);
    const [pieTooltipPosition, setPieTooltipPosition] = useState<{ x: number; y: number } | undefined>(undefined);

    const handlePieChartMouseMove = useCallback((e: any) => {
        if (!pieChartContainerRef.current) return;
        const containerRect = pieChartContainerRef.current.getBoundingClientRect();
        const tooltipWidth = 180;

        if (e?.activeCoordinate) {
            const mouseXInContainer = e.activeCoordinate.x;
            const rightEdgeThreshold = containerRect.width - tooltipWidth - 20;

            if (mouseXInContainer > rightEdgeThreshold) {
                setPieTooltipPosition({
                    x: e.activeCoordinate.x - tooltipWidth - 15,
                    y: e.activeCoordinate.y,
                });
            } else {
                setPieTooltipPosition(undefined);
            }
        }
    }, []);

    const CustomPieTooltip = ({ active, payload }: any) => {
        if (!active || !payload || !payload.length) return null;
        const entry = payload[0];
        return (
            <div className="bg-white/95 dark:bg-base-100/95 backdrop-blur-md p-2.5 rounded-xl shadow-xl border border-gray-200 dark:border-base-200 text-xs z-[100] pointer-events-none text-gray-900 dark:text-base-content">
                <div className="flex items-center gap-2">
                    <div className="w-2 h-2 rounded-full" style={{ backgroundColor: entry.payload.color || entry.color }} />
                    <span className="text-gray-500 dark:text-gray-400 truncate max-w-[150px]">
                        {entry.payload.fullEmail || entry.name}:
                    </span>
                    <span className="font-mono font-medium text-gray-800 dark:text-base-content">
                        {formatNumber(entry.value)}
                    </span>
                </div>
            </div>
        );
    };

    return (
        <div className={`h-full w-full text-gray-800 dark:text-base-content [scrollbar-gutter:stable] ${isGateway && dashboardMode === 'cockpit' ? 'overflow-hidden flex flex-col' : 'overflow-y-auto'
            }`}>
            <motion.div
                initial={{ opacity: 0, y: 4 }}
                animate={{ opacity: 1, y: 0 }}
                transition={{ duration: 0.15, ease: [0.16, 1, 0.3, 1] }}
                style={{ willChange: 'opacity, transform' }}
                className={`w-full max-w-7xl mx-auto p-4 sm:p-5 ${isGateway && dashboardMode === 'cockpit'
                        ? 'h-full flex flex-col gap-3 overflow-hidden'
                        : 'space-y-4'
                    }`}
            >
                <div className="flex shrink-0">
                    <div className="inline-flex flex-wrap rounded-xl border border-gray-200/80 bg-gray-100/90 p-0.5 dark:border-base-300/80 dark:bg-base-200/90" role="group" aria-label={t('token_stats.local_usage.source')}>
                        {(['gateway', 'local'] as const).map(source => (
                            <button key={source} type="button" aria-pressed={statsSource === source}
                                onClick={() => setStatsSource(source)}
                                className={`rounded-lg px-2.5 py-1.5 text-xs font-medium focus-visible:outline focus-visible:outline-2 focus-visible:outline-blue-500 ${statsSource === source
                                    ? 'bg-white font-semibold text-blue-700 shadow-sm dark:bg-base-100 dark:text-blue-400'
                                    : 'text-gray-600 hover:text-gray-900 dark:text-base-content/70 dark:hover:text-base-content'}`}>
                                {t(source === 'gateway' ? 'token_stats.local_usage.gateway' : 'token_stats.local_usage.title')}
                            </button>
                        ))}
                    </div>
                </div>
                {!isGateway ? <LocalUsagePanel /> : <>
                {/* 顶部多功能紧凑控制栏 (已精简冗余大标题，留出更多垂直空间) */}
                <div className="flex flex-wrap items-center justify-between gap-2.5 py-0.5">
                    {/* 左侧组：三看板模式切换器 + 模型视角切换器 */}
                    <div className="flex flex-wrap items-center gap-2">
                        {/* 三看板模式切换器 (Pill Toggle: 赛博大盘 / 深度洞察 / 经典看板) */}
                        <div className="flex bg-gray-100/90 dark:bg-base-200/90 border border-gray-200/80 dark:border-base-300/80 rounded-xl p-0.5 shadow-xs">
                            <button
                                onClick={() => switchDashboardMode('cockpit')}
                                aria-pressed={dashboardMode === 'cockpit'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1.5 ${
                                    dashboardMode === 'cockpit'
                                        ? 'bg-white dark:bg-base-100 text-emerald-600 dark:text-emerald-400 shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                            >
                                <Terminal className="w-3.5 h-3.5 text-emerald-500 dark:text-emerald-400" />
                                <span>{t('token_stats.mode_cockpit', '总览看板')}</span>
                            </button>
                            <button
                                onClick={() => switchDashboardMode('insights')}
                                aria-pressed={dashboardMode === 'insights'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1.5 ${
                                    dashboardMode === 'insights'
                                        ? 'bg-white dark:bg-base-100 text-amber-600 dark:text-amber-400 shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                            >
                                <Sparkles className="w-3.5 h-3.5 text-amber-500 dark:text-amber-400" />
                                <span>{t('token_stats.mode_insights', '深度洞察')}</span>
                            </button>
                            <button
                                onClick={() => switchDashboardMode('classic')}
                                aria-pressed={dashboardMode === 'classic'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1.5 ${
                                    dashboardMode === 'classic'
                                        ? 'bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                            >
                                <BarChart3 className="w-3.5 h-3.5 text-blue-500 dark:text-blue-400" />
                                <span>{t('token_stats.mode_classic', '经典看板')}</span>
                            </button>
                        </div>

                        {/* 模型视角切换 (实际路由 / 请求模型) */}
                        <div className="flex bg-gray-100/90 dark:bg-base-200/90 border border-gray-200/80 dark:border-base-300/80 rounded-xl p-0.5 shadow-xs">
                            <button
                                onClick={() => switchModelPerspective('routed')}
                                aria-pressed={modelPerspective === 'routed'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1.5 ${
                                    modelPerspective === 'routed'
                                        ? 'bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                                title={t('token_stats.perspective_routed_tip', '按实际路由与转发生效的模型统计消耗')}
                            >
                                <Cpu className="w-3.5 h-3.5" />
                                <span>{t('token_stats.perspective_routed', '实际路由')}</span>
                            </button>
                            <button
                                onClick={() => switchModelPerspective('requested')}
                                aria-pressed={modelPerspective === 'requested'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1.5 ${
                                    modelPerspective === 'requested'
                                        ? 'bg-white dark:bg-base-100 text-purple-600 dark:text-purple-400 shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                                title={t('token_stats.perspective_requested_tip', '按客户端发起请求时填写的原始模型统计')}
                            >
                                <Zap className="w-3.5 h-3.5" />
                                <span>{t('token_stats.perspective_requested', '请求模型')}</span>
                            </button>
                        </div>
                    </div>

                    {/* 右侧组：时间段选择药丸 + 单价配置与刷新操作组 */}
                    <div className="flex items-center gap-2">
                        {/* 时间段选择药丸（内联分钟细分） */}
                        <div className="flex items-center bg-gray-100/90 dark:bg-base-200/90 border border-gray-200/80 dark:border-base-300/80 rounded-xl p-0.5 shadow-xs">
                            <button
                                onClick={() => switchTimeRange('minute')}
                                aria-pressed={timeRange === 'minute'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1 ${
                                    timeRange === 'minute'
                                        ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                                title={t('token_stats.minute_tip', '按分钟粒度查看近 1 小时 / 24 小时')}
                            >
                                <Zap className="w-3.5 h-3.5 text-amber-500" />
                                <span>{t('token_stats.minute', '分钟')}</span>
                            </button>

                            {/* 分钟选中时直接内联无缝嵌入 1h/24h 细分子切项 */}
                            {timeRange === 'minute' && (
                                <div className="flex items-center mx-0.5 bg-gray-200/80 dark:bg-base-300 rounded-md p-0.5 animate-in fade-in duration-150">
                                    <button
                                        onClick={() => switchMinuteSpan('1h')}
                                        aria-pressed={minuteSpan === '1h'}
                                        className={`px-1.5 py-0.5 rounded text-[11px] font-mono font-medium transition-all ${
                                            minuteSpan === '1h'
                                                ? 'bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-xs font-bold'
                                                : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white'
                                        }`}
                                        title={t('token_stats.minute_1h', '1小时 (1m)')}
                                    >
                                        1h
                                    </button>
                                    <button
                                        onClick={() => switchMinuteSpan('24h')}
                                        aria-pressed={minuteSpan === '24h'}
                                        className={`px-1.5 py-0.5 rounded text-[11px] font-mono font-medium transition-all ${
                                            minuteSpan === '24h'
                                                ? 'bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-xs font-bold'
                                                : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white'
                                        }`}
                                        title={t('token_stats.minute_24h', '24小时 (5m)')}
                                    >
                                        24h
                                    </button>
                                </div>
                            )}

                            <button
                                onClick={() => switchTimeRange('daily')}
                                aria-pressed={timeRange === 'daily'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1 ${
                                    timeRange === 'daily'
                                        ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                                title={t('token_stats.daily_tip', '今日 00:00 至今 (按小时聚合)')}
                            >
                                <Calendar className="w-3.5 h-3.5 text-emerald-500" />
                                <span>{t('token_stats.daily', '今日')}</span>
                            </button>
                            <button
                                onClick={() => switchTimeRange('hourly')}
                                aria-pressed={timeRange === 'hourly'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1 ${
                                    timeRange === 'hourly'
                                        ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                                title={t('token_stats.hourly_tip', '近 24 小时滚动统计 (按小时聚合)')}
                            >
                                <Clock className="w-3.5 h-3.5 text-blue-500" />
                                <span>{t('token_stats.hourly', '24小时')}</span>
                            </button>
                            <button
                                onClick={() => switchTimeRange('weekly')}
                                aria-pressed={timeRange === 'weekly'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1 ${
                                    timeRange === 'weekly'
                                        ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                                title={t('token_stats.weekly_tip', '近 7 天含今日 (按日聚合)')}
                            >
                                <CalendarDays className="w-3.5 h-3.5 text-purple-500" />
                                <span>{t('token_stats.weekly', '近7天')}</span>
                            </button>
                            <button
                                onClick={() => switchTimeRange('all')}
                                aria-pressed={timeRange === 'all'}
                                className={`px-2.5 py-1.5 rounded-lg text-xs font-medium transition-all flex items-center gap-1 ${
                                    timeRange === 'all'
                                        ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm font-semibold'
                                        : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                }`}
                                title={t('token_stats.all_time_tip', '全部历史记录 (按日聚合)')}
                            >
                                <History className="w-3.5 h-3.5 text-cyan-500" />
                                <span>{t('token_stats.all_time', '全部历史')}</span>
                            </button>
                        </div>

                        {/* 单价配置与刷新操作组 */}
                        <div className="flex items-center gap-1 bg-gray-100/90 dark:bg-base-200/90 border border-gray-200/80 dark:border-base-300/80 rounded-xl p-0.5 shadow-xs">
                            <button
                                onClick={() => setShowPricingModal(true)}
                                title={t('token_stats.custom_pricing', '自定义单价')}
                                aria-label={t('token_stats.custom_pricing', 'Custom Pricing')}
                                className="p-1.5 rounded-lg text-gray-600 dark:text-gray-300 hover:text-gray-900 dark:hover:text-white hover:bg-white dark:hover:bg-base-100 transition-all shadow-none hover:shadow-xs"
                            >
                                <Settings2 className="w-4 h-4" />
                            </button>
                            <button
                                onClick={fetchData}
                                disabled={loading}
                                title={t('common.refresh', '刷新数据')}
                                aria-label={t('common.refresh', 'Refresh data')}
                                className="p-1.5 rounded-lg bg-blue-600 hover:bg-blue-500 text-white transition-all disabled:opacity-50 shadow-xs"
                            >
                                <RefreshCw className={`w-4 h-4 ${loading ? 'animate-spin' : ''}`} />
                            </button>
                        </div>
                    </div>
                </div>

                {/* ==================== 0. 赛博大盘模式 (Cyber Cockpit View) ==================== */}
                {dashboardMode === 'cockpit' && (
                    <div className="flex-1 min-h-0 overflow-hidden">
                        <CyberCockpitView
                            summary={summary}
                            hourlyData={hourlyTrendData}
                            timelineData={classicChartData}
                            modelShareItems={modelShareItems}
                            accountData={accountData}
                            timeRange={timeRange}
                            minuteSpan={minuteSpan}
                            rankingQuery={rankingQuery}
                            totalEstimatedCost={totalEstimatedCost}
                            cacheMetrics={cacheMetrics}
                            formatNumber={formatNumber}
                            formatCurrency={formatCurrency}
                            setShowPricingModal={setShowPricingModal}
                        />
                    </div>
                )}

                {/* ==================== 1. 深度洞察看板 (Apple Bento View) ==================== */}
                {dashboardMode === 'insights' && (
                    <AppleBentoView
                        summary={summary}
                        dailyData={heatmapData}
                        hourlyData={hourlyTrendData}
                        timelineData={classicChartData}
                        modelShareItems={modelShareItems}
                        accountData={accountData}
                        displayModelTrendData={displayModelTrendData}
                        displayAccountTrendData={displayAccountTrendData}
                        allModels={allModels}
                        allAccounts={allAccounts}
                        viewMode={viewMode}
                        metricType={metricType}
                        chartType={chartType}
                        timeRange={timeRange}
                        totalEstimatedCost={totalEstimatedCost}
                        cacheMetrics={cacheMetrics}
                        formatNumber={formatNumber}
                        formatCurrency={formatCurrency}
                        switchChartType={switchChartType}
                        switchMetricType={switchMetricType}
                        switchViewMode={switchViewMode}
                        setShowPricingModal={setShowPricingModal}
                        customTooltip={CustomTrendTooltip}
                    />
                )}

                {/* ==================== 3. 经典看板模式 (Classic View) ==================== */}
                {dashboardMode === 'classic' && (
                    <>
                        {/* 经典独立指标卡片 */}
                        {summary && (
                            <div className="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-7 gap-3">
                                {/* 总 Token */}
                                <div className="bg-white dark:bg-base-100 rounded-2xl p-3.5 shadow-sm border border-gray-200/80 dark:border-base-200 flex flex-col justify-between">
                                    <div className="flex items-center gap-2 text-gray-500 dark:text-gray-400 text-xs mb-2">
                                        <div className="p-1.5 rounded-lg bg-gray-100 dark:bg-base-200">
                                            <Zap className="w-3.5 h-3.5 text-gray-600 dark:text-gray-300" />
                                        </div>
                                        <span>{t('token_stats.total_tokens', '总 Token')}</span>
                                    </div>
                                    <div className="text-xl font-bold font-mono tracking-tight text-gray-900 dark:text-base-content">
                                        {formatNumber(summary.total_tokens)}
                                    </div>
                                </div>

                                {/* 输入 Token */}
                                <div className="bg-white dark:bg-base-100 rounded-2xl p-3.5 shadow-sm border border-gray-200/80 dark:border-base-200 flex flex-col justify-between">
                                    <div className="flex items-center gap-2 text-blue-600 dark:text-blue-400 text-xs mb-2">
                                        <div className="p-1.5 rounded-lg bg-blue-50 dark:bg-blue-500/10">
                                            <TrendingUp className="w-3.5 h-3.5 text-blue-600 dark:text-blue-400" />
                                        </div>
                                        <span>{t('token_stats.input_tokens', '输入 Token')}</span>
                                    </div>
                                    <div className="text-xl font-bold font-mono tracking-tight text-blue-600 dark:text-blue-400">
                                        {formatNumber(summary.total_input_tokens)}
                                    </div>
                                </div>

                                {/* 输出 Token */}
                                <div className="bg-white dark:bg-base-100 rounded-2xl p-3.5 shadow-sm border border-gray-200/80 dark:border-base-200 flex flex-col justify-between">
                                    <div className="flex items-center gap-2 text-purple-600 dark:text-purple-400 text-xs mb-2">
                                        <div className="p-1.5 rounded-lg bg-purple-50 dark:bg-purple-500/10">
                                            <TrendingUp className="w-3.5 h-3.5 rotate-180 text-purple-600 dark:text-purple-400" />
                                        </div>
                                        <span>{t('token_stats.output_tokens', '输出 Token')}</span>
                                    </div>
                                    <div className="text-xl font-bold font-mono tracking-tight text-purple-600 dark:text-purple-400">
                                        {formatNumber(summary.total_output_tokens)}
                                    </div>
                                </div>

                                {/* 缓存命中 */}
                                <div className="bg-white dark:bg-base-100 rounded-2xl p-3.5 shadow-sm border border-gray-200/80 dark:border-base-200 flex flex-col justify-between">
                                    <div className="flex items-center gap-2 text-sky-600 dark:text-sky-400 text-xs mb-2">
                                        <div className="p-1.5 rounded-lg bg-sky-50 dark:bg-sky-500/10">
                                            <Database className="w-3.5 h-3.5 text-sky-600 dark:text-sky-400" />
                                        </div>
                                        <span>{t('token_stats.cached_token', '缓存命中')}</span>
                                    </div>
                                    <div className="text-xl font-bold font-mono tracking-tight text-sky-600 dark:text-sky-400">
                                        {formatNumber(summary.total_cached_tokens)}
                                    </div>
                                </div>

                                {/* 平均首字延迟 */}
                                <div className="bg-white dark:bg-base-100 rounded-2xl p-3.5 shadow-sm border border-gray-200/80 dark:border-base-200 flex flex-col justify-between">
                                    <div className="flex items-center gap-2 text-teal-600 dark:text-teal-400 text-xs mb-2">
                                        <div className="p-1.5 rounded-lg bg-teal-50 dark:bg-teal-500/10">
                                            <Clock className="w-3.5 h-3.5 text-teal-600 dark:text-teal-400" />
                                        </div>
                                        <span title={t('token_stats.avg_ttft_tip', '全局平均首字延迟')}>{t('token_stats.avg_ttft', '首字延迟')}</span>
                                    </div>
                                    <div className="text-xl font-bold font-mono tracking-tight text-teal-600 dark:text-teal-400">
                                        {summary.avg_ttft_ms && summary.avg_ttft_ms > 0
                                            ? summary.avg_ttft_ms < 1000
                                                ? `${summary.avg_ttft_ms.toFixed(0)} ms`
                                                : `${(summary.avg_ttft_ms / 1000).toFixed(2)} s`
                                            : '-'}
                                    </div>
                                </div>

                                {/* 活跃账号 */}
                                <div className="bg-white dark:bg-base-100 rounded-2xl p-3.5 shadow-sm border border-gray-200/80 dark:border-base-200 flex flex-col justify-between">
                                    <div className="flex items-center gap-2 text-emerald-600 dark:text-emerald-400 text-xs mb-2">
                                        <div className="p-1.5 rounded-lg bg-emerald-50 dark:bg-emerald-500/10">
                                            <Users className="w-3.5 h-3.5 text-emerald-600 dark:text-emerald-400" />
                                        </div>
                                        <span>{t('token_stats.accounts_used', '活跃账号')}</span>
                                    </div>
                                    <div className="text-xl font-bold font-mono tracking-tight text-emerald-600 dark:text-emerald-400">
                                        {summary.unique_accounts}
                                    </div>
                                </div>

                                {/* 使用模型 */}
                                <div className="bg-white dark:bg-base-100 rounded-2xl p-3.5 shadow-sm border border-gray-200/80 dark:border-base-200 flex flex-col justify-between">
                                    <div className="flex items-center gap-2 text-amber-600 dark:text-amber-400 text-xs mb-2">
                                        <div className="p-1.5 rounded-lg bg-amber-50 dark:bg-amber-500/10">
                                            <Cpu className="w-3.5 h-3.5 text-amber-600 dark:text-amber-400" />
                                        </div>
                                        <span>{t('token_stats.models_used', '使用模型')}</span>
                                    </div>
                                    <div className="text-xl font-bold font-mono tracking-tight text-amber-600 dark:text-amber-400">
                                        {modelFamilyGroups.length}
                                        {modelData.length > modelFamilyGroups.length && (
                                            <span className="text-xs font-normal text-gray-400 dark:text-gray-500 ml-1.5" title={`${modelData.length} 个细分档位`}>
                                                ({modelData.length})
                                            </span>
                                        )}
                                    </div>
                                </div>
                            </div>
                        )}

                        {/* 全宽趋势图 (Full-Width Trend Chart) */}
                        <div className="bg-white dark:bg-base-100 rounded-2xl p-4 sm:p-5 border border-gray-200/80 dark:border-base-200 shadow-sm flex flex-col justify-between">
                            <div className="flex flex-wrap items-center justify-between gap-2 mb-3">
                                <div className="flex items-center gap-2">
                                    {chartType === 'bar' ? (
                                        <BarChart3 className="w-4 h-4 text-blue-500 dark:text-blue-400 opacity-90" />
                                    ) : (
                                        <TrendingUp className="w-4 h-4 text-blue-500 dark:text-blue-400 opacity-90" />
                                    )}
                                    <span className="text-[13px] font-semibold text-gray-900 dark:text-base-content tracking-wide">
                                        {viewMode === 'model'
                                            ? metricType === 'cost'
                                                ? t('token_stats.model_cost_trend', '分模型金额趋势')
                                                : t('token_stats.model_trend', '使用趋势 (按模型)')
                                            : metricType === 'cost'
                                                ? t('token_stats.account_cost_trend', '分账号金额趋势')
                                                : t('token_stats.account_trend', '使用趋势 (按账号)')}
                                    </span>
                                </div>

                                <div className="flex flex-wrap items-center gap-2">
                                    {/* 柱状 / 面积 切换 */}
                                    <div className="flex bg-gray-100 dark:bg-base-200 border border-gray-200 dark:border-base-300 rounded-xl p-0.5">
                                        <button
                                            onClick={() => switchChartType('bar')}
                                            aria-pressed={chartType === 'bar'}
                                            className={`px-2 py-1 text-xs font-medium rounded-lg transition-all flex items-center gap-1 ${chartType === 'bar'
                                                    ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm'
                                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                                }`}
                                        >
                                            <BarChart3 className="w-3.5 h-3.5" />
                                            <span>{t('token_stats.chart_type_bar', '柱状')}</span>
                                        </button>
                                        <button
                                            onClick={() => switchChartType('area')}
                                            aria-pressed={chartType === 'area'}
                                            className={`px-2 py-1 text-xs font-medium rounded-lg transition-all flex items-center gap-1 ${chartType === 'area'
                                                    ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm'
                                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                                }`}
                                        >
                                            <TrendingUp className="w-3.5 h-3.5" />
                                            <span>{t('token_stats.chart_type_area', '面积')}</span>
                                        </button>
                                    </div>

                                    {/* Token / 金额 维度切换 */}
                                    <div className="flex bg-gray-100 dark:bg-base-200 border border-gray-200 dark:border-base-300 rounded-xl p-0.5">
                                        <button
                                            onClick={() => switchMetricType('tokens')}
                                            aria-pressed={metricType === 'tokens'}
                                            className={`px-2 py-1 text-xs font-medium rounded-lg transition-all flex items-center gap-1 ${metricType === 'tokens'
                                                    ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm'
                                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                                }`}
                                        >
                                            <Zap className="w-3.5 h-3.5" />
                                            <span>{t('token_stats.metric_tokens', 'Token')}</span>
                                        </button>
                                        <button
                                            onClick={() => switchMetricType('cost')}
                                            aria-pressed={metricType === 'cost'}
                                            className={`px-2 py-1 text-xs font-medium rounded-lg transition-all flex items-center gap-1 ${metricType === 'cost'
                                                    ? 'bg-white dark:bg-base-100 text-emerald-600 dark:text-emerald-400 shadow-sm font-semibold'
                                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                                }`}
                                        >
                                            <DollarSign className="w-3.5 h-3.5" />
                                            <span>{t('token_stats.metric_cost', '金额')}</span>
                                        </button>
                                    </div>

                                    {/* 模型 / 账号 维度切换 */}
                                    <div className="flex bg-gray-100 dark:bg-base-200 border border-gray-200 dark:border-base-300 rounded-xl p-0.5">
                                        <button
                                            onClick={() => switchViewMode('model')}
                                            aria-pressed={viewMode === 'model'}
                                            className={`px-2.5 py-1 text-xs font-medium rounded-lg transition-all ${viewMode === 'model'
                                                    ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm'
                                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                                }`}
                                        >
                                            {t('token_stats.by_model', '按模型')}
                                        </button>
                                        <button
                                            onClick={() => switchViewMode('account')}
                                            aria-pressed={viewMode === 'account'}
                                            className={`px-2.5 py-1 text-xs font-medium rounded-lg transition-all ${viewMode === 'account'
                                                    ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-sm'
                                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content'
                                                }`}
                                        >
                                            {t('token_stats.by_account_view', '按账号')}
                                        </button>
                                    </div>
                                </div>
                            </div>

                            <div className="h-64" ref={trendChartContainerRef}>
                                {modelTrendData.length > 0 && allModels.length > 0 ? (
                                    <ResponsiveContainer width="100%" height="100%">
                                        {chartType === 'bar' ? (
                                            <BarChart
                                                data={viewMode === 'model' ? displayModelTrendData : displayAccountTrendData}
                                                onMouseMove={handleTrendChartMouseMove}
                                                onMouseLeave={() => setTooltipPosition(undefined)}
                                            >
                                                <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="rgba(150, 150, 150, 0.15)" />
                                                <XAxis
                                                    dataKey="period"
                                                    tick={{ fontSize: 10, fill: '#888888', fontFamily: 'monospace' }}
                                                    tickFormatter={formatPeriodAxisTick}
                                                    axisLine={false}
                                                    tickLine={false}
                                                    dy={5}
                                                />
                                                <YAxis
                                                    tick={{ fontSize: 10, fill: '#888888', fontFamily: 'monospace' }}
                                                    tickFormatter={(val) => (metricType === 'cost' ? formatCurrency(val) : formatNumber(val))}
                                                    axisLine={false}
                                                    tickLine={false}
                                                />
                                                <Tooltip
                                                    content={<CustomTrendTooltip />}
                                                    cursor={{ fill: 'rgba(150, 150, 150, 0.08)' }}
                                                    allowEscapeViewBox={{ x: true, y: true }}
                                                    position={tooltipPosition}
                                                />
                                                {displayModelKeysOrAccounts(viewMode, allModels, allAccounts).map((item, index) => {
                                                    const items = displayModelKeysOrAccounts(viewMode, allModels, allAccounts);
                                                    const isTop = index === items.length - 1;
                                                    return (
                                                        <Bar
                                                            key={item}
                                                            dataKey={item}
                                                            stackId="stack"
                                                            fill={TOP_COLORS[index % TOP_COLORS.length]}
                                                            radius={isTop ? [3, 3, 0, 0] : [0, 0, 0, 0]}
                                                            maxBarSize={30}
                                                            isAnimationActive={false}
                                                        />
                                                    );
                                                })}
                                            </BarChart>
                                        ) : (
                                            <AreaChart
                                                data={viewMode === 'model' ? displayModelTrendData : displayAccountTrendData}
                                                onMouseMove={handleTrendChartMouseMove}
                                                onMouseLeave={() => setTooltipPosition(undefined)}
                                            >
                                                <defs>
                                                    {displayModelKeysOrAccounts(viewMode, allModels, allAccounts).map((item, idx) => (
                                                        <linearGradient key={`grad-classic-${item}`} id={`color-classic-${idx}`} x1="0" y1="0" x2="0" y2="1">
                                                            <stop offset="5%" stopColor={TOP_COLORS[idx % TOP_COLORS.length]} stopOpacity={0.4} />
                                                            <stop offset="95%" stopColor={TOP_COLORS[idx % TOP_COLORS.length]} stopOpacity={0.0} />
                                                        </linearGradient>
                                                    ))}
                                                </defs>
                                                <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="rgba(150, 150, 150, 0.15)" />
                                                <XAxis
                                                    dataKey="period"
                                                    tick={{ fontSize: 10, fill: '#888888', fontFamily: 'monospace' }}
                                                    tickFormatter={formatPeriodAxisTick}
                                                    axisLine={false}
                                                    tickLine={false}
                                                    dy={5}
                                                />
                                                <YAxis
                                                    tick={{ fontSize: 10, fill: '#888888', fontFamily: 'monospace' }}
                                                    tickFormatter={(val) => (metricType === 'cost' ? formatCurrency(val) : formatNumber(val))}
                                                    axisLine={false}
                                                    tickLine={false}
                                                />
                                                <Tooltip
                                                    content={<CustomTrendTooltip />}
                                                    cursor={{ stroke: 'rgba(150, 150, 150, 0.3)', strokeWidth: 1, strokeDasharray: '4 4' }}
                                                    allowEscapeViewBox={{ x: true, y: true }}
                                                    position={tooltipPosition}
                                                />
                                                {displayModelKeysOrAccounts(viewMode, allModels, allAccounts).map((item, index) => (
                                                    <Area
                                                        key={item}
                                                        type="monotone"
                                                        dataKey={item}
                                                        stackId="1"
                                                        stroke={TOP_COLORS[index % TOP_COLORS.length]}
                                                        strokeWidth={1.5}
                                                        fill={`url(#color-classic-${index})`}
                                                        isAnimationActive={false}
                                                    />
                                                ))}
                                            </AreaChart>
                                        )}
                                    </ResponsiveContainer>
                                ) : (
                                    <div className="h-full flex items-center justify-center text-gray-400 dark:text-white/30 text-xs">
                                        {loading ? t('common.loading', '加载中...') : t('token_stats.no_data', '暂无数据')}
                                    </div>
                                )}
                            </div>

                            <div className="flex items-center flex-wrap gap-3 pt-3 border-t border-gray-100 dark:border-white/[0.06] text-[11px] font-mono">
                                {displayModelKeysOrAccounts(viewMode, allModels, allAccounts).map((item, index) => (
                                    <div key={item} className="flex items-center gap-1.5 text-gray-600 dark:text-white/60">
                                        <div
                                            className="w-2 h-2 rounded-full"
                                            style={{ backgroundColor: TOP_COLORS[index % TOP_COLORS.length] }}
                                        />
                                        <span className="truncate max-w-[120px]">
                                            {viewMode === 'model' ? item : item.split('@')[0]}
                                        </span>
                                    </div>
                                ))}
                            </div>
                        </div>

                        {/* 经典双栏：左侧 2/3 为 Token 使用趋势堆叠柱状图，右侧 1/3 为分账号统计环形饼图 */}
                        <div className="grid grid-cols-1 lg:grid-cols-3 gap-4">
                            {/* 堆叠柱状图 (Stacked Token Usage Trend Chart) */}
                            <div className="lg:col-span-2 bg-white dark:bg-base-100 rounded-2xl p-4 sm:p-5 border border-gray-200/80 dark:border-base-200 shadow-sm flex flex-col justify-between">
                                <h2 className="text-[13px] font-semibold text-gray-900 dark:text-base-content mb-3 flex items-center gap-2">
                                    <BarChart3 className="w-4 h-4 text-blue-500" />
                                    {t('token_stats.usage_trend', 'Token 使用趋势')}
                                </h2>
                                <div className="h-56">
                                    {classicChartData.length > 0 ? (
                                        <ResponsiveContainer width="100%" height="100%">
                                            <BarChart data={classicChartData}>
                                                <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="rgba(150, 150, 150, 0.15)" />
                                                <XAxis
                                                    dataKey="period"
                                                    tick={{ fontSize: 10, fill: '#888888', fontFamily: 'monospace' }}
                                                    tickFormatter={formatPeriodAxisTick}
                                                    axisLine={false}
                                                    tickLine={false}
                                                    dy={5}
                                                />
                                                <YAxis
                                                    tick={{ fontSize: 10, fill: '#888888', fontFamily: 'monospace' }}
                                                    tickFormatter={(val) => formatNumber(val)}
                                                    axisLine={false}
                                                    tickLine={false}
                                                />
                                                <Tooltip
                                                    content={<UsageTrendTooltip />}
                                                    cursor={{ fill: 'rgba(150, 150, 150, 0.08)' }}
                                                    allowEscapeViewBox={{ x: true, y: true }}
                                                />
                                                <Bar
                                                    dataKey="total_cached_tokens"
                                                    name={t('token_stats.cached_token', '缓存命中')}
                                                    stackId="input"
                                                    fill="#7dd3fc"
                                                    radius={[0, 0, 3, 3]}
                                                    maxBarSize={36}
                                                />
                                                <Bar
                                                    dataKey="uncached_input_tokens"
                                                    name={t('token_stats.input', '输入')}
                                                    stackId="input"
                                                    fill="#3b82f6"
                                                    radius={[3, 3, 0, 0]}
                                                    maxBarSize={36}
                                                />
                                                <Bar
                                                    dataKey="total_output_tokens"
                                                    name={t('token_stats.output', '输出')}
                                                    fill="#a855f7"
                                                    radius={[3, 3, 0, 0]}
                                                    maxBarSize={36}
                                                />
                                            </BarChart>
                                        </ResponsiveContainer>
                                    ) : (
                                        <div className="h-full flex items-center justify-center text-gray-400 dark:text-gray-500 text-xs">
                                            {loading ? t('common.loading', '加载中...') : t('token_stats.no_data', '暂无数据')}
                                        </div>
                                    )}
                                </div>
                            </div>

                            {/* 分账号统计饼图 (Account Distribution Pie Chart) */}
                            <div className="bg-white dark:bg-base-100 rounded-2xl p-4 sm:p-5 border border-gray-200/80 dark:border-base-200 shadow-sm flex flex-col justify-between">
                                <h2 className="text-[13px] font-semibold text-gray-900 dark:text-base-content mb-2 flex items-center gap-2">
                                    <Users className="w-4 h-4 text-emerald-500" />
                                    {t('token_stats.by_account', '分账号统计')}
                                </h2>
                                <div className="h-40" ref={pieChartContainerRef}>
                                    {pieData.length > 0 ? (
                                        <ResponsiveContainer width="100%" height="100%">
                                            <PieChart
                                                onMouseMove={handlePieChartMouseMove}
                                                onMouseLeave={() => setPieTooltipPosition(undefined)}
                                            >
                                                <Pie
                                                    data={pieData}
                                                    cx="50%"
                                                    cy="50%"
                                                    innerRadius={36}
                                                    outerRadius={62}
                                                    paddingAngle={2}
                                                    dataKey="value"
                                                >
                                                    {pieData.map((entry, index) => (
                                                        <Cell key={`cell-${index}`} fill={entry.color} />
                                                    ))}
                                                </Pie>
                                                <Tooltip
                                                    content={<CustomPieTooltip />}
                                                    allowEscapeViewBox={{ x: true, y: true }}
                                                    position={pieTooltipPosition}
                                                />
                                            </PieChart>
                                        </ResponsiveContainer>
                                    ) : (
                                        <div className="h-full flex items-center justify-center text-gray-400 dark:text-gray-500 text-xs">
                                            {loading ? t('common.loading', '加载中...') : t('token_stats.no_data', '暂无数据')}
                                        </div>
                                    )}
                                </div>
                                <div className="space-y-1.5 max-h-28 overflow-y-auto pr-1 scrollbar-thin scrollbar-thumb-gray-200 dark:scrollbar-thumb-base-300 pt-2 border-t border-gray-100 dark:border-base-200">
                                    {accountData.slice(0, 5).map((account, index) => (
                                        <div key={account.account_email} className="flex items-center justify-between text-xs">
                                            <div className="flex items-center gap-2">
                                                <div
                                                    className="w-2 h-2 rounded-full flex-shrink-0"
                                                    style={{ backgroundColor: PIE_COLORS[index % PIE_COLORS.length] }}
                                                />
                                                <span className="text-gray-600 dark:text-gray-300 truncate max-w-[120px]">
                                                    {account.account_email.split('@')[0]}
                                                </span>
                                            </div>
                                            <span className="font-mono font-medium text-gray-800 dark:text-base-content">
                                                {formatNumber(account.total_tokens)}
                                            </span>
                                        </div>
                                    ))}
                                </div>
                            </div>
                        </div>
                    </>
                )}

                {/* ==================== 底部通用详细统计表格 ==================== */}
                {dashboardMode === 'classic' && viewMode === 'model' && modelFamilyGroups.length > 0 && (
                    <div className="bg-white dark:bg-base-100 rounded-2xl p-4 sm:p-5 border border-gray-200/80 dark:border-base-200 shadow-sm">
                        <div className="flex items-center justify-between mb-4">
                            <div className="flex items-center gap-2">
                                <h2 className="text-[13px] font-semibold text-gray-900 dark:text-base-content flex items-center gap-2">
                                    <Cpu className="w-4 h-4 text-blue-500" />
                                    {t('token_stats.model_details', '分模型详细统计')}
                                    <span className="text-[11px] font-normal px-2 py-0.5 rounded-full bg-gray-100 dark:bg-base-200 text-gray-500 dark:text-gray-400">
                                        {modelPerspective === 'routed'
                                            ? t('token_stats.perspective_routed', '实际路由')
                                            : t('token_stats.perspective_requested', '请求模型')}
                                    </span>
                                </h2>
                                {modelFamilyGroups.some(f => f.variants.length > 1) && (
                                    <button
                                        type="button"
                                        onClick={() => toggleAllFamilies(modelFamilyGroups)}
                                        className="text-[11px] font-medium text-blue-600 dark:text-blue-400 hover:text-blue-700 dark:hover:text-blue-300 px-2 py-0.5 rounded-md hover:bg-blue-50 dark:hover:bg-blue-950/40 transition-colors ml-2"
                                    >
                                        {modelFamilyGroups.some(f => f.variants.length > 1 && expandedFamilies[f.familyId])
                                            ? t('token_stats.collapse_all', '全部折叠')
                                            : t('token_stats.expand_all', '全部展开')}
                                    </button>
                                )}
                            </div>
                            <span className="text-xs text-gray-400 dark:text-gray-400 font-mono">
                                {t('token_stats.pricing_snapshot_note', '按照单价快照核算')}
                            </span>
                        </div>
                        <div className="overflow-x-auto">
                            <table className="w-full text-xs">
                                <thead>
                                    <tr className="border-b border-gray-200 dark:border-base-200 text-gray-400 dark:text-gray-400 uppercase tracking-wider text-[11px]">
                                        <th className="text-left py-2.5 px-3 font-medium">{t('token_stats.model', '模型')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.requests', '请求数')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.input', '输入')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.output', '输出')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.cached_token', '缓存命中')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.total', '合计')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium" title={t('token_stats.avg_ttft_tip', '平均首字响应耗时')}>{t('token_stats.ttft', '首字耗时')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.percentage', '占比')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.model_cost', '估算费用')}</th>
                                    </tr>
                                </thead>
                                <tbody className="divide-y divide-gray-100 dark:divide-base-200">
                                    {modelFamilyGroups.map((fam, index) => {
                                        const percentage = summary && summary.total_tokens > 0 ? ((fam.total_tokens / summary.total_tokens) * 100).toFixed(1) : '0';
                                        const isMultiVariant = fam.variants.length > 1;
                                        const isExpanded = isMultiVariant && !!expandedFamilies[fam.familyId];

                                        return (
                                            <React.Fragment key={fam.familyId}>
                                                {/* 主家族行 */}
                                                <tr
                                                    onClick={() => isMultiVariant && toggleFamily(fam.familyId)}
                                                    className={`transition-colors ${
                                                        isMultiVariant ? 'cursor-pointer hover:bg-gray-50/80 dark:hover:bg-base-200/60' : 'hover:bg-gray-50/50 dark:hover:bg-base-200/40'
                                                    } ${isExpanded ? 'bg-blue-50/20 dark:bg-blue-950/10' : ''}`}
                                                >
                                                    <td className="py-2.5 px-3">
                                                        <div className="flex items-center gap-2 font-mono">
                                                            {isMultiVariant ? (
                                                                <button
                                                                    type="button"
                                                                    aria-label="Toggle tier variants"
                                                                    className="p-0.5 -ml-1 text-gray-400 hover:text-gray-600 dark:text-gray-500 dark:hover:text-gray-300 transition-transform"
                                                                >
                                                                    <ChevronRight
                                                                        className={`w-3.5 h-3.5 transition-transform duration-150 ${isExpanded ? 'rotate-90 text-blue-500' : ''}`}
                                                                    />
                                                                </button>
                                                            ) : (
                                                                <span className="w-3.5 -ml-1" />
                                                            )}
                                                            <div
                                                                className="w-2 h-2 rounded-full flex-shrink-0"
                                                                style={{ backgroundColor: TOP_COLORS[index % TOP_COLORS.length] }}
                                                            />
                                                            <span className="text-gray-900 dark:text-base-content font-semibold truncate max-w-[180px]" title={fam.familyId}>
                                                                {fam.familyId}
                                                            </span>
                                                            {isMultiVariant && (
                                                                <span className="text-[10px] font-sans px-1.5 py-0.5 rounded-full bg-blue-50 dark:bg-blue-950/40 text-blue-600 dark:text-blue-400 border border-blue-200/60 dark:border-blue-800/40 font-medium shrink-0">
                                                                    {t('token_stats.variants_count', '{{count}} 个档位', { count: fam.variants.length })}
                                                                </span>
                                                            )}
                                                        </div>
                                                    </td>
                                                    <td className="py-2.5 px-3 text-right font-mono text-gray-700 dark:text-gray-300 font-medium">
                                                        {fam.request_count.toLocaleString()}
                                                    </td>
                                                    <td className="py-2.5 px-3 text-right font-mono text-blue-600 dark:text-blue-400">
                                                        {formatNumber(fam.total_input_tokens)}
                                                    </td>
                                                    <td className="py-2.5 px-3 text-right font-mono text-purple-600 dark:text-purple-400">
                                                        {formatNumber(fam.total_output_tokens)}
                                                    </td>
                                                    <td className="py-2.5 px-3 text-right font-mono text-sky-600 dark:text-sky-400">
                                                        {formatNumber(fam.total_cached_tokens)}
                                                    </td>
                                                    <td className="py-2.5 px-3 text-right font-mono font-semibold text-gray-900 dark:text-base-content">
                                                        {formatNumber(fam.total_tokens)}
                                                    </td>
                                                    <td className="py-2.5 px-3 text-right font-mono text-teal-600 dark:text-teal-400">
                                                        {fam.avg_ttft_ms && fam.avg_ttft_ms > 0
                                                            ? fam.avg_ttft_ms < 1000
                                                                ? `${fam.avg_ttft_ms.toFixed(0)} ms`
                                                                : `${(fam.avg_ttft_ms / 1000).toFixed(2)} s`
                                                            : '-'}
                                                    </td>
                                                    <td className="py-2.5 px-3 text-right font-mono text-gray-700 dark:text-gray-300 font-medium">
                                                        {percentage}%
                                                    </td>
                                                    <td className="py-2.5 px-3 text-right font-mono font-medium text-emerald-600 dark:text-emerald-400">
                                                        ${fam.cost.toFixed(2)}
                                                    </td>
                                                </tr>

                                                {/* 展开的具体档位子行 */}
                                                {isExpanded && fam.variants.map((variant) => {
                                                    const variantPercentage = summary && summary.total_tokens > 0
                                                        ? ((variant.total_tokens / summary.total_tokens) * 100).toFixed(1)
                                                        : '0';
                                                    return (
                                                        <tr
                                                            key={variant.model}
                                                            className="bg-gray-50/40 dark:bg-base-200/30 hover:bg-gray-100/60 dark:hover:bg-base-200/60 transition-colors border-l-2 border-l-blue-400 dark:border-l-blue-500"
                                                        >
                                                            <td className="py-2 px-3 pl-8">
                                                                <div className="flex items-center gap-2 font-mono">
                                                                    <CornerDownRight className="w-3.5 h-3.5 text-gray-400 dark:text-gray-500 shrink-0" />
                                                                    <span
                                                                        className={`text-[10px] font-sans px-1.5 py-0.5 rounded border font-medium shrink-0 ${getTierBadgeClass(
                                                                            variant.tierLabel
                                                                        )}`}
                                                                    >
                                                                        {variant.tierLabel}
                                                                    </span>
                                                                    <span
                                                                        className="text-gray-600 dark:text-gray-300 text-[11px] truncate max-w-[160px]"
                                                                        title={variant.model}
                                                                    >
                                                                        {variant.model}
                                                                    </span>
                                                                </div>
                                                            </td>
                                                            <td className="py-2 px-3 text-right font-mono text-gray-500 dark:text-gray-400 text-[11px]">
                                                                {variant.request_count.toLocaleString()}
                                                            </td>
                                                            <td className="py-2 px-3 text-right font-mono text-blue-500/80 dark:text-blue-400/80 text-[11px]">
                                                                {formatNumber(variant.total_input_tokens)}
                                                            </td>
                                                            <td className="py-2 px-3 text-right font-mono text-purple-500/80 dark:text-purple-400/80 text-[11px]">
                                                                {formatNumber(variant.total_output_tokens)}
                                                            </td>
                                                            <td className="py-2 px-3 text-right font-mono text-sky-500/80 dark:text-sky-400/80 text-[11px]">
                                                                {formatNumber(variant.total_cached_tokens)}
                                                            </td>
                                                            <td className="py-2 px-3 text-right font-mono text-gray-700 dark:text-gray-300 text-[11px] font-medium">
                                                                {formatNumber(variant.total_tokens)}
                                                            </td>
                                                            <td className="py-2 px-3 text-right font-mono text-teal-600/80 dark:text-teal-400/80 text-[11px]">
                                                                {variant.avg_ttft_ms && variant.avg_ttft_ms > 0
                                                                    ? variant.avg_ttft_ms < 1000
                                                                        ? `${variant.avg_ttft_ms.toFixed(0)} ms`
                                                                        : `${(variant.avg_ttft_ms / 1000).toFixed(2)} s`
                                                                    : '-'}
                                                            </td>
                                                            <td className="py-2 px-3 text-right font-mono text-gray-400 dark:text-gray-500 text-[11px]">
                                                                {variantPercentage}%
                                                            </td>
                                                            <td className="py-2 px-3 text-right font-mono text-emerald-600/90 dark:text-emerald-400/90 text-[11px]">
                                                                ${variant.cost.toFixed(2)}
                                                            </td>
                                                        </tr>
                                                    );
                                                })}
                                            </React.Fragment>
                                        );
                                    })}
                                </tbody>
                            </table>
                        </div>
                    </div>
                )}

                {dashboardMode === 'classic' && viewMode === 'account' && accountData.length > 0 && (
                    <div className="bg-white dark:bg-base-100 rounded-2xl p-4 sm:p-5 border border-gray-200/80 dark:border-base-200 shadow-sm">
                        <div className="flex items-center justify-between mb-4">
                            <h2 className="text-[13px] font-semibold text-gray-900 dark:text-base-content flex items-center gap-2">
                                <Users className="w-4 h-4 text-emerald-500" />
                                {t('token_stats.account_details', '账号详细统计')}
                            </h2>
                        </div>
                        <div className="overflow-x-auto">
                            <table className="w-full text-xs">
                                <thead>
                                    <tr className="border-b border-gray-200 dark:border-base-200 text-gray-400 dark:text-gray-400 uppercase tracking-wider text-[11px]">
                                        <th className="text-left py-2.5 px-3 font-medium">{t('token_stats.account', '账号')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.requests', '请求数')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.input', '输入')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.output', '输出')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.cached_token', '缓存命中')}</th>
                                        <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.total', '合计')}</th>
                                    </tr>
                                </thead>
                                <tbody className="divide-y divide-gray-100 dark:divide-base-200">
                                    {accountData.map((account) => (
                                        <tr key={account.account_email} className="hover:bg-gray-50/70 dark:hover:bg-base-200/50 transition-colors">
                                            <td className="py-2.5 px-3 font-mono text-gray-900 dark:text-base-content truncate max-w-[200px]" title={account.account_email}>
                                                {account.account_email}
                                            </td>
                                            <td className="py-2.5 px-3 text-right font-mono text-gray-500 dark:text-gray-400">
                                                {account.request_count.toLocaleString()}
                                            </td>
                                            <td className="py-2.5 px-3 text-right font-mono text-blue-600 dark:text-blue-400">
                                                {formatNumber(account.total_input_tokens)}
                                            </td>
                                            <td className="py-2.5 px-3 text-right font-mono text-purple-600 dark:text-purple-400">
                                                {formatNumber(account.total_output_tokens)}
                                            </td>
                                            <td className="py-2.5 px-3 text-right font-mono text-sky-600 dark:text-sky-400">
                                                {formatNumber(account.total_cached_tokens)}
                                            </td>
                                            <td className="py-2.5 px-3 text-right font-mono font-semibold text-gray-900 dark:text-base-content">
                                                {formatNumber(account.total_tokens)}
                                            </td>
                                        </tr>
                                    ))}
                                </tbody>
                            </table>
                        </div>
                    </div>
                )}

                {/* 自定义模型价格模态框 */}
                <PricingModal
                    isOpen={showPricingModal}
                    onClose={() => setShowPricingModal(false)}
                    currentPricing={pricing}
                    onSave={(newRules) => {
                        setPricing(newRules);
                        try {
                            localStorage.setItem(PRICING_STORAGE_KEY, JSON.stringify(newRules));
                        } catch (e) { }
                        setShowPricingModal(false);
                    }}
                />
                </>}
            </motion.div>
        </div>
    );
};

function displayModelKeysOrAccounts(viewMode: ViewMode, allModels: string[], allAccounts: string[]): string[] {
    return viewMode === 'model' ? allModels : allAccounts;
}

export default TokenStats;
