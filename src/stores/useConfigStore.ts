import { create } from 'zustand';
import { AppConfig } from '../types/config';
import * as configService from '../services/configService';
import i18n from '../i18n';
import { ConfigCoordinator } from '../services/configCoordinator';

// 规范化语言编码 (兼容方言与区域代码别名)
export function normalizeLanguageCode(code: string): string {
    if (!code) return 'en';
    if (code === 'zh-CN' || code === 'zh-Hans') return 'zh';
    if (code.startsWith('zh-TW') || code.startsWith('zh-HK') || code.startsWith('zh-Hant')) return 'zh-TW';
    if (code === 'ms' || code.startsWith('ms-')) return 'my';

    // 泛化支持如 en-US -> en, ja-JP -> ja, pt-BR -> pt 等常见 BCP 47 代码
    const primary = code.split(/[-_]/)[0].toLowerCase();
    const supported = ['en', 'zh', 'ja', 'tr', 'vi', 'pt', 'ko', 'ru', 'ar', 'es', 'my'];
    if (supported.includes(primary)) return primary;
    return code;
}

const coordinator = new ConfigCoordinator(
    {
        load: configService.loadConfig,
        save: async config => {
            const saved = await configService.saveConfig(config);
            const { isTauri } = await import('../utils/env');
            if (isTauri()) {
                const { invoke } = await import('@tauri-apps/api/core');
                await invoke('set_window_theme', { theme: saved.theme }).catch(() => {});
            }
            return saved;
        },
    },
    config => useConfigStore.setState({ config }),
);

interface ConfigState {
    config: AppConfig | null;
    loading: boolean;
    error: string | null;

    // Actions
    loadConfig: () => Promise<void>;
    saveConfig: (config: AppConfig, silent?: boolean) => Promise<void>;
    setConfigLocal: (config: AppConfig) => void;
    syncConfigLocal: (update: (cfg: AppConfig) => AppConfig) => void;
    updateConfig: (update: (config: AppConfig) => AppConfig) => Promise<void>;
    mutateConfig: (action: (current: AppConfig) => Promise<unknown>) => Promise<void>;
    updateTheme: (theme: string) => Promise<void>;
    updateLanguage: (language: string) => Promise<void>;
    toggleShowAllQuotas: () => void;
    showAllQuotas: boolean;
    toggleMenuItem: (path: string) => Promise<void>;
    isMenuItemHidden: (path: string) => boolean;
}

export const useConfigStore = create<ConfigState>((set, get) => ({
    config: null,
    loading: false,
    error: null,
    showAllQuotas: localStorage.getItem('antigravity_show_all_quotas') === 'true',

    loadConfig: async () => {
        set({ loading: true, error: null });
        try {
            await coordinator.load();
        } catch (error) {
            set({ error: String(error) });
        } finally {
            set({ loading: false });
        }
    },

    saveConfig: async (config: AppConfig, silent = false) => {
        set({ loading: !silent, error: null });
        try {
            await coordinator.save(config);
        } catch (error) {
            set({ error: String(error) });
            throw error;
        } finally {
            set({ loading: false });
        }
    },

    // Dedicated endpoints advance the server revision. Reload through the same queue
    // instead of blessing a locally patched snapshot with an obsolete revision.
    setConfigLocal: () => {
        void get().loadConfig();
    },
    syncConfigLocal: () => {
        void get().loadConfig();
    },

    updateConfig: async update => {
        set({ error: null });
        try {
            await coordinator.update(update);
        } catch (error) {
            set({ error: String(error) });
            throw error;
        }
    },

    mutateConfig: async action => {
        set({ error: null });
        try {
            await coordinator.mutate(action);
        } catch (error) {
            set({ error: String(error) });
            throw error;
        }
    },

    updateTheme: async (theme: string) => {
        const current = get().config;
        if (!current || current.theme === theme) return;

        localStorage.setItem('app-theme-preference', theme);
        const latest = get().config || current;
        const newConfig = { ...latest, theme };
        await get().saveConfig(newConfig, true);

        const { isTauri } = await import('../utils/env');
        if (isTauri()) {
            const { emit } = await import('@tauri-apps/api/event');
            await emit('app://theme-changed', { theme }).catch(() => {});
        }
    },

    updateLanguage: async (language: string) => {
        const current = get().config;
        if (!current) return;

        const normalized = normalizeLanguageCode(language);
        if (current.language === normalized && i18n.language === normalized) return;

        // 1. 同步切换物理布局方向
        document.documentElement.dir = normalized === 'ar' ? 'rtl' : 'ltr';

        // 2. 同步立即乐观更新 store 内存态并挂载异步落盘任务
        const latest = get().config || current;
        const newConfig = { ...latest, language: normalized };
        const savePromise = get().saveConfig(newConfig, true);

        // 3. 切换 i18n 并等待落盘完成
        await i18n.changeLanguage(normalized);
        await savePromise;

        const { isTauri } = await import('../utils/env');
        if (isTauri()) {
            const { emit } = await import('@tauri-apps/api/event');
            await emit('app://language-changed', { language: normalized }).catch(() => {});
        }
    },

    toggleShowAllQuotas: () => {
        const current = get().showAllQuotas;
        const next = !current;
        localStorage.setItem('antigravity_show_all_quotas', String(next));
        set({ showAllQuotas: next });
    },

    toggleMenuItem: async (path: string) => {
        const { config } = get();
        if (!config) return;

        const hiddenItems = config.hidden_menu_items || [];
        const isHidden = hiddenItems.includes(path);

        const newHiddenItems = isHidden
            ? hiddenItems.filter(item => item !== path)
            : [...hiddenItems, path];

        const newConfig = { ...config, hidden_menu_items: newHiddenItems };
        await get().saveConfig(newConfig, true);
    },

    isMenuItemHidden: (path: string) => {
        const { config } = get();
        if (!config) return false;
        return (config.hidden_menu_items || []).includes(path);
    },
}));
