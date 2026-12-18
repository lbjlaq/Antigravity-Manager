import { create } from 'zustand';
import { request } from '../utils/request';

export interface ZcodeAccount {
    id: string;
    authMode: 'oauth' | 'api_key';
    provider: string;
    email: string;
    displayName: string | null;
    userId: string | null;
    plan: string | null;
    enabled: boolean;
    requiresReauth: boolean;
    expiresAt: number | null;
    billing: ZcodeBilling | null;
    syncError: string | null;
}

export interface ZcodeGrant {
    id: string;
    name: string;
    models: string[];
    meter: string;
    unit: string;
    amount: number | null;
    period: string;
}

export interface ZcodePlan {
    id: string;
    instanceId: string;
    name: string;
    description: string;
    status: string;
    startsAt: number | null;
    endsAt: number | null;
    grants: ZcodeGrant[];
}

export interface ZcodeQuota {
    id: string;
    planId: string;
    instanceId: string;
    grantId: string;
    name: string;
    models: string[];
    unit: string;
    total: number | null;
    used: number | null;
    available: number | null;
    resetsAt: number | null;
    expiresAt: number | null;
}

export interface ZcodeBilling {
    checkedAt: number;
    serverTime: number;
    plans: ZcodePlan[];
    quotas: ZcodeQuota[];
    offers: ZcodePlan[];
    offersError: string | null;
}

export interface ZcodeModel {
    alias: string;
    slug: string;
    displayName: string;
}

interface ZcodeAccountState {
    accounts: ZcodeAccount[];
    models: ZcodeModel[];
    loadAccounts: (force?: boolean) => Promise<void>;
}

let loadSequence = 0;

export const useZcodeAccountStore = create<ZcodeAccountState>(set => ({
    accounts: [],
    models: [],
    loadAccounts: async (force = false) => {
        const sequence = ++loadSequence;
        const accounts = await request<ZcodeAccount[]>('refresh_zcode_accounts', { force });
        const models = await request<ZcodeModel[]>('list_zcode_models');
        if (sequence === loadSequence) set({ accounts, models });
    },
}));
