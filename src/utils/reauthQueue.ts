import type { Account } from '../types/account';
import { canOfferAicodeReauth } from './accountStatus';

export type ReauthItem = Pick<Account, 'id' | 'email'>;
export function reauthTargets(accounts: Account[], selected?: Set<string>): ReauthItem[] {
    // Freeze only the identity of each item. Do not hold credentials in the queue.
    const targets = new Map<string, ReauthItem>();
    for (const account of accounts) {
        if ((!selected || selected.has(account.id)) && canOfferAicodeReauth(account)) {
            targets.set(account.id, { id: account.id, email: account.email });
        }
    }
    return [...targets.values()];
}

type Phase = 'preparing' | 'waiting' | 'blocked' | 'error' | 'stopping' | 'finished';
export interface ReauthProgress {
    item?: ReauthItem;
    total: number;
    position: number;
    completed: number;
    skipped: number;
    phase: Phase;
    error?: string;
}

interface ReauthDriver {
    prepare: (id: string) => Promise<{ url: string; ticket: string }>;
    check: (ticket: string, cancel: boolean) => Promise<string>;
    open: (url: string) => Promise<boolean>;
    refresh: () => Promise<void>;
    report: (progress: ReauthProgress | null) => void;
    pollMs?: number;
}

export class ReauthQueue {
    private step = 0;
    private completed = 0;
    private skipped = 0;
    private phase: Phase = 'preparing';
    private attempt = 0;
    private current?: { url: string; ticket: string };
    private timer?: ReturnType<typeof setTimeout>;
    private failures = 0;

    constructor(private items: ReauthItem[], private driver: ReauthDriver) {}

    private show(phase: Phase, error?: string) {
        this.phase = phase;
        this.driver.report({
            phase, error,
            total: this.items.length,
            item: this.items[this.step],
            position: Math.min(this.step + 1, this.items.length),
            completed: this.completed, skipped: this.skipped,
        });
    }

    async start() {
        if (this.attempt !== 0) return;
        await this.next();
    }

    private async next() {
        const attempt = ++this.attempt;
        this.current = undefined;
        this.failures = 0;
        if (this.step >= this.items.length) return this.show('finished');
        this.show('preparing');
        try {
            const flow = await this.driver.prepare(this.items[this.step].id);
            if (attempt !== this.attempt) {
                await this.driver.check(flow.ticket, true).catch(() => {});
                return;
            }
            this.current = flow;
            this.show('waiting');
            await this.reopen();
            if (attempt === this.attempt) this.schedule(attempt);
        } catch (err) {
            if (attempt !== this.attempt) return;
            if (err === 'not_needed') return this.advance(true);
            this.show('error', typeof err === 'string' ? err : 'unknown');
        }
    }

    async reopen() {
        if (!this.current || !['waiting', 'blocked'].includes(this.phase)) return;
        const attempt = this.attempt;
        const opened = await this.driver.open(this.current.url).catch(() => false);
        if (attempt === this.attempt) this.show(opened ? 'waiting' : 'blocked');
    }

    private schedule(attempt: number) {
        this.timer = setTimeout(() => void this.poll(attempt), this.driver.pollMs ?? 900);
    }

    private async poll(attempt: number) {
        if (!this.current || attempt !== this.attempt) return;
        try {
            const status = await this.driver.check(this.current.ticket, false);
            if (attempt !== this.attempt) return;
            this.failures = 0;
            if (status === 'pending') return this.schedule(attempt);
            this.current = undefined;
            if (status === 'done') return this.advance(true);
            this.show('error', status);
        } catch {
            if (attempt !== this.attempt) return;
            if (++this.failures < 3) return this.schedule(attempt);
            this.show('error', 'connection');
        }
    }

    private async advance(completed: boolean): Promise<void> {
        const attempt = ++this.attempt;
        this.step++;
        if (completed) {
            this.completed++;
            this.show('preparing');
            await this.driver.refresh().catch(() => {});
        } else {
            this.skipped++;
        }
        if (attempt === this.attempt) await this.next();
    }

    // Invalidate pending callbacks before cancelling, then wait for the matching
    // ticket to close before opening another Google session.
    async action(action: 'cancel' | 'skip' | 'retry') {
        if (this.phase === 'stopping') return;
        if (action !== 'cancel' && (this.phase === 'preparing' || this.phase === 'finished')) return;
        const attempt = ++this.attempt;
        clearTimeout(this.timer);
        const flow = this.current;
        this.show('stopping');
        let status = 'cancelled';
        if (flow) {
            try {
                status = await this.driver.check(flow.ticket, true);
                // Saving has already committed to a short atomic write. Stopping
                // the batch must never open the next account, even in this race.
                if (attempt !== this.attempt) return;
                if (status === 'pending' && action !== 'cancel') {
                    this.show('waiting');
                    this.schedule(attempt);
                    return;
                }
            } catch {
                if (attempt !== this.attempt) return;
                if (action !== 'cancel') return this.show('error', 'connection');
            }
        }
        if (attempt !== this.attempt) return;
        this.current = undefined;
        if (action === 'cancel') {
            this.driver.report(null);
            if (status === 'done' || status === 'pending') void this.driver.refresh().catch(() => {});
        } else if (status === 'done') {
            await this.advance(true);
        } else if (action === 'retry') {
            await this.next();
        } else {
            await this.advance(false);
        }
    }

    dispose() {
        ++this.attempt;
        clearTimeout(this.timer);
        if (this.current) void this.driver.check(this.current.ticket, true).catch(() => {});
        this.current = undefined;
    }
}
