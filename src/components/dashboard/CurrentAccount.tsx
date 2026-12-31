import { useState, useMemo } from 'react';
import {
    CheckCircle,
    Mail,
    Diamond,
    Gem,
    Circle,
    Tag,
    Laptop,
    Code2,
    Terminal,
    Blocks,
    ArrowRight,
    HelpCircle
} from 'lucide-react';
import { Account, getAccountTier, ActiveClientsStatus } from '../../types/account';
import { useTranslation } from 'react-i18next';
import { getGroupQuotaSummaries, GroupQuotaSummary } from '../../utils/quotaDisplay';
import { useNowTick } from '../../hooks/useNowTick';
import { GroupQuotaCard } from '../accounts/GroupQuotaCard';
import { workspaceLabel } from '../accounts/TeamQuota';
import { getLiveLimitForModel } from '../../utils/liveLimit';
import { parseTags } from '../../utils/tagUtils';
import { isArgonModel } from '../../utils/modelCategory';
import {
    ClientTarget,
    getClientAccountId as resolveClientAccountId,
    resolveActiveClientAccount,
    resolveInitialClientTarget,
} from '../../utils/dashboardGreeting';

interface CurrentAccountProps {
    account?: Account | null;
    accounts?: Account[];
    activeClients?: ActiveClientsStatus;
    quotaView?: string;
    selectedClient?: ClientTarget;
    onSelectClient?: (client: ClientTarget) => void;
    onSwitch?: (targetIde?: string) => void;
}

type ClientTab = ClientTarget;

function CurrentAccount({
    account,
    accounts = [],
    activeClients,
    selectedClient,
    onSelectClient,
    onSwitch
}: CurrentAccountProps) {
    const { t } = useTranslation();
    const nowMs = useNowTick();

    const [internalTab, setInternalTab] = useState<ClientTab>(() =>
        resolveInitialClientTarget(activeClients)
    );
    const activeTab = selectedClient ?? internalTab;
    const handleSelectTab = (tab: ClientTab) => {
        if (onSelectClient) {
            onSelectClient(tab);
        } else {
            setInternalTab(tab);
        }
    };

    const getClientAccountId = (tab: ClientTab) => resolveClientAccountId(tab, activeClients);

    const clientTabs = [
        {
            key: 'classic' as ClientTab,
            label: t('accounts.client_classic', '经典款'),
            icon: Laptop,
            tooltip: t('accounts.client_classic_tooltip', '当前 Antigravity 经典款客户端登录账号'),
            iconActive: 'text-blue-600 dark:text-blue-400',
        },
        {
            key: 'ide' as ClientTab,
            label: t('accounts.client_ide', 'IDE'),
            icon: Code2,
            tooltip: t('accounts.client_ide_tooltip', '当前 Antigravity IDE 客户端登录账号'),
            iconActive: 'text-sky-600 dark:text-sky-400',
        },
        {
            key: 'agy' as ClientTab,
            label: t('accounts.client_cli', 'CLI'),
            icon: Terminal,
            tooltip: t('accounts.client_cli_tooltip', '当前 Antigravity CLI (agy) 登录账号'),
            iconActive: 'text-emerald-600 dark:text-emerald-400',
        },
        {
            key: 'acp' as ClientTab,
            label: t('accounts.client_acp', 'Plugin'),
            icon: Blocks,
            tooltip: t('accounts.client_acp_tooltip', 'Active account in Antigravity IDE Plugin (ACP)'),
            iconActive: 'text-violet-600 dark:text-violet-400',
        },
    ];

    const displayedAccount = useMemo(
        () => resolveActiveClientAccount(activeTab, accounts, activeClients, account),
        [activeTab, accounts, activeClients, account]
    );

    const tier = displayedAccount ? getAccountTier(displayedAccount) : 'free';
    const hideClaudeGptQuota = (() => {
        try {
            return localStorage.getItem('accounts_hide_claude_gpt_quota') === 'true';
        } catch {
            return false;
        }
    })();
    const groupSummaries: GroupQuotaSummary[] = displayedAccount
        ? getGroupQuotaSummaries(
              displayedAccount.quota?.quota_groups,
              displayedAccount.quota?.models,
              tier,
              nowMs
          ).filter((s) => {
              if (s.key !== 'claude') return true;
              if (hideClaudeGptQuota) return false;
              return s.fiveHour != null || s.weekly != null;
          })
        : [];

    const isGroupProtected = (key: 'gemini' | 'claude' | 'argon') => {
        if (!displayedAccount?.protected_models || displayedAccount.protected_models.length === 0)
            return false;
        if (key === 'argon') {
            return displayedAccount.protected_models.some(isArgonModel);
        }
        if (key === 'gemini') {
            const hasDedicatedArgon = groupSummaries.some((s) => s.key === 'argon');
            return displayedAccount.protected_models.some(
                (m) => m.toLowerCase().includes('gemini') && (!hasDedicatedArgon || !isArgonModel(m))
            );
        }
        return displayedAccount.protected_models.some(
            (m) => m.toLowerCase().includes('claude') || m.toLowerCase().includes('gpt')
        );
    };

    return (
        <div className="bg-white dark:bg-[#15161b] rounded-2xl p-5 shadow-sm dark:shadow-xl dark:shadow-black/30 border border-gray-100 dark:border-white/[0.10] h-full flex flex-col">
            {/* 标题栏与客户端分段 Tab */}
            <div className="flex items-center justify-between mb-4 gap-2 flex-wrap">
                <h2 className="text-base font-semibold text-gray-900 dark:text-base-content flex items-center gap-2">
                    <CheckCircle className="w-4 h-4 text-emerald-500 shrink-0" aria-hidden="true" />
                    <span>{t('dashboard.current_account', '当前账号')}</span>
                </h2>

                {/* 客户端 Tab 药丸切换器（与顶栏控制条统一语义风格） */}
                <div
                    role="group"
                    aria-label={t('dashboard.current_account', '当前账号')}
                    className="flex items-center bg-gray-100/90 dark:bg-white/[0.04] p-1 rounded-xl border border-gray-200/70 dark:border-white/[0.08] gap-0.5"
                >
                    {clientTabs.map((tab) => {
                        const Icon = tab.icon;
                        const isActive = activeTab === tab.key;
                        const hasAccount = !!getClientAccountId(tab.key);
                        return (
                            <button
                                key={tab.key}
                                type="button"
                                aria-pressed={isActive}
                                onClick={() => handleSelectTab(tab.key)}
                                title={tab.tooltip}
                                className={`h-7 flex items-center gap-1.5 px-2.5 rounded-lg text-xs transition-all cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 ${
                                    isActive
                                        ? 'bg-white dark:bg-zinc-800 text-gray-900 dark:text-zinc-100 shadow-sm font-semibold ring-1 ring-black/[0.04] dark:ring-white/[0.10]'
                                        : 'font-medium text-gray-600 dark:text-zinc-400 hover:text-gray-900 dark:hover:text-zinc-200'
                                }`}
                            >
                                <Icon
                                    className={`w-3.5 h-3.5 shrink-0 ${isActive ? tab.iconActive : 'text-gray-400 dark:text-zinc-500'}`}
                                    aria-hidden="true"
                                />
                                <span>{tab.label}</span>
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

            {/* 账号详情或空状态 */}
            {!displayedAccount ? (
                <div className="flex-1 flex flex-col items-center justify-center py-6 text-center">
                    <div className="w-11 h-11 rounded-2xl bg-gray-100 dark:bg-white/[0.06] border border-gray-200/60 dark:border-white/[0.08] flex items-center justify-center text-gray-400 dark:text-zinc-500 mb-3">
                        <HelpCircle className="w-5 h-5" aria-hidden="true" />
                    </div>
                    <div className="text-sm font-semibold text-gray-800 dark:text-zinc-200">
                        {t('dashboard.no_client_account', '该应用当前暂无登录或绑定的账号')}
                    </div>
                    <div className="text-xs text-gray-500 dark:text-zinc-400 mt-1 max-w-[280px]">
                        {clientTabs.find((tab) => tab.key === activeTab)?.tooltip}
                    </div>
                    {onSwitch && (
                        <button
                            type="button"
                            onClick={() => onSwitch(activeTab)}
                            className="mt-4 h-8 px-3.5 text-xs font-semibold text-blue-700 dark:text-blue-300 bg-blue-50 dark:bg-blue-500/15 hover:bg-blue-100 dark:hover:bg-blue-500/25 border border-blue-200/60 dark:border-blue-500/25 rounded-xl transition-colors flex items-center gap-1.5 cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                        >
                            <span>{t('dashboard.go_switch_account', '前往切换账号')}</span>
                            <ArrowRight className="w-3.5 h-3.5" aria-hidden="true" />
                        </button>
                    )}
                </div>
            ) : (
                <div className="space-y-3.5 flex-1 flex flex-col justify-between">
                    <div className="flex items-center gap-2 flex-wrap px-3 py-2.5 rounded-xl bg-gray-50/80 dark:bg-white/[0.03] border border-gray-100 dark:border-white/[0.06]">
                        <div className="flex items-center gap-2 flex-1 min-w-0">
                            <Mail className="w-3.5 h-3.5 text-gray-400 dark:text-zinc-500 shrink-0" aria-hidden="true" />
                            <span
                                className="text-sm font-semibold text-gray-800 dark:text-zinc-100 truncate"
                                title={displayedAccount.email}
                            >
                                {displayedAccount.email}
                            </span>
                        </div>

                        {/* 订阅类型 */}
                        {(() => {
                            if (tier === 'ultra') {
                                return (
                                    <span className="flex items-center gap-1 px-2 py-0.5 rounded-md bg-purple-100 dark:bg-purple-500/20 text-purple-800 dark:text-purple-200 border border-purple-200/70 dark:border-purple-500/30 text-[11px] font-bold shrink-0">
                                        <Gem className="w-2.5 h-2.5 fill-current" aria-hidden="true" />
                                        ULTRA
                                    </span>
                                );
                            } else if (tier === 'enterprise') {
                                return (
                                    <span className="flex items-center gap-1 px-2 py-0.5 rounded-md bg-emerald-100 dark:bg-emerald-500/20 text-emerald-800 dark:text-emerald-200 border border-emerald-200/70 dark:border-emerald-500/30 text-[11px] font-bold shrink-0">
                                        <Diamond className="w-2.5 h-2.5 fill-current" aria-hidden="true" />
                                        {workspaceLabel(displayedAccount.quota) ?? 'ENTERPRISE'}
                                    </span>
                                );
                            } else if (tier === 'pro') {
                                return (
                                    <span className="flex items-center gap-1 px-2 py-0.5 rounded-md bg-blue-100 dark:bg-blue-500/20 text-blue-800 dark:text-blue-200 border border-blue-200/70 dark:border-blue-500/30 text-[11px] font-bold shrink-0">
                                        <Diamond className="w-2.5 h-2.5 fill-current" aria-hidden="true" />
                                        PRO
                                    </span>
                                );
                            } else if (tier === 'plus') {
                                return (
                                    <span className="flex items-center gap-1 px-2 py-0.5 rounded-md bg-teal-100 dark:bg-teal-500/20 text-teal-800 dark:text-teal-200 border border-teal-200/70 dark:border-teal-500/30 text-[11px] font-bold shrink-0">
                                        <Diamond className="w-2.5 h-2.5 fill-current" aria-hidden="true" />
                                        PLUS
                                    </span>
                                );
                            } else {
                                return (
                                    <span className="flex items-center gap-1 px-2 py-0.5 rounded-md bg-gray-100 dark:bg-white/10 text-gray-600 dark:text-zinc-300 text-[11px] font-bold border border-gray-200/80 dark:border-white/10 shrink-0">
                                        <Circle className="w-2.5 h-2.5" aria-hidden="true" />
                                        FREE
                                    </span>
                                );
                            }
                        })()}

                        {/* 多标签平铺渲染 (最多显示 2 个，超出的显示 +N 徽章) */}
                        {(() => {
                            const tags = parseTags(displayedAccount.custom_label);
                            if (tags.length === 0) return null;
                            return (
                                <div className="flex items-center gap-1 flex-wrap shrink-0">
                                    {tags.slice(0, 2).map((tag, idx) => (
                                        <span
                                            key={`${tag}-${idx}`}
                                            className="flex items-center gap-1 px-2 py-0.5 rounded-md bg-orange-100/90 dark:bg-orange-900/35 text-orange-700 dark:text-orange-300 text-[11px] font-semibold border border-orange-200/60 dark:border-orange-800/40"
                                        >
                                            <Tag className="w-2.5 h-2.5" aria-hidden="true" />
                                            {tag}
                                        </span>
                                    ))}
                                    {tags.length > 2 && (
                                        <span
                                            className="px-1.5 py-0.5 rounded-md bg-gray-100 dark:bg-white/10 text-gray-600 dark:text-zinc-300 text-[11px] font-semibold border border-gray-200 dark:border-white/10"
                                            title={tags.slice(2).join(', ')}
                                        >
                                            +{tags.length - 2}
                                        </span>
                                    )}
                                </div>
                            );
                        })()}
                    </div>

                    {/* 统一分组展示: Gemini、Claude/第三方以及专属 Gemini 4 Argon */}
                    <div className="flex flex-col gap-2 my-auto">
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                            {groupSummaries
                                .filter((s) => s.key !== 'argon')
                                .map((summary) => (
                                    <GroupQuotaCard
                                        key={summary.key}
                                        summary={summary}
                                        isProtected={isGroupProtected(summary.key)}
                                        liveLimit={
                                            summary.key === 'gemini'
                                                ? getLiveLimitForModel(displayedAccount, 'gemini-pro')
                                                : getLiveLimitForModel(displayedAccount, 'claude')
                                        }
                                    />
                                ))}
                        </div>
                        {(() => {
                            const argon = groupSummaries.find((s) => s.key === 'argon');
                            if (!argon) return null;
                            return (
                                <div className="w-full">
                                    <GroupQuotaCard
                                        summary={argon}
                                        isProtected={isGroupProtected('argon')}
                                        liveLimit={
                                            getLiveLimitForModel(displayedAccount, 'gemini-4-neon') ||
                                            getLiveLimitForModel(displayedAccount, 'gemini-4-carbon') ||
                                            getLiveLimitForModel(displayedAccount, 'gemini-4-argon') ||
                                            getLiveLimitForModel(displayedAccount, 'gemini-pro-orchestrator')
                                        }
                                        fullWidth
                                    />
                                </div>
                            );
                        })()}
                    </div>

                    {onSwitch && (
                        <div className="pt-3 mt-auto">
                            <button
                                type="button"
                                className="w-full h-9 px-3 text-xs font-semibold text-gray-700 dark:text-zinc-200 bg-gray-50/70 hover:bg-gray-100 dark:bg-white/[0.04] dark:hover:bg-white/[0.08] border border-gray-200/80 dark:border-white/[0.12] rounded-xl active:scale-[0.99] transition-all cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                                onClick={() => onSwitch(activeTab)}
                            >
                                {t('dashboard.switch_account', '切换账号')}
                            </button>
                        </div>
                    )}
                </div>
            )}
        </div>
    );
}

export default CurrentAccount;

