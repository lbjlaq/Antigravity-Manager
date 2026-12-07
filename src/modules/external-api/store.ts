import { create } from 'zustand';
import { request as invoke } from '../../utils/request';
import {
  DEFAULT_EXTERNAL_API_CONFIG,
  ExternalApiConfig,
  ExternalProvider,
  ModelPriorityRule,
  ModelTestResult,
  ProviderHealthResult,
} from './types';

interface ExternalApiState {
  config: ExternalApiConfig;
  loaded: boolean;
  loading: boolean;
  saving: boolean;
  refreshingIds: Set<string>;
  error: string | null;

  fetchConfig: () => Promise<ExternalApiConfig>;
  saveConfig: (next: ExternalApiConfig) => Promise<ExternalApiConfig>;
  setModuleEnabled: (enabled: boolean) => Promise<ExternalApiConfig>;
  upsertProvider: (provider: ExternalProvider) => Promise<ExternalApiConfig>;
  deleteProviders: (ids: string[]) => Promise<ExternalApiConfig>;
  toggleProviderEnabled: (id: string, enabled: boolean) => Promise<ExternalApiConfig>;
  batchToggleProviders: (ids: string[], enabled: boolean) => Promise<ExternalApiConfig>;
  saveModelPriorities: (
    rules: ModelPriorityRule[],
    defaultNativePriority: number,
    defaultFallbackOnError: boolean,
  ) => Promise<ExternalApiConfig>;
  checkProviderHealth: (
    arg: { provider?: ExternalProvider; providerId?: string },
  ) => Promise<ProviderHealthResult>;
  checkAllProviders: () => Promise<ProviderHealthResult[]>;
  fetchUpstreamModels: (
    arg: { provider?: ExternalProvider; providerId?: string },
  ) => Promise<string[]>;
  testModel: (
    arg: { provider?: ExternalProvider; providerId?: string; model: string },
  ) => Promise<ModelTestResult>;
}

export const useExternalApiStore = create<ExternalApiState>((set, get) => ({
  config: DEFAULT_EXTERNAL_API_CONFIG,
  loaded: false,
  loading: false,
  saving: false,
  refreshingIds: new Set<string>(),
  error: null,

  fetchConfig: async () => {
    set({ loading: true, error: null });
    try {
      const data = await invoke<ExternalApiConfig>('get_external_api_config');
      const normalized: ExternalApiConfig = {
        ...DEFAULT_EXTERNAL_API_CONFIG,
        ...data,
        providers: data?.providers || [],
        model_priorities: data?.model_priorities || [],
      };
      set({ config: normalized, loaded: true, loading: false });
      return normalized;
    } catch (err) {
      set({ error: String(err), loading: false });
      throw err;
    }
  },

  saveConfig: async (next: ExternalApiConfig) => {
    set({ saving: true, error: null });
    try {
      const saved = await invoke<ExternalApiConfig>('save_external_api_config', {
        config: next,
      });
      set({ config: saved, loaded: true, saving: false });
      return saved;
    } catch (err) {
      set({ error: String(err), saving: false });
      throw err;
    }
  },

  setModuleEnabled: async (enabled: boolean) => {
    const latest = await get().fetchConfig().catch(() => get().config);
    return await get().saveConfig({
      ...latest,
      enabled,
    });
  },

  upsertProvider: async (provider: ExternalProvider) => {
    const cur = get().config;
    const exists = cur.providers.some((p) => p.id === provider.id);
    const providers = exists
      ? cur.providers.map((p) => (p.id === provider.id ? provider : p))
      : [...cur.providers, provider];
    return await get().saveConfig({ ...cur, providers });
  },

  deleteProviders: async (ids: string[]) => {
    const idSet = new Set(ids);
    const cur = get().config;
    const providers = cur.providers.filter((p) => !idSet.has(p.id));
    // 清理被删渠道在优先级规则中的残留引用
    const targetPrefixSet = new Set(ids.map((id) => `provider:${id}`));
    const model_priorities = cur.model_priorities.map((rule) => ({
      ...rule,
      targets: rule.targets.filter((t) => !targetPrefixSet.has(t.target)),
    }));
    return await get().saveConfig({ ...cur, providers, model_priorities });
  },

  toggleProviderEnabled: async (id: string, enabled: boolean) => {
    const cur = get().config;
    const providers = cur.providers.map((p) =>
      p.id === id ? { ...p, enabled } : p,
    );
    return await get().saveConfig({ ...cur, providers });
  },

  batchToggleProviders: async (ids: string[], enabled: boolean) => {
    const idSet = new Set(ids);
    const cur = get().config;
    const providers = cur.providers.map((p) =>
      idSet.has(p.id) ? { ...p, enabled } : p,
    );
    return await get().saveConfig({ ...cur, providers });
  },

  saveModelPriorities: async (
    rules: ModelPriorityRule[],
    defaultNativePriority: number,
    defaultFallbackOnError: boolean,
  ) => {
    const cur = get().config;
    return await get().saveConfig({
      ...cur,
      default_native_priority: defaultNativePriority,
      default_fallback_on_error: defaultFallbackOnError,
      model_priorities: rules,
    });
  },

  checkProviderHealth: async ({ provider, providerId }) => {
    const trackId = providerId || provider?.id || '';
    if (trackId) {
      set((s) => {
        const next = new Set(s.refreshingIds);
        next.add(trackId);
        return { refreshingIds: next };
      });
    }
    try {
      const res = await invoke<ProviderHealthResult>(
        'check_external_provider_health',
        {
          provider: provider || null,
          providerId: providerId || null,
        },
      );
      if (res.provider_id) {
        set((s) => ({
          config: {
            ...s.config,
            providers: s.config.providers.map((p) =>
              p.id === res.provider_id
                ? {
                    ...p,
                    status: res.status,
                    last_latency_ms: res.latency_ms,
                    last_check_at: res.checked_at,
                    last_error: res.error || null,
                  }
                : p,
            ),
          },
        }));
      }
      return res;
    } finally {
      if (trackId) {
        set((s) => {
          const next = new Set(s.refreshingIds);
          next.delete(trackId);
          return { refreshingIds: next };
        });
      }
    }
  },

  checkAllProviders: async () => {
    const enabledIds = get()
      .config.providers.filter((p) => p.enabled)
      .map((p) => p.id);
    set({ refreshingIds: new Set(enabledIds) });
    try {
      const results = await invoke<ProviderHealthResult[]>(
        'check_all_external_providers',
      );
      const map = new Map(results.map((r) => [r.provider_id, r]));
      set((s) => ({
        config: {
          ...s.config,
          providers: s.config.providers.map((p) => {
            const res = map.get(p.id);
            if (!res) return p;
            return {
              ...p,
              status: res.status,
              last_latency_ms: res.latency_ms,
              last_check_at: res.checked_at,
              last_error: res.error || null,
            };
          }),
        },
      }));
      return results;
    } finally {
      set({ refreshingIds: new Set() });
    }
  },

  fetchUpstreamModels: async ({ provider, providerId }) => {
    return await invoke<string[]>('fetch_external_provider_models', {
      provider: provider || null,
      providerId: providerId || null,
    });
  },

  testModel: async ({ provider, providerId, model }) => {
    return await invoke<ModelTestResult>('test_external_provider_model', {
      provider: provider || null,
      providerId: providerId || null,
      model,
    });
  },
}));
