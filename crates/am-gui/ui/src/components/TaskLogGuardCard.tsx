import React, { useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import {
  ShieldAlert,
  ShieldCheck,
  RefreshCw,
  Trash2,
  FolderOpen,
  HardDrive,
} from 'lucide-react';
import { tUi } from '../i18n/ui';

interface TaskLogEntry {
  source: string;
  sessionId: string;
  fileName: string;
  path: string;
  dirPath: string;
  sizeBytes: number;
  sizeDeltaBytes: number;
  isActive: boolean;
  estimatedWriteRateBps: number;
  modifiedEpochSecs: number;
}

interface TaskLogScanReport {
  thresholdMb: number;
  totalLogsScanned: number;
  oversizedCount: number;
  activeOversizedCount: number;
  totalOversizedBytes: number;
  ruleInstalled: boolean;
  rulePath: string;
  entries: TaskLogEntry[];
}

interface CleanTaskLogsResult {
  removedCount: number;
  freedBytes: number;
  skippedActiveCount: number;
}

function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${bytes} B`;
}

function fmt(template: string, vars: Record<string, string | number>): string {
  return Object.entries(vars).reduce(
    (acc, [k, v]) => acc.replace(`{${k}}`, String(v)),
    template
  );
}

export const TaskLogGuardCard: React.FC<{
  lang: Parameters<typeof tUi>[0];
  showToast: (msg: string) => void;
}> = ({ lang, showToast }) => {
  const [report, setReport] = useState<TaskLogScanReport | null>(null);
  const [scanning, setScanning] = useState(false);
  const [cleaning, setCleaning] = useState(false);
  const [togglingRule, setTogglingRule] = useState(false);

  const runScan = async () => {
    setScanning(true);
    try {
      const res = await invoke<TaskLogScanReport>('scan_task_logs', { thresholdMb: 5 });
      setReport(res);
    } catch (e) {
      showToast(String(e));
    } finally {
      setScanning(false);
    }
  };

  const handleCleanStale = async () => {
    setCleaning(true);
    try {
      const res = await invoke<CleanTaskLogsResult>('clean_stale_task_logs', { thresholdMb: 5 });
      showToast(
        fmt(tUi(lang, 'toolbox_log_guard_toast_cleaned'), {
          count: res.removedCount,
          size: formatBytes(res.freedBytes),
        })
      );
      await runScan();
    } catch (e) {
      showToast(String(e));
    } finally {
      setCleaning(false);
    }
  };

  const handleToggleRule = async () => {
    if (!report) {
      await runScan();
      return;
    }
    setTogglingRule(true);
    try {
      const nextEnabled = !report.ruleInstalled;
      const installed = await invoke<boolean>('set_task_log_guard_rule', { enabled: nextEnabled });
      setReport((prev) => (prev ? { ...prev, ruleInstalled: installed } : prev));
      showToast(
        installed
          ? tUi(lang, 'toolbox_log_guard_toast_rule_installed')
          : tUi(lang, 'toolbox_log_guard_toast_rule_uninstalled')
      );
    } catch (e) {
      showToast(String(e));
    } finally {
      setTogglingRule(false);
    }
  };

  const hasActive = (report?.activeOversizedCount ?? 0) > 0;
  const hasStale = (report?.oversizedCount ?? 0) > (report?.activeOversizedCount ?? 0);

  return (
    <section className="col-span-full bg-white dark:bg-[#16181e] border border-slate-200/90 dark:border-white/[0.10] dark:shadow-[inset_0_1px_0_rgba(255,255,255,0.04)] rounded-2xl p-4 shadow-xs flex flex-col gap-3">
      <div className="flex flex-wrap items-center justify-between gap-2 pb-2.5 border-b border-gray-100 dark:border-white/[0.06]">
        <div className="flex items-center gap-2.5 min-w-0">
          <div
            className={`w-7 h-7 rounded-lg flex items-center justify-center shrink-0 ${
              hasActive
                ? 'bg-rose-500/10 text-rose-600 dark:text-rose-400'
                : 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'
            }`}
          >
            {hasActive ? (
              <ShieldAlert className="w-4 h-4" />
            ) : (
              <HardDrive className="w-4 h-4" />
            )}
          </div>
          <div className="min-w-0">
            <div className="flex items-center gap-2 flex-wrap">
              <h2 className="text-xs font-bold text-gray-900 dark:text-zinc-100">
                {tUi(lang, 'toolbox_log_guard_title')}
              </h2>
              {report && (
                <span
                  className={`px-1.5 py-0.5 rounded-full text-[9.5px] font-semibold ${
                    hasActive
                      ? 'bg-rose-500/15 text-rose-600 dark:text-rose-400'
                      : report.oversizedCount > 0
                        ? 'bg-amber-500/15 text-amber-600 dark:text-amber-400'
                        : 'bg-emerald-500/10 text-emerald-600 dark:text-emerald-400'
                  }`}
                >
                  {hasActive
                    ? fmt(tUi(lang, 'toolbox_log_guard_badge_active'), {
                        count: report.activeOversizedCount,
                      })
                    : report.oversizedCount > 0
                      ? fmt(tUi(lang, 'toolbox_log_guard_badge_oversized'), {
                          count: report.oversizedCount,
                        })
                      : tUi(lang, 'toolbox_log_guard_badge_healthy')}
                </span>
              )}
            </div>
            <p className="text-[10.5px] text-slate-500 dark:text-zinc-400 truncate mt-0.5">
              {tUi(lang, 'toolbox_log_guard_desc')}
            </p>
          </div>
        </div>

        <div className="flex items-center gap-2 shrink-0">
          {report && (
            <button
              type="button"
              disabled={togglingRule}
              onClick={handleToggleRule}
              className={`px-2.5 py-1 rounded-lg text-[11px] font-medium transition-colors cursor-pointer ${
                report.ruleInstalled
                  ? 'bg-rose-500/10 hover:bg-rose-500/20 text-rose-600 dark:text-rose-400'
                  : 'bg-slate-100 hover:bg-slate-200 dark:bg-white/[0.06] dark:hover:bg-white/[0.10] text-slate-700 dark:text-zinc-200'
              }`}
            >
              {report.ruleInstalled
                ? tUi(lang, 'toolbox_log_guard_btn_uninstall_rule')
                : tUi(lang, 'toolbox_log_guard_btn_install_rule')}
            </button>
          )}
          {hasStale && (
            <button
              type="button"
              disabled={cleaning}
              onClick={handleCleanStale}
              className="inline-flex items-center gap-1 px-2.5 py-1 rounded-lg text-[11px] font-medium bg-amber-500/10 hover:bg-amber-500/20 text-amber-700 dark:text-amber-300 transition-colors cursor-pointer"
            >
              <Trash2 className="w-3 h-3" />
              {tUi(lang, 'toolbox_log_guard_btn_clean_stale')}
            </button>
          )}
          <button
            type="button"
            disabled={scanning}
            onClick={runScan}
            className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg text-[11px] font-medium bg-blue-600 hover:bg-blue-700 text-white shadow-2xs transition-colors cursor-pointer disabled:opacity-60"
          >
            <RefreshCw className={`w-3 h-3 ${scanning ? 'animate-spin' : ''}`} />
            {scanning
              ? tUi(lang, 'toolbox_log_guard_btn_scanning')
              : tUi(lang, 'toolbox_log_guard_btn_scan')}
          </button>
        </div>
      </div>

      {!report ? (
        <div className="text-[11px] text-slate-500 dark:text-zinc-400 flex items-center gap-1.5">
          <ShieldCheck className="w-3.5 h-3.5 text-slate-400 shrink-0" />
          <span>{tUi(lang, 'toolbox_log_guard_hint_idle')}</span>
        </div>
      ) : report.entries.length === 0 ? (
        <div className="text-[11px] text-emerald-600 dark:text-emerald-400 flex items-center gap-1.5">
          <ShieldCheck className="w-3.5 h-3.5 shrink-0" />
          <span>
            {fmt(tUi(lang, 'toolbox_log_guard_hint_clean'), {
              total: report.totalLogsScanned,
              mb: report.thresholdMb,
            })}
          </span>
        </div>
      ) : (
        <div className="flex flex-col gap-1.5">
          {report.entries.map((entry) => (
            <div
              key={entry.path}
              className={`p-2.5 rounded-xl border flex items-center justify-between gap-3 ${
                entry.isActive
                  ? 'bg-rose-500/5 border-rose-500/30'
                  : 'bg-slate-50/70 dark:bg-white/[0.025] border-slate-200/70 dark:border-white/[0.06]'
              }`}
            >
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-1.5 flex-wrap text-[11px]">
                  <span className="uppercase px-1.5 py-0.5 rounded bg-slate-200/70 dark:bg-white/[0.08] text-slate-700 dark:text-zinc-200 font-semibold text-[9.5px]">
                    {entry.source}
                  </span>
                  <span className="font-mono font-semibold text-gray-900 dark:text-zinc-100">
                    {formatBytes(entry.sizeBytes)}
                  </span>
                  {entry.isActive ? (
                    <span className="px-1.5 py-0.5 rounded bg-rose-500/15 text-rose-600 dark:text-rose-400 text-[9.5px] font-semibold">
                      {fmt(tUi(lang, 'toolbox_log_guard_status_active'), {
                        rate: formatBytes(entry.estimatedWriteRateBps),
                      })}
                    </span>
                  ) : (
                    <span className="px-1.5 py-0.5 rounded bg-slate-200/60 dark:bg-white/[0.06] text-slate-500 dark:text-zinc-400 text-[9.5px]">
                      {tUi(lang, 'toolbox_log_guard_status_stale')}
                    </span>
                  )}
                </div>
                <p
                  title={entry.path}
                  className="text-[10px] font-mono text-slate-500 dark:text-zinc-400 truncate mt-0.5"
                >
                  {entry.path}
                </p>
              </div>
              <button
                type="button"
                onClick={() =>
                  void invoke('open_task_log_dir', { dirPath: entry.dirPath }).catch((e) =>
                    showToast(String(e))
                  )
                }
                className="p-1.5 rounded-lg text-slate-500 hover:text-slate-800 dark:text-zinc-400 dark:hover:text-zinc-100 hover:bg-slate-200/60 dark:hover:bg-white/[0.08] transition-colors cursor-pointer shrink-0"
                title={tUi(lang, 'toolbox_log_guard_open_folder')}
              >
                <FolderOpen className="w-3.5 h-3.5" />
              </button>
            </div>
          ))}
        </div>
      )}
    </section>
  );
};
