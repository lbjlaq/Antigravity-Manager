import { Sun, Moon, LogOut, Minimize2 } from 'lucide-react';
import { useTranslation } from 'react-i18next';
import { LanguageDropdown, MoreDropdown } from './NavDropdowns';
import { LANGUAGES } from './constants';
import { isTauri } from '../../utils/env';
import { invoke } from '@tauri-apps/api/core';
import { useViewStore } from '../../stores/useViewStore';

interface NavSettingsProps {
    theme: 'light' | 'dark';
    currentLanguage: string;
    onThemeToggle: (event: React.MouseEvent<HTMLButtonElement>) => void;
    onLanguageChange: (langCode: string) => void;
}

/**
 * 设置按钮组件 - 独立处理响应式
 *
 * 响应式策略:
 * - ≥ 768px (md): 独立按钮(主题 + 语言)
 * - < 768px: 更多下拉菜单
 */
export function NavSettings({
    theme,
    currentLanguage,
    onThemeToggle,
    onLanguageChange
}: NavSettingsProps) {
    const { t } = useTranslation();
    const { setMiniView } = useViewStore();

    const handleLogout = () => {
        sessionStorage.removeItem('abv_admin_api_key');
        localStorage.removeItem('abv_admin_api_key');
        window.location.reload();
    };

    return (
        <>
            {/* 独立按钮 (≥ 480px) */}
            <div className="hidden min-[480px]:flex items-center gap-2">
                {/* 迷你视图切换按钮 */}
                <button
                    type="button"
                    onClick={() => {
                        if (isTauri()) {
                            invoke('show_mini_view').catch(() => {});
                        } else {
                            setMiniView(true);
                        }
                    }}
                    className="w-10 h-10 rounded-full bg-gray-100 dark:bg-base-200 hover:bg-gray-200 dark:hover:bg-base-100 flex items-center justify-center transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
                    title={t('nav.mini_view', 'Mini View')}
                    aria-label={t('nav.mini_view', 'Mini View')}
                >
                    <Minimize2 className="w-5 h-5 text-gray-700 dark:text-gray-300" aria-hidden="true" />
                </button>

                {/* 主题切换按钮 */}
                <button
                    type="button"
                    onClick={onThemeToggle}
                    className="w-10 h-10 rounded-full bg-gray-100 dark:bg-base-200 hover:bg-gray-200 dark:hover:bg-base-100 flex items-center justify-center transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 group"
                    title={theme === 'light' ? t('nav.theme_to_dark') : t('nav.theme_to_light')}
                    aria-label={theme === 'light' ? t('nav.theme_to_dark') : t('nav.theme_to_light')}
                >
                    <span className="relative w-[18px] h-[18px] flex items-center justify-center" aria-hidden="true">
                        <Sun
                            className={`absolute inset-0 w-[18px] h-[18px] text-amber-500 transition-all duration-300 ease-out motion-reduce:transition-none ${
                                theme === 'light'
                                    ? 'opacity-0 -rotate-90 scale-50 pointer-events-none'
                                    : 'opacity-100 rotate-0 scale-100 group-hover:rotate-12'
                            }`}
                        />
                        <Moon
                            className={`absolute inset-0 w-[18px] h-[18px] text-gray-700 dark:text-gray-300 transition-all duration-300 ease-out motion-reduce:transition-none ${
                                theme === 'light'
                                    ? 'opacity-100 rotate-0 scale-100 group-hover:-rotate-12'
                                    : 'opacity-0 rotate-90 scale-50 pointer-events-none'
                            }`}
                        />
                    </span>
                </button>

                {/* 语言切换下拉菜单 */}
                <LanguageDropdown
                    currentLanguage={currentLanguage}
                    languages={LANGUAGES}
                    onLanguageChange={onLanguageChange}
                />

                {/* 登出按钮 - 仅 Web 模式显示 */}
                {!isTauri() && (
                    <button
                        type="button"
                        onClick={handleLogout}
                        className="w-10 h-10 rounded-full bg-red-50 dark:bg-red-900/20 hover:bg-red-100 dark:hover:bg-red-900/40 flex items-center justify-center transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-red-500"
                        title={t('nav.logout', '登出')}
                        aria-label={t('nav.logout', '登出')}
                    >
                        <LogOut className="w-5 h-5 text-red-600 dark:text-red-400" aria-hidden="true" />
                    </button>
                )}
            </div>

            {/* 更多菜单 (< 480px) */}
            <div className="min-[480px]:hidden">
                <MoreDropdown
                    theme={theme}
                    currentLanguage={currentLanguage}
                    languages={LANGUAGES}
                    onThemeToggle={onThemeToggle}
                    onLanguageChange={onLanguageChange}
                />
            </div>
        </>
    );
}
