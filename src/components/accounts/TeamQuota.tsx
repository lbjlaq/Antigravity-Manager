import { useTranslation } from 'react-i18next';
import type { QuotaData } from '../../types/account';

export function workspaceLabel(quota?: QuotaData) {
    const raw = quota?.raw_tier?.trim();
    if (!raw || !/^ws-/i.test(raw)) return undefined;
    return raw.replace(/^ws-(gemini-)?/i, '').replace(/-tier$/i, '')
        .replace(/[-_]+/g, ' ').trim().toUpperCase() || 'ENTERPRISE';
}

export function hasSharedQuota(quota?: QuotaData) {
    // A missing summary can be a network error. Require a real team summary
    // with descriptive groups and no numerical windows.
    const groups = quota?.quota_groups;
    return !!workspaceLabel(quota) && !!groups?.length && groups.every(group => !group.buckets?.length && !!group.description?.trim());
}

export function TeamQuota({ quota }: { quota?: QuotaData }) {
    const { t } = useTranslation();
    const description = quota?.quota_groups?.map(g => [g.display_name, g.description].filter(Boolean).join(' — ')).filter(Boolean).join('\n');
    return <span title={description} className="inline-flex max-w-full whitespace-normal rounded-lg bg-teal-50 px-2 py-1 text-xs font-medium text-teal-800 dark:bg-teal-950 dark:text-teal-200">
        {t('announcements.team')}
    </span>;
}
