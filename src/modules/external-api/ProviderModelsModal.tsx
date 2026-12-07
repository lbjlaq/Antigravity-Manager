import { useEffect, useMemo, useState } from 'react';
import {
  Check,
  Download,
  Play,
  Plus,
  RefreshCw,
  Search,
  Trash2,
  X,
} from 'lucide-react';
import { ExternalModelEntry, ExternalProvider, ModelTestResult } from './types';
import { useExternalApiStore } from './store';
import { useExternalApiT } from './i18n';
import { showToast } from '../../components/common/ToastContainer';

interface ProviderModelsModalProps {
  isOpen: boolean;
  provider: ExternalProvider | null;
  onClose: () => void;
}

export function ProviderModelsModal({
  isOpen,
  provider,
  onClose,
}: ProviderModelsModalProps) {
  const { tExt } = useExternalApiT();
  const { upsertProvider, fetchUpstreamModels, testModel } =
    useExternalApiStore();
  const [models, setModels] = useState<ExternalModelEntry[]>([]);
  const [search, setSearch] = useState('');
  const [manualAlias, setManualAlias] = useState('');
  const [manualTarget, setManualTarget] = useState('');
  const [fetching, setFetching] = useState(false);
  const [fetchedList, setFetchedList] = useState<string[] | null>(null);
  const [fetchedSelected, setFetchedSelected] = useState<Set<string>>(
    new Set(),
  );
  const [fetchedFilter, setFetchedFilter] = useState('');
  const [testingModel, setTestingModel] = useState<string | null>(null);
  const [testResults, setTestResults] = useState<Record<string, ModelTestResult>>(
    {},
  );
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!isOpen || !provider) return;
    setModels(JSON.parse(JSON.stringify(provider.models || [])));
    setSearch('');
    setManualAlias('');
    setManualTarget('');
    setFetchedList(null);
    setFetchedSelected(new Set());
    setFetchedFilter('');
    setTestResults({});
  }, [isOpen, provider]);

  const filteredModels = useMemo(() => {
    const q = search.trim().toLowerCase();
    return models
      .map((m, idx) => ({ m, idx }))
      .filter(({ m }) => {
        if (!q) return true;
        return (
          m.alias.toLowerCase().includes(q) ||
          m.upstream_model.toLowerCase().includes(q)
        );
      });
  }, [models, search]);

  const filteredFetched = useMemo(() => {
    if (!fetchedList) return [];
    const q = fetchedFilter.trim().toLowerCase();
    return fetchedList.filter((id) =>
      q ? id.toLowerCase().includes(q) : true,
    );
  }, [fetchedList, fetchedFilter]);

  if (!isOpen || !provider) return null;

  const prefix = provider.model_prefix?.trim() || '';

  const handleFetchUpstream = async () => {
    setFetching(true);
    try {
      const list = await fetchUpstreamModels({ provider });
      setFetchedList(list);
      const existing = new Set(models.map((m) => m.alias.toLowerCase()));
      setFetchedSelected(
        new Set(list.filter((id) => !existing.has(id.toLowerCase())).slice(0, 20)),
      );
      showToast(tExt('models.fetchedToast', { count: list.length }), 'success');
    } catch (err) {
      showToast(
        tExt('models.fetchFailedToast', { err: String(err) }),
        'error',
      );
    } finally {
      setFetching(false);
    }
  };

  const handleImportFetched = () => {
    if (fetchedSelected.size === 0) return;
    const existingSet = new Set(models.map((m) => m.alias.toLowerCase()));
    const toAdd: ExternalModelEntry[] = [];
    for (const id of fetchedSelected) {
      if (!existingSet.has(id.toLowerCase())) {
        toAdd.push({
          alias: id,
          upstream_model: id,
          enabled: true,
          expose_in_list: true,
          priority_override: null,
          max_tokens_override: null,
          timeout_secs: null,
        });
      }
    }
    setModels([...models, ...toAdd]);
    setFetchedList(null);
    showToast(tExt('models.importedToast', { count: toAdd.length }), 'success');
  };

  const handleAddManual = () => {
    const alias = manualAlias.trim();
    if (!alias) return;
    if (models.some((m) => m.alias.toLowerCase() === alias.toLowerCase())) {
      showToast(tExt('models.aliasExistsToast'), 'warning');
      return;
    }
    setModels([
      ...models,
      {
        alias,
        upstream_model: manualTarget.trim() || alias,
        enabled: true,
        expose_in_list: !alias.includes('*'),
        priority_override: null,
        max_tokens_override: null,
        timeout_secs: null,
      },
    ]);
    setManualAlias('');
    setManualTarget('');
  };

  const handleTestSingle = async (entry: ExternalModelEntry) => {
    const targetModel = entry.upstream_model.trim() || entry.alias.trim();
    if (!targetModel || targetModel.includes('*')) {
      showToast(tExt('models.wildcardNoTestToast'), 'warning');
      return;
    }
    setTestingModel(entry.alias);
    try {
      const res = await testModel({
        provider,
        model: targetModel,
      });
      setTestResults((prev) => ({ ...prev, [entry.alias]: res }));
      if (res.ok) {
        showToast(
          tExt('models.testOkToast', {
            model: targetModel,
            latency: res.latency_ms,
          }),
          'success',
        );
      } else {
        showToast(
          tExt('models.testFailToast', {
            model: targetModel,
            err: res.error || tExt('page.unknownError'),
          }),
          'error',
        );
      }
    } catch (err) {
      showToast(tExt('models.testErrToast', { err: String(err) }), 'error');
    } finally {
      setTestingModel(null);
    }
  };

  const handleSave = async () => {
    setSaving(true);
    try {
      await upsertProvider({
        ...provider,
        models: models.filter((m) => m.alias.trim().length > 0),
      });
      showToast(tExt('models.savedToast'), 'success');
      onClose();
    } catch (err) {
      showToast(tExt('models.saveFailedToast', { err: String(err) }), 'error');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 backdrop-blur-xs p-4">
      <div className="bg-white dark:bg-base-100 rounded-2xl shadow-2xl border border-gray-200 dark:border-base-300 w-full max-w-5xl max-h-[90vh] flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-6 py-4 border-b border-gray-200 dark:border-base-300 flex items-center justify-between bg-gray-50/70 dark:bg-base-200">
          <div>
            <h2 className="text-base font-bold text-gray-900 dark:text-base-content">
              {tExt('models.title', { name: provider.name })}
            </h2>
            <p className="text-xs text-gray-500 dark:text-gray-400 mt-0.5">
              {tExt('models.subtitle')}
              {prefix && (
                <span className="ml-2 text-purple-600 dark:text-purple-400 font-mono">
                  {tExt('models.autoPrefix', { prefix })}
                </span>
              )}
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="p-1.5 rounded-lg text-gray-400 hover:text-gray-600 dark:hover:text-gray-200"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Toolbar */}
        <div className="px-6 py-3 border-b border-gray-200 dark:border-base-300 flex flex-wrap items-center gap-2 bg-white dark:bg-base-100">
          <div className="relative flex-1 min-w-[200px]">
            <Search className="w-3.5 h-3.5 text-gray-400 absolute left-3 top-1/2 -translate-y-1/2" />
            <input
              type="text"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder={tExt('models.searchPlaceholder')}
              className="w-full pl-8 pr-3 py-1.5 text-xs rounded-lg border border-gray-200 dark:border-base-300 bg-gray-50 dark:bg-base-200 outline-none"
            />
          </div>

          <button
            type="button"
            disabled={fetching}
            onClick={handleFetchUpstream}
            className="px-3 py-1.5 rounded-lg text-xs font-semibold bg-blue-600 hover:bg-blue-700 text-white inline-flex items-center gap-1.5"
          >
            <Download className={`w-3.5 h-3.5 ${fetching ? 'animate-bounce' : ''}`} />
            {fetching ? tExt('models.fetching') : tExt('models.fetchUpstream')}
          </button>

          <button
            type="button"
            onClick={() =>
              setModels((prev) =>
                prev.map((m) => ({ ...m, expose_in_list: true })),
              )
            }
            className="px-2.5 py-1.5 rounded-lg text-xs font-medium bg-gray-100 hover:bg-gray-200 dark:bg-base-200 dark:hover:bg-base-300 text-gray-700 dark:text-gray-300"
          >
            {tExt('models.exposeAll')}
          </button>
          <button
            type="button"
            onClick={() =>
              setModels((prev) =>
                prev.map((m) => ({ ...m, expose_in_list: false })),
              )
            }
            className="px-2.5 py-1.5 rounded-lg text-xs font-medium bg-gray-100 hover:bg-gray-200 dark:bg-base-200 dark:hover:bg-base-300 text-gray-700 dark:text-gray-300"
          >
            {tExt('models.hideAll')}
          </button>
        </div>

        {/* Upstream Picker Drawer */}
        {fetchedList && (
          <div className="px-6 py-3 bg-blue-50/70 dark:bg-blue-950/20 border-b border-blue-200 dark:border-blue-900/40 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <span className="text-xs font-bold text-blue-700 dark:text-blue-300">
                  {tExt('models.upstreamCount', { count: fetchedList.length })}
                </span>
                <input
                  type="text"
                  value={fetchedFilter}
                  onChange={(e) => setFetchedFilter(e.target.value)}
                  placeholder={tExt('models.upstreamFilter')}
                  className="px-2.5 py-1 text-xs rounded-md border border-blue-200 dark:border-blue-800 bg-white dark:bg-base-100 outline-none"
                />
                <button
                  type="button"
                  onClick={() =>
                    setFetchedSelected(
                      new Set([...fetchedSelected, ...filteredFetched]),
                    )
                  }
                  className="text-xs text-blue-600 dark:text-blue-400 hover:underline"
                >
                  {tExt('models.selectFiltered', {
                    count: filteredFetched.length,
                  })}
                </button>
                <button
                  type="button"
                  onClick={() => setFetchedSelected(new Set())}
                  className="text-xs text-gray-500 hover:underline"
                >
                  {tExt('models.clearSelected')}
                </button>
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="button"
                  onClick={handleImportFetched}
                  className="px-3 py-1 rounded-md text-xs font-semibold bg-blue-600 text-white hover:bg-blue-700"
                >
                  {tExt('models.importSelected', {
                    count: fetchedSelected.size,
                  })}
                </button>
                <button
                  type="button"
                  onClick={() => setFetchedList(null)}
                  className="px-2 py-1 rounded-md text-xs text-gray-500 hover:bg-gray-200/60"
                >
                  {tExt('models.collapse')}
                </button>
              </div>
            </div>
            <div className="max-h-36 overflow-y-auto flex flex-wrap gap-1.5">
              {filteredFetched.map((id) => {
                const isSel = fetchedSelected.has(id);
                return (
                  <button
                    key={id}
                    type="button"
                    onClick={() => {
                      const next = new Set(fetchedSelected);
                      if (next.has(id)) next.delete(id);
                      else next.add(id);
                      setFetchedSelected(next);
                    }}
                    className={`px-2 py-1 rounded-md text-[11px] font-mono border transition-colors ${
                      isSel
                        ? 'bg-blue-600 text-white border-blue-600'
                        : 'bg-white dark:bg-base-100 text-gray-700 dark:text-gray-300 border-gray-200 dark:border-base-300 hover:border-blue-400'
                    }`}
                  >
                    {id}
                  </button>
                );
              })}
            </div>
          </div>
        )}

        {/* Manual Add Row */}
        <div className="px-6 py-2.5 border-b border-gray-100 dark:border-base-200 flex flex-wrap items-center gap-2 bg-gray-50/50 dark:bg-base-200/30">
          <input
            type="text"
            value={manualAlias}
            onChange={(e) => setManualAlias(e.target.value)}
            placeholder={tExt('models.manualAliasPlaceholder')}
            className="flex-1 min-w-[200px] px-3 py-1.5 text-xs font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-100 outline-none"
          />
          <input
            type="text"
            value={manualTarget}
            onChange={(e) => setManualTarget(e.target.value)}
            placeholder={tExt('models.manualTargetPlaceholder')}
            className="flex-1 min-w-[200px] px-3 py-1.5 text-xs font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-100 outline-none"
          />
          <button
            type="button"
            onClick={handleAddManual}
            className="px-3 py-1.5 rounded-lg text-xs font-semibold bg-gray-800 hover:bg-gray-900 dark:bg-blue-600 dark:hover:bg-blue-700 text-white inline-flex items-center gap-1"
          >
            <Plus className="w-3.5 h-3.5" /> {tExt('models.addManualBtn')}
          </button>
        </div>

        {/* Table */}
        <div className="flex-1 overflow-y-auto px-6 py-3">
          {filteredModels.length === 0 ? (
            <div className="py-12 text-center text-xs text-gray-400">
              {tExt('models.empty')}
            </div>
          ) : (
            <table className="w-full text-left border-collapse">
              <thead>
                <tr className="border-b border-gray-200 dark:border-base-300 text-[11px] font-semibold text-gray-500 dark:text-gray-400">
                  <th className="py-2 pr-2 w-12">{tExt('models.thEnabled')}</th>
                  <th className="py-2 px-2">{tExt('models.thAlias')}</th>
                  <th className="py-2 px-2">{tExt('models.thTarget')}</th>
                  <th className="py-2 px-2 w-16 text-center">{tExt('models.thExpose')}</th>
                  <th className="py-2 px-2 w-24">{tExt('models.thPriority')}</th>
                  <th className="py-2 px-2 w-24">{tExt('models.thMaxTokens')}</th>
                  <th className="py-2 pl-2 w-28 text-right">{tExt('models.thActions')}</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-gray-100 dark:divide-base-200">
                {filteredModels.map(({ m, idx }) => {
                  const testRes = testResults[m.alias];
                  const isTesting = testingModel === m.alias;
                  return (
                    <tr
                      key={`${idx}-${m.alias}`}
                      className="hover:bg-gray-50/70 dark:hover:bg-base-200/40"
                    >
                      <td className="py-2 pr-2">
                        <input
                          type="checkbox"
                          checked={m.enabled}
                          onChange={(e) => {
                            const next = [...models];
                            next[idx] = { ...m, enabled: e.target.checked };
                            setModels(next);
                          }}
                          className="checkbox checkbox-xs checkbox-primary"
                        />
                      </td>
                      <td className="py-2 px-2">
                        <input
                          type="text"
                          value={m.alias}
                          onChange={(e) => {
                            const next = [...models];
                            next[idx] = { ...m, alias: e.target.value };
                            setModels(next);
                          }}
                          className="w-full px-2 py-1 text-xs font-mono rounded border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 outline-none"
                        />
                        {prefix && !m.alias.startsWith(prefix) && (
                          <div className="text-[10px] font-mono text-purple-500 mt-0.5">
                            {tExt('models.exposedName', {
                              prefix,
                              alias: m.alias,
                            })}
                          </div>
                        )}
                      </td>
                      <td className="py-2 px-2">
                        <input
                          type="text"
                          value={m.upstream_model}
                          onChange={(e) => {
                            const next = [...models];
                            next[idx] = { ...m, upstream_model: e.target.value };
                            setModels(next);
                          }}
                          placeholder={tExt('models.passthroughPlaceholder')}
                          className="w-full px-2 py-1 text-xs font-mono rounded border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 outline-none"
                        />
                      </td>
                      <td className="py-2 px-2 text-center">
                        <input
                          type="checkbox"
                          checked={m.expose_in_list}
                          onChange={(e) => {
                            const next = [...models];
                            next[idx] = {
                              ...m,
                              expose_in_list: e.target.checked,
                            };
                            setModels(next);
                          }}
                          className="checkbox checkbox-xs checkbox-success"
                        />
                      </td>
                      <td className="py-2 px-2">
                        <input
                          type="number"
                          value={m.priority_override ?? ''}
                          onChange={(e) => {
                            const next = [...models];
                            next[idx] = {
                              ...m,
                              priority_override: e.target.value
                                ? Number(e.target.value)
                                : null,
                            };
                            setModels(next);
                          }}
                          placeholder={`${provider.priority}`}
                          className="w-full px-2 py-1 text-xs rounded border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 outline-none"
                        />
                      </td>
                      <td className="py-2 px-2">
                        <input
                          type="number"
                          value={m.max_tokens_override ?? ''}
                          onChange={(e) => {
                            const next = [...models];
                            next[idx] = {
                              ...m,
                              max_tokens_override: e.target.value
                                ? Number(e.target.value)
                                : null,
                            };
                            setModels(next);
                          }}
                          placeholder={tExt('models.defaultPlaceholder')}
                          className="w-full px-2 py-1 text-xs rounded border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 outline-none"
                        />
                      </td>
                      <td className="py-2 pl-2 text-right">
                        <div className="inline-flex items-center gap-1">
                          {testRes && (
                            <span
                              title={
                                testRes.ok
                                  ? testRes.preview || 'OK'
                                  : testRes.error || 'Error'
                              }
                              className={`text-[10px] font-mono px-1.5 py-0.5 rounded ${
                                testRes.ok
                                  ? 'bg-emerald-100 text-emerald-700 dark:bg-emerald-950/40 dark:text-emerald-300'
                                  : 'bg-rose-100 text-rose-700 dark:bg-rose-950/40 dark:text-rose-300'
                              }`}
                            >
                              {testRes.ok ? `${testRes.latency_ms}ms` : 'ERR'}
                            </span>
                          )}
                          <button
                            type="button"
                            disabled={isTesting}
                            onClick={() => handleTestSingle(m)}
                            title={tExt('models.testModelTitle')}
                            className="p-1.5 rounded hover:bg-emerald-50 dark:hover:bg-emerald-950/30 text-gray-400 hover:text-emerald-600"
                          >
                            {isTesting ? (
                              <RefreshCw className="w-3.5 h-3.5 animate-spin" />
                            ) : (
                              <Play className="w-3.5 h-3.5" />
                            )}
                          </button>
                          <button
                            type="button"
                            onClick={() =>
                              setModels(models.filter((_, i) => i !== idx))
                            }
                            title={tExt('models.removeModelTitle')}
                            className="p-1.5 rounded hover:bg-red-50 dark:hover:bg-red-950/30 text-gray-400 hover:text-red-500"
                          >
                            <Trash2 className="w-3.5 h-3.5" />
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>

        {/* Footer */}
        <div className="px-6 py-4 border-t border-gray-200 dark:border-base-300 bg-gray-50/70 dark:bg-base-200 flex items-center justify-between">
          <span className="text-xs text-gray-500 dark:text-gray-400">
            {tExt('models.footerSummary', {
              total: models.length,
              enabled: models.filter((m) => m.enabled).length,
            })}
          </span>
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={onClose}
              className="px-4 py-2 rounded-lg text-xs font-semibold text-gray-600 dark:text-gray-300 hover:bg-gray-200/60"
            >
              {tExt('models.cancel')}
            </button>
            <button
              type="button"
              disabled={saving}
              onClick={handleSave}
              className="px-5 py-2 rounded-lg text-xs font-semibold bg-blue-600 hover:bg-blue-700 text-white inline-flex items-center gap-1.5"
            >
              <Check className="w-3.5 h-3.5" />
              {saving ? tExt('models.saving') : tExt('models.save')}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
