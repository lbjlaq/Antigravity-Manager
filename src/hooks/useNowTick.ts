import { useEffect, useState } from 'react';

const DEFAULT_TICK_MS = 30_000;

type TickListener = (now: number) => void;

let sharedNow = Date.now();
let sharedTimer: ReturnType<typeof setInterval> | null = null;
let activeIntervalMs: number | null = null;
let listenersBound = false;
const subscriberIntervals = new Map<TickListener, number>();

function notifyListeners() {
    sharedNow = Date.now();
    subscriberIntervals.forEach((_interval, listener) => listener(sharedNow));
}

function handleVisibilityChange() {
    if (typeof document !== 'undefined' && !document.hidden) {
        notifyListeners();
    }
}

function handleWindowFocus() {
    notifyListeners();
}

function computeEffectiveIntervalMs(): number {
    let minInterval = DEFAULT_TICK_MS;
    let first = true;
    subscriberIntervals.forEach((ms) => {
        const safeMs = Number.isFinite(ms) && ms > 0 ? ms : DEFAULT_TICK_MS;
        if (first || safeMs < minInterval) {
            minInterval = safeMs;
            first = false;
        }
    });
    return minInterval;
}

function bindGlobalResyncListeners() {
    if (listenersBound) return;
    listenersBound = true;
    if (typeof document !== 'undefined') {
        document.addEventListener('visibilitychange', handleVisibilityChange);
    }
    if (typeof window !== 'undefined') {
        window.addEventListener('focus', handleWindowFocus);
    }
}

function unbindGlobalResyncListeners() {
    if (!listenersBound) return;
    listenersBound = false;
    if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', handleVisibilityChange);
    }
    if (typeof window !== 'undefined') {
        window.removeEventListener('focus', handleWindowFocus);
    }
}

function syncSharedClock() {
    if (subscriberIntervals.size === 0) {
        if (sharedTimer !== null) {
            clearInterval(sharedTimer);
            sharedTimer = null;
            activeIntervalMs = null;
        }
        unbindGlobalResyncListeners();
        return;
    }

    const desiredIntervalMs = computeEffectiveIntervalMs();
    bindGlobalResyncListeners();

    if (sharedTimer !== null && activeIntervalMs === desiredIntervalMs) {
        return;
    }

    if (sharedTimer !== null) {
        clearInterval(sharedTimer);
    }
    sharedNow = Date.now();
    activeIntervalMs = desiredIntervalMs;
    sharedTimer = setInterval(() => {
        if (typeof document !== 'undefined' && document.hidden) {
            return;
        }
        notifyListeners();
    }, desiredIntervalMs);
}

/**
 * Shared local clock hook for live quota reset countdowns (Issue #4356).
 * Uses a single module-level interval across all mounted subscribers,
 * pauses ticks while the page is hidden, and immediately resyncs on
 * visibility return or window focus (critical for desktop/MiniView panes).
 * When `enabled` is false the hook detaches from the shared clock so closed
 * dialogs do not keep the timer or global listeners alive.
 */
export function useNowTick(intervalMs: number = DEFAULT_TICK_MS, enabled: boolean = true): number {
    const [now, setNow] = useState<number>(() => Date.now());

    useEffect(() => {
        if (!enabled) return;
        subscriberIntervals.set(setNow, intervalMs);
        syncSharedClock();
        sharedNow = Date.now();
        setNow(sharedNow);

        return () => {
            subscriberIntervals.delete(setNow);
            syncSharedClock();
        };
    }, [enabled, intervalMs]);

    return now;
}
