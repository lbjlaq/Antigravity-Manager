import type { ProxyEntry, ProxyPoolConfig } from '../../types/config';

export function mergeProxyHealthStats(
    latestConfig: ProxyPoolConfig,
    liveProxies: ProxyEntry[],
): { config: ProxyPoolConfig; hasChanges: boolean } {
    const currentProxies = Array.isArray(latestConfig.proxies) ? latestConfig.proxies : [];
    const liveMap = new Map(liveProxies.map(p => [p.id, p]));

    let hasChanges = false;
    const updatedProxies = currentProxies.map(p => {
        const live = liveMap.get(p.id);
        if (
            live &&
            (live.is_healthy !== p.is_healthy ||
                live.latency !== p.latency ||
                live.last_check_time !== p.last_check_time)
        ) {
            hasChanges = true;
            return {
                ...p,
                is_healthy: live.is_healthy,
                latency: live.latency,
                last_check_time: live.last_check_time,
            };
        }
        return p;
    });

    if (!hasChanges) {
        return { config: latestConfig, hasChanges: false };
    }

    return {
        config: {
            ...latestConfig,
            proxies: updatedProxies,
        },
        hasChanges: true,
    };
}

export function normalizeHealthCheckInterval(rawValue: string, fallback = 60): number {
    const safeFallback =
        Number.isFinite(fallback) && Math.trunc(fallback) >= 1 ? Math.trunc(fallback) : 60;
    const parsed = Number.parseInt(rawValue.trim(), 10);
    if (!Number.isFinite(parsed) || parsed < 1) {
        return safeFallback;
    }
    return parsed;
}
