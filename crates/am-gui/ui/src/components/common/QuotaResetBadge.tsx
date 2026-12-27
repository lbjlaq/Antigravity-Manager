import React, { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { QuotaWindow } from '../../utils/quota';
import { tUi } from '../../i18n/ui';

type TickListener = (now: number) => void;

const tickListeners = new Set<TickListener>();
let tickTimer: number | null = null;
let visibilityBound = false;

function broadcastTick(): void {
  if (typeof document !== 'undefined' && document.hidden) return;
  const now = Date.now();
  tickListeners.forEach((fn) => fn(now));
}

function subscribeSecondTick(listener: TickListener): () => void {
  tickListeners.add(listener);
  if (typeof window !== 'undefined' && tickTimer === null) {
    if (!visibilityBound && typeof document !== 'undefined') {
      visibilityBound = true;
      document.addEventListener('visibilitychange', () => {
        if (!document.hidden && tickListeners.size > 0) {
          broadcastTick();
        }
      });
    }
    tickTimer = window.setInterval(broadcastTick, 1000);
  }
  return () => {
    tickListeners.delete(listener);
    if (tickListeners.size === 0 && tickTimer !== null && typeof window !== 'undefined') {
      window.clearInterval(tickTimer);
      tickTimer = null;
    }
  };
}

function useSecondNow(active: boolean = true): number {
  const [now, setNow] = useState<number>(() => Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    return subscribeSecondTick(setNow);
  }, [active]);
  return now;
}

const ZH_WEEKDAYS = ['周日', '周一', '周二', '周三', '周四', '周五', '周六'] as const;
const ZH_TW_WEEKDAYS = ['週日', '週一', '週二', '週三', '週四', '週五', '週六'] as const;

const LOCALE_MAP: Record<string, string> = {
  zh: 'zh-CN',
  'zh-CN': 'zh-CN',
  'zh-TW': 'zh-TW',
  en: 'en-US',
  ja: 'ja-JP',
  ko: 'ko-KR',
  ru: 'ru-RU',
  es: 'es-ES',
  fr: 'fr-FR',
  pt: 'pt-BR',
  tr: 'tr-TR',
  vi: 'vi-VN',
  ar: 'ar-SA',
  my: 'ms-MY',
};

function resolveLocale(lang: string): string {
  return LOCALE_MAP[lang] || lang || 'en-US';
}

function pad2(n: number): string {
  return String(n).padStart(2, '0');
}

function formatResetTimestamp(target: Date, now: Date, lang: string): string {
  const sameYear = target.getFullYear() === now.getFullYear();
  const hhmmss = `${pad2(target.getHours())}:${pad2(target.getMinutes())}:${pad2(target.getSeconds())}`;

  if (lang === 'zh' || lang === 'zh-CN' || lang === 'zh-TW' || lang === 'ja') {
    const yearPrefix = sameYear ? '' : `${target.getFullYear()}年`;
    return `${yearPrefix}${target.getMonth() + 1}月${target.getDate()}日 ${hhmmss}`;
  }

  const locale = resolveLocale(lang);
  try {
    const datePart = new Intl.DateTimeFormat(locale, {
      ...(sameYear ? {} : { year: 'numeric' }),
      month: 'short',
      day: 'numeric',
    }).format(target);
    return `${datePart} ${hhmmss}`;
  } catch {
    const yearPrefix = sameYear ? '' : `${target.getFullYear()}-`;
    return `${yearPrefix}${pad2(target.getMonth() + 1)}-${pad2(target.getDate())} ${hhmmss}`;
  }
}

function formatWeekday(target: Date, lang: string): string {
  const day = target.getDay();
  if (lang === 'zh' || lang === 'zh-CN') return ZH_WEEKDAYS[day];
  if (lang === 'zh-TW') return ZH_TW_WEEKDAYS[day];
  const locale = resolveLocale(lang);
  try {
    return new Intl.DateTimeFormat(locale, { weekday: 'short' }).format(target);
  } catch {
    return ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'][day];
  }
}

function formatRemainingDetail(remainSec: number, lang: string): string {
  if (remainSec <= 0) {
    return tUi(lang, 'quota_reset_arrived');
  }
  const d = Math.floor(remainSec / 86400);
  const h = Math.floor((remainSec % 86400) / 3600);
  const m = Math.floor((remainSec % 3600) / 60);
  const s = remainSec % 60;
  if (d > 0) {
    return tUi(lang, 'quota_reset_remain_days', { d, h, m, s });
  }
  return tUi(lang, 'quota_reset_remain_hms', { h, m, s });
}

function getEffectiveCssZoom(): number {
  if (typeof window === 'undefined' || typeof document === 'undefined') return 1;
  const raw =
    document.documentElement.style.zoom ||
    window.getComputedStyle(document.documentElement).zoom;
  if (!raw || raw === 'normal') return 1;
  if (raw.endsWith('%')) {
    const pct = parseFloat(raw);
    return Number.isFinite(pct) && pct > 0 ? pct / 100 : 1;
  }
  const num = parseFloat(raw);
  return Number.isFinite(num) && num > 0 ? num : 1;
}

interface QuotaResetPortalTooltipProps {
  window: QuotaWindow;
  resetAtMs: number;
  now: number;
  lang: string;
  cursor: { x: number; y: number };
  includeDateMeta?: boolean;
}

const QuotaResetPortalTooltip: React.FC<QuotaResetPortalTooltipProps> = ({
  window: win,
  resetAtMs,
  now,
  lang,
  cursor,
  includeDateMeta = false,
}) => {
  const tipRef = useRef<HTMLDivElement | null>(null);
  const is5h = win === '5h';
  const remainMs = resetAtMs - now;
  const remainSec = Math.max(0, Math.round(remainMs / 1000));
  const detailText = formatRemainingDetail(remainSec, lang);
  const target = new Date(resetAtMs);
  const formatted = includeDateMeta ? formatResetTimestamp(target, new Date(now), lang) : '';
  const weekday = includeDateMeta ? formatWeekday(target, lang) : '';
  const day = target.getDay();
  const isWeekend = day === 0 || day === 6;

  useLayoutEffect(() => {
    const tipEl = tipRef.current;
    if (!tipEl || typeof window === 'undefined') return;
    // ZoomManager 在浏览器模式或 WebView 回退路径会设置 html.style.zoom；
    // clientX / innerWidth / getBoundingClientRect 为视口坐标，而 fixed 的 left/top 会再乘以 CSS zoom，
    // 因此需除以有效 CSS zoom 系数，确保在 85%~150% 任意缩放档位及原生 setZoom 下都紧贴光标零错位。
    const cssZoom = getEffectiveCssZoom();
    const rect = tipEl.getBoundingClientRect();
    const pad = 8;
    const desiredLeft = Math.max(
      pad,
      Math.min(cursor.x + 14, window.innerWidth - rect.width - pad)
    );
    const desiredTop =
      cursor.y - rect.height - 10 < pad
        ? Math.min(cursor.y + 16, window.innerHeight - rect.height - pad)
        : cursor.y - rect.height - 10;
    tipEl.style.left = `${desiredLeft / cssZoom}px`;
    tipEl.style.top = `${desiredTop / cssZoom}px`;
  }, [cursor, detailText, formatted]);

  if (typeof document === 'undefined') return null;

  return createPortal(
    <div
      ref={tipRef}
      className="fixed left-[-9999px] top-[-9999px] z-[9999] pointer-events-none max-w-[340px] px-[9px] py-[6px] rounded-[7px] bg-slate-900/95 text-slate-100 font-mono text-[11px] leading-[1.5] whitespace-nowrap shadow-[0_4px_14px_rgba(0,0,0,0.25)] border border-white/[0.08]"
    >
      <div className="text-[9.5px] text-slate-400 mb-[1px]">
        <b className={is5h ? 'font-bold text-sky-400' : 'font-bold text-amber-400'}>
          {win.toUpperCase()}
        </b>{' '}
        {tUi(lang, 'quota_reset_countdown_title')}
      </div>
      {includeDateMeta && (
        <div className="flex items-center gap-1.5 text-[10.5px] text-slate-200 mb-[1px]">
          <span>{formatted}</span>
          <span
            className={`inline-flex items-center justify-center font-mono text-[9px] leading-none font-bold px-[3.5px] py-[1.5px] rounded-[4px] border ${
              isWeekend
                ? 'bg-amber-500/20 text-amber-300 border-amber-400/35'
                : 'bg-emerald-500/20 text-emerald-300 border-emerald-400/35'
            }`}
          >
            {weekday}
          </span>
        </div>
      )}
      <div>{detailText}</div>
    </div>,
    document.body
  );
};

interface CountdownRingProps {
  window: QuotaWindow;
  resetAtMs: number;
  lang: string;
}

const QuotaCountdownRing: React.FC<CountdownRingProps> = React.memo(({ window: win, resetAtMs, lang }) => {
  const now = useSecondNow(true);
  const [hovered, setHovered] = useState(false);
  const [cursor, setCursor] = useState<{ x: number; y: number }>({ x: 0, y: 0 });

  const is5h = win === '5h';
  const windowMs = is5h ? 5 * 3_600_000 : 7 * 86_400_000;
  const remainMs = resetAtMs - now;
  const pct = Math.max(0, Math.min(100, (remainMs / windowMs) * 100));
  const remainSec = Math.max(0, Math.round(remainMs / 1000));
  const detailText = formatRemainingDetail(remainSec, lang);

  return (
    <>
      <span
        title=""
        onMouseEnter={(e) => {
          setCursor({ x: e.clientX, y: e.clientY });
          setHovered(true);
        }}
        onMouseMove={(e) => setCursor({ x: e.clientX, y: e.clientY })}
        onMouseLeave={() => setHovered(false)}
        className="inline-flex items-center justify-center shrink-0 cursor-default"
        aria-label={`${win.toUpperCase()} ${tUi(lang, 'quota_reset_countdown_title')}: ${detailText}`}
      >
        <svg viewBox="0 0 36 36" className="w-[13px] h-[13px] shrink-0 -rotate-90">
          <circle
            cx="18"
            cy="18"
            r="15.9155"
            fill="none"
            stroke="rgba(148,163,184,0.25)"
            strokeWidth="3.2"
          />
          <circle
            cx="18"
            cy="18"
            r="15.9155"
            fill="none"
            stroke={is5h ? '#0ea5e9' : '#f59e0b'}
            strokeWidth="3.2"
            strokeLinecap="round"
            strokeDasharray="100 100"
            strokeDashoffset={100 - pct}
            style={{ transition: 'stroke-dashoffset 0.6s linear' }}
          />
        </svg>
      </span>

      {hovered && (
        <QuotaResetPortalTooltip
          window={win}
          resetAtMs={resetAtMs}
          now={now}
          lang={lang}
          cursor={cursor}
        />
      )}
    </>
  );
});

interface QuotaResetTooltipTriggerProps {
  window: QuotaWindow;
  resetAtMs: number;
  lang: string;
  children: React.ReactNode;
  className?: string;
}

/** 仅悬停模式：保持紧凑单行不占横向宽度，悬停时才激活 1s 计时并弹出包含刷新时刻、周几标签与倒计时的深色气泡 */
export const QuotaResetTooltipTrigger: React.FC<QuotaResetTooltipTriggerProps> = React.memo(
  ({ window: win, resetAtMs, lang, children, className = '' }) => {
    const [hovered, setHovered] = useState(false);
    const [cursor, setCursor] = useState<{ x: number; y: number }>({ x: 0, y: 0 });
    const now = useSecondNow(hovered);

    return (
      <>
        <span
          title=""
          onMouseEnter={(e) => {
            setCursor({ x: e.clientX, y: e.clientY });
            setHovered(true);
          }}
          onMouseMove={(e) => setCursor({ x: e.clientX, y: e.clientY })}
          onMouseLeave={() => setHovered(false)}
          className={`cursor-default hover:text-slate-600 dark:hover:text-zinc-300 transition-colors ${className}`}
        >
          {children}
        </span>

        {hovered && (
          <QuotaResetPortalTooltip
            window={win}
            resetAtMs={resetAtMs}
            now={now}
            lang={lang}
            cursor={cursor}
            includeDateMeta
          />
        )}
      </>
    );
  }
);

interface QuotaResetBadgeProps {
  window: QuotaWindow;
  resetAtMs: number;
  lang: string;
}

/** 完全展示模式：行内显示具体刷新日期时刻、工作日绿/休息日黄周几标签与每秒走动的倒计时圆环 */
export const QuotaResetBadge: React.FC<QuotaResetBadgeProps> = React.memo(
  ({ window: win, resetAtMs, lang }) => {
    const target = new Date(resetAtMs);
    const now = new Date();
    const formatted = formatResetTimestamp(target, now, lang);
    const weekday = formatWeekday(target, lang);
    const day = target.getDay();
    const isWeekend = day === 0 || day === 6;

    return (
      <span className="inline-flex items-center gap-1 shrink-0 leading-none">
        <span className="font-mono text-[9px] leading-none font-semibold whitespace-nowrap text-slate-400 dark:text-[#8f8f99] cursor-default shrink-0">
          {formatted}
        </span>
        <span
          className={`inline-flex items-center justify-center font-mono text-[9px] leading-none font-bold tracking-[-0.2px] px-[3px] py-[1.5px] rounded-[4px] border cursor-default shrink-0 select-none ${
            isWeekend
              ? 'bg-amber-500/[0.12] text-amber-600 border-amber-500/[0.28] dark:bg-amber-500/[0.15] dark:text-amber-300'
              : 'bg-emerald-500/[0.12] text-emerald-600 border-emerald-500/25 dark:bg-emerald-500/[0.15] dark:text-emerald-300'
          }`}
        >
          {weekday}
        </span>
        <QuotaCountdownRing window={win} resetAtMs={resetAtMs} lang={lang} />
      </span>
    );
  }
);
