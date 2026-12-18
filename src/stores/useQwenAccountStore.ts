import { create } from 'zustand';
import { request } from '../utils/request';

export interface QwenAccount {
    id: string;
    name: string | null;
    email: string | null;
    userId: string | null;
    authMode: string;
    region: string;
    issuer: string;
    inferenceOrigin: string;
    modelCount: number;
    enabled: boolean;
    requiresReauth: boolean;
    expiresAt: number | null;
}

export interface QwenModel {
    alias: string;
    slug: string;
    displayName: string;
}

export interface QwenOAuthStartResponse {
    loginId: string;
    authUrl: string;
    userCode: string;
    expiresIn: number;
    intervalSeconds: number;
}

interface QwenAccountState {
    accounts: QwenAccount[];
    models: QwenModel[];
    loadAccounts: () => Promise<void>;
}

let loadSequence = 0;

export const useQwenAccountStore = create<QwenAccountState>(set => ({
    accounts: [],
    models: [],
    loadAccounts: async () => {
        const sequence = ++loadSequence;
        const [accounts, models] = await Promise.all([
            request<QwenAccount[]>('list_qwen_accounts'),
            request<QwenModel[]>('list_qwen_models'),
        ]);
        if (sequence === loadSequence) {
            set({ accounts, models });
        }
    },
}));
