import { useEffect, useState } from 'react';
import { ArrowRight, Puzzle, Server } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { useConfigStore } from '../../stores/useConfigStore';
import { showToast } from '../../components/common/ToastContainer';
import { useExternalApiStore } from './store';
import { useExternalApiT } from './i18n';

export function ModuleSettingsCard() {
  const { tExt } = useExternalApiT();
  const navigate = useNavigate();
  const appExternalEnabled = useConfigStore((state) =>
    Boolean(state.config?.proxy?.external_api?.enabled),
  );
  const loadConfig = useConfigStore((state) => state.loadConfig);
  const extEnabled = useExternalApiStore((state) => state.config.enabled);
  const extLoaded = useExternalApiStore((state) => state.loaded);
  const fetchConfig = useExternalApiStore((state) => state.fetchConfig);
  const setModuleEnabled = useExternalApiStore((state) => state.setModuleEnabled);
  const [toggling, setToggling] = useState(false);

  useEffect(() => {
    fetchConfig().catch(() => {});
  }, [fetchConfig]);

  const isEnabled = extLoaded ? extEnabled : appExternalEnabled;

  const handleToggle = async (next: boolean) => {
    setToggling(true);
    try {
      await setModuleEnabled(next);
      await loadConfig();
      showToast(
        next ? tExt('settings.toastLoaded') : tExt('settings.toastUnloaded'),
        'success',
      );
    } catch (err) {
      showToast(tExt('settings.toastToggleFailed', { err: String(err) }), 'error');
    } finally {
      setToggling(false);
    }
  };

  return (
    <div className="mt-6 pt-6 border-t border-gray-200 dark:border-base-300">
      <div className="flex items-center gap-2 mb-3">
        <Puzzle className="w-4 h-4 text-blue-500" />
        <h3 className="text-sm font-bold text-gray-900 dark:text-base-content">
          {tExt('settings.sectionTitle')}
        </h3>
      </div>

      <div className="p-4 rounded-xl border border-gray-200 dark:border-base-300 bg-gray-50/70 dark:bg-base-200/50 flex flex-col sm:flex-row sm:items-center justify-between gap-4">
        <div className="space-y-1">
          <div className="flex items-center gap-2">
            <Server className="w-4 h-4 text-emerald-500" />
            <span className="font-semibold text-sm text-gray-900 dark:text-base-content">
              {tExt('settings.cardTitle')}
            </span>
            <span
              className={`text-[10px] px-2 py-0.5 rounded-full font-bold ${
                isEnabled
                  ? 'bg-emerald-100 text-emerald-700 dark:bg-emerald-950/50 dark:text-emerald-300'
                  : 'bg-gray-200 text-gray-600 dark:bg-base-300 dark:text-gray-400'
              }`}
            >
              {isEnabled ? tExt('settings.statusLoaded') : tExt('settings.statusDisabled')}
            </span>
          </div>
          <p className="text-xs text-gray-500 dark:text-gray-400">
            {tExt('settings.cardDesc')}
          </p>
        </div>

        <div className="flex items-center gap-3 shrink-0">
          {isEnabled && (
            <button
              type="button"
              onClick={() => navigate('/external-apis')}
              className="px-3 py-1.5 rounded-lg text-xs font-semibold bg-blue-50 hover:bg-blue-100 dark:bg-blue-950/40 dark:hover:bg-blue-900/50 text-blue-600 dark:text-blue-300 border border-blue-200/60 dark:border-blue-800/50 inline-flex items-center gap-1"
            >
              {tExt('settings.openManager')}
              <ArrowRight className="w-3.5 h-3.5" />
            </button>
          )}
          <input
            type="checkbox"
            disabled={toggling}
            checked={isEnabled}
            onChange={(e) => handleToggle(e.target.checked)}
            className="toggle toggle-primary"
            aria-label={tExt('settings.toggleAria')}
          />
        </div>
      </div>
    </div>
  );
}
