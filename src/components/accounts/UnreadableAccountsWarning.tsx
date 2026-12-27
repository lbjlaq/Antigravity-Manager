import { AlertTriangle } from 'lucide-react';
import { useTranslation } from 'react-i18next';

interface UnreadableAccountsWarningProps {
    accounts: Array<{ id: string; email: string }>;
    checkFailed: boolean;
}

export default function UnreadableAccountsWarning({ accounts, checkFailed }: UnreadableAccountsWarningProps) {
    const { t } = useTranslation();

    if (accounts.length === 0 && !checkFailed) return null;

    return (
        <div role="alert" className="flex-none flex gap-3 rounded-lg border border-amber-300 bg-amber-50 p-3 text-sm text-amber-950 dark:border-amber-700 dark:bg-amber-950/30 dark:text-amber-100">
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
            <div className="min-w-0">
                {checkFailed ? (
                    <p>{t('accounts.unreadable_check_failed', { defaultValue: 'Could not check for unreadable accounts. Check the logs and retry.' })}</p>
                ) : (
                    <details>
                        <summary className="cursor-pointer">{t('accounts.unreadable_warning', { accountCount: accounts.length, defaultValue: '{{accountCount}} account(s) could not be read. Restore a backup or reauthorize them; do not delete their files before checking for recovery.' })}</summary>
                        <ul className="mt-1 max-h-32 overflow-y-auto list-inside list-disc break-all">
                            {accounts.map((account) => <li key={account.id}>{account.email} ({account.id})</li>)}
                        </ul>
                    </details>
                )}
            </div>
        </div>
    );
}
