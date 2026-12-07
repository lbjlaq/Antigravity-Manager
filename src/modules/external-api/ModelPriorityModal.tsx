import { useEffect, useMemo, useState } from 'react';
import {
  ArrowDown,
  ArrowUp,
  Check,
  GitBranch,
  Plus,
  Trash2,
  X,
} from 'lucide-react';
import {
  ExternalProvider,
  ModelPriorityRule,
  ModelRouteTarget,
} from './types';
import { useExternalApiStore } from './store';
import { useExternalApiT } from './i18n';
import { showToast } from '../../components/common/ToastContainer';

interface ModelPriorityModalProps {
  isOpen: boolean;
  onClose: () => void;
}

export function ModelPriorityModal({
  isOpen,
  onClose,
}: ModelPriorityModalProps) {
  const { tExt } = useExternalApiT();
  const { config, saveModelPriorities } = useExternalApiStore();
  const [defaultNativePriority, setDefaultNativePriority] = useState(100);
  const [defaultFallback, setDefaultFallback] = useState(true);
  const [rules, setRules] = useState<ModelPriorityRule[]>([]);
  const [newModelInput, setNewModelInput] = useState('');
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!isOpen) return;
    setDefaultNativePriority(config.default_native_priority ?? 100);
    setDefaultFallback(config.default_fallback_on_error ?? true);
    setRules(JSON.parse(JSON.stringify(config.model_priorities || [])));
    setNewModelInput('');
  }, [isOpen, config]);

  const providerMap = useMemo(() => {
    const map = new Map<string, ExternalProvider>();
    for (const p of config.providers) {
      map.set(p.id, p);
    }
    return map;
  }, [config.providers]);

  const suggestedModels = useMemo(() => {
    const set = new Set<string>();
    for (const p of config.providers) {
      for (const m of p.models) {
        if (m.enabled && m.alias.trim()) {
          const prefix = p.model_prefix?.trim() || '';
          set.add(
            prefix && !m.alias.startsWith(prefix)
              ? `${prefix}${m.alias}`
              : m.alias,
          );
        }
      }
    }
    const existing = new Set(rules.map((r) => r.model.toLowerCase()));
    return Array.from(set).filter((m) => !existing.has(m.toLowerCase()));
  }, [config.providers, rules]);

  if (!isOpen) return null;

  const buildInitialTargets = (modelName: string): ModelRouteTarget[] => {
    const lower = modelName.toLowerCase();
    const targets: ModelRouteTarget[] = [
      { target: 'native', priority: defaultNativePriority, enabled: true },
    ];
    for (const p of config.providers) {
      if (!p.enabled) continue;
      const prefix = p.model_prefix?.trim() || '';
      const matched = p.models.some((m) => {
        if (!m.enabled) return false;
        const full =
          prefix && !m.alias.startsWith(prefix)
            ? `${prefix}${m.alias}`
            : m.alias;
        return (
          m.alias.toLowerCase() === lower ||
          full.toLowerCase() === lower ||
          m.alias === '*'
        );
      });
      if (matched) {
        targets.push({
          target: `provider:${p.id}`,
          priority: p.priority,
          enabled: true,
        });
      }
    }
    return targets.sort((a, b) => b.priority - a.priority);
  };

  const handleAddRule = (modelName: string) => {
    const trimmed = modelName.trim();
    if (!trimmed) return;
    if (rules.some((r) => r.model.toLowerCase() === trimmed.toLowerCase())) {
      showToast(tExt('prio.existsToast'), 'warning');
      return;
    }
    setRules([
      ...rules,
      {
        model: trimmed,
        targets: buildInitialTargets(trimmed),
        fallback_on_error: defaultFallback,
      },
    ]);
    setNewModelInput('');
  };

  const updateRule = (idx: number, nextRule: ModelPriorityRule) => {
    const next = [...rules];
    next[idx] = nextRule;
    setRules(next);
  };

  const moveTarget = (ruleIdx: number, targetIdx: number, delta: -1 | 1) => {
    const rule = rules[ruleIdx];
    const sorted = [...rule.targets].sort((a, b) => b.priority - a.priority);
    const swapIdx = targetIdx + delta;
    if (swapIdx < 0 || swapIdx >= sorted.length) return;
    const itemA = sorted[targetIdx];
    const itemB = sorted[swapIdx];
    const pA = itemA.priority;
    const pB = itemB.priority;
    sorted[targetIdx] = {
      ...itemB,
      priority: pA === pB ? (delta < 0 ? pA + 10 : pA) : pA,
    };
    sorted[swapIdx] = {
      ...itemA,
      priority: pA === pB ? (delta < 0 ? pA : pA - 10) : pB,
    };
    updateRule(ruleIdx, {
      ...rule,
      targets: sorted.sort((a, b) => b.priority - a.priority),
    });
  };

  const applyPresetOrder = (
    ruleIdx: number,
    mode: 'native_first' | 'external_first',
  ) => {
    const rule = rules[ruleIdx];
    const hasNative = rule.targets.some((t) => t.target === 'native');
    const baseTargets = hasNative
      ? rule.targets
      : [
          { target: 'native', priority: 100, enabled: true },
          ...rule.targets,
        ];
    let extRank = mode === 'external_first' ? 120 : 80;
    const updated = baseTargets.map((t) => {
      if (t.target === 'native') {
        return {
          ...t,
          enabled: true,
          priority: mode === 'native_first' ? 100 : 50,
        };
      }
      const p = extRank;
      extRank -= 10;
      return { ...t, enabled: true, priority: p };
    });
    updateRule(ruleIdx, {
      ...rule,
      fallback_on_error: true,
      targets: updated.sort((a, b) => b.priority - a.priority),
    });
  };

  const describeTarget = (target: string) => {
    if (target === 'native') {
      return {
        title: tExt('prio.nativePoolName'),
        badge: 'NATIVE',
        cls: 'bg-blue-100 text-blue-700 dark:bg-blue-900/40 dark:text-blue-300',
      };
    }
    const id = target.replace(/^provider:/, '');
    const p = providerMap.get(id);
    if (!p) {
      return {
        title: tExt('prio.missingChannel', { id }),
        badge: 'MISSING',
        cls: 'bg-gray-100 text-gray-500 dark:bg-base-300 dark:text-gray-400',
      };
    }
    return {
      title: p.name,
      badge: p.protocol.toUpperCase(),
      cls: 'bg-emerald-100 text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-300',
    };
  };

  const handleSave = async () => {
    setSaving(true);
    try {
      await saveModelPriorities(rules, defaultNativePriority, defaultFallback);
      showToast(tExt('prio.savedToast'), 'success');
      onClose();
    } catch (err) {
      showToast(tExt('prio.saveFailedToast', { err: String(err) }), 'error');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 backdrop-blur-xs p-4">
      <div className="bg-white dark:bg-base-100 rounded-2xl shadow-2xl border border-gray-200 dark:border-base-300 w-full max-w-4xl max-h-[90vh] flex flex-col overflow-hidden">
        {/* Header */}
        <div className="px-6 py-4 border-b border-gray-200 dark:border-base-300 flex items-center justify-between bg-gray-50/70 dark:bg-base-200">
          <div className="flex items-center gap-2.5">
            <GitBranch className="w-5 h-5 text-blue-500" />
            <div>
              <h2 className="text-base font-bold text-gray-900 dark:text-base-content">
                {tExt('prio.title')}
              </h2>
              <p className="text-xs text-gray-500 dark:text-gray-400">
                {tExt('prio.subtitle')}
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="p-1.5 rounded-lg text-gray-400 hover:text-gray-600 dark:hover:text-gray-200"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        {/* Global defaults */}
        <div className="px-6 py-3 border-b border-gray-200 dark:border-base-300 bg-blue-50/40 dark:bg-blue-950/15 flex flex-wrap items-center justify-between gap-4">
          <div className="flex items-center gap-3">
            <span className="text-xs font-semibold text-gray-700 dark:text-gray-300">
              {tExt('prio.nativeDefaultLabel')}
            </span>
            <input
              type="number"
              value={defaultNativePriority}
              onChange={(e) =>
                setDefaultNativePriority(Number(e.target.value) || 0)
              }
              className="w-24 px-2.5 py-1 text-xs font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-100 outline-none"
            />
            <span className="text-[11px] text-gray-500 dark:text-gray-400">
              {tExt('prio.nativeDefaultHint')}
            </span>
          </div>

          <label className="inline-flex items-center gap-2 text-xs font-medium text-gray-700 dark:text-gray-300 cursor-pointer">
            <input
              type="checkbox"
              checked={defaultFallback}
              onChange={(e) => setDefaultFallback(e.target.checked)}
              className="checkbox checkbox-xs checkbox-primary"
            />
            {tExt('prio.defaultFallback')}
          </label>
        </div>

        {/* Add Rule */}
        <div className="px-6 py-3 border-b border-gray-100 dark:border-base-200 space-y-2">
          <div className="flex gap-2">
            <input
              type="text"
              value={newModelInput}
              onChange={(e) => setNewModelInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  handleAddRule(newModelInput);
                }
              }}
              placeholder={tExt('prio.newRulePlaceholder')}
              className="flex-1 px-3 py-1.5 text-xs font-mono rounded-lg border border-gray-200 dark:border-base-300 bg-white dark:bg-base-200 outline-none"
            />
            <button
              type="button"
              onClick={() => handleAddRule(newModelInput)}
              className="px-3.5 py-1.5 rounded-lg text-xs font-semibold bg-blue-600 hover:bg-blue-700 text-white inline-flex items-center gap-1"
            >
              <Plus className="w-3.5 h-3.5" /> {tExt('prio.addRuleBtn')}
            </button>
          </div>
          {suggestedModels.length > 0 && (
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="text-[11px] text-gray-400">{tExt('prio.quickAdd')}</span>
              {suggestedModels.slice(0, 10).map((m) => (
                <button
                  key={m}
                  type="button"
                  onClick={() => handleAddRule(m)}
                  className="px-2 py-0.5 rounded-md text-[11px] font-mono bg-gray-100 hover:bg-blue-50 dark:bg-base-200 dark:hover:bg-blue-950/30 text-gray-600 dark:text-gray-300 hover:text-blue-600 border border-gray-200 dark:border-base-300"
                >
                  + {m}
                </button>
              ))}
            </div>
          )}
        </div>

        {/* Rules list */}
        <div className="flex-1 overflow-y-auto p-6 space-y-4">
          {rules.length === 0 ? (
            <div className="py-12 text-center text-xs text-gray-400 space-y-1">
              <div>{tExt('prio.emptyTitle')}</div>
              <div>
                {tExt('prio.emptyDesc', { priority: defaultNativePriority })}
              </div>
            </div>
          ) : (
            rules.map((rule, rIdx) => {
              const sortedTargets = [...rule.targets].sort(
                (a, b) => b.priority - a.priority,
              );
              const existingTargetIds = new Set(
                rule.targets.map((t) => t.target),
              );
              const addableProviders = config.providers.filter(
                (p) => !existingTargetIds.has(`provider:${p.id}`),
              );

              return (
                <div
                  key={`${rIdx}-${rule.model}`}
                  className="rounded-xl border border-gray-200 dark:border-base-300 bg-gray-50/40 dark:bg-base-200/30 overflow-hidden"
                >
                  <div className="px-4 py-2.5 bg-gray-100/70 dark:bg-base-200 border-b border-gray-200 dark:border-base-300 flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2">
                      <input
                        type="text"
                        value={rule.model}
                        onChange={(e) =>
                          updateRule(rIdx, { ...rule, model: e.target.value })
                        }
                        className="px-2.5 py-1 text-xs font-mono font-bold rounded border border-gray-200 dark:border-base-300 bg-white dark:bg-base-100 outline-none"
                      />
                      <button
                        type="button"
                        onClick={() => applyPresetOrder(rIdx, 'native_first')}
                        className="px-2 py-1 rounded text-[11px] bg-blue-50 hover:bg-blue-100 dark:bg-blue-950/30 text-blue-700 dark:text-blue-300 border border-blue-200/60"
                      >
                        {tExt('prio.presetNativeFirst')}
                      </button>
                      <button
                        type="button"
                        onClick={() => applyPresetOrder(rIdx, 'external_first')}
                        className="px-2 py-1 rounded text-[11px] bg-emerald-50 hover:bg-emerald-100 dark:bg-emerald-950/30 text-emerald-700 dark:text-emerald-300 border border-emerald-200/60"
                      >
                        {tExt('prio.presetExternalFirst')}
                      </button>
                    </div>

                    <div className="flex items-center gap-3">
                      <label className="inline-flex items-center gap-1.5 text-xs text-gray-600 dark:text-gray-300 cursor-pointer">
                        <input
                          type="checkbox"
                          checked={rule.fallback_on_error}
                          onChange={(e) =>
                            updateRule(rIdx, {
                              ...rule,
                              fallback_on_error: e.target.checked,
                            })
                          }
                          className="checkbox checkbox-xs checkbox-primary"
                        />
                        {tExt('prio.fallbackOnError')}
                      </label>
                      <button
                        type="button"
                        onClick={() =>
                          setRules(rules.filter((_, i) => i !== rIdx))
                        }
                        className="p-1 text-gray-400 hover:text-red-500"
                        title={tExt('prio.deleteRuleTitle')}
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>

                  <div className="p-3 space-y-1.5">
                    {sortedTargets.map((t, tIdx) => {
                      const info = describeTarget(t.target);
                      return (
                        <div
                          key={t.target}
                          className="flex items-center gap-2 px-3 py-1.5 rounded-lg bg-white dark:bg-base-100 border border-gray-200/80 dark:border-base-300"
                        >
                          <span className="text-[11px] font-mono text-gray-400 w-5">
                            #{tIdx + 1}
                          </span>
                          <input
                            type="checkbox"
                            checked={t.enabled}
                            onChange={(e) => {
                              const nextTargets = sortedTargets.map((item) =>
                                item.target === t.target
                                  ? { ...item, enabled: e.target.checked }
                                  : item,
                              );
                              updateRule(rIdx, {
                                ...rule,
                                targets: nextTargets,
                              });
                            }}
                            className="checkbox checkbox-xs checkbox-primary"
                          />
                          <span
                            className={`px-1.5 py-0.5 rounded text-[10px] font-bold ${info.cls}`}
                          >
                            {info.badge}
                          </span>
                          <span className="text-xs font-medium text-gray-800 dark:text-gray-200 flex-1 truncate">
                            {info.title}
                          </span>
                          <div className="flex items-center gap-1">
                            <span className="text-[11px] text-gray-400">
                              {tExt('prio.targetPriority')}
                            </span>
                            <input
                              type="number"
                              value={t.priority}
                              onChange={(e) => {
                                const val = Number(e.target.value) || 0;
                                const nextTargets = sortedTargets.map((item) =>
                                  item.target === t.target
                                    ? { ...item, priority: val }
                                    : item,
                                );
                                updateRule(rIdx, {
                                  ...rule,
                                  targets: nextTargets,
                                });
                              }}
                              className="w-20 px-2 py-0.5 text-xs font-mono rounded border border-gray-200 dark:border-base-300 bg-gray-50 dark:bg-base-200 outline-none"
                            />
                          </div>
                          <button
                            type="button"
                            disabled={tIdx === 0}
                            onClick={() => moveTarget(rIdx, tIdx, -1)}
                            className="p-1 text-gray-400 hover:text-blue-600 disabled:opacity-30"
                          >
                            <ArrowUp className="w-3.5 h-3.5" />
                          </button>
                          <button
                            type="button"
                            disabled={tIdx === sortedTargets.length - 1}
                            onClick={() => moveTarget(rIdx, tIdx, 1)}
                            className="p-1 text-gray-400 hover:text-blue-600 disabled:opacity-30"
                          >
                            <ArrowDown className="w-3.5 h-3.5" />
                          </button>
                          <button
                            type="button"
                            onClick={() =>
                              updateRule(rIdx, {
                                ...rule,
                                targets: sortedTargets.filter(
                                  (item) => item.target !== t.target,
                                ),
                              })
                            }
                            className="p-1 text-gray-400 hover:text-red-500"
                          >
                            <Trash2 className="w-3.5 h-3.5" />
                          </button>
                        </div>
                      );
                    })}

                    {/* Add target to this rule */}
                    <div className="pt-1 flex flex-wrap items-center gap-2">
                      {!existingTargetIds.has('native') && (
                        <button
                          type="button"
                          onClick={() =>
                            updateRule(rIdx, {
                              ...rule,
                              targets: [
                                ...sortedTargets,
                                {
                                  target: 'native',
                                  priority: defaultNativePriority,
                                  enabled: true,
                                },
                              ],
                            })
                          }
                          className="px-2 py-1 rounded text-[11px] bg-blue-50 hover:bg-blue-100 text-blue-700 dark:bg-blue-950/30 dark:text-blue-300"
                        >
                          {tExt('prio.addNativeBtn')}
                        </button>
                      )}
                      {addableProviders.length > 0 && (
                        <select
                          value=""
                          onChange={(e) => {
                            if (!e.target.value) return;
                            const p = providerMap.get(e.target.value);
                            if (!p) return;
                            updateRule(rIdx, {
                              ...rule,
                              targets: [
                                ...sortedTargets,
                                {
                                  target: `provider:${p.id}`,
                                  priority: p.priority,
                                  enabled: true,
                                },
                              ],
                            });
                          }}
                          className="px-2 py-1 text-[11px] rounded border border-gray-200 dark:border-base-300 bg-white dark:bg-base-100 text-gray-600 dark:text-gray-300 outline-none"
                        >
                          <option value="">{tExt('prio.addExternalOption')}</option>
                          {addableProviders.map((p) => (
                            <option key={p.id} value={p.id}>
                              {p.name} ({p.protocol})
                            </option>
                          ))}
                        </select>
                      )}
                    </div>
                  </div>
                </div>
              );
            })
          )}
        </div>

        {/* Footer */}
        <div className="px-6 py-4 border-t border-gray-200 dark:border-base-300 bg-gray-50/70 dark:bg-base-200 flex items-center justify-end gap-2">
          <button
            type="button"
            onClick={onClose}
            className="px-4 py-2 rounded-lg text-xs font-semibold text-gray-600 dark:text-gray-300 hover:bg-gray-200/60"
          >
            {tExt('prio.cancel')}
          </button>
          <button
            type="button"
            disabled={saving}
            onClick={handleSave}
            className="px-5 py-2 rounded-lg text-xs font-semibold bg-blue-600 hover:bg-blue-700 text-white inline-flex items-center gap-1.5"
          >
            <Check className="w-3.5 h-3.5" />
            {saving ? tExt('prio.saving') : tExt('prio.save')}
          </button>
        </div>
      </div>
    </div>
  );
}
