import { supplementUnified } from './ChannelBadge';
import { authorizationKey } from '../../utils/accountChannels';
import { useState, useEffect, useRef } from 'react';
import { createPortal } from 'react-dom';
import { Plus, Database, Globe, Loader2, CheckCircle2, XCircle, Copy, Check, Info, Link2, Network, ChevronDown } from 'lucide-react';
import { useAccountStore } from '../../stores/useAccountStore';
import { useTranslation } from 'react-i18next';
import { listen } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-dialog';
import { request as invoke } from '../../utils/request';
import { isTauri } from '../../utils/env';
import { copyToClipboard } from '../../utils/clipboard';
import { showToast } from '../common/ToastContainer';
import * as accountService from '../../services/accountService';
import type { ProxyEntry, ProxyPoolConfig } from '../../types/config';

interface AddAccountDialogProps {
    onAdd: (email: string, refreshToken: string, proxyOptions?: accountService.AddAccountProxyOptions) => Promise<void>;
    showText?: boolean;
    triggerClassName?: string;
    labelClassName?: string;
    open?: boolean;
    onOpenChange?: (open: boolean) => void;
}

type Status = 'idle' | 'loading' | 'success' | 'error';

const OAUTH_BROADCAST_CHANNEL = 'abv-oauth-channel';

function isLoopbackHostname(hostname: string): boolean {
    const clean = hostname.trim().replace(/^\[|\]$/g, '').toLowerCase();
    return clean === 'localhost' || clean === '127.0.0.1' || clean === '::1';
}

function isTrustedOAuthMessageOrigin(origin: string, currentLocation: Location): boolean {
    if (!origin) return true;
    if (origin === currentLocation.origin) return true;
    try {
        const parsed = new URL(origin);
        return (
            isLoopbackHostname(parsed.hostname) &&
            isLoopbackHostname(currentLocation.hostname) &&
            parsed.port === currentLocation.port
        );
    } catch {
        return false;
    }
}

function AddAccountDialog({ onAdd, showText = true, triggerClassName, labelClassName, open: controlledOpen, onOpenChange }: AddAccountDialogProps) {
    const { t } = useTranslation();
    const fetchAccounts = useAccountStore(state => state.fetchAccounts);
    const [internalOpen, setInternalOpen] = useState(false);
    const isOpen = controlledOpen !== undefined ? controlledOpen : internalOpen;
    const setIsOpen = (next: boolean) => {
        if (controlledOpen === undefined) {
            setInternalOpen(next);
        }
        onOpenChange?.(next);
    };
    const [activeTab, setActiveTab] = useState<'oauth' | 'token' | 'import'>(isTauri() ? 'oauth' : 'token');
    const [accountType, setAccountType] = useState<'personal' | 'unified' | 'enterprise'>('unified');
    const clientKey = { personal: 'antigravity_enterprise', unified: 'antigravity_unified', enterprise: 'antigravity_gcp' }[accountType];
    const modern = accountType !== 'personal';

    function selectChannel(type: typeof accountType) {
        if (type === accountType) return;
        setAccountType(type);
        setOauthUrl('');
        setOauthUrlCopied(false);
        setManualCode('');
        setMessage('');
        setStatus('idle');
    }
    const [refreshToken, setRefreshToken] = useState('');
    const [oauthUrl, setOauthUrl] = useState('');
    const [oauthUrlCopied, setOauthUrlCopied] = useState(false);
    const [manualCode, setManualCode] = useState('');
    const [proxyNodes, setProxyNodes] = useState<ProxyEntry[]>([]);
    const [selectedProxyId, setSelectedProxyId] = useState('');
    const [strictProxy, setStrictProxy] = useState(false);

    // UI State
    const [status, setStatus] = useState<Status>('idle');
    const [message, setMessage] = useState('');

    const { startOAuthLogin, completeOAuthLogin, cancelOAuthLogin, importFromDb, importFromCustomDb } = useAccountStore();

    const oauthUrlRef = useRef(oauthUrl);
    const statusRef = useRef(status);
    const activeTabRef = useRef(activeTab);
    const isOpenRef = useRef(isOpen);
    const manualInputRef = useRef<HTMLInputElement>(null);
    const webOAuthCleanupRef = useRef<(() => void) | null>(null);
    // Snapshot of account ids taken when a web OAuth flow starts, so a late manual
    // code submission can detect that the callback already completed the login.
    const oauthBaselineRef = useRef<Set<string> | null>(null);

    useEffect(() => {
        oauthUrlRef.current = oauthUrl;
        statusRef.current = status;
        activeTabRef.current = activeTab;
        isOpenRef.current = isOpen;
    }, [oauthUrl, status, activeTab, isOpen]);

    useEffect(() => {
        if (!isOpen) {
            webOAuthCleanupRef.current?.();
            webOAuthCleanupRef.current = null;
        }
        return () => {
            webOAuthCleanupRef.current?.();
            webOAuthCleanupRef.current = null;
        };
    }, [isOpen]);

    // Reset channel to default when opened via controlled open prop (matching internal trigger button)
    useEffect(() => {
        if (isOpen && controlledOpen !== undefined) {
            selectChannel('unified');
        }
    }, [isOpen, controlledOpen]);

    // Reset state when dialog opens or tab changes
    useEffect(() => {
        if (isOpen) {
            resetState();
        }
    }, [isOpen, activeTab]);

    // Listen for OAuth URL
    useEffect(() => {
        if (!isTauri()) return;
        let disposed = false;

        const unlistenPromise = listen('oauth-url-generated', (event) => {
            if (disposed) return;
            setOauthUrl(event.payload as string);
            // 自动复制到剪贴板? 可选，这里只设置状态让用户手动复制
        });

        return () => {
            disposed = true;
            void unlistenPromise.then((fn) => fn()).catch(() => {});
        };
    }, []);

    // Listen for OAuth callback completion (user may open the URL manually without clicking Start)
    useEffect(() => {
        if (!isTauri()) return;
        let disposed = false;

        const unlistenPromise = listen('oauth-callback-received', async () => {
            if (disposed) return;
            if (!isOpenRef.current) return;
            if (activeTabRef.current !== 'oauth') return;
            if (statusRef.current === 'loading' || statusRef.current === 'success') return;
            if (!oauthUrlRef.current) return;

            // Auto-complete: exchange code and save account (no browser open)
            setStatus('loading');
            setMessage(`${t('accounts.add.tabs.oauth')}...`);

            try {
                await completeOAuthLogin();
                setStatus('success');
                setMessage(`${t('accounts.add.tabs.oauth')} ${t('common.success')}!`);
                setTimeout(() => {
                    setIsOpen(false);
                    resetState();
                }, 1500);
            } catch (error) {
                if (disposed) return;
                setStatus('error');
                let errorMsg = String(error);
                if (errorMsg.includes('Refresh Token') || errorMsg.includes('refresh_token')) {
                    setMessage(errorMsg);
                } else if (errorMsg.includes('Tauri') || errorMsg.toLowerCase().includes('environment') || errorMsg.includes('环境')) {
                    setMessage(t('common.environment_error', { error: errorMsg }));
                } else {
                    setMessage(`${t('accounts.add.tabs.oauth')} ${t('common.error')}: ${errorMsg}`);
                }
            }
        });

        return () => {
            disposed = true;
            void unlistenPromise.then((fn) => fn()).catch(() => {});
        };
    }, [completeOAuthLogin, t]);

    // Load proxy pool nodes & default strict mode when dialog opens
    useEffect(() => {
        if (!isOpen) {
            setSelectedProxyId('');
            setStrictProxy(false);
            return;
        }
        let cancelled = false;
        invoke<ProxyPoolConfig>('get_proxy_pool_config')
            .then((cfg) => {
                if (cancelled) return;
                setProxyNodes(Array.isArray(cfg?.proxies) ? cfg.proxies : []);
                setStrictProxy(Boolean(cfg?.strict_mode));
            })
            .catch(() => {
                // 静默兜底：未能读取代理池时保持默认直连/全局代理选项
            });
        return () => {
            cancelled = true;
        };
    }, [isOpen]);

    const currentProxyOptions = (): accountService.AddAccountProxyOptions => ({
        ...(selectedProxyId ? { proxyId: selectedProxyId } : {}),
        strictProxy,
    });

    useEffect(() => {
        const openUnified = () => {
            setActiveTab('oauth');
            setAccountType('unified');
            setOauthUrl('');
            setIsOpen(true);
        };
        window.addEventListener(supplementUnified, openUnified);
        return () => window.removeEventListener(supplementUnified, openUnified);
    }, []);

    // Pre-generate OAuth URL when dialog opens on OAuth tab (so URL is shown BEFORE "Start OAuth")
    useEffect(() => {
        if (!isOpen) return;
        if (activeTab !== 'oauth') return;

        let cancelled = false;
        setOauthUrl('');
        setOauthUrlCopied(false);

        accountService.prepareOAuthUrl(clientKey, {
            ...(selectedProxyId ? { proxyId: selectedProxyId } : {}),
            strictProxy,
        })
            .then((url) => {
                if (cancelled) return;
                if (url && url.length > 0) setOauthUrl(url);
                if (statusRef.current === 'error') {
                    setStatus('idle');
                    setMessage('');
                }
            })
            .catch((e) => {
                if (cancelled) return;
                console.error('Failed to prepare OAuth URL:', e);
                setOauthUrl('');
                setStatus('error');
                setMessage(String(e));
            });

        return () => {
            cancelled = true;
        };
    }, [isOpen, activeTab, clientKey, selectedProxyId, strictProxy]);

    // If user navigates away from OAuth tab, cancel prepared flow to release the port.
    useEffect(() => {
        if (!isOpen) return;
        if (activeTab === 'oauth') return;
        if (!oauthUrl) return;

        cancelOAuthLogin().catch(() => { });
        setOauthUrl('');
        setOauthUrlCopied(false);
    }, [isOpen, activeTab]);

    const resetState = () => {
        setStatus('idle');
        setMessage('');
        setRefreshToken('');
        setManualCode('');
        setOauthUrl('');
        setOauthUrlCopied(false);
    };

    const handleAction = async (
        actionName: string,
        actionFn: () => Promise<any>,
        options?: { clearOauthUrl?: boolean }
    ) => {
        setStatus('loading');
        setMessage(`${actionName}...`);
        if (options?.clearOauthUrl !== false) {
            setOauthUrl(''); // Clear previous URL
        }
        try {
            await actionFn();
            setStatus('success');
            setMessage(`${actionName} ${t('common.success')}!`);

            // 延迟关闭,让用户看到成功状态
            setTimeout(() => {
                setIsOpen(false);
                resetState();
            }, 1500);
        } catch (error) {
            setStatus('error');

            // 改进错误信息显示
            let errorMsg = String(error);

            // 如果是 refresh_token 缺失错误,显示完整信息(包含解决方案)
            if (errorMsg.includes('Refresh Token') || errorMsg.includes('refresh_token')) {
                setMessage(errorMsg);
            } else if (errorMsg.includes('Tauri') || errorMsg.toLowerCase().includes('environment') || errorMsg.includes('环境')) {
                // 环境错误
                setMessage(t('common.environment_error', { error: errorMsg }));
            } else {
                // 其他错误
                setMessage(`${actionName} ${t('common.error')}: ${errorMsg}`);
            }
        }
    };

    const handleSubmit = async () => {
        if (!refreshToken) {
            setStatus('error');
            setMessage(t('accounts.add.token.error_token'));
            return;
        }

        setStatus('loading');

        // 1. 尝试解析输入
        let tokens: string[] = [];
        const input = refreshToken.trim();

        try {
            // 尝试解析为 JSON
            if (input.startsWith('[') && input.endsWith(']')) {
                const parsed = JSON.parse(input);
                if (Array.isArray(parsed)) {
                    tokens = parsed
                        .map((item: any) => item.refresh_token)
                        .filter((t: any) => typeof t === 'string' && t.startsWith('1//'));
                }
            }
        } catch (e) {
            // JSON 解析失败,忽略
            console.debug('JSON parse failed, falling back to regex', e);
        }

        // 2. 如果 JSON 解析没有结果,尝试正则提取 (或者输入不是 JSON)
        if (tokens.length === 0) {
            const regex = /1\/\/[a-zA-Z0-9_\-]+/g;
            const matches = input.match(regex);
            if (matches) {
                tokens = matches;
            }
        }

        // 去重
        tokens = [...new Set(tokens)];

        if (tokens.length === 0) {
            setStatus('error');
            setMessage(t('accounts.add.token.error_token')); // 或者提示"未找到有效 Token"
            return;
        }

        // 3. 批量添加
        let successCount = 0;
        let failCount = 0;
        let lastError = '';
        const proxyOptions = currentProxyOptions();

        for (let i = 0; i < tokens.length; i++) {
            const currentToken = tokens[i];
            setMessage(t('accounts.add.token.batch_progress', { current: i + 1, total: tokens.length }));

            try {
                await onAdd("", currentToken, proxyOptions);
                successCount++;
            } catch (error) {
                console.error(`Failed to add token ${i + 1}:`, error);
                lastError = String(error);
                failCount++;
            }
            // 稍微延迟一下,避免太快
            await new Promise(r => setTimeout(r, 100));
        }

        // 4. 结果反馈
        if (successCount === tokens.length) {
            setStatus('success');
            setMessage(t('accounts.add.token.batch_success', { count: successCount }));
            setTimeout(() => {
                setIsOpen(false);
                resetState();
            }, 1500);
        } else if (successCount > 0) {
            // 部分成功
            setStatus('success'); // 还是用绿色,但提示部分失败
            setMessage(
                lastError
                    ? `${t('accounts.add.token.batch_partial', { success: successCount, fail: failCount })} (${lastError})`
                    : t('accounts.add.token.batch_partial', { success: successCount, fail: failCount })
            );
            // 不自动关闭,让用户看到结果
        } else {
            // 全部失败
            setStatus('error');
            setMessage(lastError || t('accounts.add.token.batch_fail'));
        }
    };

    const handleOAuthWeb = async () => {
        try {
            webOAuthCleanupRef.current?.();
            webOAuthCleanupRef.current = null;

            setStatus('loading');
            setMessage(t('accounts.add.oauth.btn_start') + '...');

            const previousAuthorizations = new Set(useAccountStore.getState().accounts.map(authorizationKey));
            oauthBaselineRef.current = previousAuthorizations;

            // 1. 获取 URL (复用已有 URL，避免重复触发 prepare_oauth_url 导致后端 Flow 状态被覆盖重置)
            let url = oauthUrl;
            if (!url) {
                url = await accountService.prepareOAuthUrl(clientKey, currentProxyOptions());

                if (!url) {
                    throw new Error(t('accounts.add.oauth.error_no_url', 'OAuth URLを取得できませんでした'));
                }
                setOauthUrl(url); // 确保链接在 UI 中可见，方便用户手动复制
            }

            // 2. 打开新标签页 (响应用户反馈：Web 端直接使用新标签体验更好)
            const popup = window.open(url, '_blank');

            if (!popup) {
                setStatus('error');
                setMessage(t('accounts.add.oauth.popup_blocked', 'ポップアップがブロックされました'));
                return;
            }

            let finished = false;
            let broadcastChannel: BroadcastChannel | null = null;
            let closedCheckTimer: ReturnType<typeof setInterval> | null = null;
            let pollTimer: ReturnType<typeof setInterval> | null = null;
            let timeoutTimer: ReturnType<typeof setTimeout> | null = null;

            const cleanupListeners = () => {
                window.removeEventListener('message', handleMessage);
                if (broadcastChannel) {
                    broadcastChannel.close();
                    broadcastChannel = null;
                }
                if (closedCheckTimer) {
                    clearInterval(closedCheckTimer);
                    closedCheckTimer = null;
                }
                if (pollTimer) {
                    clearInterval(pollTimer);
                    pollTimer = null;
                }
                if (timeoutTimer) {
                    clearTimeout(timeoutTimer);
                    timeoutTimer = null;
                }
                webOAuthCleanupRef.current = null;
            };

            const finishSuccess = async () => {
                if (finished) return;
                finished = true;
                cleanupListeners();
                try {
                    popup.close();
                } catch {
                    // ignore cross-origin window close errors
                }

                await fetchAccounts();

                setStatus('success');
                setMessage(t('accounts.add.oauth_success') || t('common.success'));

                setTimeout(() => {
                    setIsOpen(false);
                    resetState();
                }, 1500);
            };

            // 3. 监听同源消息 + BroadcastChannel（兼容 COOP 切断 window.opener 的场景）
            const handleMessage = (event: MessageEvent) => {
                if (!isTrustedOAuthMessageOrigin(event.origin, window.location)) {
                    return;
                }
                if (event.data?.type === 'oauth-success') {
                    void finishSuccess();
                }
            };

            window.addEventListener('message', handleMessage);

            if ('BroadcastChannel' in window) {
                try {
                    broadcastChannel = new BroadcastChannel(OAUTH_BROADCAST_CHANNEL);
                    broadcastChannel.onmessage = (event: MessageEvent) => {
                        if (event.data?.type === 'oauth-success') {
                            void finishSuccess();
                        }
                    };
                } catch {
                    broadcastChannel = null;
                }
            }

            // 4. 轮询账号列表兜底（远程 NAS 场景下用户改 host 访问回调或 popup 失去引用时自动完成）
            pollTimer = setInterval(async () => {
                if (finished || !isOpenRef.current || statusRef.current !== 'loading') return;
                try {
                    const latest = await accountService.listAccounts();
                    if (latest.some((acc) => !previousAuthorizations.has(authorizationKey(acc)))) {
                        await finishSuccess();
                    }
                } catch {
                    // ignore transient polling errors
                }
            }, 2500);

            // 5. 检测窗口关闭 (用户手动关闭或远程 NAS 复制 localhost 回调 URL)
            closedCheckTimer = setInterval(() => {
                if (popup.closed) {
                    if (statusRef.current === 'loading') {
                        setStatus('idle');
                        if (!isLoopbackHostname(window.location.hostname)) {
                            setMessage(t('accounts.add.oauth.remote_hint'));
                            window.setTimeout(() => manualInputRef.current?.focus(), 0);
                        } else {
                            setMessage('');
                        }
                    }
                    cleanupListeners();
                }
            }, 1000);

            timeoutTimer = setTimeout(() => {
                cleanupListeners();
                if (!finished && statusRef.current === 'loading') {
                    setStatus('idle');
                }
            }, 5 * 60 * 1000);

            webOAuthCleanupRef.current = cleanupListeners;

        } catch (error) {
            console.error('OAuth Web Error:', error);
            setStatus('error');
            setMessage(`${t('common.error')}: ${error}`);
        }
    };

    const handleOAuth = () => {
        if (!isTauri()) {
            handleOAuthWeb();
            return;
        }
        // Default flow: opens the default browser and completes automatically.
        // (If user opened the URL manually, completion is also triggered by oauth-callback-received.)
        handleAction(t('accounts.add.tabs.oauth'), () => startOAuthLogin(clientKey, currentProxyOptions()), { clearOauthUrl: false });
    };

    const handleCompleteOAuth = () => {
        // Manual flow: user already authorized in their preferred browser, just finish the flow.
        handleAction(t('accounts.add.tabs.oauth'), completeOAuthLogin, { clearOauthUrl: false });
    };

    const handleCopyUrl = async () => {
        if (oauthUrl) {
            const success = await copyToClipboard(oauthUrl);
            if (success) {
                setOauthUrlCopied(true);
                window.setTimeout(() => setOauthUrlCopied(false), 1500);
            }
        }
    };

    const handleManualSubmit = async () => {
        if (!manualCode.trim()) return;

        setStatus('loading');
        setMessage(t('accounts.add.oauth.manual_submitting', '認可コードを送信中...'));

        try {
            // 从预生成的 oauthUrl 中提取 state 参数作为兜底 CSRF 校验，防止用户只回填 bare code 时丢失 state 导致状态未比对
            let fallbackState: string | null = null;
            if (oauthUrl) {
                try {
                    const parsedUrl = new URL(oauthUrl);
                    fallbackState = parsedUrl.searchParams.get('state');
                } catch {
                    // ignore URL parse failure
                }
            }

            await invoke('submit_oauth_code', {
                code: manualCode.trim(),
                state: fallbackState,
                ...currentProxyOptions(),
            });

            // 兑换并保存成功后，先刷新账号列表，再提示成功并关闭弹窗
            await fetchAccounts();

            setStatus('success');
            setMessage(t('accounts.add.oauth_success') || t('common.success'));
            setManualCode('');

            setTimeout(() => {
                setIsOpen(false);
                resetState();
            }, 1500);
        } catch (error) {
            console.error('Manual OAuth Code submission error:', error);
            // 提交失败后清空失效的 URL 缓存，方便用户点击重试时重新生成全新的可用授权 URL
            setOauthUrl('');
            let errStr = String(error);
            if (errStr.includes("No active OAuth flow")) {
                // The callback handler exchanges the token, saves the account and clears the
                // flow server-side. If the dialog missed the oauth-success message (popup
                // closed early, COOP, browser retry) a late manual submission lands here
                // even though the login already succeeded. Refresh accounts first: if the
                // login did land a new account, finish as success instead of showing an error.
                const baseline = oauthBaselineRef.current;
                if (baseline && baseline.size > 0) {
                    await fetchAccounts();
                    const latest = useAccountStore.getState().accounts;
                    if (latest.some((acc) => !baseline.has(authorizationKey(acc)))) {
                        setStatus('success');
                        setMessage(t('accounts.add.oauth_success') || t('common.success'));
                        setManualCode('');
                        setTimeout(() => {
                            setIsOpen(false);
                            resetState();
                        }, 1500);
                        return;
                    }
                }
                setMessage(t('accounts.add.oauth.error_no_flow'));
                setStatus('error');
            } else {
                setMessage(`${t('common.error')}: ${errStr}`);
                setStatus('error');
            }
        }
    };

    const handleImportDb = () => {
        handleAction(t('accounts.add.import.btn_db'), async () => {
            const accounts = await importFromDb();
            if (Array.isArray(accounts) && accounts.length > 0) {
                setMessage(t('accounts.add.token.batch_success', { count: accounts.length }));
            }
            return accounts;
        });
    };

    const handleImportCustomDb = async () => {
        try {
            if (!isTauri()) {
                showToast(
                    t('common.tauri_api_not_loaded', 'Storage import only works in desktop app.'),
                    'warning'
                );
                return;
            }
            const selected = await open({
                multiple: false,
                filters: [{
                    name: 'VSCode DB',
                    extensions: ['vscdb']
                }, {
                    name: 'All Files',
                    extensions: ['*']
                }]
            });

            if (selected && typeof selected === 'string') {
                handleAction(t('accounts.add.import.btn_custom_db') || 'Import Custom DB', () => importFromCustomDb(selected));
            }
        } catch (err) {
            console.error('Failed to open dialog:', err);
        }
    };

    // 状态提示组件
    const StatusAlert = () => {
        if (status === 'idle' || !message) return null;

        const styles = {
            loading: 'alert-info',
            success: 'alert-success',
            error: 'alert-error'
        };

        const icons = {
            loading: <Loader2 className="w-5 h-5 animate-spin" />,
            success: <CheckCircle2 className="w-5 h-5" />,
            error: <XCircle className="w-5 h-5" />
        };

        return (
            <div className={`alert ${styles[status]} mb-4 text-sm py-2 shadow-sm`}>
                {icons[status]}
                <span>{message}</span>
            </div>
        );
    };

    return (
        <>
            <button
                type="button"
                className={triggerClassName ?? "px-2.5 lg:px-4 py-2 bg-white dark:bg-base-100 text-gray-700 dark:text-gray-300 text-sm font-medium rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors flex items-center gap-2 shadow-sm border border-gray-200/50 dark:border-base-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"}
                onClick={() => {
                    selectChannel('unified');
                    setIsOpen(true);
                }}
                aria-label={t('accounts.add_account')}
                title={t('accounts.add_account')}
            >
                <Plus className="w-4 h-4 shrink-0" aria-hidden="true" />
                {showText && <span className={labelClassName ?? "hidden lg:inline"}>{t('accounts.add_account')}</span>}
            </button>

            {isOpen && createPortal(
                <div
                    className="fixed inset-0 z-[99999] flex items-center justify-center bg-black/50 backdrop-blur-sm"
                    style={{ position: 'fixed', top: 0, left: 0, right: 0, bottom: 0 }}
                >
                    {/* Draggable Top Region */}
                    <div data-tauri-drag-region className="fixed top-0 left-0 right-0 h-8 z-[1]" />

                    {/* Click outside to close */}
                    <div className="absolute inset-0 z-[0]" onClick={() => setIsOpen(false)} />

                    <div className="bg-white dark:bg-base-100 text-gray-900 dark:text-base-content rounded-2xl shadow-2xl w-full max-w-lg p-6 relative z-[10] m-4 max-h-[90vh] overflow-y-auto">
                        <h3 className="font-bold text-lg mb-4">{t('accounts.add.title')}</h3>

                        {/* Tab 导航 - 胶囊风格 */}

                        <div className="bg-gray-100 dark:bg-base-200 p-1 rounded-xl mb-6 grid grid-cols-3 gap-1">
                            <button
                                className={`py-2 px-3 rounded-lg text-sm font-medium transition-all duration-200 ${activeTab === 'oauth'
                                    ? 'bg-white dark:bg-base-100 shadow-sm text-blue-600 dark:text-blue-400'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200 hover:bg-gray-200/50 dark:hover:bg-base-300'
                                    } `}
                                onClick={() => setActiveTab('oauth')}
                            >
                                {t('accounts.add.tabs.oauth')}
                            </button>
                            <button
                                className={`py-2 px-3 rounded-lg text-sm font-medium transition-all duration-200 ${activeTab === 'token'
                                    ? 'bg-white dark:bg-base-100 shadow-sm text-blue-600 dark:text-blue-400'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200 hover:bg-gray-200/50 dark:hover:bg-base-300'
                                    } `}
                                onClick={() => setActiveTab('token')}
                            >
                                {t('accounts.add.tabs.token')}
                            </button>
                            <button
                                className={`py-2 px-3 rounded-lg text-sm font-medium transition-all duration-200 ${activeTab === 'import'
                                    ? 'bg-white dark:bg-base-100 shadow-sm text-blue-600 dark:text-blue-400'
                                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200 hover:bg-gray-200/50 dark:hover:bg-base-300'
                                    } `}
                                onClick={() => setActiveTab('import')}
                            >
                                {t('accounts.add.tabs.import')}
                            </button>
                        </div>

                        {activeTab === 'oauth' && (
                            <div className="mb-3 space-y-2">
                                <div className="flex rounded-xl bg-gray-100 p-1 dark:bg-base-200">
                                    {(['personal', 'unified'] as const).map(type => {
                                        const selected = type === 'personal' ? !modern : modern;
                                        return (
                                            <button key={type} type="button" aria-pressed={selected}
                                                disabled={status === 'loading' || status === 'success'}
                                                className={`flex-1 rounded-lg px-2 py-2 text-xs font-medium transition-colors disabled:opacity-60 ${selected
                                                    ? 'bg-white shadow-sm text-blue-600 dark:bg-base-100 dark:text-blue-400'
                                                    : 'text-gray-500 hover:text-gray-900 dark:text-gray-400 dark:hover:text-gray-200'}`}
                                                onClick={() => { if (!selected) selectChannel(type); }}>
                                                {type === 'personal' ? t('accounts.type.legacy') : t('accounts.type.modern')}
                                            </button>
                                        );
                                    })}
                                </div>
                                {modern && (
                                    <label className="flex items-center gap-2 px-1 text-xs text-gray-600 dark:text-gray-300 cursor-pointer">
                                        <input type="checkbox" className="checkbox checkbox-xs checkbox-primary"
                                            checked={accountType === 'enterprise'}
                                            disabled={status === 'loading' || status === 'success'}
                                            onChange={e => selectChannel(e.target.checked ? 'enterprise' : 'unified')} />
                                        {t('accounts.type.gcp_opt_in')}
                                    </label>
                                )}
                            </div>
                        )}

                        {/* 预选代理节点与严格代理模式（OAuth 与 Refresh Token 导入均支持） */}
                        {(activeTab === 'oauth' || activeTab === 'token') && (
                            <details className="group mb-3 rounded-xl bg-gray-50 dark:bg-base-200/70 border border-gray-200/80 dark:border-base-300">
                                <summary className="flex cursor-pointer list-none items-center gap-2 px-3 py-2.5 text-xs text-gray-600 dark:text-gray-300 [&::-webkit-details-marker]:hidden">
                                    <Network className="h-3.5 w-3.5 shrink-0 text-blue-500" />
                                    <span className="shrink-0 font-medium">{t('accounts.add.proxy.label')}</span>
                                    <span className="ml-auto truncate">{proxyNodes.find(node => node.id === selectedProxyId)?.name || (selectedProxyId ? selectedProxyId : t('accounts.add.proxy.default_option'))}</span>
                                    {strictProxy && <span className="shrink-0 text-amber-600">{t('accounts.add.proxy.strict_label')}</span>}
                                    <ChevronDown className="h-4 w-4 shrink-0 transition-transform group-open:rotate-180" />
                                </summary>
                                <div className="px-3 pb-3 space-y-2.5">
                                    <div className="flex items-center justify-between gap-2 flex-wrap">
                                        <label
                                            htmlFor="add-account-proxy-select"
                                            className="text-xs font-semibold text-gray-700 dark:text-gray-200 flex items-center gap-1.5"
                                        >
                                            {t('accounts.add.proxy.label', '代理节点（可选）')}
                                        </label>
                                        <button
                                            type="button"
                                            role="switch"
                                            aria-checked={strictProxy}
                                            disabled={status === 'loading' || status === 'success'}
                                            onClick={() => {
                                                setStrictProxy(prev => !prev);
                                                if (status === 'error') {
                                                    setStatus('idle');
                                                    setMessage('');
                                                }
                                            }}
                                            title={t('accounts.add.proxy.strict_hint')}
                                            className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-[11px] font-medium transition-all cursor-pointer border disabled:opacity-50 ${
                                                strictProxy
                                                    ? 'bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30 hover:bg-amber-500/20'
                                                    : 'bg-white dark:bg-base-100 text-gray-600 dark:text-gray-400 border-gray-200 dark:border-base-300 hover:bg-gray-100 dark:hover:bg-base-300/60'
                                            }`}
                                        >
                                            <span
                                                className={`w-1.5 h-1.5 rounded-full ${
                                                    strictProxy ? 'bg-amber-500' : 'bg-gray-400 dark:bg-gray-500'
                                                }`}
                                            />
                                            {t('accounts.add.proxy.strict_label', '严格代理模式')}
                                            <span className="opacity-75">
                                                · {strictProxy
                                                    ? t('accounts.add.proxy.strict_on', '已开启（禁止回退直连）')
                                                    : t('accounts.add.proxy.strict_off', '未开启（允许按配置回退）')}
                                            </span>
                                        </button>
                                    </div>

                                    <select
                                        id="add-account-proxy-select"
                                        value={selectedProxyId}
                                        disabled={status === 'loading' || status === 'success'}
                                        onChange={(e) => {
                                            setSelectedProxyId(e.target.value);
                                            if (status === 'error') {
                                                setStatus('idle');
                                                setMessage('');
                                            }
                                        }}
                                        className="w-full px-3 py-1.5 rounded-lg text-xs bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 text-gray-800 dark:text-base-content focus:outline-none focus:ring-2 focus:ring-blue-500/20 focus:border-blue-500 disabled:opacity-60"
                                    >
                                        <option value="">
                                            {t('accounts.add.proxy.default_option', '默认（跟随代理池策略 / 全局代理）')}
                                        </option>
                                        {proxyNodes.map((proxy) => {
                                            const tags: string[] = [];
                                            if (!proxy.enabled) {
                                                tags.push(t('accounts.add.proxy.disabled_tag', '已禁用'));
                                            } else if (!proxy.is_healthy) {
                                                tags.push(t('accounts.add.proxy.unhealthy_tag', '异常'));
                                            } else if (typeof proxy.latency === 'number') {
                                                tags.push(`${proxy.latency}ms`);
                                            }
                                            const suffix = tags.length > 0 ? ` [${tags.join(' · ')}]` : '';
                                            const displayName = proxy.name?.trim() ? `${proxy.name} (${proxy.url})` : proxy.url;
                                            return (
                                                <option key={proxy.id} value={proxy.id} disabled={!proxy.enabled && !strictProxy}>
                                                    {displayName}{suffix}
                                                </option>
                                            );
                                        })}
                                    </select>

                                    {strictProxy && (
                                        <p className="text-[11px] text-amber-700 dark:text-amber-300 leading-relaxed">
                                            {t('accounts.add.proxy.strict_hint')}
                                        </p>
                                    )}

                                    <div className="text-[11px] text-gray-500 dark:text-gray-400 leading-relaxed space-y-1 pt-0.5">
                                        <div>• {t('accounts.add.proxy.scope_server')}</div>
                                        {activeTab === 'oauth' && (
                                            <div>• {t('accounts.add.proxy.scope_browser')}</div>
                                        )}
                                    </div>
                                </div>
                            </details>
                        )}

                        {/* 添加 Web 模式提示 */}
                        {!isTauri() && (
                            <div className="alert alert-info mb-4 text-xs py-2 flex items-center gap-2 bg-blue-50 dark:bg-blue-900/10 text-blue-600 dark:text-blue-400 border-blue-100 dark:border-blue-800">
                                <Info className="w-4 h-4" />
                                <span>{t('accounts.add.oauth.web_hint', '将在新窗口中打开 Google 登录页')}</span>
                            </div>
                        )}

                        {/* 状态提示区 */}
                        <StatusAlert />

                        <div className="min-h-[200px]">
                            {/* OAuth 授权 */}
                            {activeTab === 'oauth' && (
                                <div className="space-y-4 py-2">
                                    <div className="text-center space-y-3">
                                        <div className="bg-blue-50 dark:bg-blue-900/20 p-3 rounded-full w-12 h-12 mx-auto flex items-center justify-center">
                                            <Globe className="w-6 h-6 text-blue-500" />
                                        </div>
                                        <div className="space-y-1">
                                            <h4 className="font-medium text-gray-900 dark:text-gray-100">
                                                {accountType === 'enterprise'
                                                    ? t('accounts.add.oauth.enterprise_title', 'Google Cloud / Vertex AI 企业授权')
                                                    : accountType === 'unified' ? t('accounts.type.unified', 'Unified personal account') : t('accounts.add.oauth.recommend')}
                                            </h4>
                                            <p className="text-sm text-gray-500 dark:text-gray-400 max-w-xs mx-auto">
                                                {accountType === 'enterprise'
                                                    ? t('accounts.add.oauth.enterprise_desc', '使用官方企业 GCP 专属客户端授权，自动保留企业配额并关联 Vertex AI 项目')
                                                    : accountType === 'unified' ? t('accounts.type.unified_desc', 'For Antigravity 2.40+. Choose the same Google account to keep both authorizations.') : t('accounts.add.oauth.desc')}
                                            </p>
                                        </div>
                                    </div>
                                    <div className="space-y-3">
                                        <button
                                            className="w-full px-4 py-3 bg-blue-600 hover:bg-blue-700 text-white font-medium rounded-xl shadow-lg shadow-blue-500/20 transition-all flex items-center justify-center gap-2 disabled:opacity-70 disabled:cursor-not-allowed"
                                            onClick={handleOAuth}
                                            disabled={status === 'loading' || status === 'success'}
                                        >
                                            {status === 'loading' ? t('accounts.add.oauth.btn_waiting') : t('accounts.add.oauth.btn_start')}
                                        </button>

                                        {oauthUrl && (
                                            <div className="space-y-2">
                                                <div className="text-[11px] text-gray-500 dark:text-gray-400 text-left">
                                                    {t('accounts.add.oauth.link_label')}
                                                </div>
                                                <button
                                                    type="button"
                                                    className="w-full px-4 py-2 bg-white dark:bg-base-100 text-gray-600 dark:text-gray-300 text-sm font-medium rounded-xl border border-dashed border-gray-300 dark:border-gray-600 hover:bg-gray-50 dark:hover:bg-base-200 transition-all flex items-center gap-2"
                                                    onClick={handleCopyUrl}
                                                    title={t('accounts.add.oauth.link_click_to_copy')}
                                                >
                                                    {oauthUrlCopied ? (
                                                        <Check className="w-3.5 h-3.5 text-emerald-600" />
                                                    ) : (
                                                        <Copy className="w-3.5 h-3.5" />
                                                    )}
                                                    <code className="text-[11px] font-mono truncate flex-1 text-left">
                                                        {oauthUrl}
                                                    </code>
                                                    <span className="text-[11px] whitespace-nowrap">
                                                        {oauthUrlCopied ? t('accounts.add.oauth.copied') : t('accounts.add.oauth.copy_link')}
                                                    </span>
                                                </button>

                                                {isTauri() && (
                                                    <button
                                                        type="button"
                                                        className="w-full px-4 py-2 bg-white dark:bg-base-100 text-gray-700 dark:text-gray-300 text-sm font-medium rounded-xl border border-gray-200 dark:border-base-300 hover:bg-gray-50 dark:hover:bg-base-200 transition-all flex items-center justify-center gap-2 disabled:opacity-70 disabled:cursor-not-allowed"
                                                        onClick={handleCompleteOAuth}
                                                        disabled={status === 'loading' || status === 'success'}
                                                    >
                                                        <CheckCircle2 className="w-4 h-4" />
                                                        {t('accounts.add.oauth.btn_finish')}
                                                    </button>
                                                )}
                                            </div>
                                        )}

                                        {/* Manual Code Entry - Always enabled to rescue stuck flows */}
                                        <div className="pt-4 mt-2 border-t border-gray-100 dark:border-base-200">
                                            {!isTauri() && (
                                                <div className="mb-2.5 p-2.5 bg-blue-50/60 dark:bg-blue-950/20 border border-blue-100 dark:border-blue-900/30 rounded-xl text-[11px] text-blue-700 dark:text-blue-300 leading-relaxed text-left">
                                                    {t('accounts.add.oauth.remote_hint')}
                                                </div>
                                            )}
                                            <div className="text-[11px] font-medium text-gray-400 dark:text-gray-500 mb-2 uppercase tracking-wider">
                                                {t('accounts.add.oauth.manual_hint')}
                                            </div>
                                            <div className="relative group/manual flex gap-2">
                                                <div className="relative flex-1">
                                                    <input
                                                        ref={manualInputRef}
                                                        type="text"
                                                        className="w-full text-xs py-2 px-3 bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 rounded-xl focus:ring-2 focus:ring-blue-500/20 focus:border-blue-500 outline-none transition-all placeholder:text-gray-300 dark:placeholder:text-gray-600"
                                                        placeholder={t('accounts.add.oauth.manual_placeholder')}
                                                        value={manualCode}
                                                        onChange={(e) => setManualCode(e.target.value)}
                                                    />
                                                </div>
                                                <button
                                                    className="px-4 py-2 bg-neutral text-white dark:bg-white dark:text-neutral text-xs font-semibold rounded-xl hover:opacity-90 active:scale-95 transition-all disabled:opacity-50 disabled:scale-100 flex items-center gap-1.5"
                                                    onClick={handleManualSubmit}
                                                    disabled={!manualCode.trim()}
                                                >
                                                    <Link2 className="w-3.5 h-3.5" />
                                                    {t('common.submit')}
                                                </button>
                                            </div>
                                        </div>
                                    </div>
                                </div>
                            )}

                            {/* Refresh Token */}
                            {activeTab === 'token' && (
                                <div className="space-y-4 py-2">
                                    <div className="bg-gray-50 dark:bg-base-200 p-4 rounded-lg border border-gray-200 dark:border-base-300">
                                        <div className="flex justify-between items-center mb-2">
                                            <span className="text-sm font-medium text-gray-500 dark:text-gray-400">{t('accounts.add.token.label')}</span>
                                        </div>
                                        <textarea
                                            className="textarea textarea-bordered w-full h-32 font-mono text-xs leading-relaxed focus:outline-none focus:border-blue-500 transition-colors bg-white dark:bg-base-100 text-gray-900 dark:text-base-content border-gray-300 dark:border-base-300 placeholder:text-gray-400"
                                            placeholder={t('accounts.add.token.placeholder')}
                                            value={refreshToken}
                                            onChange={(e) => setRefreshToken(e.target.value)}
                                            disabled={status === 'loading' || status === 'success'}
                                        />
                                        <p className="text-[10px] text-gray-400 mt-2">
                                            {t('accounts.add.token.hint')}
                                        </p>
                                    </div>
                                </div>
                            )}

                            {/* 从数据库导入 */}
                            {activeTab === 'import' && (
                                <div className="space-y-4 py-2">
                                    <div className="space-y-2">
                                        <h4 className="font-semibold flex items-center gap-2 text-gray-800 dark:text-gray-200">
                                            <Database className="w-4 h-4 text-blue-600 dark:text-blue-400" />
                                            {t('accounts.add.import.scheme_a')}
                                        </h4>
                                        <p className="text-xs text-gray-500 dark:text-gray-400 leading-relaxed">
                                            {t('accounts.add.import.scheme_a_desc')}
                                        </p>
                                        <button
                                            className="w-full px-4 py-3 bg-gray-50 dark:bg-base-200 text-gray-700 dark:text-gray-300 font-medium rounded-xl border border-gray-200 dark:border-base-300 hover:bg-blue-50 dark:hover:bg-blue-900/20 hover:border-blue-200 dark:hover:border-blue-800 hover:text-blue-600 dark:hover:text-blue-400 transition-all flex items-center justify-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed mb-2 shadow-sm"
                                            onClick={handleImportDb}
                                            disabled={status === 'loading' || status === 'success'}
                                        >
                                            <CheckCircle2 className="w-4 h-4 text-blue-500 opacity-80" />
                                            {t('accounts.add.import.btn_db')}
                                        </button>
                                        <button
                                            className="w-full px-4 py-3 bg-gray-50 dark:bg-base-200 text-gray-700 dark:text-gray-300 font-medium rounded-xl border border-gray-200 dark:border-base-300 hover:bg-indigo-50 dark:hover:bg-indigo-900/20 hover:border-indigo-200 dark:hover:border-indigo-800 hover:text-indigo-600 dark:hover:text-indigo-400 transition-all flex items-center justify-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed shadow-sm"
                                            onClick={handleImportCustomDb}
                                            disabled={status === 'loading' || status === 'success'}
                                        >
                                            <Database className="w-4 h-4 opacity-70" />
                                            {t('accounts.add.import.btn_custom_db') || 'Custom DB (state.vscdb)'}
                                        </button>
                                    </div>
                                </div>
                            )}
                        </div>

                        <div className="flex gap-3 w-full mt-6">
                            <button
                                className="flex-1 px-4 py-2.5 bg-gray-100 dark:bg-base-200 text-gray-700 dark:text-gray-300 font-medium rounded-xl hover:bg-gray-200 dark:hover:bg-base-300 transition-colors focus:outline-none focus:ring-2 focus:ring-200 dark:focus:ring-base-300"
                                onClick={async () => {
                                    if (status === 'loading' && activeTab === 'oauth') {
                                        await cancelOAuthLogin();
                                    }
                                    setIsOpen(false);
                                }}
                                disabled={status === 'success'} // Only disable on success, allow cancel on loading
                            >
                                {t('accounts.add.btn_cancel')}
                            </button>
                            {activeTab === 'token' && (
                                <button
                                    className="flex-1 px-4 py-2.5 text-white font-medium rounded-xl shadow-md transition-all focus:outline-none focus:ring-2 focus:ring-offset-2 bg-blue-500 hover:bg-blue-600 focus:ring-blue-500 shadow-blue-100 dark:shadow-blue-900/30 flex justify-center items-center gap-2"
                                    onClick={handleSubmit}
                                    disabled={status === 'loading' || status === 'success'}
                                >
                                    {status === 'loading' ? <Loader2 className="w-4 h-4 animate-spin" /> : null}
                                    {t('accounts.add.btn_confirm')}
                                </button>
                            )}
                        </div>
                    </div>
                </div >,
                document.body
            )
            }
        </>
    );
}

export default AddAccountDialog;
