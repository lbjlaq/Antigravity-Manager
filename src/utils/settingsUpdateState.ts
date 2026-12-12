import type { AppConfig } from '../types/config';

export interface UpdateSettingsState {
    auto_check: boolean;
    check_interval_hours: number;
    update_channel: 'stable' | 'beta';
}

const MIN_UPDATE_INTERVAL_HOURS = 1;
const MAX_UPDATE_INTERVAL_HOURS = 168;
const DEFAULT_UPDATE_INTERVAL_HOURS = 24;

/**
 * Clamp update check interval hours into the backend's supported 1..168 range,
 * falling back to `fallback` when the input is empty or non-numeric.
 */
export function clampUpdateCheckInterval(
    raw: string | number | undefined | null,
    fallback = DEFAULT_UPDATE_INTERVAL_HOURS
): number {
    const safeFallback =
        typeof fallback === 'number' && Number.isFinite(fallback)
            ? Math.min(Math.max(Math.trunc(fallback), MIN_UPDATE_INTERVAL_HOURS), MAX_UPDATE_INTERVAL_HOURS)
            : DEFAULT_UPDATE_INTERVAL_HOURS;

    if (raw === '' || raw === null || raw === undefined) {
        return safeFallback;
    }

    const parsed = typeof raw === 'number' ? raw : Number.parseInt(String(raw).trim(), 10);
    if (!Number.isFinite(parsed) || Number.isNaN(parsed)) {
        return safeFallback;
    }

    return Math.min(Math.max(Math.trunc(parsed), MIN_UPDATE_INTERVAL_HOURS), MAX_UPDATE_INTERVAL_HOURS);
}

/**
 * Resolve persisted update settings separately from AppConfig so full config saves
 * never overwrite channel selection or auto-check interval state.
 */
export function resolveInitialUpdateSettings(
    remote: Partial<{
        auto_check: boolean;
        check_interval_hours: number;
        update_channel?: 'stable' | 'beta';
    }>,
    appVersion: string
): UpdateSettingsState {
    const channel: 'stable' | 'beta' =
        remote.update_channel === 'beta' || remote.update_channel === 'stable'
            ? remote.update_channel
            : appVersion.includes('-')
                ? 'beta'
                : 'stable';

    return {
        auto_check: remote.auto_check ?? true,
        check_interval_hours: clampUpdateCheckInterval(remote.check_interval_hours, DEFAULT_UPDATE_INTERVAL_HOURS),
        update_channel: channel,
    };
}

/**
 * Strip update-settings fields stored in update_settings.json before saving AppConfig
 * so ConfigCoordinator diffs stay strictly aligned with Rust AppConfig.
 */
export function stripNonAppConfigUpdateFields(config: AppConfig): AppConfig {
    const {
        auto_check_update: _autoCheck,
        update_check_interval: _interval,
        update_channel: _channel,
        ...appConfigOnly
    } = config;
    return appConfigOnly as AppConfig;
}

/**
 * Quiet startup only applies when desktop auto-launch is enabled in Tauri.
 */
export function shouldShowQuietAutostart(isTauriEnv: boolean, autoLaunchEnabled: boolean): boolean {
    return isTauriEnv && autoLaunchEnabled;
}
