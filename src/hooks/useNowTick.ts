import { useEffect, useState } from 'react';

const DEFAULT_TICK_MS = 30_000;

let sharedNow = Date.now();
let sharedTimer: ReturnType<typeof setInterval> | null = null;
const listeners = new Set<(now: number) => void>();

function notifyListeners() {
    sharedNow = Date.now();
    listeners.forEach((listener) => listener(sharedNow));
}

function handleVisibilityChange() {
    if (typeof document !== 'undefined' && !document.hidden) {
        notifyListeners();
    }
}

function startSharedClock(intervalMs: number) {
    if (sharedTimer !== null) return;
    sharedNow = Date.now();
    sharedTimer = setInterval(() => {
        if (typeof document !== 'undefined' && document.hidden) {
            return;
        }
        notifyListeners();
    }, intervalMs);

    if (typeof document !== 'undefined') {
        document.addEventListener('visibilitychange', handleVisibilityChange);
    }
}

function stopSharedClockIfIdle() {
    if (listeners.size > 0 || sharedTimer === null) return;
    clearInterval(sharedTimer);
    sharedTimer = null;
    if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', handleVisibilityChange);
    }
}

/**
 * Shared local clock hook for live quota reset countdowns (Issue #4356).
 * Uses a single module-level interval across all mounted subscribers and
 * pauses ticks while the page is hidden, immediately resyncing on return.
 */
export function useNowTick(intervalMs: number = DEFAULT_TICK_MS): number {
    const [now, setNow] = useState<number>(() => Date.now());

    useEffect(() => {
        listeners.add(setNow);
        startSharedClock(intervalMs);
        setNow(sharedNow);

        return () => {
            listeners.delete(setNow);
            stopSharedClockIfIdle();
        };
    }, [intervalMs]);

    return now;
}
