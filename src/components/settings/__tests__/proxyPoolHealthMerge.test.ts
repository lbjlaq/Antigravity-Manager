import type { ProxyEntry, ProxyPoolConfig } from '../../../types/config';
import {
    mergeProxyHealthStats,
    normalizeHealthCheckInterval,
} from '../proxyPoolHealthMerge';

function assert(condition: boolean, message: string): void {
    if (!condition) {
        throw new Error(message);
    }
}

function makeProxy(id: string, overrides: Partial<ProxyEntry> = {}): ProxyEntry {
    return {
        id,
        name: `Proxy ${id}`,
        url: `http://127.0.0.1:${8000 + id.length}`,
        enabled: true,
        priority: 1,
        tags: [],
        is_healthy: false,
        ...overrides,
    };
}

function makeConfig(proxies: ProxyEntry[], overrides: Partial<ProxyPoolConfig> = {}): ProxyPoolConfig {
    return {
        enabled: true,
        proxies,
        health_check_interval: 300,
        auto_failover: true,
        strategy: 'priority',
        strict_mode: false,
        account_bindings: {},
        ...overrides,
    };
}

function testBatchImportPreservesNewlyImportedProxies(): void {
    const existing = makeProxy('p-existing', { is_healthy: true, latency: 42, last_check_time: 100 });
    const imported1 = makeProxy('p-import-1');
    const imported2 = makeProxy('p-import-2');

    // Simulate configRef.current updated synchronously by handleBatchImport
    const latestConfig = makeConfig([existing, imported1, imported2]);
    // Backend check_proxy_health returns stats for existing + imported1 (or partial)
    const liveProxies = [
        makeProxy('p-existing', { is_healthy: true, latency: 35, last_check_time: 200 }),
        makeProxy('p-import-1', { is_healthy: true, latency: 80, last_check_time: 200 }),
    ];

    const result = mergeProxyHealthStats(latestConfig, liveProxies);
    assert(result.hasChanges === true, 'expected health changes to be detected');
    assert(result.config.proxies.length === 3, 'newly imported proxies must not be wiped');
    assert(result.config.proxies[0].latency === 35, 'existing proxy latency should update');
    assert(result.config.proxies[1].is_healthy === true, 'imported1 health should update');
    assert(result.config.proxies[1].latency === 80, 'imported1 latency should update');
    assert(result.config.proxies[2].id === 'p-import-2', 'imported2 must remain intact');
}

function testConcurrentDeletionAndConfigFlagsPreserved(): void {
    const kept = makeProxy('p-kept', { is_healthy: false });
    const deleted = makeProxy('p-deleted', { is_healthy: true });

    // User deleted p-deleted and changed strategy/strict_mode while check_proxy_health was in flight
    const latestConfig = makeConfig([kept], {
        strategy: 'least_connections',
        strict_mode: true,
    });
    const staleLiveResponse = [
        makeProxy('p-kept', { is_healthy: true, latency: 19, last_check_time: 500 }),
        deleted,
    ];

    const result = mergeProxyHealthStats(latestConfig, staleLiveResponse);
    assert(result.hasChanges === true, 'expected kept proxy health update');
    assert(result.config.proxies.length === 1, 'deleted proxy must not be resurrected');
    assert(result.config.proxies[0].id === 'p-kept', 'only kept proxy should remain');
    assert(result.config.proxies[0].is_healthy === true, 'kept proxy should receive live health');
    assert(result.config.strategy === 'least_connections', 'concurrent strategy edit must persist');
    assert(result.config.strict_mode === true, 'concurrent strict_mode edit must persist');
}

function testIdenticalStatsReturnsNoChanges(): void {
    const p1 = makeProxy('p-1', { is_healthy: true, latency: 25, last_check_time: 900 });
    const latestConfig = makeConfig([p1]);
    const liveProxies = [makeProxy('p-1', { is_healthy: true, latency: 25, last_check_time: 900 })];

    const result = mergeProxyHealthStats(latestConfig, liveProxies);
    assert(result.hasChanges === false, 'identical health stats should report hasChanges=false');
    assert(result.config === latestConfig, 'unchanged merge should preserve config reference');
}

function testNormalizeHealthCheckInterval(): void {
    assert(normalizeHealthCheckInterval('120') === 120, 'positive integer string should parse');
    assert(normalizeHealthCheckInterval(' 45 ') === 45, 'trimmed positive integer should parse');
    assert(normalizeHealthCheckInterval('0') === 60, 'zero should fall back to 60');
    assert(normalizeHealthCheckInterval('-10') === 60, 'negative number should fall back to 60');
    assert(normalizeHealthCheckInterval('') === 60, 'empty string should fall back to 60');
    assert(normalizeHealthCheckInterval('abc') === 60, 'NaN should fall back to 60');
    assert(normalizeHealthCheckInterval('0', 300) === 300, 'invalid input should use valid fallback');
    assert(normalizeHealthCheckInterval('-5', -1) === 60, 'invalid fallback should clamp to 60');
}

testBatchImportPreservesNewlyImportedProxies();
testConcurrentDeletionAndConfigFlagsPreserved();
testIdenticalStatsReturnsNoChanges();
testNormalizeHealthCheckInterval();
console.log('proxyPoolHealthMerge tests passed');
