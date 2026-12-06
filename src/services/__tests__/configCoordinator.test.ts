// Run: node --experimental-transform-types src/services/__tests__/configCoordinator.test.ts
import { ConfigCoordinator } from '../configCoordinator.ts';
import type { AppConfig, ProxyConfig } from '../../types/config.ts';
import {
    applyModelMappingEntry,
    mergeModelMappingPreset,
    removeModelMappingEntry,
    toggleModelMappingExpose,
} from '../../utils/modelMappingMutation.ts';

function assert(value: unknown, message: string): asserts value {
    if (!value) throw new Error(message);
}
function deferred<T>() {
    let resolve!: (value: T) => void;
    let reject!: (error: Error) => void;
    const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
    return { promise, resolve, reject };
}
const fixture = () => ({
    config_revision: 1, theme: 'light', language: 'en',
    proxy: { api_key: 'synthetic-key', port: 8045, custom_mapping: {},
        proxy_pool: { proxies: [], account_bindings: {} },
        upload_timeouts: { extra_wait_ratio: 5 }, stream_timeouts: { initial_ttft_secs: 300 },
    },
} as unknown as AppConfig);

async function test(name: string, run: () => Promise<void>) {
    await run();
    console.log(`PASS ${name}`);
}

await test('rapid edits serialize and keep credentials and earlier fields', async () => {
    let disk = fixture();
    const first = deferred<void>();
    let writes = 0;
    const coordinator = new ConfigCoordinator({
        load: async () => structuredClone(disk),
        save: async config => {
            ++writes;
            if (writes === 1) await first.promise;
            assert(config.config_revision === disk.config_revision, 'queued save must use committed revision');
            disk = { ...structuredClone(config), config_revision: disk.config_revision! + 1 };
            return structuredClone(disk);
        },
    }, () => {});
    await coordinator.load();
    const one = coordinator.update(current => ({ ...current, theme: 'dark' }));
    const two = coordinator.update(current => ({ ...current, language: 'zh' }));
    await Promise.resolve();
    assert(writes === 1, 'only one request may be in flight');
    first.resolve();
    await Promise.all([one, two]);
    assert(disk.theme === 'dark' && disk.language === 'zh', 'both edits must survive');
    assert(disk.proxy.api_key === 'synthetic-key' && disk.proxy.port === 8045, 'unrelated fields changed');
    assert(coordinator.current?.config_revision === 3, 'UI revision must match disk');
});

await test('late GET cannot replace a newer edit', async () => {
    let disk = fixture();
    const stale = deferred<AppConfig>();
    let reads = 0;
    const coordinator = new ConfigCoordinator({
        load: async () => ++reads === 2 ? stale.promise : structuredClone(disk),
        save: async config => (disk = { ...config, config_revision: disk.config_revision! + 1 }),
    }, () => {});
    await coordinator.load();
    const old = structuredClone(disk);
    const loading = coordinator.load();
    await Promise.resolve();
    await coordinator.update(current => ({ ...current, theme: 'dark' }));
    stale.resolve(old);
    await loading;
    assert(coordinator.current?.theme === 'dark', 'old response rolled state back');
});

await test('binding command and a queued theme change preserve both changes', async () => {
    let disk = fixture();
    const binding = deferred<void>();
    const coordinator = new ConfigCoordinator({
        load: async () => structuredClone(disk),
        save: async config => (disk = { ...structuredClone(config), config_revision: disk.config_revision! + 1 }),
    }, () => {});
    await coordinator.load();
    const command = coordinator.mutate(async () => {
        await binding.promise;
        disk.proxy.proxy_pool!.account_bindings = { account: 'proxy' };
        disk.config_revision!++;
    });
    const theme = coordinator.update(current => ({ ...current, theme: 'dark' }));
    binding.resolve();
    await Promise.all([command, theme]);
    assert(disk.proxy.proxy_pool!.account_bindings?.account === 'proxy', 'theme reverted binding');
    assert(disk.theme === 'dark', 'queued theme was lost');
});

await test('a stale browser write fails and queued writes cannot silently retry it', async () => {
    let disk = fixture();
    let writes = 0;
    const coordinator = new ConfigCoordinator({
        load: async () => structuredClone(disk),
        save: async config => {
            ++writes;
            if (config.config_revision !== disk.config_revision) throw new Error('CONFIG_CONFLICT');
            return (disk = { ...config, config_revision: disk.config_revision! + 1 });
        },
    }, () => {});
    await coordinator.load();
    disk = { ...disk, config_revision: 2, proxy: { ...disk.proxy, api_key: 'other-client-key' } };
    const results = await Promise.allSettled([
        coordinator.update(current => ({ ...current, theme: 'dark' })),
        coordinator.update(current => ({ ...current, language: 'zh' })),
    ]);
    assert(results.every(result => result.status === 'rejected'), 'failed save reported success');
    assert(writes === 1, 'stale queued snapshot was retried');
    assert(coordinator.current?.proxy.api_key === 'other-client-key', 'failure did not refresh canonical config');
});

await test('failed disk write rolls back optimistic UI and rejects caller', async () => {
    const disk = fixture();
    const coordinator = new ConfigCoordinator({
        load: async () => structuredClone(disk),
        save: async () => { throw new Error('disk full'); },
    }, () => {});
    await coordinator.load();
    const [result] = await Promise.allSettled([coordinator.update(current => ({ ...current, theme: 'dark' }))]);
    assert(result.status === 'rejected', 'disk failure was swallowed');
    assert(coordinator.current?.theme === 'light', 'failed value remains in UI');
});

await test('unloaded default form and stale revision are rejected before transmission', async () => {
    let writes = 0;
    const coordinator = new ConfigCoordinator({
        load: async () => fixture(),
        save: async config => { ++writes; return config; },
    }, () => {});
    const [unloaded] = await Promise.allSettled([coordinator.save(fixture())]);
    await coordinator.load();
    const [stale] = await Promise.allSettled([coordinator.save({ ...fixture(), config_revision: 0 })]);
    assert(unloaded.status === 'rejected' && stale.status === 'rejected', 'unsafe form accepted');
    assert(writes === 0, 'unsafe form reached server');
});

await test('a combined timeout reset is one write with both groups', async () => {
    let disk = fixture();
    let writes = 0;
    const coordinator = new ConfigCoordinator({
        load: async () => structuredClone(disk),
        save: async config => { ++writes; return (disk = { ...config, config_revision: 2 }); },
    }, () => {});
    await coordinator.load();
    await coordinator.update(current => ({ ...current, proxy: { ...current.proxy,
        upload_timeouts: { extra_wait_ratio: 0.4 }, stream_timeouts: { initial_ttft_secs: 180 },
    } }));
    assert(writes === 1 && disk.proxy.upload_timeouts?.extra_wait_ratio === 0.4 &&
        disk.proxy.stream_timeouts?.initial_ttft_secs === 180, 'timeout reset was split');
});

await test('writes during delayed failure recovery are rejected without UI/disk divergence', async () => {
    let disk = fixture();
    const recovery = deferred<AppConfig>();
    const recovering = deferred<void>();
    let reads = 0;
    let writes = 0;
    const coordinator = new ConfigCoordinator({
        load: async () => {
            if (++reads === 2) { recovering.resolve(); return recovery.promise; }
            return structuredClone(disk);
        },
        save: async config => {
            if (++writes === 1) throw new Error('disk full');
            return (disk = { ...config, config_revision: disk.config_revision! + 1 });
        },
    }, () => {});
    await coordinator.load();
    const failed = coordinator.update(current => ({ ...current, theme: 'dark' })).catch(() => {});
    await recovering.promise;
    let ranCommand = false;
    const attempts = await Promise.allSettled([
        coordinator.update(current => ({ ...current, language: 'zh' })),
        coordinator.mutate(async () => { ranCommand = true; }),
    ]);
    assert(attempts.every(result => result.status === 'rejected') && !ranCommand, 'recovery accepted new work');
    recovery.resolve(structuredClone(disk));
    await failed;
    await coordinator.update(current => ({ ...current, language: 'zh' }));
    assert(JSON.stringify(coordinator.current) === JSON.stringify(disk), 'UI/disk diverged after recovery');
    assert(disk.language === 'zh' && disk.theme === 'light', 'retry did not preserve canonical state');
});

const { rebaseConfigDraft } = await import('../configCoordinator.ts');
await test('dirty draft survives disjoint publication and gets the canonical revision', async () => {
    const base = fixture();
    const draft = { ...base, language: 'zh' };
    const source = { ...base, config_revision: 2, proxy: { ...base.proxy,
        proxy_pool: { ...base.proxy.proxy_pool!, account_bindings: { account: 'proxy' } },
    } };
    const rebased = rebaseConfigDraft({ base, draft, conflict: null }, source);
    assert(!rebased.conflict && rebased.draft.language === 'zh', 'dirty field lost');
    assert(rebased.draft.config_revision === 2 && rebased.draft.proxy.proxy_pool!.account_bindings?.account === 'proxy', 'canonical update lost');
    const saved = { ...rebased.draft, config_revision: 3 };
    const confirmed = rebaseConfigDraft(rebased, saved);
    assert(!confirmed.conflict && confirmed.draft.config_revision === 3, 'own save left a stale draft');
});

await test('conflicting draft is retained until explicitly discarded', async () => {
    const base = fixture();
    const draft = { ...base, language: 'zh' };
    const state = rebaseConfigDraft({ base, draft, conflict: null }, { ...base, config_revision: 2, language: 'ja' });
    assert(!!state.conflict && state.draft.language === 'zh' && state.base === base, 'conflict erased local input');
});

await test('sequential mutate followed by save uses refreshed revision without CONFIG_CONFLICT', async () => {
    let disk = fixture();
    const coordinator = new ConfigCoordinator({
        load: async () => structuredClone(disk),
        save: async config => {
            if (config.config_revision !== disk.config_revision) throw new Error('CONFIG_CONFLICT');
            return (disk = { ...structuredClone(config), config_revision: disk.config_revision! + 1 });
        },
    }, () => {});
    await coordinator.load();

    // Simulate model mapping / preferred account / security update bumping revision on disk
    await coordinator.mutate(async () => {
        disk = {
            ...disk,
            config_revision: disk.config_revision! + 1,
            proxy: { ...disk.proxy, preferred_account_id: 'acc-42' },
        };
    });
    assert(coordinator.current?.config_revision === 2, 'mutate did not refresh UI revision');
    assert(coordinator.current?.proxy.preferred_account_id === 'acc-42', 'mutate did not refresh canonical proxy state');

    // Immediate subsequent full snapshot save using coordinator.current must succeed
    await coordinator.save({ ...coordinator.current!, theme: 'dark' });
    assert(disk.config_revision === 3 && disk.theme === 'dark', 'save after mutate failed or lost theme');
    assert(disk.proxy.preferred_account_id === 'acc-42', 'save after mutate lost mutated proxy field');
});

await test('failed mutate recovers canonical snapshot and leaves coordinator usable for subsequent save', async () => {
    let disk = fixture();
    const coordinator = new ConfigCoordinator({
        load: async () => structuredClone(disk),
        save: async config => {
            if (config.config_revision !== disk.config_revision) throw new Error('CONFIG_CONFLICT');
            return (disk = { ...structuredClone(config), config_revision: disk.config_revision! + 1 });
        },
    }, () => {});
    await coordinator.load();

    const [failed] = await Promise.allSettled([
        coordinator.mutate(async () => { throw new Error('mapping write rejected'); }),
    ]);
    assert(failed.status === 'rejected', 'failed mutate did not reject');

    await coordinator.save({ ...coordinator.current!, language: 'zh' });
    assert(disk.config_revision === 2 && disk.language === 'zh', 'save after failed mutate failed');
});

await test('rapid queued mapping entry edit and expose toggle preserve both changes on disk', async () => {
    let disk = fixture();
    disk.proxy.custom_mapping = { 'claude-opus': 'claude-opus-4-6' };
    disk.proxy.custom_mapping_expose = { 'claude-opus': true };

    const first = deferred<void>();
    let writes = 0;
    const updateModelMapping = async (proxy: ProxyConfig) => {
        ++writes;
        if (writes === 1) await first.promise;
        // Mirrors Rust update_model_mapping: replaces both custom_mapping and custom_mapping_expose
        disk = {
            ...disk,
            config_revision: disk.config_revision! + 1,
            proxy: {
                ...disk.proxy,
                custom_mapping: structuredClone(proxy.custom_mapping ?? {}),
                custom_mapping_expose: structuredClone(proxy.custom_mapping_expose ?? {}),
            },
        };
    };

    const coordinator = new ConfigCoordinator({
        load: async () => structuredClone(disk),
        save: async config => {
            if (config.config_revision !== disk.config_revision) throw new Error('CONFIG_CONFLICT');
            return (disk = { ...structuredClone(config), config_revision: disk.config_revision! + 1 });
        },
    }, () => {});
    await coordinator.load();

    const op1 = coordinator.mutate(async latest => {
        await updateModelMapping(applyModelMappingEntry(latest.proxy, 'gpt-4o', 'claude-sonnet-4-6'));
    });
    const op2 = coordinator.mutate(async latest => {
        const nextProxy = toggleModelMappingExpose(latest.proxy, 'claude-opus');
        assert(nextProxy !== null, 'expected expose target to exist on latest config');
        await updateModelMapping(nextProxy);
    });

    await Promise.resolve();
    assert(writes === 1, 'second mapping mutation started before first finished');
    first.resolve();
    await Promise.all([op1, op2]);

    assert(disk.config_revision === 3 && coordinator.current?.config_revision === 3, 'revision did not advance after two queued mutates');
    assert(disk.proxy.custom_mapping?.['gpt-4o'] === 'claude-sonnet-4-6', 'added mapping entry lost');
    assert(disk.proxy.custom_mapping?.['claude-opus'] === 'claude-opus-4-6', 'existing mapping entry lost');
    assert(disk.proxy.custom_mapping_expose?.['gpt-4o'] === true, 'default expose flag for added entry lost');
    assert(disk.proxy.custom_mapping_expose?.['claude-opus'] === false, 'expose toggle overwritten by stale snapshot');
});

await test('rapid queued add, remove, preset merge, and toggle after remove never replay stale snapshots', async () => {
    let disk = fixture();
    disk.proxy.custom_mapping = { 'model-b': 'gemini-pro', 'keep-me': 'claude-sonnet' };
    disk.proxy.custom_mapping_expose = { 'model-b': true, 'keep-me': true };

    const first = deferred<void>();
    let writes = 0;
    const updateModelMapping = async (proxy: ProxyConfig) => {
        ++writes;
        if (writes === 1) await first.promise;
        disk = {
            ...disk,
            config_revision: disk.config_revision! + 1,
            proxy: {
                ...disk.proxy,
                custom_mapping: structuredClone(proxy.custom_mapping ?? {}),
                custom_mapping_expose: structuredClone(proxy.custom_mapping_expose ?? {}),
            },
        };
    };

    const coordinator = new ConfigCoordinator({
        load: async () => structuredClone(disk),
        save: async config => {
            if (config.config_revision !== disk.config_revision) throw new Error('CONFIG_CONFLICT');
            return (disk = { ...structuredClone(config), config_revision: disk.config_revision! + 1 });
        },
    }, () => {});
    await coordinator.load();

    const op1 = coordinator.mutate(async latest => {
        await updateModelMapping(applyModelMappingEntry(latest.proxy, 'model-a', 'auto:claude-opus'));
    });
    const op2 = coordinator.mutate(async latest => {
        await updateModelMapping(removeModelMappingEntry(latest.proxy, 'model-b'));
    });
    let staleToggleAttemptedWrite = false;
    const op3 = coordinator.mutate(async latest => {
        const nextProxy = toggleModelMappingExpose(latest.proxy, 'model-b');
        if (nextProxy) {
            staleToggleAttemptedWrite = true;
            await updateModelMapping(nextProxy);
        }
    });
    const op4 = coordinator.mutate(async latest => {
        await updateModelMapping(mergeModelMappingPreset(latest.proxy, {
            'gpt-3.5*': 'gemini-flash',
            'keep-me': 'gemini-pro',
        }));
    });

    await Promise.resolve();
    first.resolve();
    await Promise.all([op1, op2, op3, op4]);

    assert(!staleToggleAttemptedWrite, 'toggle after remove should no-op instead of resurrecting deleted key');
    assert(writes === 3 && disk.config_revision === 4, 'unexpected write count or revision');
    assert(disk.proxy.custom_mapping?.['model-a'] === 'auto:claude-opus', 'queued add lost');
    assert(disk.proxy.custom_mapping_expose?.['model-a'] === false, 'auto: rule should default expose to false');
    assert(!('model-b' in (disk.proxy.custom_mapping || {})), 'queued remove lost');
    assert(!('model-b' in (disk.proxy.custom_mapping_expose || {})), 'removed expose key resurrected');
    assert(disk.proxy.custom_mapping?.['gpt-3.5*'] === 'gemini-flash', 'queued preset merge entry lost');
    assert(disk.proxy.custom_mapping?.['keep-me'] === 'gemini-pro', 'queued preset overwrite lost');
    assert(disk.proxy.custom_mapping_expose?.['keep-me'] === true, 'existing expose entry lost on preset merge');
});
