/**
 * Unit tests for persistent Hub update notice dismissal helpers.
 * Run: npx tsx src/utils/__tests__/hubUpdateNotice.test.ts
 */
import {
    HUB_UPDATE_DISMISS_ALL,
    HUB_UPDATE_DISMISSED_KEY,
    dismissHubUpdateNoticePermanently,
    dismissHubUpdateNoticeVersion,
    isHubUpdateNoticeDismissed,
    resetHubUpdateNoticeDismissal,
} from '../hubUpdateNotice';

let passed = 0;
let failed = 0;

function assert(condition: boolean, label: string) {
    if (condition) {
        passed++;
        console.log(`  PASS: ${label}`);
    } else {
        failed++;
        console.error(`  FAIL: ${label}`);
    }
}

function createMemoryStorage() {
    const map = new Map<string, string>();
    return {
        getItem: (key: string) => map.get(key) ?? null,
        setItem: (key: string, value: string) => {
            map.set(key, value);
        },
        removeItem: (key: string) => {
            map.delete(key);
        },
    };
}

console.log('Testing hubUpdateNotice helpers...');

const storage = createMemoryStorage();
assert(!isHubUpdateNoticeDismissed('2.37.0', storage), 'default state is not dismissed');

dismissHubUpdateNoticeVersion('2.37.0', storage);
assert(
    isHubUpdateNoticeDismissed('2.37.0', storage),
    'version dismissal suppresses the dismissed version'
);
assert(
    !isHubUpdateNoticeDismissed('2.38.0', storage),
    'version dismissal still allows newer versions'
);

dismissHubUpdateNoticePermanently(storage);
assert(
    storage.getItem(HUB_UPDATE_DISMISSED_KEY) === HUB_UPDATE_DISMISS_ALL,
    'permanent dismissal persists "all" sentinel'
);
assert(
    isHubUpdateNoticeDismissed('2.37.0', storage),
    'permanent dismissal suppresses current version'
);
assert(
    isHubUpdateNoticeDismissed('2.38.0', storage),
    'permanent dismissal suppresses future versions'
);
assert(
    isHubUpdateNoticeDismissed(null, storage),
    'permanent dismissal suppresses null/empty version'
);

resetHubUpdateNoticeDismissal(storage);
assert(
    !isHubUpdateNoticeDismissed('2.37.0', storage),
    'reset clears dismissal preference'
);

const throwingStorage = {
    getItem: () => {
        throw new Error('blocked');
    },
    setItem: () => {
        throw new Error('blocked');
    },
    removeItem: () => {
        throw new Error('blocked');
    },
};
dismissHubUpdateNoticePermanently(throwingStorage);
resetHubUpdateNoticeDismissal(throwingStorage);
assert(
    !isHubUpdateNoticeDismissed('2.37.0', throwingStorage),
    'throwing storage fails safely without throwing'
);

console.log(`\nResults: ${passed} passed, ${failed} failed`);
if (failed > 0) {
    throw new Error(`${failed} hubUpdateNotice assertion(s) failed`);
}
