# ZCode account plans

ZCode OAuth accounts synchronize their granted plans, model capabilities, quota
buckets, periods and expiry times from the account billing response. Start Plan,
weekend gifts and future campaign grants use the same path; Manager does not
invent plan IDs or a fixed token allowance.

The model list for an OAuth account comes from its current active quota buckets.
An inference request can select only an account with remaining quota for that
model. An authoritative empty plan list clears old model permissions. A failed
refresh preserves the last successful snapshot and reports a separate sync
error; expiry checks still apply.

The account page shows each plan and quota separately. It also shows claimable
offers returned by ZCode. Offers do not grant model access until claimed and
confirmed by a subsequent billing refresh. Claiming is an explicit user action
because it can start the grant's validity period.

## Headless API

These administration endpoints use the same authentication as other Manager
account endpoints:

| Method | Endpoint | Body / result |
| --- | --- | --- |
| POST | `/api/zcode/accounts/refresh` | `{"force":true}`; returns accounts with `billing` and `syncError` |
| GET | `/api/zcode/accounts` | Read cached account and plan information |
| GET | `/api/zcode/models` | Model aliases from enabled accounts and current grants |
| POST | `/api/zcode/plans/claim` | `{"accountId":"...","planId":"..."}`; verifies a current offer, claims it, then refreshes |

Normal refresh calls reuse a recent attempt for up to 60 seconds. The UI refresh
button and `force: true` request a new snapshot. Inference checks for stale plan
information before choosing an account. No network request holds the account
file lock, and late results cannot overwrite a replacement credential.

`ABV_ZCODE_APP_VERSION` optionally overrides the ZCode compatibility version sent
to the upstream service. It applies to GUI and headless execution. Changing a
version header does not grant access to restricted endpoints.

## Upstream access boundary

OAuth inference sends both `Authorization: Bearer <ZCode JWT>` and
`x-api-key: <ZCode JWT>`, along with ZCode client identity headers. API-key
accounts retain their separate provider endpoints and credentials.

Successful sign-in and readable quota do not establish successful inference.
If the upstream gateway rejects a direct request with an HTML page, Manager
returns an upstream error with its HTTP status instead of exposing the page or
incorrectly marking the account as requiring sign-in. This integration does not
claim to implement private request-verification capabilities of official builds.
