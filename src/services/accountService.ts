import i18n from '../i18n';
import { Account, ActiveClientsStatus, DeviceProfile, DeviceProfileVersion, QuotaData, ImportAccountEntry, BatchImportResult, ModelPriorities, ModelAccessRule } from '../types/account';
export type { ImportAccountEntry, BatchImportResult };
import { request as invoke } from '../utils/request';
import { normalizeModelPrioritiesPayload } from '../utils/modelPriority';

export async function updateAccountPriority(
    accountId: string,
    priority: number,
    modelPriorities?: ModelPriorities
): Promise<void> {
    if (!Number.isInteger(priority) || priority < 1 || priority > 100) {
        throw new Error(i18n.t('accounts.priority_invalid'));
    }
    const normalizedModelPriorities: Record<string, number> | undefined =
        modelPriorities !== undefined
            ? normalizeModelPrioritiesPayload(
                  modelPriorities,
                  i18n.t('accounts.priority_invalid'),
                  key =>
                      i18n.t('accounts.priority_key_invalid', {
                          defaultValue: 'Invalid model priority key: {{key}}',
                          key,
                      })
              )
            : undefined;
    await invoke('update_account_priority', {
        accountId,
        priority,
        ...(normalizedModelPriorities !== undefined
            ? { modelPriorities: normalizedModelPriorities }
            : {}),
    });
}

// 检查环境 (可选)
function ensureTauriEnvironment() {
    // Web 模式下 request 也是一个 function，所以这里不应抛错
    if (typeof invoke !== 'function') {
        throw new Error(i18n.t('common.tauri_api_not_loaded'));
    }
}

export async function listAccounts(): Promise<Account[]> {
    const response = await invoke<any>('list_accounts');
    // 如果返回的是对象格式 { accounts: [...] }, 则取其 accounts 属性
    if (response && typeof response === 'object' && Array.isArray(response.accounts)) {
        return response.accounts;
    }
    if (Array.isArray(response)) {
        return response;
    }
    return [];
}

export async function getCurrentAccount(): Promise<Account | null> {
    return await invoke('get_current_account');
}

export async function getActiveClientsStatus(): Promise<ActiveClientsStatus> {
    const res = await invoke<ActiveClientsStatus>('get_active_clients_status');
    return res || {};
}

export interface AddAccountProxyOptions {
    proxyId?: string;
    strictProxy?: boolean;
}

function buildProxyInvokeArgs(proxyOptions?: AddAccountProxyOptions): Record<string, any> {
    const args: Record<string, any> = {};
    if (proxyOptions?.proxyId) {
        args.proxyId = proxyOptions.proxyId;
    }
    if (proxyOptions?.strictProxy !== undefined) {
        args.strictProxy = proxyOptions.strictProxy;
    }
    return args;
}

export async function addAccount(
    email: string,
    refreshToken: string,
    proxyOptions?: AddAccountProxyOptions
): Promise<Account> {
    return await invoke('add_account', {
        email,
        refreshToken,
        ...buildProxyInvokeArgs(proxyOptions),
    });
}

export async function deleteAccount(accountId: string): Promise<void> {
    return await invoke('delete_account', { accountId });
}

export async function releaseAccountQoSJail(accountId: string): Promise<void> {
    return await invoke('release_account_qos_jail', { accountId });
}

export async function deleteAccounts(accountIds: string[]): Promise<void> {
    return await invoke('delete_accounts', { accountIds });
}

export async function switchAccount(accountId: string, targetIde?: string): Promise<void> {
    return await invoke('switch_account', { accountId, targetIde });
}

export async function fetchAccountQuota(accountId: string): Promise<QuotaData> {
    return await invoke('fetch_account_quota', { accountId });
}

export interface RefreshStats {
    total: number;
    success: number;
    failed: number;
    details: string[];
}

export async function refreshAllQuotas(): Promise<RefreshStats> {
    return await invoke('refresh_all_quotas');
}

// OAuth
export interface ReauthStart {
    ticket: string;
    url: string;
}

export function prepareAccountReauth(accountId: string): Promise<ReauthStart> {
    return invoke('prepare_account_reauth', { accountId });
}

export function checkAccountReauth(ticket: string, cancel = false): Promise<string> {
    return invoke('check_account_reauth', { ticket, cancel });
}

export async function startOAuthLogin(
    oauthClientKey?: string,
    proxyOptions?: AddAccountProxyOptions
): Promise<Account> {
    ensureTauriEnvironment();

    try {
        const args = {
            ...(oauthClientKey ? { oauthClientKey } : {}),
            ...buildProxyInvokeArgs(proxyOptions),
        };
        return await invoke('start_oauth_login', Object.keys(args).length > 0 ? args : undefined);
    } catch (error) {
        // 增强错误信息
        if (typeof error === 'string') {
            // 如果是 refresh_token 缺失错误,保持原样(已包含详细说明)
            if (error.includes('Refresh Token') || error.includes('refresh_token')) {
                throw error;
            }
            // 其他错误添加上下文
            throw i18n.t('accounts.add.oauth_error', { error });
        }
        throw error;
    }
}

export async function completeOAuthLogin(): Promise<Account> {
    ensureTauriEnvironment();
    try {
        return await invoke('complete_oauth_login');
    } catch (error) {
        if (typeof error === 'string') {
            if (error.includes('Refresh Token') || error.includes('refresh_token')) {
                throw error;
            }
            throw i18n.t('accounts.add.oauth_error', { error });
        }
        throw error;
    }
}

export async function cancelOAuthLogin(): Promise<void> {
    ensureTauriEnvironment();
    return await invoke('cancel_oauth_login');
}

export interface OAuthClientInfo {
    key: string;
    label: string;
    client_id: string;
    is_active: boolean;
    is_builtin: boolean;
    is_gcp_tos?: boolean;
}

export async function prepareOAuthUrl(
    oauthClientKey?: string,
    proxyOptions?: AddAccountProxyOptions
): Promise<string> {
    const args = {
        ...(oauthClientKey ? { oauthClientKey } : {}),
        ...buildProxyInvokeArgs(proxyOptions),
    };
    const res = await invoke<any>('prepare_oauth_url', Object.keys(args).length > 0 ? args : undefined);
    const url = typeof res === 'string' ? res : res?.url;
    return url || '';
}

export async function listOAuthClients(): Promise<OAuthClientInfo[]> {
    const res = await invoke<{ clients: OAuthClientInfo[] }>('list_oauth_clients');
    if (res && Array.isArray(res.clients)) return res.clients;
    return (res as unknown as OAuthClientInfo[]) || [];
}

export async function getActiveOAuthClient(): Promise<string> {
    const res = await invoke<{ client_key: string } | string>('get_active_oauth_client');
    if (typeof res === 'string') return res;
    return res?.client_key || '';
}

export async function setActiveOAuthClient(clientKey: string): Promise<void> {
    return await invoke('set_active_oauth_client', { clientKey });
}

// 导入
export async function batchImportAccounts(entries: ImportAccountEntry[]): Promise<BatchImportResult> {
    return await invoke<BatchImportResult>('batch_import_accounts', { entries });
}

export async function importV1Accounts(): Promise<Account[]> {
    return await invoke('import_v1_accounts');
}

export async function importFromDb(targetIde?: string): Promise<Account[]> {
    const res = await invoke<any>('import_from_db', { targetIde });
    if (Array.isArray(res)) return res;
    return res ? [res] : [];
}

export async function importFromCustomDb(path: string): Promise<Account> {
    return await invoke('import_custom_db', { path });
}

export async function syncAccountFromDb(): Promise<Account | null> {
    return await invoke('sync_account_from_db');
}

export async function toggleProxyStatus(accountId: string, enable: boolean, reason?: string): Promise<void> {
    return await invoke('toggle_proxy_status', { accountId, enable, reason });
}

export async function clearAccountForbidden(accountId: string): Promise<void> {
    return await invoke('clear_account_forbidden', { accountId });
}

/**
 * 重新排序账号列表
 * @param accountIds 按新顺序排列的账号ID数组
 */
export async function reorderAccounts(accountIds: string[]): Promise<void> {
    return await invoke('reorder_accounts', { accountIds });
}

// 设备指纹相关
export interface DeviceProfilesResponse {
    current_storage?: DeviceProfile;
    history?: DeviceProfileVersion[];
    baseline?: DeviceProfile;
}

export async function getDeviceProfiles(accountId: string): Promise<DeviceProfilesResponse> {
    return await invoke('get_device_profiles', { accountId });
}

export async function bindDeviceProfile(accountId: string, mode: 'capture' | 'generate'): Promise<DeviceProfile> {
    return await invoke('bind_device_profile', { accountId, mode });
}

export async function restoreOriginalDevice(): Promise<string> {
    return await invoke('restore_original_device');
}

export async function listDeviceVersions(accountId: string): Promise<DeviceProfilesResponse> {
    return await invoke('list_device_versions', { accountId });
}

export async function restoreDeviceVersion(accountId: string, versionId: string): Promise<DeviceProfile> {
    return await invoke('restore_device_version', { accountId, versionId });
}

export async function deleteDeviceVersion(accountId: string, versionId: string): Promise<void> {
    return await invoke('delete_device_version', { accountId, versionId });
}

export async function openDeviceFolder(): Promise<void> {
    return await invoke('open_device_folder');
}

export async function previewGenerateProfile(): Promise<DeviceProfile> {
    return await invoke('preview_generate_profile');
}

export async function bindDeviceProfileWithProfile(accountId: string, profile: DeviceProfile): Promise<DeviceProfile> {
    return await invoke('bind_device_profile_with_profile', { accountId, profile });
}

// 预热相关
export async function warmUpAllAccounts(): Promise<string> {
    return await invoke('warm_up_all_accounts');
}

export async function warmUpAccount(accountId: string): Promise<string> {
    return await invoke('warm_up_account', { accountId });
}

// 导出账号相关
export interface ExportAccountItem {
    email: string;
    refresh_token: string;
}

export interface ExportAccountsResponse {
    accounts: ExportAccountItem[];
}

export async function exportAccounts(accountIds: string[]): Promise<ExportAccountsResponse> {
    return await invoke('export_accounts', { accountIds });
}

// 自定义标签相关
export async function updateAccountLabel(accountId: string, label: string): Promise<void> {
    return await invoke('update_account_label', { accountId, label });
}

// 账号模型访问规则 (Fixes #4004)
export async function updateAccountModelAccess(accountId: string, modelAccess: ModelAccessRule | null): Promise<void> {
    return await invoke('update_account_model_access', { accountId, modelAccess });
}

// GCP 项目 ID 相关
export async function updateAccountProjectId(accountId: string, projectId: string | null): Promise<void> {
    return await invoke('update_account_project_id', { accountId, projectId: projectId || null });
}

export async function autoFetchAccountProjectId(accountId: string): Promise<string> {
    return await invoke('auto_fetch_account_project_id', { accountId });
}

// 解除 403 模型冻结
export async function removeAccountForbiddenModel(accountId: string, model?: string): Promise<boolean> {
    return await invoke('remove_account_forbidden_model', { accountId, model: model || null });
}
