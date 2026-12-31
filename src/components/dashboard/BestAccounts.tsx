import { useState, useMemo } from 'react';
import { TrendingUp, ArrowRightLeft, Zap, Laptop, Code2, Terminal, Blocks, Tag } from 'lucide-react';
import { Account, ActiveClientsStatus, getAccountTier } from '../../types/account';
import { isAccountAbnormal } from '../../utils/accountStatus';
import { extractGroupQuotaPercentage, findQuotaModel } from '../../config/modelConfig';
import { useTranslation } from 'react-i18next';
import { ClientTarget, getClientAccountId as resolveClientAccountId } from '../../utils/dashboardGreeting';
import { parseTags } from '../../utils/tagUtils';

interface BestAccountsProps {
    accounts: Account[];
    currentAccountId?: string;
    activeClients?: ActiveClientsStatus;
    selectedClient?: ClientTarget;
    onSelectClient?: (client: ClientTarget) => void;
    onSwitch?: (accountId: string, targetIde?: string) => void;
}

type TargetIdeType = ClientTarget;

/** 提取指定模型类别在当前 5h 窗口内的最关键可用配额百分比 */
function get5HourQuota(
    category: 'gemini' | 'claude',
    account: Account
): number {
    if (category === 'claude') {
        const hasClaude = account.quota?.models?.some(m => {
            const n = (m?.name || '').toLowerCase();
            return !n.includes('-disabled') && !n.endsWith('_disabled') && !(m as any)?.disabled && (n.startsWith('claude') || n.startsWith('gpt'));
        });
        if (!hasClaude) return 0;
    }

    const weeklyGroup = extractGroupQuotaPercentage(account.quota, category, 'weekly');
    // 周额度耗尽熔断保护
    if (weeklyGroup !== null && weeklyGroup <= 5) {
        return 0;
    }

    const fiveHourGroup = extractGroupQuotaPercentage(account.quota, category, '5h');
    if (fiveHourGroup !== null) {
        return fiveHourGroup;
    }

    if (category === 'gemini') {
        const pro5h = findQuotaModel(account.quota?.models, 'gemini-pro')?.percentage ?? null;
        if (pro5h !== null) return pro5h;
        const flash5h = findQuotaModel(account.quota?.models, 'gemini-flash')?.percentage ?? null;
        if (flash5h !== null) return flash5h;
    } else {
        const claude5h = findQuotaModel(account.quota?.models, 'claude')?.percentage ?? null;
        if (claude5h !== null) return claude5h;
    }

    return 0;
}

function BestAccounts({
    accounts,
    currentAccountId,
    activeClients,
    selectedClient,
    onSelectClient,
    onSwitch,
}: BestAccountsProps) {
    const { t } = useTranslation();
    const [internalTargetIde, setInternalTargetIde] = useState<TargetIdeType>('classic');
    const targetIde = selectedClient ?? internalTargetIde;
    const handleSelectTarget = (next: TargetIdeType) => {
        if (onSelectClient) {
            onSelectClient(next);
        } else {
            setInternalTargetIde(next);
        }
    };

    const clientTargets = [
        {
            key: 'classic' as TargetIdeType,
            label: t('accounts.client_classic', '经典款'),
            icon: Laptop,
            tooltip: t('accounts.client_classic_tooltip', '当前 Antigravity 经典款客户端登录账号'),
            iconActive: 'text-blue-600 dark:text-blue-400',
        },
        {
            key: 'ide' as TargetIdeType,
            label: t('accounts.client_ide', 'IDE'),
            icon: Code2,
            tooltip: t('accounts.client_ide_tooltip', '当前 Antigravity IDE 客户端登录账号'),
            iconActive: 'text-sky-600 dark:text-sky-400',
        },
        {
            key: 'agy' as TargetIdeType,
            label: t('accounts.client_cli', 'CLI'),
            icon: Terminal,
            tooltip: t('accounts.client_cli_tooltip', '当前 Antigravity CLI (agy) 登录账号'),
            iconActive: 'text-emerald-600 dark:text-emerald-400',
        },
        {
            key: 'acp' as TargetIdeType,
            label: t('accounts.client_acp', 'Plugin'),
            icon: Blocks,
            tooltip: t('accounts.client_acp_tooltip', 'Active account in Antigravity IDE Plugin (ACP)'),
            iconActive: 'text-violet-600 dark:text-violet-400',
        },
    ];

    // 获取当前所选目标客户端当前已生效的账号 ID，推荐时智能排除
    const currentTargetAccountId = useMemo(() => {
        switch (targetIde) {
            case 'classic':
                return activeClients?.classic_account_id || currentAccountId;
            case 'ide':
                return activeClients?.ide_account_id;
            case 'agy':
                return activeClients?.agy_account_id;
            case 'acp':
                return activeClients?.acp_account_id;
        }
    }, [targetIde, activeClients, currentAccountId]);

    // 1. 获取按“付费账号优先 + 5h 内最多”排序的候选账号（严格过滤异常/封禁/403/验证阻断，且目标模型家族未被冻结）
    const geminiSorted = useMemo(() => {
        return accounts
            .filter(a => (
                a.id !== currentTargetAccountId
                && !a.disabled
                && !isAccountAbnormal(a)
                && !(a.forbidden_models && a.forbidden_models.some(m => m.toLowerCase().includes('gemini')))
            ))
            .map(a => {
                const tier = getAccountTier(a);
                const isPaid = tier === 'ultra' || tier === 'pro' || tier === 'plus';
                const quotaVal = get5HourQuota('gemini', a);

                // 付费账号享有显著阶梯优先级 (+1000)，同梯队内按 5h 内可用配额从多到少排序
                const rankScore = (isPaid ? 1000 : 0) + quotaVal;

                return {
                    ...a,
                    tier,
                    isPaid,
                    quotaVal,
                    rankScore,
                };
            })
            .filter(a => a.quotaVal > 0)
            .sort((a, b) => b.rankScore - a.rankScore);
    }, [accounts, currentTargetAccountId]);

    const claudeSorted = useMemo(() => {
        return accounts
            .filter(a => (
                a.id !== currentTargetAccountId
                && !a.disabled
                && !isAccountAbnormal(a)
                && !(a.forbidden_models && a.forbidden_models.some(m => m.toLowerCase().includes('claude')))
            ))
            .map(a => {
                const tier = getAccountTier(a);
                const isPaid = tier === 'ultra' || tier === 'pro' || tier === 'plus';
                const quotaVal = get5HourQuota('claude', a);

                // 付费账号享有显著阶梯优先级 (+1000)，同梯队内按 5h 内可用配额从多到少排序
                const rankScore = (isPaid ? 1000 : 0) + quotaVal;

                return {
                    ...a,
                    tier,
                    isPaid,
                    quotaVal,
                    rankScore,
                };
            })
            .filter(a => a.quotaVal > 0)
            .sort((a, b) => b.rankScore - a.rankScore);
    }, [accounts, currentTargetAccountId]);

    let bestGemini = geminiSorted[0];
    let bestClaude = claudeSorted[0];

    // 2. 如果推荐是同一个账号，且有其他选择，寻找最优的"不同账号"组合
    if (bestGemini && bestClaude && bestGemini.id === bestClaude.id) {
        const nextGemini = geminiSorted[1];
        const nextClaude = claudeSorted[1];

        const scoreA = bestGemini.rankScore + (nextClaude?.rankScore || 0);
        const scoreB = (nextGemini?.rankScore || 0) + bestClaude.rankScore;

        if (nextClaude && (!nextGemini || scoreA >= scoreB)) {
            bestClaude = nextClaude;
        } else if (nextGemini) {
            bestGemini = nextGemini;
        }
    }

    const bestGeminiRender = bestGemini ? { ...bestGemini, geminiQuota: bestGemini.quotaVal } : undefined;
    const bestClaudeRender = bestClaude ? { ...bestClaude, claudeQuota: bestClaude.quotaVal } : undefined;

    const currentTargetName = clientTargets.find(t => t.key === targetIde)?.label || t('accounts.client_classic', '经典款');

    const renderAccountTags = (customLabel?: string) => {
        const tags = parseTags(customLabel);
        if (tags.length === 0) return null;
        return (
            <div className="flex items-center gap-1 flex-wrap mt-1">
                {tags.slice(0, 2).map((tag, idx) => (
                    <span
                        key={`${tag}-${idx}`}
                        className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-md bg-orange-100 dark:bg-orange-900/35 text-orange-700 dark:text-orange-300 text-[10px] font-bold border border-orange-200/50 dark:border-orange-800/40"
                    >
                        <Tag className="w-2.5 h-2.5" aria-hidden="true" />
                        {tag}
                    </span>
                ))}
                {tags.length > 2 && (
                    <span
                        className="px-1.5 py-0.5 rounded-md bg-gray-100 dark:bg-base-200 text-gray-500 dark:text-gray-400 text-[10px] font-bold border border-gray-200 dark:border-base-300"
                        title={tags.slice(2).join(', ')}
                    >
                        +{tags.length - 2}
                    </span>
                )}
            </div>
        );
    };

    return (
        <div className="bg-white dark:bg-[#15161b] rounded-2xl p-5 shadow-sm dark:shadow-xl dark:shadow-black/30 border border-gray-100 dark:border-white/[0.10] h-full flex flex-col">
            {/* 标题栏与目标应用选择器 */}
            <div className="flex items-center justify-between mb-4 gap-2 flex-wrap">
                <h2 className="text-base font-semibold text-gray-900 dark:text-base-content flex items-center gap-2">
                    <TrendingUp className="w-4 h-4 text-blue-500 dark:text-blue-400 shrink-0" aria-hidden="true" />
                    <span>{t('dashboard.best_accounts', '最佳账号推荐')}</span>
                </h2>

                {/* 目标客户端药丸选择器（与当前账号卡片保持完全一致的排版与语义） */}
                <div
                    role="group"
                    aria-label={t('dashboard.best_accounts', '最佳账号推荐')}
                    className="flex items-center bg-gray-100/90 dark:bg-white/[0.04] p-1 rounded-xl border border-gray-200/70 dark:border-white/[0.08] gap-0.5"
                >
                    {clientTargets.map(target => {
                        const Icon = target.icon;
                        const isSelected = targetIde === target.key;
                        const hasAccount = !!resolveClientAccountId(target.key, activeClients);
                        return (
                            <button
                                key={target.key}
                                type="button"
                                aria-pressed={isSelected}
                                onClick={() => handleSelectTarget(target.key)}
                                title={target.tooltip}
                                className={`h-7 flex items-center gap-1.5 px-2.5 rounded-lg text-xs transition-all cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 ${
                                    isSelected
                                        ? 'bg-white dark:bg-zinc-800 text-gray-900 dark:text-zinc-100 shadow-sm font-semibold ring-1 ring-black/[0.04] dark:ring-white/[0.10]'
                                        : 'font-medium text-gray-600 dark:text-zinc-400 hover:text-gray-900 dark:hover:text-zinc-200'
                                }`}
                            >
                                <Icon
                                    className={`w-3.5 h-3.5 shrink-0 ${isSelected ? target.iconActive : 'text-gray-400 dark:text-zinc-500'}`}
                                    aria-hidden="true"
                                />
                                <span>{target.label}</span>
                                {hasAccount && (
                                    <span
                                        className="w-1.5 h-1.5 rounded-full bg-emerald-500 shrink-0"
                                        aria-hidden="true"
                                    />
                                )}
                            </button>
                        );
                    })}
                </div>
            </div>

            <div className="space-y-2.5 flex-1 flex flex-col">
                {/* Gemini 最佳 */}
                {bestGeminiRender && (
                    <div className="flex items-center justify-between p-3 bg-emerald-50/70 dark:bg-emerald-500/[0.08] rounded-xl border border-emerald-200/70 dark:border-emerald-500/25">
                        <div className="flex-1 min-w-0">
                            <div className="text-[11px] text-emerald-800 dark:text-emerald-300 font-semibold mb-0.5">
                                {t('dashboard.for_gemini')}
                            </div>
                            <div className="font-semibold text-sm text-gray-900 dark:text-zinc-100 truncate" title={bestGeminiRender.email}>
                                {bestGeminiRender.email}
                            </div>
                            {renderAccountTags(bestGeminiRender.custom_label)}
                        </div>
                        <div className="ml-3 flex items-center gap-2 shrink-0">
                            <div className="px-2.5 py-0.5 bg-emerald-100/90 text-emerald-800 border border-emerald-200 dark:bg-emerald-500/20 dark:text-emerald-200 dark:border-emerald-500/35 text-xs font-bold font-mono tabular-nums rounded-full">
                                {bestGeminiRender.geminiQuota}%
                            </div>
                            {onSwitch && (
                                <button
                                    type="button"
                                    onClick={() => onSwitch(bestGeminiRender.id, targetIde)}
                                    className="p-2 rounded-lg text-emerald-800/80 dark:text-emerald-300/90 hover:text-emerald-950 dark:hover:text-emerald-100 hover:bg-emerald-200/60 dark:hover:bg-emerald-500/20 transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500"
                                    aria-label={t('dashboard.switch_this_to_target', { target: currentTargetName })}
                                    title={t('dashboard.switch_this_to_target', { target: currentTargetName })}
                                >
                                    <ArrowRightLeft className="w-3.5 h-3.5" aria-hidden="true" />
                                </button>
                            )}
                        </div>
                    </div>
                )}

                {/* Claude 最佳 */}
                {bestClaudeRender && (
                    <div className="flex items-center justify-between p-3 bg-cyan-50/70 dark:bg-cyan-500/[0.08] rounded-xl border border-cyan-200/70 dark:border-cyan-500/25">
                        <div className="flex-1 min-w-0">
                            <div className="text-[11px] text-cyan-800 dark:text-cyan-300 font-semibold mb-0.5">
                                {t('dashboard.for_claude')}
                            </div>
                            <div className="font-semibold text-sm text-gray-900 dark:text-zinc-100 truncate" title={bestClaudeRender.email}>
                                {bestClaudeRender.email}
                            </div>
                            {renderAccountTags(bestClaudeRender.custom_label)}
                        </div>
                        <div className="ml-3 flex items-center gap-2 shrink-0">
                            <div className="px-2.5 py-0.5 bg-cyan-100/90 text-cyan-800 border border-cyan-200 dark:bg-cyan-500/20 dark:text-cyan-200 dark:border-cyan-500/35 text-xs font-bold font-mono tabular-nums rounded-full">
                                {bestClaudeRender.claudeQuota}%
                            </div>
                            {onSwitch && (
                                <button
                                    type="button"
                                    onClick={() => onSwitch(bestClaudeRender.id, targetIde)}
                                    className="p-2 rounded-lg text-cyan-800/80 dark:text-cyan-300/90 hover:text-cyan-950 dark:hover:text-cyan-100 hover:bg-cyan-200/60 dark:hover:bg-cyan-500/20 transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-500"
                                    aria-label={t('dashboard.switch_this_to_target', { target: currentTargetName })}
                                    title={t('dashboard.switch_this_to_target', { target: currentTargetName })}
                                >
                                    <ArrowRightLeft className="w-3.5 h-3.5" aria-hidden="true" />
                                </button>
                            )}
                        </div>
                    </div>
                )}

                {(!bestGeminiRender && !bestClaudeRender) && (
                    <div className="flex-1 flex flex-col items-center justify-center py-6 text-center">
                        <div className="w-11 h-11 rounded-2xl bg-gray-100 dark:bg-white/[0.06] border border-gray-200/60 dark:border-white/[0.08] flex items-center justify-center text-gray-400 dark:text-zinc-500 mb-3">
                            <TrendingUp className="w-5 h-5" aria-hidden="true" />
                        </div>
                        <div className="text-sm font-semibold text-gray-800 dark:text-zinc-200">
                            {t('dashboard.no_recommended_accounts', '暂无可推荐账号')}
                        </div>
                        <div className="text-xs text-gray-500 dark:text-zinc-400 mt-1 max-w-[260px]">
                            {t('dashboard.no_recommended_accounts_desc', '当前目标客户端外暂无剩余配额可用的候选账号')}
                        </div>
                    </div>
                )}
            </div>

            {(bestGeminiRender || bestClaudeRender) && onSwitch && (
                <div className="mt-auto pt-3">
                    <button
                        type="button"
                        className="w-full h-9 px-3 bg-blue-600 hover:bg-blue-700 active:scale-[0.99] text-white text-xs font-semibold rounded-xl transition-all cursor-pointer shadow-sm flex items-center justify-center gap-1.5 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2 dark:focus-visible:ring-offset-[#15161b]"
                        onClick={() => {
                            let targetId: string | undefined;
                            if (!bestGeminiRender) {
                                targetId = bestClaudeRender?.id;
                            } else if (!bestClaudeRender) {
                                targetId = bestGeminiRender.id;
                            } else {
                                const geminiIsPaid = bestGeminiRender.isPaid;
                                const claudeIsPaid = bestClaudeRender.isPaid;

                                // 1. 付费梯队绝对优先 (Pro/Ultra 优先于 Free)
                                if (claudeIsPaid && !geminiIsPaid) {
                                    targetId = bestClaudeRender.id;
                                } else if (!claudeIsPaid && geminiIsPaid) {
                                    targetId = bestGeminiRender.id;
                                } else {
                                    // 2. 同梯队内，优选 5h 配额最高者
                                    if (bestClaudeRender.claudeQuota > bestGeminiRender.geminiQuota) {
                                        targetId = bestClaudeRender.id;
                                    } else {
                                        targetId = bestGeminiRender.id;
                                    }
                                }
                            }

                            if (onSwitch && targetId) {
                                onSwitch(targetId, targetIde);
                            }
                        }}
                    >
                        <Zap className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
                        <span>{t('dashboard.switch_best_to_target', { target: currentTargetName })}</span>
                    </button>
                </div>
            )}
        </div>
    );
}

export default BestAccounts;

