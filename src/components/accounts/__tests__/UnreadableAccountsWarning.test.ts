/**
 * Unit tests for the unreadable accounts warning on the Accounts page.
 * Run: npx tsx src/components/accounts/__tests__/UnreadableAccountsWarning.test.ts
 */
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createInstance } from 'i18next';
import { I18nextProvider } from 'react-i18next';
import en from '../../../locales/en.json';
import UnreadableAccountsWarning from '../UnreadableAccountsWarning';

let passed = 0;
let failed = 0;

function test(description: string, fn: () => void): void {
    try {
        fn();
        passed += 1;
        console.log(`  ok  ${description}`);
    } catch (err) {
        failed += 1;
        console.error(`  FAIL  ${description}`);
        console.error(err);
    }
}

function assertTrue(condition: boolean, message: string): void {
    if (!condition) {
        throw new Error(message);
    }
}

const i18n = createInstance();
void i18n.init({ initAsync: false, lng: 'en', resources: { en: { translation: en } } });

function renderWarning(accounts: Array<{ id: string; email: string }>, checkFailed = false): string {
    return renderToStaticMarkup(
        createElement(I18nextProvider, { i18n }, createElement(UnreadableAccountsWarning, { accounts, checkFailed }))
    );
}

const ACCOUNTS = Array.from({ length: 50 }, (_, i) => ({ id: `id-${i}`, email: `user${i}@example.com` }));

test('collapses the account list by default and keeps the recovery hint visible', () => {
    const html = renderWarning(ACCOUNTS);
    const summary = html.match(/<details><summary[^>]*>(.*?)<\/summary>/)?.[1];
    assertTrue(summary !== undefined, 'account list should be inside a closed <details>');
    assertTrue(summary!.includes('50 account(s) could not be read'), 'summary should show the recovery hint');
});

test('scrolls the expanded list inside a bounded height', () => {
    const html = renderWarning(ACCOUNTS);
    const listClass = html.match(/<ul class="([^"]*)"/)?.[1] ?? '';
    assertTrue(/\bmax-h-\d+\b/.test(listClass) && listClass.includes('overflow-y-auto'), `unbounded list: ${listClass}`);
    assertTrue(ACCOUNTS.every(({ id, email }) => html.includes(`${email} (${id})`)), 'every account should be listed');
});

test('shows only the message when the check failed', () => {
    const html = renderWarning([], true);
    assertTrue(html.includes('Could not check for unreadable accounts'), 'failure message missing');
    assertTrue(!html.includes('<details'), 'nothing to expand when the check failed');
});

test('renders nothing when every account is readable', () => {
    assertTrue(renderWarning([]) === '', 'warning should be hidden');
});

console.log(`\n${passed} passed, ${failed} failed`);
if (failed > 0) {
    throw new Error(`${failed} test(s) failed`);
}
