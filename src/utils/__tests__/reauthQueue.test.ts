// Run with npx tsx src/utils/__tests__/reauthQueue.test.ts
import type { Account } from '../../types/account';
import { ReauthQueue, reauthTargets, type ReauthProgress } from '../reauthQueue';

function equal(actual: unknown, expected: unknown) {
    if (JSON.stringify(actual) !== JSON.stringify(expected)) {
        throw new Error(`Expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

function deferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>(r => { resolve = r; });
    return { promise, resolve };
}

const accounts = Array.from({ length: 12 }, (_, i) => ({
    id: String(i), email: `user${i}@example.invalid`, aicode_reauth_available: i < 9,
    token: { access_token: 'must not be queued' },
} as Account));
const targets = reauthTargets([...accounts, accounts[0]]);
const tick = () => new Promise<void>(resolve => setTimeout(resolve, 2));

function fixture(size: number, overrides: Partial<ConstructorParameters<typeof ReauthQueue>[1]> = {}) {
    const opened: string[] = [];
    const cancelled: string[] = [];
    const reports: (ReauthProgress | null)[] = [];
    let refreshed = 0;
    const queue = new ReauthQueue(targets.slice(0, size), {
        prepare: async id => ({ ticket: id, url: id }),
        open: async url => { opened.push(url); return true; },
        check: async (ticket, cancel) => {
            if (cancel) cancelled.push(ticket);
            return cancel ? 'cancelled' : 'done';
        },
        refresh: async () => { refreshed++; },
        report: report => reports.push(report),
        pollMs: 1,
        ...overrides,
    });
    const last = () => reports[reports.length - 1];
    async function waitFor(phase: ReauthProgress['phase']) {
        for (let i = 0; i < 400; i++) {
            const state = last();
            if (state?.phase === phase) return state;
            await tick();
        }
        queue.dispose();
        throw new Error('Timeout waiting for ' + phase);
    }
    return { queue, last, waitFor, opened, cancelled, refreshed: () => refreshed };
}

async function run() {
    equal(targets.length, 9);
    equal(reauthTargets(accounts, new Set(['1', '11'])), [{ id: '1', email: 'user1@example.invalid' }]);
    equal(reauthTargets(accounts, new Set()), []);
    console.log('PASS: only selected, flagged, unique identities, no credentials');

    const gate = deferred<string>();
    const batch = fixture(9, { check: async ticket => ticket === '0' ? gate.promise : 'done' });
    await Promise.all([batch.queue.start(), batch.queue.start()]);
    await tick();
    equal(batch.opened, ['0']);
    gate.resolve('done');
    equal((await batch.waitFor('finished')).completed, 9);
    equal(batch.opened, targets.map(a => a.id));
    equal(batch.refreshed(), 9);
    console.log('PASS: one at a time, nine refreshes, no double start');

    let attempts = 0;
    const retry = fixture(2, {
        prepare: async id => ({ ticket: String(++attempts), url: id }),
        check: async ticket => ticket === '1' ? 'wrong_account' : 'done',
    });
    await retry.queue.start();
    equal((await retry.waitFor('error')).error, 'wrong_account');
    equal(retry.refreshed(), 0);
    await retry.queue.action('retry');
    equal((await retry.waitFor('finished')).completed, 2);
    equal(retry.opened, ['0', '0', '1']);
    console.log('PASS: wrong identity pauses, retry uses a fresh ticket');

    const skip = fixture(2);
    await skip.queue.start();
    await skip.queue.action('skip');
    equal((await skip.waitFor('finished')).skipped, 1);
    equal(skip.cancelled, ['0']);
    equal(skip.refreshed(), 1);
    console.log('PASS: skipping closes only the current ticket');

    const pending = deferred<{ ticket: string; url: string }>();
    const late = fixture(2, { prepare: () => pending.promise });
    const start = late.queue.start();
    await late.queue.action('cancel');
    pending.resolve({ ticket: 'late', url: 'unused' });
    await start;
    equal(late.cancelled, ['late']);
    equal(late.opened, []);
    equal(late.last(), null);
    console.log('PASS: stop while preparing disposes the late result');

    const saving = fixture(2, { check: async () => 'pending' });
    await saving.queue.start();
    await saving.queue.action('cancel');
    await tick();
    equal(saving.opened, ['0']);
    equal(saving.last(), null);
    console.log('PASS: stop while saving never opens the next login');
}

void run();
