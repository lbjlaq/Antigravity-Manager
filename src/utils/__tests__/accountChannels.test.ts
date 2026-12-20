import { accountChannels, authorizationKey, usesUnified, warnOnLegacySwitch } from '../accountChannels';
import { getAccountTier, type Account } from '../../types/account';
import { hasSharedQuota, workspaceLabel } from '../../components/accounts/TeamQuota';
import { ChannelBadge } from '../../components/accounts/ChannelBadge';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createInstance } from 'i18next';
import { I18nextProvider } from 'react-i18next';
import zh from '../../locales/zh.json';
import en from '../../locales/en.json';

function check(result: boolean, name: string) {
    if (!result) throw new Error(name);
}
const legacy = { id: 'a', token: { oauth_client_key: 'antigravity' } } as Account;
const dual = { ...legacy, token: { ...legacy.token, channel_tokens: { antigravity_unified: {} } } };
check(accountChannels(legacy).needsUpgrade, 'legacy');
check(!accountChannels(dual).needsUpgrade, 'dual');
check(!accountChannels({ oauth_channels: ['antigravity_gcp'] } as Account).needsUpgrade, 'admin');
check(authorizationKey(legacy) !== authorizationKey(dual), 'same-account authorization');
check(!usesUnified('2.39.99') && usesUnified('2.40.0') && usesUnified('3.0.0') && !usesUnified(null), 'cutoff');
const team = { raw_tier: 'ws-gemini-teams-standard-tier', models: [], last_updated: 1, is_forbidden: false };
check(workspaceLabel(team) === 'TEAMS STANDARD', 'workspace label');
for (const raw of ['ws-gemini-teams-standard-tier', 'ws-teams-premium-tier', 'ws-custom-ultra-tier', 'ws-ultra-tier']) {
    check(getAccountTier({ quota: { ...team, raw_tier: raw, subscription_tier: 'CUSTOM' } }) === 'enterprise', `workspace class: ${raw}`);
}
check(getAccountTier({ quota: { ...team, raw_tier: 'g1-pro-tier', subscription_tier: 'PRO' } }) === 'pro', 'personal pro unchanged');
check(getAccountTier({ quota: { ...team, raw_tier: 'free-tier', subscription_tier: 'FREE' } }) === 'free', 'personal free unchanged');
check(!hasSharedQuota(team), 'unavailable summary');
check(hasSharedQuota({ ...team, quota_groups: [{ display_name: 'Team', description: 'Shared', buckets: [] }] }), 'shared quota');
check(!hasSharedQuota({ ...team, quota_groups: [{ display_name: 'Team', buckets: [
    { bucket_id: 'a', window: '5h', remaining_fraction: 0, reset_time: '' }
] }] }), 'numeric zero preserved');

check(warnOnLegacySwitch(legacy, 'classic', '2.42.0'), 'warn on legacy classic');
check(!warnOnLegacySwitch(legacy, 'classic', '2.39.0'), 'do not warn on old host');
check(!warnOnLegacySwitch(legacy, 'agy', '2.42.0'), 'do not warn on CLI');
check(!warnOnLegacySwitch(dual, 'classic', '2.42.0'), 'no duplicate authorization warning');
check(!hasSharedQuota({ ...team, quota_groups: [{ display_name: 'Team', buckets: [] }] }), 'no false PAYG');

const badgeI18n = createInstance();
void badgeI18n.init({ initAsync: false, lng: 'zh', resources: { zh: { translation: zh }, en: { translation: en } } });
function renderBadge(account: Account) {
    return renderToStaticMarkup(createElement(I18nextProvider, { i18n: badgeI18n }, createElement(ChannelBadge, { account })));
}
const personalBadge = renderBadge(legacy);
check(personalBadge.startsWith('<button') && personalBadge.includes('lucide-arrow-up'), 'personal upgrade icon remains a button');
check(personalBadge.includes('aria-label="个人通道') && personalBadge.includes('focus-visible:outline'), 'personal upgrade accessible name and focus');
check(!personalBadge.includes('旧版个人') && !personalBadge.includes('GCP'), 'personal compact label');
for (const key of ['antigravity_unified', 'antigravity_gcp']) {
    const enterpriseBadge = renderBadge({ ...legacy, token: { ...legacy.token, oauth_client_key: key } });
    check(enterpriseBadge.includes('>企</span>') && enterpriseBadge.includes('bg-sky-100'), `enterprise compact badge: ${key}`);
    check(!enterpriseBadge.includes('GCP') && !enterpriseBadge.includes('Unified'), `enterprise hides technical names: ${key}`);
    const dualBadge = renderBadge({ ...legacy, token: { ...legacy.token, channel_tokens: { [key]: {} } } });
    check(dualBadge.includes('>双通道</span>') && dualBadge.includes('bg-emerald-100'), `dual compact badge: ${key}`);
    check(!dualBadge.includes('GCP') && !dualBadge.includes('Unified'), `dual hides technical names: ${key}`);
}
check(renderBadge({ oauth_channels: ['antigravity_gcp'] } as Account).includes('>企</span>'), 'admin channel name-only badge');
check(renderBadge({ oauth_channels: ['other'] } as Account) === '', 'unrelated channel stays hidden');
check(renderBadge({} as Account).includes('通道未标记'), 'missing channel stays unknown');
void badgeI18n.changeLanguage('en');
check(renderBadge(dual).includes('>Dual</span>'), 'localized dual badge');
check(renderBadge({ oauth_channels: ['antigravity_gcp'] } as Account).includes('>Ent</span>'), 'localized enterprise badge');
