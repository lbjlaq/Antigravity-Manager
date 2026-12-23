/**
 * Standalone verification for copyToClipboard fallback inside native modal <dialog>.
 * Run: npx tsx src/utils/__tests__/clipboard.test.ts
 */
import { copyToClipboard } from '../clipboard';

let passed = 0;
let failed = 0;

async function test(description: string, fn: () => Promise<void> | void): Promise<void> {
    try {
        await fn();
        passed++;
    } catch (err) {
        failed++;
        console.error(`  FAIL: ${description} — ${(err as Error).message}`);
    }
}

function assertEqual<T>(actual: T, expected: T, msg?: string): void {
    if (actual !== expected) {
        throw new Error(`${msg ? msg + ': ' : ''}expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

interface MockTextArea {
    value: string;
    style: Record<string, string>;
    parent: MockContainer | null;
    attrs: Record<string, string>;
    focused: boolean;
    selected: boolean;
    selectionRange: [number, number] | null;
    setAttribute: (k: string, v: string) => void;
    focus: () => void;
    select: () => void;
    setSelectionRange: (start: number, end: number) => void;
    remove: () => void;
}

interface MockContainer {
    name: string;
    children: MockTextArea[];
    appendChild: (el: MockTextArea) => void;
}

function makeContainer(name: string): MockContainer {
    const container: MockContainer = {
        name,
        children: [],
        appendChild(el) {
            el.parent = container;
            container.children.push(el);
        },
    };
    return container;
}

function installDomMock(options: {
    openDialogs: MockContainer[];
    activeDialog?: MockContainer | null;
    execResult?: boolean;
    execThrows?: boolean;
    secureContext?: boolean;
}) {
    const events: string[] = [];
    const created: MockTextArea[] = [];
    const body = makeContainer('body');
    const prevFocused = {
        focus(arg?: { preventScroll?: boolean }) {
            events.push(`restore-focus:${Boolean(arg?.preventScroll)}`);
        },
        closest(selector: string) {
            return selector === 'dialog[open]' ? (options.activeDialog ?? null) : null;
        },
    };

    (globalThis as any).window = { isSecureContext: Boolean(options.secureContext) };
    Object.defineProperty(globalThis, 'navigator', {
        configurable: true,
        value: {},
    });
    (globalThis as any).document = {
        body,
        activeElement: prevFocused,
        querySelectorAll(selector: string) {
            return selector === 'dialog[open]' ? options.openDialogs : [];
        },
        createElement(tag: string): MockTextArea {
            assertEqual(tag, 'textarea', 'fallback creates textarea');
            const el: MockTextArea = {
                value: '',
                style: {},
                parent: null,
                attrs: {},
                focused: false,
                selected: false,
                selectionRange: null,
                setAttribute(k, v) {
                    el.attrs[k] = v;
                },
                focus() {
                    el.focused = true;
                    events.push(`focus:${el.parent?.name}`);
                },
                select() {
                    el.selected = true;
                    events.push(`select:${el.parent?.name}`);
                },
                setSelectionRange(start, end) {
                    el.selectionRange = [start, end];
                },
                remove() {
                    if (el.parent) {
                        el.parent.children = el.parent.children.filter(c => c !== el);
                        events.push(`remove:${el.parent.name}`);
                    }
                },
            };
            created.push(el);
            return el;
        },
        execCommand(cmd: string) {
            assertEqual(cmd, 'copy', 'execCommand uses copy');
            events.push(`exec:${created[0]?.parent?.name}`);
            if (options.execThrows) {
                throw new Error('blocked');
            }
            return options.execResult ?? true;
        },
    };

    return { body, created, events };
}

async function run() {
    await test('mounts textarea inside the topmost open dialog on insecure HTTP', async () => {
        const lowerDialog = makeContainer('lower-dialog');
        const topDialog = makeContainer('top-dialog');
        const { body, created, events } = installDomMock({
            openDialogs: [lowerDialog, topDialog],
            secureContext: false,
        });

        const ok = await copyToClipboard('https://example.invalid/verify?token=abc');
        assertEqual(ok, true, 'copy succeeds');
        assertEqual(created.length, 1, 'creates one textarea');
        assertEqual(created[0].attrs.readonly, '', 'sets readonly attribute');
        assertEqual(created[0].focused, true, 'focuses textarea');
        assertEqual(created[0].selected, true, 'selects textarea');
        assertEqual(created[0].selectionRange?.[1], 'https://example.invalid/verify?token=abc'.length, 'sets full selection range');
        assertEqual(body.children.length, 0, 'never appends to inert document.body');
        assertEqual(topDialog.children.length, 0, 'cleans up textarea from dialog');
        assertEqual(
            events.join(','),
            'focus:top-dialog,select:top-dialog,exec:top-dialog,remove:top-dialog,restore-focus:true',
            'executes inside top-dialog and restores focus'
        );
    });

    await test('prefers activeElement dialog over document order', async () => {
        const firstDialog = makeContainer('first-dialog');
        const secondDialog = makeContainer('second-dialog');
        const { events } = installDomMock({
            openDialogs: [firstDialog, secondDialog],
            activeDialog: firstDialog,
            secureContext: false,
        });

        const ok = await copyToClipboard('nested');
        assertEqual(ok, true, 'copy succeeds');
        assertEqual(events[0], 'focus:first-dialog', 'targets activeElement dialog');
    });

    await test('falls back to document.body when no modal dialog is open', async () => {
        const { events } = installDomMock({
            openDialogs: [],
            secureContext: false,
        });

        const ok = await copyToClipboard('plain');
        assertEqual(ok, true, 'copy succeeds');
        assertEqual(events[0], 'focus:body', 'targets body when no dialog is open');
    });

    await test('cleans up textarea and restores focus even when execCommand throws', async () => {
        const dialog = makeContainer('error-dialog');
        const { events } = installDomMock({
            openDialogs: [dialog],
            execThrows: true,
            secureContext: false,
        });

        const ok = await copyToClipboard('boom');
        assertEqual(ok, false, 'returns false on exception');
        assertEqual(dialog.children.length, 0, 'removes textarea on exception');
        assertEqual(events.includes('restore-focus:true'), true, 'restores focus on exception');
    });

    console.log(`Passed: ${passed}, Failed: ${failed}`);
    if (failed > 0) {
        throw new Error(`Clipboard tests failed: ${failed}`);
    }
}

run();
