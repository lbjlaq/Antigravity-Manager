import { useEffect, useState } from 'react';
import { ChevronLeft, ChevronRight, RefreshCw } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { resolveLocalUsageRange, type LocalUsagePeriod } from '../../utils/localUsageRange';
import { request } from '../../utils/request';

const tokenColumns = ['prompt', 'uncached_prompt', 'output', 'cached', 'thoughts', 'tool_prompt', 'total'] as const;
const periods = ['today', 'week', 'all', 'custom'] as const;
const pageSize = 25;

type UsageSummary = {
    recorded_turns: number;
    sessions: number;
    tokens: Record<(typeof tokenColumns)[number], number | null>;
};
type DailyUsage = UsageSummary & { date: string };
type ModelUsage = UsageSummary & { model: string | null };
type SourceUsage = {
    source: 'antigravity' | 'agy' | 'gemini_cli';
    status: 'complete' | 'partial' | 'unconfigured';
    skipped_files: number;
    skipped_records: number;
    summary: UsageSummary;
    daily: DailyUsage[];
    models: ModelUsage[];
};
type ReportState = { kind: 'loading' | 'error' } | { kind: 'ready'; sources: SourceUsage[] };

type DateFilter = { period: LocalUsagePeriod; from: string; through: string };

const pillGroup = 'inline-flex flex-wrap rounded-xl border border-gray-200/80 bg-gray-100/90 p-0.5 dark:border-base-300/80 dark:bg-base-200/90';
const control = 'rounded-lg px-2.5 py-1.5 text-xs font-medium focus-visible:outline focus-visible:outline-2 focus-visible:outline-blue-500';
const dateInput = 'input input-bordered input-sm w-full min-w-0 sm:w-auto';

function UsageTable<T extends UsageSummary>({ label, rows, rowLabel, rowKey }: {
    label: string;
    rows: T[];
    rowLabel: (row: T) => string | null;
    rowKey: (row: T) => string;
}) {
    const { t, i18n } = useTranslation(undefined, { keyPrefix: 'token_stats.local_usage' });
    const [page, setPage] = useState(0);
    const pages = Math.ceil(rows.length / pageSize);
    const format = new Intl.NumberFormat(i18n.resolvedLanguage || i18n.language);
    const numberCell = 'whitespace-nowrap px-3 py-2 text-right tabular-nums';
    const unknown = <span title={t('unknown')}><span aria-hidden="true">—</span><span className="sr-only">{t('unknown')}</span></span>;
    return (
        <>
            <div className="overflow-x-auto" tabIndex={0} role="region" aria-label={label}>
                <table className="w-full text-xs" aria-label={label}>
                    <thead className="bg-gray-50 text-gray-700 dark:bg-base-200 dark:text-base-content/80">
                        <tr>
                            <th scope="col" className="px-3 py-2 text-left">{label}</th>
                            <th scope="col" className={numberCell}>{t('turns')}</th>
                            <th scope="col" className={numberCell}>{t('sessions')}</th>
                            {tokenColumns.map(token => <th key={token} scope="col" className={numberCell}>{t(token)}</th>)}
                        </tr>
                    </thead>
                    <tbody className="divide-y divide-gray-100 dark:divide-base-300">
                        {rows.slice(page * pageSize, (page + 1) * pageSize).map(row => (
                            <tr key={rowKey(row)}>
                                <th scope="row" className="max-w-60 break-words px-3 py-2 text-left font-medium">{rowLabel(row) ?? unknown}</th>
                                <td className={numberCell}>{format.format(row.recorded_turns)}</td>
                                <td className={numberCell}>{format.format(row.sessions)}</td>
                                {tokenColumns.map(token => {
                                    const count = row.tokens[token];
                                    return <td key={token} className={numberCell}>{count === null ? unknown : format.format(count)}</td>;
                                })}
                            </tr>
                        ))}
                    </tbody>
                </table>
            </div>
            {pages > 1 && (
                <div className="flex items-center justify-end gap-2 px-3 py-2 text-xs tabular-nums">
                    <button type="button" className="btn btn-ghost btn-xs" aria-label={t('previous')} disabled={page === 0} onClick={() => setPage(page - 1)}><ChevronLeft size={14} /></button>
                    <span aria-live="polite">{page + 1} / {pages}</span>
                    <button type="button" className="btn btn-ghost btn-xs" aria-label={t('next')} disabled={page + 1 >= pages} onClick={() => setPage(page + 1)}><ChevronRight size={14} /></button>
                </div>
            )}
        </>
    );
}

function SourceCard({ source }: { source: SourceUsage }) {
    const { t } = useTranslation(undefined, { keyPrefix: 'token_stats.local_usage' });
    return (
        <section className="overflow-hidden rounded-xl border border-gray-200 bg-white dark:border-base-300 dark:bg-base-100">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2.5">
                <h2 className="text-sm font-semibold">{t(source.source)}</h2>
                <span className={`rounded px-1.5 py-0.5 text-xs ${source.status === 'partial'
                    ? 'bg-amber-50 text-amber-800 dark:bg-amber-500/15 dark:text-amber-300'
                    : 'bg-gray-100 text-gray-700 dark:bg-base-200 dark:text-base-content/80'}`}>{t(source.status)}</span>
                {source.status === 'partial' && (
                    <span className="text-xs text-gray-600 dark:text-base-content/70">{t('skipped', { files: source.skipped_files, records: source.skipped_records })}</span>
                )}
            </div>
            {source.summary.recorded_turns === 0 ? (
                <p className="px-3 pb-3 text-xs text-gray-600 dark:text-base-content/70">
                    {t(source.status === 'unconfigured' ? 'not_enabled' : source.status === 'partial' ? 'partial_empty' : 'empty')}
                </p>
            ) : (
                <>
                    <UsageTable label={t('scope')} rows={[source.summary]} rowLabel={() => t('source_total')} rowKey={() => 'total'} />
                    <details className="border-t border-gray-100 dark:border-base-300">
                        <summary className="cursor-pointer px-3 py-2 text-xs font-semibold">{t('daily')}</summary>
                        <UsageTable label={t('date')} rows={source.daily} rowLabel={row => row.date} rowKey={row => row.date} />
                    </details>
                    <details className="border-t border-gray-100 dark:border-base-300">
                        <summary className="cursor-pointer px-3 py-2 text-xs font-semibold">{t('models')}</summary>
                        <UsageTable label={t('model')} rows={source.models} rowLabel={row => row.model} rowKey={row => JSON.stringify(row.model)} />
                    </details>
                </>
            )}
        </section>
    );
}

export function LocalUsagePanel() {
    const { t } = useTranslation(undefined, { keyPrefix: 'token_stats.local_usage' });
    const [period, setPeriod] = useState<LocalUsagePeriod>('today');
    const [from, setFrom] = useState('');
    const [through, setThrough] = useState('');
    const [applied, setApplied] = useState<DateFilter | null>({ period: 'today', from: '', through: '' });
    const [report, setReport] = useState<ReportState>({ kind: 'loading' });
    const validCustom = resolveLocalUsageRange('custom', from, through) !== null;
    const dirty = period === 'custom' && (applied?.period !== 'custom' || from !== applied.from || through !== applied.through);

    function apply(filter: DateFilter | null) {
        setReport({ kind: 'loading' });
        setApplied(filter);
    }

    useEffect(() => {
        if (!applied) return;
        const range = resolveLocalUsageRange(applied.period, applied.from, applied.through);
        if (!range) return;
        let active = true;
        request<{ sources: SourceUsage[] }>('get_local_recorded_usage', range).then(
            response => { if (active) setReport({ kind: 'ready', sources: response.sources }); },
            () => { if (active) setReport({ kind: 'error' }); },
        );
        return () => { active = false; };
    }, [applied]);

    return (
        <section aria-label={t('title')} className="flex min-w-0 flex-col gap-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
                <div className={pillGroup} role="group" aria-label={t('range')}>
                    {periods.map(value => (
                        <button key={value} type="button" aria-pressed={period === value}
                            className={`${control} ${period === value ? 'bg-white font-semibold text-blue-700 shadow-sm dark:bg-base-100 dark:text-blue-400' : 'text-gray-600 hover:text-gray-900 dark:text-base-content/70 dark:hover:text-base-content'}`}
                            onClick={() => {
                                if (period === value) return;
                                setPeriod(value);
                                apply(value === 'custom' ? null : { period: value, from: '', through: '' });
                            }}>
                            {t(value)}
                        </button>
                    ))}
                </div>
                <button type="button" className="btn btn-primary btn-sm" disabled={!applied || dirty || report.kind === 'loading'}
                    onClick={() => { if (applied) apply({ ...applied }); }}>
                    <RefreshCw size={14} aria-hidden="true" className={applied && report.kind === 'loading' ? 'motion-safe:animate-spin' : ''} />
                    {t('refresh')}
                </button>
            </div>
            {period === 'custom' && (
                <form className="flex flex-wrap items-end gap-2" onSubmit={event => {
                    event.preventDefault();
                    if (validCustom) apply({ period, from, through });
                }}>
                    <label className="flex min-w-0 flex-col gap-1 text-xs font-medium">{t('from')}
                        <input className={dateInput} type="date" value={from} onChange={event => setFrom(event.target.value)} />
                    </label>
                    <label className="flex min-w-0 flex-col gap-1 text-xs font-medium">{t('through')}
                        <input className={dateInput} type="date" value={through} onChange={event => setThrough(event.target.value)} />
                    </label>
                    <button type="submit" className="btn btn-sm" disabled={!validCustom || (!dirty && report.kind === 'loading')}>{t('apply')}</button>
                </form>
            )}
            <p className="max-w-prose text-xs leading-relaxed text-gray-600 dark:text-base-content/70">{t('description')} {t('timezone')} {t('unknown_note')}</p>
            {dirty ? (
                <p role="status" className="text-sm">{t(from && through && !validCustom ? 'invalid_range' : 'choose_dates')}</p>
            ) : report.kind === 'ready' ? (
                report.sources.map(source => <SourceCard key={source.source} source={source} />)
            ) : (
                <p role={report.kind === 'error' ? 'alert' : 'status'} className="text-sm">{t(report.kind)}</p>
            )}
        </section>
    );
}
