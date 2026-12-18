import { create } from 'zustand';
import { request } from '../utils/request';

export interface CodexAccount {
    id: string;
    email: string;
    workspace: string | null;
    name: string | null;
    plan: string | null;
    enabled: boolean;
    requiresReauth: boolean;
    expiresAt: number | null;
}

export interface CodexModel {
    alias: string;
    slug: string;
    displayName: string;
}

interface CodexAccountState {
    accounts: CodexAccount[];
    models: CodexModel[];
    loadAccounts: () => Promise<void>;
}

let loadSequence = 0;

export const useCodexAccountStore = create<CodexAccountState>(set => ({
    accounts: [],
    models: [],
    loadAccounts: async () => {
        const sequence = ++loadSequence;
        const [accounts, models] = await Promise.all([
            request<CodexAccount[]>('list_codex_accounts'),
            request<CodexModel[]>('list_codex_models'),
        ]);
        if (sequence === loadSequence) {
            set({ accounts, models });
        }
    },
}));
