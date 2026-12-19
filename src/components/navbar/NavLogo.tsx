import { Link } from 'react-router-dom';
import { useTranslation } from 'react-i18next';
import LogoIcon from '../../../src-tauri/icons/icon.png';

export function NavLogo() {
    const { t } = useTranslation();

    return (
        <Link
            to="/"
            draggable="false"
            aria-label={t('common.app_name', 'Antigravity Tools')}
            className="flex w-full min-w-0 items-center gap-2 text-[17px] tracking-tight font-semibold text-gray-900 dark:text-base-content rounded-lg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
        >
            <div className="relative flex items-center justify-center shrink-0">
                <img
                    src={LogoIcon}
                    alt=""
                    aria-hidden="true"
                    className="w-8 h-8 cursor-pointer active:scale-95 transition-transform relative z-10"
                    draggable="false"
                />
            </div>

            {/* 父容器宽度 < 172px 隐藏文字，保留 Logo 图标 */}
            <span className="hidden @[172px]/logo:inline text-nowrap">{t('common.app_name', 'Antigravity Tools')}</span>
        </Link>
    );
}
