import { create } from 'zustand';
import { request } from '../utils/request';

export interface WorkbuddyAccount {
    id: string;
    email: string;
    nickname: string | null;
    uid: string | null;
    enterpriseId: string | null;
    enterpriseName: string | null;
    domain: string | null;
    plan: string | null;
    enabled: boolean;
    requiresReauth: boolean;
    expiresAt: number | null;
}

export interface WorkbuddyModel {
    alias: string;
    slug: string;
    displayName: string;
}

interface WorkbuddyAccountState {
    accounts: WorkbuddyAccount[];
    models: WorkbuddyModel[];
    loadAccounts: () => Promise<void>;
}

let loadSequence = 0;

export const useWorkbuddyAccountStore = create<WorkbuddyAccountState>(set => ({
    accounts: [],
    models: [],
    loadAccounts: async () => {
        const sequence = ++loadSequence;
        const [accounts, models] = await Promise.all([
            request<WorkbuddyAccount[]>('list_workbuddy_accounts'),
            request<WorkbuddyModel[]>('list_workbuddy_models'),
        ]);
        if (sequence === loadSequence) {
            set({ accounts, models });
        }
    },
}));
