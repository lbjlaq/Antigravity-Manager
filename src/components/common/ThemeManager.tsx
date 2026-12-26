
import { useEffect } from 'react';
import { useConfigStore } from '../../stores/useConfigStore';
import { getCurrentWindow } from '@tauri-apps/api/window';
import {
    applyResolvedThemeToDocument,
    bindThemePreference,
    DARK_MEDIA_QUERY,
    isMiniThemeWindow,
    THEME_STORAGE_KEY,
    type ResolvedTheme,
} from '../../utils/theme';

import { isLinux } from '../../utils/env';

export default function ThemeManager() {
    const { config, loadConfig } = useConfigStore();

    // Load config on mount
    useEffect(() => {
        const init = async () => {
            await loadConfig();
            // Show window after a short delay to ensure React has painted (main window only)
            setTimeout(async () => {
                if (typeof window !== 'undefined' && (window as any).__TAURI_INTERNALS__) {
                    const win = getCurrentWindow();
                    if (win.label !== 'mini') {
                        await win.show();
                        await win.unminimize().catch(() => {});
                        await win.setFocus().catch(() => {});
                    }
                }
            }, 100);
        };
        init();
    }, [loadConfig]);

    // Apply theme when config changes
    useEffect(() => {
        if (!config) return;

        const hasTauri = typeof window !== 'undefined' && Boolean((window as any).__TAURI_INTERNALS__);
        let isMini = isMiniThemeWindow();
        if (!isMini && hasTauri) {
            try {
                isMini = getCurrentWindow().label === 'mini';
            } catch {
                isMini = false;
            }
        }

        const applyVisualTheme = (resolved: ResolvedTheme) => {
            const isDark = resolved === 'dark';

            // Set Tauri window background color
            // Skip on Linux due to crash with transparent windows + softbuffer
            // Skip for mini window to preserve native Tauri transparency
            try {
                if (!isLinux() && hasTauri && !isMini) {
                    const win = getCurrentWindow();
                    const bgColor = isDark ? '#1d232a' : '#FAFBFC';
                    // Don't await this, let it happen in background to avoid blocking React render
                    win.setBackgroundColor(bgColor).catch(e =>
                        console.error('Failed to set window background color:', e)
                    );
                }
            } catch (e) {
                console.error('Window background sync failed:', e);
            }

            applyResolvedThemeToDocument(resolved, isMini);
        };

        return bindThemePreference(config.theme, {
            savePreference: (preference) => {
                try {
                    localStorage.setItem(THEME_STORAGE_KEY, preference);
                } catch {
                    // Ignore localStorage errors
                }
            },
            syncNativeThemePreference: hasTauri
                ? async (preference) => {
                    const { invoke } = await import('@tauri-apps/api/core');
                    await invoke('set_window_theme', { theme: preference });
                }
                : undefined,
            getNativeResolvedTheme: hasTauri
                ? async () => {
                    const nativeTheme = await getCurrentWindow().theme();
                    return nativeTheme === 'dark' || nativeTheme === 'light' ? nativeTheme : null;
                }
                : undefined,
            subscribeNativeThemeChanged: hasTauri
                ? async (listener) => {
                    return await getCurrentWindow().onThemeChanged(({ payload }) => {
                        if (payload === 'dark' || payload === 'light') {
                            listener(payload);
                        }
                    });
                }
                : undefined,
            getSystemMediaQuery: () => (
                typeof window !== 'undefined' && typeof window.matchMedia === 'function'
                    ? window.matchMedia(DARK_MEDIA_QUERY)
                    : null
            ),
            applyVisualTheme,
        });
    }, [config?.theme]);

    return null; // This component handles side effects only
}
