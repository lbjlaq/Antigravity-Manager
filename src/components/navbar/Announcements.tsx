import { Bell } from 'lucide-react';
import { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { useLocation } from 'react-router-dom';
import { useAccountStore } from '../../stores/useAccountStore';
import { accountChannels, usesUnified } from '../../utils/accountChannels';
import ModalDialog from '../common/ModalDialog';

const receipt = 'at.notice.unified.2-40.v1';

export function Announcements() {
    const { t } = useTranslation();
    const { pathname } = useLocation();
    const affected = useAccountStore(s => s.accounts.some(a => accountChannels(a).needsUpgrade));
    const version = useAccountStore(s => s.activeClients.classic_version);
    const [read, setRead] = useState(() => {
        try { return localStorage.getItem(receipt) === '1'; } catch { return false; }
    });
    const [open, setOpen] = useState(false);
    const relevant = affected && (!version || usesUnified(version));
    useEffect(() => {
        if (!read && relevant && pathname === '/accounts') setOpen(true);
    }, [read, relevant, pathname]);

    function acknowledge() {
        setRead(true);
        setOpen(false);
        try { localStorage.setItem(receipt, '1'); } catch { /* In-memory dismissal still works. */ }
    }

    return <>
        <button type="button" onClick={() => setOpen(true)} aria-haspopup="dialog"
            title={t('announcements.title')} aria-label={t('announcements.title')}
            className="relative flex h-10 w-10 shrink-0 items-center justify-center rounded-full bg-gray-100 hover:bg-gray-200 dark:bg-base-200 dark:hover:bg-base-100 focus-visible:ring-2 focus-visible:ring-blue-500">
            <Bell className="h-5 w-5 text-gray-700 dark:text-gray-300" aria-hidden />
            {relevant && !read && <span className="absolute right-1 top-1 h-2 w-2 rounded-full bg-amber-500" />}
        </button>
        <ModalDialog isOpen={open} type="info" title={t('announcements.heading')}
            confirmText={t('announcements.ack')} onConfirm={acknowledge}>
            <div className="space-y-3 text-sm leading-relaxed text-gray-700 dark:text-gray-300">
                <p>{t('announcements.body')}</p>
                <p className="rounded-xl bg-blue-50 p-3 text-blue-800 dark:bg-blue-950/50 dark:text-blue-200">{t('announcements.action')}</p>
            </div>
        </ModalDialog>
    </>;
}
