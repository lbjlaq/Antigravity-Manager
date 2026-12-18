export const HUB_UPDATE_DISMISSED_KEY = 'antigravity_hub_update_dismissed';
export const HUB_UPDATE_DISMISS_ALL = 'all';

type StorageReader = Pick<Storage, 'getItem'>;
type StorageWriter = Pick<Storage, 'setItem'>;
type StorageRemover = Pick<Storage, 'removeItem'>;

function resolveStorage<T>(provided: T | null | undefined): T | null {
    if (provided !== undefined) return provided;
    return typeof localStorage !== 'undefined' ? (localStorage as unknown as T) : null;
}

export function isHubUpdateNoticeDismissed(
    latestVersion?: string | null,
    storage?: StorageReader | null
): boolean {
    const store = resolveStorage(storage);
    if (!store) return false;
    try {
        const saved = store.getItem(HUB_UPDATE_DISMISSED_KEY)?.trim();
        if (!saved) return false;
        if (saved === HUB_UPDATE_DISMISS_ALL) return true;
        const normalizedVersion = latestVersion?.trim();
        return Boolean(normalizedVersion && saved === normalizedVersion);
    } catch {
        return false;
    }
}

export function dismissHubUpdateNoticePermanently(storage?: StorageWriter | null): void {
    const store = resolveStorage(storage);
    if (!store) return;
    try {
        store.setItem(HUB_UPDATE_DISMISSED_KEY, HUB_UPDATE_DISMISS_ALL);
    } catch {
        // Ignore storage write errors (e.g. quota or private mode)
    }
}

export function dismissHubUpdateNoticeVersion(
    version: string,
    storage?: StorageWriter | null
): void {
    const store = resolveStorage(storage);
    const trimmed = version.trim();
    if (!store || !trimmed) return;
    try {
        store.setItem(HUB_UPDATE_DISMISSED_KEY, trimmed);
    } catch {
        // Ignore storage write errors
    }
}

export function resetHubUpdateNoticeDismissal(storage?: StorageRemover | null): void {
    const store = resolveStorage(storage);
    if (!store) return;
    try {
        store.removeItem(HUB_UPDATE_DISMISSED_KEY);
    } catch {
        // Ignore storage errors
    }
}
