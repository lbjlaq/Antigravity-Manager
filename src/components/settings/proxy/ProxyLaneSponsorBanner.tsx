import { useTranslation } from 'react-i18next';
import { Copy, ArrowUpRight } from 'lucide-react';
import { showToast } from '../../common/ToastContainer';
import proxyLaneMark from '../../../assets/sponsors/proxylane-mark.svg';

/**
 * Sponsor banner: ProxyLane, recommended proxy partner for the proxy pool.
 * Shown at the top of the proxy pool settings, where users add proxies and bind them to accounts.
 */
const PROMO_CODE = 'ANTIGRAVITY20';
const LINK_ZH = 'https://proxylane.dev/go/ag-app-zh';
const LINK_DEFAULT = 'https://proxylane.dev/go/ag-app';

const openExternalUrl = async (url: string) => {
    try {
        const { openUrl } = await import('@tauri-apps/plugin-opener');
        await openUrl(url);
    } catch {
        window.open(url, '_blank', 'noopener,noreferrer');
    }
};

export default function ProxyLaneSponsorBanner() {
    const { t, i18n } = useTranslation();
    const link = i18n.language?.toLowerCase().startsWith('zh') ? LINK_ZH : LINK_DEFAULT;

    const copyCode = async (e: React.MouseEvent) => {
        e.stopPropagation();
        try {
            await navigator.clipboard.writeText(PROMO_CODE);
            showToast(t('settings.proxy_pool.sponsor.copied', 'Promo code copied'), 'success');
        } catch {
            showToast(PROMO_CODE, 'info');
        }
    };

    return (
        <div
            role="link"
            tabIndex={0}
            onClick={() => openExternalUrl(link)}
            onKeyDown={e => { if (e.key === 'Enter') openExternalUrl(link); }}
            className="group relative overflow-hidden flex flex-wrap items-center gap-x-6 gap-y-3 px-6 py-4 rounded-2xl border border-gray-200 dark:border-gray-800 bg-white dark:bg-gray-900 cursor-pointer transition-colors hover:border-gray-300 dark:hover:border-gray-700"
        >
            {/* Graph-paper grid, as on the ProxyLane brand cards */}
            <div
                aria-hidden
                className="pointer-events-none absolute inset-0 dark:hidden"
                style={{ backgroundImage: 'linear-gradient(#f0f0f0 1px, transparent 1px), linear-gradient(90deg, #f0f0f0 1px, transparent 1px)', backgroundSize: '22px 22px' }}
            />
            <div
                aria-hidden
                className="pointer-events-none absolute inset-0 hidden dark:block"
                style={{ backgroundImage: 'linear-gradient(rgba(255,255,255,0.04) 1px, transparent 1px), linear-gradient(90deg, rgba(255,255,255,0.04) 1px, transparent 1px)', backgroundSize: '22px 22px' }}
            />

            {/* Logo */}
            <div className="relative flex items-center gap-2 pr-5 sm:border-r border-gray-200 dark:border-gray-700 text-[#1b1b1b] dark:text-white">
                <span
                    aria-hidden
                    className="block w-8 h-8 bg-current"
                    style={{ WebkitMaskImage: `url(${proxyLaneMark})`, maskImage: `url(${proxyLaneMark})`, WebkitMaskSize: 'contain', maskSize: 'contain', WebkitMaskRepeat: 'no-repeat', maskRepeat: 'no-repeat', WebkitMaskPosition: 'center', maskPosition: 'center' }}
                />
                <span className="text-xl font-bold tracking-tight">ProxyLane</span>
            </div>

            {/* Offer */}
            <div className="relative flex-1 min-w-[260px]">
                <div className="text-[11px] font-semibold uppercase tracking-widest text-gray-500 dark:text-gray-400">
                    {t('settings.proxy_pool.sponsor.badge', 'Recommended proxy partner')}
                </div>
                <div className="mt-1 text-[17px] font-bold text-[#1b1b1b] dark:text-white leading-snug">
                    {t('settings.proxy_pool.sponsor.title_pre', '')}
                    <span className="text-[#19a05f] dark:text-emerald-400">{t('settings.proxy_pool.sponsor.title_highlight', 'Static residential IPs')}</span>
                    {t('settings.proxy_pool.sponsor.title_post', ' for Antigravity accounts')}
                </div>
                <div className="mt-1 text-[13px] text-gray-500 dark:text-gray-400">
                    {t('settings.proxy_pool.sponsor.subtitle', 'One dedicated IP per account, HTTP / SOCKS5, unlimited traffic, from $4.90')}
                </div>
            </div>

            {/* Promo code */}
            <div className="relative flex items-center gap-2">
                <button
                    type="button"
                    onClick={copyCode}
                    title={t('settings.proxy_pool.sponsor.copy', 'Copy promo code')}
                    className="flex items-center gap-2.5 pl-4 pr-3.5 py-2.5 rounded-xl bg-[#1b1b1b] text-white dark:bg-white dark:text-[#1b1b1b] shadow-sm transition-transform active:scale-95"
                >
                    <span className="text-xs font-medium opacity-70">{t('settings.proxy_pool.sponsor.discount', '20% off')}</span>
                    <span className="text-[15px] font-black tracking-wide">{PROMO_CODE}</span>
                    <Copy size={13} className="opacity-60" />
                </button>
                <ArrowUpRight size={18} className="text-gray-400 group-hover:text-gray-900 dark:group-hover:text-white transition-colors" />
            </div>
        </div>
    );
}
