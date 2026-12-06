import type { ProxyConfig } from '../types/config';

/**
 * Pure immutable helpers for updating `custom_mapping` and
 * `custom_mapping_expose` against the latest confirmed `ProxyConfig`.
 */
export function applyModelMappingEntry(
    proxy: ProxyConfig,
    key: string,
    value: string,
    expose?: boolean
): ProxyConfig {
    const trimmedKey = key.trim();
    const customMapping = { ...(proxy.custom_mapping || {}), [trimmedKey]: value };
    const customMappingExpose = { ...(proxy.custom_mapping_expose || {}) };

    if (expose !== undefined) {
        customMappingExpose[trimmedKey] = expose;
    } else if (!(trimmedKey in customMappingExpose)) {
        // Default expose: wildcard or auto: rules stay hidden (false), exact rules default to public (true)
        const isAuto = value.startsWith('auto:');
        customMappingExpose[trimmedKey] = !trimmedKey.includes('*') && !isAuto;
    }

    return {
        ...proxy,
        custom_mapping: customMapping,
        custom_mapping_expose: customMappingExpose,
    };
}

/**
 * Toggles the expose visibility of an existing mapping entry, or returns `null`
 * if the entry no longer exists on the latest config.
 */
export function toggleModelMappingExpose(
    proxy: ProxyConfig,
    key: string
): ProxyConfig | null {
    if (!proxy.custom_mapping || !(key in proxy.custom_mapping)) {
        return null;
    }

    const currentExpose = proxy.custom_mapping_expose?.[key];
    const val = proxy.custom_mapping[key] || '';
    const isAuto = val.startsWith('auto:');
    const effectiveCurrent =
        currentExpose !== undefined ? currentExpose : !key.includes('*') && !isAuto;

    return {
        ...proxy,
        custom_mapping_expose: {
            ...(proxy.custom_mapping_expose || {}),
            [key]: !effectiveCurrent,
        },
    };
}

export function removeModelMappingEntry(proxy: ProxyConfig, key: string): ProxyConfig {
    const customMapping = { ...(proxy.custom_mapping || {}) };
    delete customMapping[key];
    const customMappingExpose = { ...(proxy.custom_mapping_expose || {}) };
    delete customMappingExpose[key];

    return {
        ...proxy,
        custom_mapping: customMapping,
        custom_mapping_expose: customMappingExpose,
    };
}

export function mergeModelMappingPreset(
    proxy: ProxyConfig,
    mappings: Record<string, string | undefined>
): ProxyConfig {
    const customMapping = { ...(proxy.custom_mapping || {}) };
    for (const [key, value] of Object.entries(mappings)) {
        if (typeof value === 'string') {
            customMapping[key] = value;
        }
    }
    return {
        ...proxy,
        custom_mapping: customMapping,
    };
}

export function resetModelMappingToDefaults(
    proxy: ProxyConfig,
    defaultMapping: Record<string, string>,
    defaultExpose: Record<string, boolean>,
    builtinVersion = 2
): ProxyConfig {
    return {
        ...proxy,
        custom_mapping: { ...defaultMapping },
        custom_mapping_expose: { ...defaultExpose },
        builtin_mapping_version: builtinVersion,
    };
}
