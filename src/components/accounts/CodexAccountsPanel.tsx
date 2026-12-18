import { useCallback, useEffect, useState, type ChangeEvent } from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronDown, Copy, Download, RefreshCw, Terminal, ToggleLeft, ToggleRight, Trash2, Upload } from 'lucide-react';
import { request } from '../../utils/request';
import { copyToClipboard } from '../../utils/clipboard';
import { useCodexAccountStore, type CodexAccount } from '../../stores/useCodexAccountStore';
import ModalDialog from '../common/ModalDialog';
import { showToast } from '../common/ToastContainer';

const MAX_IMPORT_BYTES = 8 * 1024 * 1024;

interface CodexImportResult {
    imported: number;
    updated: number;
    unchanged: number;
    rejected: string[];
}

export default function CodexAccountsPanel({
    importing,
    onCloseImport,
}: {
    importing: boolean;
    onCloseImport: () => void;
}) {
    const { t } = useTranslation();
    const { accounts, models, loadAccounts } = useCodexAccountStore();
    const [expanded, setExpanded] = useState(true);
    const [localImportOpen, setLocalImportOpen] = useState(false);
    const [jsonContent, setJsonContent] = useState('');
    const [deleting, setDeleting] = useState<CodexAccount | null>(null);
    const [busy, setBusy] = useState(false);
    const [notice, setNotice] = useState('');
    const [error, setError] = useState('');

    const importOpen = importing || localImportOpen;
    const hasActiveAccount = accounts.some(account => account.enabled && !account.requiresReauth);

    useEffect(() => {
        void loadAccounts().catch(err => setError(String(err)));
    }, [loadAccounts]);

    const closeImport = useCallback(() => {
        if (busy) return;
        setLocalImportOpen(false);
        setJsonContent('');
        setError('');
        onCloseImport();
    }, [busy, onCloseImport]);

    async function handleFileSelect(event: ChangeEvent<HTMLInputElement>) {
        const file = event.target.files?.[0];
        event.target.value = '';
        if (!file) return;
        setError('');
        if (file.size > MAX_IMPORT_BYTES) {
            setError(t('codex_accounts.file_too_large'));
            return;
        }
        try {
            const text = await file.text();
            setJsonContent(text);
        } catch (err) {
            setError(String(err));
        }
    }

    async function handleImport() {
        const trimmed = jsonContent.trim();
        if (!trimmed || busy) return;
        setBusy(true);
        setError('');
        setNotice('');
        try {
            const result = await request<CodexImportResult>('import_codex_accounts', {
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
            const summary = t('codex_accounts.import_summary', {
                imported: result.imported,
                updated: result.updated,
                unchanged: result.unchanged,
            });
            const warning =
                result.rejected.length > 0
                    ? `${summary} (${t('codex_accounts.rejected_count', { count: result.rejected.length })})`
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

    async function handleRefreshModels() {
        if (busy || !hasActiveAccount) return;
        setBusy(true);
        setError('');
        setNotice('');
        try {
            await request('refresh_codex_models');
            await loadAccounts();
            showToast(t('codex_accounts.models_refreshed'), 'success');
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
            const exported = await request<string>('export_codex_accounts', { ids: [] });
            const blob = new Blob([exported], { type: 'application/json' });
            const url = URL.createObjectURL(blob);
            const anchor = document.createElement('a');
            anchor.href = url;
            anchor.download = 'codex-accounts-export.json';
            document.body.appendChild(anchor);
            anchor.click();
            anchor.remove();
            URL.revokeObjectURL(url);
            showToast(t('codex_accounts.export_success'), 'success');
        } catch (err) {
            setError(String(err));
        } finally {
            setBusy(false);
        }
    }

    async function toggleEnabled(account: CodexAccount) {
        if (busy) return;
        setBusy(true);
        setError('');
        setNotice('');
        try {
            await request('set_codex_account_enabled', {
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
            await request('remove_codex_account', { id: deleting.id });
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
            showToast(t('codex_accounts.model_copied'), 'success');
        } else {
            setError(t('codex_accounts.copy_failed'));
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
                        <Terminal size={16} className="text-emerald-500" />
                        {t('codex_accounts.title')}
                        <span className="badge badge-sm badge-ghost">{accounts.length}</span>
                        <ChevronDown size={14} className={expanded ? 'rotate-180' : ''} />
                    </button>
                    <div className="flex items-center gap-1.5">
                        <button
                            type="button"
                            className="btn btn-ghost btn-xs gap-1 text-indigo-500"
                            disabled={busy}
                            onClick={() => {
                                setError('');
                                setLocalImportOpen(true);
                            }}
                        >
                            <Upload size={14} />
                            {t('codex_accounts.import')}
                        </button>
                        {hasActiveAccount && (
                            <button
                                type="button"
                                className="btn btn-ghost btn-xs gap-1"
                                disabled={busy}
                                title={t('codex_accounts.refresh_models')}
                                aria-label={t('codex_accounts.refresh_models')}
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
                                {t('codex_accounts.export')}
                            </button>
                        )}
                    </div>
                </div>

                {expanded && (
                    <div className="mt-2">
                        {accounts.length === 0 && (
                            <p className="text-xs text-gray-500">{t('codex_accounts.description')}</p>
                        )}

                        {accounts.length > 0 && (
                            <div className="max-h-48 space-y-2 overflow-y-auto">
                                {accounts.map(account => {
                                    const label = account.email || account.name || account.id;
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
                                                            {t('codex_accounts.requires_reauth')}
                                                        </span>
                                                    )}
                                                </div>
                                                <div className="truncate text-xs text-gray-500">
                                                    {account.workspace ? `${account.workspace} · ` : ''}
                                                    {account.requiresReauth
                                                        ? t('codex_accounts.reauth_hint')
                                                        : account.enabled
                                                          ? t('codex_accounts.enabled')
                                                          : t('codex_accounts.disabled')}
                                                </div>
                                            </div>
                                            <button
                                                type="button"
                                                disabled={busy}
                                                aria-pressed={account.enabled}
                                                aria-label={`${t('codex_accounts.toggle_enabled')}: ${label}`}
                                                onClick={() => void toggleEnabled(account)}
                                                className={account.enabled ? 'text-green-500' : 'text-gray-400'}
                                            >
                                                {account.enabled ? <ToggleRight size={24} /> : <ToggleLeft size={24} />}
                                            </button>
                                            <button
                                                type="button"
                                                className="btn btn-ghost btn-xs text-red-500"
                                                disabled={busy}
                                                title={t('codex_accounts.remove')}
                                                aria-label={`${t('codex_accounts.remove')}: ${label}`}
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
                                    {t('codex_accounts.models', { count: models.length })}
                                </summary>
                                <div className="mt-2 space-y-1">
                                    {models.map(model => (
                                        <div className="flex min-w-0 items-center gap-2" key={model.alias}>
                                            <div className="min-w-0 flex-1">
                                                <div>{model.displayName}</div>
                                                <code className="break-all text-gray-500">{model.alias}</code>
                                            </div>
                                            <button
                                                type="button"
                                                className="btn btn-ghost btn-xs"
                                                aria-label={t('codex_accounts.copy_model', { model: model.displayName })}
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
                title={t('codex_accounts.import_title')}
                confirmText={t('codex_accounts.import')}
                onCancel={closeImport}
                onConfirm={() => void handleImport()}
                isLoading={busy}
            >
                <div className="w-full space-y-3 text-left">
                    <p className="text-xs text-gray-500">{t('codex_accounts.import_description')}</p>
                    <label className="block text-xs text-gray-500">
                        {t('codex_accounts.choose_file')}
                        <input
                            type="file"
                            accept=".json,application/json"
                            disabled={busy}
                            onChange={event => void handleFileSelect(event)}
                            className="file-input file-input-bordered file-input-sm mt-1 w-full"
                        />
                    </label>
                    <label className="block text-xs text-gray-500">
                        {t('codex_accounts.paste_json')}
                        <textarea
                            rows={6}
                            value={jsonContent}
                            disabled={busy}
                            placeholder={t('codex_accounts.json_placeholder')}
                            onChange={event => setJsonContent(event.target.value)}
                            className="textarea textarea-bordered mt-1 w-full font-mono text-xs text-base-content"
                        />
                    </label>
                    {error && (
                        <p className="text-xs text-error" role="alert">
                            {error}
                        </p>
                    )}
                </div>
            </ModalDialog>

            <ModalDialog
                isOpen={!!deleting}
                title={t('codex_accounts.remove_title')}
                message={deleting ? deleting.email || deleting.name || deleting.id : undefined}
                confirmText={t('codex_accounts.remove')}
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
