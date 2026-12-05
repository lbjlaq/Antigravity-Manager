import { useState } from 'react';
import { ChevronLeft, ChevronRight } from 'lucide-react';
import type { LocalUsageReport, LocalUsageSummary } from '../../api';
import { tUi } from '../../i18n/ui';

const tokenColumns = ['prompt', 'uncached_prompt', 'output', 'cached', 'thoughts', 'tool_prompt', 'total'] as const;
const pageSize = 25;
type UsageRow = LocalUsageSummary & { label: string; key: string };

function UsageTable({ rows, label, lang }: { rows: UsageRow[]; label: string; lang: string }) {
  const [page, setPage] = useState(0);
  const pages = Math.ceil(rows.length / pageSize);
  const current = Math.min(page, pages - 1);
  const format = new Intl.NumberFormat(lang);
  const unknown = tUi(lang, 'local_usage_unknown');
  const numeric = 'px-2.5 py-2 text-right whitespace-nowrap tabular-nums';

  return (
    <div>
      <div className="overflow-x-auto">
        <table aria-label={label} className="w-full text-xs">
          <thead className="bg-slate-50 dark:bg-white/5 text-slate-600 dark:text-zinc-400">
            <tr>
              <th scope="col" className="px-3 py-2 text-left">{label}</th>
              <th scope="col" className={numeric}>{tUi(lang, 'local_usage_turns')}</th>
              <th scope="col" className={numeric}>{tUi(lang, 'local_usage_sessions')}</th>
              {tokenColumns.map((token) => <th scope="col" className={numeric} key={token}>{tUi(lang, `local_usage_${token}`)}</th>)}
            </tr>
          </thead>
          <tbody className="divide-y divide-slate-100 dark:divide-white/5">
            {rows.slice(current * pageSize, (current + 1) * pageSize).map((row) => (
              <tr key={row.key}>
                <th scope="row" className="max-w-[15rem] break-all px-3 py-2 text-left font-medium">{row.label}</th>
                <td className={numeric}>{format.format(row.recorded_turns)}</td>
                <td className={numeric}>{format.format(row.sessions)}</td>
                {tokenColumns.map((token) => {
                  const value = row.tokens[token];
                  return <td className={numeric} key={token}>{value === null ? <abbr title={unknown} className="no-underline">—<span className="sr-only">{unknown}</span></abbr> : format.format(value)}</td>;
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {pages > 1 && (
        <div className="flex items-center justify-end gap-2 px-3 py-2 text-xs tabular-nums">
          <button type="button" aria-label={tUi(lang, 'local_usage_previous')} disabled={current === 0} onClick={() => setPage(current - 1)} className="rounded p-1 hover:bg-slate-100 dark:hover:bg-white/10 disabled:opacity-40"><ChevronLeft size={14} /></button>
          <span>{current + 1} / {pages}</span>
          <button type="button" aria-label={tUi(lang, 'local_usage_next')} disabled={current + 1 === pages} onClick={() => setPage(current + 1)} className="rounded p-1 hover:bg-slate-100 dark:hover:bg-white/10 disabled:opacity-40"><ChevronRight size={14} /></button>
        </div>
      )}
    </div>
  );
}

export function LocalUsagePanel({ report, lang }: { report: LocalUsageReport; lang: string }) {
  const t = (key: string, params?: Record<string, string | number>) => tUi(lang, `local_usage_${key}`, params);
  return (
    <section aria-label={t('title')} className="flex flex-col gap-3 text-slate-900 dark:text-zinc-100">
      <p className="text-xs text-slate-600 dark:text-zinc-400">{t('description')} {t('unknown_note')}</p>
      {report.sources.map((source) => (
        <section key={source.source} className="overflow-hidden rounded-xl border border-slate-200 bg-white dark:border-white/10 dark:bg-[#16181e]">
          <div className="flex flex-wrap items-center gap-2 px-3 py-2.5">
            <h2 className="text-sm font-semibold">{t(source.source)}</h2>
            <span className={`rounded px-1.5 py-0.5 text-xs ${source.status === 'partial' ? 'bg-amber-50 text-amber-800 dark:bg-amber-400/10 dark:text-amber-300' : 'bg-slate-100 text-slate-700 dark:bg-white/5 dark:text-zinc-300'}`}>{t(source.status)}</span>
            {source.status === 'partial' && <p className="text-xs text-slate-600 dark:text-zinc-400">{t('skipped', { files: source.skipped_files, records: source.skipped_records })}</p>}
          </div>
          {source.summary.recorded_turns === 0 ? (
            <p className="px-3 pb-3 text-xs text-slate-600 dark:text-zinc-400">{t(source.status === 'unconfigured' ? 'not_enabled' : 'empty')}</p>
          ) : (
            <>
              <UsageTable lang={lang} label={t('scope')} rows={[{ ...source.summary, label: t('source_total'), key: 'total' }]} />
              <details className="border-t border-slate-100 dark:border-white/5">
                <summary className="cursor-pointer px-3 py-2 text-xs font-medium">{t('daily')}</summary>
                <UsageTable lang={lang} label={t('date')} rows={source.daily.map(row => ({ ...row, label: row.date, key: row.date }))} />
              </details>
              <details className="border-t border-slate-100 dark:border-white/5">
                <summary className="cursor-pointer px-3 py-2 text-xs font-medium">{t('models')}</summary>
                <UsageTable lang={lang} label={t('model')} rows={source.models.map(row => ({ ...row, label: row.model ?? t('unknown'), key: JSON.stringify(row.model) }))} />
              </details>
            </>
          )}
        </section>
      ))}
    </section>
  );
}
