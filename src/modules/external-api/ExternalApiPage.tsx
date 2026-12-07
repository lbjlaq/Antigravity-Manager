import { useEffect, useMemo, useRef, useState } from 'react';
import { motion } from 'framer-motion';
import {
  ArrowDown,
  ArrowUp,
  BookOpen,
  Download,
  GitBranch,
  LayoutGrid,
  List,
  Merge,
  Plus,
  RefreshCw,
  Search,
  Server,
  Sliders,
  Split,
  ToggleLeft,
  ToggleRight,
  Trash2,
  Upload,
} from 'lucide-react';
import { useConfigStore } from '../../stores/useConfigStore';
import { showToast } from '../../components/common/ToastContainer';
import ModalDialog from '../../components/common/ModalDialog';
import SelectionCheckbox from '../../components/accounts/SelectionCheckbox';
import { cn } from '../../utils/cn';
import { isTauri } from '../../utils/env';
import { request as invoke } from '../../utils/request';
import { useExternalApiStore } from './store';
import {
  canMergeSameEndpointProviders,
  createApiKeyItem,
  createEmptyProvider,
  ExternalProtocol,
  ExternalProvider,
  mergeSameEndpointProviders,
  splitProviderByKeys,
} from './types';
import { ProviderCard } from './ProviderCard';
import { ProviderEditModal } from './ProviderEditModal';
import { ProviderModelsModal } from './ProviderModelsModal';
import { ModelPriorityModal } from './ModelPriorityModal';
import { ExternalApiGuideModal } from './ExternalApiGuideModal';
import { useExternalApiT } from './i18n';

type FilterKind = 'all' | ExternalProtocol | 'error';
type ViewMode = 'grid' | 'list';
type SortKey = 'priority' | 'latency' | 'models' | 'name';

export default function ExternalApiPage() {
  const { tExt } = useExternalApiT();
  const { config: appConfig } = useConfigStore();
  const {
    config,
    loading,
    refreshingIds,
    fetchConfig,
    saveConfig,
    deleteProviders,
    toggleProviderEnabled,
    batchToggleProviders,
    checkProviderHealth,
    checkAllProviders,
    upsertProvider,
  } = useExternalApiStore();

  const [searchQuery, setSearchQuery] = useState('');
  const [filter, setFilter] = useState<FilterKind>('all');
  const [viewMode, setViewMode] = useState<ViewMode>(() => {
    const saved = localStorage.getItem('external_api_view_mode');
    return saved === 'list' || saved === 'grid' ? saved : 'grid';
  });
  const [sortKey, setSortKey] = useState<SortKey>('priority');
  const [sortAsc, setSortAsc] = useState(false);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());

  const [editModalOpen, setEditModalOpen] = useState(false);
  const [editingProvider, setEditingProvider] =
    useState<ExternalProvider | null>(null);
  const [modelsModalProviderId, setModelsModalProviderId] = useState<
    string | null
  >(null);
  const [priorityModalOpen, setPriorityModalOpen] = useState(false);
  const [guideModalOpen, setGuideModalOpen] = useState(false);
  const [errorDialogProvider, setErrorDialogProvider] =
    useState<ExternalProvider | null>(null);
  const [deleteConfirmIds, setDeleteConfirmIds] = useState<string[] | null>(
    null,
  );
  const [refreshingAll, setRefreshingAll] = useState(false);
  const fileInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    fetchConfig().catch((err) => {
      showToast(tExt('page.loadFailed', { err: String(err) }), 'error');
    });
  }, [fetchConfig, tExt]);

  useEffect(() => {
    localStorage.setItem('external_api_view_mode', viewMode);
  }, [viewMode]);

  const proxyPoolNodes = useMemo(
    () =>
      (appConfig?.proxy?.proxy_pool?.proxies || []).map((p) => ({
        id: p.id,
        name: p.name,
        url: p.url,
        enabled: p.enabled,
      })),
    [appConfig],
  );

  const proxyNameMap = useMemo(() => {
    const m = new Map<string, string>();
    for (const p of proxyPoolNodes) {
      m.set(p.id, p.name || p.url);
    }
    return m;
  }, [proxyPoolNodes]);

  const filterCounts = useMemo(() => {
    const counts = {
      all: config.providers.length,
      openai_chat: 0,
      openai_responses: 0,
      anthropic: 0,
      gemini: 0,
      error: 0,
    };
    for (const p of config.providers) {
      counts[p.protocol] = (counts[p.protocol] || 0) + 1;
      if (p.status === 'error') counts.error += 1;
    }
    return counts;
  }, [config.providers]);

  const filteredProviders = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    const list = config.providers.filter((p) => {
      if (filter === 'error' && p.status !== 'error') return false;
      if (filter !== 'all' && filter !== 'error' && p.protocol !== filter) {
        return false;
      }
      if (!q) return true;
      return (
        p.name.toLowerCase().includes(q) ||
        p.base_url.toLowerCase().includes(q) ||
        p.tags.some((t) => t.toLowerCase().includes(q)) ||
        p.api_keys.some((k) => k.label?.toLowerCase().includes(q)) ||
        p.models.some(
          (m) =>
            m.alias.toLowerCase().includes(q) ||
            m.upstream_model.toLowerCase().includes(q),
        )
      );
    });

    list.sort((a, b) => {
      let cmp = 0;
      if (sortKey === 'priority') {
        cmp = a.priority - b.priority;
      } else if (sortKey === 'latency') {
        const la = a.last_latency_ms ?? Number.MAX_SAFE_INTEGER;
        const lb = b.last_latency_ms ?? Number.MAX_SAFE_INTEGER;
        cmp = la - lb;
      } else if (sortKey === 'models') {
        cmp =
          a.models.filter((m) => m.enabled).length -
          b.models.filter((m) => m.enabled).length;
      } else {
        cmp = a.name.localeCompare(b.name);
      }
      return sortAsc ? cmp : -cmp;
    });
    return list;
  }, [config.providers, filter, searchQuery, sortKey, sortAsc]);

  const modelsModalProvider = useMemo(
    () =>
      modelsModalProviderId
        ? config.providers.find((p) => p.id === modelsModalProviderId) || null
        : null,
    [config.providers, modelsModalProviderId],
  );

  const canMergeSelected = useMemo(
    () => canMergeSameEndpointProviders(config.providers, selectedIds),
    [config.providers, selectedIds],
  );

  const toggleSelect = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const handleRefreshAll = async () => {
    setRefreshingAll(true);
    try {
      const results = await checkAllProviders();
      const okCount = results.filter((r) => r.ok).length;
      const failCount = results.length - okCount;
      showToast(
        tExt('page.refreshAllToast', { ok: okCount, fail: failCount }),
        failCount > 0 ? 'warning' : 'success',
      );
    } catch (err) {
      showToast(tExt('page.refreshAllFailed', { err: String(err) }), 'error');
    } finally {
      setRefreshingAll(false);
    }
  };

  const handleRefreshOne = async (p: ExternalProvider) => {
    try {
      const res = await checkProviderHealth({ providerId: p.id });
      if (res.ok) {
        showToast(
          tExt('page.refreshOneOk', {
            name: p.name,
            latency: res.latency_ms,
            count: res.model_count,
          }),
          'success',
        );
      } else {
        showToast(
          tExt('page.refreshOneFail', {
            name: p.name,
            err: res.error || tExt('page.unknownError'),
          }),
          'error',
        );
      }
    } catch (err) {
      showToast(tExt('page.refreshOneError', { err: String(err) }), 'error');
    }
  };

  const handleCloneProvider = async (p: ExternalProvider) => {
    const empty = createEmptyProvider();
    const cloned: ExternalProvider = {
      ...JSON.parse(JSON.stringify(p)),
      id: empty.id,
      name: `${p.name} (${tExt('page.copySuffix')})`,
      status: 'unknown',
      last_check_at: null,
      last_latency_ms: null,
      last_error: null,
    };
    await upsertProvider(cloned);
    showToast(tExt('page.clonedToast', { name: cloned.name }), 'success');
  };

  const handleSplitProvider = async (p: ExternalProvider) => {
    const result = splitProviderByKeys(p, config.model_priorities);
    if (result.providers.length < 2) {
      showToast(tExt('page.splitMinKeysToast'), 'warning');
      return;
    }
    const idx = config.providers.findIndex((item) => item.id === p.id);
    const nextProviders =
      idx >= 0
        ? [
            ...config.providers.slice(0, idx),
            ...result.providers,
            ...config.providers.slice(idx + 1),
          ]
        : [...config.providers, ...result.providers];
    await saveConfig({
      ...config,
      providers: nextProviders,
      model_priorities: result.modelPriorities,
    });
    setSelectedIds((prev) => {
      if (!prev.has(p.id)) return prev;
      const next = new Set(prev);
      next.delete(p.id);
      return next;
    });
    showToast(
      tExt('page.splitSuccessToast', {
        name: p.name,
        count: result.providers.length,
      }),
      'success',
    );
  };

  const handleMergeSelected = async () => {
    const merged = mergeSameEndpointProviders(
      config.providers,
      selectedIds,
      config.model_priorities,
    );
    if (!merged) {
      showToast(tExt('page.mergeNeedSameToast'), 'warning');
      return;
    }
    await saveConfig({
      ...config,
      providers: merged.providers,
      model_priorities: merged.modelPriorities,
    });
    setSelectedIds(new Set());
    showToast(
      tExt('page.mergeSuccessToast', {
        name: merged.mergedName,
        count: merged.mergedKeyCount,
      }),
      'success',
    );
  };

  const handleExport = async () => {
    const targets =
      selectedIds.size > 0
        ? config.providers.filter((p) => selectedIds.has(p.id))
        : config.providers;
    if (targets.length === 0) {
      showToast(tExt('page.exportEmptyToast'), 'warning');
      return;
    }
    const content = JSON.stringify(targets, null, 2);
    const fileName = `external_providers_${new Date().toISOString().split('T')[0]}.json`;
    try {
      if (isTauri()) {
        const { save } = await import('@tauri-apps/plugin-dialog');
        const path = await save({
          filters: [{ name: 'JSON', extensions: ['json'] }],
          defaultPath: fileName,
        });
        if (!path) return;
        await invoke('save_text_file', { path, content });
        showToast(tExt('page.exportSavedToast', { path }), 'success');
      } else {
        const blob = new Blob([content], { type: 'application/json' });
        const url = URL.createObjectURL(blob);
        const a = document.createElement('a');
        a.href = url;
        a.download = fileName;
        document.body.appendChild(a);
        a.click();
        document.body.removeChild(a);
        URL.revokeObjectURL(url);
        showToast(
          tExt('page.exportCountToast', { count: targets.length }),
          'success',
        );
      }
    } catch (err) {
      showToast(tExt('page.exportFailedToast', { err: String(err) }), 'error');
    }
  };

  const handleImportFile = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    try {
      const text = await file.text();
      const parsed = JSON.parse(text);
      const list: Partial<ExternalProvider>[] = Array.isArray(parsed)
        ? parsed
        : Array.isArray(parsed?.providers)
          ? parsed.providers
          : [parsed];
      const imported: ExternalProvider[] = list
        .filter((item) => item && item.base_url)
        .map((item) => {
          const base = createEmptyProvider();
          return {
            ...base,
            ...item,
            id: item.id || base.id,
            name:
              item.name || item.base_url || tExt('page.importFallbackName'),
            api_keys: (item.api_keys || []).map((k: any) =>
              typeof k === 'string'
                ? createApiKeyItem(k)
                : { ...createApiKeyItem(k.key || ''), ...k },
            ),
            models: item.models || [],
            tags: item.tags || [],
            custom_headers: item.custom_headers || {},
          };
        });
      if (imported.length === 0) {
        showToast(tExt('page.importEmptyToast'), 'warning');
        return;
      }
      const existingIds = new Set(config.providers.map((p) => p.id));
      const merged = [
        ...config.providers,
        ...imported.map((item) =>
          existingIds.has(item.id)
            ? { ...item, id: createEmptyProvider().id }
            : item,
        ),
      ];
      await saveConfig({ ...config, providers: merged });
      showToast(
        tExt('page.importSuccessToast', { count: imported.length }),
        'success',
      );
    } catch (err) {
      showToast(tExt('page.importFailedToast', { err: String(err) }), 'error');
    } finally {
      e.target.value = '';
    }
  };

  return (
    <motion.div
      initial={{ opacity: 0, y: 10 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.2, ease: 'easeOut' }}
      className="h-full flex flex-col p-5 gap-4 max-w-7xl mx-auto w-full"
    >
      <input
        ref={fileInputRef}
        type="file"
        accept=".json,application/json"
        className="hidden"
        onChange={handleImportFile}
      />

      {/* Top Toolbar (Mirrors Accounts.tsx) */}
      <div className="flex-none flex flex-wrap items-center gap-2">
        {/* Search */}
        <div className="flex-none w-48 xl:w-56 relative">
          <Search className="absolute left-3 top-1/2 -translate-y-1/2 w-4 h-4 text-gray-400" />
          <input
            type="text"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder={tExt('page.searchPlaceholder')}
            className="w-full pl-9 pr-3 py-2 bg-white dark:bg-base-100 text-sm text-gray-900 dark:text-base-content border border-gray-200 dark:border-base-300 rounded-lg focus:outline-none focus:ring-2 focus:ring-blue-500"
          />
        </div>

        {/* View Toggle */}
        <div className="flex gap-1 bg-gray-100 dark:bg-base-200 p-1 rounded-lg shrink-0">
          <button
            type="button"
            onClick={() => setViewMode('list')}
            className={cn(
              'p-1.5 rounded-md transition-all',
              viewMode === 'list'
                ? 'bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm'
                : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content',
            )}
            title={tExt('page.listView')}
          >
            <List className="w-4 h-4" />
          </button>
          <button
            type="button"
            onClick={() => setViewMode('grid')}
            className={cn(
              'p-1.5 rounded-md transition-all',
              viewMode === 'grid'
                ? 'bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm'
                : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content',
            )}
            title={tExt('page.gridView')}
          >
            <LayoutGrid className="w-4 h-4" />
          </button>
        </div>

        {/* Sort Controls */}
        <div className="flex items-center gap-1 shrink-0">
          <select
            value={sortKey}
            onChange={(e) => setSortKey(e.target.value as SortKey)}
            className="cursor-pointer min-h-[28px] px-2 py-1 rounded-lg text-[11px] font-medium border border-gray-300 dark:border-base-300 bg-white dark:bg-base-100 text-gray-700 dark:text-gray-200 outline-none"
          >
            <option value="priority">{tExt('page.sortPriority')}</option>
            <option value="latency">{tExt('page.sortLatency')}</option>
            <option value="models">{tExt('page.sortModels')}</option>
            <option value="name">{tExt('page.sortName')}</option>
          </select>
          <button
            type="button"
            onClick={() => setSortAsc(!sortAsc)}
            className="cursor-pointer min-h-[28px] px-2 py-1 rounded-lg border border-gray-300 dark:border-base-300 bg-white dark:bg-base-100 text-gray-700 dark:text-gray-200 hover:border-blue-500"
            title={sortAsc ? tExt('page.sortAsc') : tExt('page.sortDesc')}
          >
            {sortAsc ? (
              <ArrowUp className="w-3.5 h-3.5" />
            ) : (
              <ArrowDown className="w-3.5 h-3.5" />
            )}
          </button>
        </div>

        {/* Filter Pills */}
        <div className="flex gap-0.5 bg-gray-100/80 dark:bg-base-200 p-1 rounded-xl border border-gray-200/50 dark:border-white/5 shrink-0">
          {(
            [
              { id: 'all', label: tExt('page.filterAll'), count: filterCounts.all },
              { id: 'openai_chat', label: 'OpenAI', count: filterCounts.openai_chat },
              {
                id: 'openai_responses',
                label: 'Responses',
                count: filterCounts.openai_responses,
              },
              { id: 'anthropic', label: 'Claude', count: filterCounts.anthropic },
              { id: 'gemini', label: 'Gemini', count: filterCounts.gemini },
              { id: 'error', label: tExt('page.filterError'), count: filterCounts.error },
            ] as const
          ).map((item) => (
            <button
              key={item.id}
              type="button"
              onClick={() => setFilter(item.id)}
              className={cn(
                'px-2 py-1.5 rounded-lg text-[11px] font-semibold transition-all flex items-center gap-1 whitespace-nowrap shrink-0',
                filter === item.id
                  ? item.id === 'error'
                    ? 'bg-white dark:bg-base-100 text-rose-600 dark:text-rose-400 shadow-sm'
                    : 'bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm'
                  : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content',
              )}
            >
              <span>{item.label}</span>
              <span
                className={cn(
                  'px-1.5 py-0.5 rounded-md text-[10px] font-bold',
                  filter === item.id
                    ? item.id === 'error'
                      ? 'bg-rose-100 dark:bg-rose-500/20 text-rose-600 dark:text-rose-400'
                      : 'bg-blue-100 dark:bg-blue-500/20 text-blue-600 dark:text-blue-400'
                    : 'bg-gray-200 dark:bg-gray-700 text-gray-500 dark:text-gray-400',
                )}
              >
                {item.count}
              </span>
            </button>
          ))}
        </div>

        {/* Right Actions */}
        <div className="flex items-center gap-1.5 ml-auto flex-wrap">
          <button
            type="button"
            onClick={() => {
              setEditingProvider(null);
              setEditModalOpen(true);
            }}
            className="p-2 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-200 hover:border-blue-500 hover:text-blue-600 transition-colors"
            title={tExt('page.addChannel')}
          >
            <Plus className="w-4 h-4" />
          </button>

          <button
            type="button"
            disabled={refreshingAll || config.providers.length === 0}
            onClick={handleRefreshAll}
            className="px-3 py-2 rounded-lg bg-blue-600 hover:bg-blue-700 disabled:opacity-50 text-white text-xs font-semibold inline-flex items-center gap-1.5 shadow-sm"
          >
            <RefreshCw
              className={cn('w-3.5 h-3.5', refreshingAll && 'animate-spin')}
            />
            <span>{tExt('page.refreshAll')}</span>
          </button>

          <button
            type="button"
            onClick={() => setPriorityModalOpen(true)}
            className="px-3 py-2 rounded-lg bg-amber-50 hover:bg-amber-100 dark:bg-amber-950/30 dark:hover:bg-amber-900/40 text-amber-700 dark:text-amber-300 border border-amber-200/70 dark:border-amber-800/50 text-xs font-semibold inline-flex items-center gap-1.5"
          >
            <GitBranch className="w-3.5 h-3.5" />
            <span>
              {tExt('page.modelPriorities', {
                count: config.model_priorities.length,
              })}
            </span>
          </button>

          <button
            type="button"
            onClick={() => setGuideModalOpen(true)}
            className="px-3 py-2 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-200 hover:bg-gray-50 dark:hover:bg-base-200 text-xs font-medium inline-flex items-center gap-1.5"
            title={tExt('guide.title')}
          >
            <BookOpen className="w-3.5 h-3.5 text-blue-500" />
            <span>{tExt('page.guideBtn')}</span>
          </button>

          <button
            type="button"
            onClick={() => fileInputRef.current?.click()}
            className="px-3 py-2 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-200 hover:bg-gray-50 dark:hover:bg-base-200 text-xs font-medium inline-flex items-center gap-1.5"
          >
            <Upload className="w-3.5 h-3.5" />
            <span>{tExt('page.import')}</span>
          </button>

          <button
            type="button"
            onClick={handleExport}
            className="px-3 py-2 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-200 hover:bg-gray-50 dark:hover:bg-base-200 text-xs font-medium inline-flex items-center gap-1.5"
          >
            <Download className="w-3.5 h-3.5" />
            <span>{tExt('page.export')}</span>
          </button>
        </div>
      </div>

      {/* Batch Selection Bar */}
      {selectedIds.size > 0 && (
        <div className="flex-none px-4 py-2 rounded-xl bg-blue-50 dark:bg-blue-950/30 border border-blue-200 dark:border-blue-800/50 flex items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            <span className="text-xs font-semibold text-blue-700 dark:text-blue-300">
              {tExt('page.selectedCount', { count: selectedIds.size })}
            </span>
            <button
              type="button"
              onClick={() =>
                setSelectedIds(new Set(filteredProviders.map((p) => p.id)))
              }
              className="text-xs text-blue-600 dark:text-blue-400 hover:underline"
            >
              {tExt('page.selectAllVisible')}
            </button>
            <button
              type="button"
              onClick={() => setSelectedIds(new Set())}
              className="text-xs text-gray-500 hover:underline"
            >
              {tExt('page.clearSelection')}
            </button>
          </div>
          <div className="flex items-center gap-2">
            {canMergeSelected && (
              <button
                type="button"
                onClick={handleMergeSelected}
                className="px-2.5 py-1 rounded-lg text-xs font-medium bg-purple-600 text-white hover:bg-purple-700 inline-flex items-center gap-1"
                title={tExt('page.mergePool')}
              >
                <Merge className="w-3.5 h-3.5" /> {tExt('page.mergePool')}
              </button>
            )}
            <button
              type="button"
              onClick={async () => {
                await batchToggleProviders(Array.from(selectedIds), true);
                setSelectedIds(new Set());
                showToast(tExt('page.batchEnabledToast'), 'success');
              }}
              className="px-2.5 py-1 rounded-lg text-xs font-medium bg-emerald-600 text-white hover:bg-emerald-700 inline-flex items-center gap-1"
            >
              <ToggleRight className="w-3.5 h-3.5" /> {tExt('page.batchEnable')}
            </button>
            <button
              type="button"
              onClick={async () => {
                await batchToggleProviders(Array.from(selectedIds), false);
                setSelectedIds(new Set());
                showToast(tExt('page.batchDisabledToast'), 'success');
              }}
              className="px-2.5 py-1 rounded-lg text-xs font-medium bg-amber-600 text-white hover:bg-amber-700 inline-flex items-center gap-1"
            >
              <ToggleLeft className="w-3.5 h-3.5" /> {tExt('page.batchDisable')}
            </button>
            <button
              type="button"
              onClick={() => setDeleteConfirmIds(Array.from(selectedIds))}
              className="px-2.5 py-1 rounded-lg text-xs font-medium bg-rose-600 text-white hover:bg-rose-700 inline-flex items-center gap-1"
            >
              <Trash2 className="w-3.5 h-3.5" /> {tExt('page.batchDelete')}
            </button>
          </div>
        </div>
      )}

      {/* Content Area */}
      <div className="flex-1 overflow-y-auto min-h-0">
        {loading && config.providers.length === 0 ? (
          <div className="h-full flex items-center justify-center text-sm text-gray-400">
            {tExt('page.loading')}
          </div>
        ) : filteredProviders.length === 0 ? (
          <div className="h-full flex flex-col items-center justify-center text-center py-16 gap-3">
            <div className="w-14 h-14 rounded-2xl bg-blue-50 dark:bg-blue-950/30 flex items-center justify-center text-blue-500">
              <Server className="w-7 h-7" />
            </div>
            <div className="space-y-1">
              <p className="text-sm font-semibold text-gray-700 dark:text-gray-200">
                {config.providers.length === 0
                  ? tExt('page.emptyTitle')
                  : tExt('page.emptyFilterTitle')}
              </p>
              <p className="text-xs text-gray-400">
                {tExt('page.emptyDesc')}
              </p>
            </div>
            <button
              type="button"
              onClick={() => {
                setEditingProvider(null);
                setEditModalOpen(true);
              }}
              className="px-4 py-2 rounded-lg bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold inline-flex items-center gap-1.5"
            >
              <Plus className="w-4 h-4" /> {tExt('page.addFirst')}
            </button>
          </div>
        ) : viewMode === 'grid' ? (
          <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-3 pb-4">
            {filteredProviders.map((provider) => (
              <ProviderCard
                key={provider.id}
                provider={provider}
                selected={selectedIds.has(provider.id)}
                isRefreshing={refreshingIds.has(provider.id)}
                boundProxyName={
                  provider.bound_proxy_id
                    ? proxyNameMap.get(provider.bound_proxy_id)
                    : undefined
                }
                onSelect={() => toggleSelect(provider.id)}
                onEdit={() => {
                  setEditingProvider(provider);
                  setEditModalOpen(true);
                }}
                onOpenModels={() => setModelsModalProviderId(provider.id)}
                onRefresh={() => handleRefreshOne(provider)}
                onToggleEnabled={async () => {
                  await toggleProviderEnabled(provider.id, !provider.enabled);
                  showToast(
                    provider.enabled
                      ? tExt('page.disabledToast', { name: provider.name })
                      : tExt('page.enabledToast', { name: provider.name }),
                    'success',
                  );
                }}
                onDelete={() => setDeleteConfirmIds([provider.id])}
                onViewError={() => setErrorDialogProvider(provider)}
                onClone={() => handleCloneProvider(provider)}
                onSplitKeys={() => handleSplitProvider(provider)}
              />
            ))}
          </div>
        ) : (
          <div className="bg-white dark:bg-base-100 rounded-xl border border-gray-200 dark:border-base-300 overflow-x-auto">
            <table className="w-full text-left border-collapse text-xs">
              <thead>
                <tr className="border-b border-gray-200 dark:border-base-300 bg-gray-50 dark:bg-base-200 text-gray-500 dark:text-gray-400">
                  <th className="p-3 w-10">
                    <SelectionCheckbox
                      ariaLabel={tExt('page.tableSelectAllAria')}
                      checked={
                        filteredProviders.length > 0 &&
                        filteredProviders.every((p) => selectedIds.has(p.id))
                      }
                      onChange={() => {
                        if (
                          filteredProviders.every((p) => selectedIds.has(p.id))
                        ) {
                          setSelectedIds(new Set());
                        } else {
                          setSelectedIds(
                            new Set(filteredProviders.map((p) => p.id)),
                          );
                        }
                      }}
                    />
                  </th>
                  <th className="p-3">{tExt('page.thChannel')}</th>
                  <th className="p-3">{tExt('page.thProtocol')}</th>
                  <th className="p-3">{tExt('page.thEgress')}</th>
                  <th className="p-3">{tExt('page.thPriority')}</th>
                  <th className="p-3">{tExt('page.thKeys')}</th>
                  <th className="p-3">{tExt('page.thModels')}</th>
                  <th className="p-3">{tExt('page.thLatency')}</th>
                  <th className="p-3 text-right">{tExt('page.thActions')}</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-gray-100 dark:divide-base-200">
                {filteredProviders.map((p) => (
                  <tr
                    key={p.id}
                    className="hover:bg-gray-50/70 dark:hover:bg-base-200/40"
                  >
                    <td className="p-3">
                      <SelectionCheckbox
                        ariaLabel={tExt('page.tableSelectOneAria', { name: p.name })}
                        checked={selectedIds.has(p.id)}
                        onChange={() => toggleSelect(p.id)}
                      />
                    </td>
                    <td className="p-3">
                      <div className="font-semibold text-blue-600 dark:text-blue-400">
                        {p.name}
                      </div>
                      <div className="text-[11px] font-mono text-gray-400 truncate max-w-xs">
                        {p.base_url}
                      </div>
                    </td>
                    <td className="p-3 font-mono">{p.protocol}</td>
                    <td className="p-3">
                      {p.egress_mode === 'direct'
                        ? tExt('page.egressDirect')
                        : p.egress_mode === 'bound_proxy'
                          ? tExt('page.egressBound')
                          : tExt('page.egressInherit')}
                    </td>
                    <td className="p-3 font-mono">{p.priority}</td>
                    <td className="p-3 font-mono">
                      {p.api_keys.filter((k) => k.enabled).length}/
                      {p.api_keys.length}
                    </td>
                    <td className="p-3 font-mono">
                      {p.models.filter((m) => m.enabled).length}
                    </td>
                    <td className="p-3 font-mono">
                      {p.last_latency_ms != null
                        ? `${p.last_latency_ms}ms`
                        : '-'}
                    </td>
                    <td className="p-3 text-right space-x-1">
                      {p.api_keys.filter((k) => k.key.trim()).length >= 2 && (
                        <button
                          type="button"
                          onClick={() => handleSplitProvider(p)}
                          className="px-2 py-1 rounded bg-purple-50 dark:bg-purple-950/30 text-purple-600 dark:text-purple-300"
                          title={tExt('page.splitBtnTitle')}
                        >
                          <Split className="w-3.5 h-3.5 inline" /> {tExt('page.splitBtn')}
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => setModelsModalProviderId(p.id)}
                        className="px-2 py-1 rounded bg-blue-50 dark:bg-blue-950/30 text-blue-600 dark:text-blue-300"
                      >
                        <Sliders className="w-3.5 h-3.5 inline" /> {tExt('page.modelsBtn')}
                      </button>
                      <button
                        type="button"
                        onClick={() => {
                          setEditingProvider(p);
                          setEditModalOpen(true);
                        }}
                        className="px-2 py-1 rounded bg-gray-100 dark:bg-base-200"
                      >
                        {tExt('page.editBtn')}
                      </button>
                      <button
                        type="button"
                        onClick={() => setDeleteConfirmIds([p.id])}
                        className="px-2 py-1 rounded bg-rose-50 dark:bg-rose-950/30 text-rose-600"
                      >
                        {tExt('page.deleteBtn')}
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>

      {/* Modals */}
      <ProviderEditModal
        isOpen={editModalOpen}
        initialProvider={editingProvider}
        proxyPoolNodes={proxyPoolNodes}
        onClose={() => setEditModalOpen(false)}
        onSaved={() => {}}
      />

      <ProviderModelsModal
        isOpen={Boolean(modelsModalProvider)}
        provider={modelsModalProvider}
        onClose={() => setModelsModalProviderId(null)}
      />

      <ModelPriorityModal
        isOpen={priorityModalOpen}
        onClose={() => setPriorityModalOpen(false)}
      />

      <ExternalApiGuideModal
        isOpen={guideModalOpen}
        proxyPort={appConfig?.proxy?.port ?? 8045}
        onClose={() => setGuideModalOpen(false)}
      />

      <ModalDialog
        isOpen={Boolean(errorDialogProvider)}
        title={tExt('page.errorDialogTitle', {
          name: errorDialogProvider?.name || '',
        })}
        type="error"
        message={errorDialogProvider?.last_error || tExt('page.unknownError')}
        confirmText={tExt('page.close')}
        onConfirm={() => setErrorDialogProvider(null)}
      />

      <ModalDialog
        isOpen={Boolean(deleteConfirmIds && deleteConfirmIds.length > 0)}
        title={tExt('page.deleteConfirmTitle')}
        message={tExt('page.deleteConfirmMsg', {
          count: deleteConfirmIds?.length || 0,
        })}
        type="confirm"
        isDestructive
        onCancel={() => setDeleteConfirmIds(null)}
        onConfirm={async () => {
          if (!deleteConfirmIds) return;
          const ids = deleteConfirmIds;
          setDeleteConfirmIds(null);
          await deleteProviders(ids);
          setSelectedIds((prev) => {
            const next = new Set(prev);
            ids.forEach((id) => next.delete(id));
            return next;
          });
          showToast(tExt('page.deletedToast', { count: ids.length }), 'success');
        }}
      />
    </motion.div>
  );
}
