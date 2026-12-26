/**
 * Unit tests for theme preference resolution and native/DOM sync invariants (Fixes #4427).
 * Run via esbuild + node.
 */
import {
    bindThemePreference,
    getNextToggleTheme,
    normalizeThemePreference,
    resolveTheme,
    type MediaQueryLike,
    type ResolvedTheme,
    type ThemePreference,
} from '../theme';

let passed = 0;
let failed = 0;

function assert(condition: unknown, message: string): asserts condition {
    if (!condition) {
        throw new Error(message);
    }
}

function assertEqual<T>(actual: T, expected: T, label?: string): void {
    if (actual !== expected) {
        throw new Error(`${label ? `${label}: ` : ''}expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

function assertArrayEqual<T>(actual: readonly T[], expected: readonly T[], label?: string): void {
    if (JSON.stringify(actual) !== JSON.stringify(expected)) {
        throw new Error(`${label ? `${label}: ` : ''}expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

async function flushMicrotasks(turns = 6): Promise<void> {
    for (let i = 0; i < turns; i++) {
        await Promise.resolve();
    }
}

class FakeMediaQuery implements MediaQueryLike {
    matches: boolean;
    private listeners = new Set<(event: { matches: boolean }) => void>();

    constructor(initialMatches: boolean) {
        this.matches = initialMatches;
    }

    addEventListener(_type: 'change', listener: (event: { matches: boolean }) => void): void {
        this.listeners.add(listener);
    }

    removeEventListener(_type: 'change', listener: (event: { matches: boolean }) => void): void {
        this.listeners.delete(listener);
    }

    emit(matches: boolean): void {
        this.matches = matches;
        for (const listener of [...this.listeners]) {
            listener({ matches });
        }
    }

    listenerCount(): number {
        return this.listeners.size;
    }
}

async function test(name: string, fn: () => void | Promise<void>): Promise<void> {
    try {
        await fn();
        passed++;
        console.log(`  ok  ${name}`);
    } catch (err) {
        failed++;
        console.error(`  FAIL  ${name}:`, err);
    }
}

await test('normalizeThemePreference and resolveTheme handle valid and fallback values', () => {
    assertEqual(normalizeThemePreference('dark'), 'dark');
    assertEqual(normalizeThemePreference('LIGHT'), 'light');
    assertEqual(normalizeThemePreference(' system '), 'system');
    assertEqual(normalizeThemePreference(''), 'system');
    assertEqual(normalizeThemePreference(undefined), 'system');
    assertEqual(normalizeThemePreference('invalid'), 'system');

    assertEqual(resolveTheme('dark', false), 'dark');
    assertEqual(resolveTheme('light', true), 'light');
    assertEqual(resolveTheme('system', true), 'dark');
    assertEqual(resolveTheme('system', false), 'light');
});

await test('getNextToggleTheme toggles against the resolved system theme', () => {
    assertEqual(getNextToggleTheme('system', false), 'dark', 'system+light should toggle to dark');
    assertEqual(getNextToggleTheme('system', true), 'light', 'system+dark should toggle to light');
    assertEqual(getNextToggleTheme('light', true), 'dark');
    assertEqual(getNextToggleTheme('dark', false), 'light');
});

await test('system mode syncs native theme with "system" only and never locks light/dark across OS changes', async () => {
    const mediaQuery = new FakeMediaQuery(false);
    const nativeSyncCalls: ThemePreference[] = [];
    const visualThemes: ResolvedTheme[] = [];
    const savedPrefs: ThemePreference[] = [];
    const nativeListeners = new Set<(theme: ResolvedTheme) => void>();
    let nativeUnlistened = false;
    let liveOsTheme: ResolvedTheme = 'light';

    const cleanup = bindThemePreference('system', {
        savePreference: (pref) => savedPrefs.push(pref),
        syncNativeThemePreference: async (pref) => {
            nativeSyncCalls.push(pref);
        },
        getNativeResolvedTheme: async () => liveOsTheme,
        subscribeNativeThemeChanged: async (listener) => {
            nativeListeners.add(listener);
            return () => {
                nativeUnlistened = true;
                nativeListeners.delete(listener);
            };
        },
        getSystemMediaQuery: () => mediaQuery,
        applyVisualTheme: (resolved) => visualThemes.push(resolved),
    });

    await flushMicrotasks();

    assertArrayEqual(savedPrefs, ['system'], 'saved preference');
    assertArrayEqual(nativeSyncCalls, ['system'], 'initial native sync must pass system');
    assertArrayEqual(visualThemes, ['light'], 'initial visual theme');

    // Simulate macOS switching from light to dark at dusk
    liveOsTheme = 'dark';
    mediaQuery.emit(true);
    for (const listener of nativeListeners) listener('dark');

    // Simulate macOS switching back from dark to light at dawn
    liveOsTheme = 'light';
    mediaQuery.emit(false);
    for (const listener of nativeListeners) listener('light');

    assertArrayEqual(
        nativeSyncCalls,
        ['system'],
        'OS appearance transitions must never call set_window_theme with resolved light/dark'
    );
    assertArrayEqual(visualThemes, ['light', 'dark', 'dark', 'light', 'light'], 'visual themes updated on every OS change');

    cleanup();
    assertEqual(mediaQuery.listenerCount(), 0, 'mediaQuery listener removed');
    assertEqual(nativeUnlistened, true, 'native theme listener removed');
});

await test('switching from dark back to system resets native appearance before reading live theme', async () => {
    // Simulates macOS where NSApp.appearance was locked to dark while real OS is light:
    // matchMedia still reports dark until native reset completes, whereas native window.theme()
    // immediately reflects the real OS theme after syncNativeThemePreference('system') finishes.
    const mediaQuery = new FakeMediaQuery(true);
    const events: string[] = [];
    let nativeAppearanceLocked: ThemePreference = 'dark';
    let resolveNativeSync!: () => void;

    const cleanup = bindThemePreference('system', {
        syncNativeThemePreference: async (pref) => {
            events.push(`sync:${pref}`);
            await new Promise<void>((resolve) => {
                resolveNativeSync = () => {
                    nativeAppearanceLocked = pref;
                    resolve();
                };
            });
        },
        getNativeResolvedTheme: async () => {
            events.push(`readNative:${nativeAppearanceLocked}`);
            return nativeAppearanceLocked === 'system' ? 'light' : 'dark';
        },
        getSystemMediaQuery: () => mediaQuery,
        applyVisualTheme: (resolved) => events.push(`visual:${resolved}`),
    });

    await flushMicrotasks();
    assertArrayEqual(events, ['sync:system'], 'must wait for native unlock before reading theme');

    resolveNativeSync();
    await flushMicrotasks();

    assertArrayEqual(
        events,
        ['sync:system', 'readNative:system', 'visual:light'],
        'reads true OS light theme after unlock rather than stale dark matchMedia'
    );
    cleanup();
});

await test('cleanup cancels in-flight system resolution and late native listener registration', async () => {
    const mediaQuery = new FakeMediaQuery(false);
    const visualThemes: ResolvedTheme[] = [];
    let resolveSync!: () => void;
    let resolveSubscribe!: (unlisten: () => void) => void;
    let lateUnlistened = false;

    const cleanup = bindThemePreference('system', {
        syncNativeThemePreference: () => new Promise<void>((resolve) => {
            resolveSync = resolve;
        }),
        getNativeResolvedTheme: async () => 'dark',
        subscribeNativeThemeChanged: () => new Promise<() => void>((resolve) => {
            resolveSubscribe = resolve;
        }),
        getSystemMediaQuery: () => mediaQuery,
        applyVisualTheme: (resolved) => visualThemes.push(resolved),
    });

    // User immediately switches away before async sync completes
    cleanup();
    resolveSync();
    resolveSubscribe(() => {
        lateUnlistened = true;
    });
    await flushMicrotasks();

    assertArrayEqual(visualThemes, [], 'stale async resolution must not overwrite DOM');
    assert(lateUnlistened, 'late-resolving native listener must be immediately unlistened');
});

await test('web/non-tauri mode resolves system theme synchronously via matchMedia', () => {
    const mediaQuery = new FakeMediaQuery(true);
    const visualThemes: ResolvedTheme[] = [];

    const cleanup = bindThemePreference('system', {
        getSystemMediaQuery: () => mediaQuery,
        applyVisualTheme: (resolved) => visualThemes.push(resolved),
    });

    assertArrayEqual(visualThemes, ['dark'], 'initial web system theme');
    mediaQuery.emit(false);
    assertArrayEqual(visualThemes, ['dark', 'light'], 'updated web system theme');
    cleanup();
    assertEqual(mediaQuery.listenerCount(), 0);
});

await test('explicit dark/light preference applies visually and passes exact preference to native sync', async () => {
    const nativeSyncCalls: ThemePreference[] = [];
    const visualThemes: ResolvedTheme[] = [];

    const cleanup = bindThemePreference('dark', {
        syncNativeThemePreference: async (pref) => {
            nativeSyncCalls.push(pref);
        },
        applyVisualTheme: (resolved) => visualThemes.push(resolved),
    });

    await flushMicrotasks();
    assertArrayEqual(visualThemes, ['dark']);
    assertArrayEqual(nativeSyncCalls, ['dark']);
    cleanup();
});

console.log(`\nTheme sync tests: ${passed} passed, ${failed} failed`);
if (failed > 0) {
    throw new Error(`Theme sync tests failed: ${failed}`);
}
