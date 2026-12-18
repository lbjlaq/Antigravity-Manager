import { useEffect, useRef, useState } from 'react';
import { Download, ExternalLink, KeyRound, Plus, RefreshCw, Trash2, Upload, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { openUrl } from '@tauri-apps/plugin-opener';
import ModalDialog from '../common/ModalDialog';
import ZcodePlanDetails from './ZcodePlanDetails';
import { showToast } from '../common/ToastContainer';
import { isTauri } from '../../utils/env';
import { request } from '../../utils/request';
import { useZcodeAccountStore, ZcodeAccount } from '../../stores/useZcodeAccountStore';

interface ZcodeImportResult {
    imported: number;
    updated: number;
    unchanged: number;
    rejected: string[];
}

interface ZcodeOAuthStartResponse {
    loginId: string;
    provider: string;
    verificationUri: string;
    expiresIn: number;
    intervalSeconds: number;
}

interface ZcodeAccountsPanelProps {
    importing?: boolean;
    onCloseImport?: () => void;
}

type AddMode = 'api_key' | 'oauth' | 'token' | 'import';

function ZcodeAccountsPanel({ importing = false, onCloseImport }: ZcodeAccountsPanelProps) {
    const { t } = useTranslation();
    const { accounts, models, loadAccounts } = useZcodeAccountStore();
    const [loading, setLoading] = useState(false);
    const [busy, setBusy] = useState(false);
    const [showImport, setShowImport] = useState(false);
    const [addMode, setAddMode] = useState<AddMode>('api_key');

    // API Key state
    const [apiProvider, setApiProvider] = useState<'zai' | 'bigmodel'>('zai');
    const [apiKeyInput, setApiKeyInput] = useState('');
    const [labelInput, setLabelInput] = useState('');

    // OAuth state
    const [oauthProvider, setOauthProvider] = useState<'zai' | 'bigmodel'>('zai');
    const [oauthSession, setOauthSession] = useState<ZcodeOAuthStartResponse | null>(null);
    const loginAttempt = useRef(0);

    // Token state
    const [tokenInput, setTokenInput] = useState('');

    // JSON import state
    const [jsonInput, setJsonInput] = useState('');
    const [pendingDelete, setPendingDelete] = useState<ZcodeAccount | null>(null);

    const refresh = async (force = false) => {
        setLoading(true);
        try {
            await loadAccounts(force);
        } catch (error) {
            showToast(String(error), 'error');
        } finally {
            setLoading(false);
        }
    };

    useEffect(() => {
        void refresh();
    }, []); // eslint-disable-line react-hooks/exhaustive-deps

    useEffect(() => {
        if (importing) {
            setShowImport(true);
        }
    }, [importing]);

    useEffect(() => () => { loginAttempt.current += 1; }, []);

    useEffect(() => {
        if (!oauthSession) return;
        let cancelled = false;
        let timer: ReturnType<typeof setTimeout>;
        const deadline = Date.now() + oauthSession.expiresIn * 1000;
        const poll = async () => {
            try {
                if (Date.now() >= deadline) throw new Error(t('zcode_accounts.oauth_expired'));
                const added = await request<ZcodeAccount | null>('zcode_oauth_login_complete', {
                    loginId: oauthSession.loginId,
                });
                if (cancelled) return;
                if (!added) {
                    timer = setTimeout(() => void poll(), oauthSession.intervalSeconds * 1000);
                    return;
                }
                await loadAccounts();
                if (cancelled) return;
                showToast(t('zcode_accounts.add_success', { account: added.email }), 'success');
                setOauthSession(null);
                setShowImport(false);
                onCloseImport?.();
            } catch (error) {
                if (cancelled) return;
                showToast(String(error), 'error');
                setOauthSession(null);
            }
        };
        timer = setTimeout(() => void poll(), oauthSession.intervalSeconds * 1000);
        return () => {
            cancelled = true;
            clearTimeout(timer);
            void request('zcode_oauth_login_cancel', { loginId: oauthSession.loginId }).catch(() => {});
        };
    }, [oauthSession, loadAccounts, onCloseImport, t]);

    const closeModal = () => {
        loginAttempt.current += 1;
        if (oauthSession) {
            void request('zcode_oauth_login_cancel', { loginId: oauthSession.loginId }).catch(() => {});
        }
        setOauthSession(null);
        setApiKeyInput('');
        setTokenInput('');
        setLabelInput('');
        setJsonInput('');
        setShowImport(false);
        onCloseImport?.();
    };

    const handleAddApiKey = async () => {
        if (!apiKeyInput.trim()) return;
        setBusy(true);
        try {
            const added = await request<ZcodeAccount>('add_zcode_account_with_api_key', {
                provider: apiProvider,
                apiKey: apiKeyInput.trim(),
                label: labelInput.trim() || null,
            });
            await loadAccounts();
            showToast(t('zcode_accounts.add_success', { account: added.email }), 'success');
            closeModal();
        } catch (error) {
            showToast(String(error), 'error');
        } finally {
            setBusy(false);
        }
    };

    const handleAddToken = async () => {
        if (!tokenInput.trim()) return;
        setBusy(true);
        try {
            const added = await request<ZcodeAccount>('add_zcode_account_with_token', {
                zcodeJwtToken: tokenInput.trim(),
                label: labelInput.trim() || null,
            });
            await loadAccounts();
            showToast(t('zcode_accounts.add_success', { account: added.email }), 'success');
            closeModal();
        } catch (error) {
            showToast(String(error), 'error');
        } finally {
            setBusy(false);
        }
    };

    const handleStartOAuth = async () => {
        const attempt = ++loginAttempt.current;
        // Reserve a browser tab while the click still has user activation.
        const popup = isTauri() ? null : window.open('about:blank', '_blank');
        if (popup) popup.opener = null;
        setBusy(true);
        try {
            const session = await request<ZcodeOAuthStartResponse>('zcode_oauth_login_start', {
                provider: oauthProvider,
            });
            if (attempt !== loginAttempt.current) {
                popup?.close();
                void request('zcode_oauth_login_cancel', { loginId: session.loginId }).catch(() => {});
                return;
            }
            setOauthSession(session);
            if (isTauri()) {
                await openUrl(session.verificationUri);
            } else if (popup) {
                popup.location.replace(session.verificationUri);
            }
        } catch (error) {
            popup?.close();
            if (attempt !== loginAttempt.current) return;
            showToast(String(error), 'error');
        } finally {
            setBusy(false);
        }
    };

    const handleImportJson = async () => {
        if (!jsonInput.trim()) return;
        setBusy(true);
        try {
            const res = await request<ZcodeImportResult>('import_zcode_accounts', {
                jsonContent: jsonInput,
            });
            await loadAccounts();
            showToast(
                t('zcode_accounts.import_summary', {
                    imported: res.imported,
                    updated: res.updated,
                    unchanged: res.unchanged,
                }),
                'success'
            );
            closeModal();
        } catch (error) {
            showToast(String(error), 'error');
        } finally {
            setBusy(false);
        }
    };

    const handleFileUpload = async (event: React.ChangeEvent<HTMLInputElement>) => {
        const file = event.target.files?.[0];
        event.target.value = '';
        if (!file) return;
        if (file.size > 8 * 1024 * 1024) {
            showToast(t('zcode_accounts.file_too_large'), 'error');
            return;
        }
        setJsonInput(await file.text());
    };

    const handleExport = async () => {
        setBusy(true);
        try {
            const json = await request<string>('export_zcode_accounts', { ids: [] });
            const blob = new Blob([json], { type: 'application/json' });
            const url = URL.createObjectURL(blob);
            const anchor = document.createElement('a');
            anchor.href = url;
            anchor.download = `zcode-accounts-${new Date().toISOString().slice(0, 10)}.json`;
            anchor.click();
            URL.revokeObjectURL(url);
            showToast(t('zcode_accounts.export_success'), 'success');
        } catch (error) {
            showToast(String(error), 'error');
        } finally {
            setBusy(false);
        }
    };

    const handleToggle = async (account: ZcodeAccount) => {
        try {
            await request('set_zcode_account_enabled', {
                id: account.id,
                enabled: !account.enabled,
            });
            await loadAccounts();
        } catch (error) {
            showToast(String(error), 'error');
        }
    };

    const handleDelete = async (account: ZcodeAccount) => {
        try {
            await request('remove_zcode_account', { id: account.id });
            setPendingDelete(null);
            await loadAccounts();
        } catch (error) {
            showToast(String(error), 'error');
        }
    };

    return (
        <div className="mt-6 rounded-2xl border border-gray-200 bg-white p-5 shadow-sm dark:border-base-300 dark:bg-base-100">
            <div className="flex flex-wrap items-center justify-between gap-3">
                <div>
                    <div className="flex items-center gap-2">
                        <h2 className="text-base font-semibold text-gray-900 dark:text-base-content">
                            {t('zcode_accounts.title')}
                        </h2>
                        <span className="rounded-full bg-indigo-50 px-2.5 py-0.5 text-xs font-medium text-indigo-700 dark:bg-indigo-900/30 dark:text-indigo-300">
                            {accounts.length}
                        </span>
                    </div>
                    <p className="mt-1 text-xs text-gray-500 dark:text-gray-400">
                        {t('zcode_accounts.description')}
                    </p>
                </div>

                <div className="flex flex-wrap items-center gap-2">
                    <button type="button" onClick={() => void refresh(true)} disabled={loading || busy}
                        aria-busy={loading}
                        className="inline-flex items-center gap-1.5 rounded-lg border border-gray-200 bg-white px-3 py-1.5 text-xs font-medium text-gray-700 transition-colors hover:bg-gray-50 disabled:opacity-50 dark:border-base-300 dark:bg-base-200 dark:text-gray-200">
                        <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} aria-hidden="true" />
                        {t('zcode_accounts.sync_plans')}
                    </button>
                    {accounts.length > 0 && (
                        <button
                            type="button"
                            onClick={handleExport}
                            disabled={busy}
                            className="inline-flex items-center gap-1.5 rounded-lg border border-gray-200 bg-white px-3 py-1.5 text-xs font-medium text-gray-700 transition-colors hover:bg-gray-50 disabled:opacity-50 dark:border-base-300 dark:bg-base-200 dark:text-gray-200 dark:hover:bg-base-300"
                        >
                            <Download className="h-3.5 w-3.5" />
                            {t('common.export')}
                        </button>
                    )}
                    <button
                        type="button"
                        onClick={() => setShowImport(true)}
                        className="inline-flex items-center gap-1.5 rounded-lg bg-indigo-600 px-3 py-1.5 text-xs font-medium text-white transition-colors hover:bg-indigo-700"
                    >
                        <Plus className="h-3.5 w-3.5" />
                        {t('zcode_accounts.add_button')}
                    </button>
                </div>
            </div>

            {models.length > 0 && (
                <div className="mt-3 flex flex-wrap items-center gap-1.5">
                    {models.slice(0, 8).map(model => (
                        <span
                            key={model.alias}
                            className="rounded-md bg-gray-100 px-2 py-0.5 font-mono text-[11px] text-gray-600 dark:bg-base-200 dark:text-gray-300"
                        >
                            {model.alias}
                        </span>
                    ))}
                </div>
            )}

            {loading && accounts.length === 0 ? (
                <div className="py-6 text-center text-xs text-gray-400">{t('common.loading')}</div>
            ) : accounts.length === 0 ? (
                <div className="mt-4 rounded-xl border border-dashed border-gray-200 py-5 text-center text-xs text-gray-500 dark:border-base-300 dark:text-gray-400">
                    {t('zcode_accounts.empty')}
                </div>
            ) : (
                <div className="mt-4 divide-y divide-gray-100 dark:divide-base-300">
                    {accounts.map(account => (
                        <div key={account.id} className="flex flex-wrap items-center justify-between gap-3 py-3">
                            <div className="min-w-0 flex-1">
                                <div className="flex flex-wrap items-center gap-2">
                                    <span className="truncate text-sm font-medium text-gray-900 dark:text-base-content">
                                        {account.displayName || account.email}
                                    </span>
                                    <span className="rounded bg-gray-100 px-1.5 py-0.5 text-[10px] font-medium uppercase text-gray-600 dark:bg-base-200 dark:text-gray-300">
                                        {account.provider}
                                    </span>
                                    <span className="rounded bg-indigo-50 px-1.5 py-0.5 text-[10px] font-medium text-indigo-700 dark:bg-indigo-900/30 dark:text-indigo-300">
                                        {account.authMode === 'api_key' ? 'API Key' : 'OAuth'}
                                    </span>
                                    {account.plan && (
                                        <span className="rounded bg-emerald-50 px-1.5 py-0.5 text-[10px] font-medium text-emerald-700 dark:bg-emerald-900/30 dark:text-emerald-300">
                                            {account.plan}
                                        </span>
                                    )}
                                    {account.requiresReauth && (
                                        <span className="rounded bg-red-50 px-1.5 py-0.5 text-[10px] font-medium text-red-600 dark:bg-red-900/30 dark:text-red-300">
                                            {t('zcode_accounts.reauth_required')}
                                        </span>
                                    )}
                                </div>
                                <div className="mt-0.5 truncate text-xs text-gray-400">
                                    {account.email}
                                </div>
                            </div>

                            <div className="flex items-center gap-2">
                                <input
                                    type="checkbox"
                                    className="toggle toggle-sm toggle-primary"
                                    checked={account.enabled}
                                    title={t('zcode_accounts.toggle_enabled')}
                                    onChange={() => void handleToggle(account)}
                                />
                                <button
                                    type="button"
                                    onClick={() => setPendingDelete(account)}
                                    className="rounded-lg p-1.5 text-gray-400 transition-colors hover:bg-red-50 hover:text-red-600 dark:hover:bg-red-900/20"
                                >
                                    <Trash2 className="h-4 w-4" />
                                </button>
                            </div>
                            <div className="basis-full">
                                <ZcodePlanDetails account={account} />
                            </div>
                        </div>
                    ))}
                </div>
            )}

            {showImport && (
                <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4 backdrop-blur-sm">
                    <div className="w-full max-w-lg rounded-2xl bg-white p-6 shadow-2xl dark:bg-base-100">
                        <div className="mb-4 flex items-center justify-between">
                            <h3 className="text-lg font-bold text-gray-900 dark:text-base-content">
                                {t('zcode_accounts.modal_title')}
                            </h3>
                            <button
                                type="button"
                                onClick={closeModal}
                                className="rounded-lg p-1 text-gray-400 hover:bg-gray-100 dark:hover:bg-base-200"
                            >
                                <X className="h-5 w-5" />
                            </button>
                        </div>

                        <div className="mb-4 grid grid-cols-4 gap-1 rounded-xl bg-gray-100 p-1 dark:bg-base-200">
                            {(
                                [
                                    ['api_key', 'API Key'],
                                    ['oauth', 'OAuth'],
                                    ['token', 'JWT Token'],
                                    ['import', t('accounts.add.tabs.import')],
                                ] as Array<[AddMode, string]>
                            ).map(([mode, label]) => (
                                <button
                                    key={mode}
                                    type="button"
                                    onClick={() => {
                                        loginAttempt.current += 1;
                                        setOauthSession(null);
                                        setAddMode(mode);
                                    }}
                                    className={`rounded-lg py-1.5 text-xs font-medium transition-colors ${
                                        addMode === mode
                                            ? 'bg-white text-indigo-600 shadow-sm dark:bg-base-100 dark:text-indigo-400'
                                            : 'text-gray-500 hover:text-gray-800 dark:text-gray-400'
                                    }`}
                                >
                                    {label}
                                </button>
                            ))}
                        </div>

                        {addMode === 'api_key' && (
                            <div className="space-y-3">
                                <div className="flex gap-2">
                                    {(['zai', 'bigmodel'] as const).map(p => (
                                        <button
                                            key={p}
                                            type="button"
                                            onClick={() => setApiProvider(p)}
                                            className={`flex-1 rounded-lg border py-2 text-xs font-medium ${
                                                apiProvider === p
                                                    ? 'border-indigo-500 bg-indigo-50 text-indigo-700 dark:bg-indigo-900/30 dark:text-indigo-300'
                                                    : 'border-gray-200 text-gray-600 dark:border-base-300 dark:text-gray-300'
                                            }`}
                                        >
                                            {p === 'zai' ? 'Z.ai (api.z.ai)' : 'BigModel (open.bigmodel.cn)'}
                                        </button>
                                    ))}
                                </div>
                                <input
                                    type="password"
                                    value={apiKeyInput}
                                    onChange={e => setApiKeyInput(e.target.value)}
                                    placeholder={t('zcode_accounts.api_key_placeholder')}
                                    className="input input-bordered w-full text-sm"
                                />
                                <input
                                    type="text"
                                    value={labelInput}
                                    onChange={e => setLabelInput(e.target.value)}
                                    placeholder={t('zcode_accounts.label_placeholder')}
                                    className="input input-bordered w-full text-sm"
                                />
                                <button
                                    type="button"
                                    disabled={busy || !apiKeyInput.trim()}
                                    onClick={() => void handleAddApiKey()}
                                    className="btn btn-primary w-full btn-sm"
                                >
                                    <KeyRound className="h-4 w-4" />
                                    {t('zcode_accounts.add_api_key_btn')}
                                </button>
                            </div>
                        )}

                        {addMode === 'oauth' && (
                            <div className="space-y-3">
                                <p className="text-xs text-gray-500 dark:text-gray-400">
                                    {t('zcode_accounts.oauth_description')}
                                </p>
                                <div className="flex gap-2">
                                    {(['zai', 'bigmodel'] as const).map(p => (
                                        <button
                                            key={p}
                                            type="button"
                                            disabled={!!oauthSession}
                                            onClick={() => setOauthProvider(p)}
                                            className={`flex-1 rounded-lg border py-2 text-xs font-medium ${
                                                oauthProvider === p
                                                    ? 'border-indigo-500 bg-indigo-50 text-indigo-700 dark:bg-indigo-900/30 dark:text-indigo-300'
                                                    : 'border-gray-200 text-gray-600 dark:border-base-300 dark:text-gray-300'
                                            }`}
                                        >
                                            {p === 'zai' ? 'Z.ai' : 'BigModel'}
                                        </button>
                                    ))}
                                </div>
                                {!oauthSession ? (
                                    <button
                                        type="button"
                                        disabled={busy}
                                        onClick={() => void handleStartOAuth()}
                                        className="btn btn-primary w-full btn-sm"
                                    >
                                        <ExternalLink className="h-4 w-4" />
                                        {t('zcode_accounts.open_login_url')}
                                    </button>
                                ) : (
                                    <div className="space-y-2">
                                        <a
                                            href={oauthSession.verificationUri}
                                            target="_blank"
                                            rel="noreferrer"
                                            className="block truncate text-xs text-indigo-600 underline"
                                        >
                                            {oauthSession.verificationUri}
                                        </a>
                                        <p className="text-xs text-gray-500 dark:text-gray-400" role="status">
                                            {t('zcode_accounts.oauth_waiting')}
                                        </p>
                                        <button
                                            type="button"
                                            onClick={() => setOauthSession(null)}
                                            className="btn btn-ghost w-full btn-sm"
                                        >
                                            {t('common.cancel')}
                                        </button>
                                    </div>
                                )}
                            </div>
                        )}

                        {addMode === 'token' && (
                            <div className="space-y-3">
                                <p className="text-xs text-gray-500 dark:text-gray-400">
                                    {t('zcode_accounts.token_description')}
                                </p>
                                <textarea
                                    rows={3}
                                    value={tokenInput}
                                    onChange={e => setTokenInput(e.target.value)}
                                    placeholder={t('zcode_accounts.token_placeholder')}
                                    className="textarea textarea-bordered w-full font-mono text-xs"
                                />
                                <input
                                    type="text"
                                    value={labelInput}
                                    onChange={e => setLabelInput(e.target.value)}
                                    placeholder={t('zcode_accounts.label_placeholder')}
                                    className="input input-bordered w-full text-sm"
                                />
                                <button
                                    type="button"
                                    disabled={busy || !tokenInput.trim()}
                                    onClick={() => void handleAddToken()}
                                    className="btn btn-primary w-full btn-sm"
                                >
                                    {t('zcode_accounts.add_token_btn')}
                                </button>
                            </div>
                        )}

                        {addMode === 'import' && (
                            <div className="space-y-3">
                                <p className="text-xs text-gray-500 dark:text-gray-400">
                                    {t('zcode_accounts.import_description')}
                                </p>
                                <label className="flex cursor-pointer items-center justify-center gap-2 rounded-xl border border-dashed border-gray-300 py-3 text-xs text-gray-600 hover:bg-gray-50 dark:border-base-300 dark:text-gray-300 dark:hover:bg-base-200">
                                    <Upload className="h-4 w-4" />
                                    <span>{t('common.choose_file')}</span>
                                    <input
                                        type="file"
                                        accept=".json,application/json"
                                        className="hidden"
                                        onChange={e => void handleFileUpload(e)}
                                    />
                                </label>
                                <textarea
                                    rows={5}
                                    value={jsonInput}
                                    onChange={e => setJsonInput(e.target.value)}
                                    placeholder={t('zcode_accounts.json_placeholder')}
                                    className="textarea textarea-bordered w-full font-mono text-xs"
                                />
                                <button
                                    type="button"
                                    disabled={busy || !jsonInput.trim()}
                                    onClick={() => void handleImportJson()}
                                    className="btn btn-primary w-full btn-sm"
                                >
                                    {t('common.import')}
                                </button>
                            </div>
                        )}
                    </div>
                </div>
            )}

            <ModalDialog
                isOpen={!!pendingDelete}
                title={t('zcode_accounts.remove_title')}
                message={pendingDelete ? `${pendingDelete.displayName || pendingDelete.email}` : ''}
                type="confirm"
                isDestructive
                onConfirm={() => {
                    if (pendingDelete) {
                        void handleDelete(pendingDelete);
                    }
                }}
                onCancel={() => setPendingDelete(null)}
            />
        </div>
    );
}

export default ZcodeAccountsPanel;
