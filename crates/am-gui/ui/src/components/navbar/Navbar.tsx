import React from 'react';
import { isTauri } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { Minus, Square, Copy, X, Bell } from 'lucide-react';
import { NavLogo } from './NavLogo';
import { NavMenu, TabId } from './NavMenu';
import { NavActions } from './NavActions';
import { LangCode } from '../../i18n/constants';
import { UpdateSnapshot } from '../../api';

interface NavbarProps {
  currentTab: TabId;
  onTabChange: (tab: TabId) => void;
  theme: 'light' | 'dark';
  onThemeToggle: (e: React.MouseEvent<HTMLButtonElement>) => void;
  lang: string;
  onLanguageChange: (lang: LangCode) => void;
  updateState?: UpdateSnapshot | null;
  onUpdatePillClick?: () => void;
}

function WindowControls({ lang }: { lang: string }) {
  const [maximized, setMaximized] = React.useState(false);
  const win = React.useMemo(() => getCurrentWindow(), []);
  React.useEffect(() => {
    let active = true;
    const refresh = async () => {
      const value = await win.isMaximized();
      if (active) setMaximized(value);
    };
    const sync = () => refresh().catch(error => console.warn('Window state unavailable', error));
    const listener = win.onResized(sync).catch(error => {
      console.warn('Window resize listener unavailable', error);
    });
    void sync();
    return () => { active = false; void listener.then(unlisten => unlisten?.()); };
  }, [win]);
  const zh = lang.startsWith('zh');
  const controls = [
    { title: zh ? '最小化' : 'Minimize', icon: Minus, run: () => win.minimize() },
    { title: maximized ? (zh ? '还原' : 'Restore') : (zh ? '最大化' : 'Maximize'), icon: maximized ? Copy : Square, run: () => win.toggleMaximize() },
    { title: zh ? '关闭' : 'Close', icon: X, run: () => win.close() },
  ];
  return <div className="flex shrink-0 border-l border-current/10 pl-1">
    {controls.map(({ title, icon: Icon, run }) => <button key={Icon.displayName} type="button" aria-label={title} title={title}
      className="grid h-9 w-9 place-items-center rounded hover:bg-black/10 dark:hover:bg-white/10 last:hover:bg-red-600 last:hover:text-white"
      onClick={() => void run().catch(error => console.warn(title, error))}><Icon size={14} /></button>)}
  </div>;
}

export const Navbar: React.FC<NavbarProps> = ({
  currentTab,
  onTabChange,
  theme,
  onThemeToggle,
  lang,
  onLanguageChange,
  updateState,
  onUpdatePillClick,
}) => {
  const isMac =
    typeof navigator !== 'undefined' && /Mac/i.test(navigator.platform || navigator.userAgent);
  const windowsControls = isTauri() && /Windows/i.test(navigator.userAgent);

  return (
    <nav
      style={{ position: 'sticky', top: 0, zIndex: 50 }}
      className={`${isMac ? 'pt-7' : 'pt-2'} transition-colors duration-200 bg-[#F3F4F6] dark:bg-[#09090b] select-none`}
      data-tauri-drag-region
    >
      <div className={`w-full mx-auto px-4 relative ${windowsControls ? '' : 'max-w-[1400px]'}`} data-tauri-drag-region>
        <div className="flex items-center h-13 gap-3 justify-between" data-tauri-drag-region>
          {/* 左侧 Logo (弹性宽度，900px 窄窗下不挤压中间导航) */}
          <div className="flex-1 min-w-0 flex items-center" data-tauri-drag-region>
            <NavLogo />
          </div>

          {/* 中间 导航胶囊 */}
          <div className="shrink-0 flex justify-center" data-tauri-drag-region>
            <NavMenu currentTab={currentTab} onTabChange={onTabChange} lang={lang} />
          </div>

          {/* 右侧 语言与主题切换圆钮群 */}
          <div className="flex-1 min-w-fit flex items-center justify-end gap-2" data-tauri-drag-region>
            <button
              type="button"
              onClick={() => window.dispatchEvent(new CustomEvent('am-open-announcement'))}
              title={lang.startsWith('zh') ? '系统公告' : 'Announcements'}
              className="p-1.5 rounded-lg text-gray-500 hover:text-gray-800 hover:bg-gray-100 dark:text-zinc-400 dark:hover:text-zinc-100 dark:hover:bg-zinc-800/80 transition-colors cursor-pointer"
            >
              <Bell className="w-4 h-4" />
            </button>
            <NavActions
              theme={theme}
              onThemeToggle={onThemeToggle}
              lang={lang}
              onLanguageChange={onLanguageChange}
              updateState={updateState}
              onUpdatePillClick={onUpdatePillClick}
            />
            {windowsControls && <WindowControls lang={lang} />}
          </div>
        </div>
      </div>
    </nav>
  );
};
