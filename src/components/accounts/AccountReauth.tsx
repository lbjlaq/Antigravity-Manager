import { createContext, useContext, useEffect, useId, useRef, useState, type ReactNode } from 'react';
import { AlertCircle, CheckCircle2, ExternalLink, KeyRound, Loader2, X } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { checkAccountReauth, prepareAccountReauth } from '../../services/accountService';
import { useAccountStore } from '../../stores/useAccountStore';
import type { Account } from '../../types/account';
import { isTauri } from '../../utils/env';
import { ReauthQueue, reauthTargets, type ReauthItem, type ReauthProgress } from '../../utils/reauthQueue';

const StartQueue = createContext<((items: ReauthItem[]) => void) | null>(null);

async function openGoogle(url: string): Promise<boolean> {
    const destination = new URL(url);
    if (destination.origin !== 'https://accounts.google.com' || destination.pathname !== '/o/oauth2/v2/auth') {
        return false;
    }
    if (isTauri()) {
        const { openUrl } = await import('@tauri-apps/plugin-opener');
        await openUrl(url);
    } else {
        // Use a blank tab first so popup blocking is detectable. Never grant
        // the external login page access to the admin window.
        const tab = window.open('about:blank', '_blank');
        if (!tab) return false;
        tab.opener = null;
        tab.location.replace(url);
    }
    return true;
}

export function AccountReauthProvider({ children }: { children: ReactNode }) {
    const [progress, setProgress] = useState<ReauthProgress | null>(null);
    const queue = useRef<ReauthQueue | null>(null);

    useEffect(() => () => {
        queue.current?.dispose();
        queue.current = null;
    }, []);

    function start(items: ReauthItem[]) {
        if (!items.length || queue.current) return;
        queue.current = new ReauthQueue(items, {
            prepare: prepareAccountReauth,
            check: checkAccountReauth,
            open: openGoogle,
            async refresh() {
                const store = useAccountStore.getState();
                await store.fetchAccounts(true);
                if (store.currentAccount && items.some(a => a.id === store.currentAccount?.id)) {
                    const fresh = useAccountStore.getState().accounts.find(a => a.id === store.currentAccount?.id);
                    if (fresh && useAccountStore.getState().currentAccount?.id === fresh.id) {
                        useAccountStore.setState({ currentAccount: fresh });
                    }
                }
            },
            report(next) {
                if (!next) queue.current = null;
                setProgress(next);
            },
        });
        void queue.current.start();
    }

    return (
        <StartQueue.Provider value={start}>
            {children}
            {progress && queue.current && <ReauthDialog progress={progress} queue={queue.current} />}
        </StartQueue.Provider>
    );
}

export function ReauthButton({ account }: { account: Account }) {
    const { t } = useTranslation();
    const start = useContext(StartQueue);
    const targets = reauthTargets([account]);
    if (!targets.length || !start) return null;
    return (
        <button
            type="button"
            title={t('accounts.reauth_queue.one_hint')}
            onPointerDown={event => event.stopPropagation()}
            onKeyDown={event => event.stopPropagation()}
            onClick={event => { event.stopPropagation(); start(targets); }}
            className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md border border-slate-300/70 dark:border-slate-500/45 bg-slate-100 dark:bg-slate-900/50 text-slate-700 dark:text-slate-300 hover:bg-slate-200 dark:hover:bg-slate-800 cursor-pointer focus-visible:ring-2 focus-visible:ring-slate-400 text-[10px] font-bold shadow-sm transition-colors"
        >
            <KeyRound className="w-2.5 h-2.5" aria-hidden="true" />
            {t('accounts.needs_reauth')}
        </button>
    );
}

export function BatchReauthButton({ accounts, selected }: { accounts: Account[]; selected?: Set<string> }) {
    const { t } = useTranslation();
    const start = useContext(StartQueue);
    const items = reauthTargets(accounts, selected);
    if (!items.length || !start) return null;
    return (
        <button
            type="button"
            title={t('accounts.reauth_queue.hint')}
            onClick={() => start(items)}
            className="inline-flex shrink-0 items-center gap-1.5 px-2.5 py-2 text-xs font-semibold rounded-lg bg-slate-50 text-slate-700 border border-slate-200 hover:bg-slate-100 dark:bg-slate-950/40 dark:text-slate-300 dark:border-slate-500/40 dark:hover:bg-slate-900/70 transition-colors"
        >
            <KeyRound size={14} aria-hidden="true" />
            {t(selected ? 'accounts.reauth_queue.selected' : 'accounts.reauth_queue.all', { count: items.length })}
        </button>
    );
}

const errors = new Set([
    'busy', 'changed', 'client', 'connection', 'denied', 'exchange', 'expired', 'identity',
    'listener', 'missing_scope', 'no_refresh', 'proxy', 'storage', 'wrong_account',
]);

function ReauthDialog({ progress, queue }: { progress: ReauthProgress; queue: ReauthQueue }) {
    const { t } = useTranslation();
    const dialog = useRef<HTMLDialogElement>(null);
    const titleId = useId();
    const { item, phase, position, total, completed, skipped, error } = progress;
    const finished = phase === 'finished';
    const busy = phase === 'preparing' || phase === 'stopping';
    const failed = phase === 'error';
    const cancel = () => void queue.action('cancel');
    useEffect(() => {
        const el = dialog.current;
        if (el && !el.open) el.showModal();
        return () => el?.close();
    }, []);

    return (
        <dialog ref={dialog} aria-labelledby={titleId} onCancel={event => { event.preventDefault(); cancel(); }}
            className="modal modal-open z-[110] bg-transparent p-0 backdrop:bg-black/45 backdrop:backdrop-blur-sm">
            <div className="modal-box w-[calc(100%-2rem)] max-w-md rounded-2xl bg-white dark:bg-base-100 text-gray-900 dark:text-base-content shadow-2xl p-5">
                <div className="flex items-center gap-2.5">
                    {finished ? <CheckCircle2 className="text-emerald-500" /> : failed ? <AlertCircle className="text-red-500" /> : <KeyRound size={20} className="text-blue-500" />}
                    <h2 id={titleId} className="font-semibold text-base flex-1">
                        {t(finished ? 'accounts.reauth_queue.finished' : 'accounts.reauth_queue.title')}
                    </h2>
                    {!finished && <span className="text-xs text-gray-500 dark:text-gray-400 tabular-nums">{position} / {total}</span>}
                    <button type="button" onClick={cancel} disabled={phase === 'stopping'}
                        aria-label={t('common.close')} className="p-1.5 rounded-lg hover:bg-gray-100 dark:hover:bg-base-200">
                        <X size={17} aria-hidden="true" />
                    </button>
                </div>
                <div aria-live="polite" className="my-5 text-sm">
                    <progress className="progress progress-primary h-1.5 w-full mb-3" value={completed + skipped} max={total} />
                    {item && <p dir="auto" className="font-semibold break-all mb-2">{item.email}</p>}
                    {failed ? (
                        <p role="alert" className="text-red-600 dark:text-red-300">
                            {t('accounts.reauth_queue.errors.' + (error && errors.has(error) ? error : 'unknown'))}
                        </p>
                    ) : finished ? (
                        <p>{t('accounts.reauth_queue.summary', { completed, skipped })}</p>
                    ) : busy ? (
                        <p className="flex gap-2 items-center"><Loader2 size={15} className="animate-spin" />{t('common.loading')}</p>
                    ) : (
                        <p className="text-gray-600 dark:text-gray-300 leading-relaxed">
                            {t(phase === 'blocked' ? 'accounts.reauth_queue.blocked' : 'accounts.reauth_queue.waiting')}
                            {position < total && ' ' + t('accounts.reauth_queue.automatic')}
                        </p>
                    )}
                </div>
                <div className="flex flex-wrap gap-2 items-center justify-end text-sm font-medium">
                    {!finished && <button type="button" disabled={phase === 'stopping'} onClick={cancel}
                        className="mr-auto py-2 px-1.5 text-gray-600 dark:text-gray-300 hover:underline">{t('common.cancel')}</button>}
                    {total > 1 && !finished && !busy && (
                        <button type="button" onClick={() => void queue.action('skip')}
                            className="px-3 py-2 rounded-lg bg-gray-100 dark:bg-base-200 hover:opacity-80">{t('accounts.reauth_queue.skip')}</button>
                    )}
                    {!busy && <button type="button"
                        onClick={finished ? cancel : failed ? () => void queue.action('retry') : () => void queue.reopen()}
                        className="inline-flex gap-1.5 items-center px-3.5 py-2 bg-blue-600 hover:bg-blue-700 text-white rounded-lg">
                        {!finished && !failed && <ExternalLink size={14} aria-hidden="true" />}
                        {t(finished ? 'common.close' : failed ? 'common.retry' : 'accounts.reauth_queue.open')}
                    </button>}
                </div>
            </div>
        </dialog>
    );
}
