import { useMemo, useState } from 'react';
import { motion } from 'framer-motion';
import {
  Activity,
  AlertTriangle,
  Check,
  Copy,
  Edit2,
  ExternalLink,
  Globe,
  KeyRound,
  Layers,
  Power,
  RefreshCw,
  Sliders,
  Split,
  Tag,
  Trash2,
} from 'lucide-react';
import SelectionCheckbox from '../../components/accounts/SelectionCheckbox';
import { copyToClipboard } from '../../utils/clipboard';
import { showToast } from '../../components/common/ToastContainer';
import { cn } from '../../utils/cn';
import {
  ExternalProtocol,
  ExternalProvider,
  openExternalConsoleUrl,
  resolveProviderConsoleUrl,
} from './types';
import { useExternalApiT } from './i18n';

interface ProviderCardProps {
  provider: ExternalProvider;
  selected: boolean;
  isRefreshing: boolean;
  boundProxyName?: string;
  onSelect: () => void;
  onEdit: () => void;
  onOpenModels: () => void;
  onRefresh: () => void;
  onToggleEnabled: () => void;
  onDelete: () => void;
  onViewError: () => void;
  onClone: () => void;
  onSplitKeys?: () => void;
}

const PROTOCOL_BADGE_MAP: Record<
  ExternalProtocol,
  { label: string; className: string }
> = {
  openai_chat: {
    label: 'OpenAI',
    className:
      'bg-gradient-to-r from-emerald-600 to-teal-600 text-white shadow-sm',
  },
  openai_responses: {
    label: 'Responses',
    className:
      'bg-gradient-to-r from-blue-600 to-indigo-600 text-white shadow-sm',
  },
  anthropic: {
    label: 'Claude',
    className:
      'bg-gradient-to-r from-amber-500 to-orange-600 text-white shadow-sm',
  },
  gemini: {
    label: 'Gemini',
    className:
      'bg-gradient-to-r from-purple-600 to-pink-600 text-white shadow-sm',
  },
};

export function ProviderCard({
  provider,
  selected,
  isRefreshing,
  boundProxyName,
  onSelect,
  onEdit,
  onOpenModels,
  onRefresh,
  onToggleEnabled,
  onDelete,
  onViewError,
  onClone,
  onSplitKeys,
}: ProviderCardProps) {
  const { tExt } = useExternalApiT();
  const [copied, setCopied] = useState(false);

  const validKeysCount = useMemo(
    () => provider.api_keys.filter((k) => k.key.trim().length > 0).length,
    [provider.api_keys],
  );

  const enabledKeysCount = useMemo(
    () => provider.api_keys.filter((k) => k.enabled && k.key.trim()).length,
    [provider.api_keys],
  );
  const totalKeysCount = provider.api_keys.length;
  const consoleUrl = useMemo(
    () => resolveProviderConsoleUrl(provider),
    [provider.console_url, provider.base_url],
  );
  const labeledKeys = useMemo(
    () =>
      provider.api_keys
        .map((k, idx) => ({
          id: k.id,
          idx: idx + 1,
          label: k.label?.trim() || '',
          enabled: k.enabled,
          tail: k.key.trim().slice(-4),
        }))
        .filter((item) => item.label.length > 0),
    [provider.api_keys],
  );
  const keysTooltip = useMemo(() => {
    if (provider.api_keys.length === 0) return tExt('card.noKeys');
    return provider.api_keys
      .map((k, idx) => {
        const state = k.enabled
          ? tExt('card.keyEnabled')
          : tExt('card.keyDisabled');
        const note = k.label?.trim() || tExt('card.keyNoRemark');
        const trimmed = k.key.trim();
        const mask = trimmed.length > 4 ? `...${trimmed.slice(-4)}` : '****';
        return `#${idx + 1} [${state}] ${note} (${mask})`;
      })
      .join('\n');
  }, [provider.api_keys, tExt]);

  const enabledModelsCount = useMemo(
    () => provider.models.filter((m) => m.enabled).length,
    [provider.models],
  );
  const exposedModelsCount = useMemo(
    () => provider.models.filter((m) => m.enabled && m.expose_in_list).length,
    [provider.models],
  );

  const protocolMeta = PROTOCOL_BADGE_MAP[provider.protocol];
  const isError = provider.status === 'error' && Boolean(provider.last_error);

  const egressLabel = useMemo(() => {
    if (provider.egress_mode === 'direct') return tExt('page.egressDirect');
    if (provider.egress_mode === 'bound_proxy') {
      return boundProxyName
        ? tExt('card.egressNode', { name: boundProxyName })
        : tExt('page.egressBound');
    }
    return tExt('page.egressInherit');
  }, [provider.egress_mode, boundProxyName, tExt]);

  const latencyPill = useMemo(() => {
    if (provider.last_latency_ms == null) {
      return {
        text: tExt('card.untested'),
        cls: 'bg-gray-100 dark:bg-base-200/70 text-gray-500 dark:text-gray-400 border-gray-200/70 dark:border-base-300',
      };
    }
    if (provider.last_latency_ms <= 600) {
      return {
        text: `${provider.last_latency_ms}ms`,
        cls: 'bg-emerald-50 dark:bg-emerald-950/35 text-emerald-700 dark:text-emerald-300 border-emerald-200/60 dark:border-emerald-800/50',
      };
    }
    if (provider.last_latency_ms <= 1500) {
      return {
        text: `${provider.last_latency_ms}ms`,
        cls: 'bg-amber-50 dark:bg-amber-950/35 text-amber-700 dark:text-amber-300 border-amber-200/60 dark:border-amber-800/50',
      };
    }
    return {
      text: `${provider.last_latency_ms}ms`,
      cls: 'bg-rose-50 dark:bg-rose-950/35 text-rose-700 dark:text-rose-300 border-rose-200/60 dark:border-rose-800/50',
    };
  }, [provider.last_latency_ms, tExt]);

  const handleCopyUrl = async (e: React.MouseEvent) => {
    e.stopPropagation();
    const ok = await copyToClipboard(provider.base_url);
    if (ok) {
      setCopied(true);
      showToast(tExt('card.copiedUrlToast'), 'success');
      setTimeout(() => setCopied(false), 1500);
    }
  };

  return (
    <motion.div
      whileHover={{ y: -2 }}
      transition={{ duration: 0.15 }}
      className={cn(
        'flex flex-col p-3 rounded-xl border transition-all hover:shadow-md',
        provider.enabled
          ? 'bg-white dark:bg-base-100 border-gray-200 dark:border-base-300'
          : 'bg-gray-50/60 dark:bg-base-100/60 border-gray-200/80 dark:border-base-300/70 opacity-75',
        isRefreshing && 'opacity-80',
      )}
    >
      {/* Header */}
      <div className="flex-none flex items-start gap-2.5 mb-2">
        <SelectionCheckbox
          checked={selected}
          disabled={isRefreshing}
          onChange={onSelect}
          ariaLabel={tExt('card.selectAria', { name: provider.name })}
          className="mt-0.5 -ml-1 shrink-0"
        />
        <div className="flex-1 min-w-0 flex flex-col gap-1.5">
          <div className="flex items-center gap-1.5 min-w-0">
            <h3
              className={cn(
                'font-semibold text-sm truncate flex-1 cursor-pointer hover:underline',
                provider.enabled
                  ? 'text-blue-700 dark:text-blue-400'
                  : 'text-gray-500 dark:text-gray-400',
              )}
              title={`${provider.name}\n${provider.base_url}`}
              onClick={onEdit}
            >
              {provider.name || provider.base_url}
            </h3>
            {consoleUrl && (
              <button
                type="button"
                onClick={async (e) => {
                  e.stopPropagation();
                  try {
                    await openExternalConsoleUrl(consoleUrl);
                  } catch (err) {
                    showToast(
                      tExt('card.openConsoleFailed', { err: String(err) }),
                      'error',
                    );
                  }
                }}
                className="p-1 rounded hover:bg-blue-50 dark:hover:bg-blue-950/30 text-gray-400 hover:text-blue-600 dark:hover:text-blue-400 transition-colors shrink-0"
                title={tExt('card.openConsoleTitle', { url: consoleUrl })}
              >
                <ExternalLink className="w-3.5 h-3.5" />
              </button>
            )}
            {validKeysCount >= 2 && onSplitKeys && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  onSplitKeys();
                }}
                className="p-1 rounded hover:bg-purple-50 dark:hover:bg-purple-950/30 text-gray-400 hover:text-purple-600 dark:hover:text-purple-400 transition-colors shrink-0"
                title={tExt('card.splitTitle')}
              >
                <Split className="w-3.5 h-3.5" />
              </button>
            )}
            <button
              type="button"
              onClick={handleCopyUrl}
              className="p-1 rounded hover:bg-gray-100 dark:hover:bg-base-200 text-gray-400 hover:text-blue-600 dark:hover:text-blue-400 transition-colors shrink-0"
              title={tExt('card.copyUrlTitle')}
            >
              {copied ? (
                <Check className="w-3.5 h-3.5 text-emerald-500" />
              ) : (
                <Copy className="w-3.5 h-3.5" />
              )}
            </button>
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onEdit();
              }}
              className="p-1 rounded hover:bg-indigo-50 dark:hover:bg-indigo-950/30 text-gray-400 hover:text-indigo-600 dark:hover:text-indigo-400 transition-colors shrink-0"
              title={tExt('card.editTitle')}
            >
              <Edit2 className="w-3.5 h-3.5" />
            </button>
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onDelete();
              }}
              className="p-1 rounded hover:bg-red-50 dark:hover:bg-red-950/30 text-gray-400 hover:text-red-600 dark:hover:text-red-400 transition-colors shrink-0"
              title={tExt('card.deleteTitle')}
            >
              <Trash2 className="w-3.5 h-3.5" />
            </button>
          </div>

          <div className="flex items-center justify-between w-full gap-2">
            <div className="flex items-center gap-1.5 flex-wrap">
              <span
                className={cn(
                  'px-1.5 py-0.5 rounded-md text-[9px] font-bold',
                  protocolMeta.className,
                )}
              >
                {protocolMeta.label}
              </span>
              <span className="px-1.5 py-0.5 rounded-md bg-sky-100 dark:bg-sky-900/40 text-sky-700 dark:text-sky-300 text-[9px] font-bold border border-sky-200/50 dark:border-sky-800/50">
                {egressLabel}
              </span>
              <span className="px-1.5 py-0.5 rounded-md bg-gray-100 dark:bg-white/10 text-gray-600 dark:text-gray-300 text-[9px] font-bold">
                {tExt('card.priorityLabel', { priority: provider.priority })}
              </span>
              {!provider.enabled && (
                <span className="px-1.5 py-0.5 rounded-md bg-orange-100 dark:bg-orange-900/40 text-orange-700 dark:text-orange-300 text-[9px] font-bold border border-orange-200/50">
                  {tExt('card.disabledBadge')}
                </span>
              )}
              {provider.model_prefix && (
                <span className="px-1.5 py-0.5 rounded-md bg-purple-100 dark:bg-purple-900/30 text-purple-700 dark:text-purple-300 text-[9px] font-bold border border-purple-200/50">
                  {tExt('card.prefixLabel', { prefix: provider.model_prefix })}
                </span>
              )}
              {provider.tags.slice(0, 2).map((tag, idx) => (
                <span
                  key={`${tag}-${idx}`}
                  className="inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-md bg-orange-100 dark:bg-orange-900/40 text-orange-700 dark:text-orange-300 text-[9px] font-bold border border-orange-200/50"
                >
                  <Tag className="w-2.5 h-2.5" />
                  {tag}
                </span>
              ))}
            </div>
            <span className="text-[10px] text-gray-400 dark:text-gray-500 font-mono shrink-0 whitespace-nowrap">
              {provider.last_check_at
                ? new Date(provider.last_check_at * 1000).toLocaleString([], {
                    month: '2-digit',
                    day: '2-digit',
                    hour: '2-digit',
                    minute: '2-digit',
                  })
                : tExt('card.unchecked')}
            </span>
          </div>
        </div>
      </div>

      {/* Base URL subtitle */}
      <div
        className="px-1 mb-2 text-[11px] font-mono text-gray-500 dark:text-gray-400 truncate"
        title={provider.base_url}
      >
        {provider.base_url}
      </div>

      {/* Health / Metrics 2x2 Grid (mirrors AccountCard quota pills) */}
      <div className="flex-1 px-1 mb-2">
        {isError ? (
          <div className="flex flex-wrap items-center justify-center gap-x-3 gap-y-1 py-4 text-center rounded-lg bg-red-50/40 dark:bg-red-950/15 border border-red-200/40 dark:border-red-900/30">
            <div className="flex items-center gap-1.5 text-red-600 dark:text-red-400">
              <AlertTriangle className="w-4 h-4" />
              <span className="text-[11px] font-bold">
                {tExt('card.probeError')}
              </span>
            </div>
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onViewError();
              }}
              className="text-[10px] text-blue-600 dark:text-blue-400 hover:underline font-medium"
            >
              {tExt('card.viewReason')}
            </button>
          </div>
        ) : (
          <div className="grid grid-cols-2 gap-2">
            <div
              className={cn(
                'flex items-center justify-between px-2.5 py-1.5 rounded-lg border text-[11px] font-semibold',
                latencyPill.cls,
              )}
            >
              <span className="inline-flex items-center gap-1">
                <Activity className="w-3 h-3" />
                {tExt('card.latencyLabel')}
              </span>
              <span className="font-mono">{latencyPill.text}</span>
            </div>

            <div
              title={keysTooltip}
              className={cn(
                'flex items-center justify-between px-2.5 py-1.5 rounded-lg border text-[11px] font-semibold',
                enabledKeysCount > 0
                  ? 'bg-emerald-50 dark:bg-emerald-950/35 text-emerald-700 dark:text-emerald-300 border-emerald-200/60 dark:border-emerald-800/50'
                  : 'bg-rose-50 dark:bg-rose-950/35 text-rose-700 dark:text-rose-300 border-rose-200/60 dark:border-rose-800/50',
              )}
            >
              <span className="inline-flex items-center gap-1">
                <KeyRound className="w-3 h-3" />
                Keys
              </span>
              <span className="font-mono">
                {enabledKeysCount}/{totalKeysCount}
              </span>
            </div>

            <div className="flex items-center justify-between gap-1 px-2.5 py-1.5 rounded-lg border bg-emerald-50/70 dark:bg-emerald-950/25 text-emerald-700 dark:text-emerald-300 border-emerald-200/50 dark:border-emerald-800/40 text-[11px] font-semibold whitespace-nowrap">
              <span className="inline-flex items-center gap-1 shrink-0">
                <Layers className="w-3 h-3" />
                {tExt('card.modelsLabel')}
              </span>
              <span className="font-mono shrink-0">
                {tExt('card.modelsValue', {
                  enabled: enabledModelsCount,
                  exposed: exposedModelsCount,
                })}
              </span>
            </div>

            <div className="flex items-center justify-between gap-1 px-2.5 py-1.5 rounded-lg border bg-blue-50/70 dark:bg-blue-950/25 text-blue-700 dark:text-blue-300 border-blue-200/50 dark:border-blue-800/40 text-[11px] font-semibold whitespace-nowrap">
              <span className="inline-flex items-center gap-1 shrink-0">
                <Globe className="w-3 h-3" />
                {tExt('card.egressLabel')}
              </span>
              <span className="truncate max-w-[78px]">{egressLabel}</span>
            </div>
          </div>
        )}

        {(labeledKeys.length > 0 || (validKeysCount >= 2 && onSplitKeys)) && (
          <div
            className="mt-2 flex items-center justify-between gap-1 flex-wrap"
            title={keysTooltip}
          >
            <div className="flex items-center gap-1 flex-wrap min-w-0">
              {labeledKeys.slice(0, 3).map((item) => (
                <span
                  key={item.id}
                  className={cn(
                    'inline-flex items-center gap-1 px-1.5 py-0.5 rounded text-[10px] border max-w-[115px] truncate',
                    item.enabled
                      ? 'bg-gray-50 dark:bg-base-200/70 text-gray-700 dark:text-gray-300 border-gray-200/80 dark:border-base-300'
                      : 'bg-gray-100/60 dark:bg-base-200/30 text-gray-400 dark:text-gray-500 border-gray-200/50 line-through',
                  )}
                >
                  <span className="font-mono text-[9px] text-gray-400">
                    #{item.idx}
                  </span>
                  <span className="truncate">{item.label}</span>
                </span>
              ))}
              {labeledKeys.length > 3 && (
                <span className="text-[10px] text-gray-400 dark:text-gray-500 px-1">
                  +{labeledKeys.length - 3}
                </span>
              )}
            </div>
            {validKeysCount >= 2 && onSplitKeys && (
              <button
                type="button"
                onClick={(e) => {
                  e.stopPropagation();
                  onSplitKeys();
                }}
                className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded text-[10px] font-medium bg-purple-50 hover:bg-purple-100 dark:bg-purple-950/35 dark:hover:bg-purple-900/45 text-purple-700 dark:text-purple-300 border border-purple-200/70 dark:border-purple-800/50 transition-colors shrink-0"
                title={tExt('card.splitStandaloneTitle')}
              >
                <Split className="w-2.5 h-2.5" />
                {tExt('card.splitStandalone')}
              </button>
            )}
          </div>
        )}
      </div>

      {/* Footer 2x2 Action Buttons */}
      <div className="grid grid-cols-2 gap-1.5 w-full pt-2 pb-1 border-t border-gray-100 dark:border-base-200">
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onOpenModels();
          }}
          className="flex items-center justify-center gap-1.5 px-2 py-1.5 rounded-lg text-xs font-medium transition-all bg-blue-50 hover:bg-blue-100 dark:bg-blue-950/30 dark:hover:bg-blue-900/40 text-blue-700 dark:text-blue-300 border border-blue-200/70 dark:border-blue-800/50"
        >
          <Sliders className="w-3.5 h-3.5" />
          <span>{tExt('card.configModels')}</span>
        </button>

        <button
          type="button"
          disabled={isRefreshing || !provider.enabled}
          onClick={(e) => {
            e.stopPropagation();
            onRefresh();
          }}
          className={cn(
            'flex items-center justify-center gap-1.5 px-2 py-1.5 rounded-lg text-xs font-medium transition-all',
            isRefreshing || !provider.enabled
              ? 'bg-gray-100 dark:bg-base-200 text-gray-400 dark:text-gray-600 cursor-not-allowed'
              : 'bg-gray-50 hover:bg-emerald-50 dark:bg-base-200/50 dark:hover:bg-emerald-900/30 text-gray-700 dark:text-gray-300 hover:text-emerald-600 dark:hover:text-emerald-400 border border-gray-200/60 dark:border-base-300',
          )}
        >
          <RefreshCw className={cn('w-3.5 h-3.5', isRefreshing && 'animate-spin')} />
          <span>{tExt('card.healthCheck')}</span>
        </button>

        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onToggleEnabled();
          }}
          className={cn(
            'flex items-center justify-center gap-1.5 px-2 py-1.5 rounded-lg text-xs font-medium transition-all',
            provider.enabled
              ? 'bg-emerald-50 hover:bg-emerald-100 dark:bg-emerald-950/30 dark:hover:bg-emerald-900/40 text-emerald-700 dark:text-emerald-300 border border-emerald-200/80 dark:border-emerald-800/50'
              : 'bg-amber-50 hover:bg-amber-100 dark:bg-amber-950/30 dark:hover:bg-amber-900/40 text-amber-700 dark:text-amber-300 border border-amber-200/80 dark:border-amber-800/50',
          )}
        >
          <Power className="w-3.5 h-3.5" />
          <span>{provider.enabled ? tExt('card.disableAction') : tExt('card.enableAction')}</span>
        </button>

        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            onClone();
          }}
          className="flex items-center justify-center gap-1.5 px-2 py-1.5 rounded-lg text-xs font-medium transition-all bg-gray-50 hover:bg-indigo-50 dark:bg-base-200/50 dark:hover:bg-indigo-900/30 text-gray-700 dark:text-gray-300 hover:text-indigo-600 dark:hover:text-indigo-400 border border-gray-200/60 dark:border-base-300"
          title={tExt('card.cloneTitle')}
        >
          <Copy className="w-3.5 h-3.5" />
          <span>{tExt('card.cloneAction')}</span>
        </button>
      </div>
    </motion.div>
  );
}
