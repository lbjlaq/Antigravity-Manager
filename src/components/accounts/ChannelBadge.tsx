import { ArrowUp } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { accountChannels } from '../../utils/accountChannels';
import type { Account } from '../../types/account';

export const supplementUnified = 'accounts:supplement-unified';

export function ChannelBadge({ account }: { account: Account }) {
    const { t } = useTranslation();
    const { keys, legacy, unified, gcp } = accountChannels(account);
    const modern = unified || gcp;
    const style = 'inline-flex h-4 shrink-0 items-center whitespace-nowrap rounded px-1 py-0 text-[10px] font-bold leading-4';
    if (modern) {
        const label = legacy ? t('accounts.type.dual', 'Dual') : t('accounts.type.channel_badge.enterprise', 'Ent');
        const title = legacy
            ? t('accounts.type.channel_badge.dual_title', 'Dual channels: personal + enterprise')
            : t('accounts.type.channel_badge.enterprise_title', 'Enterprise channel');
        return <span title={title} className={style + (legacy
            ? ' bg-emerald-100 text-emerald-700 dark:bg-emerald-950/60 dark:text-emerald-300'
            : ' bg-sky-100 text-sky-700 dark:bg-sky-950/60 dark:text-sky-300')}>{label}</span>;
    }
    if (!legacy && keys.size) return null;
    const title = legacy
        ? t('accounts.type.channel_badge.personal_title', 'Personal channel; add enterprise authorization with the same Google account')
        : t('accounts.type.supplement', 'Add Unified authorization with the same Google account');
    return <button type="button" className={style + ' bg-amber-100 text-amber-700 transition-opacity hover:opacity-80 focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-amber-500 dark:bg-amber-950/60 dark:text-amber-300'}
        title={title}
        aria-label={title}
        onClick={event => {
            event.stopPropagation();
            window.dispatchEvent(new Event(supplementUnified));
        }}>{legacy ? <ArrowUp className="h-3 w-3" aria-hidden="true" /> : <>{t('accounts.type.unknown_channel', 'Unknown channel')} +</>}</button>;
}
