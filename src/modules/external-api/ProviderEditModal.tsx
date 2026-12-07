import { useEffect, useMemo, useState } from 'react';
import {
  CheckCircle,
  ExternalLink,
  Eye,
  EyeOff,
  KeyRound,
  Plus,
  RefreshCw,
  Split,
  Trash2,
  X,
} from 'lucide-react';
import {
  createApiKeyItem,
  createEmptyProvider,
  EgressProxyMode,
  EXTERNAL_PROVIDER_PRESETS,
  ExternalProtocol,
  ExternalProvider,
  isLocalEndpointUrl,
  openExternalConsoleUrl,
  previewEndpointUrl,
  ProviderPreset,
  resolveProviderConsoleUrl,
  splitProviderByKeys,
} from './types';
import { useExternalApiStore } from './store';
import { ExternalApiMessageKey, useExternalApiT } from './i18n';
import { showToast } from '../../components/common/ToastContainer';

interface ProxyNodeOption {
  id: string;
  name: string;
  url: string;
  enabled: boolean;
}

interface ProviderEditModalProps {
  isOpen: boolean;
  initialProvider?: ExternalProvider | null;
  proxyPoolNodes: ProxyNodeOption[];
  onClose: () => void;
  onSaved: (saved: ExternalProvider) => void;
}

const PRESET_NAME_KEY: Record<string, ExternalApiMessageKey> = {
  google_ai_studio: 'edit.preset.google_ai_studio',
  lmstudio: 'edit.preset.lmstudio',
  ollama: 'edit.preset.ollama',
  openrouter: 'edit.preset.openrouter',
  deepseek: 'edit.preset.deepseek',
  siliconflow: 'edit.preset.siliconflow',
  newapi: 'edit.preset.newapi',
  anthropic: 'edit.preset.anthropic',
  gemini: 'edit.preset.gemini',
};

export function ProviderEditModal({
  isOpen,
  initialProvider,
  proxyPoolNodes,
  onClose,
  onSaved,
}: ProviderEditModalProps) {
  const { tExt } = useExternalApiT();
  const { config, saveConfig, upsertProvider, checkProviderHealth } =
    useExternalApiStore();
  const [draft, setDraft] = useState<ExternalProvider>(createEmptyProvider());
  const [batchKeyInput, setBatchKeyInput] = useState('');
  const [showKeys, setShowKeys] = useState(false);
  const [tagInput, setTagInput] = useState('');
  const [headerKey, setHeaderKey] = useState('');
  const [headerVal, setHeaderVal] = useState('');
  const [testing, setTesting] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!isOpen) return;
    if (initialProvider) {
      setDraft(JSON.parse(JSON.stringify(initialProvider)));
    } else {
      setDraft(createEmptyProvider());
    }
    setBatchKeyInput('');
    setTagInput('');
    setHeaderKey('');
    setHeaderVal('');
  }, [isOpen, initialProvider]);

  const urlPreview = useMemo(
    () => previewEndpointUrl(draft.base_url, draft.protocol),
    [draft.base_url, draft.protocol],
  );
  const isLocalUrl = useMemo(
    () => isLocalEndpointUrl(draft.base_url),
    [draft.base_url],
  );
  const effectiveConsoleUrl = useMemo(
    () =>
      resolveProviderConsoleUrl({
        console_url: draft.console_url,
        base_url: draft.base_url,
      }),
    [draft.console_url, draft.base_url],
  );
  const validKeyCount = useMemo(
    () => draft.api_keys.filter((k) => k.key.trim().length > 0).length,
    [draft.api_keys],
  );

  if (!isOpen) return null;

  const applyPreset = (preset: ProviderPreset) => {
    const localizedName = PRESET_NAME_KEY[preset.id]
      ? tExt(PRESET_NAME_KEY[preset.id])
      : preset.name;
    setDraft((prev) => ({
      ...prev,
      name: prev.name || localizedName,
      protocol: preset.protocol,
      base_url: preset.base_url,
      console_url: preset.console_url || prev.console_url || null,
      egress_mode: preset.egress_mode || prev.egress_mode,
      model_prefix: preset.model_prefix || prev.model_prefix || null,
      tags: Array.from(new Set([...(prev.tags || []), ...preset.tags])),
      models:
        prev.models.length > 0 ? prev.models : [...preset.default_models],
    }));
  };

  const handleOpenConsole = async () => {
    if (!effectiveConsoleUrl) {
      showToast(tExt('edit.quickOpenNeedUrl'), 'warning');
      return;
    }
    try {
      await openExternalConsoleUrl(effectiveConsoleUrl);
    } catch (err) {
      showToast(tExt('card.openConsoleFailed', { err: String(err) }), 'error');
    }
  };

  const handleAddBatchKeys = () => {
    const rawSegments = batchKeyInput
      .split(/[\n;]+/)
      .map((s) => s.trim())
      .filter(Boolean);
    if (rawSegments.length === 0) return;

    const parsedItems: Array<{ key: string; label?: string }> = [];
    for (const seg of rawSegments) {
      // 支持 "Key | 备注"、"Key # 备注"、"Key\t备注"
      const match = seg.match(/^([^\s|#,;]+)\s*(?:\||#|\t)\s*(.+)$/);
      if (match) {
        parsedItems.push({ key: match[1].trim(), label: match[2].trim() });
      } else if (seg.includes(',')) {
        for (const sub of seg.split(',')) {
          const trimmed = sub.trim();
          if (trimmed) parsedItems.push({ key: trimmed });
        }
      } else {
        parsedItems.push({ key: seg });
      }
    }

    const existing = new Set(draft.api_keys.map((k) => k.key.trim()));
    const added = parsedItems
      .filter((item) => item.key && !existing.has(item.key))
      .map((item) => {
        existing.add(item.key);
        return createApiKeyItem(item.key, item.label);
      });
    setDraft((prev) => ({
      ...prev,
      api_keys: [...prev.api_keys, ...added],
    }));
    setBatchKeyInput('');
    showToast(tExt('edit.addedKeysToast', { count: added.length }), 'success');
  };

  const handleTestConnectivity = async () => {
    if (!draft.base_url.trim()) {
      showToast(tExt('edit.needBaseUrlToast'), 'warning');
      return;
    }
    if (!isLocalUrl && !draft.api_keys.some((k) => k.enabled && k.key.trim())) {
      showToast(tExt('edit.needKeyToast'), 'warning');
      return;
    }
    setTesting(true);
    try {
      const res = await checkProviderHealth({ provider: draft });
      setDraft((prev) => ({
        ...prev,
        status: res.status,
        last_latency_ms: res.latency_ms,
        last_check_at: res.checked_at,
        last_error: res.error || null,
      }));
      if (res.ok) {
        showToast(
          tExt('edit.testOkToast', {
            latency: res.latency_ms,
            count: res.model_count,
          }),
          'success',
        );
      } else {
        showToast(
          tExt('edit.testFailToast', {
            err: res.error || tExt('page.unknownError'),
          }),
          'error',
        );
      }
    } catch (err) {
      showToast(tExt('edit.testErrToast', { err: String(err) }), 'error');
    } finally {
      setTesting(false);
    }
  };

  const buildCleanedDraft = (): ExternalProvider | null => {
    if (!draft.name.trim()) {
      showToast(tExt('edit.needNameToast'), 'warning');
      return null;
    }
    if (!draft.base_url.trim()) {
      showToast(tExt('edit.needBaseUrlToast'), 'warning');
      return null;
    }
    return {
      ...draft,
      name: draft.name.trim(),
      base_url: draft.base_url.trim(),
      console_url: draft.console_url?.trim() || null,
      model_prefix: draft.model_prefix?.trim() || null,
      bound_proxy_id:
        draft.egress_mode === 'bound_proxy'
          ? draft.bound_proxy_id || null
          : null,
      api_keys: draft.api_keys
        .filter((k) => k.key.trim().length > 0)
        .map((k) => ({ ...k, key: k.key.trim(), label: k.label?.trim() || null })),
    };
  };

  const handleSave = async () => {
    const cleaned = buildCleanedDraft();
    if (!cleaned) return;
    setSaving(true);
    try {
      await upsertProvider(cleaned);
      showToast(tExt('edit.savedToast'), 'success');
      onSaved(cleaned);
      onClose();
    } catch (err) {
      showToast(tExt('edit.saveFailedToast', { err: String(err) }), 'error');
    } finally {
      setSaving(false);
    }
  };

  const handleSaveSplit = async () => {
    const cleaned = buildCleanedDraft();
    if (!cleaned) return;
    if (cleaned.api_keys.length < 2) {
      await handleSave();
      return;
    }
    setSaving(true);
    try {
      const splitResult = splitProviderByKeys(cleaned, config.model_priorities);
      const existsIdx = config.providers.findIndex((p) => p.id === cleaned.id);
      const nextProviders =
        existsIdx >= 0
          ? [
              ...config.providers.slice(0, existsIdx),
              ...splitResult.providers,
              ...config.providers.slice(existsIdx + 1),
            ]
          : [...config.providers, ...splitResult.providers];
      await saveConfig({
        ...config,
        providers: nextProviders,
        model_priorities: splitResult.modelPriorities,
      });
      showToast(
        tExt('edit.splitSavedToast', { count: splitResult.providers.length }),
        'success',
      );
      onSaved(splitResult.providers[0]);
      onClose();
    } catch (err) {
      showToast(
        tExt('edit.splitSaveFailedToast', { err: String(err) }),
        'error',
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 backdrop-blur-xs p-4">
      <div className="bg-white dark:bg-base-100 rounded-2xl shadow-2xl border border-gray-200 dark:border-base-300 w-full max-w-3xl max-h-[90vh] flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-6 py-4 border-b border-gray-200 dark:border-base-300 flex items-center justify-between bg-gray-50/70 dark:bg-base-200">
          <div>
            <h2 className="text-base font-bold text-gray-900 dark:text-base-content">
              {initialProvider ? tExt('edit.titleEdit') : tExt('edit.titleNew')}
            </h2>
            <p className="text-xs text-gray-500 dark:text-gray-400 mt-0.5">
              {tExt('edit.subtitle')}
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="p-1.5 rounded-lg text-gray-400 hover:text-gray-600 dark:hover:text-gray-200 hover:bg-gray-200/50 dark:hover:bg-base-300"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Body */}
        <div className="flex-1 overflow-y-auto p-6 space-y-5">
          {/* Quick Presets */}
          {!initialProvider && (
            <div>
              <div className="text-xs font-semibold text-gray-500 dark:text-gray-400 mb-2">
                {tExt('edit.quickPresets')}
              </div>
              <div className="flex flex-wrap gap-1.5">
                {EXTERNAL_PROVIDER_PRESETS.map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    onClick={() => applyPreset(preset)}
                    className="px-2.5 py-1 rounded-lg text-xs font-medium bg-gray-100 hover:bg-blue-50 dark:bg-base-200 dark:hover:bg-blue-950/40 text-gray-700 dark:text-gray-300 hover:text-blue-600 dark:hover:text-blue-300 border border-gray-200 dark:border-base-300 transition-colors"
                  >
                    +{' '}
                    {PRESET_NAME_KEY[preset.id]
                      ? tExt(PRESET_NAME_KEY[preset.id])
                      : preset.name}
                  </button>
                ))}
              </div>
            </div>
          )}

          {/* Basic info */}
          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <div>
              <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
                {tExt('edit.nameLabel')}
              </label>
              <input
                type="text"
                value={draft.name}
                onChange={(e) => setDraft({ ...draft, name: e.target.value })}
                placeholder={tExt('edit.namePlaceholder')}
                className="w-full px-3 py-2 text-sm rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content focus:ring-2 focus:ring-blue-500 outline-none"
              />
            </div>

            <div>
              <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
                {tExt('edit.protocolLabel')}
              </label>
              <select
                value={draft.protocol}
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    protocol: e.target.value as ExternalProtocol,
                  })
                }
                className="w-full px-3 py-2 text-sm rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content focus:ring-2 focus:ring-blue-500 outline-none"
              >
                <option value="openai_chat">OpenAI Chat (/v1/chat/completions)</option>
                <option value="openai_responses">OpenAI Responses (/v1/responses)</option>
                <option value="anthropic">Anthropic Claude (/v1/messages)</option>
                <option value="gemini">Google Gemini (/v1beta/models)</option>
              </select>
            </div>
          </div>

          <div>
            <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
              {tExt('edit.baseUrlLabel')}
            </label>
            <input
              type="text"
              value={draft.base_url}
              onChange={(e) => setDraft({ ...draft, base_url: e.target.value })}
              placeholder={tExt('edit.baseUrlPlaceholder')}
              className="w-full px-3 py-2 text-sm font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content focus:ring-2 focus:ring-blue-500 outline-none"
            />
            {urlPreview && (
              <div className="mt-1 text-[11px] font-mono text-gray-500 dark:text-gray-400">
                {tExt('edit.urlPreview', { url: urlPreview })}
              </div>
            )}
          </div>

          <div>
            <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
              {tExt('edit.consoleUrlLabel')}
            </label>
            <div className="flex gap-2">
              <input
                type="text"
                value={draft.console_url || ''}
                onChange={(e) =>
                  setDraft({ ...draft, console_url: e.target.value || null })
                }
                placeholder={
                  effectiveConsoleUrl || tExt('edit.consoleUrlPlaceholder')
                }
                className="flex-1 px-3 py-2 text-xs font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content focus:ring-2 focus:ring-blue-500 outline-none"
              />
              <button
                type="button"
                disabled={!effectiveConsoleUrl}
                onClick={handleOpenConsole}
                title={
                  effectiveConsoleUrl
                    ? tExt('edit.quickOpenTitle', { url: effectiveConsoleUrl })
                    : tExt('edit.quickOpenEmptyTitle')
                }
                className="px-3 py-2 rounded-lg text-xs font-semibold border border-blue-200 dark:border-blue-800/60 bg-blue-50 hover:bg-blue-100 disabled:opacity-40 disabled:cursor-not-allowed dark:bg-blue-950/35 dark:hover:bg-blue-900/45 text-blue-700 dark:text-blue-300 shrink-0 inline-flex items-center gap-1.5 transition-colors"
              >
                <ExternalLink className="w-3.5 h-3.5" />
                {tExt('edit.quickOpen')}
              </button>
            </div>
          </div>

          {/* Egress Proxy & Scheduling */}
          <div className="grid grid-cols-1 md:grid-cols-3 gap-4">
            <div>
              <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
                {tExt('edit.egressLabel')}
              </label>
              <select
                value={draft.egress_mode}
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    egress_mode: e.target.value as EgressProxyMode,
                  })
                }
                className="w-full px-3 py-2 text-sm rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content outline-none"
              >
                <option value="inherit">{tExt('edit.egressInherit')}</option>
                <option value="bound_proxy">{tExt('edit.egressBound')}</option>
                <option value="direct">{tExt('edit.egressDirect')}</option>
              </select>
            </div>

            {draft.egress_mode === 'bound_proxy' ? (
              <div>
                <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
                  {tExt('edit.selectProxyNode')}
                </label>
                <select
                  value={draft.bound_proxy_id || ''}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      bound_proxy_id: e.target.value || null,
                    })
                  }
                  className="w-full px-3 py-2 text-sm rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content outline-none"
                >
                  <option value="">{tExt('edit.selectProxyPlaceholder')}</option>
                  {proxyPoolNodes.map((n) => (
                    <option key={n.id} value={n.id}>
                      {n.name || n.url} {n.enabled ? '' : tExt('edit.nodeDisabled')}
                    </option>
                  ))}
                </select>
              </div>
            ) : (
              <div>
                <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
                  {tExt('edit.priorityLabel')}
                </label>
                <input
                  type="number"
                  value={draft.priority}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      priority: Number(e.target.value) || 0,
                    })
                  }
                  className="w-full px-3 py-2 text-sm rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content outline-none"
                />
              </div>
            )}

            <div>
              <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
                {tExt('edit.prefixLabel')}
              </label>
              <input
                type="text"
                value={draft.model_prefix || ''}
                onChange={(e) =>
                  setDraft({ ...draft, model_prefix: e.target.value || null })
                }
                placeholder={tExt('edit.prefixPlaceholder')}
                className="w-full px-3 py-2 text-sm font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content outline-none"
              />
            </div>
          </div>

          {draft.egress_mode === 'bound_proxy' && (
            <div className="grid grid-cols-2 gap-4">
              <div>
                <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
                  {tExt('edit.priorityLabel')}
                </label>
                <input
                  type="number"
                  value={draft.priority}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      priority: Number(e.target.value) || 0,
                    })
                  }
                  className="w-full px-3 py-2 text-sm rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content outline-none"
                />
              </div>
              <div>
                <label className="block text-xs font-semibold text-gray-700 dark:text-gray-300 mb-1">
                  {tExt('edit.timeoutLabel')}
                </label>
                <input
                  type="number"
                  value={draft.timeout_secs ?? ''}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      timeout_secs: e.target.value
                        ? Number(e.target.value)
                        : null,
                    })
                  }
                  placeholder={tExt('edit.timeoutPlaceholder')}
                  className="w-full px-3 py-2 text-sm rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 text-gray-900 dark:text-base-content outline-none"
                />
              </div>
            </div>
          )}

          {/* API Keys Pool */}
          <div className="rounded-xl border border-gray-200 dark:border-base-300 p-4 bg-gray-50/50 dark:bg-base-200/40 space-y-3">
            <div className="flex items-center justify-between">
              <div className="flex items-center gap-2">
                <KeyRound className="w-4 h-4 text-blue-500" />
                <span className="text-xs font-bold text-gray-800 dark:text-gray-200">
                  {tExt('edit.keysTitle')}
                </span>
                {isLocalUrl && (
                  <span className="text-[10px] px-1.5 py-0.5 rounded bg-emerald-100 dark:bg-emerald-950/40 text-emerald-700 dark:text-emerald-300 font-semibold">
                    {tExt('edit.localNoKeyBadge')}
                  </span>
                )}
              </div>
              <div className="flex items-center gap-3">
                {effectiveConsoleUrl && (
                  <button
                    type="button"
                    onClick={handleOpenConsole}
                    title={tExt('edit.getKeyTitle', { url: effectiveConsoleUrl })}
                    className="text-xs text-blue-600 hover:text-blue-700 dark:text-blue-400 dark:hover:text-blue-300 font-medium inline-flex items-center gap-1"
                  >
                    <ExternalLink className="w-3.5 h-3.5" /> {tExt('edit.getKeyBtn')}
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => setShowKeys(!showKeys)}
                  className="text-xs text-gray-500 hover:text-gray-800 dark:hover:text-gray-200 inline-flex items-center gap-1"
                >
                  {showKeys ? (
                    <>
                      <EyeOff className="w-3.5 h-3.5" /> {tExt('edit.hideKeys')}
                    </>
                  ) : (
                    <>
                      <Eye className="w-3.5 h-3.5" /> {tExt('edit.showKeys')}
                    </>
                  )}
                </button>
              </div>
            </div>

            <div className="flex gap-2">
              <textarea
                rows={2}
                value={batchKeyInput}
                onChange={(e) => setBatchKeyInput(e.target.value)}
                placeholder={tExt('edit.batchKeyPlaceholder')}
                className="flex-1 px-3 py-2 text-xs font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-100 text-gray-900 dark:text-base-content outline-none"
              />
              <button
                type="button"
                onClick={handleAddBatchKeys}
                className="px-3 py-2 rounded-lg text-xs font-semibold bg-blue-600 hover:bg-blue-700 text-white shrink-0 inline-flex items-center gap-1"
              >
                <Plus className="w-3.5 h-3.5" /> {tExt('edit.addKeysBtn')}
              </button>
            </div>

            {draft.api_keys.length > 0 && (
              <div className="space-y-1.5 max-h-48 overflow-y-auto">
                {draft.api_keys.map((k, idx) => (
                  <div
                    key={k.id}
                    className="flex items-center gap-2 px-2.5 py-1.5 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300"
                  >
                    <span className="text-[10px] font-mono text-gray-400 w-5 shrink-0">
                      #{idx + 1}
                    </span>
                    <input
                      type="checkbox"
                      checked={k.enabled}
                      onChange={(e) => {
                        const next = [...draft.api_keys];
                        next[idx] = { ...k, enabled: e.target.checked };
                        setDraft({ ...draft, api_keys: next });
                      }}
                      className="checkbox checkbox-xs checkbox-primary"
                    />
                    <input
                      type={showKeys ? 'text' : 'password'}
                      value={k.key}
                      onChange={(e) => {
                        const next = [...draft.api_keys];
                        next[idx] = { ...k, key: e.target.value };
                        setDraft({ ...draft, api_keys: next });
                      }}
                      className="flex-1 min-w-0 text-xs font-mono bg-transparent text-gray-800 dark:text-gray-200 outline-none"
                    />
                    <input
                      type="text"
                      value={k.label || ''}
                      onChange={(e) => {
                        const next = [...draft.api_keys];
                        next[idx] = { ...k, label: e.target.value || null };
                        setDraft({ ...draft, api_keys: next });
                      }}
                      placeholder={tExt('edit.keyRemarkPlaceholder')}
                      className="w-40 sm:w-48 text-xs px-2 py-0.5 rounded border border-gray-200 dark:border-base-300 bg-gray-50 dark:bg-base-200 text-gray-800 dark:text-gray-200 outline-none focus:border-blue-400"
                    />
                    <button
                      type="button"
                      onClick={() => {
                        setDraft({
                          ...draft,
                          api_keys: draft.api_keys.filter((_, i) => i !== idx),
                        });
                      }}
                      className="p-1 text-gray-400 hover:text-red-500"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>

          {/* Tags & Custom Headers */}
          <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
            <div className="rounded-xl border border-gray-200 dark:border-base-300 p-3 space-y-2">
              <div className="text-xs font-semibold text-gray-700 dark:text-gray-300">
                {tExt('edit.tagsLabel')}
              </div>
              <div className="flex gap-1.5">
                <input
                  type="text"
                  value={tagInput}
                  onChange={(e) => setTagInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && tagInput.trim()) {
                      e.preventDefault();
                      setDraft({
                        ...draft,
                        tags: Array.from(
                          new Set([...draft.tags, tagInput.trim()]),
                        ),
                      });
                      setTagInput('');
                    }
                  }}
                  placeholder={tExt('edit.tagPlaceholder')}
                  className="flex-1 px-2.5 py-1.5 text-xs rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 outline-none"
                />
                <button
                  type="button"
                  onClick={() => {
                    if (!tagInput.trim()) return;
                    setDraft({
                      ...draft,
                      tags: Array.from(
                        new Set([...draft.tags, tagInput.trim()]),
                      ),
                    });
                    setTagInput('');
                  }}
                  className="px-2.5 py-1 text-xs rounded-lg bg-gray-100 dark:bg-base-200 hover:bg-gray-200"
                >
                  {tExt('edit.addTagBtn')}
                </button>
              </div>
              <div className="flex flex-wrap gap-1">
                {draft.tags.map((tag) => (
                  <span
                    key={tag}
                    className="inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-xs bg-orange-100 dark:bg-orange-900/30 text-orange-700 dark:text-orange-300"
                  >
                    {tag}
                    <button
                      type="button"
                      onClick={() =>
                        setDraft({
                          ...draft,
                          tags: draft.tags.filter((t) => t !== tag),
                        })
                      }
                    >
                      <X className="w-3 h-3" />
                    </button>
                  </span>
                ))}
              </div>
            </div>

            <div className="rounded-xl border border-gray-200 dark:border-base-300 p-3 space-y-2">
              <div className="text-xs font-semibold text-gray-700 dark:text-gray-300">
                {tExt('edit.headersLabel')}
              </div>
              <div className="flex gap-1.5">
                <input
                  type="text"
                  value={headerKey}
                  onChange={(e) => setHeaderKey(e.target.value)}
                  placeholder={tExt('edit.headerNamePlaceholder')}
                  className="w-28 px-2 py-1 text-xs font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 outline-none"
                />
                <input
                  type="text"
                  value={headerVal}
                  onChange={(e) => setHeaderVal(e.target.value)}
                  placeholder={tExt('edit.headerValPlaceholder')}
                  className="flex-1 px-2 py-1 text-xs font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 outline-none"
                />
                <button
                  type="button"
                  onClick={() => {
                    if (!headerKey.trim()) return;
                    setDraft({
                      ...draft,
                      custom_headers: {
                        ...draft.custom_headers,
                        [headerKey.trim()]: headerVal,
                      },
                    });
                    setHeaderKey('');
                    setHeaderVal('');
                  }}
                  className="px-2.5 py-1 text-xs rounded-lg bg-gray-100 dark:bg-base-200 hover:bg-gray-200"
                >
                  +
                </button>
              </div>
              <div className="space-y-1 max-h-20 overflow-y-auto">
                {Object.entries(draft.custom_headers).map(([k, v]) => (
                  <div
                    key={k}
                    className="flex items-center justify-between text-[11px] font-mono bg-gray-50 dark:bg-base-200 px-2 py-1 rounded"
                  >
                    <span className="truncate">
                      {k}: {v}
                    </span>
                    <button
                      type="button"
                      onClick={() => {
                        const next = { ...draft.custom_headers };
                        delete next[k];
                        setDraft({ ...draft, custom_headers: next });
                      }}
                      className="text-gray-400 hover:text-red-500 ml-2"
                    >
                      <X className="w-3 h-3" />
                    </button>
                  </div>
                ))}
              </div>
            </div>
          </div>
        </div>

        {/* Footer */}
        <div className="px-6 py-4 border-t border-gray-200 dark:border-base-300 bg-gray-50/70 dark:bg-base-200 flex items-center justify-between gap-3">
          <button
            type="button"
            disabled={testing}
            onClick={handleTestConnectivity}
            className="px-3.5 py-2 rounded-lg text-xs font-semibold border border-emerald-300 dark:border-emerald-700 bg-emerald-50 hover:bg-emerald-100 dark:bg-emerald-950/30 dark:hover:bg-emerald-900/40 text-emerald-700 dark:text-emerald-300 inline-flex items-center gap-1.5"
          >
            <RefreshCw
              className={`w-3.5 h-3.5 ${testing ? 'animate-spin' : ''}`}
            />
            {testing ? tExt('edit.testingBtn') : tExt('edit.testBtn')}
          </button>

          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={onClose}
              className="px-4 py-2 rounded-lg text-xs font-semibold text-gray-600 dark:text-gray-300 hover:bg-gray-200/70 dark:hover:bg-base-300"
            >
              {tExt('edit.cancelBtn')}
            </button>
            {validKeyCount >= 2 && (
              <button
                type="button"
                disabled={saving}
                onClick={handleSaveSplit}
                title={tExt('edit.splitSaveTitle')}
                className="px-3.5 py-2 rounded-lg text-xs font-semibold border border-purple-300 dark:border-purple-700 bg-purple-50 hover:bg-purple-100 dark:bg-purple-950/35 dark:hover:bg-purple-900/45 text-purple-700 dark:text-purple-300 inline-flex items-center gap-1.5"
              >
                <Split className="w-3.5 h-3.5" />
                {tExt('edit.splitSaveBtn', { count: validKeyCount })}
              </button>
            )}
            <button
              type="button"
              disabled={saving}
              onClick={handleSave}
              className="px-5 py-2 rounded-lg text-xs font-semibold bg-blue-600 hover:bg-blue-700 text-white inline-flex items-center gap-1.5"
            >
              <CheckCircle className="w-3.5 h-3.5" />
              {saving ? tExt('edit.savingBtn') : tExt('edit.saveBtn')}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
