import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { ZcodeAccount, ZcodePlan, ZcodeQuota } from '../../stores/useZcodeAccountStore';
import { useZcodeAccountStore } from '../../stores/useZcodeAccountStore';
import { request } from '../../utils/request';
import { showToast } from '../common/ToastContainer';

const date = (seconds: number) => new Date(seconds * 1000).toLocaleString();
const owns = (plan: ZcodePlan, quota: ZcodeQuota) => plan.instanceId && quota.instanceId
    ? plan.instanceId === quota.instanceId : plan.id === quota.planId;

export default function ZcodePlanDetails({ account }: { account: ZcodeAccount }) {
    const { t } = useTranslation();
    const loadAccounts = useZcodeAccountStore(state => state.loadAccounts);
    const [claiming, setClaiming] = useState<string | null>(null);
    const billing = account.billing;
    if (account.authMode !== 'oauth') return null;

    const claim = async (planId: string) => {
        setClaiming(planId);
        try {
            await request('claim_zcode_plan', { accountId: account.id, planId });
            await loadAccounts();
            showToast(t('zcode_accounts.claim_success'), 'success');
        } catch (error) {
            showToast(String(error), 'error');
        } finally {
            setClaiming(null);
        }
    };

    return (
        <div className="space-y-2 text-xs text-gray-500 dark:text-gray-400">
            {account.syncError && (
                <p role="status" className="text-amber-700 dark:text-amber-400">
                    {t('zcode_accounts.sync_failed')} {account.syncError}
                </p>
            )}
            {!billing ? (
                <p>{t('zcode_accounts.plans_not_synced')}</p>
            ) : (
                <>
                    <p>{t('zcode_accounts.last_synced', { time: date(billing.checkedAt) })}</p>
                    {billing.plans.length === 0 && <p>{t('zcode_accounts.no_plans')}</p>}
                    <div className="grid gap-2 sm:grid-cols-2">
                        {billing.plans.map(plan => (
                            <section key={plan.instanceId || plan.id} className="rounded-xl border border-gray-200 p-3 dark:border-base-300">
                                <div className="flex flex-wrap items-center justify-between gap-2">
                                    <h4 className="font-medium text-gray-800 dark:text-gray-200">{plan.name}</h4>
                                    <span>{t(`zcode_accounts.status_${plan.status}`, { defaultValue: plan.status })}</span>
                                </div>
                                {plan.endsAt && <p className="mt-1">{t('zcode_accounts.expires', { time: date(plan.endsAt) })}</p>}
                                {billing.quotas.filter(quota => owns(plan, quota)).map(quota => {
                                    const grant = plan.grants.find(item => item.id === quota.grantId);
                                    const period = grant?.period;
                                    return (
                                        <div key={quota.id} className="mt-3 space-y-1">
                                            <div className="flex flex-wrap justify-between gap-1">
                                                <span className="font-medium">{quota.name || quota.models.join(', ')}</span>
                                                <span>{quota.available === null ? '—' : quota.available.toLocaleString()}
                                                    {quota.total !== null && ` / ${quota.total.toLocaleString()}`} {quota.unit}</span>
                                            </div>
                                            {quota.total !== null && quota.total > 0 && quota.available !== null && (
                                                <progress className="progress progress-success h-1.5 w-full" max={quota.total}
                                                    value={Math.min(quota.total, quota.available)}
                                                    aria-label={t('zcode_accounts.quota_remaining', { model: quota.name || quota.models.join(', ') })} />
                                            )}
                                            {period && <span>{t(`zcode_accounts.period_${period}`, { defaultValue: period })}</span>}
                                            {quota.resetsAt && <p>{t(period === 'daily' || period === 'weekly' || period === 'monthly'
                                                ? 'zcode_accounts.resets' : 'zcode_accounts.expires', { time: date(quota.resetsAt) })}</p>}
                                        </div>
                                    );
                                })}
                            </section>
                        ))}
                    </div>
                    {billing.offersError && <p role="status">{t('zcode_accounts.offers_failed')} {billing.offersError}</p>}
                    {!billing.offersError && billing.offers.length === 0 && <p>{t('zcode_accounts.no_offers')}</p>}
                    {billing.offers.map(offer => (
                        <section key={offer.id} className="rounded-xl border border-indigo-200 p-3 dark:border-indigo-900">
                            <div className="flex flex-wrap items-center justify-between gap-2">
                                <h4 className="font-medium text-gray-800 dark:text-gray-200">{offer.name}</h4>
                                <button type="button" className="btn btn-primary btn-sm" disabled={claiming !== null}
                                    onClick={() => void claim(offer.id)}>
                                    {claiming === offer.id ? t('common.loading') : t('zcode_accounts.claim_plan')}
                                </button>
                            </div>
                            {offer.description && <p className="mt-1">{offer.description}</p>}
                            {offer.grants.map(grant => (
                                <p key={grant.id} className="mt-1">{grant.name || grant.models.join(', ')}: {grant.amount?.toLocaleString() ?? '—'} {grant.unit}
                                    {' · '}{t(`zcode_accounts.period_${grant.period}`, { defaultValue: grant.period })}</p>
                            ))}
                        </section>
                    ))}
                </>
            )}
        </div>
    );
}
