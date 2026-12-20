import type { Account } from '../types/account';

export function accountChannels(account: Pick<Account, 'token' | 'oauth_channels'>) {
    // The admin API exposes names only. Desktop snapshots may include channel objects.
    const keys = new Set([...(account.oauth_channels ?? []), account.token?.oauth_client_key,
        ...Object.keys(account.token?.channel_tokens ?? {})]
        .map(k => k?.trim().toLowerCase()).filter(Boolean));
    const legacy = ['antigravity', 'antigravity_enterprise', 'antigravity_personal'].some(k => keys.has(k));
    const unified = keys.has('antigravity_unified');
    const gcp = keys.has('antigravity_gcp');
    return { keys, legacy, unified, gcp, needsUpgrade: legacy && !unified && !gcp };
}

export function usesUnified(version?: string | null) {
    const match = /^v?(\d+)\.(\d+)(?:\.|$|[-+])/i.exec(version?.trim() ?? '');
    return !!match && (+match[1] > 2 || (+match[1] === 2 && +match[2] >= 40));
}

export function authorizationKey(account: Account) {
    return JSON.stringify([account.id, [...accountChannels(account).keys].sort()]);
}

export function warnOnLegacySwitch(account: Account | undefined, target?: string, version?: string | null) {
    return target === 'classic' && usesUnified(version) && !!account && accountChannels(account).needsUpgrade;
}
