/**
 * Unit tests for decoupled Settings update state and interval sanitization.
 * Run via esbuild + node.
 */
import { ConfigCoordinator, rebaseConfigDraft } from '../../services/configCoordinator';
import type { AppConfig } from '../../types/config';
import {
    clampUpdateCheckInterval,
    resolveInitialUpdateSettings,
    stripNonAppConfigUpdateFields,
    shouldShowQuietAutostart,
    shouldFallbackToDefaultPluginUpdater,
    isNativeUpdateVersionAllowedForChannel,
} from '../settingsUpdateState';

let passed = 0;
let failed = 0;

function assert(condition: unknown, message: string): asserts condition {
    if (!condition) {
        throw new Error(message);
    }
}

function assertEqual<T>(actual: T, expected: T, label?: string): void {
    if (actual !== expected) {
        throw new Error(`${label ? `${label}: ` : ''}expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

async function test(name: string, fn: () => void | Promise<void>): Promise<void> {
    try {
        await fn();
        passed++;
        console.log(`  ok  ${name}`);
    } catch (err) {
        failed++;
        console.error(`  FAIL  ${name}:`, err);
    }
}

function makeAppConfig(overrides: Partial<AppConfig> = {}): AppConfig {
    return {
        config_revision: 1,
        language: 'en',
        theme: 'dark',
        auto_refresh: false,
        refresh_interval: 10,
        auto_sync: false,
        sync_interval: 5,
        scheduled_warmup: { enabled: false, monitored_models: [] },
        quota_protection: { enabled: false, threshold_percentage: 10, monitored_models: [] },
        pinned_quota_models: { models: [] },
        circuit_breaker: { enabled: true, backoff_steps: [60] },
        proxy: {
            enabled: false,
            port: 8045,
            api_key: 'sk-test',
            auto_start: false,
            request_timeout: 120,
            enable_logging: false,
            upstream_proxy: { enabled: false, url: '' },
        } as AppConfig['proxy'],
        cloudflared: { enabled: false, mode: 'quick', port: 7860, use_http2: true },
        ...overrides,
    };
}

await test('resolveInitialUpdateSettings honors explicit remote channel over appVersion suffix', () => {
    const resStableOnBetaBuild = resolveInitialUpdateSettings(
        { auto_check: true, check_interval_hours: 12, update_channel: 'stable' },
        '5.0.6-beta.4'
    );
    assertEqual(resStableOnBetaBuild.auto_check, true, 'auto_check');
    assertEqual(resStableOnBetaBuild.check_interval_hours, 12, 'check_interval_hours');
    assertEqual(resStableOnBetaBuild.update_channel, 'stable', 'update_channel');

    const resBetaOnStableBuild = resolveInitialUpdateSettings(
        { auto_check: false, check_interval_hours: 48, update_channel: 'beta' },
        '5.0.6'
    );
    assertEqual(resBetaOnStableBuild.auto_check, false, 'auto_check');
    assertEqual(resBetaOnStableBuild.check_interval_hours, 48, 'check_interval_hours');
    assertEqual(resBetaOnStableBuild.update_channel, 'beta', 'update_channel');
});

await test('resolveInitialUpdateSettings falls back cleanly when fields are missing or out of range', () => {
    const fallbackBeta = resolveInitialUpdateSettings({}, '5.0.6-beta.4');
    assertEqual(fallbackBeta.auto_check, true);
    assertEqual(fallbackBeta.check_interval_hours, 24);
    assertEqual(fallbackBeta.update_channel, 'beta');

    const clampedMax = resolveInitialUpdateSettings({ check_interval_hours: 999 }, '5.0.6');
    assertEqual(clampedMax.auto_check, true);
    assertEqual(clampedMax.check_interval_hours, 168);
    assertEqual(clampedMax.update_channel, 'stable');
});

await test('clampUpdateCheckInterval sanitizes empty, NaN, negative, and oversized inputs', () => {
    assertEqual(clampUpdateCheckInterval('', 24), 24);
    assertEqual(clampUpdateCheckInterval('not-a-number', 12), 12);
    assertEqual(clampUpdateCheckInterval(Number.NaN, 24), 24);
    assertEqual(clampUpdateCheckInterval('0', 24), 1);
    assertEqual(clampUpdateCheckInterval(-10, 24), 1);
    assertEqual(clampUpdateCheckInterval('300', 24), 168);
    assertEqual(clampUpdateCheckInterval('72', 24), 72);
});

await test('saving AppConfig where backend omits update fields preserves decoupled UpdateSettingsState and dirty draft fields', async () => {
    let disk = makeAppConfig({ config_revision: 1, lightweight_mode: false });
    let published: AppConfig | null = null;

    const coordinator = new ConfigCoordinator(
        {
            load: async () => structuredClone(disk),
            save: async (cfg) => {
                const stripped = stripNonAppConfigUpdateFields(cfg);
                assert(!('update_channel' in stripped), 'update_channel must be stripped');
                assert(!('auto_check_update' in stripped), 'auto_check_update must be stripped');
                assert(!('update_check_interval' in stripped), 'update_check_interval must be stripped');
                disk = { ...structuredClone(stripped), config_revision: (disk.config_revision ?? 0) + 1 };
                return structuredClone(disk);
            },
        },
        (cfg) => {
            published = cfg;
        }
    );

    await coordinator.load();
    const configBase = published;
    let formData = published!;

    const updateSettings = resolveInitialUpdateSettings(
        { auto_check: true, check_interval_hours: 24, update_channel: 'beta' },
        '5.0.6-beta.4'
    );

    formData = { ...formData, lightweight_mode: true };
    await coordinator.save(stripNonAppConfigUpdateFields(formData));

    const rebased = rebaseConfigDraft(
        { base: configBase, draft: formData, conflict: null },
        published!
    );
    assertEqual(rebased.conflict, null, 'rebased conflict');
    assertEqual(rebased.draft.config_revision, 2, 'rebased revision');
    assertEqual(rebased.draft.lightweight_mode, true, 'rebased lightweight_mode');
    assertEqual(updateSettings.update_channel, 'beta', 'channel preserved');
    assertEqual(updateSettings.auto_check, true, 'auto_check preserved');
    assertEqual(updateSettings.check_interval_hours, 24, 'check_interval preserved');
});

await test('shouldShowQuietAutostart reveals quiet startup only in Tauri when auto-launch is enabled', () => {
    assertEqual(shouldShowQuietAutostart(true, true), true, 'tauri + autoLaunch ON');
    assertEqual(shouldShowQuietAutostart(true, false), false, 'tauri + autoLaunch OFF');
    assertEqual(shouldShowQuietAutostart(false, true), false, 'web + autoLaunch ON');
    assertEqual(shouldShowQuietAutostart(false, false), false, 'web + autoLaunch OFF');
});

await test('shouldFallbackToDefaultPluginUpdater blocks fallback on beta channel', () => {
    assertEqual(shouldFallbackToDefaultPluginUpdater('beta'), false, 'beta channel');
    assertEqual(shouldFallbackToDefaultPluginUpdater('stable'), true, 'stable channel');
    assertEqual(shouldFallbackToDefaultPluginUpdater(undefined), true, 'default/stable channel');
});

await test('isNativeUpdateVersionAllowedForChannel rejects prereleases on stable channel', () => {
    assertEqual(isNativeUpdateVersionAllowedForChannel('5.0.6-beta.8', 'stable'), false, 'beta on stable');
    assertEqual(isNativeUpdateVersionAllowedForChannel('5.0.7-beta.1', undefined), false, 'beta on default stable');
    assertEqual(isNativeUpdateVersionAllowedForChannel('5.0.7', 'stable'), true, 'stable on stable');
    assertEqual(isNativeUpdateVersionAllowedForChannel('5.0.6-beta.8', 'beta'), true, 'beta on beta');
    assertEqual(isNativeUpdateVersionAllowedForChannel('5.0.7', 'beta'), true, 'stable on beta');
    assertEqual(isNativeUpdateVersionAllowedForChannel('   ', 'beta'), false, 'empty version');
});

console.log(`\nSettings update state tests: ${passed} passed, ${failed} failed`);
if (failed > 0) {
    throw new Error(`Settings update state tests failed: ${failed}`);
}
