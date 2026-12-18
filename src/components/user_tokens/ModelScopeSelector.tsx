import React, { useMemo, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, Ban, Check, Cpu, Globe, Plus, Search, ShieldCheck, X } from 'lucide-react';
import { ModelAccessMode, ModelAccessRule } from '../../types/account';
import { getAllModelIds } from '../../config/modelConfig';

interface ModelScopeSelectorProps {
    value: ModelAccessRule | null;
    onChange: (rule: ModelAccessRule | null) => void;
}

const PRESET_PATTERNS = ['*claude*', '*opus*', 'gemini-*', '*flash*', '*image*'];

export const ModelScopeSelector: React.FC<ModelScopeSelectorProps> = ({
    value,
    onChange,
}) => {
    const { t } = useTranslation();
    const [patternInput, setPatternInput] = useState('');
    const [modelSearch, setModelSearch] = useState('');

    const mode: ModelAccessMode = value?.mode || 'all';
    const patterns = value?.patterns || [];

    const knownModels = useMemo(() => getAllModelIds(), []);

    const filteredKnownModels = useMemo(() => {
        const q = modelSearch.trim().toLowerCase();
        if (!q) return knownModels;
        return knownModels.filter(id => id.toLowerCase().includes(q));
    }, [knownModels, modelSearch]);

    const handleModeChange = (nextMode: ModelAccessMode) => {
        if (nextMode === 'all') {
            onChange(null);
            return;
        }
        onChange({
            mode: nextMode,
            patterns: [...patterns],
        });
    };

    const addPattern = (raw: string) => {
        const parts = raw
            .split(/[,\s]+/)
            .map(s => s.trim())
            .filter(Boolean);
        if (parts.length === 0) return;

        const existingKeys = new Set(patterns.map(p => p.toLowerCase()));
        const nextPatterns = [...patterns];
        for (const part of parts) {
            const key = part.toLowerCase();
            if (!existingKeys.has(key)) {
                existingKeys.add(key);
                nextPatterns.push(part);
            }
        }
        onChange({
            mode: mode === 'all' ? 'allow' : mode,
            patterns: nextPatterns,
        });
        setPatternInput('');
    };

    const removePattern = (target: string) => {
        const nextPatterns = patterns.filter(p => p !== target);
        onChange({
            mode,
            patterns: nextPatterns,
        });
    };

    const toggleExactModel = (modelId: string) => {
        const exists = patterns.some(p => p.toLowerCase() === modelId.toLowerCase());
        if (exists) {
            onChange({
                mode,
                patterns: patterns.filter(p => p.toLowerCase() !== modelId.toLowerCase()),
            });
        } else {
            onChange({
                mode,
                patterns: [...patterns, modelId],
            });
        }
    };

    return (
        <div className="form-control w-full mb-3">
            <label className="label">
                <span className="label-text flex items-center gap-1.5">
                    <Cpu size={13} className="text-gray-400" />
                    {t('user_token.model_scope', { defaultValue: 'Model Scope' })}
                </span>
                {mode !== 'all' && (
                    <span
                        className={`label-text-alt font-medium ${
                            mode === 'allow'
                                ? 'text-emerald-600 dark:text-emerald-400'
                                : 'text-rose-600 dark:text-rose-400'
                        }`}
                    >
                        {mode === 'allow'
                            ? t('user_token.model_allow_count', {
                                  count: patterns.length,
                                  defaultValue: 'Allow {{count}}',
                              })
                            : t('user_token.model_deny_count', {
                                  count: patterns.length,
                                  defaultValue: 'Deny {{count}}',
                              })}
                    </span>
                )}
            </label>

            {/* 3-Mode Segmented Control */}
            <div className="grid grid-cols-3 gap-1.5 p-1 bg-gray-100 dark:bg-base-200 rounded-xl mb-2">
                <button
                    type="button"
                    onClick={() => handleModeChange('all')}
                    className={`flex items-center justify-center gap-1.5 py-1.5 px-2 rounded-lg text-xs font-medium transition-all ${
                        mode === 'all'
                            ? 'bg-white dark:bg-base-100 text-gray-900 dark:text-white shadow-sm'
                            : 'text-gray-500 hover:text-gray-700 dark:hover:text-gray-300'
                    }`}
                >
                    <Globe size={13} />
                    <span>
                        {t('user_token.model_mode_all', { defaultValue: 'All Models' })}
                    </span>
                </button>
                <button
                    type="button"
                    onClick={() => handleModeChange('allow')}
                    className={`flex items-center justify-center gap-1.5 py-1.5 px-2 rounded-lg text-xs font-medium transition-all ${
                        mode === 'allow'
                            ? 'bg-emerald-600 text-white shadow-sm'
                            : 'text-gray-500 hover:text-gray-700 dark:hover:text-gray-300'
                    }`}
                >
                    <ShieldCheck size={13} />
                    <span>
                        {t('user_token.model_mode_allow', { defaultValue: 'Allowlist' })}
                    </span>
                </button>
                <button
                    type="button"
                    onClick={() => handleModeChange('deny')}
                    className={`flex items-center justify-center gap-1.5 py-1.5 px-2 rounded-lg text-xs font-medium transition-all ${
                        mode === 'deny'
                            ? 'bg-rose-600 text-white shadow-sm'
                            : 'text-gray-500 hover:text-gray-700 dark:hover:text-gray-300'
                    }`}
                >
                    <Ban size={13} />
                    <span>
                        {t('user_token.model_mode_deny', { defaultValue: 'Blocklist' })}
                    </span>
                </button>
            </div>

            {mode === 'all' ? (
                <div className="text-xs text-gray-500 dark:text-gray-400 bg-gray-50 dark:bg-base-200/60 border border-gray-100 dark:border-base-300 rounded-xl px-3 py-2.5">
                    {t('user_token.all_models_hint', {
                        defaultValue: 'This token can access all enabled proxy models.',
                    })}
                </div>
            ) : (
                <div className="border border-gray-200 dark:border-base-300 rounded-xl overflow-hidden bg-white dark:bg-base-100 p-3 space-y-2.5">
                    {/* Active Pattern Chips */}
                    <div className="flex flex-wrap gap-1.5">
                        {patterns.length === 0 ? (
                            <div
                                className={`w-full flex items-center gap-1.5 text-[11px] px-2.5 py-1.5 rounded-lg border ${
                                    mode === 'allow'
                                        ? 'bg-amber-50 dark:bg-amber-900/15 text-amber-700 dark:text-amber-300 border-amber-200/70 dark:border-amber-800/40'
                                        : 'bg-gray-50 dark:bg-base-200 text-gray-500 dark:text-gray-400 border-gray-200/70 dark:border-base-300'
                                }`}
                            >
                                {mode === 'allow' && <AlertTriangle size={12} className="shrink-0" />}
                                <span>
                                    {mode === 'allow'
                                        ? t('user_token.model_empty_allow_hint', {
                                              defaultValue:
                                                  'No rules added yet: an empty allowlist rejects all model requests.',
                                          })
                                        : t('user_token.model_empty_deny_hint', {
                                              defaultValue:
                                                  'No rules added yet: all models remain allowed.',
                                          })}
                                </span>
                            </div>
                        ) : (
                            patterns.map(pat => (
                                <span
                                    key={pat}
                                    className={`inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-xs font-mono border ${
                                        mode === 'allow'
                                            ? 'bg-emerald-50 dark:bg-emerald-950/40 text-emerald-700 dark:text-emerald-300 border-emerald-200 dark:border-emerald-800/50'
                                            : 'bg-rose-50 dark:bg-rose-950/40 text-rose-700 dark:text-rose-300 border-rose-200 dark:border-rose-800/50'
                                    }`}
                                >
                                    {pat}
                                    <button
                                        type="button"
                                        onClick={() => removePattern(pat)}
                                        className="hover:opacity-75 transition-opacity"
                                        aria-label={t('common.delete', { defaultValue: 'Remove' })}
                                    >
                                        <X size={11} />
                                    </button>
                                </span>
                            ))
                        )}
                    </div>

                    {/* Wildcard Pattern Input */}
                    <div className="flex gap-1.5">
                        <input
                            type="text"
                            value={patternInput}
                            onChange={e => setPatternInput(e.target.value)}
                            onKeyDown={e => {
                                if (e.key === 'Enter') {
                                    e.preventDefault();
                                    addPattern(patternInput);
                                }
                            }}
                            placeholder={t('user_token.model_pattern_placeholder', {
                                defaultValue: 'e.g. *claude*, gemini-2.5-* (* and ? wildcards)',
                            })}
                            className="input input-bordered input-xs flex-1 font-mono text-xs bg-gray-50 dark:bg-base-200"
                        />
                        <button
                            type="button"
                            onClick={() => addPattern(patternInput)}
                            disabled={!patternInput.trim()}
                            className="btn btn-xs btn-primary bg-blue-500 hover:bg-blue-600 border-none text-white gap-1 px-2.5 disabled:opacity-40"
                        >
                            <Plus size={12} />
                            {t('user_token.model_add_pattern', { defaultValue: 'Add' })}
                        </button>
                    </div>

                    {/* Quick Wildcard Presets */}
                    <div className="flex items-center gap-1.5 flex-wrap">
                        <span className="text-[11px] text-gray-400 dark:text-gray-500">
                            {t('user_token.model_presets', { defaultValue: 'Quick Wildcards:' })}
                        </span>
                        {PRESET_PATTERNS.map(preset => {
                            const exists = patterns.some(
                                p => p.toLowerCase() === preset.toLowerCase()
                            );
                            return (
                                <button
                                    key={preset}
                                    type="button"
                                    disabled={exists}
                                    onClick={() => addPattern(preset)}
                                    className={`px-2 py-0.5 rounded border text-[11px] font-mono transition-colors ${
                                        exists
                                            ? 'bg-gray-100 dark:bg-base-200 text-gray-400 border-gray-200 dark:border-base-300 cursor-not-allowed'
                                            : 'border-dashed border-gray-300 dark:border-base-300 text-gray-600 dark:text-gray-300 hover:border-blue-400 hover:text-blue-600 dark:hover:text-blue-400'
                                    }`}
                                >
                                    {preset}
                                </button>
                            );
                        })}
                    </div>

                    {/* Known Models Checklist */}
                    <div className="border border-gray-100 dark:border-base-300 rounded-lg overflow-hidden">
                        <div className="relative border-b border-gray-100 dark:border-base-300 bg-gray-50/70 dark:bg-base-200/40">
                            <Search
                                size={12}
                                className="absolute left-2.5 top-1/2 -translate-y-1/2 text-gray-400 pointer-events-none"
                            />
                            <input
                                type="text"
                                value={modelSearch}
                                onChange={e => setModelSearch(e.target.value)}
                                placeholder={t('user_token.search_models_placeholder', {
                                    defaultValue: 'Filter model IDs to toggle...',
                                })}
                                className="w-full pl-7 pr-7 py-1.5 text-[11px] bg-transparent focus:outline-none text-gray-800 dark:text-gray-200 placeholder:text-gray-400"
                            />
                            {modelSearch && (
                                <button
                                    type="button"
                                    onClick={() => setModelSearch('')}
                                    className="absolute right-2 top-1/2 -translate-y-1/2 text-gray-400 hover:text-gray-600"
                                >
                                    <X size={12} />
                                </button>
                            )}
                        </div>
                        <div className="max-h-32 overflow-y-auto divide-y divide-gray-50 dark:divide-base-200">
                            {filteredKnownModels.length === 0 ? (
                                <div className="py-3 text-center text-[11px] text-gray-400">
                                    {t('user_token.no_models_found', {
                                        defaultValue: 'No matching model IDs',
                                    })}
                                </div>
                            ) : (
                                filteredKnownModels.map(modelId => {
                                    const checked = patterns.some(
                                        p => p.toLowerCase() === modelId.toLowerCase()
                                    );
                                    return (
                                        <button
                                            key={modelId}
                                            type="button"
                                            onClick={() => toggleExactModel(modelId)}
                                            className={`w-full flex items-center justify-between gap-2 px-2.5 py-1.5 text-left text-[11px] font-mono transition-colors ${
                                                checked
                                                    ? mode === 'allow'
                                                        ? 'bg-emerald-50/70 dark:bg-emerald-950/25 text-emerald-700 dark:text-emerald-300'
                                                        : 'bg-rose-50/70 dark:bg-rose-950/25 text-rose-700 dark:text-rose-300'
                                                    : 'hover:bg-gray-50 dark:hover:bg-base-200/60 text-gray-700 dark:text-gray-300'
                                            }`}
                                        >
                                            <span className="truncate">{modelId}</span>
                                            <span
                                                className={`w-3.5 h-3.5 rounded flex items-center justify-center border shrink-0 ${
                                                    checked
                                                        ? mode === 'allow'
                                                            ? 'bg-emerald-600 border-emerald-600 text-white'
                                                            : 'bg-rose-600 border-rose-600 text-white'
                                                        : 'border-gray-300 dark:border-base-300'
                                                }`}
                                            >
                                                {checked && <Check size={9} strokeWidth={3} />}
                                            </span>
                                        </button>
                                    );
                                })
                            )}
                        </div>
                    </div>
                </div>
            )}
        </div>
    );
};
