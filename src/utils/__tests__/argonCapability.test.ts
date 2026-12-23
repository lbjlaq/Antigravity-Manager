/**
 * Standalone verification for Argon eligibility across Ultra, Pro, and Free tiers.
 * Run: npx tsx src/utils/__tests__/argonCapability.test.ts
 */
import { getAccountTier, getTierLabel, hasAccountArgonCapability, checkArgonEligibility, type QuotaData } from '../../types/account';
import { getGroupQuotaSummaries, getModelQuotaDisplay, isSupportedDisplayModel, formatFlagshipBadgeLabel } from '../quotaDisplay';
import { inferModelGroup } from '../../config/modelConfig';
import { extractGemini4Codename } from '../modelCategory';

let passed = 0;
let failed = 0;

function test(description: string, fn: () => void): void {
    try {
        fn();
        passed++;
    } catch (err) {
        failed++;
        console.error(`  FAIL: ${description}  — ${(err as Error).message}`);
    }
}

function assertEqual<T>(actual: T, expected: T, msg?: string): void {
    if (actual !== expected) {
        throw new Error(`${msg ? msg + ': ' : ''}expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

// 1. Ultra Tier Tests: Without dedicated Argon quota group
test('Ultra tier without dedicated argon group has Argon capability', () => {
    const ultraAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'ULTRA',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 0.93, reset_time: '2026-10-27T08:00:00Z' },
                        { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.84, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                },
                {
                    display_name: 'Claude and GPT models',
                    buckets: [
                        { bucket_id: 'claude-5h', window: '5h', remaining_fraction: 1.0, reset_time: '2026-10-27T08:00:00Z' },
                        { bucket_id: 'claude-weekly', window: 'weekly', remaining_fraction: 0.01, reset_time: '2026-10-30T00:00:00Z' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-4-argon', percentage: 84, reset_time: '2026-10-31T12:00:00Z' },
                { name: 'gemini-4-argon-high', percentage: 84, reset_time: '2026-10-31T12:00:00Z' },
            ]
        } as QuotaData
    };

    assertEqual(hasAccountArgonCapability(ultraAccount), true, 'Ultra hasAccountArgonCapability');
    assertEqual(checkArgonEligibility(ultraAccount.quota.quota_groups, ultraAccount.quota.models, 'ultra'), true, 'Ultra checkArgonEligibility');
    const summaries = getGroupQuotaSummaries(ultraAccount.quota.quota_groups, ultraAccount.quota.models, 'ultra');
    assertEqual(summaries.length, 2, 'Ultra on 2-group shared pool renders only 2 quota groups');
    assertEqual(Boolean(summaries.find(s => s.key === 'argon')), false, 'No synthetic 3rd argon card when upstream shares Gemini Models');
    const geminiSummary = summaries.find(s => s.key === 'gemini');
    assertEqual(geminiSummary?.weekly?.percentage, 84, 'Shared Gemini group reports 84% weekly');
    assertEqual(Boolean(geminiSummary?.supportedModels?.includes('gemini-4-argon')), true, 'Shared Gemini group includes flagship models');
});

// 2. Pro Tier Tests: With dedicated Argon quota group
test('Pro tier with dedicated Argon quota group has Argon capability', () => {
    const proAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'PRO',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 1.0, reset_time: '2026-10-27T08:00:00Z' },
                        { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.96, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                },
                {
                    display_name: 'Gemini 4 Argon',
                    buckets: [
                        { bucket_id: 'gemini-argon-wtu-weekly', window: 'weekly', remaining_fraction: 1.0, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-4-argon', percentage: 100, reset_time: '2026-10-31T12:00:00Z' },
            ]
        } as QuotaData
    };

    assertEqual(hasAccountArgonCapability(proAccount), true, 'Pro hasAccountArgonCapability');
    assertEqual(checkArgonEligibility(proAccount.quota.quota_groups, proAccount.quota.models, 'pro'), true, 'Pro checkArgonEligibility');
    const summaries = getGroupQuotaSummaries(proAccount.quota.quota_groups, proAccount.quota.models, 'pro');
    const argonSummary = summaries.find(s => s.key === 'argon');
    assertEqual(Boolean(argonSummary), true, 'Argon summary present for Pro');
    assertEqual(argonSummary?.weekly?.percentage, 100, 'Argon uses its own weekly bucket');
});

// 3. Free Tier Tests: Without Argon quota group
test('Free tier without Argon group strictly does NOT have Argon capability', () => {
    const freeAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'FREE',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 1.0, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                },
                {
                    display_name: 'Claude and GPT models',
                    buckets: [
                        { bucket_id: 'claude-weekly', window: 'weekly', remaining_fraction: 1.0, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-3.8-flash', percentage: 100, reset_time: '2026-10-31T12:00:00Z' }
            ]
        } as QuotaData
    };

    assertEqual(hasAccountArgonCapability(freeAccount), false, 'Free hasAccountArgonCapability');
    assertEqual(checkArgonEligibility(freeAccount.quota.quota_groups, freeAccount.quota.models, 'free'), false, 'Free checkArgonEligibility');
    const summaries = getGroupQuotaSummaries(freeAccount.quota.quota_groups, freeAccount.quota.models, 'free');
    const argonSummary = summaries.find(s => s.key === 'argon');
    assertEqual(Boolean(argonSummary), false, 'Argon summary must be absent for Free');
});

// 4. getModelQuotaDisplay tests
test('getModelQuotaDisplay correctly preserves Ultra Argon percentage and zeros out unauthorized', () => {
    const ultraModel = { name: 'gemini-4-argon', percentage: 84, reset_time: '2026-10-31T12:00:00Z' };
    const groups = [{ display_name: 'Gemini Models', buckets: [{ bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.84, reset_time: '2026-10-31T12:00:00Z' }] }];
    const display = getModelQuotaDisplay(ultraModel.name, ultraModel, groups);
    assertEqual(display.percentage, 84, 'Ultra Argon percentage preserved from model');

    // Free account without Argon percentage
    const displayZero = getModelQuotaDisplay('gemini-4-argon', undefined, groups);
    assertEqual(displayZero.percentage, 0, 'Unauthorized Argon percentage is 0');
});

// 5. Orchestrator (Neon / Carbon / Argon) & internal worker isolation tests
test('gemini-pro-orchestrator variants map to exact codenames and Gemini 4, while gemini-flash-worker-agy is excluded', () => {
    assertEqual(extractGemini4Codename('gemini-pro-orchestrator-neon'), 'neon', 'Orchestrator Neon maps to neon codename');
    assertEqual(extractGemini4Codename('gemini-pro-orchestrator'), 'carbon', 'Orchestrator Carbon maps to carbon codename');
    assertEqual(extractGemini4Codename('gemini-pro-orchestrator-argon'), 'argon', 'Orchestrator Argon maps to argon codename');
    assertEqual(extractGemini4Codename('gemini-pro-orchestrator-g1-pro'), 'argon', 'Legacy Orchestrator Argon maps to argon codename');
    assertEqual(extractGemini4Codename('gemini-4-hydrogen-tiered-xhigh'), 'hydrogen', 'Hydrogen tiered-xhigh strips cleanly');
    assertEqual(extractGemini4Codename('gemini-4-hydrogen-sonar'), 'hydrogen', 'Hydrogen sonar strips cleanly');
    assertEqual(inferModelGroup('gemini-pro-orchestrator-neon'), 'Gemini 4', 'Orchestrator Neon belongs to Gemini 4 group');
    assertEqual(inferModelGroup('gemini-pro-orchestrator'), 'Gemini 4', 'Orchestrator Carbon belongs to Gemini 4 group');
    assertEqual(inferModelGroup('gemini-pro-orchestrator-g1-pro'), 'Gemini 4', 'Orchestrator belongs to Gemini 4 group');
    assertEqual(isSupportedDisplayModel('gemini-pro-orchestrator-g1-pro'), true, 'Orchestrator is supported display model');
    assertEqual(isSupportedDisplayModel('gemini-flash-worker-agy'), false, 'Internal worker is excluded from display');

    const proAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'PRO',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 0.9, reset_time: '2026-10-27T08:00:00Z' },
                    ]
                },
                {
                    display_name: 'Gemini 4 Neon',
                    buckets: [
                        { bucket_id: 'gemini-neon-wtu-weekly', window: 'weekly', remaining_fraction: 0.77, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-pro-orchestrator-g1-pro', percentage: 77, reset_time: '2026-10-31T12:00:00Z' },
            ]
        } as QuotaData
    };

    assertEqual(hasAccountArgonCapability(proAccount), true, 'Pro with orchestrator has Neon/Argon capability');
    const orchDisplay = getModelQuotaDisplay('gemini-pro-orchestrator-g1-pro', proAccount.quota.models[0], proAccount.quota.quota_groups);
    assertEqual(orchDisplay.percentage, 77, 'Orchestrator displays Neon quota');
});

// 6. Dynamic Gemini 4+ Codename Extraction & Role Token Filter tests
test('extractGemini4Codename correctly extracts future and current codenames, filtering out generic role tokens', () => {
    // Current & future codenames
    assertEqual(extractGemini4Codename('gemini-4-neon'), 'neon', 'Neon extracted');
    assertEqual(extractGemini4Codename('gemini-4-neon-xhigh'), 'neon', 'Neon xhigh stripped');
    assertEqual(extractGemini4Codename('gemini-4-carbon'), 'carbon', 'Carbon extracted');
    assertEqual(extractGemini4Codename('gemini-4-hydrogen-high'), 'hydrogen', 'Hydrogen high stripped');
    assertEqual(extractGemini4Codename('gemini-4-argon'), 'argon', 'Argon extracted');
    assertEqual(extractGemini4Codename('gemini-4.5-oxygen'), 'oxygen', 'Minor version oxygen extracted');

    // Generic role tokens must return null
    assertEqual(extractGemini4Codename('gemini-4-pro'), null, 'Generic role pro filtered');
    assertEqual(extractGemini4Codename('gemini-4-flash'), null, 'Generic role flash filtered');
    assertEqual(extractGemini4Codename('gemini-4-wtu'), null, 'Generic role wtu filtered');
    assertEqual(extractGemini4Codename('gemini-4-weekly'), null, 'Generic role weekly filtered');
    assertEqual(extractGemini4Codename('gemini-4-quota'), null, 'Generic role quota filtered');

    // Disabled models must return null
    assertEqual(extractGemini4Codename('gemini-4-neon-disabled'), null, 'Disabled model filtered');
    assertEqual(extractGemini4Codename('gemini-4-neon_disabled'), null, 'Underscore disabled filtered');
});

// 7. Dynamic Quota Summary Label Resolution (Neon replaces Argon as primary)
test('getGroupQuotaSummaries generates dynamic Gemini 4 Neon label for Neon models', () => {
    const proNeonAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'PRO',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 1.0, reset_time: '2026-10-27T08:00:00Z' },
                        { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.95, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                },
                {
                    display_name: 'Gemini 4 Neon',
                    buckets: [
                        { bucket_id: 'gemini-neon-wtu-weekly', window: 'weekly', remaining_fraction: 0.88, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-4-neon', percentage: 88, reset_time: '2026-10-31T12:00:00Z' },
                { name: 'gemini-4-neon-high', percentage: 88, reset_time: '2026-10-31T12:00:00Z' },
            ]
        } as QuotaData
    };

    const summaries = getGroupQuotaSummaries(proNeonAccount.quota.quota_groups, proNeonAccount.quota.models, 'pro');
    const neonSummary = summaries.find(s => s.key === 'argon');
    assertEqual(Boolean(neonSummary), true, 'Flagship summary present');
    assertEqual(neonSummary?.dynamicLabel, 'Gemini 4 Neon', 'Dynamic label correctly set to Gemini 4 Neon');
    assertEqual(neonSummary?.weekly?.percentage, 88, 'Weekly percentage matches Neon group');
});

// 8. Pro Tier Tests: With Carbon/Neon models sharing general Gemini pool (2 groups only)
test('Pro tier with Carbon/Neon models sharing Gemini pool keeps capability without duplicating a 3rd quota card', () => {
    const proCarbonAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'PRO',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 0.97, reset_time: '2026-10-27T08:00:00Z' },
                        { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.91, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                },
                {
                    display_name: 'Claude and GPT models',
                    buckets: [
                        { bucket_id: 'claude-weekly', window: 'weekly', remaining_fraction: 1.0, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-4-hydrogen-medium', percentage: 91, reset_time: '2026-10-31T12:00:00Z' },
                { name: 'gemini-4-carbon', percentage: 91, reset_time: '2026-10-31T12:00:00Z' },
                { name: 'gemini-4-carbon-high', percentage: 91, reset_time: '2026-10-31T12:00:00Z' },
                { name: 'gemini-4-neon-high', percentage: 91, reset_time: '2026-10-31T12:00:00Z' },
            ]
        } as QuotaData
    };

    assertEqual(hasAccountArgonCapability(proCarbonAccount), true, 'Pro with Carbon hasAccountArgonCapability');
    assertEqual(checkArgonEligibility(proCarbonAccount.quota.quota_groups, proCarbonAccount.quota.models, 'pro'), true, 'Pro with Carbon checkArgonEligibility');
    const summaries = getGroupQuotaSummaries(proCarbonAccount.quota.quota_groups, proCarbonAccount.quota.models, 'pro');
    assertEqual(summaries.length, 2, 'Shared 2-group Pro account renders only 2 quota groups');
    assertEqual(Boolean(summaries.find(s => s.key === 'argon')), false, 'No duplicated 3rd card when no dedicated flagship group exists');
    const geminiSummary = summaries.find(s => s.key === 'gemini');
    assertEqual(geminiSummary?.weekly?.percentage, 91, 'Shared Gemini pool reports 91% weekly');
    assertEqual(Boolean(geminiSummary?.supportedModels?.includes('gemini-4-carbon-high')), true, 'Gemini supportedModels includes shared Carbon');
    assertEqual(Boolean(geminiSummary?.supportedModels?.includes('gemini-4-neon-high')), true, 'Gemini supportedModels includes shared Neon');
    assertEqual(
        formatFlagshipBadgeLabel(geminiSummary?.supportedModels || [], 'pro'),
        'Neon / Carbon',
        'Flagship badge ignores Hydrogen and shows Neon / Carbon'
    );
});

// 9. Pro Tier Tests: With dedicated Carbon quota group
test('Pro tier with dedicated Carbon quota group uses Carbon bucket', () => {
    const proDedicatedCarbonAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'PRO',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 1.0, reset_time: '2026-10-27T08:00:00Z' },
                        { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.95, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                },
                {
                    display_name: 'Gemini 4 Carbon',
                    buckets: [
                        { bucket_id: 'gemini-carbon-wtu-weekly', window: 'weekly', remaining_fraction: 0.75, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-4-carbon', percentage: 75, reset_time: '2026-10-31T12:00:00Z' },
            ]
        } as QuotaData
    };

    assertEqual(hasAccountArgonCapability(proDedicatedCarbonAccount), true, 'Pro with dedicated Carbon has capability');
    const summaries = getGroupQuotaSummaries(proDedicatedCarbonAccount.quota.quota_groups, proDedicatedCarbonAccount.quota.models, 'pro');
    const carbonSummary = summaries.find(s => s.key === 'argon');
    assertEqual(Boolean(carbonSummary), true, 'Flagship summary present');
    assertEqual(carbonSummary?.dynamicLabel, 'Gemini 4 Carbon', 'Dynamic label is Gemini 4 Carbon');
    assertEqual(carbonSummary?.weekly?.percentage, 75, 'Carbon weekly percentage uses dedicated bucket');
});

// 10. Stale Gemini 4 Argon (0%) must NOT shadow active Gemini 4 Neon / Carbon (Fixes #4048)
test('Stale Gemini 4 Argon 0% group does not shadow active Neon/Carbon models on shared Gemini pool', () => {
    const proAccountWithZombieArgon = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'PRO',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 0.92, reset_time: '2026-10-27T08:00:00Z' },
                        { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.86, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                },
                {
                    display_name: 'Gemini 4 Argon',
                    buckets: [
                        { bucket_id: 'gemini-argon-wtu-weekly', window: 'weekly', remaining_fraction: 0.0, reset_time: '2026-10-31T12:00:00Z' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-4-neon', percentage: 86, reset_time: '2026-10-31T12:00:00Z' },
                { name: 'gemini-4-carbon', percentage: 86, reset_time: '2026-10-31T12:00:00Z' },
            ]
        } as QuotaData
    };

    const summaries = getGroupQuotaSummaries(
        proAccountWithZombieArgon.quota.quota_groups,
        proAccountWithZombieArgon.quota.models,
        'pro'
    );
    assertEqual(summaries.length, 2, 'Zombie Argon 0% group does not produce a 3rd card');
    assertEqual(Boolean(summaries.find(s => s.key === 'argon')), false, 'No 3rd card when only stale zombie Argon group exists');
    const geminiSummary = summaries.find(s => s.key === 'gemini');
    assertEqual(geminiSummary?.weekly?.percentage, 86, 'Active Neon/Carbon uses shared Gemini pool, not zombie Argon 0%');
    assertEqual(
        formatFlagshipBadgeLabel(geminiSummary?.supportedModels || [], 'pro'),
        'Neon / Carbon',
        'Flagship badge reflects active Neon / Carbon models'
    );

    const neonDisplay = getModelQuotaDisplay(
        'gemini-4-neon',
        proAccountWithZombieArgon.quota.models[0],
        proAccountWithZombieArgon.quota.quota_groups
    );
    assertEqual(neonDisplay.percentage, 86, 'gemini-4-neon not zeroed by zombie Argon group');
});

test('Google AI Plus (g1-plus-tier) resolves to plus, exposes 5h+weekly buckets, and is not flagship', () => {
    const plusAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'FREE',
            raw_tier: 'g1-plus-tier',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.99, reset_time: '2026-12-08T12:00:00Z' },
                        { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 1.0, reset_time: '2026-12-01T19:00:00Z' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-4-hydrogen-high', percentage: 100, reset_time: '2026-12-01T19:00:00Z' }
            ]
        } as QuotaData
    };

    const tier = getAccountTier(plusAccount);
    assertEqual(tier, 'plus', 'g1-plus-tier raw_tier upgrades legacy FREE cache to plus');
    assertEqual(getTierLabel(tier), 'PLUS', 'PLUS label');
    assertEqual(hasAccountArgonCapability(plusAccount), false, 'Plus does not grant flagship capability');
    const summaries = getGroupQuotaSummaries(plusAccount.quota.quota_groups, plusAccount.quota.models, tier);
    const geminiSummary = summaries.find(s => s.key === 'gemini');
    assertEqual(geminiSummary?.fiveHour?.percentage, 100, 'Plus retains 5h quota bucket');
    assertEqual(geminiSummary?.weekly?.percentage, 99, 'Plus retains weekly quota bucket');
});

// 11. OAuth client key must not override authoritative subscription tier (#4226)
test('antigravity_gcp OAuth client follows authoritative quota tier and genuine Enterprise tiers resolve cleanly', () => {
    const gcpFree = {
        quota: {
            models: [],
            last_updated: Date.now(),
            subscription_tier: 'FREE',
            raw_tier: 'free-tier',
        } as QuotaData,
        token: { oauth_client_key: 'antigravity_gcp' },
    };
    assertEqual(getAccountTier(gcpFree), 'free', 'FREE quota with antigravity_gcp stays free');
    assertEqual(hasAccountArgonCapability(gcpFree), false, 'FREE quota with antigravity_gcp has no flagship capability');

    const gcpPro = {
        quota: { models: [], last_updated: Date.now(), subscription_tier: 'PRO', raw_tier: 'g1-pro-tier' } as QuotaData,
        token: { oauth_client_key: 'antigravity_gcp' },
    };
    assertEqual(getAccountTier(gcpPro), 'pro', 'PRO quota with antigravity_gcp stays pro');

    const gcpPlus = {
        quota: { models: [], last_updated: Date.now(), subscription_tier: 'FREE', raw_tier: 'g1-plus-tier' } as QuotaData,
        token: { oauth_client_key: 'vertex-client' },
    };
    assertEqual(getAccountTier(gcpPlus), 'plus', 'PLUS raw_tier with vertex client resolves to plus');

    for (const tierStr of ['ENTERPRISE', 'GCP_ENTERPRISE_TIER', 'GCP_GE_PAYGO_TIER', 'business', 'vertex']) {
        assertEqual(
            getAccountTier({ quota: { models: [], last_updated: Date.now(), subscription_tier: tierStr } as QuotaData }),
            'enterprise',
            `${tierStr} subscription_tier resolves to enterprise`
        );
    }

    assertEqual(
        getAccountTier({ quota: { models: [], last_updated: Date.now(), raw_tier: 'standard-tier' } as QuotaData }),
        'enterprise',
        'standard-tier raw_tier resolves to enterprise'
    );
});

// 12. Enterprise / Workspace Team Standard accounts with real 5H/Weekly quota buckets vs pooled Enterprise without buckets
test('Enterprise/Workspace Team accounts preserve real 5H/Weekly quota buckets while pooled Enterprise without buckets stays 100%', () => {
    const teamStandardAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'TEAMS STANDARD',
            raw_tier: 'ws-gemini-teams-standard-tier',
            quota_groups: [
                {
                    display_name: 'Gemini Models',
                    buckets: [
                        { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.646, reset_time: '2026-12-29T02:07:37Z' },
                        { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 0.683, reset_time: '2026-12-22T12:44:57Z' },
                    ]
                },
                {
                    display_name: 'Third-Party Models',
                    description: 'Not included in base quota.',
                    buckets: []
                }
            ],
            models: [
                { name: 'gemini-4-neon-high', percentage: 65, reset_time: '2026-12-29T02:07:37Z' },
                { name: 'gemini-4-carbon-medium', percentage: 65, reset_time: '2026-12-29T02:07:37Z' },
            ]
        } as QuotaData
    };

    const teamTier = getAccountTier(teamStandardAccount);
    assertEqual(teamTier, 'enterprise', 'Workspace Team Standard resolves to enterprise tier');
    const teamSummaries = getGroupQuotaSummaries(
        teamStandardAccount.quota.quota_groups,
        teamStandardAccount.quota.models,
        teamTier
    );
    const teamGemini = teamSummaries.find(s => s.key === 'gemini');
    const teamClaude = teamSummaries.find(s => s.key === 'claude');
    assertEqual(teamGemini?.fiveHour?.percentage, 68, 'Team Standard preserves real 5H percentage');
    assertEqual(teamGemini?.fiveHour?.resetTime, '2026-12-22T12:44:57Z', 'Team Standard preserves real 5H reset time');
    assertEqual(teamGemini?.weekly?.percentage, 65, 'Team Standard preserves real weekly percentage');
    assertEqual(teamGemini?.weekly?.resetTime, '2026-12-29T02:07:37Z', 'Team Standard preserves real weekly reset time');
    assertEqual(teamClaude?.fiveHour, undefined, 'Team Standard without 3P models leaves Claude 5H undefined');
    assertEqual(teamClaude?.weekly, undefined, 'Team Standard without 3P models leaves Claude weekly undefined');

    // Weekly exhaustion must still zero out 5H percentage on Team Standard
    const exhaustedTeamSummaries = getGroupQuotaSummaries(
        [
            {
                display_name: 'Gemini Models',
                buckets: [
                    { bucket_id: 'gemini-weekly', window: 'weekly', remaining_fraction: 0.01, reset_time: '2026-12-29T02:07:37Z' },
                    { bucket_id: 'gemini-5h', window: '5h', remaining_fraction: 0.5, reset_time: '2026-12-22T12:44:57Z' },
                ]
            }
        ],
        teamStandardAccount.quota.models,
        'enterprise'
    );
    const exhaustedGemini = exhaustedTeamSummaries.find(s => s.key === 'gemini');
    assertEqual(exhaustedGemini?.isWeeklyExhausted, true, 'Exhausted Team Standard marks weekly exhausted');
    assertEqual(exhaustedGemini?.fiveHour?.percentage, 0, 'Exhausted Team Standard zeros 5H percentage');
    assertEqual(exhaustedGemini?.fiveHour?.resetTime, '2026-12-29T02:07:37Z', 'Exhausted Team Standard shows weekly reset time');

    // Traditional Vertex AI Enterprise account with no numeric buckets still defaults to 100% / undefined resetTime
    const pooledEnterpriseSummaries = getGroupQuotaSummaries(
        [{ display_name: 'Gemini Models', buckets: [] }],
        [{ name: 'gemini-4-neon-high', percentage: 100, reset_time: '' }],
        'enterprise'
    );
    const pooledGemini = pooledEnterpriseSummaries.find(s => s.key === 'gemini');
    assertEqual(pooledGemini?.fiveHour?.percentage, 100, 'Pooled Enterprise without buckets keeps 100% 5H fallback');
    assertEqual(pooledGemini?.fiveHour?.resetTime, undefined, 'Pooled Enterprise without buckets keeps undefined 5H resetTime');
    assertEqual(pooledGemini?.weekly?.percentage, 100, 'Pooled Enterprise without buckets keeps 100% weekly fallback');
    assertEqual(pooledGemini?.weekly?.resetTime, undefined, 'Pooled Enterprise without buckets keeps undefined weekly resetTime');
});

// 13. Aggregate "All Models" summary payloads must not be misclassified as dedicated Gemini 4 groups
test('Aggregate All Models group with mixed model buckets does not create a fake dedicated flagship card', () => {
    const untrackedAccount = {
        quota: {
            last_updated: Date.now(),
            subscription_tier: 'FREE',
            quota_groups: [
                {
                    display_name: 'All Models',
                    buckets: [
                        { bucket_id: 'gemini-4-carbon-medium', window: '', remaining_fraction: 1, reset_time: '' },
                        { bucket_id: 'gemini-4-neon-high', window: '', remaining_fraction: 1, reset_time: '' },
                        { bucket_id: 'gemini-4-argon-high', window: '', remaining_fraction: 1, reset_time: '' },
                        { bucket_id: 'claude-opus-5-5-max', window: '', remaining_fraction: 1, reset_time: '' },
                    ]
                }
            ],
            models: [
                { name: 'gemini-4-carbon-medium', percentage: 100, reset_time: '' },
                { name: 'gemini-4-neon-high', percentage: 100, reset_time: '' },
                { name: 'gemini-4-argon-high', percentage: 100, reset_time: '' },
                { name: 'claude-opus-5-5-max', percentage: 100, reset_time: '' },
            ]
        } as QuotaData
    };

    const summaries = getGroupQuotaSummaries(
        untrackedAccount.quota.quota_groups,
        untrackedAccount.quota.models,
        'free'
    );
    assertEqual(Boolean(summaries.find(s => s.key === 'argon')), false, 'All Models aggregate group does not spawn a fake flagship card');
    assertEqual(summaries.length, 2, 'Only standard Gemini and Claude group slots are emitted');
});

console.log(`Passed: ${passed}, Failed: ${failed}`);
if (failed > 0) {
    throw new Error(`Argon capability tests failed: ${failed}`);
}
