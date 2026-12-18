import { useCallback, useEffect, useRef, useState, type ChangeEvent } from 'react';
import { useTranslation } from 'react-i18next';
import {
    Bot,
    ChevronDown,
    Copy,
    Download,
    ExternalLink,
    Globe,
    Loader2,
    RefreshCw,
    ToggleLeft,
    ToggleRight,
    Trash2,
} from 'lucide-react';
import { request } from '../../utils/request';
import { copyToClipboard } from '../../utils/clipboard';
import {
    useWorkbuddyAccountStore,
    type WorkbuddyAccount,
} from '../../stores/useWorkbuddyAccountStore';
import ModalDialog from '../common/ModalDialog';
import { showToast } from '../common/ToastContainer';

const MAX_IMPORT_BYTES = 8 * 1024 * 1024;

interface WorkbuddyImportResult {
    imported: number;
    updated: number;
    unchanged: number;
    rejected: string[];
}

interface WorkbuddyOAuthStartResponse {
    loginId: string;
    verificationUri: string;
    verificationUriComplete?: string | null;
    expiresIn: number;
    intervalSeconds: number;
}

export default function WorkbuddyAccountsPanel({
    importing,
    onCloseImport,
}: {
    importing: boolean;
    onCloseImport: () => void;
}) {
    const { t } = useTranslation();
    const { accounts, models, loadAccounts } = useWorkbuddyAccountStore();
    const [expanded, setExpanded] = useState(true);
    const [localImportOpen, setLocalImportOpen] = useState(false);
    const [importTab, setImportTab] = useState<'oauth' | 'json' | 'token'>('oauth');
    const [jsonContent, setJsonContent] = useState('');
    const [accessToken, setAccessToken] = useState('');
    const [deleting, setDeleting] = useState<WorkbuddyAccount | null>(null);
    const [busy, setBusy] = useState(false);
    const [oauthState, setOauthState] = useState<WorkbuddyOAuthStartResponse | null>(null);
    const [oauthWaiting, setOauthWaiting] = useState(false);
    const [notice, setNotice] = useState('');
    const [error, setError] = useState('');
    const activeLoginIdRef = useRef<string | null>(null);

    const importOpen = importing || localImportOpen;
    const hasActiveAccount = accounts.some(account => account.enabled && !account.requiresReauth);

    useEffect(() => {
        void loadAccounts().catch(err => setError(String(err)));
    }, [loadAccounts]);

    const cancelPendingOAuth = useCallback(async () => {
        const loginId = activeLoginIdRef.current;
        activeLoginIdRef.current = null;
        setOauthWaiting(false);
        setOauthState(null);
        if (loginId) {
            try {
                await request('workbuddy_oauth_login_cancel', { loginId });
            } catch {
                // ignore cancellation failure
            }
        }
    }, []);

    const closeImport = useCallback(() => {
        if (busy) return;
        void cancelPendingOAuth();
        setLocalImportOpen(false);
        setJsonContent('');
        setAccessToken('');
        setError('');
        onCloseImport();
    }, [busy, cancelPendingOAuth, onCloseImport]);

    async function handleStartOAuth() {
        if (oauthWaiting || busy) return;
        setError('');
        setNotice('');
        setOauthWaiting(true);
        try {
            const started = await request<WorkbuddyOAuthStartResponse>('workbuddy_oauth_login_start');
            activeLoginIdRef.current = started.loginId;
            setOauthState(started);
            const added = await request<WorkbuddyAccount>('workbuddy_oauth_login_complete', {
                loginId: started.loginId,
            });
            activeLoginIdRef.current = null;
            setOauthState(null);
            setOauthWaiting(false);
            await loadAccounts();
            showToast(
                t('workbuddy_accounts.oauth_success', {
                    account: added.email || added.nickname || added.id,
                }),
                'success',
            );
            setLocalImportOpen(false);
            onCloseImport();
        } catch (err) {
            const msg = String(err);
            if (!msg.includes('WORKBUDDY_AI_LOGIN_CANCELLED')) {
                setError(msg);
            }
            activeLoginIdRef.current = null;
            setOauthState(null);
            setOauthWaiting(false);
        }
    }

    async function handleFileSelect(event: ChangeEvent<HTMLInputElement>) {
        const file = event.target.files?.[0];
        event.target.value = '';
        if (!file) return;
        setError('');
        if (file.size > MAX_IMPORT_BYTES) {
            setError(t('workbuddy_accounts.file_too_large'));
            return;
        }
        try {
            const text = await file.text();
            setJsonContent(text);
        } catch (err) {
            setError(String(err));
        }
    }

    async function handleImportJson() {
        const trimmed = jsonContent.trim();
        if (!trimmed || busy) return;
        setBusy(true);
        setError('');
        setNotice('');
        try {
            const result = await request<WorkbuddyImportResult>('import_workbuddy_accounts', {
                jsonContent: trimmed,
            });
            await loadAccounts();
            if (
                result.imported === 0 &&
                result.updated === 0 &&
                result.unchanged === 0 &&
                result.rejected.length > 0
            ) {
                setError(result.rejected[0]);
                return;
            }
            const summary = t('workbuddy_accounts.import_summary', {
                imported: result.imported,
                updated: result.updated,
                unchanged: result.unchanged,
            });
            const warning =
                result.rejected.length > 0
                    ? `${summary} (${t('workbuddy_accounts.rejected_count', { count: result.rejected.length })})`
                    : '';
            setNotice(warning);
            showToast(summary, 'success');
            setLocalImportOpen(false);
            setJsonContent('');
            onCloseImport();
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(false);
        }
    }

    async function handleTokenImport() {
        const trimmed = accessToken.trim();
        if (!trimmed || busy) return;
        setBusy(true);
        setError('');
        setNotice('');
        try {
            const added = await request<WorkbuddyAccount>('add_workbuddy_account_with_token', {
                accessToken: trimmed,
            });
            await loadAccounts();
            showToast(
                t('workbuddy_accounts.oauth_success', {
                    account: added.email || added.nickname || added.id,
                }),
                'success',
            );
            setLocalImportOpen(false);
            setAccessToken('');
            onCloseImport();
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(false);
        }
    }

    async function handleRefreshModels() {
        if (busy || !hasActiveAccount) return;
        setBusy(true);
        setError('');
        setNotice('');
        try {
            await request('refresh_workbuddy_models');
            await loadAccounts();
            showToast(t('workbuddy_accounts.models_refreshed'), 'success');
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(false);
        }
    }

    async function handleExport() {
        if (busy || accounts.length === 0) return;
        setBusy(true);
        setError('');
        try {
            const exported = await request<string>('export_workbuddy_accounts', { ids: [] });
            const blob = new Blob([exported], { type: 'application/json' });
            const url = URL.createObjectURL(blob);
            const anchor = document.createElement('a');
            anchor.href = url;
            anchor.download = 'workbuddy-accounts-export.json';
            document.body.appendChild(anchor);
            anchor.click();
            anchor.remove();
            URL.revokeObjectURL(url);
            showToast(t('workbuddy_accounts.export_success'), 'success');
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(false);
        }
    }

    async function toggleEnabled(account: WorkbuddyAccount) {
        if (busy) return;
        setBusy(true);
        setError('');
        setNotice('');
        try {
            await request('set_workbuddy_account_enabled', {
                id: account.id,
                enabled: !account.enabled,
            });
            await loadAccounts();
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(false);
        }
    }

    async function confirmRemove() {
        if (!deleting || busy) return;
        setBusy(true);
        setError('');
        try {
            await request('remove_workbuddy_account', { id: deleting.id });
            setDeleting(null);
            await loadAccounts();
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(false);
        }
    }

    async function copyModel(alias: string) {
        if (await copyToClipboard(alias)) {
            showToast(t('workbuddy_accounts.model_copied'), 'success');
        } else {
            setError(t('workbuddy_accounts.copy_failed'));
        }
    }

    return (
        <>
            <section className="flex-none rounded-2xl border border-gray-100 bg-white px-4 py-3 dark:border-base-200 dark:bg-base-100">
                <div className="flex flex-wrap items-center justify-between gap-2">
                    <button
                        type="button"
                        className="flex min-w-0 items-center gap-2 text-sm font-medium"
                        aria-expanded={expanded}
                        onClick={() => setExpanded(!expanded)}
                    >
                        <Bot size={16} className="text-teal-500" />
                        {t('workbuddy_accounts.title')}
                        <span className="badge badge-sm badge-ghost">{accounts.length}</span>
                        <ChevronDown size={14} className={expanded ? 'rotate-180' : ''} />
                    </button>
                    <div className="flex items-center gap-1.5">
                        <button
                            type="button"
                            className="btn btn-ghost btn-xs gap-1 text-teal-600 dark:text-teal-400"
                            disabled={busy}
                            onClick={() => {
                                setError('');
                                setImportTab('oauth');
                                setLocalImportOpen(true);
                            }}
                        >
                            <Globe size={14} />
                            {t('workbuddy_accounts.add')}
                        </button>
                        {hasActiveAccount && (
                            <button
                                type="button"
                                className="btn btn-ghost btn-xs gap-1"
                                disabled={busy}
                                title={t('workbuddy_accounts.refresh_models')}
                                aria-label={t('workbuddy_accounts.refresh_models')}
                                onClick={() => void handleRefreshModels()}
                            >
                                <RefreshCw size={14} />
                            </button>
                        )}
                        {accounts.length > 0 && (
                            <button
                                type="button"
                                className="btn btn-ghost btn-xs gap-1"
                                disabled={busy}
                                onClick={() => void handleExport()}
                            >
                                <Download size={14} />
                                {t('workbuddy_accounts.export')}
                            </button>
                        )}
                    </div>
                </div>

                {expanded && (
                    <div className="mt-2">
                        {accounts.length === 0 && (
                            <p className="text-xs text-gray-500">
                                {t('workbuddy_accounts.description')}
                            </p>
                        )}

                        {accounts.length > 0 && (
                            <div className="max-h-48 space-y-2 overflow-y-auto">
                                {accounts.map(account => {
                                    const label =
                                        account.email || account.nickname || account.uid || account.id;
                                    return (
                                        <div
                                            key={account.id}
                                            className="flex items-center gap-2 rounded-xl bg-gray-50 px-3 py-2 dark:bg-base-200"
                                        >
                                            <div className="min-w-0 flex-1">
                                                <div className="flex items-center gap-2 truncate text-sm font-medium">
                                                    <span className="truncate">{label}</span>
                                                    {account.plan && (
                                                        <span className="badge badge-xs badge-outline uppercase">
                                                            {account.plan}
                                                        </span>
                                                    )}
                                                    {account.requiresReauth && (
                                                        <span className="badge badge-xs badge-warning">
                                                            {t('workbuddy_accounts.requires_reauth')}
                                                        </span>
                                                    )}
                                                </div>
                                                <div className="truncate text-xs text-gray-500">
                                                    {account.enterpriseName
                                                        ? `${account.enterpriseName} · `
                                                        : account.domain
                                                          ? `${account.domain} · `
                                                          : ''}
                                                    {account.requiresReauth
                                                        ? t('workbuddy_accounts.reauth_hint')
                                                        : account.enabled
                                                          ? t('workbuddy_accounts.enabled')
                                                          : t('workbuddy_accounts.disabled')}
                                                </div>
                                            </div>
                                            <button
                                                type="button"
                                                disabled={busy}
                                                aria-pressed={account.enabled}
                                                aria-label={`${t('workbuddy_accounts.toggle_enabled')}: ${label}`}
                                                onClick={() => void toggleEnabled(account)}
                                                className={
                                                    account.enabled ? 'text-green-500' : 'text-gray-400'
                                                }
                                            >
                                                {account.enabled ? (
                                                    <ToggleRight size={24} />
                                                ) : (
                                                    <ToggleLeft size={24} />
                                                )}
                                            </button>
                                            <button
                                                type="button"
                                                className="btn btn-ghost btn-xs text-red-500"
                                                disabled={busy}
                                                title={t('workbuddy_accounts.remove')}
                                                aria-label={`${t('workbuddy_accounts.remove')}: ${label}`}
                                                onClick={() => {
                                                    setError('');
                                                    setDeleting(account);
                                                }}
                                            >
                                                <Trash2 size={14} />
                                            </button>
                                        </div>
                                    );
                                })}
                            </div>
                        )}

                        {hasActiveAccount && models.length > 0 && (
                            <details className="mt-2 text-xs">
                                <summary className="cursor-pointer">
                                    {t('workbuddy_accounts.models', { count: models.length })}
                                </summary>
                                <div className="mt-2 max-h-48 space-y-1 overflow-y-auto">
                                    {models.map(model => (
                                        <div
                                            className="flex min-w-0 items-center gap-2"
                                            key={model.alias}
                                        >
                                            <div className="min-w-0 flex-1">
                                                <div>{model.displayName}</div>
                                                <code className="break-all text-gray-500">
                                                    {model.alias}
                                                </code>
                                            </div>
                                            <button
                                                type="button"
                                                className="btn btn-ghost btn-xs"
                                                aria-label={t('workbuddy_accounts.copy_model', {
                                                    model: model.displayName,
                                                })}
                                                onClick={() => void copyModel(model.alias)}
                                            >
                                                <Copy size={14} />
                                            </button>
                                        </div>
                                    ))}
                                </div>
                            </details>
                        )}
                    </div>
                )}

                {notice && (
                    <p className="mt-2 text-xs text-warning" role="status">
                        {notice}
                    </p>
                )}
                {error && !importOpen && !deleting && (
                    <p className="mt-2 text-xs text-error" role="alert">
                        {error}
                    </p>
                )}
            </section>

            <ModalDialog
                isOpen={importOpen}
                title={t('workbuddy_accounts.modal_title')}
                confirmText={
                    importTab === 'oauth'
                        ? oauthWaiting
                            ? t('common.loading')
                            : t('workbuddy_accounts.start_oauth')
                        : importTab === 'json'
                          ? t('workbuddy_accounts.import')
                          : t('workbuddy_accounts.add_token')
                }
                onCancel={closeImport}
                onConfirm={() => {
                    if (importTab === 'oauth') {
                        void handleStartOAuth();
                    } else if (importTab === 'json') {
                        void handleImportJson();
                    } else {
                        void handleTokenImport();
                    }
                }}
                isLoading={busy || (importTab === 'oauth' && oauthWaiting && !oauthState)}
            >
                <div className="w-full space-y-3 text-left">
                    <div className="grid grid-cols-3 gap-1 rounded-xl bg-gray-100 p-1 dark:bg-base-200">
                        <button
                            type="button"
                            className={`rounded-lg px-2 py-1.5 text-xs font-medium transition-colors ${
                                importTab === 'oauth'
                                    ? 'bg-white text-teal-600 shadow-sm dark:bg-base-100 dark:text-teal-400'
                                    : 'text-gray-500 hover:text-gray-900 dark:text-gray-400'
                            }`}
                            onClick={() => {
                                setError('');
                                setImportTab('oauth');
                            }}
                        >
                            {t('workbuddy_accounts.tab_oauth')}
                        </button>
                        <button
                            type="button"
                            className={`rounded-lg px-2 py-1.5 text-xs font-medium transition-colors ${
                                importTab === 'json'
                                    ? 'bg-white text-teal-600 shadow-sm dark:bg-base-100 dark:text-teal-400'
                                    : 'text-gray-500 hover:text-gray-900 dark:text-gray-400'
                            }`}
                            onClick={() => {
                                void cancelPendingOAuth();
                                setError('');
                                setImportTab('json');
                            }}
                        >
                            {t('workbuddy_accounts.tab_json')}
                        </button>
                        <button
                            type="button"
                            className={`rounded-lg px-2 py-1.5 text-xs font-medium transition-colors ${
                                importTab === 'token'
                                    ? 'bg-white text-teal-600 shadow-sm dark:bg-base-100 dark:text-teal-400'
                                    : 'text-gray-500 hover:text-gray-900 dark:text-gray-400'
                            }`}
                            onClick={() => {
                                void cancelPendingOAuth();
                                setError('');
                                setImportTab('token');
                            }}
                        >
                            {t('workbuddy_accounts.tab_token')}
                        </button>
                    </div>

                    {importTab === 'oauth' && (
                        <div className="space-y-3">
                            <p className="text-xs text-gray-500">
                                {t('workbuddy_accounts.oauth_description')}
                            </p>
                            {oauthState ? (
                                <div className="space-y-2 rounded-xl border border-teal-200 bg-teal-50/70 p-3 dark:border-teal-800/50 dark:bg-teal-900/20">
                                    <div className="flex items-center gap-2 text-xs font-medium text-teal-700 dark:text-teal-300">
                                        <Loader2 size={14} className="animate-spin" />
                                        {t('workbuddy_accounts.oauth_waiting')}
                                    </div>
                                    <div className="flex flex-wrap items-center gap-2">
                                        <a
                                            href={oauthState.verificationUri}
                                            target="_blank"
                                            rel="noopener noreferrer"
                                            className="btn btn-xs btn-primary gap-1"
                                        >
                                            <ExternalLink size={12} />
                                            {t('workbuddy_accounts.open_login_url')}
                                        </a>
                                        <button
                                            type="button"
                                            className="btn btn-xs btn-ghost gap-1"
                                            onClick={() =>
                                                void copyToClipboard(oauthState.verificationUri).then(
                                                    ok =>
                                                        ok &&
                                                        showToast(
                                                            t('workbuddy_accounts.url_copied'),
                                                            'success',
                                                        ),
                                                )
                                            }
                                        >
                                            <Copy size={12} />
                                            {t('workbuddy_accounts.copy_login_url')}
                                        </button>
                                    </div>
                                    <p className="break-all font-mono text-[11px] text-gray-500">
                                        {oauthState.verificationUri}
                                    </p>
                                </div>
                            ) : (
                                <button
                                    type="button"
                                    className="btn btn-sm btn-outline w-full gap-2"
                                    disabled={oauthWaiting}
                                    onClick={() => void handleStartOAuth()}
                                >
                                    <Globe size={14} />
                                    {t('workbuddy_accounts.start_oauth')}
                                </button>
                            )}
                        </div>
                    )}

                    {importTab === 'json' && (
                        <div className="space-y-3">
                            <p className="text-xs text-gray-500">
                                {t('workbuddy_accounts.import_description')}
                            </p>
                            <label className="block text-xs text-gray-500">
                                {t('workbuddy_accounts.choose_file')}
                                <input
                                    type="file"
                                    accept=".json,application/json"
                                    disabled={busy}
                                    onChange={event => void handleFileSelect(event)}
                                    className="file-input file-input-bordered file-input-sm mt-1 w-full"
                                />
                            </label>
                            <label className="block text-xs text-gray-500">
                                {t('workbuddy_accounts.paste_json')}
                                <textarea
                                    rows={5}
                                    value={jsonContent}
                                    disabled={busy}
                                    placeholder={t('workbuddy_accounts.json_placeholder')}
                                    onChange={event => setJsonContent(event.target.value)}
                                    className="textarea textarea-bordered mt-1 w-full font-mono text-xs text-base-content"
                                />
                            </label>
                        </div>
                    )}

                    {importTab === 'token' && (
                        <div className="space-y-3">
                            <p className="text-xs text-gray-500">
                                {t('workbuddy_accounts.token_description')}
                            </p>
                            <label className="block text-xs text-gray-500">
                                {t('workbuddy_accounts.token_label')}
                                <textarea
                                    rows={4}
                                    value={accessToken}
                                    disabled={busy}
                                    placeholder={t('workbuddy_accounts.token_placeholder')}
                                    onChange={event => setAccessToken(event.target.value)}
                                    className="textarea textarea-bordered mt-1 w-full font-mono text-xs text-base-content"
                                />
                            </label>
                        </div>
                    )}

                    {error && (
                        <p className="text-xs text-error" role="alert">
                            {error}
                        </p>
                    )}
                </div>
            </ModalDialog>

            <ModalDialog
                isOpen={!!deleting}
                title={t('workbuddy_accounts.remove_title')}
                message={
                    deleting
                        ? deleting.email || deleting.nickname || deleting.uid || deleting.id
                        : undefined
                }
                confirmText={t('workbuddy_accounts.remove')}
                onCancel={() => {
                    if (!busy) setDeleting(null);
                }}
                onConfirm={() => void confirmRemove()}
                isLoading={busy}
                isDestructive
            >
                {error && (
                    <p className="text-sm text-error" role="alert">
                        {error}
                    </p>
                )}
            </ModalDialog>
        </>
    );
}
