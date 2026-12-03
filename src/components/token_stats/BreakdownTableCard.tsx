import React, { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import {
    ChevronDown,
    ChevronRight,
    ChevronsDownUp,
    ChevronsUpDown,
    CornerDownRight,
    Cpu,
    Eye,
    KeyRound,
    Search,
    Users,
    ArrowUpDown,
} from 'lucide-react';
import {
    ModelFamilyTokenStats,
    ModelVariantTokenStats,
    getTierBadgeClass,
} from '../../utils/modelFamily';
import {
    AccountTokenStats,
    DimensionMode,
    UserTokenRankItem,
    formatCompactNumber,
    formatCurrency,
    formatLatency,
} from './tokenStatsCompute';

interface BreakdownTableCardProps {
    dimension: DimensionMode;
    modelFamilies: ModelFamilyTokenStats[];
    accountData: AccountTokenStats[];
    userTokenRankings: UserTokenRankItem[];
    totalTokens: number;
    isRefetching: boolean;
    onInspectUserToken: (item: UserTokenRankItem) => void;
}

type SortKey = 'total' | 'requests' | 'cost' | 'cache';
type SortDir = 'desc' | 'asc';

export const BreakdownTableCard: React.FC<BreakdownTableCardProps> = ({
    dimension,
    modelFamilies,
    accountData,
    userTokenRankings,
    totalTokens,
    isRefetching,
    onInspectUserToken,
}) => {
    const { t } = useTranslation();
    const [search, setSearch] = useState('');
    const [sortKey, setSortKey] = useState<SortKey>('total');
    const [sortDir, setSortDir] = useState<SortDir>('desc');
    const [expandedFamilies, setExpandedFamilies] = useState<Record<string, boolean>>({});

    const toggleSort = (key: SortKey) => {
        if (sortKey === key) {
            setSortDir((d) => (d === 'desc' ? 'asc' : 'desc'));
        } else {
            setSortKey(key);
            setSortDir('desc');
        }
    };

    const toggleFamily = (familyId: string) => {
        setExpandedFamilies((prev) => ({
            ...prev,
            [familyId]: !prev[familyId],
        }));
    };

    const anyExpandable = useMemo(
        () => modelFamilies.some((f) => f.variants.length > 1),
        [modelFamilies]
    );
    const anyExpanded = useMemo(
        () => modelFamilies.some((f) => f.variants.length > 1 && expandedFamilies[f.familyId]),
        [modelFamilies, expandedFamilies]
    );

    const toggleAllFamilies = () => {
        if (anyExpanded) {
            setExpandedFamilies({});
            return;
        }
        const next: Record<string, boolean> = {};
        for (const fam of modelFamilies) {
            if (fam.variants.length > 1) {
                next[fam.familyId] = true;
            }
        }
        setExpandedFamilies(next);
    };

    const localizeTierLabel = (variant: ModelVariantTokenStats): string => {
        if (variant.isBase) {
            return t('token_stats.default_tier', '默认');
        }
        return variant.tierLabel;
    };

    const normalizedQuery = search.trim().toLowerCase();

    const filteredModels = useMemo(() => {
        const list = normalizedQuery
            ? modelFamilies.filter(
                (f) =>
                    f.familyId.toLowerCase().includes(normalizedQuery) ||
                    f.variants.some((v) => v.model.toLowerCase().includes(normalizedQuery))
            )
            : modelFamilies.slice();

        list.sort((a, b) => {
            const mul = sortDir === 'desc' ? -1 : 1;
            if (sortKey === 'requests') return (a.request_count - b.request_count) * mul;
            if (sortKey === 'cost') return (a.cost - b.cost) * mul;
            if (sortKey === 'cache') {
                const ra = a.total_input_tokens > 0 ? a.total_cached_tokens / a.total_input_tokens : 0;
                const rb = b.total_input_tokens > 0 ? b.total_cached_tokens / b.total_input_tokens : 0;
                return (ra - rb) * mul;
            }
            return (a.total_tokens - b.total_tokens) * mul;
        });
        return list;
    }, [modelFamilies, normalizedQuery, sortKey, sortDir]);

    const filteredAccounts = useMemo(() => {
        const list = normalizedQuery
            ? accountData.filter((a) => a.account_email.toLowerCase().includes(normalizedQuery))
            : accountData.slice();

        list.sort((a, b) => {
            const mul = sortDir === 'desc' ? -1 : 1;
            if (sortKey === 'requests') return (a.request_count - b.request_count) * mul;
            if (sortKey === 'cache') {
                const ra = a.total_input_tokens > 0 ? a.total_cached_tokens / a.total_input_tokens : 0;
                const rb = b.total_input_tokens > 0 ? b.total_cached_tokens / b.total_input_tokens : 0;
                return (ra - rb) * mul;
            }
            return (a.total_tokens - b.total_tokens) * mul;
        });
        return list;
    }, [accountData, normalizedQuery, sortKey, sortDir]);

    const filteredUserTokens = useMemo(() => {
        const list = normalizedQuery
            ? userTokenRankings.filter(
                (u) =>
                    u.username.toLowerCase().includes(normalizedQuery) ||
                    u.token.toLowerCase().includes(normalizedQuery)
            )
            : userTokenRankings.slice();

        list.sort((a, b) => {
            const mul = sortDir === 'desc' ? -1 : 1;
            if (sortKey === 'requests') return (a.requests - b.requests) * mul;
            return (a.total_tokens - b.total_tokens) * mul;
        });
        return list;
    }, [userTokenRankings, normalizedQuery, sortKey, sortDir]);

    const totalAccountTokens = useMemo(
        () => accountData.reduce((s, a) => s + a.total_tokens, 0),
        [accountData]
    );

    const heading = dimension === 'model'
        ? { icon: Cpu, title: t('token_stats.model_details', '模型消耗明细') }
        : dimension === 'account'
            ? { icon: Users, title: t('token_stats.account_details', '账号消耗明细') }
            : { icon: KeyRound, title: t('token_stats.user_token_details', 'User Token 明细') };

    const HeadingIcon = heading.icon;

    const SortHeader: React.FC<{ label: string; col: SortKey; alignRight?: boolean }> = ({
        label,
        col,
        alignRight = true,
    }) => (
        <button
            type="button"
            onClick={() => toggleSort(col)}
            className={`inline-flex items-center gap-1 font-medium hover:text-gray-900 dark:hover:text-gray-100 transition-colors ${
                alignRight ? 'justify-end' : ''
            } ${sortKey === col ? 'text-gray-900 dark:text-gray-100 font-semibold' : ''}`}
        >
            <span>{label}</span>
            <ArrowUpDown className="w-3 h-3 opacity-70" />
        </button>
    );

    return (
        <div className={`bg-white dark:bg-base-200 rounded-2xl p-4 sm:p-5 border border-black/10 dark:border-white/10 shadow-xs transition-opacity duration-200 ${isRefetching ? 'opacity-65' : 'opacity-100'}`}>
            {/* Header + Search + Expand All */}
            <div className="flex flex-wrap items-center justify-between gap-3 mb-4">
                <div className="flex items-center gap-2">
                    <HeadingIcon className="w-4 h-4 text-gray-500 dark:text-gray-400" />
                    <h2 className="text-sm font-semibold text-gray-900 dark:text-gray-100">
                        {heading.title}
                    </h2>
                </div>

                <div className="flex flex-wrap items-center gap-2">
                    <div className="relative">
                        <Search className="w-3.5 h-3.5 absolute left-2.5 top-1/2 -translate-y-1/2 text-gray-400 pointer-events-none" />
                        <input
                            type="text"
                            value={search}
                            onChange={(e) => setSearch(e.target.value)}
                            placeholder={t('token_stats.search_placeholder', '筛选名称...')}
                            className="pl-8 pr-3 py-1.5 text-xs rounded-lg bg-gray-100 dark:bg-base-300 border border-black/5 dark:border-white/10 text-gray-800 dark:text-gray-200 placeholder-gray-400 focus:outline-none focus:ring-2 focus:ring-blue-500/40 w-44 sm:w-56"
                        />
                    </div>

                    {dimension === 'model' && anyExpandable && (
                        <button
                            type="button"
                            onClick={toggleAllFamilies}
                            className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-xs font-medium bg-gray-100 dark:bg-base-300 text-gray-700 dark:text-gray-300 border border-black/5 dark:border-white/10 hover:text-gray-900 dark:hover:text-white transition-colors"
                        >
                            {anyExpanded ? (
                                <>
                                    <ChevronsDownUp className="w-3.5 h-3.5" />
                                    <span>{t('token_stats.collapse_all', '全部收起')}</span>
                                </>
                            ) : (
                                <>
                                    <ChevronsUpDown className="w-3.5 h-3.5" />
                                    <span>{t('token_stats.expand_all', '全部展开')}</span>
                                </>
                            )}
                        </button>
                    )}
                </div>
            </div>

            {/* Table Content */}
            <div className="overflow-x-auto">
                {dimension === 'model' && (
                    <table className="w-full text-xs [font-variant-numeric:tabular-nums]">
                        <thead>
                            <tr className="border-b border-black/10 dark:border-white/10 text-gray-500 dark:text-gray-400 text-[11px]">
                                <th className="text-left py-2.5 px-3 font-medium">{t('token_stats.model', '模型')}</th>
                                <th className="text-right py-2.5 px-3"><SortHeader label={t('token_stats.requests', '请求数')} col="requests" /></th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.input', '输入')}</th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.output', '输出')}</th>
                                <th className="text-right py-2.5 px-3"><SortHeader label={t('token_stats.cached_token', '缓存命中')} col="cache" /></th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.reasoning_tokens', '思考')}</th>
                                <th className="text-right py-2.5 px-3"><SortHeader label={t('token_stats.total', '合计')} col="total" /></th>
                                <th className="text-right py-2.5 px-3 font-medium">TTFT</th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.percentage', '占比')}</th>
                                <th className="text-right py-2.5 px-3"><SortHeader label={t('token_stats.metric_cost', '费用')} col="cost" /></th>
                            </tr>
                        </thead>
                        <tbody className="divide-y divide-black/5 dark:divide-white/5">
                            {filteredModels.length === 0 ? (
                                <tr>
                                    <td colSpan={10} className="py-10 text-center text-gray-500 dark:text-gray-400">
                                        {t('token_stats.no_data', '暂无数据')}
                                    </td>
                                </tr>
                            ) : (
                                filteredModels.map((fam) => {
                                    const hasVariants = fam.variants.length > 1;
                                    const isExpanded = !!expandedFamilies[fam.familyId];
                                    const hitRate = fam.total_input_tokens > 0
                                        ? Math.min(100, (fam.total_cached_tokens / fam.total_input_tokens) * 100)
                                        : 0;
                                    const sharePct = totalTokens > 0
                                        ? ((fam.total_tokens / totalTokens) * 100).toFixed(1)
                                        : '0.0';

                                    return (
                                        <React.Fragment key={fam.familyId}>
                                            <tr
                                                onClick={() => hasVariants && toggleFamily(fam.familyId)}
                                                className={`transition-colors ${
                                                    hasVariants
                                                        ? 'cursor-pointer hover:bg-gray-50 dark:hover:bg-white/[0.03]'
                                                        : 'hover:bg-gray-50/70 dark:hover:bg-white/[0.02]'
                                                }`}
                                            >
                                                <td className="py-2.5 px-3">
                                                    <div className="flex items-center gap-2 min-w-[180px]">
                                                        {hasVariants ? (
                                                            isExpanded ? (
                                                                <ChevronDown className="w-3.5 h-3.5 text-gray-400 shrink-0" />
                                                            ) : (
                                                                <ChevronRight className="w-3.5 h-3.5 text-gray-400 shrink-0" />
                                                            )
                                                        ) : (
                                                            <span className="w-3.5 shrink-0" />
                                                        )}
                                                        <span className="font-medium text-gray-900 dark:text-gray-100 truncate max-w-[220px]" title={fam.familyId}>
                                                            {fam.familyId}
                                                        </span>
                                                        {hasVariants && (
                                                            <span className="text-[10px] px-1.5 py-0.5 rounded bg-gray-100 dark:bg-base-300 text-gray-600 dark:text-gray-300 shrink-0">
                                                                {t('token_stats.variants_count', '{{count}} 个档位', { count: fam.variants.length })}
                                                            </span>
                                                        )}
                                                    </div>
                                                </td>
                                                <td className="py-2.5 px-3 text-right text-gray-600 dark:text-gray-300">
                                                    {fam.request_count.toLocaleString()}
                                                </td>
                                                <td className="py-2.5 px-3 text-right text-gray-700 dark:text-gray-300">
                                                    {formatCompactNumber(fam.total_input_tokens)}
                                                </td>
                                                <td className="py-2.5 px-3 text-right text-gray-700 dark:text-gray-300">
                                                    {formatCompactNumber(fam.total_output_tokens)}
                                                </td>
                                                <td className="py-2.5 px-3 text-right text-gray-700 dark:text-gray-300">
                                                    <span>{formatCompactNumber(fam.total_cached_tokens)}</span>
                                                    <span className="ml-1 text-[10px] text-gray-400">({hitRate.toFixed(0)}%)</span>
                                                </td>
                                                <td className="py-2.5 px-3 text-right text-gray-500 dark:text-gray-400">
                                                    {fam.total_reasoning_tokens ? formatCompactNumber(fam.total_reasoning_tokens) : '-'}
                                                </td>
                                                <td className="py-2.5 px-3 text-right font-semibold text-gray-900 dark:text-gray-100">
                                                    {formatCompactNumber(fam.total_tokens)}
                                                </td>
                                                <td className="py-2.5 px-3 text-right text-gray-600 dark:text-gray-300">
                                                    {formatLatency(fam.avg_ttft_ms)}
                                                </td>
                                                <td className="py-2.5 px-3 text-right text-gray-600 dark:text-gray-300">
                                                    {sharePct}%
                                                </td>
                                                <td className="py-2.5 px-3 text-right font-semibold text-gray-900 dark:text-gray-100">
                                                    {formatCurrency(fam.cost)}
                                                </td>
                                            </tr>

                                            {hasVariants && isExpanded && fam.variants.map((variant) => {
                                                const vHitRate = variant.total_input_tokens > 0
                                                    ? Math.min(100, (variant.total_cached_tokens / variant.total_input_tokens) * 100)
                                                    : 0;
                                                const vShare = totalTokens > 0
                                                    ? ((variant.total_tokens / totalTokens) * 100).toFixed(1)
                                                    : '0.0';
                                                return (
                                                    <tr
                                                        key={variant.model}
                                                        className="bg-gray-50/60 dark:bg-white/[0.02] hover:bg-gray-100/70 dark:hover:bg-white/[0.04] transition-colors"
                                                    >
                                                        <td className="py-2 px-3 pl-9">
                                                            <div className="flex items-center gap-2">
                                                                <CornerDownRight className="w-3.5 h-3.5 text-gray-400 shrink-0" />
                                                                <span className={`text-[10px] px-1.5 py-0.5 rounded border font-medium shrink-0 ${getTierBadgeClass(variant.tierLabel)}`}>
                                                                    {localizeTierLabel(variant)}
                                                                </span>
                                                                <span className="text-[11px] text-gray-600 dark:text-gray-300 truncate max-w-[180px]" title={variant.model}>
                                                                    {variant.model}
                                                                </span>
                                                            </div>
                                                        </td>
                                                        <td className="py-2 px-3 text-right text-[11px] text-gray-500 dark:text-gray-400">
                                                            {variant.request_count.toLocaleString()}
                                                        </td>
                                                        <td className="py-2 px-3 text-right text-[11px] text-gray-500 dark:text-gray-400">
                                                            {formatCompactNumber(variant.total_input_tokens)}
                                                        </td>
                                                        <td className="py-2 px-3 text-right text-[11px] text-gray-500 dark:text-gray-400">
                                                            {formatCompactNumber(variant.total_output_tokens)}
                                                        </td>
                                                        <td className="py-2 px-3 text-right text-[11px] text-gray-500 dark:text-gray-400">
                                                            <span>{formatCompactNumber(variant.total_cached_tokens)}</span>
                                                            <span className="ml-1 text-[10px] text-gray-400">({vHitRate.toFixed(0)}%)</span>
                                                        </td>
                                                        <td className="py-2 px-3 text-right text-[11px] text-gray-500 dark:text-gray-400">
                                                            {variant.total_reasoning_tokens ? formatCompactNumber(variant.total_reasoning_tokens) : '-'}
                                                        </td>
                                                        <td className="py-2 px-3 text-right text-[11px] font-medium text-gray-800 dark:text-gray-200">
                                                            {formatCompactNumber(variant.total_tokens)}
                                                        </td>
                                                        <td className="py-2 px-3 text-right text-[11px] text-gray-500 dark:text-gray-400">
                                                            {formatLatency(variant.avg_ttft_ms)}
                                                        </td>
                                                        <td className="py-2 px-3 text-right text-[11px] text-gray-500 dark:text-gray-400">
                                                            {vShare}%
                                                        </td>
                                                        <td className="py-2 px-3 text-right text-[11px] font-medium text-gray-800 dark:text-gray-200">
                                                            {formatCurrency(variant.cost)}
                                                        </td>
                                                    </tr>
                                                );
                                            })}
                                        </React.Fragment>
                                    );
                                })
                            )}
                        </tbody>
                    </table>
                )}

                {dimension === 'account' && (
                    <table className="w-full text-xs [font-variant-numeric:tabular-nums]">
                        <thead>
                            <tr className="border-b border-black/10 dark:border-white/10 text-gray-500 dark:text-gray-400 text-[11px]">
                                <th className="text-left py-2.5 px-3 font-medium">{t('token_stats.account', '账号')}</th>
                                <th className="text-right py-2.5 px-3"><SortHeader label={t('token_stats.requests', '请求数')} col="requests" /></th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.input', '输入')}</th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.output', '输出')}</th>
                                <th className="text-right py-2.5 px-3"><SortHeader label={t('token_stats.cached_token', '缓存命中')} col="cache" /></th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.reasoning_tokens', '思考')}</th>
                                <th className="text-right py-2.5 px-3"><SortHeader label={t('token_stats.total', '合计')} col="total" /></th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.percentage', '占比')}</th>
                            </tr>
                        </thead>
                        <tbody className="divide-y divide-black/5 dark:divide-white/5">
                            {filteredAccounts.length === 0 ? (
                                <tr>
                                    <td colSpan={8} className="py-10 text-center text-gray-500 dark:text-gray-400">
                                        {t('token_stats.no_data', '暂无数据')}
                                    </td>
                                </tr>
                            ) : (
                                filteredAccounts.map((acc) => {
                                    const hitRate = acc.total_input_tokens > 0
                                        ? Math.min(100, (acc.total_cached_tokens / acc.total_input_tokens) * 100)
                                        : 0;
                                    const sharePct = totalAccountTokens > 0
                                        ? ((acc.total_tokens / totalAccountTokens) * 100).toFixed(1)
                                        : '0.0';
                                    return (
                                        <tr key={acc.account_email} className="hover:bg-gray-50/70 dark:hover:bg-white/[0.03] transition-colors">
                                            <td className="py-2.5 px-3 font-medium text-gray-900 dark:text-gray-100 truncate max-w-[240px]" title={acc.account_email}>
                                                {acc.account_email}
                                            </td>
                                            <td className="py-2.5 px-3 text-right text-gray-600 dark:text-gray-300">
                                                {acc.request_count.toLocaleString()}
                                            </td>
                                            <td className="py-2.5 px-3 text-right text-gray-700 dark:text-gray-300">
                                                {formatCompactNumber(acc.total_input_tokens)}
                                            </td>
                                            <td className="py-2.5 px-3 text-right text-gray-700 dark:text-gray-300">
                                                {formatCompactNumber(acc.total_output_tokens)}
                                            </td>
                                            <td className="py-2.5 px-3 text-right text-gray-700 dark:text-gray-300">
                                                <span>{formatCompactNumber(acc.total_cached_tokens)}</span>
                                                <span className="ml-1 text-[10px] text-gray-400">({hitRate.toFixed(0)}%)</span>
                                            </td>
                                            <td className="py-2.5 px-3 text-right text-gray-500 dark:text-gray-400">
                                                {acc.total_reasoning_tokens ? formatCompactNumber(acc.total_reasoning_tokens) : '-'}
                                            </td>
                                            <td className="py-2.5 px-3 text-right font-semibold text-gray-900 dark:text-gray-100">
                                                {formatCompactNumber(acc.total_tokens)}
                                            </td>
                                            <td className="py-2.5 px-3 text-right text-gray-600 dark:text-gray-300">
                                                {sharePct}%
                                            </td>
                                        </tr>
                                    );
                                })
                            )}
                        </tbody>
                    </table>
                )}

                {dimension === 'user_tokens' && (
                    <table className="w-full text-xs [font-variant-numeric:tabular-nums]">
                        <thead>
                            <tr className="border-b border-black/10 dark:border-white/10 text-gray-500 dark:text-gray-400 text-[11px]">
                                <th className="text-left py-2.5 px-3 font-medium">{t('token_stats.user_token_name', '令牌名称')}</th>
                                <th className="text-right py-2.5 px-3"><SortHeader label={t('token_stats.requests', '请求数')} col="requests" /></th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.input', '输入')}</th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.output', '输出')}</th>
                                <th className="text-right py-2.5 px-3"><SortHeader label={t('token_stats.total', '合计')} col="total" /></th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.percentage', '占比')}</th>
                                <th className="text-right py-2.5 px-3 font-medium">{t('token_stats.actions', '操作')}</th>
                            </tr>
                        </thead>
                        <tbody className="divide-y divide-black/5 dark:divide-white/5">
                            {filteredUserTokens.length === 0 ? (
                                <tr>
                                    <td colSpan={7} className="py-10 text-center text-gray-500 dark:text-gray-400">
                                        {t('token_stats.no_data', '暂无数据')}
                                    </td>
                                </tr>
                            ) : (
                                filteredUserTokens.map((item) => (
                                    <tr key={item.id} className="hover:bg-gray-50/70 dark:hover:bg-white/[0.03] transition-colors">
                                        <td className="py-2.5 px-3">
                                            <div className="flex flex-col">
                                                <span className="font-medium text-gray-900 dark:text-gray-100 truncate max-w-[220px]">
                                                    {item.username || t('token_stats.unnamed_token', '未命名令牌')}
                                                </span>
                                                <span className="text-[10px] font-mono text-gray-400 truncate max-w-[220px]">
                                                    {item.token}
                                                </span>
                                            </div>
                                        </td>
                                        <td className="py-2.5 px-3 text-right text-gray-600 dark:text-gray-300">
                                            {item.requests.toLocaleString()}
                                        </td>
                                        <td className="py-2.5 px-3 text-right text-gray-700 dark:text-gray-300">
                                            {formatCompactNumber(item.input_tokens)}
                                        </td>
                                        <td className="py-2.5 px-3 text-right text-gray-700 dark:text-gray-300">
                                            {formatCompactNumber(item.output_tokens)}
                                        </td>
                                        <td className="py-2.5 px-3 text-right font-semibold text-gray-900 dark:text-gray-100">
                                            {formatCompactNumber(item.total_tokens)}
                                        </td>
                                        <td className="py-2.5 px-3 text-right text-gray-600 dark:text-gray-300">
                                            {item.percentage.toFixed(1)}%
                                        </td>
                                        <td className="py-2.5 px-3 text-right">
                                            <button
                                                type="button"
                                                onClick={() => onInspectUserToken(item)}
                                                className="inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] font-medium text-blue-600 dark:text-blue-400 hover:bg-blue-500/10 transition-colors"
                                            >
                                                <Eye className="w-3.5 h-3.5" />
                                                <span>{t('token_stats.inspect', '查看')}</span>
                                            </button>
                                        </td>
                                    </tr>
                                ))
                            )}
                        </tbody>
                    </table>
                )}
            </div>
        </div>
    );
};
