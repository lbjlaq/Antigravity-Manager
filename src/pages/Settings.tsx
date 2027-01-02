import { useState, useEffect, useRef, startTransition } from 'react';
import { Save, Github, User, MessageCircle, ExternalLink, RefreshCw, Trash2, Heart, Coffee, LayoutDashboard, Users, KeySquare, Network, Activity, BarChart3, Settings as SettingsIcon, Lock, CheckCircle2, Globe, Send, KeyRound, Copy, Check, ShieldAlert, Terminal, BellOff } from 'lucide-react';
import { request as invoke } from '../utils/request';
import { formatBytes } from '../utils/format';
import { open } from '@tauri-apps/plugin-dialog';
import { useConfigStore } from '../stores/useConfigStore';
import { useShallow } from 'zustand/react/shallow';
import { AppConfig, HubFingerprint } from '../types/config';
import ModalDialog from '../components/common/ModalDialog';
import HelpTooltip from '../components/common/HelpTooltip';
import { showToast } from '../components/common/ToastContainer';
import { copyToClipboard } from '../utils/clipboard';
import { cn } from '../utils/cn';
import QuotaProtection from '../components/settings/QuotaProtection';
import SmartWarmup from '../components/settings/SmartWarmup';
import ClassicAutoSwitch from '../components/settings/ClassicAutoSwitch';
import { useDebugConsole } from '../stores/useDebugConsole';

import { useTranslation } from 'react-i18next';
import { isTauri } from '../utils/env';
import { relaunch } from '@tauri-apps/plugin-process';
import { emit } from '@tauri-apps/api/event';

import DebugConsole from '../components/debug/DebugConsole';
import ProxyPoolSettings from '../components/settings/ProxyPoolSettings';
import { motion } from 'framer-motion';
import { ZOOM_LEVELS, getStoredZoom, applyZoom } from '../utils/zoom';
import { rebaseConfigDraft } from '../services/configCoordinator';
import {
    clampUpdateCheckInterval,
    resolveInitialUpdateSettings,
    stripNonAppConfigUpdateFields,
    shouldShowQuietAutostart,
    type UpdateSettingsState,
} from '../utils/settingsUpdateState';

function normalizeDataDirDisplay(path: string): string {
    const trimmed = path.trim();
    if (trimmed.startsWith('\\\\?\\UNC\\')) {
        return `\\\\${trimmed.slice('\\\\?\\UNC\\'.length)}`;
    }
    if (trimmed.startsWith('\\\\?\\')) {
        return trimmed.slice('\\\\?\\'.length);
    }
    if (trimmed.startsWith('//?/UNC/')) {
        return `//${trimmed.slice('//?/UNC/'.length)}`;
    }
    if (trimmed.startsWith('//?/')) {
        return trimmed.slice('//?/'.length);
    }
    return trimmed;
}

type DebugFileUsage = {
    file_count: number;
    total_bytes: number;
    managed_file_count: number;
    managed_bytes: number;
    resolved_dir: string;
};
type DebugCleanupResult = { deleted_files: number; freed_bytes: number };

function DebugUsageRow({ directoryChanged, targetDir }: { directoryChanged: boolean; targetDir: string }) {
    const { t } = useTranslation();
    const [usage, setUsage] = useState<DebugFileUsage | 'error' | null>(null);
    const [revision, setRevision] = useState(0);
    const [clearing, setClearing] = useState(false);
    const [confirmOpen, setConfirmOpen] = useState(false);

    useEffect(() => {
        if (directoryChanged) return;
        let active = true;
        invoke<DebugFileUsage>('get_debug_file_usage').then(
            result => { if (active) setUsage(result); },
            () => { if (active) setUsage('error'); },
        );
        return () => { active = false; };
    }, [directoryChanged, revision]);

    const handleConfirmClear = async () => {
        if (!usage || usage === 'error' || usage.managed_file_count === 0 || clearing) return;
        const confirmedDir = usage.resolved_dir || targetDir;
        setConfirmOpen(false);
        setClearing(true);
        try {
            const res = await invoke<DebugCleanupResult>('clear_debug_files', {
                expectedDir: confirmedDir,
            });
            showToast(
                t('settings.advanced.debug_clear_success', {
                    files: res.deleted_files.toLocaleString(),
                    size: formatBytes(res.freed_bytes),
                }),
                'success'
            );
            setUsage(null);
            setRevision(value => value + 1);
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
            setUsage(null);
            setRevision(value => value + 1);
        } finally {
            setClearing(false);
        }
    };

    const canClear = !directoryChanged && usage !== null && usage !== 'error' && usage.managed_file_count > 0 && !clearing;

    return (
        <>
            <div className="flex flex-wrap items-center justify-between gap-2 px-1 text-sm text-gray-600 dark:text-gray-400">
                <span role="status" className="tabular-nums">
                    {directoryChanged ? t('settings.advanced.debug_usage_save')
                        : usage === 'error' ? t('settings.advanced.debug_usage_unavailable')
                        : usage === null ? t('common.loading')
                        : t('settings.advanced.debug_usage', {
                            files: usage.file_count.toLocaleString(),
                            size: formatBytes(usage.total_bytes),
                        })}
                </span>
                {!directoryChanged && (
                    <div className="flex items-center gap-1">
                        <button
                            type="button"
                            className="btn btn-ghost btn-sm gap-1.5"
                            disabled={usage === null || clearing}
                            onClick={() => {
                                setUsage(null);
                                setRevision(value => value + 1);
                            }}
                        >
                            <RefreshCw size={14} aria-hidden="true" />
                            {t('common.refresh')}
                        </button>
                        <button
                            type="button"
                            className="btn btn-ghost btn-sm gap-1.5 text-red-600 hover:bg-red-50 dark:text-red-400 dark:hover:bg-red-900/20"
                            disabled={!canClear}
                            onClick={() => setConfirmOpen(true)}
                        >
                            <Trash2 size={14} aria-hidden="true" />
                            {t('settings.advanced.debug_clear_btn')}
                        </button>
                    </div>
                )}
            </div>
            <ModalDialog
                isOpen={confirmOpen}
                title={t('settings.advanced.debug_clear_btn')}
                message={
                    usage && usage !== 'error'
                        ? t('settings.advanced.debug_clear_confirm', {
                            managed: usage.managed_file_count.toLocaleString(),
                            managedSize: formatBytes(usage.managed_bytes),
                            files: usage.file_count.toLocaleString(),
                            size: formatBytes(usage.total_bytes),
                            dir: usage.resolved_dir || targetDir,
                        })
                        : ''
                }
                type="confirm"
                isDestructive
                confirmText={t('settings.advanced.debug_clear_btn')}
                cancelText={t('common.cancel')}
                onConfirm={handleConfirmClear}
                onCancel={() => setConfirmOpen(false)}
            />
        </>
    );
}

const DEFAULT_APP_VERSION =
    typeof __APP_VERSION__ !== 'undefined' ? __APP_VERSION__ : '5.0.9-beta.5';

function Settings() {
    const { t } = useTranslation();
    const { config, loadConfig, saveConfig, updateLanguage, updateTheme, mutateConfig } = useConfigStore(
        useShallow((state) => ({
            config: state.config,
            loadConfig: state.loadConfig,
            saveConfig: state.saveConfig,
            updateLanguage: state.updateLanguage,
            updateTheme: state.updateTheme,
            mutateConfig: state.mutateConfig,
        }))
    );
    const { enable, disable, isEnabled } = useDebugConsole();
    const [activeTab, setActiveTab] = useState<'general' | 'account' | 'proxy' | 'advanced' | 'debug' | 'about'>('general');
    const [appVersion, setAppVersion] = useState<string>(DEFAULT_APP_VERSION);
    const appVersionRef = useRef<string>(DEFAULT_APP_VERSION);
    const [updateSettings, setUpdateSettings] = useState<UpdateSettingsState>(() =>
        resolveInitialUpdateSettings({}, DEFAULT_APP_VERSION)
    );
    const [updateIntervalDraft, setUpdateIntervalDraft] = useState<string>('24');
    const [autoLaunchEnabled, setAutoLaunchEnabled] = useState<boolean>(false);
    const [autoLaunchPending, setAutoLaunchPending] = useState<boolean>(false);
    const autoLaunchLoadedRef = useRef<boolean>(false);
    const configBaseRef = useRef<AppConfig | null>(null);
    const [formData, setFormData] = useState<AppConfig>({
        language: 'zh',
        theme: 'system',
        auto_refresh: false,
        refresh_interval: 10,
        startup_refresh: true,
        refresh_concurrency: 5,
        refresh_slide_delay_secs: 0.2,
        auto_sync: false,
        sync_interval: 5,
        auto_switch_classic_depleted: false,
        silent_mode: false,
        classic_auto_switch: {
            enabled: false,
            threshold_percentage: 0,
            monitored_models: ['gemini', 'claude'],
            targets: ['classic']
        },
        proxy: {
            enabled: false,
            port: 8080,
            api_key: '',
            auto_start: false,
            request_timeout: 120,
            enable_logging: false,
            upstream_proxy: {
                enabled: false,
                url: ''
            },
            debug_logging: {
                enabled: false,
                output_dir: undefined,
                max_storage_mb: 512,
                retention_days: 7,
            },
            proxy_pool: {
                enabled: false,
                proxies: [],
                health_check_interval: 300,
                auto_failover: true,
                strategy: 'priority',
                account_bindings: {}
            }
        },
        scheduled_warmup: {
            enabled: false,
            monitored_models: []
        },
        quota_protection: {
            enabled: false,
            threshold_percentage: 10,
            monitored_models: []
        },
        pinned_quota_models: {
            models: ['gemini-3.1-pro-high', 'gemini-3.8-flash-high', 'gemini-3.1-flash-image', 'claude-opus-4-6-thinking']
        },
        cloudflared: {
            enabled: false,
            mode: 'quick',
            port: 7860,
            use_http2: true
        },
        circuit_breaker: {
            enabled: true,
            backoff_steps: [60, 300, 1800, 7200]
        },
        hidden_menu_items: [],  // 菜单显示设置：默认不隐藏任何菜单项
        wsl_sync_enabled: false,
        wsl_custom_home: '',

    });

    // Dialog state
    const [isSupportModalOpen, setIsSupportModalOpen] = useState(false);
    const [dataDirPath, setDataDirPath] = useState<string>('~/.antigravity_tools/');
    const [pendingDataDir, setPendingDataDir] = useState<string>('');
    const [isMigrateDataDirOpen, setIsMigrateDataDirOpen] = useState(false);
    const [isMigratingDataDir, setIsMigratingDataDir] = useState(false);

    // Antigravity cache clearing state
    const [isClearCacheOpen, setIsClearCacheOpen] = useState(false);
    const [cachePaths, setCachePaths] = useState<string[]>([]);
    const [isClearingCache, setIsClearingCache] = useState(false);

    // Update check state
    const [isCheckingUpdate, setIsCheckingUpdate] = useState(false);
    const [updateInfo, setUpdateInfo] = useState<{
        hasUpdate: boolean;
        latestVersion: string;
        currentVersion: string;
        downloadUrl: string;
        source?: string;
        channel?: 'stable' | 'beta';
    } | null>(null);

    // Homebrew Cask state
    const [isBrewInstalled, setIsBrewInstalled] = useState(false);
    const [isBrewUpgrading, setIsBrewUpgrading] = useState(false);
    const [isBrewConfirmOpen, setIsBrewConfirmOpen] = useState(false);
    const [isBrewSuccessOpen, setIsBrewSuccessOpen] = useState(false);
    const [isUpdateConfirmOpen, setIsUpdateConfirmOpen] = useState(false);
    const [preferNativeUpdate, setPreferNativeUpdate] = useState(false);

    // UI Zoom state
    const [uiZoom, setUiZoom] = useState<number>(() => getStoredZoom());

    useEffect(() => {
        const handleZoomChange = (e: Event) => {
            const customEvent = e as CustomEvent<number>;
            if (customEvent.detail) {
                setUiZoom(customEvent.detail);
            }
        };
        window.addEventListener('app-ui-zoom-change', handleZoomChange);
        return () => {
            window.removeEventListener('app-ui-zoom-change', handleZoomChange);
        };
    }, []);

    // Official Hub fingerprint state
    const [hubFingerprint, setHubFingerprint] = useState<HubFingerprint | null>(null);
    const [detectingHub, setDetectingHub] = useState(false);
    const [copiedHubUa, setCopiedHubUa] = useState(false);
    const hubClInputRef = useRef<HTMLInputElement>(null);

    const refreshHubFingerprint = async () => {
        try {
            const [fpRes, updateRes] = await Promise.allSettled([
                invoke<HubFingerprint>('get_hub_fingerprint'),
                invoke<{ current: string; latest: string | null; update_available: boolean }>('check_hub_update'),
            ]);
            if (fpRes.status !== 'fulfilled') {
                console.error('Failed to get hub fingerprint:', fpRes.reason);
                return;
            }
            const fp = fpRes.value;
            const updateStatus = updateRes.status === 'fulfilled' ? updateRes.value : null;
            if (updateStatus) {
                setHubFingerprint({
                    ...fp,
                    latest_remote_version: fp.latest_remote_version ?? updateStatus.latest ?? undefined,
                    update_available: fp.latest_remote_version
                        ? fp.update_available
                        : updateStatus.update_available,
                });
            } else {
                setHubFingerprint(fp);
            }
        } catch (err) {
            console.error('Failed to get hub fingerprint:', err);
        }
    };

    useEffect(() => {
        loadConfig();

        // 获取当前 Hub 客户端指纹与官网最新版本状态
        refreshHubFingerprint();

        // 获取真实数据目录路径
        invoke<string>('get_data_dir_path')
            .then(path => setDataDirPath(normalizeDataDirDisplay(path)))
            .catch(err => console.error('Failed to get data dir:', err));

        // 加载更新设置
        invoke<{ auto_check: boolean; last_check_time: number; check_interval_hours: number; update_channel?: 'stable' | 'beta' }>('get_update_settings')
            .then(settings => {
                const resolved = resolveInitialUpdateSettings(settings, appVersionRef.current);
                setUpdateSettings(resolved);
                setUpdateIntervalDraft(String(resolved.check_interval_hours));
            })
            .catch(err => console.error('Failed to load update settings:', err));

        // 获取真实的开机自启状态
        invoke<boolean>('is_auto_launch_enabled')
            .then(enabled => {
                autoLaunchLoadedRef.current = true;
                setAutoLaunchEnabled(enabled);
            })
            .catch(err => console.error('Failed to get auto launch status:', err));

        // 获取应用真实版本号
        if (isTauri()) {
            import('@tauri-apps/api/app').then(({ getVersion }) => {
                getVersion().then(v => {
                    appVersionRef.current = v;
                    setAppVersion(v);
                }).catch(() => {});
            });
        }

        // 检测是否通过 Homebrew Cask 安装 (仅 Tauri 环境)
        if (isTauri()) {
            invoke<boolean>('check_homebrew_installation')
                .then(installed => setIsBrewInstalled(installed))
                .catch(err => console.error('Failed to check Homebrew installation:', err));
        }

    }, [loadConfig]);

    useEffect(() => {
        if (!config) return;
        // React may replay the updater. Capture the previous snapshot once so
        // the initial placeholder values can never become user edits (#4303).
        const previous = configBaseRef.current;
        configBaseRef.current = config;
        setFormData(current => {
            if (!previous) return config;
            const next = rebaseConfigDraft(
                { base: previous, draft: current, conflict: null },
                config
            );
            return next.conflict ? config : next.draft;
        });
        if (!autoLaunchLoadedRef.current && typeof config.auto_launch === 'boolean') {
            setAutoLaunchEnabled(config.auto_launch);
        }
    }, [config]);

    // 删除自动启用调试控制台的逻辑 - 改为用户手动控制

    const handleSave = async () => {
        try {
            // 校验：如果启用了上游代理但没有填写地址，给出提示
            const proxyEnabled = formData.proxy?.upstream_proxy?.enabled;
            const proxyUrl = formData.proxy?.upstream_proxy?.url?.trim();
            if (proxyEnabled && !proxyUrl) {
                showToast(t('proxy.config.upstream_proxy.validation_error'), 'error');
                return;
            }

            const hubVersion = formData.proxy?.hub_version?.trim() || '';
            const hubCl = formData.proxy?.hub_cl?.trim() || '';
            if ((hubVersion && !hubCl) || (!hubVersion && hubCl)) {
                showToast(
                    t('proxy.config.hub.pair_required_error', {
                        defaultValue: 'Hub 版本号 (Version) 与 Piper 构建编号 (CL) 必须成对填写，或同时留空以恢复自动/稳态基准。'
                    }),
                    'error'
                );
                return;
            }

            await saveConfig(stripNonAppConfigUpdateFields(formData));
            const latestConfig = useConfigStore.getState().config;
            if (latestConfig) {
                configBaseRef.current = latestConfig;
            }
            showToast(t('common.saved'), 'success');

            // 刷新当前 Hub 指纹与更新状态
            refreshHubFingerprint();

            // 如果修改了代理配置，提示用户需要重启
            if (proxyEnabled && proxyUrl) {
                showToast(t('proxy.config.upstream_proxy.restart_hint'), 'info');
            }
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const handleDetectHubFingerprint = async () => {
        setDetectingHub(true);
        try {
            const fp = await invoke<HubFingerprint>('detect_remote_hub_fingerprint', {
                customVersion: formData.proxy?.hub_version || null,
                customCl: formData.proxy?.hub_cl || null,
                hubPlatform: formData.proxy?.hub_platform || 'windows',
            });
            setHubFingerprint(fp);

            if (fp.update_available && fp.latest_remote_version) {
                showToast(
                    isTauri()
                        ? t('proxy.config.hub.detect_success_newer_available', {
                            version: fp.version,
                            cl: fp.cl,
                            latest: fp.latest_remote_version,
                            defaultValue: `官方已发布新版 v${fp.latest_remote_version}（当前出站安全沿用 v${fp.version}，更新本地客户端后再次探测可同步最新 CL）`
                        })
                        : t('proxy.config.hub.detect_success_newer_available_web', {
                            version: fp.version,
                            cl: fp.cl,
                            latest: fp.latest_remote_version,
                            defaultValue: `官方已发布新版 v${fp.latest_remote_version}（Web/Docker 模式无法自动提取 CL，当前出站安全沿用 v${fp.version}；可在下方成对填写 Version + CL 保存覆盖，或等待新版镜像更新基准）`
                        }),
                    'info',
                    7000
                );
            } else if (fp.source === 'local') {
                showToast(
                    t('proxy.config.hub.detect_success_local', {
                        version: fp.version,
                        cl: fp.cl,
                        defaultValue: `已从本地已安装的官方客户端同步指纹: v${fp.version} (CL: ${fp.cl})`
                    }),
                    'success'
                );
            } else if (fp.source === 'baseline') {
                showToast(
                    t('proxy.config.hub.detect_success_baseline', {
                        version: fp.version,
                        cl: fp.cl,
                        defaultValue: `当前出站指纹已对齐官方稳态基准: v${fp.version} (CL: ${fp.cl})`
                    }),
                    'success'
                );
            } else {
                showToast(
                    t('proxy.config.hub.detect_success', {
                        version: fp.version,
                        cl: fp.cl,
                        defaultValue: `已成功探测并同步官方最新 Hub: v${fp.version} (CL: ${fp.cl})`
                    }),
                    'success'
                );
            }
        } catch (err) {
            console.error('探测 Hub 失败:', err);
            showToast(
                t('proxy.config.hub.detect_failed', {
                    error: String(err),
                    defaultValue: `探测失败: ${err}`
                }),
                'error'
            );
        } finally {
            setDetectingHub(false);
        }
    };



    const handleOpenDataDir = async () => {
        try {
            await invoke('open_data_folder');
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const handleSelectDataDir = async () => {
        try {
            const selected = await open({
                directory: true,
                multiple: false,
                title: t('settings.advanced.data_dir_select'),
            });
            if (!selected || typeof selected !== 'string') {
                return;
            }
            if (selected === dataDirPath) {
                return;
            }
            setPendingDataDir(selected);
            setIsMigrateDataDirOpen(true);
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const confirmMigrateDataDir = async () => {
        if (!pendingDataDir || isMigratingDataDir) {
            return;
        }
        setIsMigratingDataDir(true);
        try {
            const newPath = await invoke<string>('set_data_dir', { path: pendingDataDir });
            setDataDirPath(normalizeDataDirDisplay(newPath));
            setIsMigrateDataDirOpen(false);
            setPendingDataDir('');
            showToast(t('settings.advanced.data_dir_migrated'), 'success');
            showToast(t('settings.advanced.data_dir_restart_hint'), 'info');
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        } finally {
            setIsMigratingDataDir(false);
        }
    };

    const handleSelectExportPath = async () => {
        try {
            // @ts-ignore
            const selected = await open({
                directory: true,
                multiple: false,
                title: t('settings.advanced.export_path'),
            });
            if (selected && typeof selected === 'string') {
                setFormData({ ...formData, default_export_path: selected });
            }
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const handleSelectAntigravityPath = async () => {
        try {
            const selected = await open({
                directory: false,
                multiple: false,
                title: t('settings.advanced.antigravity_path_select'),
            });
            if (selected && typeof selected === 'string') {
                setFormData({ ...formData, antigravity_executable: selected });
            }
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const handleSelectAntigravityIdePath = async () => {
        try {
            const selected = await open({
                directory: false,
                multiple: false,
                title: t('settings.advanced.antigravity_ide_path_select', 'Select Antigravity IDE Executable'),
            });
            if (selected && typeof selected === 'string') {
                setFormData({ ...formData, antigravity_ide_executable: selected });
            }
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const handleSelectDebugLogDir = async () => {
        try {
            const selected = await open({
                directory: true,
                multiple: false,
                title: t('settings.advanced.debug_log_dir_select'),
            });
            if (selected && typeof selected === 'string') {
                setFormData({
                    ...formData,
                    proxy: {
                        ...formData.proxy,
                        debug_logging: {
                            ...formData.proxy?.debug_logging,
                            enabled: formData.proxy?.debug_logging?.enabled ?? false,
                            output_dir: selected,
                        },
                    },
                });
            }
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const handleDetectAntigravityPath = async () => {
        try {
            const command = isTauri() ? 'get_antigravity_path' : 'get_antigravity_path'; // 后端已统一
            const path = await invoke<string>(command, { bypassConfig: true });
            setFormData({ ...formData, antigravity_executable: path });
            showToast(t('settings.advanced.antigravity_path_detected'), 'success');
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const handleSelectAntigravityCliPath = async () => {
        try {
            const selected = await open({
                directory: false,
                multiple: false,
                title: t('settings.advanced.antigravity_cli_path_select', 'Select Antigravity CLI (agy) Executable'),
            });
            if (selected && typeof selected === 'string') {
                setFormData({ ...formData, antigravity_cli_executable: selected });
            }
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const handleDetectAntigravityCliPath = async () => {
        if (!isTauri()) {
            showToast(
                t('settings.advanced.antigravity_cli_path_desktop_only', 'CLI path auto-detection is only available in the desktop app'),
                'warning'
            );
            return;
        }
        try {
            const path = await invoke<string>('get_antigravity_cli_path', { bypassConfig: true });
            setFormData({ ...formData, antigravity_cli_executable: path });
            showToast(t('settings.advanced.antigravity_cli_path_detected', 'Detected CLI path updated'), 'success');
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        }
    };

    const handleCheckUpdate = async (explicitChannel?: 'stable' | 'beta') => {
        setIsCheckingUpdate(true);
        setUpdateInfo(null);
        try {
            const result = await invoke<{
                has_update: boolean;
                latest_version: string;
                current_version: string;
                download_url: string;
                source?: string;
                channel?: 'stable' | 'beta';
            }>('check_for_updates', explicitChannel ? { channel: explicitChannel } : undefined);

            setUpdateInfo({
                hasUpdate: result.has_update,
                latestVersion: result.latest_version,
                currentVersion: result.current_version,
                downloadUrl: result.download_url,
                source: result.source,
                channel: result.channel,
            });

            if (result.has_update) {
                const sourceMsg = result.source && result.source !== 'GitHub API' ? ` (via ${result.source})` : '';
                showToast(t('settings.about.new_version_available', { version: result.latest_version }) + sourceMsg, 'info');
                setIsUpdateConfirmOpen(true);
            } else {
                showToast(t('settings.about.latest_version'), 'success');
            }
        } catch (error) {
            showToast(`${t('settings.about.update_check_failed')}: ${error}`, 'error');
        } finally {
            setIsCheckingUpdate(false);
        }
    };

    const handleConfirmUpdate = async () => {
        setIsUpdateConfirmOpen(false);
        // If installed via Homebrew, user didn't choose native update, and updating to a stable release, use Homebrew upgrade.
        // For Beta updates or when user switches to native update, use native auto-updater because Homebrew Cask only tracks stable.
        const shouldUseBrew = isBrewInstalled && !preferNativeUpdate && updateInfo?.channel !== 'beta';
        if (shouldUseBrew) {
            handleBrewUpgrade();
            return;
        }
        if (isTauri()) {
            try {
                await emit('app://trigger-update');
            } catch (err) {
                console.error('Failed to trigger update event:', err);
                if (updateInfo?.downloadUrl) {
                    window.open(updateInfo.downloadUrl, '_blank', 'noopener,noreferrer');
                }
            }
        } else if (updateInfo?.downloadUrl) {
            window.open(updateInfo.downloadUrl, '_blank', 'noopener,noreferrer');
        }
    };

    const handleBrewUpgrade = async () => {
        setIsBrewConfirmOpen(false);
        setIsBrewUpgrading(true);
        try {
            await invoke<string>('brew_upgrade_cask');
            setUpdateInfo(null);
            setIsBrewSuccessOpen(true);
        } catch (error) {
            const errKey = String(error);
            const errMsg = t(`settings.about.brew_error_${errKey}`, t('settings.about.brew_upgrade_failed'));
            showToast(errMsg, 'error');
        } finally {
            setIsBrewUpgrading(false);
        }
    };

    // Handle opening cache clear dialog
    const handleOpenClearCacheDialog = async () => {
        try {
            const paths = await invoke<string[]>('get_antigravity_cache_paths');
            setCachePaths(paths);
            setIsClearCacheOpen(true);
        } catch (error) {
            // If no cache paths found, still allow opening the dialog
            setCachePaths([]);
            setIsClearCacheOpen(true);
        }
    };

    // Handle clearing Antigravity cache
    const confirmClearAntigravityCache = async () => {
        setIsClearingCache(true);
        try {
            const result = await invoke<{
                cleared_paths: string[];
                total_size_freed: number;
                errors: string[];
            }>('clear_antigravity_cache');

            const sizeMB = (result.total_size_freed / 1024 / 1024).toFixed(2);

            if (result.cleared_paths.length > 0) {
                showToast(t('settings.advanced.cache_cleared_success', { size: sizeMB }), 'success');
            } else if (result.errors.length > 0) {
                showToast(`${t('common.error')}: ${result.errors[0]}`, 'error');
            } else {
                showToast(t('settings.advanced.cache_not_found'), 'info');
            }
        } catch (error) {
            showToast(`${t('common.error')}: ${error}`, 'error');
        } finally {
            setIsClearingCache(false);
            setIsClearCacheOpen(false);
        }
    };

    return (
        <motion.div
            initial={{ opacity: 0, y: 10 }}
            animate={{ opacity: 1, y: 0 }}
            transition={{ duration: 0.2, ease: "easeOut" }}
            className="h-full w-full overflow-y-auto"
        >
            <div className="p-5 space-y-4 max-w-7xl mx-auto">
                {/* 顶部工具栏：Tab 导航和保存按钮 */}
                <div className="flex justify-between items-center">
                    {/* Tab 导航 - 采用顶部导航栏样式：外层灰色容器 */}
                    <div className="flex items-center gap-1 bg-gray-100 dark:bg-base-200 rounded-full p-1 w-fit">
                        <button
                            className={`px-6 py-2 rounded-full text-sm font-medium transition-all ${activeTab === 'general'
                                ? 'bg-gray-200 dark:bg-gray-700 text-gray-900 dark:text-gray-100 shadow-sm'
                                : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200'
                                }`}
                            aria-pressed={activeTab === 'general'}
                            onClick={() => startTransition(() => setActiveTab('general'))}
                        >
                            {t('settings.tabs.general')}
                        </button>
                        <button
                            className={`px-6 py-2 rounded-full text-sm font-medium transition-all ${activeTab === 'account'
                                ? 'bg-gray-200 dark:bg-gray-700 text-gray-900 dark:text-gray-100 shadow-sm'
                                : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200'
                                }`}
                            aria-pressed={activeTab === 'account'}
                            onClick={() => startTransition(() => setActiveTab('account'))}
                        >
                            {t('settings.tabs.account')}
                        </button>
                        <button
                            className={`px-6 py-2 rounded-full text-sm font-medium transition-all ${activeTab === 'proxy'
                                ? 'bg-gray-200 dark:bg-gray-700 text-gray-900 dark:text-gray-100 shadow-sm'
                                : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200'
                                }`}
                            aria-pressed={activeTab === 'proxy'}
                            onClick={() => startTransition(() => setActiveTab('proxy'))}
                        >
                            {t('settings.tabs.proxy')}
                        </button>
                        <button
                            className={`px-6 py-2 rounded-full text-sm font-medium transition-all ${activeTab === 'advanced'
                                ? 'bg-gray-200 dark:bg-gray-700 text-gray-900 dark:text-gray-100 shadow-sm'
                                : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200'
                                }`}
                            aria-pressed={activeTab === 'advanced'}
                            onClick={() => startTransition(() => setActiveTab('advanced'))}
                        >
                            {t('settings.tabs.advanced')}
                        </button>
                        <button
                            className={`px-6 py-2 rounded-full text-sm font-medium transition-all ${activeTab === 'debug'
                                ? 'bg-gray-200 dark:bg-gray-700 text-gray-900 dark:text-gray-100 shadow-sm'
                                : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200'
                                }`}
                            aria-pressed={activeTab === 'debug'}
                            onClick={() => startTransition(() => setActiveTab('debug'))}
                        >
                            {t('settings.tabs.debug')}
                        </button>
                        <button
                            className={`px-6 py-2 rounded-full text-sm font-medium transition-all ${activeTab === 'about'
                                ? 'bg-gray-200 dark:bg-gray-700 text-gray-900 dark:text-gray-100 shadow-sm'
                                : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-200'
                                }`}
                            aria-pressed={activeTab === 'about'}
                            onClick={() => startTransition(() => setActiveTab('about'))}
                        >
                            {t('settings.tabs.about')}
                        </button>
                    </div>

                    <button
                        type="button"
                        className="px-4 py-2 bg-blue-600 text-white text-sm font-medium rounded-lg hover:bg-blue-700 transition-colors flex items-center gap-2 shadow-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2"
                        onClick={handleSave}
                    >
                        <Save className="w-4 h-4" aria-hidden="true" />
                        {t('settings.save')}
                    </button>
                </div>

                {/* 设置表单 */}
                <div className="bg-white dark:bg-base-100 rounded-2xl p-6 shadow-sm border border-gray-100 dark:border-base-200">
                    {/* 通用设置 */}
                    {activeTab === 'general' && (
                        <div className="space-y-6">
                            <h2 className="text-lg font-semibold text-gray-900 dark:text-base-content">{t('settings.general.title')}</h2>

                            {/* 语言选择 */}
                            <div>
                                <label htmlFor="settings-general-language" className="block text-sm font-medium text-gray-900 dark:text-base-content mb-2">{t('settings.general.language')}</label>
                                <select
                                    id="settings-general-language"
                                    className="w-full px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg focus:outline-none focus:ring-2 focus:ring-blue-500 focus:border-transparent text-gray-900 dark:text-base-content bg-gray-50 dark:bg-base-200"
                                    value={formData.language}
                                    onChange={(e) => {
                                        const newLang = e.target.value;
                                        setFormData({ ...formData, language: newLang });
                                        updateLanguage(newLang);
                                    }}
                                >
                                    <option value="zh">简体中文</option>
                                    <option value="zh-TW">繁體中文</option>
                                    <option value="en">English</option>
                                    <option value="ja">日本語</option>
                                    <option value="tr">Türkçe</option>
                                    <option value="vi">Tiếng Việt</option>
                                    <option value="pt">Português</option>
                                    <option value="ko">한국어</option>
                                    <option value="ru">Русский</option>
                                    <option value="ar">العربية</option>
                                    <option value="es">Español</option>
                                    <option value="my">Bahasa Melayu</option>
                                </select>
                            </div>

                            {/* 主题选择 */}
                            <div>
                                <label htmlFor="settings-general-theme" className="block text-sm font-medium text-gray-900 dark:text-base-content mb-2">{t('settings.general.theme')}</label>
                                <select
                                    id="settings-general-theme"
                                    className="w-full px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg focus:outline-none focus:ring-2 focus:ring-blue-500 focus:border-transparent text-gray-900 dark:text-base-content bg-gray-50 dark:bg-base-200"
                                    value={formData.theme}
                                    onChange={(e) => {
                                        const newTheme = e.target.value;
                                        setFormData({ ...formData, theme: newTheme });
                                        updateTheme(newTheme);
                                    }}
                                >
                                    <option value="light">{t('settings.general.theme_light')}</option>
                                    <option value="dark">{t('settings.general.theme_dark')}</option>
                                    <option value="system">{t('settings.general.theme_system')}</option>
                                </select>
                            </div>

                            {/* 界面与字体缩放 */}
                            <div>
                                <div className="flex justify-between items-center mb-2">
                                    <label htmlFor="settings-general-ui-zoom" className="block text-sm font-medium text-gray-900 dark:text-base-content">
                                        {t('settings.general.ui_zoom', '界面与字体缩放')}
                                    </label>
                                    <span className="text-xs text-gray-500 dark:text-gray-400">
                                        Cmd / Ctrl + / - / 0
                                    </span>
                                </div>
                                <select
                                    id="settings-general-ui-zoom"
                                    className="w-full px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg focus:outline-none focus:ring-2 focus:ring-blue-500 focus:border-transparent text-gray-900 dark:text-base-content bg-gray-50 dark:bg-base-200"
                                    value={uiZoom}
                                    onChange={(e) => {
                                        // applyZoom dispatches 'app-ui-zoom-change', which syncs uiZoom
                                        applyZoom(Number(e.target.value));
                                    }}
                                >
                                    {ZOOM_LEVELS.map((level) => (
                                        <option key={level} value={level}>
                                            {level}%{level === 100 ? ` (${t('settings.general.ui_zoom_default', '默认')})` : ''}{level === 120 ? ` (${t('settings.general.ui_zoom_recommended', '推荐大屏')})` : ''}
                                        </option>
                                    ))}
                                </select>
                                <p className="mt-1 text-xs text-gray-500 dark:text-gray-400">
                                    {t('settings.general.ui_zoom_desc', '调整软件整体界面和字体大小，支持随时使用快捷键 Cmd/Ctrl + / - / 0 快速缩放')}
                                </p>
                            </div>

                            {/* 开机自动启动 */}
                            <div className="space-y-3">
                                <div className="flex items-center justify-between gap-4 p-4 bg-gray-50 dark:bg-base-200 rounded-lg border border-gray-100 dark:border-base-300">
                                    <div>
                                        <div className="flex items-center gap-2">
                                            <label
                                                htmlFor="settings-general-auto-launch"
                                                className={cn(
                                                    "font-medium text-gray-900 dark:text-base-content",
                                                    isTauri() && !autoLaunchPending && "cursor-pointer"
                                                )}
                                            >
                                                {t('settings.general.auto_launch')}
                                            </label>
                                            {!isTauri() && (
                                                <span className="text-xs text-orange-500 dark:text-orange-400">
                                                    {t('settings.web_mode_limitation', '(Web 模式不支持)')}
                                                </span>
                                            )}
                                        </div>
                                        <p className="text-sm text-gray-600 dark:text-gray-400 mt-1">{t('settings.general.auto_launch_desc')}</p>
                                    </div>
                                    <label
                                        className={cn(
                                            "relative inline-flex items-center shrink-0",
                                            !isTauri() || autoLaunchPending ? "cursor-not-allowed opacity-60" : "cursor-pointer"
                                        )}
                                    >
                                        <input
                                            id="settings-general-auto-launch"
                                            type="checkbox"
                                            className="sr-only peer"
                                            disabled={!isTauri() || autoLaunchPending}
                                            checked={autoLaunchEnabled}
                                            onChange={async (e) => {
                                                if (!isTauri() || autoLaunchPending) return;
                                                const enabled = e.target.checked;
                                                setAutoLaunchPending(true);
                                                try {
                                                    await mutateConfig(() => invoke('toggle_auto_launch', { enable: enabled }));
                                                    autoLaunchLoadedRef.current = true;
                                                    setAutoLaunchEnabled(enabled);
                                                    showToast(enabled ? t('settings.general.auto_launch_enabled') : t('settings.general.auto_launch_disabled'), 'success');
                                                } catch (error) {
                                                    showToast(`${t('common.error')}: ${error}`, 'error');
                                                } finally {
                                                    setAutoLaunchPending(false);
                                                }
                                            }}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500"></div>
                                    </label>
                                </div>

                                {shouldShowQuietAutostart(isTauri(), autoLaunchEnabled) && (
                                    <div className="ml-4 pl-3 border-l-2 border-gray-200 dark:border-base-300">
                                        <div className="flex items-center justify-between gap-4 p-4 bg-gray-50 dark:bg-base-200 rounded-lg border border-gray-100 dark:border-base-300">
                                            <div>
                                                <label
                                                    htmlFor="settings-general-quiet-autostart"
                                                    className="font-medium text-gray-900 dark:text-base-content cursor-pointer"
                                                >
                                                    {t('settings.general.quiet_autostart')}
                                                </label>
                                                <p className="text-sm text-gray-600 dark:text-gray-400 mt-1">{t('settings.general.quiet_autostart_desc')}</p>
                                            </div>
                                            <label className="relative inline-flex items-center shrink-0 cursor-pointer">
                                                <input
                                                    id="settings-general-quiet-autostart"
                                                    type="checkbox"
                                                    className="sr-only peer"
                                                    checked={formData.quiet_autostart !== false}
                                                    onChange={async (e) => {
                                                        const enabled = e.target.checked;
                                                        const next = { ...formData, quiet_autostart: enabled };
                                                        setFormData(next);
                                                        if (!config) {
                                                            return;
                                                        }
                                                        try {
                                                            await saveConfig(next);
                                                            showToast(enabled ? t('settings.general.quiet_autostart_enabled') : t('settings.general.quiet_autostart_disabled'), 'success');
                                                        } catch (error) {
                                                            showToast(`${t('common.error')}: ${error}`, 'error');
                                                        }
                                                    }}
                                                />
                                                <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500"></div>
                                            </label>
                                        </div>
                                    </div>
                                )}
                            </div>

                            {/* 自动检查更新 */}
                            <>
                                <div className="flex items-center justify-between p-4 bg-gray-50 dark:bg-base-200 rounded-lg border border-gray-100 dark:border-base-300">
                                    <div>
                                        <div className="font-medium text-gray-900 dark:text-base-content">{t('settings.general.auto_check_update')}</div>
                                        <p className="text-sm text-gray-600 dark:text-gray-400 mt-1">{t('settings.general.auto_check_update_desc')}</p>
                                    </div>
                                    <label className="relative inline-flex items-center cursor-pointer">
                                        <input
                                            type="checkbox"
                                            className="sr-only peer"
                                            checked={updateSettings.auto_check}
                                            onChange={async (e) => {
                                                const enabled = e.target.checked;
                                                const nextInterval = clampUpdateCheckInterval(
                                                    updateIntervalDraft,
                                                    updateSettings.check_interval_hours
                                                );
                                                try {
                                                    await invoke('save_update_settings', {
                                                        settings: {
                                                            auto_check: enabled,
                                                            check_interval_hours: nextInterval
                                                        }
                                                    });
                                                    setUpdateSettings(prev => ({
                                                        ...prev,
                                                        auto_check: enabled,
                                                        check_interval_hours: nextInterval
                                                    }));
                                                    setUpdateIntervalDraft(String(nextInterval));
                                                    showToast(enabled ? t('settings.general.auto_check_update_enabled') : t('settings.general.auto_check_update_disabled'), 'success');
                                                } catch (error) {
                                                    showToast(`${t('common.error')}: ${error}`, 'error');
                                                }
                                            }}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500"></div>
                                    </label>
                                </div>

                                {/* 检查间隔 */}
                                {updateSettings.auto_check && (
                                    <div className="ml-4">
                                        <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-2">{t('settings.general.update_check_interval')}</label>
                                        <input
                                            type="number"
                                            className="w-32 px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg focus:outline-none focus:ring-2 focus:ring-blue-500 focus:border-transparent text-gray-900 dark:text-base-content bg-gray-50 dark:bg-base-200"
                                            min="1"
                                            max="168"
                                            value={updateIntervalDraft}
                                            onChange={(e) => setUpdateIntervalDraft(e.target.value)}
                                            onBlur={async () => {
                                                const clamped = clampUpdateCheckInterval(
                                                    updateIntervalDraft,
                                                    updateSettings.check_interval_hours
                                                );
                                                setUpdateIntervalDraft(String(clamped));
                                                try {
                                                    await invoke('save_update_settings', {
                                                        settings: {
                                                            auto_check: updateSettings.auto_check,
                                                            check_interval_hours: clamped
                                                        }
                                                    });
                                                    setUpdateSettings(prev => ({ ...prev, check_interval_hours: clamped }));
                                                    showToast(t('settings.general.update_check_interval_saved'), 'success');
                                                } catch (error) {
                                                    showToast(`${t('common.error')}: ${error}`, 'error');
                                                }
                                            }}
                                        />
                                        <p className="text-sm text-gray-500 dark:text-gray-400 mt-2">{t('settings.general.update_check_interval_desc')}</p>
                                    </div>
                                )}

                                {/* 更新通道选择 */}
                                <div className="flex items-center justify-between p-4 bg-gray-50 dark:bg-base-200 rounded-lg border border-gray-100 dark:border-base-300">
                                    <div>
                                        <div className="font-medium text-gray-900 dark:text-base-content">{t('settings.about.update_channel')}</div>
                                        <p className="text-sm text-gray-600 dark:text-gray-400 mt-1">
                                            {updateSettings.update_channel === 'beta'
                                                ? t('settings.about.channel_beta_hint')
                                                : t('settings.about.channel_stable_desc')}
                                        </p>
                                    </div>
                                    <div className="inline-flex p-1 bg-gray-200/80 dark:bg-base-300 rounded-xl border border-gray-300/60 dark:border-base-100">
                                        <button
                                            type="button"
                                            onClick={async () => {
                                                try {
                                                    await invoke('save_update_settings', {
                                                        settings: {
                                                            update_channel: 'stable',
                                                        }
                                                    });
                                                    setUpdateSettings(prev => ({ ...prev, update_channel: 'stable' }));
                                                    showToast(`${t('settings.about.update_channel')}: ${t('settings.about.channel_stable')}`, 'info');
                                                    handleCheckUpdate('stable');
                                                } catch (err) {
                                                    showToast(`${t('common.error')}: ${err}`, 'error');
                                                }
                                            }}
                                            className={`px-3 py-1.5 rounded-lg text-xs font-semibold transition-all ${
                                                updateSettings.update_channel === 'stable'
                                                    ? 'bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm'
                                                    : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white'
                                            }`}
                                        >
                                            {t('settings.about.channel_stable')}
                                        </button>
                                        <button
                                            type="button"
                                            onClick={async () => {
                                                try {
                                                    await invoke('save_update_settings', {
                                                        settings: {
                                                            update_channel: 'beta',
                                                        }
                                                    });
                                                    setUpdateSettings(prev => ({ ...prev, update_channel: 'beta' }));
                                                    showToast(`${t('settings.about.update_channel')}: ${t('settings.about.channel_beta')}`, 'info');
                                                    handleCheckUpdate('beta');
                                                } catch (err) {
                                                    showToast(`${t('common.error')}: ${err}`, 'error');
                                                }
                                            }}
                                            className={`px-3 py-1.5 rounded-lg text-xs font-semibold transition-all flex items-center gap-1 ${
                                                updateSettings.update_channel === 'beta'
                                                    ? 'bg-white dark:bg-base-100 text-amber-600 dark:text-amber-400 shadow-sm'
                                                    : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white'
                                            }`}
                                        >
                                            <span>{t('settings.about.channel_beta')}</span>
                                            <span className="w-1.5 h-1.5 rounded-full bg-amber-500 animate-pulse" />
                                        </button>
                                    </div>
                                </div>
                            </>

                            {/* 轻量模式 (释放内存) */}
                            {isTauri() && (
                                <div className="flex items-center justify-between p-4 bg-gray-50 dark:bg-base-200 rounded-lg border border-gray-100 dark:border-base-300">
                                    <div>
                                        <div className="font-medium text-gray-900 dark:text-base-content">{t('settings.general.lightweight_mode')}</div>
                                        <p className="text-sm text-gray-600 dark:text-gray-400 mt-1">{t('settings.general.lightweight_mode_desc')}</p>
                                    </div>
                                    <label className="relative inline-flex items-center cursor-pointer">
                                        <input
                                            type="checkbox"
                                            className="sr-only peer"
                                            checked={formData.lightweight_mode ?? false}
                                            onChange={(e) => {
                                                const enabled = e.target.checked;
                                                setFormData({ ...formData, lightweight_mode: enabled });
                                            }}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500"></div>
                                    </label>
                                </div>
                            )}

                            {/* 托盘左键单击操作 */}
                            {isTauri() && (
                                <div className="flex items-center justify-between p-4 bg-gray-50 dark:bg-base-200 rounded-lg border border-gray-100 dark:border-base-300">
                                    <div className="pr-4">
                                        <div className="font-medium text-gray-900 dark:text-base-content">
                                            {t('settings.general.tray_click_action')}
                                        </div>
                                        <p className="text-sm text-gray-600 dark:text-gray-400 mt-1">
                                            {t('settings.general.tray_click_action_desc')}
                                        </p>
                                    </div>
                                    <div className="flex items-center bg-gray-200/80 dark:bg-base-300 p-1 rounded-lg shrink-0">
                                        <button
                                            type="button"
                                            onClick={() => setFormData({ ...formData, tray_click_action: 'mini' })}
                                            className={cn(
                                                "px-3 py-1.5 text-xs font-medium rounded-md transition-all cursor-pointer select-none",
                                                (formData.tray_click_action || 'mini') === 'mini'
                                                    ? "bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-xs font-semibold"
                                                    : "text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white"
                                            )}
                                        >
                                            {t('settings.general.tray_click_action_mini_short', 'Mini 悬浮窗')}
                                        </button>
                                        <button
                                            type="button"
                                            onClick={() => setFormData({ ...formData, tray_click_action: 'main' })}
                                            className={cn(
                                                "px-3 py-1.5 text-xs font-medium rounded-md transition-all cursor-pointer select-none",
                                                formData.tray_click_action === 'main'
                                                    ? "bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-xs font-semibold"
                                                    : "text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white"
                                            )}
                                        >
                                            {t('settings.general.tray_click_action_main_short', '主控制台')}
                                        </button>
                                    </div>
                                </div>
                            )}

                                {/* 菜单显示设置 */}
                                <div className="border-t border-gray-200 dark:border-base-200 pt-6 mt-6">
                                    <h3 className="font-medium text-gray-900 dark:text-base-content mb-3">{t('settings.menu.title')}</h3>
                                    <p className="text-sm text-gray-600 dark:text-gray-400 mb-4">
                                        {t('settings.menu.desc')}
                                    </p>
                                    <div className="grid grid-cols-2 lg:grid-cols-4 gap-3">
                                        {[
                                            { path: '/', label: t('nav.dashboard'), icon: LayoutDashboard },
                                            { path: '/accounts', label: t('nav.accounts'), icon: Users },
                                            { path: '/api-proxy', label: t('nav.proxy'), icon: Network },
                                            { path: '/apikey-fun', label: t('nav.apikey_fun', '中转站'), icon: KeyRound },
                                            { path: '/monitor', label: t('nav.call_records'), icon: Activity },
                                            { path: '/token-stats', label: t('nav.token_stats'), icon: BarChart3 },
                                            { path: '/user-token', label: t('nav.user_token', 'User Tokens'), icon: KeySquare },
                                            { path: '/security', label: t('nav.security'), icon: Lock },
                                            { path: '/settings', label: t('nav.settings'), icon: SettingsIcon },
                                        ].map((item) => {
                                            const hiddenItems = formData.hidden_menu_items || [];
                                            const isVisible = !hiddenItems.includes(item.path);
                                            const isSettings = item.path === '/settings';

                                            return (
                                                <button
                                                    key={item.path}
                                                    type="button"
                                                    disabled={isSettings}
                                                    aria-pressed={isVisible}
                                                    onClick={async () => {
                                                        if (!isSettings) {
                                                            const originalConfig = { ...formData };
                                                            const hiddenItems = formData.hidden_menu_items || [];
                                                            const newHiddenItems = isVisible
                                                                ? [...hiddenItems, item.path]
                                                                : hiddenItems.filter(p => p !== item.path);

                                                            // 乐观更新 UI
                                                            const newConfig = {
                                                                ...formData,
                                                                hidden_menu_items: newHiddenItems
                                                            };
                                                            setFormData(newConfig);

                                                            // 尝试保存
                                                            try {
                                                                await saveConfig(newConfig);
                                                            } catch (error) {
                                                                // 保存失败，回滚到原始快照
                                                                setFormData(originalConfig);
                                                                showToast(`保存失败，已恢复设置: ${error}`, 'error');
                                                            }
                                                        }
                                                    }}
                                                    className={`
                                                        relative flex flex-col items-center justify-center gap-3 p-4 rounded-xl border-2 transition-all select-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2
                                                        ${isSettings
                                                            ? 'bg-gray-50 dark:bg-base-200 border-gray-100 dark:border-base-300 opacity-60 cursor-not-allowed'
                                                            : isVisible
                                                                ? 'bg-blue-50/50 dark:bg-blue-900/10 border-blue-500 dark:border-blue-500 shadow-sm cursor-pointer'
                                                                : 'bg-white dark:bg-base-100 border-gray-200 dark:border-base-300 hover:border-gray-300 dark:hover:border-base-content/20 text-gray-600 dark:text-gray-300 cursor-pointer'
                                                        }
                                                    `}
                                                >
                                                    {/* 选中标记 */}
                                                    {isVisible && (
                                                        <div className="absolute top-2 end-2 text-blue-500" aria-hidden="true">
                                                            <CheckCircle2 size={16} fill="currentColor" className="text-white dark:text-base-100" />
                                                        </div>
                                                    )}

                                                    {isSettings && (
                                                        <div className="absolute top-2 end-2 text-xs font-bold text-gray-500 dark:text-gray-400 bg-gray-200 dark:bg-base-300 px-1.5 py-0.5 rounded">
                                                            {t('settings.menu.required')}
                                                        </div>
                                                    )}

                                                    <div className={`
                                                        p-3 rounded-xl transition-colors
                                                        ${isVisible
                                                            ? 'bg-blue-100 dark:bg-blue-900/30 text-blue-600 dark:text-blue-400'
                                                            : 'bg-gray-100 dark:bg-base-200 text-gray-500 dark:text-base-content/60'
                                                        }
                                                    `}>
                                                        <item.icon size={24} aria-hidden="true" />
                                                    </div>

                                                    <span className={`font-medium text-sm ${isVisible ? 'text-blue-900 dark:text-blue-100' : 'text-gray-600 dark:text-gray-300'}`}>
                                                        {item.label}
                                                    </span>
                                                </button>
                                            );
                                        })}
                                    </div>
                                    <p className="text-xs text-gray-500 dark:text-gray-400 mt-4 flex items-center gap-1.5">
                                        <div className="w-1.5 h-1.5 rounded-full bg-gray-400"></div>
                                        {t('settings.menu.selected_items_note')}
                                    </p>
                                </div>
                        </div>
                    )}

                    {/* 账号设置 */}
                    {activeTab === 'account' && (
                        <div className="space-y-4 animate-in fade-in duration-500">
                            {/* 静默常驻模式 */}
                            <div className={`group bg-white dark:bg-base-100 rounded-xl p-5 border transition-all duration-300 shadow-sm ${formData.silent_mode ? 'border-amber-200 dark:border-amber-800/60' : 'border-gray-100 dark:border-base-200 hover:border-amber-200'}`}>
                                <div className="flex items-center justify-between gap-4">
                                    <div className="flex items-center gap-4 min-w-0">
                                        <div className={`w-10 h-10 shrink-0 rounded-xl flex items-center justify-center transition-all duration-300 ${formData.silent_mode ? 'bg-amber-500 text-white' : 'bg-amber-50 dark:bg-amber-900/20 text-amber-600 dark:text-amber-400 group-hover:bg-amber-500 group-hover:text-white'}`}>
                                            <BellOff size={20} />
                                        </div>
                                        <div className="min-w-0">
                                            <label htmlFor="account-silent-mode" className="block font-bold text-gray-900 dark:text-gray-100 cursor-pointer">
                                                {t('settings.account.silent_mode')}
                                            </label>
                                            <p id="account-silent-mode-desc" className="text-xs text-gray-500 dark:text-gray-400 mt-0.5">
                                                {t('settings.account.silent_mode_desc')}
                                            </p>
                                        </div>
                                    </div>
                                    <label htmlFor="account-silent-mode" className="relative inline-flex shrink-0 items-center cursor-pointer">
                                        <input
                                            id="account-silent-mode"
                                            name="silent_mode"
                                            type="checkbox"
                                            role="switch"
                                            aria-describedby="account-silent-mode-desc"
                                            className="sr-only peer"
                                            checked={Boolean(formData.silent_mode)}
                                            onChange={async (e) => {
                                                const previousConfig = { ...formData };
                                                const enabled = e.target.checked;
                                                const newConfig = { ...formData, silent_mode: enabled };
                                                setFormData(newConfig);
                                                try {
                                                    await saveConfig(newConfig);
                                                } catch (error) {
                                                    setFormData(previousConfig);
                                                    showToast(`${t('common.error')}: ${error}`, 'error');
                                                }
                                            }}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 rounded-full peer peer-focus-visible:ring-2 peer-focus-visible:ring-amber-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-amber-500 shadow-inner"></div>
                                    </label>
                                </div>
                                {formData.silent_mode && (
                                    <div className="mt-3 pt-3 border-t border-amber-100 dark:border-amber-900/40 flex items-center gap-2 text-xs text-amber-700 dark:text-amber-300">
                                        <span className="w-1.5 h-1.5 shrink-0 rounded-full bg-amber-500" />
                                        <span>{t('settings.account.silent_mode_active_hint')}</span>
                                    </div>
                                )}
                            </div>

                            {/* 自动刷新配额 */}
                            <div className="group bg-white dark:bg-base-100 rounded-xl p-5 border border-gray-100 dark:border-base-200 hover:border-blue-200 transition-all duration-300 shadow-sm">
                                <div className="flex items-center justify-between">
                                    <div className="flex items-center gap-4">
                                        <div className="w-10 h-10 rounded-xl bg-blue-50 dark:bg-blue-900/20 flex items-center justify-center text-blue-500 group-hover:bg-blue-500 group-hover:text-white transition-all duration-300">
                                            <RefreshCw size={20} />
                                        </div>
                                        <div>
                                            <div className="font-bold text-gray-900 dark:text-gray-100">{t('settings.account.auto_refresh')}</div>
                                            <p className="text-xs text-gray-500 dark:text-gray-400 mt-0.5">{t('settings.account.auto_refresh_desc')}</p>
                                        </div>
                                    </div>
                                    <label className={`relative inline-flex items-center ${formData.quota_protection.enabled ? 'cursor-not-allowed opacity-80' : 'cursor-pointer'}`}>
                                        <input
                                            type="checkbox"
                                            className="sr-only peer"
                                            checked={formData.auto_refresh}
                                            disabled={formData.quota_protection.enabled}
                                            onChange={async (e) => {
                                                const enabled = e.target.checked;
                                                const newConfig = { ...formData, auto_refresh: enabled };
                                                setFormData(newConfig);
                                                // Hot Save
                                                try {
                                                    await saveConfig(newConfig);
                                                } catch (error) {
                                                    showToast(`${t('common.error')}: ${error}`, 'error');
                                                }
                                            }}
                                        />
                                        <div className={`w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500 shadow-inner ${formData.quota_protection.enabled ? 'peer-checked:bg-blue-500' : ''}`}></div>
                                    </label>
                                </div>

                                <div className="mt-5 pt-5 border-t border-gray-50 dark:border-base-300 flex items-center justify-between gap-4 animate-in slide-in-from-top-1 duration-200">
                                    <div className="min-w-0 flex-1">
                                        <div className="text-sm font-bold text-gray-900 dark:text-gray-100">{t('settings.account.startup_refresh')}</div>
                                        <p className="text-xs text-gray-500 dark:text-gray-400 mt-0.5">{t('settings.account.startup_refresh_desc')}</p>
                                        {formData.startup_refresh !== false && (
                                            <div className="mt-2 flex flex-wrap items-center gap-2">
                                                <label className="text-[11px] font-bold text-gray-500 dark:text-gray-400 uppercase tracking-wider">{t('settings.account.refresh_concurrency')}</label>
                                                <input
                                                    type="number"
                                                    className="w-16 px-2 py-1 bg-gray-50 dark:bg-base-200 border border-gray-100 dark:border-base-300 rounded-md focus:ring-2 focus:ring-blue-500 outline-none text-xs font-bold text-blue-600 dark:text-blue-400"
                                                    min="1"
                                                    max="20"
                                                    value={formData.refresh_concurrency ?? 5}
                                                    onChange={(e) => {
                                                        const parsed = parseInt(e.target.value);
                                                        setFormData({
                                                            ...formData,
                                                            refresh_concurrency: Number.isNaN(parsed) ? 5 : Math.min(Math.max(parsed, 1), 20),
                                                        });
                                                    }}
                                                />
                                                <span className="text-[11px] text-gray-500 dark:text-gray-400">{t('settings.account.refresh_concurrency_hint')}</span>
                                            </div>
                                        )}
                                    </div>
                                    <label className="relative inline-flex items-center cursor-pointer">
                                        <input
                                            type="checkbox"
                                            className="sr-only peer"
                                            checked={formData.startup_refresh !== false}
                                            onChange={async (e) => {
                                                const enabled = e.target.checked;
                                                const newConfig = { ...formData, startup_refresh: enabled };
                                                setFormData(newConfig);
                                                // Hot Save
                                                try {
                                                    await saveConfig(newConfig);
                                                } catch (error) {
                                                    showToast(`${t('common.error')}: ${error}`, 'error');
                                                }
                                            }}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500 shadow-inner"></div>
                                    </label>
                                </div>

                                <div className="mt-5 pt-5 border-t border-gray-50 dark:border-base-300 flex flex-wrap items-center gap-6 animate-in slide-in-from-top-1 duration-200">
                                    <div className="flex items-center gap-3">
                                        <label className="text-xs font-bold text-gray-500 dark:text-gray-400 uppercase tracking-wider">{t('settings.account.refresh_interval')}</label>
                                        <div className="relative">
                                            <input
                                                type="number"
                                                className="w-24 px-3 py-2 bg-gray-50 dark:bg-base-200 border border-gray-100 dark:border-base-300 rounded-lg focus:ring-2 focus:ring-blue-500 outline-none text-sm font-bold text-blue-600 dark:text-blue-400"
                                                min="1"
                                                max="35791"
                                                value={formData.refresh_interval}
                                                onChange={(e) => setFormData({ ...formData, refresh_interval: isNaN(parseInt(e.target.value)) ? 1 : Math.min(Math.max(parseInt(e.target.value), 1), 35791) })}
                                            />
                                        </div>
                                    </div>
                                    <div className="flex items-center gap-3">
                                        <label className="text-xs font-bold text-gray-500 dark:text-gray-400 uppercase tracking-wider" title={t('settings.account.idle_refresh_interval_desc', { defaultValue: '留空则与主刷新间隔一致；设为 0 表示仅刷新当前/活跃账号，不自动轮询闲置账号' })}>
                                            {t('settings.account.idle_refresh_interval', { defaultValue: '闲置账号间隔（分钟）' })}
                                        </label>
                                        <div className="relative">
                                            <input
                                                type="number"
                                                className="w-24 px-3 py-2 bg-gray-50 dark:bg-base-200 border border-gray-100 dark:border-base-300 rounded-lg focus:ring-2 focus:ring-blue-500 outline-none text-sm font-bold text-blue-600 dark:text-blue-400"
                                                min="0"
                                                max="35791"
                                                placeholder={t('settings.account.idle_refresh_interval_placeholder', { defaultValue: '同主间隔' })}
                                                value={formData.idle_refresh_interval ?? ''}
                                                onChange={(e) => {
                                                    const raw = e.target.value.trim();
                                                    if (raw === '') {
                                                        setFormData({ ...formData, idle_refresh_interval: null });
                                                    } else {
                                                        const parsed = parseInt(raw, 10);
                                                        setFormData({
                                                            ...formData,
                                                            idle_refresh_interval: isNaN(parsed) ? null : Math.min(Math.max(parsed, 0), 35791)
                                                        });
                                                    }
                                                }}
                                            />
                                        </div>
                                    </div>
                                </div>
                            </div>


                            {/* 经典款自动热切 */}
                            <div className="group bg-white dark:bg-base-100 rounded-xl p-5 border border-gray-100 dark:border-base-200 hover:border-violet-200 transition-all duration-300 shadow-sm">
                                <ClassicAutoSwitch
                                    config={formData.classic_auto_switch}
                                    onChange={async (newConfig) => {
                                        const newFormData = {
                                            ...formData,
                                            classic_auto_switch: newConfig
                                        };
                                        setFormData(newFormData);
                                        try {
                                            await saveConfig(newFormData);
                                        } catch (error) {
                                            showToast(`${t('common.error')}: ${error}`, 'error');
                                        }
                                    }}
                                />
                            </div>

                            {/* 7天周配额智能预热 (Smart Warmup) */}
                            <div className="group bg-white dark:bg-base-100 rounded-xl p-5 border border-gray-100 dark:border-base-200 hover:border-orange-200 transition-all duration-300 shadow-sm">
                                <SmartWarmup
                                    config={formData.scheduled_warmup}
                                    onChange={async (newConfig) => {
                                        const newFormData = {
                                            ...formData,
                                            scheduled_warmup: newConfig
                                        };
                                        setFormData(newFormData);
                                        // Hot Save
                                        try {
                                            await saveConfig(newFormData);
                                        } catch (error) {
                                            showToast(`${t('common.error')}: ${error}`, 'error');
                                        }
                                    }}
                                />
                            </div>

                            {/* 配额保护 (Quota Protection) */}
                            <div className="group bg-white dark:bg-base-100 rounded-xl p-5 border border-gray-100 dark:border-base-200 hover:border-rose-200 transition-all duration-300 shadow-sm">
                                <QuotaProtection
                                    config={formData.quota_protection}
                                    onChange={async (newConfig) => {
                                        const updates: any = {
                                            quota_protection: newConfig
                                        };
                                        // 联动逻辑：开启配额保护时，强制开启后台自动刷新 (不仅仅是预热)
                                        if (newConfig.enabled) {
                                            updates.auto_refresh = true;
                                        }

                                        const newFormData = {
                                            ...formData,
                                            ...updates
                                        };
                                        setFormData(newFormData);

                                        // Hot Save
                                        try {
                                            await saveConfig(newFormData);
                                        } catch (error) {
                                            showToast(`${t('common.error')}: ${error}`, 'error');
                                        }
                                    }}
                                />
                            </div>

                            {/* WSL 远程环境账号同步 */}
                            <div className="group bg-white dark:bg-base-100 rounded-xl p-5 border border-gray-100 dark:border-base-200 hover:border-teal-200 transition-all duration-300 shadow-sm">
                                <div className="flex items-center justify-between">
                                    <div className="flex items-center gap-4">
                                        <div className="w-10 h-10 rounded-xl bg-teal-50 dark:bg-teal-900/20 flex items-center justify-center text-teal-600 dark:text-teal-400 group-hover:bg-teal-500 group-hover:text-white transition-all duration-300">
                                            <Terminal size={20} />
                                        </div>
                                        <div>
                                            <div className="font-bold text-gray-900 dark:text-gray-100">{t('settings.account.wsl_sync_enabled', { defaultValue: '同步更新 WSL 远程环境账号' })}</div>
                                            <p className="text-xs text-gray-500 dark:text-gray-400 mt-0.5">{t('settings.account.wsl_sync_enabled_desc', { defaultValue: '在 Windows 宿主机切换账号时，通过本地 UNC 共享路径自动将 Token 同步至 WSL2 环境，解决 Remote-WSL 双开时远程窗口账号脱节问题。' })}</p>
                                        </div>
                                    </div>
                                    <label className="relative inline-flex items-center cursor-pointer">
                                        <input
                                            type="checkbox"
                                            className="sr-only peer"
                                            checked={formData.wsl_sync_enabled || false}
                                            onChange={async (e) => {
                                                const enabled = e.target.checked;
                                                const newConfig = { ...formData, wsl_sync_enabled: enabled };
                                                setFormData(newConfig);
                                                try {
                                                    await saveConfig(newConfig);
                                                } catch (error) {
                                                    showToast(`${t('common.error')}: ${error}`, 'error');
                                                }
                                            }}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-teal-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-teal-500 shadow-inner"></div>
                                    </label>
                                </div>

                                {formData.wsl_sync_enabled && (
                                    <div className="mt-5 pt-5 border-t border-gray-50 dark:border-base-300 space-y-2 animate-in slide-in-from-top-1 duration-200">
                                        <label className="block text-xs font-bold text-gray-700 dark:text-gray-300">
                                            {t('settings.account.wsl_custom_home', { defaultValue: 'WSL 用户主目录路径（可选）' })}
                                        </label>
                                        <p className="text-xs text-gray-500 dark:text-gray-400">
                                            {t('settings.account.wsl_custom_home_desc', { defaultValue: '留空则自动探测运行中的 WSL 分发版。如需指定特定用户，请输入 UNC 路径，例如：\\\\wsl.localhost\\Ubuntu\\home\\username' })}
                                        </p>
                                        <div className="flex gap-2 mt-1">
                                            <input
                                                type="text"
                                                className="flex-1 px-3 py-2 bg-gray-50 dark:bg-base-200 border border-gray-100 dark:border-base-300 rounded-lg focus:ring-2 focus:ring-teal-500 outline-none text-xs font-mono text-gray-900 dark:text-gray-100"
                                                placeholder="\\wsl.localhost\Ubuntu\home\username"
                                                value={formData.wsl_custom_home || ''}
                                                onChange={(e) => {
                                                    setFormData({
                                                        ...formData,
                                                        wsl_custom_home: e.target.value
                                                    });
                                                }}
                                                onBlur={async () => {
                                                    try {
                                                        await saveConfig(formData);
                                                    } catch (error) {
                                                        showToast(`${t('common.error')}: ${error}`, 'error');
                                                    }
                                                }}
                                            />
                                        </div>
                                    </div>
                                )}
                            </div>
                        </div>
                    )}

                    {/* 高级设置 */}
                    {activeTab === 'advanced' && (
                        <>
                            <div className="space-y-4">
                                {/* 默认导出路径 */}
                                <div>
                                    <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-1">{t('settings.advanced.export_path')}</label>
                                    <div className="flex gap-2">
                                        <input
                                            type="text"
                                            className="flex-1 px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-gray-900 dark:text-base-content font-medium"
                                            value={formData.default_export_path || t('settings.advanced.export_path_placeholder')}
                                            readOnly
                                        />
                                        {formData.default_export_path && (
                                            <button
                                                className="px-4 py-2 border border-gray-200 dark:border-base-300 text-red-600 dark:text-red-400 rounded-lg hover:bg-red-50 dark:hover:bg-red-900/10 transition-colors"
                                                onClick={() => setFormData({ ...formData, default_export_path: undefined })}
                                            >
                                                {t('common.clear')}
                                            </button>
                                        )}
                                        {isTauri() ? (
                                            <button
                                                className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 hover:text-gray-900 dark:hover:text-base-content transition-colors"
                                                onClick={handleSelectExportPath}
                                            >
                                                {t('settings.advanced.select_btn')}
                                            </button>
                                        ) : (
                                            <span className="self-center text-xs text-gray-400 dark:text-gray-500 italic px-2">
                                                {t('settings.web_mode_limitation', '(Web 模式不支持)')}
                                            </span>
                                        )}
                                    </div>
                                    <p className="text-sm text-gray-500 dark:text-gray-400 mt-2">{t('settings.advanced.default_export_path_desc')}</p>
                                </div>

                                {/* 数据目录 */}
                                <div>
                                    <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-1">{t('settings.advanced.data_dir')}</label>
                                    <div className="flex gap-2">
                                        <input
                                            type="text"
                                            className="flex-1 px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-gray-900 dark:text-base-content font-medium"
                                            value={dataDirPath}
                                            readOnly
                                        />
                                        {isTauri() ? (
                                            <>
                                                <button
                                                    className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 hover:text-gray-900 dark:hover:text-base-content transition-colors"
                                                    onClick={handleSelectDataDir}
                                                    disabled={isMigratingDataDir}
                                                >
                                                    {t('settings.advanced.select_btn')}
                                                </button>
                                                <button
                                                    className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 hover:text-gray-900 dark:hover:text-base-content transition-colors"
                                                    onClick={handleOpenDataDir}
                                                >
                                                    {t('settings.advanced.open_btn')}
                                                </button>
                                            </>
                                        ) : (
                                            <span className="self-center text-xs text-gray-400 dark:text-gray-500 italic px-2">
                                                {t('settings.web_mode_limitation', '(Web 模式不支持)')}
                                            </span>
                                        )}
                                    </div>
                                    <p className="text-sm text-gray-500 dark:text-gray-400 mt-2">{t('settings.advanced.data_dir_desc')}</p>
                                </div>

                                {/* 反重力程序路径 */}
                                <div>
                                    <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-1">
                                        {t('settings.advanced.antigravity_path')}
                                    </label>
                                    <div className="flex gap-2">
                                        <input
                                            type="text"
                                            className="flex-1 px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-gray-900 dark:text-base-content font-medium"
                                            value={formData.antigravity_executable || ''}
                                            placeholder={t('settings.advanced.antigravity_path_placeholder')}
                                            onChange={(e) => setFormData({ ...formData, antigravity_executable: e.target.value })}
                                        />
                                        {formData.antigravity_executable && (
                                            <button
                                                className="px-4 py-2 border border-gray-200 dark:border-base-300 text-red-600 dark:text-red-400 rounded-lg hover:bg-red-50 dark:hover:bg-red-900/10 transition-colors"
                                                onClick={() => setFormData({ ...formData, antigravity_executable: undefined })}
                                            >
                                                {t('common.clear')}
                                            </button>
                                        )}
                                        <button
                                            className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors"
                                            onClick={handleDetectAntigravityPath}
                                        >
                                            {t('settings.advanced.detect_btn')}
                                        </button>
                                        {isTauri() ? (
                                            <button
                                                className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors"
                                                onClick={handleSelectAntigravityPath}
                                            >
                                                {t('settings.advanced.select_btn')}
                                            </button>
                                        ) : (
                                            <span className="self-center text-xs text-gray-400 dark:text-gray-500 italic px-2">
                                                {t('settings.web_mode_limitation', '(Web 模式不支持)')}
                                            </span>
                                        )}
                                    </div>
                                    <p className="text-sm text-gray-500 dark:text-gray-400 mt-2">
                                        {t('settings.advanced.antigravity_path_desc')}
                                    </p>
                                </div>

                                {/* Antigravity CLI (agy) 程序路径 */}
                                <div>
                                    <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-1">
                                        {t('settings.advanced.antigravity_cli_path', 'Antigravity CLI (agy) Path')}
                                    </label>
                                    <div className="flex gap-2">
                                        <input
                                            type="text"
                                            className="flex-1 px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-gray-900 dark:text-base-content font-medium"
                                            value={formData.antigravity_cli_executable || ''}
                                            placeholder={t('settings.advanced.antigravity_cli_path_placeholder', '未设置 (将使用自动探测)')}
                                            onChange={(e) => setFormData({ ...formData, antigravity_cli_executable: e.target.value })}
                                        />
                                        {formData.antigravity_cli_executable && (
                                            <button
                                                className="px-4 py-2 border border-gray-200 dark:border-base-300 text-red-600 dark:text-red-400 rounded-lg hover:bg-red-50 dark:hover:bg-red-900/10 transition-colors"
                                                onClick={() => setFormData({ ...formData, antigravity_cli_executable: undefined })}
                                            >
                                                {t('common.clear')}
                                            </button>
                                        )}
                                        <button
                                            className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors"
                                            onClick={handleDetectAntigravityCliPath}
                                        >
                                            {t('settings.advanced.detect_btn')}
                                        </button>
                                        {isTauri() ? (
                                            <button
                                                className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors"
                                                onClick={handleSelectAntigravityCliPath}
                                            >
                                                {t('settings.advanced.select_btn')}
                                            </button>
                                        ) : (
                                            <span className="self-center text-xs text-gray-400 dark:text-gray-500 italic px-2">
                                                {t('settings.web_mode_limitation', '(Web 模式不支持)')}
                                            </span>
                                        )}
                                    </div>
                                    <p className="text-sm text-gray-500 dark:text-gray-400 mt-2">
                                        {t('settings.advanced.antigravity_cli_path_desc', '设置您的命令行客户端 (agy) 的可执行文件路径，用于一键解除账号限制。')}
                                    </p>
                                    
                                    {/* 新增：解密/修补准入限制一键修补按钮 */}
                                    <div className={`mt-3 flex items-center gap-4 p-3 rounded-lg border ${formData.antigravity_cli_executable ? 'bg-blue-50 dark:bg-blue-950/20 border-blue-100 dark:border-blue-900/30' : 'bg-gray-50 dark:bg-gray-800 border-gray-200 dark:border-gray-700'}`}>
                                        <div className="flex-1">
                                            <h4 className={`text-sm font-semibold ${formData.antigravity_cli_executable ? 'text-blue-900 dark:text-blue-200' : 'text-gray-500 dark:text-gray-400'}`}>
                                                {t('settings.advanced.patch_eligibility_title', '账号准入限制解除')}
                                            </h4>
                                            <p className={`text-xs mt-0.5 ${formData.antigravity_cli_executable ? 'text-blue-700 dark:text-blue-300/80' : 'text-gray-400 dark:text-gray-500'}`}>
                                                {t('settings.advanced.patch_eligibility_desc', '新版 agy 二进制强制拦截未授权账号，此操作一键跳过本地准入拦截检查。')}
                                                {!formData.antigravity_cli_executable && ` (${t('settings.advanced.cli_path_required_hint', { defaultValue: 'Set or detect path above first' })})`}
                                            </p>
                                        </div>
                                        <button
                                            className={`px-4 py-2 rounded-lg transition-colors font-medium text-sm shadow-sm ${formData.antigravity_cli_executable ? 'bg-blue-600 hover:bg-blue-700 active:bg-blue-800 text-white' : 'bg-gray-200 dark:bg-gray-700 text-gray-400 dark:text-gray-500 cursor-not-allowed'}`}
                                            disabled={!formData.antigravity_cli_executable}
                                            onClick={async () => {
                                                if (!formData.antigravity_cli_executable) return;
                                                try {
                                                    const res = await invoke<string>('patch_agy_binary', { filePath: formData.antigravity_cli_executable });
                                                    showToast(res, 'success');
                                                } catch (err) {
                                                    showToast(String(err), 'error');
                                                }
                                            }}
                                        >
                                            {t('settings.advanced.patch_btn', '一键解除')}
                                        </button>
                                    </div>
                                </div>

                                {/* Antigravity IDE 程序路径 */}
                                <div>
                                    <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-1">
                                        {t('settings.advanced.antigravity_ide_path', 'Antigravity IDE Path')}
                                    </label>
                                    <div className="flex gap-2">
                                        <input
                                            type="text"
                                            className="flex-1 px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-gray-900 dark:text-base-content font-medium"
                                            value={formData.antigravity_ide_executable || ''}
                                            placeholder={t('settings.advanced.antigravity_ide_path_placeholder', 'D:\\Antigravity\\Antigravity.exe')}
                                            onChange={(e) => setFormData({ ...formData, antigravity_ide_executable: e.target.value })}
                                        />
                                        {formData.antigravity_ide_executable && (
                                            <button
                                                className="px-4 py-2 border border-gray-200 dark:border-base-300 text-red-600 dark:text-red-400 rounded-lg hover:bg-red-50 dark:hover:bg-red-900/10 transition-colors"
                                                onClick={() => setFormData({ ...formData, antigravity_ide_executable: undefined })}
                                            >
                                                {t('common.clear')}
                                            </button>
                                        )}
                                        {isTauri() ? (
                                            <button
                                                className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors"
                                                onClick={handleSelectAntigravityIdePath}
                                            >
                                                {t('settings.advanced.select_btn')}
                                            </button>
                                        ) : (
                                            <span className="self-center text-xs text-gray-400 dark:text-gray-500 italic px-2">
                                                {t('settings.web_mode_limitation', '(Web 模式不支持)')}
                                            </span>
                                        )}
                                    </div>
                                    <p className="text-sm text-gray-500 dark:text-gray-400 mt-2">
                                        {t('settings.advanced.antigravity_ide_path_desc', 'Specify the executable path for Antigravity IDE (code editor). Once set, account switching will strictly protect processes at this path from being terminated.')}
                                    </p>
                                </div>

                                {/* 反重力程序启动参数 */}
                                <div>
                                    <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-1">
                                        {t('settings.advanced.antigravity_args')}
                                    </label>
                                    <div className="flex gap-2">
                                        <input
                                            type="text"
                                            className="flex-1 px-4 py-4 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-gray-900 dark:text-base-content font-medium"
                                            value={formData.antigravity_args ? formData.antigravity_args.join(' ') : ''}
                                            placeholder={t('settings.advanced.antigravity_args_placeholder')}
                                            onChange={(e) => {
                                                const args = e.target.value.trim() === '' ? [] : e.target.value.split(' ').map(arg => arg.trim()).filter(arg => arg !== '');
                                                setFormData({ ...formData, antigravity_args: args });
                                            }}
                                        />
                                        <button
                                            className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-100 dark:hover:bg-base-200 transition-colors"
                                            onClick={async () => {
                                                try {
                                                    const args = await invoke<string[]>('get_antigravity_args');
                                                    setFormData({ ...formData, antigravity_args: args });
                                                    showToast(t('settings.advanced.antigravity_args_detected'), 'success');
                                                } catch (error) {
                                                    showToast(`${t('settings.advanced.antigravity_args_detect_error')}: ${error}`, 'error');
                                                }
                                            }}
                                        >
                                            {t('settings.advanced.detect_args_btn')}
                                        </button>
                                    </div>
                                    <p className="text-sm text-gray-500 dark:text-gray-400 mt-2">
                                        {t('settings.advanced.antigravity_args_desc')}
                                    </p>
                                </div>

                                {/* 官方 Hub 客户端指纹与动态探测 */}
                                <div className="border-t border-gray-200 dark:border-base-200 pt-4">
                                    <div className="flex items-center justify-between mb-2">
                                        <div className="flex items-center gap-2">
                                            <h3 className="font-medium text-gray-900 dark:text-base-content">
                                                {t('proxy.config.hub.title', { defaultValue: '官方 Hub 客户端指纹' })}
                                            </h3>
                                            <HelpTooltip text={t('proxy.config.hub.tooltip', { defaultValue: '出站流量对齐 Google 官方 Antigravity Hub 原生客户端特征，自动维护版本号与构建 CL 编号以规避 429 配额限制。' })} />
                                            {hubFingerprint && (
                                                <span className={cn(
                                                    "text-xs px-2 py-0.5 rounded-full font-mono font-medium",
                                                    hubFingerprint.source === 'custom' && "bg-blue-100 text-blue-700 dark:bg-blue-900/40 dark:text-blue-300",
                                                    hubFingerprint.source === 'remote' && "bg-emerald-100 text-emerald-700 dark:bg-emerald-900/40 dark:text-emerald-300",
                                                    hubFingerprint.source === 'local' && "bg-purple-100 text-purple-700 dark:bg-purple-900/40 dark:text-purple-300",
                                                    hubFingerprint.source === 'baseline' && "bg-gray-100 text-gray-700 dark:bg-base-300 dark:text-gray-300",
                                                )}>
                                                    {hubFingerprint.source === 'custom' ? t('proxy.config.hub.source_custom', { defaultValue: '自定义' })
                                                        : hubFingerprint.source === 'remote' ? t('proxy.config.hub.source_remote', { defaultValue: '远端探测' })
                                                        : hubFingerprint.source === 'local' ? t('proxy.config.hub.source_local', { defaultValue: '本地应用' })
                                                        : t('proxy.config.hub.source_baseline', { defaultValue: '稳态基准' })}
                                                </span>
                                            )}
                                        </div>
                                        <button
                                            type="button"
                                            onClick={handleDetectHubFingerprint}
                                            disabled={detectingHub}
                                            className="px-3 py-1.5 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-100 dark:hover:bg-base-200 transition-colors text-sm flex items-center gap-1.5"
                                        >
                                            <RefreshCw className={cn("w-3.5 h-3.5", detectingHub && "animate-spin")} />
                                            <span>{t('proxy.config.hub.detect_button', { defaultValue: '动态探测' })}</span>
                                        </button>
                                    </div>

                                    {/* 生效的 User-Agent 预览 */}
                                    <div className="bg-gray-50 dark:bg-base-200 border border-gray-200 dark:border-base-300 rounded-lg p-3 text-xs font-mono text-gray-700 dark:text-gray-300 break-all select-all flex items-center justify-between gap-2 mb-3">
                                        <span className="truncate">
                                            {hubFingerprint?.user_agent || 'antigravity/hub/2.23.1 (...) cl=998881661'}
                                        </span>
                                        <button
                                            type="button"
                                            onClick={() => {
                                                if (hubFingerprint?.user_agent) {
                                                    copyToClipboard(hubFingerprint.user_agent);
                                                    setCopiedHubUa(true);
                                                    setTimeout(() => setCopiedHubUa(false), 2000);
                                                }
                                            }}
                                            className="p-1.5 text-gray-400 hover:text-gray-600 dark:hover:text-gray-200 rounded transition-colors shrink-0"
                                            title={t('common.copy')}
                                        >
                                            {copiedHubUa ? <Check className="w-4 h-4 text-emerald-500" /> : <Copy className="w-4 h-4" />}
                                        </button>
                                    </div>

                                    {/* Upstream Hub UA platform: preserve Windows default, opt in to Linux. */}
                                    <div className="mb-3">
                                        <label className="block text-xs font-medium text-gray-700 dark:text-gray-300 mb-1">
                                            {t('proxy.config.hub.platform_label', { defaultValue: '客户端 User-Agent 平台' })}
                                        </label>
                                        <select
                                            value={formData.proxy?.hub_platform || 'windows'}
                                            onChange={(e) => {
                                                setFormData({
                                                    ...formData,
                                                    proxy: {
                                                        ...formData.proxy,
                                                        hub_platform: e.target.value as 'windows' | 'linux',
                                                    }
                                                });
                                            }}
                                            className="w-full px-3 py-2 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-sm text-gray-900 dark:text-base-content focus:outline-none focus:ring-2 focus:ring-blue-500"
                                        >
                                            <option value="windows">{t('proxy.config.hub.platform_windows', { defaultValue: 'Windows x64（默认，已校准）' })}</option>
                                            <option value="linux">{t('proxy.config.hub.platform_linux', { defaultValue: 'Linux x64（可选）' })}</option>
                                        </select>
                                        {formData.proxy?.hub_platform === 'linux' && (
                                            <p className="text-xs text-amber-700 dark:text-amber-400 mt-1.5">
                                                {t('proxy.config.hub.platform_linux_warning', {
                                                    defaultValue: 'Linux 从自己的更新清单检查最新版本；实际 User-Agent 的版本与 CL 仍按现有自定义/本地探测规则管理，不会拼接尚未匹配的最新版本。'
                                                })}
                                            </p>
                                        )}
                                    </div>

                                    {/* Hub Version & CL 自定义输入框 */}
                                    <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
                                        <div>
                                            <label className="block text-xs font-medium text-gray-700 dark:text-gray-300 mb-1">
                                                {t('proxy.config.hub.version_label', { defaultValue: 'Hub 版本号 (Version)' })}
                                            </label>
                                            <input
                                                type="text"
                                                value={formData.proxy?.hub_version || ''}
                                                onChange={(e) => {
                                                    const v = e.target.value.trim();
                                                    setFormData({
                                                        ...formData,
                                                        proxy: {
                                                            ...formData.proxy,
                                                            hub_version: v || undefined,
                                                        }
                                                    });
                                                }}
                                                placeholder={hubFingerprint?.version || '2.23.1 (自动)'}
                                                className="w-full px-3 py-2 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-sm font-mono text-gray-900 dark:text-base-content focus:outline-none focus:ring-2 focus:ring-blue-500"
                                            />
                                        </div>
                                        <div>
                                            <label className="block text-xs font-medium text-gray-700 dark:text-gray-300 mb-1">
                                                {t('proxy.config.hub.cl_label', { defaultValue: 'Piper 构建编号 (CL)' })}
                                            </label>
                                            <input
                                                ref={hubClInputRef}
                                                type="text"
                                                value={formData.proxy?.hub_cl || ''}
                                                onChange={(e) => {
                                                    const c = e.target.value.trim();
                                                    setFormData({
                                                        ...formData,
                                                        proxy: {
                                                            ...formData.proxy,
                                                            hub_cl: c || undefined,
                                                        }
                                                    });
                                                }}
                                                placeholder={hubFingerprint?.cl || '998881661 (自动)'}
                                                className="w-full px-3 py-2 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-sm font-mono text-gray-900 dark:text-base-content focus:outline-none focus:ring-2 focus:ring-blue-500"
                                            />
                                        </div>
                                    </div>
                                    {/* Version / CL 成对校验提醒 */}
                                    {(Boolean(formData.proxy?.hub_version?.trim()) !== Boolean(formData.proxy?.hub_cl?.trim())) && (
                                        <p className="mt-2 text-xs text-amber-700 dark:text-amber-400">
                                            {t('proxy.config.hub.pair_required_error', {
                                                defaultValue: 'Hub 版本号 (Version) 与 Piper 构建编号 (CL) 必须成对填写，或同时留空以恢复自动/稳态基准。'
                                            })}
                                        </p>
                                    )}
                                    {/* 官方新版本可用提示 Banner */}
                                    {hubFingerprint?.update_available && hubFingerprint.latest_remote_version && (
                                        <div className="mt-3 bg-amber-50/60 dark:bg-amber-900/20 border border-amber-200/60 dark:border-amber-800/30 rounded-lg p-2.5 text-xs text-amber-700 dark:text-amber-400 flex items-center justify-between gap-2 flex-wrap">
                                            <span className="leading-relaxed flex-1 min-w-[200px]">
                                                {isTauri()
                                                    ? t('proxy.config.hub.banner_newer_available', {
                                                        latest: hubFingerprint.latest_remote_version,
                                                        defaultValue: `💡 检测到官方 Hub 已发布新版本 v${hubFingerprint.latest_remote_version}。更新本地官方客户端后点击「动态探测」，可自动提取并同步最新 CL。`
                                                    })
                                                    : t('proxy.config.hub.banner_newer_available_web', {
                                                        latest: hubFingerprint.latest_remote_version,
                                                        defaultValue: `💡 检测到官方 Hub 已发布新版本 v${hubFingerprint.latest_remote_version}。Web/Docker 模式无法从本地客户端自动提取 CL；可在上方成对填写 Version 与对应的 CL 并保存，或等待后续镜像更新内置基准。`
                                                    })}
                                            </span>
                                            <button
                                                type="button"
                                                onClick={() => {
                                                    const latestVer = hubFingerprint.latest_remote_version;
                                                    if (!latestVer) return;
                                                    setFormData({
                                                        ...formData,
                                                        proxy: {
                                                            ...formData.proxy,
                                                            hub_version: latestVer,
                                                        }
                                                    });
                                                    setTimeout(() => hubClInputRef.current?.focus(), 0);
                                                }}
                                                className="px-2.5 py-1 rounded-md border border-amber-300 dark:border-amber-700/60 bg-white/80 dark:bg-amber-950/40 text-amber-800 dark:text-amber-300 hover:bg-amber-100/80 dark:hover:bg-amber-900/50 transition-colors font-medium shrink-0"
                                            >
                                                {t('proxy.config.hub.fill_latest_version', {
                                                    latest: hubFingerprint.latest_remote_version,
                                                    defaultValue: `填入 v${hubFingerprint.latest_remote_version}`
                                                })}
                                            </button>
                                        </div>
                                    )}

                                    <p className="text-xs text-gray-500 dark:text-gray-400 mt-2">
                                        {t('proxy.config.hub.tooltip', { defaultValue: '出站流量对齐 Google 官方 Antigravity Hub 原生客户端特征，自动维护版本号与构建 CL 编号以规避 429 配额限制。' })}
                                    </p>
                                </div>

                                {/* Antigravity 缓存清理 */}
                                <div className="border-t border-gray-200 dark:border-base-200 pt-4">
                                    <h3 className="font-medium text-gray-900 dark:text-base-content mb-3">{t('settings.advanced.antigravity_cache_title')}</h3>
                                    <div className="bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-700/30 rounded-lg p-3 mb-3">
                                        <p className="text-sm text-amber-700 dark:text-amber-400">{t('settings.advanced.antigravity_cache_warning')}</p>
                                    </div>
                                    <div className="bg-gray-50 dark:bg-base-200 border border-gray-200 dark:border-base-300 rounded-lg p-3 mb-3">
                                        <p className="text-sm text-gray-600 dark:text-gray-400">{t('settings.advanced.antigravity_cache_desc')}</p>
                                    </div>
                                    <div className="flex items-center gap-4">
                                        <button
                                            className="px-4 py-2 border border-orange-300 dark:border-orange-700 text-orange-700 dark:text-orange-400 rounded-lg hover:bg-orange-50 dark:hover:bg-orange-900/20 transition-colors"
                                            onClick={handleOpenClearCacheDialog}
                                        >
                                            {t('settings.advanced.clear_antigravity_cache')}
                                        </button>
                                    </div>
                                </div>

                            </div>
                        </>
                    )}


                    {/* 调试设置 */}
                    {activeTab === 'debug' && (
                        <div className="space-y-6 animate-in fade-in duration-500">
                            {/* 调试控制台（纯内存实时日志） */}
                            <div className="space-y-3">
                                <div className="flex items-center justify-between p-4 bg-gray-50 dark:bg-base-200 rounded-lg border border-gray-100 dark:border-base-300">
                                    <div>
                                        <div className="font-medium text-gray-900 dark:text-base-content">
                                            {t('settings.debug.title')}
                                        </div>
                                        <p className="text-sm text-gray-600 dark:text-gray-400 mt-1">
                                            {t('settings.debug.desc')}
                                        </p>
                                    </div>
                                    <label className="relative inline-flex items-center cursor-pointer">
                                        <input
                                            type="checkbox"
                                            className="sr-only peer"
                                            checked={isEnabled}
                                            onChange={(e) => e.target.checked ? enable() : disable()}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500"></div>
                                        <span className="ml-3 text-sm font-medium text-gray-700 dark:text-gray-300">
                                            {isEnabled ? t('settings.debug.enabled') : t('settings.debug.disabled')}
                                        </span>
                                    </label>
                                </div>

                                {isEnabled && (
                                    <div className="h-[calc(100vh-420px)] min-h-[360px]">
                                        <DebugConsole embedded />
                                    </div>
                                )}
                            </div>

                            {/* 调试日志（完整请求/响应报文落盘） */}
                            <div className="border-t border-gray-200 dark:border-base-200 pt-5">
                                <div className="space-y-3">
                                    <div className="flex items-center justify-between p-4 bg-gray-50 dark:bg-base-200 rounded-lg border border-gray-100 dark:border-base-300">
                                        <div>
                                            <div className="font-medium text-gray-900 dark:text-base-content">
                                                {t('settings.advanced.debug_logs_title')}
                                            </div>
                                            <p className="text-sm text-gray-600 dark:text-gray-400 mt-1">
                                                {t('settings.advanced.debug_logs_enable_desc')}
                                            </p>
                                        </div>
                                        <label className="relative inline-flex items-center cursor-pointer">
                                            <input
                                                type="checkbox"
                                                className="sr-only peer"
                                                checked={formData.proxy?.debug_logging?.enabled ?? false}
                                                onChange={(e: React.ChangeEvent<HTMLInputElement>) => setFormData({
                                                    ...formData,
                                                    proxy: {
                                                        ...formData.proxy,
                                                        debug_logging: {
                                                            ...formData.proxy?.debug_logging,
                                                            enabled: e.target.checked,
                                                        },
                                                    },
                                                })}
                                            />
                                            <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500"></div>
                                        </label>
                                    </div>
                                    {config && (
                                        <DebugUsageRow
                                            key={config.config_revision}
                                            directoryChanged={(formData.proxy?.debug_logging?.output_dir ?? '') !== (config.proxy?.debug_logging?.output_dir ?? '')}
                                            targetDir={config.proxy?.debug_logging?.output_dir || `${dataDirPath.replace(/\/$/, '')}/debug_logs`}
                                        />
                                    )}
                                    {(formData.proxy?.debug_logging?.enabled ?? false) && (
                                        <>
                                            <div className="bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-700/30 rounded-lg p-3">
                                                <p className="text-sm text-amber-700 dark:text-amber-400">
                                                    {t('settings.advanced.debug_logs_desc')}
                                                </p>
                                            </div>
                                            <div>
                                                <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-1">
                                                    {t('settings.advanced.debug_log_dir')}
                                                </label>
                                                <div className="flex gap-2">
                                                    <input
                                                        type="text"
                                                        className="flex-1 px-4 py-3 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-gray-900 dark:text-base-content font-medium"
                                                        value={formData.proxy?.debug_logging?.output_dir || ''}
                                                        placeholder={`${dataDirPath.replace(/\/$/, '')}/debug_logs`}
                                                        onChange={(e: React.ChangeEvent<HTMLInputElement>) => setFormData({
                                                            ...formData,
                                                            proxy: {
                                                                ...formData.proxy,
                                                                debug_logging: {
                                                                    ...formData.proxy?.debug_logging,
                                                                    enabled: formData.proxy?.debug_logging?.enabled ?? false,
                                                                    output_dir: e.target.value || undefined,
                                                                },
                                                            },
                                                        })}
                                                    />
                                                    {isTauri() && (
                                                        <button
                                                            className="px-4 py-2 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-300 rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors"
                                                            onClick={handleSelectDebugLogDir}
                                                        >
                                                            {t('settings.advanced.select_btn')}
                                                        </button>
                                                    )}
                                                </div>
                                                <p className="text-xs text-gray-500 dark:text-gray-400 mt-2">
                                                    {t('settings.advanced.debug_log_dir_hint', { path: dataDirPath.replace(/\/$/, '') })}
                                                </p>
                                            </div>
                                            <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 pt-1">
                                                <div>
                                                    <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-1">
                                                        {t('settings.advanced.debug_max_storage_mb')}
                                                    </label>
                                                    <input
                                                        type="number"
                                                        min={0}
                                                        max={102400}
                                                        className="w-full px-4 py-2.5 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-gray-900 dark:text-base-content font-medium"
                                                        value={formData.proxy?.debug_logging?.max_storage_mb ?? 512}
                                                        onChange={(e: React.ChangeEvent<HTMLInputElement>) => {
                                                            const parsed = Math.max(0, parseInt(e.target.value, 10) || 0);
                                                            setFormData({
                                                                ...formData,
                                                                proxy: {
                                                                    ...formData.proxy,
                                                                    debug_logging: {
                                                                        ...formData.proxy?.debug_logging,
                                                                        enabled: formData.proxy?.debug_logging?.enabled ?? false,
                                                                        max_storage_mb: parsed,
                                                                    },
                                                                },
                                                            });
                                                        }}
                                                    />
                                                    <p className="text-xs text-gray-500 dark:text-gray-400 mt-1.5">
                                                        {t('settings.advanced.debug_max_storage_mb_hint')}
                                                    </p>
                                                </div>
                                                <div>
                                                    <label className="block text-sm font-medium text-gray-900 dark:text-base-content mb-1">
                                                        {t('settings.advanced.debug_retention_days')}
                                                    </label>
                                                    <input
                                                        type="number"
                                                        min={0}
                                                        max={3650}
                                                        className="w-full px-4 py-2.5 border border-gray-200 dark:border-base-300 rounded-lg bg-gray-50 dark:bg-base-200 text-gray-900 dark:text-base-content font-medium"
                                                        value={formData.proxy?.debug_logging?.retention_days ?? 7}
                                                        onChange={(e: React.ChangeEvent<HTMLInputElement>) => {
                                                            const parsed = Math.max(0, parseInt(e.target.value, 10) || 0);
                                                            setFormData({
                                                                ...formData,
                                                                proxy: {
                                                                    ...formData.proxy,
                                                                    debug_logging: {
                                                                        ...formData.proxy?.debug_logging,
                                                                        enabled: formData.proxy?.debug_logging?.enabled ?? false,
                                                                        retention_days: parsed,
                                                                    },
                                                                },
                                                            });
                                                        }}
                                                    />
                                                    <p className="text-xs text-gray-500 dark:text-gray-400 mt-1.5">
                                                        {t('settings.advanced.debug_retention_days_hint')}
                                                    </p>
                                                </div>
                                            </div>
                                        </>
                                    )}
                                </div>
                            </div>
                        </div>
                    )}

                    {/* 代理设置 */}
                    {activeTab === 'proxy' && (
                        <div className="space-y-4 animate-in fade-in duration-300">
                            <ProxyPoolSettings
                                config={formData.proxy?.proxy_pool || {
                                    enabled: false,
                                    proxies: [],
                                    health_check_interval: 300,
                                    auto_failover: true,
                                    strategy: 'priority'
                                }}
                                onChange={(newConfig, silent = false) => {
                                    const updatedFormData = {
                                        ...formData,
                                        proxy: {
                                            ...formData.proxy,
                                            proxy_pool: newConfig
                                        }
                                    };
                                    setFormData(updatedFormData);

                                    // [FIX] Silent updates (like health polling) should NOT trigger saveConfig
                                    // to prevent race conditions where old memory state rolls back new manual changes
                                    if (silent) {
                                        console.log('Proxy status sync (silent)');
                                        return;
                                    }

                                    // Hot reload: save immediately for manual changes
                                    saveConfig({ ...updatedFormData, auto_refresh: true })
                                        .then(() => {
                                            console.log('Proxy config saved');
                                        })
                                        .catch(err => console.error('Save failed:', err));
                                }}
                            />

                            {/* [FIX #1701] 恢复全局上游代理设置 */}
                            <div className="group bg-white dark:bg-base-100 rounded-xl p-5 border border-gray-100 dark:border-base-200 hover:border-blue-200 transition-all duration-300 shadow-sm relative overflow-hidden">
                                <div className="absolute top-0 right-0 w-24 h-24 bg-blue-500/5 -mr-12 -mt-12 rounded-full blur-2xl group-hover:bg-blue-500/10 transition-colors"></div>
                                <div className="flex items-center justify-between mb-5 relative z-10">
                                    <div className="flex items-center gap-4">
                                        <div className="w-10 h-10 rounded-xl bg-blue-50 dark:bg-blue-900/20 flex items-center justify-center text-blue-500 group-hover:bg-blue-500 group-hover:text-white transition-all duration-300 shadow-sm">
                                            <Globe size={18} />
                                        </div>
                                        <div>
                                            <div className="font-bold text-gray-900 dark:text-gray-100 text-sm">{t('proxy.config.upstream_proxy.title')}</div>
                                            <p className="text-[11px] text-gray-500 dark:text-gray-400 mt-0.5 leading-tight max-w-[280px]">
                                                {t('proxy.config.upstream_proxy.desc_short')}
                                            </p>
                                        </div>
                                    </div>
                                    <label className="relative inline-flex items-center cursor-pointer scale-90">
                                        <input
                                            type="checkbox"
                                            className="sr-only peer"
                                            checked={formData.proxy?.upstream_proxy?.enabled ?? false}
                                            onChange={(e) => setFormData({
                                                ...formData,
                                                proxy: {
                                                    ...formData.proxy,
                                                    upstream_proxy: {
                                                        ...formData.proxy?.upstream_proxy,
                                                        enabled: e.target.checked
                                                    }
                                                }
                                            })}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500 shadow-inner"></div>
                                    </label>
                                </div>

                                {formData.proxy?.upstream_proxy?.enabled && (
                                    <div className="space-y-4 animate-in slide-in-from-top-2 duration-300 relative z-10">
                                        <div className="pt-4 border-t border-gray-50 dark:border-base-300">
                                            <label className="block text-[10px] font-bold text-gray-400 dark:text-gray-500 uppercase tracking-widest mb-2.5">
                                                {t('proxy.config.upstream_proxy.url')}
                                            </label>
                                            <div className="relative group/input">
                                                <input
                                                    type="text"
                                                    className="w-full px-4 py-2.5 bg-gray-50 dark:bg-base-200 border border-gray-100 dark:border-base-300 rounded-xl focus:ring-2 focus:ring-blue-500/20 focus:border-blue-500 outline-none text-sm font-medium transition-all shadow-inner"
                                                    placeholder={t('proxy.config.upstream_proxy.url_placeholder')}
                                                    value={formData.proxy?.upstream_proxy?.url || ''}
                                                    onChange={(e) => setFormData({
                                                        ...formData,
                                                        proxy: {
                                                            ...formData.proxy,
                                                            upstream_proxy: {
                                                                ...formData.proxy?.upstream_proxy,
                                                                url: e.target.value
                                                            }
                                                        }
                                                    })}
                                                />
                                            </div>
                                            <div className="mt-4 bg-amber-50/40 dark:bg-amber-900/10 rounded-xl p-3.5 border border-amber-100/50 dark:border-amber-800/20 text-[11px] text-amber-700 dark:text-amber-400 flex items-start gap-3 transition-colors hover:bg-amber-50/60">
                                                <div className="mt-0.5 p-1 bg-amber-100/80 dark:bg-amber-800/40 rounded-lg shadow-sm">
                                                    <Network size={12} className="text-amber-600 dark:text-amber-400" />
                                                </div>
                                                <div className="leading-relaxed">
                                                    <span className="font-bold mr-1.5 opacity-80 uppercase tracking-tighter">Tip:</span>
                                                    {t('proxy.config.upstream_proxy.socks5h_hint')}
                                                </div>
                                            </div>
                                        </div>
                                    </div>
                                )}

                                <div className="mt-4 pt-4 border-t border-gray-50 dark:border-base-300 flex items-center justify-between relative z-10">
                                    <div>
                                        <div className="font-medium text-gray-800 dark:text-gray-200 text-xs">
                                            {t('proxy.config.upstream_proxy.use_system_proxy')}
                                        </div>
                                        <p className="text-[11px] text-gray-500 dark:text-gray-400 mt-0.5 leading-tight max-w-[320px]">
                                            {t('proxy.config.upstream_proxy.use_system_proxy_desc')}
                                        </p>
                                    </div>
                                    <label className="relative inline-flex items-center cursor-pointer scale-90">
                                        <input
                                            type="checkbox"
                                            className="sr-only peer"
                                            checked={formData.proxy?.upstream_proxy?.use_system_proxy ?? true}
                                            onChange={(e) => setFormData({
                                                ...formData,
                                                proxy: {
                                                    ...formData.proxy,
                                                    upstream_proxy: {
                                                        ...formData.proxy?.upstream_proxy,
                                                        use_system_proxy: e.target.checked
                                                    }
                                                }
                                            })}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-blue-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-blue-500 shadow-inner"></div>
                                    </label>
                                </div>
                            </div>

                            {/* 遇到限流账号自动进小黑屋 (QoS 降速熔断) 开关 */}
                            <div className="group bg-white dark:bg-base-100 rounded-xl p-5 border border-gray-100 dark:border-base-200 hover:border-amber-200 transition-all duration-300 shadow-sm relative overflow-hidden">
                                <div className="absolute top-0 right-0 w-24 h-24 bg-amber-500/5 -mr-12 -mt-12 rounded-full blur-2xl group-hover:bg-amber-500/10 transition-colors"></div>
                                <div className="flex items-center justify-between relative z-10">
                                    <div className="flex items-center gap-4">
                                        <div className="w-10 h-10 rounded-xl bg-amber-50 dark:bg-amber-900/20 flex items-center justify-center text-amber-500 group-hover:bg-amber-500 group-hover:text-white transition-all duration-300 shadow-sm">
                                            <ShieldAlert size={18} />
                                        </div>
                                        <div>
                                            <div className="font-bold text-gray-900 dark:text-gray-100 text-sm">
                                                {t('dashboard.qos_auto_jail', '自动小黑屋')} (QoS)
                                            </div>
                                            <p className="text-[11px] text-gray-500 dark:text-gray-400 mt-0.5 leading-tight max-w-[340px]">
                                                {t('dashboard.qos_auto_jail_enabled_tip', '开启后遇响应过长的限速账号将自动隔离并解绑会话；关闭时直接忽略校验时长。')}
                                            </p>
                                        </div>
                                    </div>
                                    <label className="relative inline-flex items-center cursor-pointer scale-90">
                                        <input
                                            type="checkbox"
                                            className="sr-only peer"
                                            checked={formData.proxy?.qos_auto_jail ?? false}
                                            onChange={(e) => {
                                                const nextVal = e.target.checked;
                                                const updated = {
                                                    ...formData,
                                                    proxy: {
                                                        ...formData.proxy,
                                                        qos_auto_jail: nextVal,
                                                    },
                                                };
                                                setFormData(updated);
                                                saveConfig({ ...updated, auto_refresh: true })
                                                    .catch(err => console.error('Save failed:', err));
                                            }}
                                        />
                                        <div className="w-11 h-6 bg-gray-200 dark:bg-base-300 peer-focus:outline-none peer-focus-visible:ring-2 peer-focus-visible:ring-amber-500 peer-focus-visible:ring-offset-2 dark:peer-focus-visible:ring-offset-base-100 rounded-full peer peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all peer-checked:bg-amber-500 shadow-inner"></div>
                                    </label>
                                </div>
                            </div>
                        </div>
                    )}

                    {activeTab === 'about' && (
                        <div className="flex flex-col h-full animate-in fade-in duration-500">
                            <div className="flex-1 flex flex-col justify-center items-center space-y-8">
                                {/* Branding Section */}
                                <div className="text-center space-y-4">
                                    <div className="relative inline-block group">
                                        <div className="absolute inset-0 bg-blue-500/20 rounded-3xl blur-xl group-hover:blur-2xl transition-all duration-500"></div>
                                        <img
                                            src="/icon.png"
                                            alt="Antigravity Logo"
                                            className="relative w-24 h-24 rounded-3xl shadow-2xl transform group-hover:scale-105 transition-all duration-500 rotate-3 group-hover:rotate-6 object-cover bg-white dark:bg-black"
                                        />
                                    </div>

                                    <div>
                                        <h3 className="text-3xl font-black text-gray-900 dark:text-base-content tracking-tight mb-2">{t('common.app_name', 'Antigravity Tools')}</h3>
                                        <div className="flex items-center justify-center gap-2 text-sm">
                                            v{appVersion}
                                            <span className="text-gray-400 dark:text-gray-600">•</span>
                                            <span className="text-gray-500 dark:text-gray-400">{t('settings.branding.subtitle')}</span>
                                        </div>
                                    </div>
                                </div>

                                {/* Cards Grid - Now 5 columns */}
                                <div className="grid grid-cols-1 sm:grid-cols-2 md:grid-cols-3 lg:grid-cols-5 gap-4 w-full max-w-6xl px-4">
                                    {/* Author Card */}
                                    <div className="bg-white dark:bg-base-100 p-4 rounded-2xl border border-gray-100 dark:border-base-300 shadow-sm hover:shadow-md hover:border-blue-200 dark:hover:border-blue-800 transition-all group flex flex-col items-center text-center gap-3">
                                        <div className="p-3 bg-blue-50 dark:bg-blue-900/20 rounded-xl group-hover:scale-110 transition-transform duration-300">
                                            <User className="w-6 h-6 text-blue-500" />
                                        </div>
                                        <div>
                                            <div className="text-xs text-gray-400 uppercase tracking-wider font-semibold mb-1">{t('settings.about.author')}</div>
                                            <div className="font-bold text-gray-900 dark:text-base-content">Ctrler</div>
                                        </div>
                                    </div>

                                    {/* WeChat Card */}
                                    <div className="bg-white dark:bg-base-100 p-4 rounded-2xl border border-gray-100 dark:border-base-300 shadow-sm hover:shadow-md hover:border-green-200 dark:hover:border-green-800 transition-all group flex flex-col items-center text-center gap-3">
                                        <div className="p-3 bg-green-50 dark:bg-green-900/20 rounded-xl group-hover:scale-110 transition-transform duration-300">
                                            <MessageCircle className="w-6 h-6 text-green-500" />
                                        </div>
                                        <div>
                                            <div className="text-xs text-gray-400 uppercase tracking-wider font-semibold mb-1">{t('settings.about.wechat')}</div>
                                            <div className="font-bold text-gray-900 dark:text-base-content">Ctrler</div>
                                        </div>
                                    </div>

                                    {/* Telegram Card */}
                                    <a
                                        href="https://t.me/AntigravityManager"
                                        target="_blank"
                                        rel="noreferrer"
                                        className="bg-white dark:bg-base-100 p-4 rounded-2xl border border-gray-100 dark:border-base-300 shadow-sm hover:shadow-md hover:border-sky-200 dark:hover:border-sky-800 transition-all group flex flex-col items-center text-center gap-3 cursor-pointer"
                                    >
                                        <div className="p-3 bg-sky-50 dark:bg-sky-900/20 rounded-xl group-hover:scale-110 transition-transform duration-300">
                                            <Send className="w-6 h-6 text-sky-500" />
                                        </div>
                                        <div>
                                            <div className="text-xs text-gray-400 uppercase tracking-wider font-semibold mb-1">{t('settings.about.telegram')}</div>
                                            <div className="font-bold text-gray-900 dark:text-base-content whitespace-nowrap overflow-hidden text-ellipsis w-full">Channel</div>
                                        </div>
                                    </a>

                                    {/* GitHub Card */}
                                    <a
                                        href="https://github.com/lbjlaq/Antigravity-Manager"
                                        target="_blank"
                                        rel="noreferrer"
                                        className="bg-white dark:bg-base-100 p-4 rounded-2xl border border-gray-100 dark:border-base-300 shadow-sm hover:shadow-md hover:border-gray-300 dark:hover:border-gray-600 transition-all group flex flex-col items-center text-center gap-3 cursor-pointer"
                                    >
                                        <div className="p-3 bg-gray-50 dark:bg-gray-800 rounded-xl group-hover:scale-110 transition-transform duration-300">
                                            <Github className="w-6 h-6 text-gray-900 dark:text-white" />
                                        </div>
                                        <div>
                                            <div className="text-xs text-gray-400 uppercase tracking-wider font-semibold mb-1">{t('settings.about.github')}</div>
                                            <div className="flex items-center gap-1 font-bold text-gray-900 dark:text-base-content">
                                                <span>{t('settings.about.view_code')}</span>
                                                <ExternalLink className="w-3 h-3 text-gray-400" />
                                            </div>
                                        </div>
                                    </a>

                                    {/* Support Card */}
                                    <div
                                        onClick={() => setIsSupportModalOpen(true)}
                                        className="bg-white dark:bg-base-100 p-4 rounded-2xl border border-gray-100 dark:border-base-300 shadow-sm hover:shadow-md hover:border-pink-200 dark:hover:border-pink-800 transition-all group flex flex-col items-center text-center gap-3 cursor-pointer"
                                    >
                                        <div className="p-3 bg-pink-50 dark:bg-pink-900/20 rounded-xl group-hover:scale-110 transition-transform duration-300">
                                            <Heart className="w-6 h-6 text-pink-500 fill-pink-500" />
                                        </div>
                                        <div>
                                            <div className="text-xs text-gray-400 uppercase tracking-wider font-semibold mb-1">{t('settings.about.support_title')}</div>
                                            <div className="font-bold text-gray-900 dark:text-base-content">{t('settings.about.support_btn')}</div>
                                        </div>
                                    </div>
                                </div>

                                {/* Tech Stack Badges */}
                                <div className="flex gap-2 justify-center">
                                    <div className="px-3 py-1 bg-gray-50 dark:bg-base-200 rounded-lg text-xs font-medium text-gray-500 dark:text-gray-400 border border-gray-100 dark:border-base-300">
                                        Tauri v2
                                    </div>
                                    <div className="px-3 py-1 bg-gray-50 dark:bg-base-200 rounded-lg text-xs font-medium text-gray-500 dark:text-gray-400 border border-gray-100 dark:border-base-300">
                                        React 19
                                    </div>
                                    <div className="px-3 py-1 bg-gray-50 dark:bg-base-200 rounded-lg text-xs font-medium text-gray-500 dark:text-gray-400 border border-gray-100 dark:border-base-300">
                                        TypeScript
                                    </div>
                                </div>

                                {/* Update Channel Selector */}
                                <div className="flex flex-col items-center gap-2">
                                    <div className="flex items-center gap-2 text-xs font-medium text-gray-500 dark:text-gray-400">
                                        <span>{t('settings.about.update_channel')}:</span>
                                        <div className="inline-flex p-1 bg-gray-100 dark:bg-base-300 rounded-xl border border-gray-200/60 dark:border-base-200">
                                            <button
                                                type="button"
                                                onClick={async () => {
                                                    try {
                                                        await invoke('save_update_settings', {
                                                            settings: {
                                                                update_channel: 'stable',
                                                            }
                                                        });
                                                        setUpdateSettings(prev => ({ ...prev, update_channel: 'stable' }));
                                                        setUpdateInfo(null);
                                                        showToast(`${t('settings.about.update_channel')}: ${t('settings.about.channel_stable')}`, 'info');
                                                    } catch (err) {
                                                        showToast(`${t('common.error')}: ${err}`, 'error');
                                                    }
                                                }}
                                                className={`px-3 py-1 rounded-lg text-xs font-semibold transition-all ${
                                                    updateSettings.update_channel === 'stable'
                                                        ? 'bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm'
                                                        : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white'
                                                }`}
                                            >
                                                {t('settings.about.channel_stable')}
                                            </button>
                                            <button
                                                type="button"
                                                onClick={async () => {
                                                    try {
                                                        await invoke('save_update_settings', {
                                                            settings: {
                                                                update_channel: 'beta',
                                                            }
                                                        });
                                                        setUpdateSettings(prev => ({ ...prev, update_channel: 'beta' }));
                                                        showToast(`${t('settings.about.update_channel')}: ${t('settings.about.channel_beta')}`, 'info');
                                                        handleCheckUpdate('beta');
                                                    } catch (err) {
                                                        showToast(`${t('common.error')}: ${err}`, 'error');
                                                    }
                                                }}
                                                className={`px-3 py-1 rounded-lg text-xs font-semibold transition-all flex items-center gap-1 ${
                                                    updateSettings.update_channel === 'beta'
                                                        ? 'bg-white dark:bg-base-100 text-amber-600 dark:text-amber-400 shadow-sm'
                                                        : 'text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white'
                                                }`}
                                            >
                                                <span>{t('settings.about.channel_beta')}</span>
                                                <span className="w-1.5 h-1.5 rounded-full bg-amber-500 animate-pulse" />
                                            </button>
                                        </div>
                                    </div>
                                    {updateSettings.update_channel === 'beta' && (
                                        <p className="text-[11px] text-amber-600/90 dark:text-amber-400/90">
                                            {t('settings.about.channel_beta_hint')}
                                        </p>
                                    )}
                                </div>

                                {/* Check for Updates */}
                                <div className="flex flex-col items-center gap-3">
                                    <button
                                        onClick={() => handleCheckUpdate()}
                                        disabled={isCheckingUpdate}
                                        className="px-6 py-2.5 bg-blue-600 hover:bg-blue-700 disabled:bg-gray-300 dark:disabled:bg-gray-700 text-white font-medium rounded-lg transition-all flex items-center gap-2 shadow-sm hover:shadow-md disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:ring-offset-2"
                                    >
                                        <RefreshCw className={`w-4 h-4 ${isCheckingUpdate ? 'animate-spin' : ''}`} />
                                        {isCheckingUpdate ? t('settings.about.checking_update') : t('settings.about.check_update')}
                                    </button>

                                    {/* Update Status */}
                                    {updateInfo && !isCheckingUpdate && (
                                        <div className="text-center">
                                            {updateInfo.hasUpdate ? (
                                                <div className="flex flex-col items-center gap-2">
                                                    <div className="flex items-center gap-1.5 text-sm text-orange-600 dark:text-orange-400 font-medium">
                                                        <span>{t('settings.about.new_version_available', { version: updateInfo.latestVersion })}</span>
                                                        {updateInfo.channel === 'beta' && (
                                                            <span className="px-1.5 py-0.2 text-[10px] font-semibold rounded bg-amber-100 dark:bg-amber-900/40 text-amber-700 dark:text-amber-300 border border-amber-200 dark:border-amber-800">
                                                                Beta
                                                            </span>
                                                        )}
                                                    </div>
                                                    <div className="flex items-center gap-2 flex-wrap justify-center">
                                                        {isBrewInstalled && !preferNativeUpdate && updateInfo.channel !== 'beta' ? (
                                                            <button
                                                                onClick={() => setIsBrewConfirmOpen(true)}
                                                                disabled={isBrewUpgrading}
                                                                className="px-4 py-1.5 bg-green-500 hover:bg-green-600 disabled:bg-gray-300 dark:disabled:bg-gray-700 text-white text-sm rounded-lg transition-colors flex items-center gap-1.5 disabled:cursor-not-allowed"
                                                            >
                                                                {isBrewUpgrading ? (
                                                                    <>
                                                                        <RefreshCw className="w-3.5 h-3.5 animate-spin" />
                                                                        {t('settings.about.brew_upgrading')}
                                                                    </>
                                                                ) : (
                                                                    t('settings.about.brew_upgrade')
                                                                )}
                                                            </button>
                                                        ) : (
                                                            isTauri() && (
                                                                <button
                                                                    onClick={handleConfirmUpdate}
                                                                    className="px-4 py-1.5 bg-blue-600 hover:bg-blue-700 text-white text-sm rounded-lg transition-all shadow-sm active:scale-95 flex items-center gap-1.5"
                                                                >
                                                                    <RefreshCw className="w-3.5 h-3.5" />
                                                                    {t('settings.about.upgrade_now_btn', { defaultValue: '立即自动更新' })}
                                                                </button>
                                                            )
                                                        )}
                                                        <a
                                                            href={updateInfo.downloadUrl}
                                                            target="_blank"
                                                            rel="noreferrer"
                                                            className="px-4 py-1.5 bg-gray-100 hover:bg-gray-200 dark:bg-base-200 dark:hover:bg-base-300 text-gray-700 dark:text-gray-200 text-sm rounded-lg transition-colors flex items-center gap-1.5 border border-gray-200 dark:border-base-300"
                                                        >
                                                            {t('settings.about.download_update')}
                                                            <ExternalLink className="w-3.5 h-3.5" />
                                                        </a>
                                                    </div>
                                                    {isBrewInstalled && updateInfo.channel !== 'beta' && (
                                                        <div className="flex items-center justify-center">
                                                            <button
                                                                type="button"
                                                                onClick={() => setPreferNativeUpdate(!preferNativeUpdate)}
                                                                className="text-[11px] text-blue-600 dark:text-blue-400 hover:underline cursor-pointer"
                                                            >
                                                                {preferNativeUpdate ? t('settings.about.brew_switch_to_brew') : t('settings.about.brew_switch_to_native')}
                                                            </button>
                                                        </div>
                                                    )}
                                                    {isBrewInstalled && updateInfo.channel === 'beta' && (
                                                        <p className="text-[11px] text-amber-600/90 dark:text-amber-400/90 max-w-md text-center">
                                                            {t('settings.about.brew_beta_notice', {
                                                                defaultValue: 'Homebrew 仅支持稳定版更新，检测到测试版更新，已为您切换为原生自动更新。'
                                                            })}
                                                        </p>
                                                    )}
                                                </div>
                                            ) : (
                                                <div className="text-sm text-green-600 dark:text-green-400 font-medium">
                                                    ✓ {t('settings.about.latest_version')}
                                                </div>
                                            )}
                                        </div>
                                    )}
                                </div>
                            </div>

                            <div className="text-center text-[10px] text-gray-300 dark:text-gray-600 mt-auto pb-2">
                                {t('settings.about.copyright')}
                            </div>
                        </div>
                    )
                    }
                </div >



                <ModalDialog
                    isOpen={isMigrateDataDirOpen}
                    title={t('settings.advanced.data_dir_migrate_title')}
                    type="confirm"
                    confirmText={isMigratingDataDir ? t('common.loading') : t('common.confirm')}
                    cancelText={t('common.cancel')}
                    onConfirm={confirmMigrateDataDir}
                    onCancel={() => {
                        if (!isMigratingDataDir) {
                            setIsMigrateDataDirOpen(false);
                            setPendingDataDir('');
                        }
                    }}
                >
                    <p className="text-sm text-gray-600 dark:text-gray-400 whitespace-pre-line">
                        {t('settings.advanced.data_dir_migrate_msg', { path: pendingDataDir })}
                    </p>
                </ModalDialog>

                {/* Antigravity Cache Clear Modal */}
                <ModalDialog
                    isOpen={isClearCacheOpen}
                    title={t('settings.advanced.clear_cache_confirm_title')}
                    type="confirm"
                    confirmText={isClearingCache ? t('common.clearing') : t('common.clear')}
                    cancelText={t('common.cancel')}
                    isDestructive={true}
                    onConfirm={confirmClearAntigravityCache}
                    onCancel={() => setIsClearCacheOpen(false)}
                >
                    <div className="space-y-3">
                        <p className="text-sm text-gray-600 dark:text-gray-400">
                            {t('settings.advanced.clear_cache_confirm_msg')}
                        </p>
                        {cachePaths.length > 0 ? (
                            <div className="bg-gray-50 dark:bg-base-200 rounded-lg p-3 max-h-40 overflow-y-auto">
                                <ul className="text-xs font-mono text-gray-600 dark:text-gray-400 space-y-1">
                                    {cachePaths.map((path, index) => (
                                        <li key={index} className="truncate">• {path}</li>
                                    ))}
                                </ul>
                            </div>
                        ) : (
                            <div className="bg-gray-50 dark:bg-base-200 rounded-lg p-3">
                                <p className="text-xs text-gray-500 dark:text-gray-400">
                                    {t('settings.advanced.cache_not_found')}
                                </p>
                            </div>
                        )}
                        <div className="bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-700/30 rounded-lg p-2">
                            <p className="text-xs text-amber-700 dark:text-amber-400">
                                {t('settings.advanced.antigravity_cache_warning')}
                            </p>
                        </div>
                    </div>
                </ModalDialog>

                {/* Homebrew Upgrade Confirm Modal */}
                <ModalDialog
                    isOpen={isBrewConfirmOpen}
                    title={t('settings.about.brew_confirm_title')}
                    type="confirm"
                    confirmText={t('settings.about.brew_confirm_btn')}
                    cancelText={t('common.cancel')}
                    onConfirm={handleBrewUpgrade}
                    onCancel={() => setIsBrewConfirmOpen(false)}
                >
                    <div className="space-y-3">
                        <p className="text-sm text-gray-600 dark:text-gray-400">
                            {t('settings.about.brew_confirm_desc')}
                        </p>
                        <div className="bg-gray-50 dark:bg-base-200 rounded-lg p-3">
                            <div className="flex items-center justify-between gap-2">
                                <code className="text-xs text-gray-700 dark:text-gray-300 break-all">brew upgrade --cask antigravity-tools</code>
                                <button
                                    className="shrink-0 px-2 py-1 text-xs text-gray-500 hover:text-gray-700 dark:text-gray-400 dark:hover:text-gray-200 border border-gray-200 dark:border-base-300 rounded hover:bg-gray-100 dark:hover:bg-base-300 transition-colors"
                                    onClick={() => {
                                        navigator.clipboard.writeText('brew upgrade --cask antigravity-tools');
                                        showToast(t('common.copied', 'Copied'), 'success');
                                    }}
                                >
                                    {t('common.copy', 'Copy')}
                                </button>
                            </div>
                        </div>
                        <div className="bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-700/30 rounded-lg p-3">
                            <p className="text-xs text-amber-700 dark:text-amber-400 mb-2">{t('settings.about.brew_quarantine_hint')}</p>
                            <div className="flex items-center justify-between gap-2">
                                <code className="text-xs text-amber-800 dark:text-amber-300 break-all">sudo xattr -rd com.apple.quarantine "/Applications/Antigravity Tools.app"</code>
                                <button
                                    className="shrink-0 px-2 py-1 text-xs text-amber-600 hover:text-amber-800 dark:text-amber-400 dark:hover:text-amber-200 border border-amber-200 dark:border-amber-700 rounded hover:bg-amber-100 dark:hover:bg-amber-900/30 transition-colors"
                                    onClick={() => {
                                        navigator.clipboard.writeText('sudo xattr -rd com.apple.quarantine "/Applications/Antigravity Tools.app"');
                                        showToast(t('common.copied', 'Copied'), 'success');
                                    }}
                                >
                                    {t('common.copy', 'Copy')}
                                </button>
                            </div>
                        </div>
                    </div>
                </ModalDialog>

                {/* Homebrew Upgrade Success Modal */}
                <ModalDialog
                    isOpen={isBrewSuccessOpen}
                    title={t('settings.about.brew_success_title')}
                    type="success"
                    confirmText={t('settings.about.brew_restart_btn')}
                    onConfirm={async () => {
                        try {
                            await relaunch();
                        } catch {
                            setIsBrewSuccessOpen(false);
                            showToast(t('settings.about.brew_restart_failed'), 'error');
                        }
                    }}
                >
                    <p className="text-sm text-gray-600 dark:text-gray-400">
                        {t('settings.about.brew_upgrade_success')}
                    </p>
                </ModalDialog>

                {/* 新版本自动更新确认弹窗 */}
                <ModalDialog
                    isOpen={isUpdateConfirmOpen}
                    title={t('settings.about.update_dialog_title', { defaultValue: '发现新版本可用' })}
                    type="confirm"
                    confirmText={t('settings.about.upgrade_now_btn', { defaultValue: '立即下载并自动更新' })}
                    cancelText={t('common.cancel', { defaultValue: '稍后再说' })}
                    onConfirm={handleConfirmUpdate}
                    onCancel={() => setIsUpdateConfirmOpen(false)}
                >
                    <div className="space-y-3 py-1 text-sm text-gray-700 dark:text-gray-300">
                        <p className="text-xs text-gray-600 dark:text-gray-400 leading-relaxed">
                            {t('settings.about.update_confirm_desc', {
                                defaultValue: '检测到最新版本，点击“立即下载并自动更新”将直接启动自动下载并在准备就绪后覆盖安装生效。',
                            })}
                        </p>
                        <div className="bg-gray-50 dark:bg-base-200 p-3 rounded-lg border border-gray-200 dark:border-base-300 space-y-1.5 font-mono text-xs">
                            <div className="flex items-center justify-between">
                                <span className="text-gray-500">{t('settings.about.current_version')}:</span>
                                <span className="font-semibold text-gray-800 dark:text-gray-200">{updateInfo?.currentVersion || appVersion}</span>
                            </div>
                            <div className="flex items-center justify-between">
                                <span className="text-gray-500">{t('settings.about.latest_version_label', { defaultValue: '最新版本' })}:</span>
                                <div className="flex items-center gap-1.5">
                                    <span className="font-bold text-emerald-600 dark:text-emerald-400">{updateInfo?.latestVersion}</span>
                                    {updateInfo?.channel === 'beta' && (
                                        <span className="px-1.5 py-0.2 text-[10px] font-semibold rounded bg-amber-100 dark:bg-amber-900/40 text-amber-700 dark:text-amber-300 border border-amber-200 dark:border-amber-800">
                                            Beta
                                        </span>
                                    )}
                                </div>
                            </div>
                            {updateInfo?.source && (
                                <div className="text-[10px] text-gray-400 text-right pt-1 border-t border-gray-200/50 dark:border-base-300">
                                    via {updateInfo.source}
                                </div>
                            )}
                        </div>
                    </div>
                </ModalDialog>

                {/* Support Modal */}
                <div className={`modal ${isSupportModalOpen ? 'modal-open' : ''} z-[100]`}>
                    <div data-tauri-drag-region className="fixed top-0 left-0 right-0 h-8 z-[110]" />
                    <div className="modal-box relative max-w-2xl bg-white dark:bg-base-100 shadow-2xl rounded-3xl p-0 overflow-hidden transform transition-all animate-in fade-in zoom-in-95 duration-300">
                        <div className="flex flex-col items-center p-8">
                            <div className="w-16 h-16 bg-pink-50 dark:bg-pink-900/20 rounded-2xl flex items-center justify-center mb-6 shadow-sm">
                                <Coffee className="w-8 h-8 text-pink-500" />
                            </div>

                            <h3 className="text-2xl font-black text-gray-900 dark:text-base-content mb-3">{t('settings.about.support_title')}</h3>
                            <p className="text-gray-500 dark:text-gray-400 text-sm text-center mb-8 max-w-md leading-relaxed">
                                {t('settings.about.support_desc')}
                            </p>

                            {/* QR Codes Grid */}
                            <div className="grid grid-cols-1 md:grid-cols-3 gap-6 w-full mb-8">
                                {/* Alipay */}
                                <div className="flex flex-col items-center gap-3 p-4 rounded-2xl bg-gray-50 dark:bg-base-200 border border-gray-100 dark:border-base-300">
                                    <div className="w-full aspect-square relative bg-white rounded-xl overflow-hidden shadow-sm border border-gray-100">
                                        <img src="/images/donate/alipay.png" alt="Alipay" className="w-full h-full object-contain" />
                                    </div>
                                    <span className="text-xs font-bold text-gray-700 dark:text-gray-300">{t('settings.about.support_alipay')}</span>
                                </div>

                                {/* WeChat */}
                                <div className="flex flex-col items-center gap-3 p-4 rounded-2xl bg-gray-50 dark:bg-base-200 border border-gray-100 dark:border-base-300">
                                    <div className="w-full aspect-square relative bg-white rounded-xl overflow-hidden shadow-sm border border-gray-100">
                                        <img src="/images/donate/wechat.png" alt="WeChat" className="w-full h-full object-contain" />
                                    </div>
                                    <span className="text-xs font-bold text-gray-700 dark:text-gray-300">{t('settings.about.support_wechat')}</span>
                                </div>

                                {/* Buy Me a Coffee */}
                                <div className="flex flex-col items-center gap-3 p-4 rounded-2xl bg-gray-50 dark:bg-base-200 border border-gray-100 dark:border-base-300">
                                    <div className="w-full aspect-square relative bg-white rounded-xl overflow-hidden shadow-sm border border-gray-100">
                                        <img src="/images/donate/coffee.png" alt="Buy Me A Coffee" className="w-full h-full object-contain" />
                                    </div>
                                    <span className="text-xs font-bold text-gray-700 dark:text-gray-300">{t('settings.about.support_buymeacoffee')}</span>
                                </div>
                            </div>

                            <button
                                onClick={() => setIsSupportModalOpen(false)}
                                className="w-full md:w-auto px-12 py-3 bg-gray-100 dark:bg-base-300 text-gray-700 dark:text-gray-200 font-bold rounded-xl hover:bg-gray-200 dark:hover:bg-base-200 transition-all"
                            >
                                {t('common.close') || 'Close'}
                            </button>
                        </div>
                    </div>
                    <div className="modal-backdrop bg-black/60 backdrop-blur-md fixed inset-0 z-[-1]" onClick={() => setIsSupportModalOpen(false)}></div>
                </div>
            </div>
        </motion.div>
    );
}

export default Settings;
