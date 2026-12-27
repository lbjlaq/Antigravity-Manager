import { isTauri } from './env';

export type ThemePreference = 'light' | 'dark' | 'system';
export type ResolvedTheme = 'light' | 'dark';

export const THEME_STORAGE_KEY = 'app-theme-preference';
export const RESOLVED_THEME_CHANGE_EVENT = 'app-resolved-theme-change';
export const DARK_MEDIA_QUERY = '(prefers-color-scheme: dark)';

export interface MediaQueryLike {
    readonly matches: boolean;
    addEventListener(type: 'change', listener: (event: { matches: boolean }) => void): void;
    removeEventListener(type: 'change', listener: (event: { matches: boolean }) => void): void;
}

export interface ThemeSyncAdapter {
    savePreference?: (preference: ThemePreference) => void;
    syncNativeThemePreference?: (preference: ThemePreference) => Promise<void>;
    getNativeResolvedTheme?: () => Promise<ResolvedTheme | null>;
    subscribeNativeThemeChanged?: (listener: (theme: ResolvedTheme) => void) => Promise<() => void>;
    getSystemMediaQuery?: () => MediaQueryLike | null;
    applyVisualTheme: (resolved: ResolvedTheme) => void;
}

export function normalizeThemePreference(theme?: string | null): ThemePreference {
    const normalized = theme?.trim().toLowerCase();
    if (normalized === 'dark' || normalized === 'light' || normalized === 'system') {
        return normalized;
    }
    return 'system';
}

export function resolveTheme(preference: ThemePreference, systemPrefersDark: boolean): ResolvedTheme {
    if (preference === 'dark') return 'dark';
    if (preference === 'light') return 'light';
    return systemPrefersDark ? 'dark' : 'light';
}

export function getSystemPrefersDark(): boolean {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
        return false;
    }
    return window.matchMedia(DARK_MEDIA_QUERY).matches;
}

export function isMiniThemeWindow(): boolean {
    if (typeof window === 'undefined') return false;
    if (window.location.search.includes('mini')) return true;
    return (window as any).__TAURI_INTERNALS__?.metadata?.currentWindow?.label === 'mini';
}

export function getCurrentResolvedTheme(preference?: string | null): ResolvedTheme {
    const normalized = normalizeThemePreference(preference);
    if (normalized !== 'system') {
        return normalized;
    }
    if (typeof document !== 'undefined') {
        const attr = document.documentElement.getAttribute('data-theme');
        if (attr === 'dark' || attr === 'light') {
            return attr;
        }
        if (document.documentElement.classList.contains('dark')) {
            return 'dark';
        }
    }
    return resolveTheme('system', getSystemPrefersDark());
}

export function getNextToggleTheme(
    preference: string | null | undefined,
    systemPrefersDark: boolean,
): ResolvedTheme {
    const current = resolveTheme(normalizeThemePreference(preference), systemPrefersDark);
    return current === 'dark' ? 'light' : 'dark';
}

export function applyResolvedThemeToDocument(
    resolved: ResolvedTheme,
    isMini = isMiniThemeWindow(),
): void {
    if (typeof document === 'undefined') return;

    const root = document.documentElement;
    const isDark = resolved === 'dark';

    // Set DaisyUI theme
    root.setAttribute('data-theme', resolved);

    // Set inline style for immediate visual feedback
    if (isMini) {
        root.style.setProperty('background-color', 'transparent', 'important');
        root.style.setProperty('background', 'transparent', 'important');
        if (document.body) {
            document.body.style.setProperty('background-color', 'transparent', 'important');
            document.body.style.setProperty('background', 'transparent', 'important');
            document.body.classList.add('mini-window');
        }
        root.classList.add('mini-window');
    } else {
        root.style.backgroundColor = isDark ? '#1d232a' : '#FAFBFC';
    }

    // Set Tailwind dark mode class
    root.classList.toggle('dark', isDark);

    if (typeof window !== 'undefined' && typeof window.dispatchEvent === 'function') {
        window.dispatchEvent(new CustomEvent<ResolvedTheme>(RESOLVED_THEME_CHANGE_EVENT, { detail: resolved }));
    }
}

export async function resolveEffectiveTheme(rawPreference?: string | null): Promise<ResolvedTheme> {
    const preference = normalizeThemePreference(rawPreference);
    if (preference !== 'system') {
        return preference;
    }
    if (isTauri()) {
        try {
            const { getCurrentWindow } = await import('@tauri-apps/api/window');
            const nativeTheme = await getCurrentWindow().theme();
            if (nativeTheme === 'dark' || nativeTheme === 'light') {
                return nativeTheme;
            }
        } catch {
            // Fall back to prefers-color-scheme media query
        }
    }
    return resolveTheme('system', getSystemPrefersDark());
}

/**
 * Synchronizes a user's theme preference with both the native window/app appearance
 * and the webview DOM.
 *
 * Non-negotiable invariant (Fixes #4427):
 * `syncNativeThemePreference` MUST ALWAYS receive the configured preference
 * (`'system' | 'light' | 'dark'`), NEVER a resolved `'light' | 'dark'` value while
 * in `'system'` mode. On macOS (`tao`), passing `Some(Theme::Light | Theme::Dark)`
 * overrides `[NSApplication sharedApplication].appearance` process-wide and detaches
 * all NSWindow / WKWebView instances from OS appearance changes permanently.
 */
export function bindThemePreference(
    rawPreference: string | null | undefined,
    adapter: ThemeSyncAdapter,
): () => void {
    const preference = normalizeThemePreference(rawPreference);
    adapter.savePreference?.(preference);

    let cancelled = false;
    const cleanups: Array<() => void> = [];
    const registerCleanup = (fn: () => void) => {
        if (cancelled) {
            try {
                fn();
            } catch {
                // Ignore late cleanup errors
            }
            return;
        }
        cleanups.push(fn);
    };

    if (preference !== 'system') {
        adapter.applyVisualTheme(preference);
        void adapter.syncNativeThemePreference?.(preference).catch(() => {});
        return () => {
            cancelled = true;
            for (const cleanup of cleanups) {
                try {
                    cleanup();
                } catch {
                    // Ignore cleanup errors
                }
            }
        };
    }

    const mediaQuery = adapter.getSystemMediaQuery?.() ?? null;
    if (mediaQuery) {
        const handleMediaChange = (event: { matches: boolean }) => {
            if (cancelled) return;
            adapter.applyVisualTheme(event.matches ? 'dark' : 'light');
        };
        mediaQuery.addEventListener('change', handleMediaChange);
        registerCleanup(() => mediaQuery.removeEventListener('change', handleMediaChange));
    }

    if (adapter.subscribeNativeThemeChanged) {
        void adapter
            .subscribeNativeThemeChanged((theme) => {
                if (cancelled) return;
                adapter.applyVisualTheme(theme);
            })
            .then((unlisten) => registerCleanup(unlisten))
            .catch(() => {});
    }

    const resolveAndApplySystemTheme = async () => {
        // Reset native appearance to system default BEFORE reading the effective
        // theme so switching back from a fixed 'dark'/'light' theme never reads
        // the previously locked NSApplication appearance.
        if (adapter.syncNativeThemePreference) {
            await adapter.syncNativeThemePreference('system').catch(() => {});
            if (cancelled) return;
        }

        const nativeTheme = adapter.getNativeResolvedTheme
            ? await adapter.getNativeResolvedTheme().catch(() => null)
            : null;
        if (cancelled) return;

        if (nativeTheme === 'dark' || nativeTheme === 'light') {
            adapter.applyVisualTheme(nativeTheme);
            return;
        }

        adapter.applyVisualTheme(mediaQuery?.matches ? 'dark' : 'light');
    };

    if (!adapter.syncNativeThemePreference && !adapter.getNativeResolvedTheme) {
        adapter.applyVisualTheme(mediaQuery?.matches ? 'dark' : 'light');
    } else {
        void resolveAndApplySystemTheme();
    }

    return () => {
        cancelled = true;
        for (const cleanup of cleanups) {
            try {
                cleanup();
            } catch {
                // Ignore cleanup errors
            }
        }
    };
}
