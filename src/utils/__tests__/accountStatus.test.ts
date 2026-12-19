/**
 * Unit tests for account 403 recovery guard and warm-up error formatting.
 * Run: npx tsx src/utils/__tests__/accountStatus.test.ts
 */
import type { Account } from '../../types/account';
import {
    canClearForbiddenLock,
    formatWarmUpErrorDetail,
    isAccountAbnormal,
    isAccountHealthy,
    isAccountRestricted,
    isAccountTosViolation,
    isClearableProxyLockReason,
    isLocationUnsupportedReason,
    isValidationBlockActive,
    shouldOfferFallbackBanAppeal,
    canOfferAicodeReauth,
} from '../accountStatus';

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

function assertEqual<T>(actual: T, expected: T, msg?: string): void {
    if (actual !== expected) {
        throw new Error(
            `${msg ? msg + ': ' : ''}expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`
        );
    }
}

function makeAccount(overrides: Partial<Account> = {}): Account {
    return {
        id: 'acc-1',
        email: 'user@example.com',
        token: {
            access_token: 'tok',
            refresh_token: 'rt',
            expires_in: 3600,
            expiry_timestamp: 2000000000,
            token_type: 'Bearer',
        },
        created_at: 1700000000,
        last_used: 1700000000,
        ...overrides,
    };
}

test('disabled account (invalid_grant) with proxy_disabled does NOT show 403 clear button', () => {
    const acc = makeAccount({
        disabled: true,
        disabled_reason: 'invalid_grant: Refresh failed for all OAuth clients',
        proxy_disabled: true,
        proxy_disabled_reason: 'dead_account_quarantine: disabled/invalid_grant',
    });
    assertEqual(canClearForbiddenLock(acc), false);
});

test('disabled account even with stale quota.is_forbidden does NOT show 403 clear button', () => {
    const acc = makeAccount({
        disabled: true,
        disabled_reason: 'invalid_grant',
        quota: {
            models: [],
            last_updated: 1700000000,
            is_forbidden: true,
            forbidden_reason: '403 Forbidden',
        },
    });
    assertEqual(canClearForbiddenLock(acc), false);
});

test('banned account (TOS_VIOLATION) does NOT show 403 clear button', () => {
    const acc = makeAccount({
        banned: true,
        banned_code: 'TOS_VIOLATION',
        banned_reason: 'This service has been disabled in this account for violation of Terms of Service.',
        proxy_disabled: true,
        proxy_disabled_reason: 'banned: TOS_VIOLATION',
        quota: {
            models: [],
            last_updated: 1700000000,
            is_forbidden: true,
        },
    });
    assertEqual(canClearForbiddenLock(acc), false);
});

test('manually proxy-disabled account without 403/validation lock does NOT show 403 clear button', () => {
    const manual = makeAccount({
        proxy_disabled: true,
        manual_proxy_disabled: true,
        proxy_disabled_reason: '用户手动禁用',
    });
    assertEqual(canClearForbiddenLock(manual), false, 'manual_proxy_disabled');

    const batch = makeAccount({
        proxy_disabled: true,
        proxy_disabled_reason: '批量禁用',
    });
    assertEqual(canClearForbiddenLock(batch), false, 'batch disable');

    const quotaProt = makeAccount({
        proxy_disabled: true,
        proxy_disabled_reason: 'quota_protection',
    });
    assertEqual(canClearForbiddenLock(quotaProt), false, 'quota_protection');

    const restricted = makeAccount({
        proxy_disabled: true,
        proxy_disabled_reason: 'paid_models_restricted',
    });
    assertEqual(canClearForbiddenLock(restricted), false, 'paid_models_restricted');
});

test('403 / validation / model-forbidden / location-locked accounts DO show 403 clear button', () => {
    assertEqual(
        canClearForbiddenLock(
            makeAccount({
                quota: {
                    models: [],
                    last_updated: 1700000000,
                    is_forbidden: true,
                    forbidden_reason: '403 Forbidden',
                },
            })
        ),
        true,
        'quota.is_forbidden'
    );

    assertEqual(
        canClearForbiddenLock(
            makeAccount({
                validation_blocked: true,
                validation_blocked_reason: 'VALIDATION_REQUIRED',
                proxy_disabled: true,
                proxy_disabled_reason: 'validation_required',
            })
        ),
        true,
        'validation_blocked'
    );

    assertEqual(
        canClearForbiddenLock(
            makeAccount({
                forbidden_models: ['claude-sonnet-5-5'],
            })
        ),
        true,
        'forbidden_models'
    );

    assertEqual(
        canClearForbiddenLock(
            makeAccount({
                proxy_disabled: true,
                proxy_disabled_reason: 'Forbidden (403): access denied',
            })
        ),
        true,
        'proxy_disabled with 403 reason'
    );

    assertEqual(
        canClearForbiddenLock(
            makeAccount({
                proxy_disabled: true,
                proxy_disabled_reason: 'UNSUPPORTED_LOCATION: User location not allowed',
            })
        ),
        true,
        'proxy_disabled with location error'
    );
});

test('isLocationUnsupportedReason matches all backend location-unsupported patterns', () => {
    assertEqual(isLocationUnsupportedReason('User location is not supported'), true);
    assertEqual(isLocationUnsupportedReason('Location not supported'), true);
    assertEqual(isLocationUnsupportedReason('location is not supported for API use'), true);
    assertEqual(isLocationUnsupportedReason('User location not allowed'), true);
    assertEqual(isLocationUnsupportedReason('UNSUPPORTED_LOCATION'), true);
    assertEqual(isLocationUnsupportedReason('invalid_grant'), false);
    assertEqual(isLocationUnsupportedReason('TOS_VIOLATION'), false);
});

test('isClearableProxyLockReason excludes banned and manual reasons', () => {
    assertEqual(isClearableProxyLockReason('Forbidden (403): denied'), true);
    assertEqual(isClearableProxyLockReason('validation_required'), true);
    assertEqual(isClearableProxyLockReason('Location not supported'), true);
    assertEqual(isClearableProxyLockReason('banned: TOS_VIOLATION'), false);
    assertEqual(isClearableProxyLockReason('quota_protection'), false);
    assertEqual(isClearableProxyLockReason('批量禁用'), false);
    assertEqual(isClearableProxyLockReason(''), false);
});

test('formatWarmUpErrorDetail surfaces plain, Error, JSON, and truncated messages', () => {
    assertEqual(
        formatWarmUpErrorDetail('Account requires validation (VALIDATION_REQUIRED)'),
        'Account requires validation (VALIDATION_REQUIRED)'
    );
    assertEqual(
        formatWarmUpErrorDetail(new Error('Account is disabled')),
        'Account is disabled'
    );
    assertEqual(
        formatWarmUpErrorDetail('{"error":{"code":403,"message":"Verify your account to continue."}}'),
        'Verify your account to continue.'
    );
    assertEqual(formatWarmUpErrorDetail('   '), '');
    assertEqual(formatWarmUpErrorDetail(null), '');
    const longMsg = 'x'.repeat(220);
    const formatted = formatWarmUpErrorDetail(longMsg, 50);
    assertEqual(formatted.length <= 50, true, 'truncated length <= 50');
    assertEqual(formatted.endsWith('...'), true, 'truncated ends with ...');
});

test('isAccountRestricted matches upstream risk/ban/403 locks and excludes plain disabled/manual proxy_disabled', () => {
    assertEqual(
        isAccountRestricted(makeAccount({ disabled: true, disabled_reason: 'invalid_grant' })),
        false,
        'disabled-only is not restricted'
    );
    assertEqual(
        isAccountRestricted(
            makeAccount({
                proxy_disabled: true,
                manual_proxy_disabled: true,
                proxy_disabled_reason: '用户手动禁用',
            })
        ),
        false,
        'manual proxy_disabled is not restricted'
    );
    assertEqual(
        isAccountRestricted(makeAccount({ banned: true, banned_code: 'TOS_VIOLATION' })),
        true,
        'banned is restricted'
    );
    assertEqual(
        isAccountRestricted(makeAccount({ validation_blocked: true })),
        true,
        'validation_blocked is restricted'
    );
    assertEqual(
        isAccountRestricted(
            makeAccount({
                quota: { models: [], last_updated: 1700000000, is_forbidden: true },
            })
        ),
        true,
        'quota.is_forbidden is restricted'
    );
    assertEqual(
        isAccountRestricted(
            makeAccount({
                proxy_disabled: true,
                proxy_disabled_reason: 'Forbidden (403): denied',
            })
        ),
        true,
        'proxy_disabled 403 is restricted'
    );
    assertEqual(
        isAccountRestricted(
            makeAccount({
                proxy_disabled: true,
                proxy_disabled_reason: 'upstream returned 403 Forbidden',
            })
        ),
        true,
        'proxy_disabled 403 forbidden substring is restricted'
    );
    assertEqual(
        isAccountRestricted(
            makeAccount({
                proxy_disabled: true,
                proxy_disabled_reason: 'banned: TOS_VIOLATION',
            })
        ),
        true,
        'proxy_disabled banned: is restricted'
    );
});

test('isAccountAbnormal includes disabled accounts while excluding plain manual proxy_disabled', () => {
    const disabledOnly = makeAccount({
        disabled: true,
        disabled_reason: 'invalid_grant: Refresh failed for all OAuth clients',
    });
    assertEqual(isAccountAbnormal(disabledOnly), true, 'disabled-only is abnormal');
    assertEqual(isAccountHealthy(disabledOnly), false, 'disabled-only is not healthy');

    const manualProxyDisabled = makeAccount({
        proxy_disabled: true,
        manual_proxy_disabled: true,
        proxy_disabled_reason: '用户手动禁用',
    });
    assertEqual(isAccountAbnormal(manualProxyDisabled), false, 'manual proxy_disabled is not abnormal');
    assertEqual(isAccountHealthy(manualProxyDisabled), true, 'manual proxy_disabled remains healthy');

    const quotaProt = makeAccount({
        proxy_disabled: true,
        proxy_disabled_reason: 'quota_protection',
    });
    assertEqual(isAccountAbnormal(quotaProt), false, 'quota_protection is not abnormal');
    assertEqual(isAccountHealthy(quotaProt), true, 'quota_protection remains healthy');

    const restricted = makeAccount({
        validation_blocked: true,
    });
    assertEqual(isAccountAbnormal(restricted), true, 'validation_blocked is abnormal');
    assertEqual(isAccountHealthy(restricted), false, 'validation_blocked is not healthy');

    const healthy = makeAccount();
    assertEqual(isAccountAbnormal(healthy), false, 'healthy account is not abnormal');
    assertEqual(isAccountHealthy(healthy), true, 'healthy account is healthy');
});

test('non-banned 403 PERMISSION_DENIED does NOT trigger ban appeal fallback (#4226)', () => {
    const permissionDenied = makeAccount({
        banned: false,
        quota: {
            models: [],
            last_updated: 1700000000,
            is_forbidden: true,
            forbidden_reason: 'HTTP 403 PERMISSION_DENIED: Caller does not have permission',
        },
    });
    assertEqual(
        isAccountTosViolation(permissionDenied, permissionDenied.quota?.forbidden_reason),
        false,
        '403 permission denial is not a TOS violation'
    );
    assertEqual(
        shouldOfferFallbackBanAppeal(permissionDenied, permissionDenied.quota?.forbidden_reason, false),
        false,
        '403 permission denial must not show ban appeal form fallback'
    );

    const confirmedBan = makeAccount({
        banned: true,
        banned_reason: 'TOS_VIOLATION',
    });
    assertEqual(isAccountTosViolation(confirmedBan, confirmedBan.banned_reason), true, 'banned account is TOS violation');
    assertEqual(shouldOfferFallbackBanAppeal(confirmedBan, confirmedBan.banned_reason, false), true, 'banned account without URL uses appeal fallback');
    assertEqual(shouldOfferFallbackBanAppeal(confirmedBan, confirmedBan.banned_reason, true), false, 'explicit appeal URL suppresses fallback');

    const tosReasonOnly = makeAccount({ banned: false });
    assertEqual(
        shouldOfferFallbackBanAppeal(tosReasonOnly, 'Disabled for violation of Terms of Service.', false),
        true,
        'explicit TOS violation reason offers appeal fallback'
    );
});

test('non-TOS violation substrings do NOT trigger TOS classification or ban appeal fallback', () => {
    const nonBanned = makeAccount({ banned: false });

    const nonTosReasons = [
        'HTTP 403: Quota violation / rate limit exceeded',
        'HTTP 403: Request blocked by VPC Service Controls org policy violation',
        'SCHEMA_VIOLATION: invalid request payload',
        'Please accept the Terms of Service to continue',
    ];
    for (const reason of nonTosReasons) {
        assertEqual(
            isAccountTosViolation(nonBanned, reason),
            false,
            `non-TOS reason should be false: ${reason}`
        );
        assertEqual(
            shouldOfferFallbackBanAppeal(nonBanned, reason, false),
            false,
            `non-TOS reason must not offer appeal fallback: ${reason}`
        );
    }

    const explicitTosReasons = [
        'Disabled for violation of Terms of Service.',
        'Terms of Service violation',
        'Forbidden (403): {"reason": "TOS_VIOLATION"}',
        'banned: TOS_VIOLATION',
        'This service has been disabled in this account.',
        'Account has been suspended',
    ];
    for (const reason of explicitTosReasons) {
        assertEqual(
            isAccountTosViolation(nonBanned, reason),
            true,
            `explicit TOS/ban reason should be true: ${reason}`
        );
        assertEqual(
            shouldOfferFallbackBanAppeal(nonBanned, reason, false),
            true,
            `explicit TOS/ban reason should offer appeal fallback: ${reason}`
        );
    }
});

test('validation lock stays active after re-probe cooldown expires', () => {
    const nowSeconds = Math.floor(Date.now() / 1000);
    const acc = makeAccount({
        validation_blocked: true,
        validation_blocked_until: nowSeconds - 1,
        validation_blocked_reason: 'VALIDATION_REQUIRED',
        proxy_disabled: true,
        proxy_disabled_reason: 'validation_required',
    });
    assertEqual(isValidationBlockActive(acc, nowSeconds), true);
    assertEqual(isAccountRestricted(acc), true);
    assertEqual(isAccountAbnormal(acc), true);
    assertEqual(isAccountHealthy(acc), false);

    acc.validation_blocked = false;
    acc.validation_blocked_until = undefined;
    assertEqual(isValidationBlockActive(acc, nowSeconds), false);
});

test('Optional consent is independent of health and real verification gates', () => {
    const account = makeAccount();
    const legacy = { ...account, token: { ...account.token, granted_scope: 'openid' } };
    assertEqual(canOfferAicodeReauth(legacy), true);
    assertEqual(isAccountAbnormal(legacy), false);
    assertEqual(isAccountHealthy(legacy), true);
    assertEqual(isAccountRestricted(legacy), false);
    const blocked = { ...legacy, validation_blocked: true };
    assertEqual(isAccountHealthy(blocked), false);
    assertEqual(isAccountRestricted(blocked), true);
    assertEqual(canOfferAicodeReauth({ needs_aicode_reauth: true } as Account), true);
    assertEqual(canOfferAicodeReauth({ aicode_reauth_available: false, needs_aicode_reauth: true } as Account), false);
});

test('canOfferAicodeReauth flags only personal tokens known to lack the aicode scope', () => {
    const withScope = (granted_scope?: string, extra: Partial<Account['token']> = {}) =>
        makeAccount({ token: { ...makeAccount().token, granted_scope, ...extra } });

    assertEqual(canOfferAicodeReauth(withScope(undefined)), false, 'unknown scope is not flagged');
    assertEqual(canOfferAicodeReauth(withScope('  ')), false, 'blank scope is not flagged');
    assertEqual(
        canOfferAicodeReauth(withScope('openid https://www.googleapis.com/auth/cloud-platform')),
        true,
        'missing aicode is flagged'
    );
    assertEqual(
        canOfferAicodeReauth(withScope('openid https://www.googleapis.com/auth/aicode')),
        false,
        'aicode present is not flagged'
    );
    assertEqual(
        canOfferAicodeReauth(withScope('https://www.googleapis.com/auth/aicode.readonly')),
        true,
        'a longer scope name does not count as aicode'
    );
    assertEqual(
        canOfferAicodeReauth(withScope('openid', { is_gcp_tos: true })),
        false,
        'GCP ToS tokens are not flagged'
    );
    assertEqual(
        canOfferAicodeReauth(withScope('openid', { oauth_client_key: 'antigravity_gcp' })),
        false,
        'enterprise client tokens are not flagged'
    );
    assertEqual(
        canOfferAicodeReauth(withScope('openid https://www.googleapis.com/auth/flexible-api')),
        false,
        'Unified Google Session tokens are not flagged'
    );
    assertEqual(
        canOfferAicodeReauth(makeAccount({ aicode_reauth_available: true, token: undefined as any })),
        true,
        'web/headless flag is used when the token is not returned'
    );
    assertEqual(
        canOfferAicodeReauth(makeAccount({ aicode_reauth_available: false })),
        false,
        'web/headless flag false wins'
    );
});

test('re-auth consent action clears once the reloaded account carries aicode', () => {
    const NO_AICODE = 'openid https://www.googleapis.com/auth/cloud-platform';
    const WITH_AICODE = `${NO_AICODE} https://www.googleapis.com/auth/aicode`;
    const before = [
        makeAccount({ id: 'legacy', token: { ...makeAccount().token, granted_scope: NO_AICODE } }),
        makeAccount({ id: 'other', token: { ...makeAccount().token, granted_scope: WITH_AICODE } }),
    ];
    assertEqual(before.filter(canOfferAicodeReauth).length, 1, 'one account offers re-auth before');

    // Desktop: fetchAccounts() after OAuth returns the token with the new grant.
    const desktopAfter = before.map(a =>
        a.id === 'legacy' ? { ...a, token: { ...a.token, granted_scope: WITH_AICODE } } : a
    );
    assertEqual(desktopAfter.filter(canOfferAicodeReauth).length, 0, 'desktop consent action clears');

    // Web / headless: the reloaded API account carries the server flag instead.
    const webBefore = makeAccount({ aicode_reauth_available: true, token: undefined as any });
    const webAfter = makeAccount({ aicode_reauth_available: false, token: undefined as any });
    assertEqual(canOfferAicodeReauth(webBefore), true, 'web flag before');
    assertEqual(canOfferAicodeReauth(webAfter), false, 'web consent action clears');
});

console.log(`\n${passed} passed, ${failed} failed`);
if (failed > 0) {
    throw new Error(`${failed} test(s) failed`);
}
