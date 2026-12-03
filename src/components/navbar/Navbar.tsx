import { LayoutDashboard, Users, KeySquare, Network, Activity, BarChart3, Settings, Lock, KeyRound } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { useConfigStore } from '../../stores/useConfigStore';
import { isTauri, isLinux } from '../../utils/env';
import { runInkBleedThemeTransition } from '../../utils/inkBleedTransition';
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

    // 主题切换逻辑(带 Ink-Bleed View Transition 动画)
    const toggleTheme = async (event: React.MouseEvent<HTMLButtonElement>) => {
        if (!config) return;

        const newTheme = config.theme === 'light' ? 'dark' : 'light';
        const applyThemeChange = async () => {
            const root = document.documentElement;
            const isDark = newTheme === 'dark';
            root.setAttribute('data-theme', newTheme);
            root.classList.toggle('dark', isDark);
            root.style.backgroundColor = isDark ? '#1d232a' : '#FAFBFC';
            await updateTheme(newTheme);
        };

        // Skip View Transition on Linux (may cause WebKitGTK crash)
        if (isLinux()) {
            await applyThemeChange();
            return;
        }

        await runInkBleedThemeTransition(applyThemeChange, {
            x: event.clientX,
            y: event.clientY,
        });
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
            {/* 窗口拖拽区域 - Tauri 专用 */}
            {isTauri() && (
                <div
                    className="absolute top-9 left-0 right-0 h-16"
                    style={{ zIndex: 5, backgroundColor: 'rgba(0,0,0,0.001)' }}
                    data-tauri-drag-region
                />
            )}

            <div className="max-w-7xl mx-auto px-8 relative" style={{ zIndex: 10 }}>
                {/* Flexbox 布局 - 子组件自己处理响应式 */}
                <div className="flex items-center h-16 gap-4">
                    {/* Logo - 使用父容器宽度做响应式 */}
                    <div className="@container/logo basis-[200px] shrink min-w-0">
                        <NavLogo />
                    </div>

                    {/* 导航菜单 - 自己处理响应式 */}
                    <div className="flex-1 flex justify-center">
                        <NavMenu navItems={navItems} />
                    </div>

                    {/* 设置按钮 - 自己处理响应式 */}
                    <NavSettings
                        theme={(config?.theme as 'light' | 'dark') || 'light'}
                        currentLanguage={config?.language || 'en'}
                        onThemeToggle={toggleTheme}
                        onLanguageChange={handleLanguageChange}
                    />
                </div>
            </div>
        </header>
    );
}

export default Navbar;
