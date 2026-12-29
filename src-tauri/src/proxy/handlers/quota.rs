use axum::{extract::State, http::StatusCode, Json};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

use crate::models::Account;
use crate::proxy::middleware::auth::UserTokenIdentity;
use crate::proxy::qos_guardian::AccountQoSState;
use crate::proxy::server::AppState;
use crate::proxy::TokenManager;

#[derive(Debug, Clone, Serialize)]
pub struct QuotaModelSummary {
    /// 配额未知时为 `null`
    pub remaining_percent: Option<i32>,
    pub reset_time: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaBucketSummary {
    pub bucket_id: String,
    pub window: String,
    pub remaining_percent: i32,
    pub remaining_fraction: f64,
    pub reset_time: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaGroupSummary {
    pub display_name: String,
    pub buckets: Vec<QuotaBucketSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaAccountEntry {
    pub id: String,
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub subscription_tier: String,
    pub enabled: bool,
    pub healthy: bool,
    pub rate_limited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qos_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<i64>,
    pub quota_groups: Vec<QuotaGroupSummary>,
    pub models: BTreeMap<String, QuotaModelSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuotaEndpointResponse {
    pub object: &'static str,
    pub timestamp: i64,
    pub total_accounts: usize,
    pub enabled_accounts: usize,
    pub healthy_accounts: usize,
    pub accounts: Vec<QuotaAccountEntry>,
}

/// Mask local email address for multi-tenant UserToken callers so upstream emails are not leaked.
pub fn mask_email(email: &str) -> String {
    let Some((local, domain)) = email.split_once('@') else {
        return "***".to_string();
    };
    let visible_chars: String = local.chars().take(2).collect();
    if visible_chars.is_empty() {
        format!("***@{}", domain)
    } else {
        format!("{}***@{}", visible_chars, domain)
    }
}

fn qos_state_label(state: AccountQoSState) -> Option<String> {
    match state {
        AccountQoSState::Suspicious { .. } => Some("suspicious".to_string()),
        AccountQoSState::Jailed { .. } => Some("jailed".to_string()),
        AccountQoSState::Probing { .. } => Some("probing".to_string()),
        AccountQoSState::HalfOpen { .. } => Some("half_open".to_string()),
        AccountQoSState::Healthy => None,
    }
}

async fn build_quota_response(
    token_manager: &TokenManager,
    accounts: Vec<Account>,
    allowed_accounts: Option<&HashSet<String>>,
    mask_emails: bool,
) -> QuotaEndpointResponse {
    let now = chrono::Utc::now().timestamp();
    let mut entries = Vec::new();
    let mut enabled_accounts = 0usize;
    let mut healthy_accounts = 0usize;

    for acc in accounts {
        if let Some(allowed) = allowed_accounts {
            if !allowed.contains(&acc.id) {
                continue;
            }
        }

        let enabled = !acc.disabled && !acc.proxy_disabled;
        let rate_limited = token_manager.is_rate_limited(&acc.id, None).await;
        let qos_status = qos_state_label(token_manager.qos_guardian.get_state(&acc.id));
        let is_forbidden = acc.quota.as_ref().is_some_and(|q| q.is_forbidden);
        let healthy = enabled
            && !acc.banned
            && !acc.is_validation_block_active(now)
            && !is_forbidden
            && !rate_limited
            && qos_status.as_deref() != Some("jailed");

        if enabled {
            enabled_accounts += 1;
        }
        if healthy {
            healthy_accounts += 1;
        }

        let subscription_tier = acc
            .quota
            .as_ref()
            .and_then(|q| q.subscription_tier.clone())
            .unwrap_or_else(|| "FREE".to_string());
        let last_updated = acc.quota.as_ref().map(|q| q.last_updated);

        let mut models = BTreeMap::new();
        let mut quota_groups = Vec::new();
        if let Some(quota) = acc.quota {
            for m in quota.models {
                let remaining_percent = m.known_percentage();
                models.insert(
                    m.name,
                    QuotaModelSummary {
                        remaining_percent,
                        reset_time: m.reset_time,
                    },
                );
            }
            if let Some(groups) = quota.quota_groups {
                for g in groups {
                    let buckets = g
                        .buckets
                        .into_iter()
                        .map(|b| QuotaBucketSummary {
                            bucket_id: b.bucket_id,
                            window: b.window,
                            remaining_percent: (b.remaining_fraction * 100.0).round() as i32,
                            remaining_fraction: b.remaining_fraction,
                            reset_time: b.reset_time,
                        })
                        .collect();
                    quota_groups.push(QuotaGroupSummary {
                        display_name: g.display_name,
                        buckets,
                    });
                }
            }
        }

        let email = if mask_emails {
            mask_email(&acc.email)
        } else {
            acc.email
        };

        entries.push(QuotaAccountEntry {
            id: acc.id,
            email,
            label: acc.custom_label,
            subscription_tier,
            enabled,
            healthy,
            rate_limited,
            qos_status,
            last_updated,
            quota_groups,
            models,
        });
    }

    QuotaEndpointResponse {
        object: "quota.summary",
        timestamp: now,
        total_accounts: entries.len(),
        enabled_accounts,
        healthy_accounts,
        accounts: entries,
    }
}

/// GET /v1/quota - Expose remaining quota summary across accounts in the pool.
pub async fn handle_get_quota(
    State(state): State<AppState>,
    user_identity: Option<axum::extract::Extension<UserTokenIdentity>>,
) -> Result<Json<QuotaEndpointResponse>, (StatusCode, Json<serde_json::Value>)> {
    let svc = state.account_service.clone();
    let accounts = tokio::task::spawn_blocking(move || svc.list_accounts())
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": {
                        "message": format!("Failed to join account list task: {}", e),
                        "type": "internal_error"
                    }
                })),
            )
        })?
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": {
                        "message": e,
                        "type": "internal_error"
                    }
                })),
            )
        })?;

    let is_user_token = user_identity.is_some();
    let allowed_accounts = user_identity
        .as_ref()
        .and_then(|ext| ext.0.allowed_accounts());

    let response = build_quota_response(
        &state.token_manager,
        accounts,
        allowed_accounts,
        is_user_token,
    )
    .await;
    Ok(Json(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::quota::{ModelQuota, QuotaBucket, QuotaData, QuotaGroup};
    use crate::models::TokenData;

    fn make_account(id: &str, email: &str, disabled: bool, banned: bool) -> Account {
        let token = TokenData::new(
            "access".into(),
            "refresh".into(),
            3600,
            Some(email.into()),
            None,
            None,
            false,
            None,
        );
        let mut acc = Account::new(id.to_string(), email.to_string(), token);
        acc.disabled = disabled;
        acc.banned = banned;
        acc.custom_label = Some("primary".to_string());
        let mut quota = QuotaData::new();
        quota.subscription_tier = Some("PRO".to_string());
        quota.models = vec![ModelQuota {
            name: "gemini-3.8-flash-high".to_string(),
            percentage: 85,
            reset_time: "2026-12-01T00:00:00Z".to_string(),
            display_name: None,
            supports_images: None,
            supports_thinking: None,
            thinking_budget: None,
            recommended: None,
            max_tokens: None,
            max_output_tokens: None,
            model: None,
            supported_mime_types: None,
        }];
        quota.quota_groups = Some(vec![QuotaGroup {
            display_name: "Gemini Models".to_string(),
            description: None,
            buckets: vec![QuotaBucket {
                bucket_id: "gemini-5h".to_string(),
                window: "5h".to_string(),
                remaining_fraction: 0.85,
                reset_time: "2026-12-01T00:00:00Z".to_string(),
                observed_at: None,
                cycle_tokens: None,
                display_name: None,
                description: None,
            }],
        }]);
        acc.quota = Some(quota);
        acc
    }

    #[test]
    fn test_mask_email_hides_local_part() {
        assert_eq!(mask_email("alice@example.com"), "al***@example.com");
        assert_eq!(mask_email("a@example.com"), "a***@example.com");
        assert_eq!(mask_email("invalid"), "***");
    }

    #[tokio::test]
    async fn test_build_quota_response_counts_and_scoping() {
        let guard = crate::modules::config::TestDataDirGuard::new("quota_endpoint");
        let token_manager = crate::proxy::TokenManager::new(guard.dir.clone());

        let healthy = make_account("acc-1", "alice@example.com", false, false);
        let disabled = make_account("acc-2", "bob@example.com", true, false);
        let banned = make_account("acc-3", "carol@example.com", false, true);
        let accounts = vec![healthy, disabled, banned];

        // Full master-key view
        let full = build_quota_response(&token_manager, accounts.clone(), None, false).await;
        assert_eq!(full.object, "quota.summary");
        assert_eq!(full.total_accounts, 3);
        assert_eq!(full.enabled_accounts, 2);
        assert_eq!(full.healthy_accounts, 1);
        assert_eq!(full.accounts[0].email, "alice@example.com");
        assert_eq!(full.accounts[0].label.as_deref(), Some("primary"));
        assert_eq!(
            full.accounts[0].models["gemini-3.8-flash-high"].remaining_percent,
            Some(85)
        );
        assert_eq!(
            full.accounts[0].quota_groups[0].buckets[0].remaining_percent,
            85
        );

        // UserToken scoped to acc-1 masks emails and filters out acc-2 and acc-3
        let scope: HashSet<String> = ["acc-1".to_string()].into_iter().collect();
        let scoped =
            build_quota_response(&token_manager, accounts.clone(), Some(&scope), true).await;
        assert_eq!(scoped.total_accounts, 1);
        assert_eq!(scoped.healthy_accounts, 1);
        assert_eq!(scoped.accounts[0].email, "al***@example.com");

        // Fail-closed empty scope returns 0 accounts
        let empty_scope = HashSet::new();
        let empty = build_quota_response(&token_manager, accounts, Some(&empty_scope), true).await;
        assert_eq!(empty.total_accounts, 0);
        assert_eq!(empty.healthy_accounts, 0);
    }
}
