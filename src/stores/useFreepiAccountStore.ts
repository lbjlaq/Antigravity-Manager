import { create } from 'zustand';
import { request } from '../utils/request';

export interface FreepiAccount {
    id: string;
    handle: string | null;
    userId: string | null;
    issuer: string;
    tier: string | null;
    remainingCreditsToday: number | null;
    allowanceCredits: number | null;
    remainingUsdToday: number | null;
    capUsdToday: number | null;
    creditUsd: number | null;
    enabled: boolean;
    requiresReauth: boolean;
    expiresAt: number | null;
}

export interface FreepiModel {
    alias: string;
    slug: string;
    displayName: string;
}

export interface FreepiOAuthStartResponse {
    loginId: string;
    authUrl: string;
    confirmCode: string;
    expiresIn: number;
    intervalSeconds: number;
}

interface FreepiAccountState {
    accounts: FreepiAccount[];
    models: FreepiModel[];
    loadAccounts: () => Promise<void>;
}

let loadSequence = 0;

export const useFreepiAccountStore = create<FreepiAccountState>(set => ({
    accounts: [],
    models: [],
    loadAccounts: async () => {
        const sequence = ++loadSequence;
        const [accounts, models] = await Promise.all([
            request<FreepiAccount[]>('list_freepi_accounts'),
            request<FreepiModel[]>('list_freepi_models'),
        ]);
        if (sequence === loadSequence) {
            set({ accounts, models });
        }
    },
}));
