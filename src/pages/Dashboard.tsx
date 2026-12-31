import { motion } from 'framer-motion';
import {
    Activity,
    AlertTriangle,
    ArrowRight,
    Bot,
    Calendar,
    CheckCircle2,
    Clock,
    Plus,
    RefreshCw,
    ShieldAlert,
    Sparkles,
    Users,
    Zap,
} from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useNavigate } from 'react-router-dom';
import { useShallow } from 'zustand/react/shallow';
import AddAccountDialog from '../components/accounts/AddAccountDialog';
import { showToast } from '../components/common/ToastContainer';
import BestAccounts from '../components/dashboard/BestAccounts';
import { extractGroupQuotaPercentage, findImageQuotaModel, findQuotaModel } from '../config/modelConfig';
import CurrentAccount from '../components/dashboard/CurrentAccount';
import { useAccountStore } from '../stores/useAccountStore';
import { useConfigStore } from '../stores/useConfigStore';
import { Account, getAccountTier } from '../types/account';
import { isAccountRestricted } from '../utils/accountStatus';
import { DashboardQuotaView } from '../utils/quotaDisplay';
import {
    ClientTarget,
    extractAccountDisplayName,
    resolveActiveClientAccount,
    resolveInitialClientTarget,
} from '../utils/dashboardGreeting';

const stripLeadingStatusGlyph = (text: string) => text.replace(/^\s*[✓✔⚠]\uFE0F?\s*/u, '');

function Dashboard() {
    const { t } = useTranslation();
    const navigate = useNavigate();
    const {
        accounts,
        currentAccount,
        activeClients,
        fetchAccounts,
        fetchCurrentAccount,
        fetchActiveClients,
        switchAccount,
        addAccount,
        refreshAllQuotas,
    } = useAccountStore(
        useShallow((state) => ({
            accounts: state.accounts,
            currentAccount: state.currentAccount,
            activeClients: state.activeClients,
            fetchAccounts: state.fetchAccounts,
            fetchCurrentAccount: state.fetchCurrentAccount,
            fetchActiveClients: state.fetchActiveClients,
            switchAccount: state.switchAccount,
            addAccount: state.addAccount,
            refreshAllQuotas: state.refreshAllQuotas,
        }))
    );
    const { config, saveConfig } = useConfigStore(
        useShallow((state) => ({
            config: state.config,
            saveConfig: state.saveConfig,
        }))
    );
    const qosAutoJail = !!config?.proxy?.qos_auto_jail;

    const handleToggleQoSAutoJail = async () => {
        if (!config) return;
        const nextVal = !qosAutoJail;
        try {
            await saveConfig({
                ...config,
                proxy: {
                    ...config.proxy,
                    qos_auto_jail: nextVal,
                },
            });
            showToast(
                nextVal
                    ? t('dashboard.qos_auto_jail_on', '小黑屋: 开')
                    : t('dashboard.qos_auto_jail_off', '小黑屋: 关'),
                'info'
            );
        } catch (err) {
            console.error('Failed to update QoS auto jail setting:', err);
        }
    };

    const [addDialogOpen, setAddDialogOpen] = useState(false);
    const [initialFetchStatus, setInitialFetchStatus] = useState<'loading' | 'ready' | 'error'>(
        () => (accounts.length > 0 ? 'ready' : 'loading')
    );
    const [initialFetchError, setInitialFetchError] = useState<string | null>(null);
    const mountedRef = useRef(true);

    const runInitialAccountsLoad = useCallback(async () => {
        if (useAccountStore.getState().accounts.length === 0) {
            setInitialFetchStatus('loading');
        }
        setInitialFetchError(null);
        await fetchAccounts();
        if (!mountedRef.current) return;
        const latest = useAccountStore.getState();
        if (latest.accounts.length > 0) {
            setInitialFetchStatus('ready');
            setInitialFetchError(null);
        } else if (latest.error) {
            setInitialFetchStatus('error');
            setInitialFetchError(latest.error);
        } else {
            setInitialFetchStatus('ready');
            setInitialFetchError(null);
        }
    }, [fetchAccounts]);

    useEffect(() => {
        mountedRef.current = true;
        // 先完成 accounts 首屏拉取并判定 error/empty 状态，再刷新 currentAccount，
        // 避免并发 fetchCurrentAccount 的 set({ error: null }) 抹掉 fetchAccounts 的首屏错误
        void runInitialAccountsLoad().then(() => {
            if (mountedRef.current) {
                fetchCurrentAccount();
            }
        });
        fetchActiveClients();

        // 低频保底轮询三大客户端当前生效账号状态，仅在窗口可见时触发，主要依赖 focus/visibilitychange 即时感知
        const intervalId = setInterval(() => {
            if (document.visibilityState === 'visible') {
                fetchActiveClients();
            }
        }, 60000);

        // 窗口聚焦或恢复可见时即刻拉取最新客户端状态
        const handleFocus = () => {
            fetchActiveClients();
        };
        const handleVisibilityChange = () => {
            if (document.visibilityState === 'visible') {
                fetchActiveClients();
            }
        };
        window.addEventListener('focus', handleFocus);
        document.addEventListener('visibilitychange', handleVisibilityChange);

        return () => {
            mountedRef.current = false;
            clearInterval(intervalId);
            window.removeEventListener('focus', handleFocus);
            document.removeEventListener('visibilitychange', handleVisibilityChange);
        };
    }, [runInitialAccountsLoad, fetchCurrentAccount, fetchActiveClients]);

    const [onlyProxyPool, setOnlyProxyPool] = useState<boolean>(() => {
        const saved = localStorage.getItem('dashboard_filter_proxy_pool');
        return saved !== null ? saved === 'true' : true;
    });

    const [quotaView, setQuotaView] = useState<DashboardQuotaView>(() => {
        const saved = localStorage.getItem('dashboard_quota_view');
        return (saved === '5h' || saved === 'weekly' || saved === 'weighted') ? saved : 'weighted';
    });

    useEffect(() => {
        localStorage.setItem('dashboard_filter_proxy_pool', String(onlyProxyPool));
    }, [onlyProxyPool]);

    useEffect(() => {
        localStorage.setItem('dashboard_quota_view', quotaView);
    }, [quotaView]);

    // 全维度账号健康与配额计算矩阵 (状态由风控定生死，底座池支持仅可用账号与全部正常账号无缝切换)
    const stats = useMemo(() => {
        // 1. 账号生态健康状态分类（风控与启用状态定生死，不以额度定生死）
        // 异常账号：触发 Google 验证码/风控阻断，或配额接口返回 403 Forbidden 封禁（不含纯 disabled 停用）
        const abnormalAccounts = accounts.filter(isAccountRestricted);
        // 全量正常状态账号（彻底剔除风控异常账号）
        const normalAccounts = accounts.filter(a => !isAccountRestricted(a));
        // 完全被用户手动停用的账号 (disabled 为 true)
        const fullyDisabledAccounts = normalAccounts.filter(
            a => a.disabled
        );
        // 可用正常账号（非异常且未停用，可供客户端登录或调度）
        const availableAccounts = normalAccounts.filter(
            a => !a.disabled
        );
        // 反代在线账号（可用且未禁用反代，真正加入反代服务池）
        const proxyOnlineAccounts = availableAccounts.filter(
            a => !a.proxy_disabled
        );
        // 仅禁用反代的正常账号 (未停用但禁用了反代)
        const proxyDisabledAccounts = availableAccounts.filter(
            a => a.proxy_disabled
        );

        // 依据按钮状态选择底座统计池：默认看反代在线账号，切换看全部可用账号
        const basePool = onlyProxyPool
            ? (proxyOnlineAccounts.length > 0 ? proxyOnlineAccounts : availableAccounts)
            : availableAccounts;

        // 2. 单账号配额提取辅助函数
        const get5hQuota = (a: Account, modelKey: 'gemini-pro' | 'gemini-image' | 'claude'): number | null => {
            const isClaude = modelKey === 'claude';
            if (isClaude) {
                const hasClaude = a.quota?.models?.some(m => {
                    const n = m.name.toLowerCase();
                    return !n.includes('-disabled') && !n.endsWith('_disabled') && !(m as any).disabled && (n.startsWith('claude') || n.startsWith('gpt'));
                });
                if (!hasClaude) return null;
            }
            // 优先从 quota_groups 提取原生 5H 滚动配额桶（自动隔离 Gemini 4+ 专属桶）
            const group5h = extractGroupQuotaPercentage(a.quota, isClaude ? 'claude' : 'gemini', '5h');
            if (group5h !== null) {
                return group5h;
            }
            if (modelKey === 'gemini-image') {
                return findImageQuotaModel(a.quota?.models)?.percentage ?? null;
            }
            return findQuotaModel(a.quota?.models, modelKey)?.percentage ?? null;
        };

        const getWeeklyQuota = (a: Account, modelKey: 'gemini-pro' | 'gemini-image' | 'claude'): number | null => {
            const isClaude = modelKey === 'claude';
            if (isClaude) {
                const hasClaude = a.quota?.models?.some(m => {
                    const n = m.name.toLowerCase();
                    return !n.includes('-disabled') && !n.endsWith('_disabled') && !(m as any).disabled && (n.startsWith('claude') || n.startsWith('gpt'));
                });
                if (!hasClaude) return null;
            }
            return extractGroupQuotaPercentage(a.quota, isClaude ? 'claude' : 'gemini', 'weekly');
        };

        // 计算目标底座池在指定模型下的综合指标（5H均值、周配额均值、周配额熔断加权，以及受周额度木桶约束后的 5H 均值）
        const computeMetrics = (modelKey: 'gemini-pro' | 'gemini-image' | 'claude') => {
            const pool = basePool;
            if (pool.length === 0) {
                return {
                    avg5h: 0,
                    constrainedAvg5h: 0,
                    avgWeekly: 0,
                    weightedEffective: 0,
                    zeroWeeklyCount: 0,
                    coolingCount: 0,
                    cappedCount: 0,
                };
            }

            let sum5h = 0, count5h = 0;
            let sumConstrained5h = 0, countConstrained5h = 0;
            let sumWeekly = 0, countWeekly = 0;
            let sumWeighted = 0, totalWeight = 0;
            let zeroWeeklyCount = 0;
            let coolingCount = 0;
            let cappedCount = 0;

            for (const a of pool) {
                const q5h = get5hQuota(a, modelKey);
                const qWeekly = getWeeklyQuota(a, modelKey);

                if (q5h === null && qWeekly === null) {
                    continue;
                }

                if (q5h !== null && q5h >= 0) {
                    sum5h += q5h;
                    count5h++;
                }

                if (qWeekly !== null && qWeekly >= 0) {
                    sumWeekly += qWeekly;
                    countWeekly++;
                    if (qWeekly <= 0) {
                        zeroWeeklyCount++;
                    }
                }

                // 1. 双向木桶约束计算：5H 受周额度硬顶约束
                let constrained5h = q5h ?? (qWeekly ?? 0);
                if (qWeekly !== null && qWeekly <= 0) {
                    constrained5h = 0; // 周见底熔断
                } else if (qWeekly !== null && q5h !== null && qWeekly < q5h) {
                    constrained5h = qWeekly; // 被周额度硬顶压制
                    cappedCount++;
                }
                sumConstrained5h += constrained5h;
                countConstrained5h++;

                // 2. 双向木桶约束计算：周额度受 5H 瞬时冷却约束统计
                if (qWeekly !== null && qWeekly > 0 && q5h !== null && q5h <= 0) {
                    coolingCount++;
                }

                // 3. 核心短板特殊处理：周配额见底(0%)时，上游必然拒绝，实际可用额度熔断归 0！
                let effectiveVal = q5h ?? 0;
                if (qWeekly !== null && qWeekly <= 0) {
                    effectiveVal = 0;
                } else if (qWeekly !== null && q5h !== null) {
                    effectiveVal = Math.min(q5h, qWeekly);
                } else if (qWeekly !== null) {
                    effectiveVal = qWeekly;
                }

                // 套餐权重加权 (ULTRA 2.0, PRO 1.5, PLUS 1.25, FREE 1.0)
                const tier = getAccountTier(a);
                const weight = tier === 'ultra' ? 2.0 : tier === 'pro' ? 1.5 : tier === 'plus' ? 1.25 : 1.0;
                sumWeighted += effectiveVal * weight;
                totalWeight += weight;
            }

            return {
                avg5h: count5h > 0 ? Math.round(sum5h / count5h) : 0,
                constrainedAvg5h: countConstrained5h > 0 ? Math.round(sumConstrained5h / countConstrained5h) : 0,
                avgWeekly: countWeekly > 0 ? Math.round(sumWeekly / countWeekly) : 0,
                weightedEffective: totalWeight > 0 ? Math.round(sumWeighted / totalWeight) : 0,
                hasActivePool: count5h > 0 || countWeekly > 0,
                zeroWeeklyCount,
                coolingCount,
                cappedCount,
            };
        };

        const gemini = computeMetrics('gemini-pro');
        const geminiImage = computeMetrics('gemini-image');
        const claude = computeMetrics('claude');

        return {
            total: accounts.length,
            available: availableAccounts.length,
            proxyOnline: proxyOnlineAccounts.length,
            proxyDisabled: proxyDisabledAccounts.length,
            fullyDisabled: fullyDisabledAccounts.length,
            disabled: fullyDisabledAccounts.length + proxyDisabledAccounts.length,
            abnormal: abnormalAccounts.length,
            normalCount: normalAccounts.length,
            basePoolCount: basePool.length,
            gemini,
            geminiImage,
            claude,
        };
    }, [accounts, onlyProxyPool]);

    const geminiQuotaValue = quotaView === '5h'
        ? stats.gemini.avg5h
        : quotaView === 'weekly'
            ? stats.gemini.avgWeekly
            : stats.gemini.weightedEffective;
    const geminiQuotaLabel = quotaView === '5h'
        ? t('dashboard.view_mode_5h', '5小时滚动可用')
        : quotaView === 'weekly'
            ? t('dashboard.view_mode_weekly', '7天周配额均值')
            : t('dashboard.view_mode_weighted', '综合加权可用');

    const hasClaudePool = stats.claude.hasActivePool;
    const claudeQuotaValue = !hasClaudePool
        ? null
        : quotaView === '5h'
            ? stats.claude.avg5h
            : quotaView === 'weekly'
                ? stats.claude.avgWeekly
                : stats.claude.weightedEffective;
    const claudeQuotaLabel = quotaView === '5h'
        ? t('dashboard.view_mode_5h', '5小时滚动可用')
        : quotaView === 'weekly'
            ? t('dashboard.view_mode_weekly', '7天周配额均值')
            : t('dashboard.view_mode_weighted', '综合加权可用');

    const isSwitchingRef = useRef(false);

    const handleSwitch = async (accountId: string, targetIde?: string) => {
        if (isSwitchingRef.current) return;

        isSwitchingRef.current = true;
        console.log('[Dashboard] handleSwitch called for', accountId, 'targetIde:', targetIde);
        try {
            const result = await switchAccount(accountId, targetIde);
            if (result === 'legacy-warning') showToast(t('announcements.warning'), 'warning', 9000);
            else showToast(t('dashboard.toast.switch_success'), 'success');
        } catch (error) {
            console.error('切换账号失败:', error);
            showToast(`${t('dashboard.toast.switch_error')}: ${error}`, 'error');
        } finally {
            setTimeout(() => {
                isSwitchingRef.current = false;
            }, 1000);
        }
    };

    const handleAddAccount = async (
        email: string,
        refreshToken: string,
        proxyOptions?: { proxyId?: string; strictProxy?: boolean }
    ) => {
        await addAccount(email, refreshToken, proxyOptions);
        await fetchAccounts(); // 刷新列表
    };

    const [isRefreshing, setIsRefreshing] = useState(false);
    const [selectedClient, setSelectedClient] = useState<ClientTarget>(() =>
        resolveInitialClientTarget(activeClients)
    );
    const hasManualClientSelectionRef = useRef(false);

    useEffect(() => {
        if (!hasManualClientSelectionRef.current) {
            setSelectedClient(resolveInitialClientTarget(activeClients));
        }
    }, [activeClients]);

    const handleSelectClient = (client: ClientTarget) => {
        hasManualClientSelectionRef.current = true;
        setSelectedClient(client);
    };

    const greetingName = useMemo(() => {
        const activeAccount =
            resolveActiveClientAccount(selectedClient, accounts, activeClients, currentAccount) ||
            currentAccount;
        return extractAccountDisplayName(activeAccount);
    }, [selectedClient, accounts, activeClients, currentAccount]);

    const handleRefreshPool = async () => {
        if (accounts.length === 0) return;

        setIsRefreshing(true);
        try {
            await refreshAllQuotas();
            await fetchCurrentAccount();
            showToast(t('dashboard.toast.refresh_success'), 'success');
        } catch (error) {
            console.error('[Dashboard] Refresh failed:', error);
            showToast(`${t('dashboard.toast.refresh_error')}: ${error}`, 'error');
        } finally {
            setIsRefreshing(false);
        }
    };

    const isInitialLoading = initialFetchStatus === 'loading' && accounts.length === 0;
    const isInitialError = initialFetchStatus === 'error' && accounts.length === 0;
    const isEmptyPool = initialFetchStatus === 'ready' && accounts.length === 0;
    const assetRate = Math.round((stats.available / (stats.total || 1)) * 100);

    return (
        <div className="h-full w-full overflow-y-auto">
            <motion.div
                initial={{ opacity: 0, y: 4 }}
                animate={{ opacity: 1, y: 0 }}
                transition={{ duration: 0.16, ease: [0.16, 1, 0.3, 1] }}
                className="relative z-[1] p-5 space-y-5 max-w-7xl mx-auto"
            >
                {/* 顶部问候与操作栏 */}
                <div className="flex items-center justify-between gap-3">
                    <div className="min-w-0">
                        <h1 className="text-xl sm:text-2xl font-bold tracking-tight text-gray-900 dark:text-base-content truncate">
                            {greetingName
                                ? t('dashboard.hello_named', { name: greetingName })
                                : t('dashboard.hello')}
                        </h1>
                    </div>

                    {/* 刷新全部配额与添加账号操作（统一高度、圆角与字号） */}
                    <div className="flex items-center gap-2 shrink-0">
                        <button
                            type="button"
                            className={`h-9 px-3 sm:px-3.5 bg-blue-600 text-white text-xs font-semibold rounded-xl hover:bg-blue-700 active:scale-[0.98] transition-all flex items-center gap-1.5 shadow-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2 dark:focus-visible:ring-offset-[#0b0c0e] ${isRefreshing || accounts.length === 0 ? 'opacity-60 cursor-not-allowed' : 'cursor-pointer'}`}
                            onClick={handleRefreshPool}
                            disabled={isRefreshing || accounts.length === 0}
                            title={isRefreshing ? t('dashboard.refreshing') : t('accounts.refresh_all', 'Refresh All')}
                        >
                            <RefreshCw className={`w-3.5 h-3.5 shrink-0 ${isRefreshing ? 'animate-spin' : ''}`} aria-hidden="true" />
                            <span className="hidden sm:inline">
                                {isRefreshing ? t('dashboard.refreshing') : t('accounts.refresh_all', 'Refresh All')}
                            </span>
                        </button>
                        <AddAccountDialog
                            onAdd={handleAddAccount}
                            open={addDialogOpen}
                            onOpenChange={setAddDialogOpen}
                            triggerClassName="h-9 px-3 sm:px-3.5 bg-white dark:bg-[#15161b] text-gray-800 dark:text-zinc-200 text-xs font-semibold rounded-xl hover:bg-gray-50 dark:hover:bg-white/[0.06] active:scale-[0.98] transition-all flex items-center gap-1.5 shadow-sm border border-gray-200/80 dark:border-white/[0.12] cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2 dark:focus-visible:ring-offset-[#0b0c0e]"
                            labelClassName="hidden sm:inline"
                        />
                    </div>
                </div>

                {/* 顶栏控制条：仅在存在账号或首屏加载态展示统计视图筛选与运行时防护开关 */}
                {!isEmptyPool && !isInitialError && (
                <div className="flex flex-wrap items-center justify-between gap-2.5 select-none">
                    {/* 左侧：配额视窗 + 账号池范围 */}
                    <div className="flex flex-wrap items-center gap-2">
                        {/* 1. 配额视窗模式切换: 综合加权 / 5H滚动 / 7天周配额 */}
                        <div
                            role="group"
                            aria-label={t('dashboard.weighted_available', '综合加权可用')}
                            className="inline-flex items-center bg-gray-100/90 dark:bg-white/[0.04] p-1 rounded-xl text-xs border border-gray-200/70 dark:border-white/[0.08]"
                        >
                            <button
                                type="button"
                                aria-pressed={quotaView === 'weighted'}
                                onClick={() => setQuotaView('weighted')}
                                className={`h-7 px-2.5 rounded-lg font-medium transition-all cursor-pointer flex items-center gap-1.5 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 ${
                                    quotaView === 'weighted'
                                        ? 'bg-white dark:bg-zinc-800 text-gray-900 dark:text-zinc-100 shadow-sm font-semibold ring-1 ring-black/[0.04] dark:ring-white/[0.10]'
                                        : 'text-gray-600 dark:text-zinc-400 hover:text-gray-900 dark:hover:text-zinc-200'
                                }`}
                                title={t('dashboard.view_mode_weighted_title', '综合加权可用 (5H滚动与周配额木桶短板)')}
                            >
                                <Sparkles className={`w-3.5 h-3.5 shrink-0 ${quotaView === 'weighted' ? 'text-indigo-600 dark:text-indigo-400' : 'text-gray-400 dark:text-zinc-500'}`} aria-hidden="true" />
                                <span>{t('dashboard.view_mode_weighted', '综合加权')}</span>
                            </button>
                            <button
                                type="button"
                                aria-pressed={quotaView === '5h'}
                                onClick={() => setQuotaView('5h')}
                                className={`h-7 px-2.5 rounded-lg font-medium transition-all cursor-pointer flex items-center gap-1.5 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 ${
                                    quotaView === '5h'
                                        ? 'bg-white dark:bg-zinc-800 text-gray-900 dark:text-zinc-100 shadow-sm font-semibold ring-1 ring-black/[0.04] dark:ring-white/[0.10]'
                                        : 'text-gray-600 dark:text-zinc-400 hover:text-gray-900 dark:hover:text-zinc-200'
                                }`}
                                title={t('dashboard.view_mode_title_5h', '5H 滚动：近 5 小时冲刺可用度 (受周配额硬顶约束)')}
                            >
                                <Clock className={`w-3.5 h-3.5 shrink-0 ${quotaView === '5h' ? 'text-emerald-600 dark:text-emerald-400' : 'text-gray-400 dark:text-zinc-500'}`} aria-hidden="true" />
                                <span>{t('dashboard.view_mode_5h', '5H 滚动')}</span>
                            </button>
                            <button
                                type="button"
                                aria-pressed={quotaView === 'weekly'}
                                onClick={() => setQuotaView('weekly')}
                                className={`h-7 px-2.5 rounded-lg font-medium transition-all cursor-pointer flex items-center gap-1.5 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 ${
                                    quotaView === 'weekly'
                                        ? 'bg-white dark:bg-zinc-800 text-gray-900 dark:text-zinc-100 shadow-sm font-semibold ring-1 ring-black/[0.04] dark:ring-white/[0.10]'
                                        : 'text-gray-600 dark:text-zinc-400 hover:text-gray-900 dark:hover:text-zinc-200'
                                }`}
                                title={t('dashboard.view_mode_title_weekly', '7天周配额：本周宏观总预算 (受 5H 瞬时冷却阀门约束)')}
                            >
                                <Calendar className={`w-3.5 h-3.5 shrink-0 ${quotaView === 'weekly' ? 'text-teal-600 dark:text-teal-400' : 'text-gray-400 dark:text-zinc-500'}`} aria-hidden="true" />
                                <span>{t('dashboard.view_mode_weekly', '7天周配额')}</span>
                            </button>
                        </div>

                        {/* 2. 账号池范围筛选: 反代账号 vs 可用账号 */}
                        <div
                            role="group"
                            aria-label={t('dashboard.account_pool', '账号池')}
                            className="inline-flex items-center bg-gray-100/90 dark:bg-white/[0.04] p-1 rounded-xl text-xs border border-gray-200/70 dark:border-white/[0.08]"
                        >
                            <button
                                type="button"
                                aria-pressed={onlyProxyPool}
                                onClick={() => setOnlyProxyPool(true)}
                                className={`h-7 px-2.5 rounded-lg font-medium transition-all cursor-pointer tabular-nums focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 ${
                                    onlyProxyPool
                                        ? 'bg-white dark:bg-zinc-800 text-gray-900 dark:text-zinc-100 shadow-sm font-semibold ring-1 ring-black/[0.04] dark:ring-white/[0.10]'
                                        : 'text-gray-600 dark:text-zinc-400 hover:text-gray-900 dark:hover:text-zinc-200'
                                }`}
                                title={t('dashboard.btn_title_proxy_online', '当前：仅统计参与反代分发的在线账号配额')}
                            >
                                {t('dashboard.btn_proxy_online', { count: stats.proxyOnline, defaultValue: `反代账号 (${stats.proxyOnline})` })}
                            </button>
                            <button
                                type="button"
                                aria-pressed={!onlyProxyPool}
                                onClick={() => setOnlyProxyPool(false)}
                                className={`h-7 px-2.5 rounded-lg font-medium transition-all cursor-pointer tabular-nums focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 ${
                                    !onlyProxyPool
                                        ? 'bg-white dark:bg-zinc-800 text-gray-900 dark:text-zinc-100 shadow-sm font-semibold ring-1 ring-black/[0.04] dark:ring-white/[0.10]'
                                        : 'text-gray-600 dark:text-zinc-400 hover:text-gray-900 dark:hover:text-zinc-200'
                                }`}
                                title={t('dashboard.btn_title_all_available', '当前：统计所有正常未停用的可用账号配额')}
                            >
                                {t('dashboard.btn_all_available', { count: stats.available, defaultValue: `可用账号 (${stats.available})` })}
                            </button>
                        </div>
                    </div>

                    {/* 右侧：自动限流进小黑屋 (独立运行时开关，与筛选组语义分离) */}
                    <button
                        type="button"
                        aria-pressed={qosAutoJail}
                        disabled={!config}
                        onClick={handleToggleQoSAutoJail}
                        className={`h-9 px-3 rounded-xl text-xs font-semibold transition-all flex items-center gap-2 border focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 ${
                            !config
                                ? 'opacity-50 cursor-not-allowed bg-gray-100 dark:bg-white/[0.04] border-gray-200 dark:border-white/[0.08] text-gray-500 dark:text-zinc-500'
                                : qosAutoJail
                                    ? 'cursor-pointer bg-amber-50/90 dark:bg-amber-500/15 border-amber-200 dark:border-amber-500/35 text-amber-800 dark:text-amber-300 shadow-xs hover:bg-amber-100/80 dark:hover:bg-amber-500/20'
                                    : 'cursor-pointer bg-white dark:bg-[#15161b] border-gray-200/80 dark:border-white/[0.10] text-gray-700 dark:text-zinc-300 hover:bg-gray-50 dark:hover:bg-white/[0.06]'
                        }`}
                        title={
                            qosAutoJail
                                ? t('dashboard.qos_auto_jail_enabled_tip', '当前：已开启自动限流进小黑屋。遇响应过长的限速账号将自动隔离并解绑会话（点击关闭）')
                                : t('dashboard.qos_auto_jail_disabled_tip', '当前：已关闭自动小黑屋。直接忽略校验时长，不因首字延迟过长标记疑似限速或解绑会话（点击开启）')
                        }
                    >
                        <ShieldAlert
                            className={`w-3.5 h-3.5 shrink-0 ${qosAutoJail ? 'text-amber-600 dark:text-amber-400' : 'text-gray-400 dark:text-zinc-500'}`}
                            aria-hidden="true"
                        />
                        <span>{t('dashboard.qos_auto_jail', '自动小黑屋')}</span>
                        <span className={`text-[11px] leading-none px-1.5 py-0.5 rounded-md font-mono font-bold ${
                            qosAutoJail
                                ? 'bg-amber-500/20 text-amber-900 dark:text-amber-200'
                                : 'bg-gray-100 dark:bg-white/[0.08] text-gray-600 dark:text-zinc-400'
                        }`}>
                            {qosAutoJail ? t('dashboard.qos_auto_jail_badge_on', '开') : t('dashboard.qos_auto_jail_badge_off', '关')}
                        </span>
                    </button>
                </div>
                )}

                {isInitialLoading ? (
                    <div className="space-y-4" aria-busy="true" aria-label={t('dashboard.refreshing', '加载中...')}>
                        <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-4 gap-3.5 items-stretch">
                            {Array.from({ length: 4 }).map((_, idx) => (
                                <div
                                    key={idx}
                                    className="bg-white dark:bg-[#15161b] rounded-2xl p-5 shadow-sm border border-gray-100 dark:border-white/[0.10] flex flex-col justify-between min-h-[214px] animate-pulse"
                                >
                                    <div className="space-y-4">
                                        <div className="flex items-center justify-between">
                                            <div className="h-5 w-24 rounded-md bg-gray-200/80 dark:bg-white/[0.08]" />
                                            <div className="h-5 w-12 rounded-full bg-gray-100 dark:bg-white/[0.06]" />
                                        </div>
                                        <div className="space-y-2">
                                            <div className="h-8 w-24 rounded-lg bg-gray-200/80 dark:bg-white/[0.08]" />
                                            <div className="h-3.5 w-32 rounded bg-gray-100 dark:bg-white/[0.06]" />
                                        </div>
                                        <div className="h-12 w-full rounded-xl bg-gray-100 dark:bg-white/[0.05]" />
                                    </div>
                                    <div className="pt-3 mt-3 border-t border-gray-100 dark:border-white/[0.08] flex items-center justify-between">
                                        <div className="h-3.5 w-24 rounded bg-gray-100 dark:bg-white/[0.06]" />
                                        <div className="h-3.5 w-12 rounded bg-gray-100 dark:bg-white/[0.06]" />
                                    </div>
                                </div>
                            ))}
                        </div>
                        <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                            {Array.from({ length: 2 }).map((_, idx) => (
                                <div
                                    key={idx}
                                    className="bg-white dark:bg-[#15161b] rounded-2xl p-5 shadow-sm border border-gray-100 dark:border-white/[0.10] min-h-[236px] flex flex-col justify-between animate-pulse"
                                >
                                    <div className="flex items-center justify-between">
                                        <div className="h-5 w-28 rounded-md bg-gray-200/80 dark:bg-white/[0.08]" />
                                        <div className="h-7 w-44 rounded-xl bg-gray-100 dark:bg-white/[0.06]" />
                                    </div>
                                    <div className="space-y-2.5 my-4">
                                        <div className="h-12 w-full rounded-xl bg-gray-100 dark:bg-white/[0.05]" />
                                        <div className="h-12 w-full rounded-xl bg-gray-100 dark:bg-white/[0.05]" />
                                    </div>
                                    <div className="h-9 w-full rounded-xl bg-gray-100 dark:bg-white/[0.06]" />
                                </div>
                            ))}
                        </div>
                    </div>
                ) : isInitialError ? (
                    <div className="bg-white dark:bg-[#15161b] rounded-2xl p-8 sm:p-10 shadow-sm dark:shadow-xl dark:shadow-black/30 border border-rose-200/70 dark:border-rose-500/25 flex flex-col items-center justify-center text-center">
                        <div className="w-12 h-12 rounded-2xl bg-rose-50 dark:bg-rose-500/15 border border-rose-100 dark:border-rose-500/25 flex items-center justify-center text-rose-600 dark:text-rose-400 mb-4">
                            <AlertTriangle className="w-6 h-6" aria-hidden="true" />
                        </div>
                        <h2 className="text-base font-semibold text-gray-900 dark:text-zinc-100">
                            {t('dashboard.load_accounts_failed', '账号列表加载失败')}
                        </h2>
                        {initialFetchError && (
                            <p className="text-xs text-gray-600 dark:text-zinc-400 mt-1.5 max-w-md break-words">
                                {initialFetchError}
                            </p>
                        )}
                        <div className="mt-5 flex flex-wrap items-center justify-center gap-2.5">
                            <button
                                type="button"
                                onClick={() => void runInitialAccountsLoad()}
                                className="h-9 px-4 bg-blue-600 hover:bg-blue-700 active:scale-[0.98] text-white text-xs font-semibold rounded-xl transition-all flex items-center gap-1.5 shadow-sm cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2 dark:focus-visible:ring-offset-[#15161b]"
                            >
                                <RefreshCw className="w-3.5 h-3.5" aria-hidden="true" />
                                <span>{t('common.retry', '重试')}</span>
                            </button>
                        </div>
                    </div>
                ) : isEmptyPool ? (
                    <div className="bg-white dark:bg-[#15161b] rounded-2xl p-8 sm:p-10 shadow-sm dark:shadow-xl dark:shadow-black/30 border border-gray-100 dark:border-white/[0.10] flex flex-col items-center justify-center text-center">
                        <div className="w-12 h-12 rounded-2xl bg-blue-50 dark:bg-blue-500/15 border border-blue-100 dark:border-blue-500/25 flex items-center justify-center text-blue-600 dark:text-blue-400 mb-4">
                            <Users className="w-6 h-6" aria-hidden="true" />
                        </div>
                        <h2 className="text-base font-semibold text-gray-900 dark:text-zinc-100">
                            {t('dashboard.no_accounts', '账号池暂无账号')}
                        </h2>
                        <p className="text-sm text-gray-600 dark:text-zinc-400 mt-1.5 max-w-md">
                            {t('dashboard.empty_pool_desc', '添加账号后即可在此查看配额水位、健康状态与客户端最佳切换推荐。')}
                        </p>
                        <div className="mt-5 flex flex-wrap items-center justify-center gap-2.5">
                            <button
                                type="button"
                                onClick={() => setAddDialogOpen(true)}
                                className="h-9 px-4 bg-blue-600 hover:bg-blue-700 active:scale-[0.98] text-white text-xs font-semibold rounded-xl transition-all flex items-center gap-1.5 shadow-sm cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2 dark:focus-visible:ring-offset-[#15161b]"
                            >
                                <Plus className="w-4 h-4 shrink-0" aria-hidden="true" />
                                <span>{t('accounts.add_account', '添加账号')}</span>
                            </button>
                            <button
                                type="button"
                                onClick={() => navigate('/accounts')}
                                className="h-9 px-4 bg-gray-100 hover:bg-gray-200/80 dark:bg-white/[0.06] dark:hover:bg-white/[0.10] text-gray-800 dark:text-zinc-200 text-xs font-semibold rounded-xl transition-colors flex items-center gap-1.5 cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                            >
                                <span>{t('dashboard.view_all_accounts', '查看所有账号')}</span>
                                <ArrowRight className="w-3.5 h-3.5" aria-hidden="true" />
                            </button>
                        </div>
                    </div>
                ) : (
                    <>
                        {/* 核心 Bento 4 卡矩阵 */}
                        <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-4 gap-3.5 items-stretch">
                            {/* 卡片 1: 账号底座资产 */}
                            <div className="bg-white dark:bg-[#15161b] rounded-2xl p-5 shadow-sm dark:shadow-xl dark:shadow-black/30 border border-gray-100 dark:border-white/[0.10] flex flex-col justify-between relative overflow-hidden">
                                <div className="space-y-3.5">
                                    <div className="flex items-center justify-between gap-2">
                                        <div className="flex items-center gap-2 min-w-0">
                                            <div className="p-1.5 rounded-lg bg-emerald-50 dark:bg-emerald-500/15 text-emerald-700 dark:text-emerald-400 border border-emerald-100/80 dark:border-emerald-500/20 shrink-0">
                                                <Zap className="w-4 h-4" aria-hidden="true" />
                                            </div>
                                            <span className="text-xs font-bold text-gray-800 dark:text-zinc-200 truncate">
                                                {t('dashboard.accounts_health', '账号底座资产')}
                                            </span>
                                        </div>
                                        <span className="px-2 py-0.5 rounded-md text-[11px] font-mono tabular-nums font-semibold bg-emerald-50 dark:bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-200/60 dark:border-emerald-500/25 shrink-0">
                                            {stats.available}/{stats.total}
                                        </span>
                                    </div>

                                    {/* 核心大数字 */}
                                    <div>
                                        <div className="flex items-baseline gap-1.5">
                                            <span className="text-3xl font-bold font-mono tabular-nums tracking-tight leading-none text-gray-900 dark:text-white">
                                                {stats.available}
                                            </span>
                                            <span className="text-sm font-medium text-gray-500 dark:text-zinc-400 tabular-nums">
                                                / {stats.total} {t('dashboard.available_accounts_unit', '可用')}
                                            </span>
                                        </div>
                                        <div className="text-xs text-gray-600 dark:text-zinc-400 mt-1.5 flex items-center gap-1 min-w-0">
                                            {stats.proxyOnline > 0 && (
                                                <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600 dark:text-emerald-400 shrink-0" aria-hidden="true" />
                                            )}
                                            <span className="truncate">
                                                {stats.proxyOnline > 0
                                                    ? stripLeadingStatusGlyph(
                                                        t('dashboard.proxy_joined_pool', {
                                                            count: stats.proxyOnline,
                                                            defaultValue: `${stats.proxyOnline} 个账号已加入反代服务池`,
                                                        })
                                                    )
                                                    : t('dashboard.disabled_accounts_desc', '手动停用/待开启')
                                                }
                                            </span>
                                        </div>
                                    </div>

                                    {/* 资产可用率进度条 */}
                                    <div className="pt-1 min-h-[56px] flex flex-col justify-end">
                                        <div className="p-2.5 rounded-xl bg-gray-50/80 dark:bg-white/[0.03] border border-gray-100 dark:border-white/[0.06] space-y-2">
                                            <div className="flex items-center justify-between text-[11px]">
                                                <span className="text-gray-600 dark:text-zinc-400 font-medium">
                                                    {t('dashboard.asset_rate', '资产率')}
                                                </span>
                                                <span className="font-mono tabular-nums font-bold text-emerald-700 dark:text-emerald-300">
                                                    {assetRate}%
                                                </span>
                                            </div>
                                            <div className="w-full bg-gray-200/80 dark:bg-white/10 h-1.5 rounded-full overflow-hidden">
                                                <div
                                                    className="bg-emerald-500 dark:bg-emerald-400 h-full rounded-full transition-all duration-300"
                                                    style={{ width: `${assetRate}%` }}
                                                />
                                            </div>
                                        </div>
                                    </div>
                                </div>

                                {/* 底部操作栏 */}
                                <div className="pt-3 mt-3 border-t border-gray-100 dark:border-white/[0.08] flex items-center justify-between gap-2 text-xs min-h-[28px]">
                                    <span className="text-xs text-gray-600 dark:text-zinc-400 truncate">
                                        {stats.proxyDisabled > 0
                                            ? t('dashboard.active_with_disabled_hint', {
                                                count: stats.proxyDisabled,
                                                defaultValue: `${stats.proxyDisabled} 个正常账号已暂停反代`,
                                            })
                                            : t('dashboard.total_accounts_desc', '已录入配置的全部账号')
                                        }
                                    </span>
                                    <button
                                        type="button"
                                        onClick={() => navigate('/accounts')}
                                        className="px-2.5 py-1 bg-gray-100 hover:bg-gray-200/80 dark:bg-white/[0.08] dark:hover:bg-white/[0.14] text-gray-800 dark:text-zinc-200 text-xs font-semibold rounded-lg transition-colors flex items-center gap-1 whitespace-nowrap shrink-0 cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                                    >
                                        <span>{t('dashboard.view_all_accounts', '查看账号')}</span>
                                        <ArrowRight className="w-3 h-3 shrink-0" aria-hidden="true" />
                                    </button>
                                </div>
                            </div>

                            {/* 卡片 2: Gemini 算力池 */}
                            <div className="bg-white dark:bg-[#15161b] rounded-2xl p-5 shadow-sm dark:shadow-xl dark:shadow-black/30 border border-gray-100 dark:border-white/[0.10] flex flex-col justify-between">
                                <div className="space-y-3.5">
                                    <div className="flex items-center justify-between gap-2">
                                        <div className="flex items-center gap-2 min-w-0">
                                            <div className="p-1.5 rounded-lg bg-emerald-50 dark:bg-emerald-500/15 text-emerald-700 dark:text-emerald-400 border border-emerald-100/80 dark:border-emerald-500/20 shrink-0">
                                                <Sparkles className="w-4 h-4" aria-hidden="true" />
                                            </div>
                                            <span className="text-xs font-bold text-gray-800 dark:text-zinc-200 truncate">
                                                {t('accounts.quota_group_gemini', 'Gemini 模型')}
                                            </span>
                                        </div>
                                        <span className={`px-2 py-0.5 rounded-md text-[11px] font-semibold shrink-0 ${
                                            geminiQuotaValue >= 50
                                                ? 'bg-emerald-50 text-emerald-700 border border-emerald-200/60 dark:bg-emerald-500/15 dark:text-emerald-300 dark:border-emerald-500/25'
                                                : 'bg-amber-50 text-amber-800 border border-amber-200/60 dark:bg-amber-500/15 dark:text-amber-300 dark:border-amber-500/25'
                                        }`}>
                                            {geminiQuotaValue >= 50 ? t('dashboard.quota_sufficient_short', '充足') : t('dashboard.quota_tight_short', '偏紧')}
                                        </span>
                                    </div>

                                    {/* 核心大字 (随 quotaView 联动) */}
                                    <div>
                                        <div className="text-3xl font-bold font-mono tabular-nums tracking-tight leading-none text-gray-900 dark:text-white">
                                            {geminiQuotaValue}%
                                        </div>
                                        <div className="text-xs text-gray-600 dark:text-zinc-400 mt-1.5 truncate">
                                            {geminiQuotaLabel}
                                        </div>
                                    </div>

                                    {/* 双核配额微度规 */}
                                    <div className="pt-1 min-h-[56px] flex flex-col justify-end">
                                        <div className="grid grid-cols-2 gap-2">
                                            {/* 5H 滚动子卡槽 */}
                                            <button
                                                type="button"
                                                aria-pressed={quotaView === '5h'}
                                                onClick={() => setQuotaView('5h')}
                                                className={`p-2 rounded-xl border text-left transition-all duration-150 cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500 ${
                                                    quotaView === '5h'
                                                        ? 'bg-emerald-50/90 border-emerald-300/80 dark:bg-emerald-500/15 dark:border-emerald-500/45 shadow-xs'
                                                        : 'bg-gray-50/80 hover:bg-gray-100/80 dark:bg-white/[0.03] dark:hover:bg-white/[0.07] border-gray-100 dark:border-white/[0.08]'
                                                }`}
                                            >
                                                <div className="flex items-center justify-between gap-1 mb-1.5 min-w-0">
                                                    <span className={`text-[11px] font-medium truncate min-w-0 ${quotaView === '5h' ? 'text-emerald-800 dark:text-emerald-300 font-semibold' : 'text-gray-600 dark:text-zinc-400'}`}>
                                                        {t('dashboard.view_mode_5h', '5H 滚动')}
                                                    </span>
                                                    <span className={`font-mono tabular-nums text-xs font-bold shrink-0 ${quotaView === '5h' ? 'text-emerald-800 dark:text-emerald-200' : 'text-gray-800 dark:text-zinc-200'}`}>
                                                        {stats.gemini.avg5h}%
                                                    </span>
                                                </div>
                                                <div className="h-1.5 w-full bg-gray-200/80 dark:bg-white/10 rounded-full overflow-hidden">
                                                    <div
                                                        className="h-full bg-emerald-500 dark:bg-emerald-400 rounded-full transition-all duration-300"
                                                        style={{ width: `${Math.min(stats.gemini.avg5h, 100)}%` }}
                                                    />
                                                </div>
                                            </button>

                                            {/* 7天周配额子卡槽 */}
                                            <button
                                                type="button"
                                                aria-pressed={quotaView === 'weekly'}
                                                onClick={() => setQuotaView('weekly')}
                                                className={`p-2 rounded-xl border text-left transition-all duration-150 cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-teal-500 ${
                                                    quotaView === 'weekly'
                                                        ? 'bg-teal-50/90 border-teal-300/80 dark:bg-teal-500/15 dark:border-teal-500/45 shadow-xs'
                                                        : 'bg-gray-50/80 hover:bg-gray-100/80 dark:bg-white/[0.03] dark:hover:bg-white/[0.07] border-gray-100 dark:border-white/[0.08]'
                                                }`}
                                            >
                                                <div className="flex items-center justify-between gap-1 mb-1.5 min-w-0">
                                                    <span className={`text-[11px] font-medium truncate min-w-0 ${quotaView === 'weekly' ? 'text-teal-800 dark:text-teal-300 font-semibold' : 'text-gray-600 dark:text-zinc-400'}`}>
                                                        {t('dashboard.view_mode_weekly', '7天周配额')}
                                                    </span>
                                                    <span className={`font-mono tabular-nums text-xs font-bold shrink-0 ${quotaView === 'weekly' ? 'text-teal-800 dark:text-teal-200' : 'text-gray-800 dark:text-zinc-200'}`}>
                                                        {stats.gemini.avgWeekly}%
                                                    </span>
                                                </div>
                                                <div className="h-1.5 w-full bg-gray-200/80 dark:bg-white/10 rounded-full overflow-hidden">
                                                    <div
                                                        className="h-full bg-teal-500 dark:bg-teal-400 rounded-full transition-all duration-300"
                                                        style={{ width: `${Math.min(stats.gemini.avgWeekly, 100)}%` }}
                                                    />
                                                </div>
                                            </button>
                                        </div>
                                    </div>
                                </div>

                                <div className="pt-3 mt-3 border-t border-gray-100 dark:border-white/[0.08] text-xs text-gray-600 dark:text-zinc-400 flex items-center justify-between gap-2 min-h-[28px]">
                                    <span className="truncate">{t('dashboard.gemini_group_desc', '包含 Pro / Flash / 绘图')}</span>
                                    {stats.gemini.zeroWeeklyCount > 0 && (
                                        <span className="text-rose-600 dark:text-rose-400 font-semibold flex items-center gap-1 tabular-nums shrink-0">
                                            <AlertTriangle className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
                                            <span>{stats.gemini.zeroWeeklyCount} {t('dashboard.circuit_break', '熔断')}</span>
                                        </span>
                                    )}
                                </div>
                            </div>

                            {/* 卡片 3: Claude & GPT 算力池 */}
                            <div className="bg-white dark:bg-[#15161b] rounded-2xl p-5 shadow-sm dark:shadow-xl dark:shadow-black/30 border border-gray-100 dark:border-white/[0.10] flex flex-col justify-between">
                                <div className="space-y-3.5">
                                    <div className="flex items-center justify-between gap-2">
                                        <div className="flex items-center gap-2 min-w-0">
                                            <div className="p-1.5 rounded-lg bg-cyan-50 dark:bg-cyan-500/15 text-cyan-700 dark:text-cyan-400 border border-cyan-100/80 dark:border-cyan-500/20 shrink-0">
                                                <Bot className="w-4 h-4" aria-hidden="true" />
                                            </div>
                                            <span className="text-xs font-bold text-gray-800 dark:text-zinc-200 truncate">
                                                {t('accounts.quota_group_claude', 'Claude & GPT')}
                                            </span>
                                        </div>
                                        <span className={`px-2 py-0.5 rounded-md text-[11px] font-semibold shrink-0 ${
                                            claudeQuotaValue === null
                                                ? 'bg-gray-100 text-gray-600 border border-gray-200/70 dark:bg-white/10 dark:text-zinc-400 dark:border-white/10'
                                                : claudeQuotaValue >= 50
                                                    ? 'bg-emerald-50 text-emerald-700 border border-emerald-200/60 dark:bg-emerald-500/15 dark:text-emerald-300 dark:border-emerald-500/25'
                                                    : 'bg-amber-50 text-amber-800 border border-amber-200/60 dark:bg-amber-500/15 dark:text-amber-300 dark:border-amber-500/25'
                                        }`}>
                                            {claudeQuotaValue === null ? '-' : (claudeQuotaValue >= 50 ? t('dashboard.quota_sufficient_short', '充足') : t('dashboard.quota_tight_short', '偏紧'))}
                                        </span>
                                    </div>

                                    {/* 核心大字 (随 quotaView 联动) */}
                                    <div>
                                        <div className="text-3xl font-bold font-mono tabular-nums tracking-tight leading-none text-gray-900 dark:text-white">
                                            {claudeQuotaValue !== null ? `${claudeQuotaValue}%` : '-'}
                                        </div>
                                        <div className="text-xs text-gray-600 dark:text-zinc-400 mt-1.5 truncate">
                                            {claudeQuotaLabel}
                                        </div>
                                    </div>

                                    {/* 双核配额微度规 */}
                                    <div className="pt-1 min-h-[56px] flex flex-col justify-end">
                                        <div className="grid grid-cols-2 gap-2">
                                            {/* 5H 滚动子卡槽 */}
                                            <button
                                                type="button"
                                                aria-pressed={quotaView === '5h'}
                                                onClick={() => setQuotaView('5h')}
                                                className={`p-2 rounded-xl border text-left transition-all duration-150 cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-500 ${
                                                    quotaView === '5h'
                                                        ? 'bg-cyan-50/90 border-cyan-300/80 dark:bg-cyan-500/15 dark:border-cyan-500/45 shadow-xs'
                                                        : 'bg-gray-50/80 hover:bg-gray-100/80 dark:bg-white/[0.03] dark:hover:bg-white/[0.07] border-gray-100 dark:border-white/[0.08]'
                                                }`}
                                            >
                                                <div className="flex items-center justify-between gap-1 mb-1.5 min-w-0">
                                                    <span className={`text-[11px] font-medium truncate min-w-0 ${quotaView === '5h' ? 'text-cyan-800 dark:text-cyan-300 font-semibold' : 'text-gray-600 dark:text-zinc-400'}`}>
                                                        {t('dashboard.view_mode_5h', '5H 滚动')}
                                                    </span>
                                                    <span className={`font-mono tabular-nums text-xs font-bold shrink-0 ${quotaView === '5h' ? 'text-cyan-800 dark:text-cyan-200' : 'text-gray-800 dark:text-zinc-200'}`}>
                                                        {hasClaudePool ? `${stats.claude.avg5h}%` : '-'}
                                                    </span>
                                                </div>
                                                <div className="h-1.5 w-full bg-gray-200/80 dark:bg-white/10 rounded-full overflow-hidden">
                                                    <div
                                                        className="h-full bg-cyan-500 dark:bg-cyan-400 rounded-full transition-all duration-300"
                                                        style={{ width: `${hasClaudePool ? Math.min(stats.claude.avg5h, 100) : 0}%` }}
                                                    />
                                                </div>
                                            </button>

                                            {/* 7天周配额子卡槽 */}
                                            <button
                                                type="button"
                                                aria-pressed={quotaView === 'weekly'}
                                                onClick={() => setQuotaView('weekly')}
                                                className={`p-2 rounded-xl border text-left transition-all duration-150 cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-indigo-500 ${
                                                    quotaView === 'weekly'
                                                        ? 'bg-indigo-50/90 border-indigo-300/80 dark:bg-indigo-500/15 dark:border-indigo-500/45 shadow-xs'
                                                        : 'bg-gray-50/80 hover:bg-gray-100/80 dark:bg-white/[0.03] dark:hover:bg-white/[0.07] border-gray-100 dark:border-white/[0.08]'
                                                }`}
                                            >
                                                <div className="flex items-center justify-between gap-1 mb-1.5 min-w-0">
                                                    <span className={`text-[11px] font-medium truncate min-w-0 ${quotaView === 'weekly' ? 'text-indigo-800 dark:text-indigo-300 font-semibold' : 'text-gray-600 dark:text-zinc-400'}`}>
                                                        {t('dashboard.view_mode_weekly', '7天周配额')}
                                                    </span>
                                                    <span className={`font-mono tabular-nums text-xs font-bold shrink-0 ${quotaView === 'weekly' ? 'text-indigo-800 dark:text-indigo-200' : 'text-gray-800 dark:text-zinc-200'}`}>
                                                        {hasClaudePool ? `${stats.claude.avgWeekly}%` : '-'}
                                                    </span>
                                                </div>
                                                <div className="h-1.5 w-full bg-gray-200/80 dark:bg-white/10 rounded-full overflow-hidden">
                                                    <div
                                                        className="h-full bg-indigo-500 dark:bg-indigo-400 rounded-full transition-all duration-300"
                                                        style={{ width: `${hasClaudePool ? Math.min(stats.claude.avgWeekly, 100) : 0}%` }}
                                                    />
                                                </div>
                                            </button>
                                        </div>
                                    </div>
                                </div>

                                <div className="pt-3 mt-3 border-t border-gray-100 dark:border-white/[0.08] text-xs text-gray-600 dark:text-zinc-400 flex items-center justify-between gap-2 min-h-[28px]">
                                    <span className="truncate">{t('dashboard.claude_group_desc', '第三方多模态池')}</span>
                                    {stats.claude.zeroWeeklyCount > 0 && (
                                        <span className="text-rose-600 dark:text-rose-400 font-semibold flex items-center gap-1 tabular-nums shrink-0">
                                            <AlertTriangle className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
                                            <span>{stats.claude.zeroWeeklyCount} {t('dashboard.circuit_break', '熔断')}</span>
                                        </span>
                                    )}
                                </div>
                            </div>

                            {/* 卡片 4: 调度风控与健康水位 (可点击跳转异常筛选) */}
                            <div
                                role="button"
                                tabIndex={0}
                                onClick={() => navigate('/accounts', { state: { filter: 'abnormal' } })}
                                onKeyDown={(e) => {
                                    if (e.key === 'Enter' || e.key === ' ') {
                                        e.preventDefault();
                                        navigate('/accounts', { state: { filter: 'abnormal' } });
                                    }
                                }}
                                className="bg-white dark:bg-[#15161b] rounded-2xl p-5 shadow-sm dark:shadow-xl dark:shadow-black/30 border border-gray-100 dark:border-white/[0.10] flex flex-col justify-between cursor-pointer group hover:border-gray-300 dark:hover:border-white/25 hover:shadow-md transition-all focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                                title={t('dashboard.view_abnormal_accounts', '点击前往账号列表查看异常与风控详情')}
                            >
                                <div className="space-y-3.5">
                                    <div className="flex items-center justify-between gap-2">
                                        <div className="flex items-center gap-2 min-w-0">
                                            <div className="p-1.5 rounded-lg bg-purple-50 dark:bg-purple-500/15 text-purple-700 dark:text-purple-400 border border-purple-100/80 dark:border-purple-500/20 shrink-0">
                                                <Activity className="w-4 h-4" aria-hidden="true" />
                                            </div>
                                            <span className="text-xs font-bold text-gray-800 dark:text-zinc-200 truncate">
                                                {t('dashboard.health_and_risk', '健康度 & 风控')}
                                            </span>
                                        </div>
                                        <span className={`px-2 py-0.5 rounded-md text-[11px] font-semibold shrink-0 ${
                                            stats.abnormal === 0
                                                ? 'bg-emerald-50 text-emerald-700 border border-emerald-200/60 dark:bg-emerald-500/15 dark:text-emerald-300 dark:border-emerald-500/25'
                                                : 'bg-rose-50 text-rose-700 border border-rose-200/60 dark:bg-rose-500/20 dark:text-rose-300 dark:border-rose-500/35'
                                        }`}>
                                            {stats.abnormal === 0
                                                ? t('dashboard.health_all_green', '全绿无风险')
                                                : t('dashboard.abnormal_badge', { count: stats.abnormal, defaultValue: `${stats.abnormal} 异常` })
                                            }
                                        </span>
                                    </div>

                                    {/* 核心大字 */}
                                    <div>
                                        <div className="text-3xl font-bold font-mono tabular-nums tracking-tight leading-none text-gray-900 dark:text-white">
                                            {assetRate}%
                                        </div>
                                        <div className="text-xs text-gray-600 dark:text-zinc-400 mt-1.5 truncate">
                                            {t('dashboard.health_available_rate', '健康可用率')}
                                        </div>
                                    </div>

                                    {/* 按实际账号规模（上限 12 格）量化健康胶囊柱 */}
                                    <div className="pt-1 min-h-[56px] flex flex-col justify-end">
                                        {(() => {
                                            const total = stats.total || 1;
                                            const barCount = stats.total > 0 && stats.total < 12 ? stats.total : 12;
                                            const availableCount = stats.available;
                                            const abnormalCount = stats.abnormal;
                                            const disabledCount = Math.max(0, stats.total - availableCount - abnormalCount);

                                            const shares = [
                                                { type: 'available', count: availableCount, raw: (availableCount / total) * barCount },
                                                { type: 'disabled', count: disabledCount, raw: (disabledCount / total) * barCount },
                                                { type: 'abnormal', count: abnormalCount, raw: (abnormalCount / total) * barCount },
                                            ];

                                            const bars = shares.map((s) => ({
                                                type: s.type,
                                                floor: Math.floor(s.raw),
                                                remainder: s.raw - Math.floor(s.raw),
                                                count: s.count > 0 ? Math.max(1, Math.floor(s.raw)) : 0,
                                            }));

                                            let currentTotal = bars.reduce((acc, b) => acc + b.count, 0);
                                            if (currentTotal > barCount) {
                                                while (currentTotal > barCount) {
                                                    const candidates = bars.filter((b) => b.count > 1).sort((a, b) => a.remainder - b.remainder);
                                                    if (candidates.length > 0) {
                                                        candidates[0].count--;
                                                        currentTotal--;
                                                    } else break;
                                                }
                                            } else if (currentTotal < barCount) {
                                                while (currentTotal < barCount) {
                                                    const candidates = [...bars].sort((a, b) => b.remainder - a.remainder);
                                                    candidates[0].count++;
                                                    currentTotal++;
                                                }
                                            }

                                            const availableBars = bars.find((b) => b.type === 'available')?.count || 0;
                                            const abnormalBars = bars.find((b) => b.type === 'abnormal')?.count || 0;

                                            return (
                                                <div
                                                    className="flex items-center gap-1.5 h-14 px-3 bg-gray-50/80 dark:bg-black/35 rounded-xl border border-gray-100 dark:border-white/[0.08]"
                                                    title={`${availableCount} ${t('dashboard.available_accounts_unit', '可用')} · ${disabledCount} ${t('dashboard.disabled_accounts', '停用')} · ${abnormalCount} ${t('dashboard.abnormal_accounts', '异常')}`}
                                                >
                                                    {Array.from({ length: barCount }).map((_, idx) => {
                                                        let colorClass = 'bg-gray-200 dark:bg-white/15';
                                                        if (idx < availableBars) {
                                                            colorClass = 'bg-emerald-500 dark:bg-emerald-400';
                                                        } else if (idx >= barCount - abnormalBars) {
                                                            colorClass = 'bg-rose-500 motion-safe:animate-pulse';
                                                        }

                                                        return (
                                                            <div
                                                                key={idx}
                                                                className={`flex-1 h-7 rounded-md transition-colors duration-200 ${colorClass}`}
                                                            />
                                                        );
                                                    })}
                                                </div>
                                            );
                                        })()}
                                    </div>
                                </div>

                                <div className="pt-3 mt-3 border-t border-gray-100 dark:border-white/[0.08] text-xs flex items-center justify-between gap-2 min-h-[28px]">
                                    <span className={`flex items-center gap-1.5 min-w-0 truncate ${stats.abnormal > 0 ? 'text-rose-600 dark:text-rose-400 font-medium' : 'text-gray-600 dark:text-zinc-400'}`}>
                                        {stats.abnormal > 0 ? (
                                            <AlertTriangle className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
                                        ) : (
                                            <CheckCircle2 className="w-3.5 h-3.5 text-emerald-600 dark:text-emerald-400 shrink-0" aria-hidden="true" />
                                        )}
                                        <span className="truncate">
                                            {stats.abnormal > 0
                                                ? stripLeadingStatusGlyph(t('dashboard.abnormal_accounts_has_risk', '需处理风控验证 / 封禁'))
                                                : stripLeadingStatusGlyph(t('dashboard.abnormal_accounts_no_risk', '零风控异常账号'))
                                            }
                                        </span>
                                    </span>
                                    <span className="inline-flex items-center gap-1 font-mono tabular-nums font-semibold text-gray-700 dark:text-zinc-200 shrink-0">
                                        <span>{stats.available}/{stats.total}</span>
                                        <ArrowRight className="w-3.5 h-3.5 text-gray-400 dark:text-zinc-500 group-hover:text-gray-700 dark:group-hover:text-zinc-200 group-hover:translate-x-0.5 transition-all" aria-hidden="true" />
                                    </span>
                                </div>
                            </div>
                        </div>

                        {/* 双栏布局 */}
                        <div className="grid grid-cols-1 md:grid-cols-2 gap-4 items-stretch">
                            <CurrentAccount
                                account={currentAccount}
                                accounts={accounts}
                                activeClients={activeClients}
                                selectedClient={selectedClient}
                                onSelectClient={handleSelectClient}
                                onSwitch={(targetIde) => navigate('/accounts', { state: { targetIde } })}
                            />
                            <BestAccounts
                                accounts={accounts}
                                currentAccountId={currentAccount?.id}
                                activeClients={activeClients}
                                selectedClient={selectedClient}
                                onSelectClient={handleSelectClient}
                                onSwitch={handleSwitch}
                            />
                        </div>
                    </>
                )}
            </motion.div>
        </div>
    );
}

export default Dashboard;
