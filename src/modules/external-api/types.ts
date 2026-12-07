export type ExternalProtocol =
  | 'openai_chat'
  | 'openai_responses'
  | 'anthropic'
  | 'gemini';

export type EgressProxyMode = 'inherit' | 'bound_proxy' | 'direct';

export interface ExternalApiKey {
  id: string;
  key: string;
  label?: string | null;
  enabled: boolean;
}

export interface ExternalModelEntry {
  alias: string;
  upstream_model: string;
  enabled: boolean;
  expose_in_list: boolean;
  priority_override?: number | null;
  max_tokens_override?: number | null;
  timeout_secs?: number | null;
}

export interface ExternalProvider {
  id: string;
  name: string;
  enabled: boolean;
  protocol: ExternalProtocol;
  base_url: string;
  console_url?: string | null;
  api_keys: ExternalApiKey[];
  egress_mode: EgressProxyMode;
  bound_proxy_id?: string | null;
  custom_headers: Record<string, string>;
  timeout_secs?: number | null;
  priority: number;
  weight: number;
  model_prefix?: string | null;
  models: ExternalModelEntry[];
  tags: string[];
  last_check_at?: number | null;
  last_latency_ms?: number | null;
  last_error?: string | null;
  status: string;
}

export interface ModelRouteTarget {
  target: string; // "native" | "provider:<provider_id>"
  priority: number;
  enabled: boolean;
}

export interface ModelPriorityRule {
  model: string;
  targets: ModelRouteTarget[];
  fallback_on_error: boolean;
}

export interface ExternalApiConfig {
  enabled: boolean;
  default_native_priority: number;
  default_fallback_on_error: boolean;
  providers: ExternalProvider[];
  model_priorities: ModelPriorityRule[];
}

export interface ProviderHealthResult {
  provider_id: string;
  ok: boolean;
  status: string;
  latency_ms: number;
  models: string[];
  model_count: number;
  error?: string | null;
  checked_at: number;
}

export interface ModelTestResult {
  ok: boolean;
  status_code?: number | null;
  latency_ms: number;
  preview?: string | null;
  error?: string | null;
}

export interface ProviderPreset {
  id: string;
  name: string;
  protocol: ExternalProtocol;
  base_url: string;
  console_url?: string;
  egress_mode?: EgressProxyMode;
  model_prefix?: string;
  tags: string[];
  default_models: ExternalModelEntry[];
}

export function isLocalEndpointUrl(rawUrl: string): boolean {
  const trimmed = rawUrl.trim();
  if (!trimmed) return false;
  const withScheme = trimmed.includes('://') ? trimmed : `http://${trimmed}`;
  try {
    const parsed = new URL(withScheme);
    const host = parsed.hostname.replace(/^\[|\]$/g, '').toLowerCase();
    return (
      host === 'localhost' ||
      host === '127.0.0.1' ||
      host === '::1' ||
      host === '0.0.0.0' ||
      host === 'host.docker.internal'
    );
  } catch {
    return false;
  }
}

export const EXTERNAL_PROVIDER_PRESETS: ProviderPreset[] = [
  {
    id: 'google_ai_studio',
    name: 'Google AI Studio',
    protocol: 'gemini',
    base_url: 'https://generativelanguage.googleapis.com/v1beta',
    console_url: 'https://aistudio.google.com/app/apikey',
    tags: ['官方', 'AI Studio', 'Gemini'],
    default_models: [
      {
        alias: 'gemini-2.5-pro',
        upstream_model: 'gemini-2.5-pro',
        enabled: true,
        expose_in_list: true,
      },
      {
        alias: 'gemini-2.5-flash',
        upstream_model: 'gemini-2.5-flash',
        enabled: true,
        expose_in_list: true,
      },
    ],
  },
  {
    id: 'lmstudio',
    name: 'LM Studio (本地)',
    protocol: 'openai_chat',
    base_url: 'http://127.0.0.1:1234/v1',
    egress_mode: 'direct',
    tags: ['本地', 'LM Studio'],
    default_models: [],
  },
  {
    id: 'ollama',
    name: 'Ollama (本地)',
    protocol: 'openai_chat',
    base_url: 'http://127.0.0.1:11434/v1',
    egress_mode: 'direct',
    tags: ['本地', 'Ollama'],
    default_models: [],
  },
  {
    id: 'openrouter',
    name: 'OpenRouter',
    protocol: 'openai_chat',
    base_url: 'https://openrouter.ai/api/v1',
    console_url: 'https://openrouter.ai/keys',
    tags: ['聚合', 'OpenRouter'],
    default_models: [
      {
        alias: 'anthropic/claude-sonnet-4.5',
        upstream_model: 'anthropic/claude-sonnet-4.5',
        enabled: true,
        expose_in_list: true,
      },
      {
        alias: 'openai/gpt-4o',
        upstream_model: 'openai/gpt-4o',
        enabled: true,
        expose_in_list: true,
      },
    ],
  },
  {
    id: 'deepseek',
    name: 'DeepSeek 官方',
    protocol: 'openai_chat',
    base_url: 'https://api.deepseek.com/v1',
    console_url: 'https://platform.deepseek.com/api_keys',
    tags: ['官方', 'DeepSeek'],
    default_models: [
      {
        alias: 'deepseek-chat',
        upstream_model: 'deepseek-chat',
        enabled: true,
        expose_in_list: true,
      },
      {
        alias: 'deepseek-reasoner',
        upstream_model: 'deepseek-reasoner',
        enabled: true,
        expose_in_list: true,
      },
    ],
  },
  {
    id: 'siliconflow',
    name: '硅基流动 (SiliconFlow)',
    protocol: 'openai_chat',
    base_url: 'https://api.siliconflow.cn/v1',
    console_url: 'https://cloud.siliconflow.cn/account/ak',
    tags: ['国内', 'SiliconFlow'],
    default_models: [
      {
        alias: 'deepseek-ai/DeepSeek-V3',
        upstream_model: 'deepseek-ai/DeepSeek-V3',
        enabled: true,
        expose_in_list: true,
      },
    ],
  },
  {
    id: 'newapi',
    name: '自建 NewAPI / OneAPI',
    protocol: 'openai_chat',
    base_url: 'https://your-gateway.example.com/v1',
    tags: ['中转站'],
    default_models: [],
  },
  {
    id: 'anthropic',
    name: 'Anthropic Claude 官方',
    protocol: 'anthropic',
    base_url: 'https://api.anthropic.com/v1',
    console_url: 'https://console.anthropic.com/settings/keys',
    tags: ['官方', 'Claude'],
    default_models: [
      {
        alias: 'claude-sonnet-4-6',
        upstream_model: 'claude-sonnet-4-6',
        enabled: true,
        expose_in_list: true,
      },
    ],
  },
  {
    id: 'gemini',
    name: 'Google Gemini 官方',
    protocol: 'gemini',
    base_url: 'https://generativelanguage.googleapis.com/v1beta',
    console_url: 'https://aistudio.google.com/app/apikey',
    tags: ['官方', 'Gemini'],
    default_models: [
      {
        alias: 'gemini-2.5-pro',
        upstream_model: 'gemini-2.5-pro',
        enabled: true,
        expose_in_list: true,
      },
    ],
  },
];

export const DEFAULT_EXTERNAL_API_CONFIG: ExternalApiConfig = {
  enabled: false,
  default_native_priority: 100,
  default_fallback_on_error: true,
  providers: [],
  model_priorities: [],
};

export function createEmptyProvider(): ExternalProvider {
  const uid =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().replace(/-/g, '')
      : `${Date.now()}${Math.random().toString(16).slice(2, 10)}`;
  return {
    id: `ext_${uid.slice(0, 16)}`,
    name: '',
    enabled: true,
    protocol: 'openai_chat',
    base_url: '',
    console_url: null,
    api_keys: [],
    egress_mode: 'inherit',
    bound_proxy_id: null,
    custom_headers: {},
    timeout_secs: null,
    priority: 50,
    weight: 1,
    model_prefix: null,
    models: [],
    tags: [],
    last_check_at: null,
    last_latency_ms: null,
    last_error: null,
    status: 'unknown',
  };
}

export function createApiKeyItem(key: string, label?: string): ExternalApiKey {
  const uid =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().replace(/-/g, '')
      : `${Date.now()}${Math.random().toString(16).slice(2, 10)}`;
  return {
    id: `key_${uid.slice(0, 12)}`,
    key: key.trim(),
    label: label?.trim() || null,
    enabled: true,
  };
}

export function previewEndpointUrl(baseUrl: string, protocol: ExternalProtocol): string {
  const trimmed = baseUrl.trim().replace(/\/+$/, '');
  if (!trimmed) return '';
  let hasPath = false;
  try {
    const u = new URL(trimmed);
    hasPath = u.pathname.replace(/^\/+|\/+$/g, '').length > 0;
  } catch {
    hasPath = false;
  }
  switch (protocol) {
    case 'openai_chat':
      if (trimmed.endsWith('/chat/completions')) return trimmed;
      return hasPath ? `${trimmed}/chat/completions` : `${trimmed}/v1/chat/completions`;
    case 'openai_responses':
      if (trimmed.endsWith('/responses')) return trimmed;
      return hasPath ? `${trimmed}/responses` : `${trimmed}/v1/responses`;
    case 'anthropic':
      if (trimmed.endsWith('/messages')) return trimmed;
      return hasPath ? `${trimmed}/messages` : `${trimmed}/v1/messages`;
    case 'gemini':
      if (trimmed.endsWith('/models')) return `${trimmed}/{model}:generateContent`;
      return hasPath
        ? `${trimmed}/models/{model}:generateContent`
        : `${trimmed}/v1beta/models/{model}:generateContent`;
  }
}

const KNOWN_CONSOLE_BY_HOST: Array<[string, string]> = [
  ['generativelanguage.googleapis.com', 'https://aistudio.google.com/app/apikey'],
  ['aistudio.google.com', 'https://aistudio.google.com/app/apikey'],
  ['openrouter.ai', 'https://openrouter.ai/keys'],
  ['api.deepseek.com', 'https://platform.deepseek.com/api_keys'],
  ['api.siliconflow.cn', 'https://cloud.siliconflow.cn/account/ak'],
  ['api.anthropic.com', 'https://console.anthropic.com/settings/keys'],
];

export function resolveProviderConsoleUrl(
  provider: Pick<ExternalProvider, 'console_url' | 'base_url'>,
): string | null {
  const explicit = provider.console_url?.trim();
  if (explicit) {
    return explicit.includes('://') ? explicit : `https://${explicit}`;
  }
  const base = provider.base_url.trim();
  if (!base) return null;
  try {
    const parsed = new URL(base.includes('://') ? base : `https://${base}`);
    const host = parsed.hostname.toLowerCase();
    for (const [pattern, targetUrl] of KNOWN_CONSOLE_BY_HOST) {
      if (host === pattern || host.endsWith(`.${pattern}`)) {
        return targetUrl;
      }
    }
  } catch {
    return null;
  }
  return null;
}

export async function openExternalConsoleUrl(rawUrl: string): Promise<void> {
  const trimmed = rawUrl.trim();
  if (!trimmed) return;
  const candidate = trimmed.includes('://') ? trimmed : `https://${trimmed}`;
  let parsed: URL;
  try {
    parsed = new URL(candidate);
  } catch {
    throw new Error(`无效网址：${rawUrl}`);
  }
  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    throw new Error('仅支持 http 或 https 网址');
  }
  const normalized = parsed.toString();
  try {
    const { openUrl } = await import('@tauri-apps/plugin-opener');
    await openUrl(normalized);
  } catch {
    window.open(normalized, '_blank', 'noopener,noreferrer');
  }
}

function normalizeEndpointKey(baseUrl: string): string {
  return baseUrl.trim().replace(/\/+$/, '').toLowerCase();
}

export function splitProviderByKeys(
  provider: ExternalProvider,
  modelPriorities: ModelPriorityRule[],
): {
  providers: ExternalProvider[];
  modelPriorities: ModelPriorityRule[];
} {
  const validKeys = (provider.api_keys || []).filter(
    (k) => (k.key || '').trim().length > 0,
  );
  if (validKeys.length < 2) {
    return { providers: [provider], modelPriorities: modelPriorities || [] };
  }

  const baseName =
    (provider.name || '').trim() || (provider.base_url || '').trim();
  const splitProviders: ExternalProvider[] = validKeys.map((keyItem, idx) => {
    const remark = keyItem.label?.trim();
    const id = idx === 0 ? provider.id : createEmptyProvider().id;
    return {
      ...provider,
      id,
      name: remark ? `${baseName} · ${remark}` : `${baseName} #${idx + 1}`,
      enabled: provider.enabled && keyItem.enabled,
      api_keys: [
        {
          ...keyItem,
          key: (keyItem.key || '').trim(),
          label: remark || null,
          enabled: true,
        },
      ],
      custom_headers: { ...(provider.custom_headers || {}) },
      models: (provider.models || []).map((m) => ({ ...m })),
      tags: [...(provider.tags || [])],
      status: 'unknown',
      last_check_at: null,
      last_latency_ms: null,
      last_error: null,
    };
  });

  const newIds = splitProviders.slice(1).map((p) => p.id);
  const targetKey = `provider:${provider.id}`;
  const nextPriorities = (modelPriorities || []).map((rule) => {
    const matched = rule.targets.find((t) => t.target === targetKey);
    if (!matched) return rule;
    const existingTargets = new Set(rule.targets.map((t) => t.target));
    const appended = newIds
      .filter((id) => !existingTargets.has(`provider:${id}`))
      .map((id) => ({
        target: `provider:${id}`,
        priority: matched.priority,
        enabled: matched.enabled,
      }));
    return {
      ...rule,
      targets: [...rule.targets, ...appended],
    };
  });

  return { providers: splitProviders, modelPriorities: nextPriorities };
}

export function canMergeSameEndpointProviders(
  providers: ExternalProvider[],
  selectedIds: Set<string>,
): boolean {
  if (selectedIds.size < 2) return false;
  const selected = providers.filter((p) => selectedIds.has(p.id));
  if (selected.length < 2) return false;
  const firstProtocol = selected[0].protocol;
  const firstEndpoint = normalizeEndpointKey(selected[0].base_url);
  if (!firstEndpoint) return false;
  return selected.every(
    (p) =>
      p.protocol === firstProtocol &&
      normalizeEndpointKey(p.base_url) === firstEndpoint,
  );
}

export function mergeSameEndpointProviders(
  allProviders: ExternalProvider[],
  selectedIds: Set<string>,
  modelPriorities: ModelPriorityRule[],
): {
  providers: ExternalProvider[];
  modelPriorities: ModelPriorityRule[];
  mergedName: string;
  mergedKeyCount: number;
} | null {
  if (!canMergeSameEndpointProviders(allProviders, selectedIds)) {
    return null;
  }

  const selected = allProviders.filter((p) => selectedIds.has(p.id));
  const primary = selected[0];
  const removedIds = new Set(selected.slice(1).map((p) => p.id));

  // 如果主卡片是拆分命名 ("xxx · 备注" 或 "xxx #1")，尝试还原公共前缀名
  const rawBaseName =
    (primary.name || '').trim() || (primary.base_url || '').trim();
  const baseName = rawBaseName.split(' · ')[0].replace(/\s+#\d+$/, '').trim() || rawBaseName;

  const seenKeys = new Set<string>();
  const mergedKeys: ExternalApiKey[] = [];
  for (const p of selected) {
    const pName = (p.name || '').trim();
    const derivedNameRemark = pName.includes(' · ')
      ? pName.split(' · ').slice(1).join(' · ').trim()
      : '';
    for (const k of p.api_keys || []) {
      const trimmedKey = (k.key || '').trim();
      if (!trimmedKey || seenKeys.has(trimmedKey)) continue;
      seenKeys.add(trimmedKey);
      const effectiveLabel =
        k.label?.trim() ||
        derivedNameRemark ||
        (pName && pName !== baseName ? pName : '');
      mergedKeys.push({
        ...k,
        key: trimmedKey,
        label: effectiveLabel || null,
        enabled: p.enabled && k.enabled,
      });
    }
  }

  const seenModels = new Set<string>();
  const mergedModels: ExternalModelEntry[] = [];
  for (const p of selected) {
    for (const m of p.models || []) {
      const aliasKey = (m.alias || '').trim();
      if (!aliasKey || seenModels.has(aliasKey)) continue;
      seenModels.add(aliasKey);
      mergedModels.push({ ...m });
    }
  }

  const mergedTags = Array.from(
    new Set(selected.flatMap((p) => p.tags || []).filter(Boolean)),
  );
  const mergedHeaders = selected.reduce<Record<string, string>>(
    (acc, p) => ({ ...(p.custom_headers || {}), ...acc }),
    {},
  );

  const mergedPrimary: ExternalProvider = {
    ...primary,
    name: baseName,
    enabled: selected.some((p) => p.enabled),
    console_url:
      primary.console_url ||
      selected.find((p) => p.console_url?.trim())?.console_url ||
      null,
    api_keys: mergedKeys,
    models: mergedModels,
    tags: mergedTags,
    custom_headers: mergedHeaders,
  };

  const nextProviders = allProviders
    .filter((p) => !removedIds.has(p.id))
    .map((p) => (p.id === primary.id ? mergedPrimary : p));

  const removedTargets = new Set(
    Array.from(removedIds).map((id) => `provider:${id}`),
  );
  const nextPriorities = modelPriorities.map((rule) => ({
    ...rule,
    targets: rule.targets.filter((t) => !removedTargets.has(t.target)),
  }));

  return {
    providers: nextProviders,
    modelPriorities: nextPriorities,
    mergedName: baseName,
    mergedKeyCount: mergedKeys.length,
  };
}
