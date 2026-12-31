import { useEffect, useState } from 'react';
import { Announcements } from './Announcements';
import { LayoutDashboard, Users, KeySquare, Network, Activity, BarChart3, Settings, Lock, KeyRound } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useConfigStore } from '../../stores/useConfigStore';
import { isTauri } from '../../utils/env';
import {
    getCurrentResolvedTheme,
    RESOLVED_THEME_CHANGE_EVENT,
    type ResolvedTheme,
} from '../../utils/theme';
import { NavLogo } from './NavLogo';
import { NavMenu } from './NavMenu';
import { NavSettings } from './NavSettings';
import type { NavItem } from './constants';

/**
 * Navbar 主组件
 * 
 * 职责: 只负责布局 and 状态管理,不处理响应式细节
 * 响应式逻辑由各个子组件独立处理
 */
function Navbar() {
    const { t } = useTranslation();
    const { config, updateLanguage, updateTheme } = useConfigStore();
    const [resolvedTheme, setResolvedTheme] = useState<ResolvedTheme>(() =>
        getCurrentResolvedTheme(config?.theme)
    );

    useEffect(() => {
        setResolvedTheme(getCurrentResolvedTheme(config?.theme));
    }, [config?.theme]);

    useEffect(() => {
        const handleResolvedThemeChange = (event: Event) => {
            const detail = (event as CustomEvent<ResolvedTheme>).detail;
            if (detail === 'light' || detail === 'dark') {
                setResolvedTheme(detail);
            }
        };
        window.addEventListener(RESOLVED_THEME_CHANGE_EVENT, handleResolvedThemeChange);
        return () => {
            window.removeEventListener(RESOLVED_THEME_CHANGE_EVENT, handleResolvedThemeChange);
        };
    }, []);

    // 创建导航项(包含翻译后的标签)
    const navItems: NavItem[] = [
        { path: '/', label: t('nav.dashboard'), icon: LayoutDashboard, priority: 'high' },
        { path: '/accounts', label: t('nav.accounts'), icon: Users, priority: 'high' },
        { path: '/api-proxy', label: t('nav.proxy'), icon: Network, priority: 'high' },
        { path: '/apikey-fun', label: t('nav.apikey_fun', '中转站'), icon: KeyRound, priority: 'high' },
        { path: '/monitor', label: t('nav.call_records'), icon: Activity, priority: 'medium' },
        { path: '/token-stats', label: t('nav.token_stats', 'Token 统计'), icon: BarChart3, priority: 'low' },
        { path: '/user-token', label: t('nav.user_token', 'User Tokens'), icon: KeySquare, priority: 'low' },
        { path: '/security', label: t('nav.security'), icon: Lock, priority: 'low' },
        { path: '/settings', label: t('nav.settings'), icon: Settings, priority: 'high' },
    ];

    // 主题切换逻辑(带 View Transition 动画)
    const toggleTheme = async () => {
        if (!config) return;

        const newTheme: ResolvedTheme = resolvedTheme === 'light' ? 'dark' : 'light';

        const root = document.documentElement;
        root.classList.add('theme-switching');
        root.classList.toggle('dark', newTheme === 'dark');
        root.setAttribute('data-theme', newTheme);
        setResolvedTheme(newTheme);
        try {
            await updateTheme(newTheme);
        } finally {
            requestAnimationFrame(() => {
                root.classList.remove('theme-switching');
            });
        }
    };

    // 语言切换逻辑 (即时乐观更新 + 串行尾随持久化)
    const handleLanguageChange = (langCode: string) => {
        updateLanguage(langCode).catch(err => {
            console.error('Failed to update language:', err);
        });
    };

    return (
        <header
            style={{ position: 'sticky', top: 0, zIndex: 50 }}
            className="pt-9 transition-all duration-200 bg-[#FAFBFC] dark:bg-base-300"
        >
            {/* 窗口拖拽区域 - 覆盖 header 全区（含顶部 36px Overlay 标题栏与导航栏背景）
                Invariant: 留在 <header> (z-50) 内部以确保始终位于弹窗/Toast (z-100+) 之下，
                并仅通过 Tauri 原生 data-tauri-drag-region 触发（左键拖拽 + 双击最大化），避免重复调用 startDragging()。 */}
            {isTauri() && (
                <div
                    className="absolute inset-0"
                    style={{
                        zIndex: 5,
                        backgroundColor: 'rgba(0,0,0,0.001)',
                        cursor: 'default',
                        userSelect: 'none',
                        WebkitUserSelect: 'none'
                    }}
                    data-tauri-drag-region
                />
            )}

            <div
                className="max-w-7xl mx-auto px-4 sm:px-6 relative"
                style={{ zIndex: 10 }}
                data-tauri-drag-region
            >
                {/* Flexbox 布局 - 子组件自己处理响应式 */}
                <div className="flex items-center h-16 gap-2" data-tauri-drag-region>
                    {/* Logo - 使用父容器宽度做响应式 */}
                    <div className="@container/logo basis-[184px] shrink min-w-8 overflow-hidden">
                        <NavLogo />
                    </div>

                    {/* 导航菜单 - 自己处理响应式 */}
                    <div className="flex-1 min-w-0 flex justify-center" data-tauri-drag-region>
                        <NavMenu navItems={navItems} />
                    </div>

                    {/* 设置按钮 - 自己处理响应式 */}
                    <div className="flex items-center gap-2 shrink-0">
                        <Announcements />
                        <NavSettings
                            theme={resolvedTheme}
                            currentLanguage={config?.language || 'en'}
                            onThemeToggle={toggleTheme}
                            onLanguageChange={handleLanguageChange}
                        />
                    </div>
                </div>
            </div>
        </header>
    );
}

export default Navbar;
