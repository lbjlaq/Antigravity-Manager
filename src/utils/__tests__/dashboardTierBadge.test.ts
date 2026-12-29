import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createInstance } from 'i18next';
import { I18nextProvider } from 'react-i18next';
import CurrentAccount from '../../components/dashboard/CurrentAccount';
import type { Account } from '../../types/account';
import zh from '../../locales/zh.json';

function check(result: boolean, name: string) {
    if (!result) throw new Error(name);
}

const i18n = createInstance();
void i18n.init({ initAsync: false, lng: 'zh', resources: { zh: { translation: zh } } });

function renderCard(subscription_tier: string, raw_tier: string) {
    const account = {
        id: 'a',
        email: 'user@example.com',
        token: {},
        quota: { subscription_tier, raw_tier, models: [], last_updated: 1, is_forbidden: false },
    } as unknown as Account;
    return renderToStaticMarkup(
        createElement(I18nextProvider, { i18n }, createElement(CurrentAccount, { account, accounts: [account] }))
    );
}

const LABELS = ['ULTRA', 'ENTERPRISE', 'PRO', 'PLUS', 'FREE', 'TEAMS STANDARD'];
const cases: Array<[string, string, string]> = [
    ['ENTERPRISE', 'gcp-ge-plus-tier', 'ENTERPRISE'],
    ['CUSTOM', 'ws-gemini-teams-standard-tier', 'TEAMS STANDARD'],
    ['ULTRA', 'g1-ultra-tier', 'ULTRA'],
    ['PRO', 'g1-pro-tier', 'PRO'],
    ['PLUS', 'g1-plus-tier', 'PLUS'],
    ['FREE', 'free-tier', 'FREE'],
];

for (const [subscriptionTier, rawTier, expected] of cases) {
    const html = renderCard(subscriptionTier, rawTier);
    const shown = LABELS.filter(label => html.includes(`>${label}<`) || html.includes(`</svg>${label}<`));
    check(shown.length === 1 && shown[0] === expected, `${rawTier}: expected ${expected}, got ${shown.join(',') || 'none'}`);
}

console.log('dashboardTierBadge tests passed');
