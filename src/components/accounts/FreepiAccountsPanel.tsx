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
    useFreepiAccountStore,
    type FreepiAccount,
    type FreepiOAuthStartResponse,
} from '../../stores/useFreepiAccountStore';
import ModalDialog from '../common/ModalDialog';
import { showToast } from '../common/ToastContainer';

const MAX_IMPORT_BYTES = 8 * 1024 * 1024;

interface FreepiImportResult {
    imported: number;
    updated: number;
    unchanged: number;
    rejected: string[];
}

function accountDisplayLabel(account: FreepiAccount): string {
    if (account.handle) return `@${account.handle}`;
    if (account.userId) return account.userId;
    return account.id;
}

function formatExpiry(expiresAt: number | null): string | null {
    if (!expiresAt) return null;
    try {
        return new Date(expiresAt * 1000).toLocaleDateString();
    } catch {
        return null;
    }
}

export default function FreepiAccountsPanel({
    importing,
    onCloseImport,
}: {
    importing: boolean;
    onCloseImport: () => void;
}) {
    const { t } = useTranslation();
    const { accounts, models, loadAccounts } = useFreepiAccountStore();
    const [expanded, setExpanded] = useState(true);
    const [localImportOpen, setLocalImportOpen] = useState(false);
    const [importTab, setImportTab] = useState<'oauth' | 'json' | 'token'>('oauth');
    const [jsonContent, setJsonContent] = useState('');
    const [tokenInput, setTokenInput] = useState('');
    const [issuerInput, setIssuerInput] = useState('');
    const [deleting, setDeleting] = useState<FreepiAccount | null>(null);
    const [busy, setBusy] = useState(false);
    const [oauthState, setOauthState] = useState<FreepiOAuthStartResponse | null>(null);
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
                await request('freepi_oauth_login_cancel', { loginId });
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
        setTokenInput('');
        setIssuerInput('');
        setError('');
        onCloseImport();
    }, [busy, cancelPendingOAuth, onCloseImport]);

    async function handleStartOAuth() {
        if (oauthWaiting || busy) return;
        setError('');
        setNotice('');
        setOauthWaiting(true);
        try {
            const started = await request<FreepiOAuthStartResponse>('freepi_oauth_login_start');
            activeLoginIdRef.current = started.loginId;
            setOauthState(started);
            try {
                window.open(started.authUrl, '_blank', 'noopener,noreferrer');
            } catch {
                // fallback to manual link button
            }
            const added = await request<FreepiAccount>('freepi_oauth_login_complete', {
                loginId: started.loginId,
            });
            activeLoginIdRef.current = null;
            setOauthState(null);
            setOauthWaiting(false);
            await loadAccounts();
            showToast(
                t('freepi_accounts.oauth_success', {
                    account: accountDisplayLabel(added),
                }),
                'success',
            );
            setLocalImportOpen(false);
            onCloseImport();
        } catch (err) {
            const msg = String(err);
            if (!msg.includes('FREEPI_LOGIN_CANCELLED')) {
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
            setError(t('freepi_accounts.file_too_large'));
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
            const result = await request<FreepiImportResult>('import_freepi_accounts', {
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
            const summary = t('freepi_accounts.import_summary', {
                imported: result.imported,
                updated: result.updated,
                unchanged: result.unchanged,
            });
            const warning =
                result.rejected.length > 0
                    ? `${summary} (${t('freepi_accounts.rejected_count', { count: result.rejected.length })})`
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
        const trimmed = tokenInput.trim();
        if (!trimmed || busy) return;
        setBusy(true);
        setError('');
        setNotice('');
        try {
            const issuer = issuerInput.trim();
            const added = await request<FreepiAccount>('add_freepi_account_with_token', {
                token: trimmed,
                issuer: issuer || null,
            });
            await loadAccounts();
            showToast(
                t('freepi_accounts.oauth_success', {
                    account: accountDisplayLabel(added),
                }),
                'success',
            );
            setLocalImportOpen(false);
            setTokenInput('');
            setIssuerInput('');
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
            await request('refresh_freepi_models');
            await loadAccounts();
            showToast(t('freepi_accounts.models_refreshed'), 'success');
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
            const exported = await request<string>('export_freepi_accounts', { ids: [] });
            const blob = new Blob([exported], { type: 'application/json' });
            const url = URL.createObjectURL(blob);
            const anchor = document.createElement('a');
            anchor.href = url;
            anchor.download = 'freepi-accounts-export.json';
            document.body.appendChild(anchor);
            anchor.click();
            anchor.remove();
            URL.revokeObjectURL(url);
            showToast(t('freepi_accounts.export_success'), 'success');
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(false);
        }
    }

    async function toggleEnabled(account: FreepiAccount) {
        if (busy) return;
        setBusy(true);
        setError('');
        setNotice('');
        try {
            await request('set_freepi_account_enabled', {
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
            await request('remove_freepi_account', { id: deleting.id });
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
            showToast(t('freepi_accounts.model_copied'), 'success');
        } else {
            setError(t('freepi_accounts.copy_failed'));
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
                        <Bot size={16} className="text-orange-500" />
                        {t('freepi_accounts.title')}
                        <span className="badge badge-sm badge-ghost">{accounts.length}</span>
                        <ChevronDown size={14} className={expanded ? 'rotate-180' : ''} />
                    </button>
                    <div className="flex items-center gap-1.5">
                        <button
                            type="button"
                            className="btn btn-ghost btn-xs gap-1 text-orange-600 dark:text-orange-400"
                            disabled={busy}
                            onClick={() => {
                                setError('');
                                setImportTab('oauth');
                                setLocalImportOpen(true);
                            }}
                        >
                            <Globe size={14} />
                            {t('freepi_accounts.add')}
                        </button>
                        {hasActiveAccount && (
                            <button
                                type="button"
                                className="btn btn-ghost btn-xs gap-1"
                                disabled={busy}
                                title={t('freepi_accounts.refresh_models')}
                                aria-label={t('freepi_accounts.refresh_models')}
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
                                {t('freepi_accounts.export')}
                            </button>
                        )}
                    </div>
                </div>

                {expanded && (
                    <div className="mt-2">
                        {accounts.length === 0 && (
                            <p className="text-xs text-gray-500">
                                {t('freepi_accounts.description')}
                            </p>
                        )}

                        {accounts.length > 0 && (
                            <div className="max-h-48 space-y-2 overflow-y-auto">
                                {accounts.map(account => {
                                    const label = accountDisplayLabel(account);
                                    const expiry = formatExpiry(account.expiresAt);
                                    const quotaParts: string[] = [];
                                    if (
                                        account.remainingCreditsToday !== null &&
                                        account.allowanceCredits !== null
                                    ) {
                                        quotaParts.push(
                                            `${Math.round(account.remainingCreditsToday)}/${Math.round(account.allowanceCredits)} credits`,
                                        );
                                    }
                                    if (account.remainingUsdToday !== null) {
                                        quotaParts.push(
                                            `$${account.remainingUsdToday.toFixed(2)} today`,
                                        );
                                    }
                                    if (expiry) {
                                        quotaParts.push(`exp ${expiry}`);
                                    }
                                    return (
                                        <div
                                            key={account.id}
                                            className="flex items-center gap-2 rounded-xl bg-gray-50 px-3 py-2 dark:bg-base-200"
                                        >
                                            <div className="min-w-0 flex-1">
                                                <div className="flex items-center gap-2 truncate text-sm font-medium">
                                                    <span className="truncate">{label}</span>
                                                    {account.tier && (
                                                        <span className="badge badge-xs badge-outline uppercase">
                                                            {account.tier}
                                                        </span>
                                                    )}
                                                    {account.requiresReauth && (
                                                        <span className="badge badge-xs badge-warning">
                                                            {t('freepi_accounts.requires_reauth')}
                                                        </span>
                                                    )}
                                                </div>
                                                <div className="truncate text-xs text-gray-500">
                                                    {quotaParts.length > 0
                                                        ? `${quotaParts.join(' · ')} · `
                                                        : `${account.issuer} · `}
                                                    {account.requiresReauth
                                                        ? t('freepi_accounts.reauth_hint')
                                                        : account.enabled
                                                          ? t('freepi_accounts.enabled')
                                                          : t('freepi_accounts.disabled')}
                                                </div>
                                            </div>
                                            <button
                                                type="button"
                                                disabled={busy}
                                                aria-pressed={account.enabled}
                                                aria-label={`${t('freepi_accounts.toggle_enabled')}: ${label}`}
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
                                                title={t('freepi_accounts.remove')}
                                                aria-label={`${t('freepi_accounts.remove')}: ${label}`}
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
                                    {t('freepi_accounts.models', { count: models.length })}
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
                                                aria-label={t('freepi_accounts.copy_model', {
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
                title={t('freepi_accounts.modal_title')}
                confirmText={
                    importTab === 'oauth'
                        ? oauthWaiting
                            ? t('common.loading')
                            : t('freepi_accounts.start_oauth')
                        : importTab === 'json'
                          ? t('freepi_accounts.import')
                          : t('freepi_accounts.add_token')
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
                                    ? 'bg-white text-orange-600 shadow-sm dark:bg-base-100 dark:text-orange-400'
                                    : 'text-gray-500 hover:text-gray-900 dark:text-gray-400'
                            }`}
                            onClick={() => {
                                setError('');
                                setImportTab('oauth');
                            }}
                        >
                            {t('freepi_accounts.tab_oauth')}
                        </button>
                        <button
                            type="button"
                            className={`rounded-lg px-2 py-1.5 text-xs font-medium transition-colors ${
                                importTab === 'json'
                                    ? 'bg-white text-orange-600 shadow-sm dark:bg-base-100 dark:text-orange-400'
                                    : 'text-gray-500 hover:text-gray-900 dark:text-gray-400'
                            }`}
                            onClick={() => {
                                void cancelPendingOAuth();
                                setError('');
                                setImportTab('json');
                            }}
                        >
                            {t('freepi_accounts.tab_json')}
                        </button>
                        <button
                            type="button"
                            className={`rounded-lg px-2 py-1.5 text-xs font-medium transition-colors ${
                                importTab === 'token'
                                    ? 'bg-white text-orange-600 shadow-sm dark:bg-base-100 dark:text-orange-400'
                                    : 'text-gray-500 hover:text-gray-900 dark:text-gray-400'
                            }`}
                            onClick={() => {
                                void cancelPendingOAuth();
                                setError('');
                                setImportTab('token');
                            }}
                        >
                            {t('freepi_accounts.tab_token')}
                        </button>
                    </div>

                    {importTab === 'oauth' && (
                        <div className="space-y-3">
                            <p className="text-xs text-gray-500">
                                {t('freepi_accounts.oauth_description')}
                            </p>
                            {oauthState ? (
                                <div className="space-y-2 rounded-xl border border-orange-200 bg-orange-50/70 p-3 dark:border-orange-800/50 dark:bg-orange-900/20">
                                    <div className="flex items-center gap-2 text-xs font-medium text-orange-700 dark:text-orange-300">
                                        <Loader2 size={14} className="animate-spin" />
                                        {t('freepi_accounts.oauth_waiting')}
                                    </div>
                                    <div className="flex items-center justify-between gap-2 rounded-lg bg-white px-3 py-2 dark:bg-base-100">
                                        <div>
                                            <div className="text-[11px] text-gray-500">
                                                {t('freepi_accounts.confirm_code_label')}
                                            </div>
                                            <code className="text-base font-bold tracking-wider text-orange-600 dark:text-orange-400">
                                                {oauthState.confirmCode}
                                            </code>
                                        </div>
                                        <button
                                            type="button"
                                            className="btn btn-xs btn-ghost gap-1"
                                            onClick={() =>
                                                void copyToClipboard(oauthState.confirmCode).then(
                                                    ok =>
                                                        ok &&
                                                        showToast(
                                                            t('freepi_accounts.code_copied'),
                                                            'success',
                                                        ),
                                                )
                                            }
                                        >
                                            <Copy size={12} />
                                            {t('freepi_accounts.copy_code')}
                                        </button>
                                    </div>
                                    <div className="flex flex-wrap items-center gap-2">
                                        <a
                                            href={oauthState.authUrl}
                                            target="_blank"
                                            rel="noopener noreferrer"
                                            className="btn btn-xs btn-primary gap-1"
                                        >
                                            <ExternalLink size={12} />
                                            {t('freepi_accounts.open_login_url')}
                                        </a>
                                        <button
                                            type="button"
                                            className="btn btn-xs btn-ghost gap-1"
                                            onClick={() =>
                                                void copyToClipboard(oauthState.authUrl).then(
                                                    ok =>
                                                        ok &&
                                                        showToast(
                                                            t('freepi_accounts.url_copied'),
                                                            'success',
                                                        ),
                                                )
                                            }
                                        >
                                            <Copy size={12} />
                                            {t('freepi_accounts.copy_login_url')}
                                        </button>
                                    </div>
                                    <p className="break-all font-mono text-[11px] text-gray-500">
                                        {oauthState.authUrl}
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
                                    {t('freepi_accounts.start_oauth')}
                                </button>
                            )}
                        </div>
                    )}

                    {importTab === 'json' && (
                        <div className="space-y-3">
                            <p className="text-xs text-gray-500">
                                {t('freepi_accounts.import_description')}
                            </p>
                            <label className="block text-xs text-gray-500">
                                {t('freepi_accounts.choose_file')}
                                <input
                                    type="file"
                                    accept=".json,application/json"
                                    disabled={busy}
                                    onChange={event => void handleFileSelect(event)}
                                    className="file-input file-input-bordered file-input-sm mt-1 w-full"
                                />
                            </label>
                            <label className="block text-xs text-gray-500">
                                {t('freepi_accounts.paste_json')}
                                <textarea
                                    rows={5}
                                    value={jsonContent}
                                    disabled={busy}
                                    placeholder={t('freepi_accounts.json_placeholder')}
                                    onChange={event => setJsonContent(event.target.value)}
                                    className="textarea textarea-bordered mt-1 w-full font-mono text-xs text-base-content"
                                />
                            </label>
                        </div>
                    )}

                    {importTab === 'token' && (
                        <div className="space-y-3">
                            <p className="text-xs text-gray-500">
                                {t('freepi_accounts.token_description')}
                            </p>
                            <label className="block text-xs text-gray-500">
                                {t('freepi_accounts.token_label')}
                                <textarea
                                    rows={4}
                                    value={tokenInput}
                                    disabled={busy}
                                    placeholder={t('freepi_accounts.token_placeholder')}
                                    onChange={event => setTokenInput(event.target.value)}
                                    className="textarea textarea-bordered mt-1 w-full font-mono text-xs text-base-content"
                                />
                            </label>
                            <label className="block text-xs text-gray-500">
                                {t('freepi_accounts.issuer_label')}
                                <input
                                    type="text"
                                    value={issuerInput}
                                    disabled={busy}
                                    placeholder={t('freepi_accounts.issuer_placeholder')}
                                    onChange={event => setIssuerInput(event.target.value)}
                                    className="input input-bordered input-sm mt-1 w-full font-mono text-xs text-base-content"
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
                title={t('freepi_accounts.remove_title')}
                message={deleting ? accountDisplayLabel(deleting) : undefined}
                confirmText={t('freepi_accounts.remove')}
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
