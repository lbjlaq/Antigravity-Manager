use crate::proxy::proxy_pool::AddAccountProxyOptions;
use crate::proxy::upstream::business_ai_code;
use serde_json::Value;

// loadCodeAssist 端点（fallback order: Daily → Sandbox → Prod）
//
// 优先使用官方 IDE 主力集群 Daily，沙箱备用，生产集群兜底。
const LOAD_PROJECT_ENDPOINTS: [&str; 3] = [
    "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
    "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:loadCodeAssist",
    "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
];

pub(crate) const CONSUMER_PROJECT_ID: &str = "aicode-consumers";

/// Returns `true` when an un-tracked `loadCodeAssist` response fell back to the
/// GCP-TOS view without a project (typical for `884` Unified personal grants when
/// `X-Aicode-Account-Track: consumer` was omitted).
pub(crate) fn should_retry_load_project_with_consumer_track(data: &Value) -> bool {
    let has_project = data
        .get("cloudaicompanionProject")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.trim().is_empty());
    if has_project {
        return false;
    }

    let ineligible_google_tos = data
        .get("ineligibleTiers")
        .and_then(Value::as_array)
        .is_some_and(|tiers| {
            tiers.iter().any(|tier| {
                tier.get("reasonCode")
                    .and_then(Value::as_str)
                    .is_some_and(|code| code == "GOOGLE_TOS_NOT_SUPPORTED_BY_CLIENT")
            })
        });
    if ineligible_google_tos {
        return true;
    }

    let has_active_tier = data.get("currentTier").is_some_and(|v| !v.is_null())
        || data.get("paidTier").is_some_and(|v| !v.is_null());
    let allowed_only_gcp_tos = data
        .get("allowedTiers")
        .and_then(Value::as_array)
        .is_some_and(|tiers| {
            !tiers.is_empty()
                && tiers
                    .iter()
                    .all(|tier| tier.get("usesGcpTos").and_then(Value::as_bool) == Some(true))
        });
    !has_active_tier && allowed_only_gcp_tos
}

/// Returns `true` when a consumer-track `loadCodeAssist` retry resolved a real
/// consumer or Workspace-on-consumer project rather than another GCP/empty view.
pub(crate) fn is_consumer_load_project_response(data: &Value) -> bool {
    let project_id = data
        .get("cloudaicompanionProject")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if project_id == CONSUMER_PROJECT_ID {
        return true;
    }
    if project_id.is_empty() {
        return false;
    }
    let current_id = data
        .get("currentTier")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let paid_id = data
        .get("paidTier")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    current_id == "free-tier" || paid_id.starts_with("g1-") || paid_id.starts_with("ws-")
}

/// 使用 Antigravity 的 loadCodeAssist API 获取 project_id
/// 这是获取 cloudaicompanionProject 的正确方式
pub async fn fetch_project_id(access_token: &str) -> Result<String, String> {
    fetch_project_id_with_options(access_token, None, None).await
}

pub async fn fetch_project_id_for_account(
    access_token: &str,
    account_id: Option<&str>,
) -> Result<String, String> {
    fetch_project_id_with_options(access_token, account_id, None).await
}

pub async fn fetch_project_id_with_options(
    access_token: &str,
    account_id: Option<&str>,
    proxy_options: Option<&AddAccountProxyOptions>,
) -> Result<String, String> {
    let (client, strict_proxy_label) = if let Some(opts) = proxy_options {
        let resolved =
            crate::proxy::proxy_pool::resolve_client_for_add_account(opts, false, 15).await?;
        (
            resolved.client,
            if resolved.strict {
                resolved.proxy_label
            } else {
                None
            },
        )
    } else if let Some(pool) = crate::proxy::proxy_pool::get_global_proxy_pool() {
        (
            pool.try_get_effective_standard_client(account_id, 15)
                .await?,
            None,
        )
    } else {
        (
            crate::utils::http::get_standard_client_for_account(account_id),
            None,
        )
    };
    let health_tracker = crate::proxy::upstream::client::get_global_endpoint_health();
    fetch_project_id_from_endpoints(
        &client,
        health_tracker,
        &LOAD_PROJECT_ENDPOINTS,
        access_token,
        strict_proxy_label.as_deref(),
        business_ai_code::API_BASE_URL,
    )
    .await
}

pub(crate) async fn fetch_project_id_from_endpoints(
    client: &rquest::Client,
    health_tracker: &crate::proxy::upstream::client::EndpointHealthTracker,
    endpoints: &[&str],
    access_token: &str,
    strict_proxy_label: Option<&str>,
    enterprise_api_base_url: &str,
) -> Result<String, String> {
    let request_body = serde_json::json!({
        "metadata": {
            "ideType": "ANTIGRAVITY"
        }
    });
    let ordered_endpoints = health_tracker.get_ordered_endpoints(endpoints);
    let mut last_error = String::new();

    for (idx, url) in ordered_endpoints.iter().enumerate() {
        let response = client
            .post(*url)
            .timeout(std::time::Duration::from_secs(12))
            .bearer_auth(access_token)
            .header(
                "User-Agent",
                crate::constants::current_egress_user_agent().as_str(),
            )
            .header("Content-Type", "application/json")
            .json(&request_body)
            .send()
            .await;

        match response {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    health_tracker.mark_success(url);
                    let mut data: Value = resp
                        .json()
                        .await
                        .map_err(|e| format!("解析响应失败: {}", e))?;

                    if should_retry_load_project_with_consumer_track(&data) {
                        // Licensed Gemini Enterprise accounts receive the same empty response;
                        // the consumer track would bind them to the shared personal project.
                        match business_ai_code::lookup_license(
                            client,
                            enterprise_api_base_url,
                            access_token,
                            None,
                        )
                        .await
                        {
                            Ok(Some(license)) => return Ok(license.project_id),
                            Ok(None) => {}
                            Err(error) => {
                                tracing::warn!(%error, "Gemini Enterprise license lookup failed");
                            }
                        }
                        let retry = client
                            .post(*url)
                            .timeout(std::time::Duration::from_secs(12))
                            .bearer_auth(access_token)
                            .header(
                                "User-Agent",
                                crate::constants::current_egress_user_agent().as_str(),
                            )
                            .header("Content-Type", "application/json")
                            .header("X-Aicode-Account-Track", "consumer")
                            .json(&request_body)
                            .send()
                            .await;
                        match retry {
                            Ok(retry_resp) if retry_resp.status().is_success() => {
                                if let Ok(retry_data) = retry_resp.json::<Value>().await {
                                    if is_consumer_load_project_response(&retry_data) {
                                        tracing::info!(
                                            "loadCodeAssist fetch_project_id switched to consumer track at {}",
                                            url
                                        );
                                        data = retry_data;
                                    }
                                }
                            }
                            Ok(retry_resp) => {
                                tracing::debug!(
                                    "loadCodeAssist consumer-track retry returned {} at {}, keeping original response",
                                    retry_resp.status(),
                                    url
                                );
                            }
                            Err(e) => {
                                tracing::debug!(
                                    "loadCodeAssist consumer-track retry failed at {}: {}, keeping original response",
                                    url,
                                    e
                                );
                            }
                        }
                    }

                    if let Some(project_id) = data
                        .get("cloudaicompanionProject")
                        .and_then(|v| v.as_str())
                        .filter(|p| !p.trim().is_empty())
                    {
                        if idx > 0 {
                            tracing::info!(
                                "loadCodeAssist fetch_project_id fallback succeeded at endpoint #{} ({})",
                                idx + 1,
                                url
                            );
                        }
                        return Ok(project_id.to_string());
                    } else {
                        return Err("账号无资格获取官方 cloudaicompanionProject".to_string());
                    }
                } else {
                    if crate::proxy::upstream::client::should_try_next_endpoint_for_url(status, url)
                    {
                        health_tracker.mark_failure(url);
                    }
                    let body = resp.text().await.unwrap_or_default();
                    last_error = format!("loadCodeAssist [{}] 返回错误 {}: {}", url, status, body);
                    continue;
                }
            }
            Err(e) => {
                health_tracker.mark_failure(url);
                if let Some(label) = strict_proxy_label {
                    last_error = format!(
                        "[Strict Proxy] 通过代理节点 '{}' 请求 loadCodeAssist [{}] 失败: {}（严格模式已禁止回退其他出口）",
                        label, url, e
                    );
                } else {
                    last_error = format!("loadCodeAssist [{}] 请求失败: {}", url, e);
                }
                continue;
            }
        }
    }

    Err(if last_error.is_empty() {
        "loadCodeAssist 所有端点均不可用".to_string()
    } else {
        last_error
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_load_project_endpoints_dynamic_health_ordering() {
        let tracker = crate::proxy::upstream::client::EndpointHealthTracker::new(
            std::time::Duration::from_secs(60),
        );

        // 默认顺序为 Daily -> Prod -> Sandbox（沙箱备用端点永远排在主端点之后）
        assert_eq!(
            tracker.get_ordered_endpoints(&LOAD_PROJECT_ENDPOINTS),
            vec![
                "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
                "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
                "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:loadCodeAssist",
            ]
        );

        // 模拟 Daily 故障：健康的 Prod 主端点升至首位，Daily 排次位探活，Sandbox 兜底
        tracker.mark_failure("https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist");
        let ordered = tracker.get_ordered_endpoints(&LOAD_PROJECT_ENDPOINTS);
        assert_eq!(
            ordered[0],
            "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist"
        );
        assert_eq!(
            ordered[1],
            "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist"
        );
        assert_eq!(
            ordered[2],
            "https://daily-cloudcode-pa.sandbox.googleapis.com/v1internal:loadCodeAssist"
        );
    }

    fn workspace_teams_load_code_assist_fixture() -> Value {
        serde_json::json!({
            "currentTier": {
                "id": "free-tier",
                "name": "Antigravity"
            },
            "allowedTiers": [
                { "id": "free-tier", "name": "Antigravity", "isDefault": true },
                {
                    "id": "standard-tier",
                    "name": "Antigravity",
                    "userDefinedCloudaicompanionProject": true,
                    "usesGcpTos": true
                }
            ],
            "cloudaicompanionProject": "aicode-consumers",
            "gcpManaged": false,
            "upgradeSubscriptionUri": "https://codeassist.google.com/upgrade",
            "paidTier": {
                "id": "ws-gemini-teams-standard-tier",
                "name": "Gemini Teams Standard",
                "description": "Gemini Teams Standard"
            },
            "isWorkspaceUser": true
        })
    }

    #[test]
    fn workspace_teams_load_project_fixture_resolves_consumer_project() {
        let data = workspace_teams_load_code_assist_fixture();

        assert_eq!(data["cloudaicompanionProject"], "aicode-consumers");
        assert_eq!(data["paidTier"]["id"], "ws-gemini-teams-standard-tier");
        assert_eq!(data["isWorkspaceUser"], true);
        assert!(!should_retry_load_project_with_consumer_track(&data));
        assert!(is_consumer_load_project_response(&data));
    }

    #[tokio::test]
    async fn fetch_project_id_retries_with_consumer_track_on_google_tos_fallback() {
        use axum::{extract::Path, http::HeaderMap, routing::post, Router};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        use std::time::Duration;

        let consumer_calls = Arc::new(AtomicUsize::new(0));
        let consumer_calls_srv = consumer_calls.clone();
        let app = Router::new().route(
            "/load/:case",
            post(move |Path(case): Path<String>, headers: HeaderMap| {
                let consumer_calls = consumer_calls_srv.clone();
                async move {
                    let is_consumer = headers
                        .get("x-aicode-account-track")
                        .and_then(|v| v.to_str().ok())
                        == Some("consumer");
                    if is_consumer {
                        consumer_calls.fetch_add(1, Ordering::SeqCst);
                    }
                    match (case.as_str(), is_consumer) {
                        ("unified", false) => axum::Json(serde_json::json!({
                            "allowedTiers": [{ "id": "standard-tier", "isDefault": true, "usesGcpTos": true }],
                            "ineligibleTiers": [{
                                "reasonCode": "GOOGLE_TOS_NOT_SUPPORTED_BY_CLIENT",
                                "tierId": "free-tier"
                            }],
                            "isWorkspaceUser": false
                        })),
                        ("unified", true) => axum::Json(serde_json::json!({
                            "cloudaicompanionProject": "aicode-consumers",
                            "currentTier": { "id": "free-tier", "name": "Antigravity" },
                            "paidTier": { "id": "g1-pro-tier", "name": "Google AI Pro" },
                            "allowedTiers": [{ "id": "free-tier" }, { "id": "standard-tier" }],
                            "isWorkspaceUser": false
                        })),
                        ("corp", false) => axum::Json(serde_json::json!({
                            "cloudaicompanionProject": "corp-gcp-project",
                            "currentTier": { "id": "standard-tier" }
                        })),
                        ("gcp-unassigned", false) | ("gcp-unassigned", true) => {
                            axum::Json(serde_json::json!({
                                "allowedTiers": [{ "id": "standard-tier", "isDefault": true, "usesGcpTos": true }],
                                "ineligibleTiers": [{
                                    "reasonCode": "GOOGLE_TOS_NOT_SUPPORTED_BY_CLIENT",
                                    "tierId": "free-tier"
                                }],
                                "isWorkspaceUser": false
                            }))
                        }
                        _ => panic!("unexpected call: {case}, consumer={is_consumer}"),
                    }
                }
            }),
        );
        let app = app.route(
            "/:call",
            axum::routing::get(|Path(call): Path<String>| async move {
                axum::Json(if call == "licensed:fetchLicenses" {
                    serde_json::json!({ "licenses": [{
                        "userTier": "gcp-ge-plus-tier",
                        "projectId": "licensed-project",
                        "location": "global"
                    }]})
                } else {
                    serde_json::json!({ "licenses": [] })
                })
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = rquest::Client::builder().no_proxy().build().unwrap();
        let health =
            crate::proxy::upstream::client::EndpointHealthTracker::new(Duration::from_secs(60));

        let unlicensed = format!("http://{addr}/unlicensed");

        let result = tokio::time::timeout(Duration::from_secs(10), async {
            let unified_url = format!("http://{addr}/load/unified");
            let project = fetch_project_id_from_endpoints(
                &client,
                &health,
                &[&unified_url],
                "fixture-token",
                None,
                &unlicensed,
            )
            .await
            .unwrap();
            assert_eq!(project, "aicode-consumers");
            assert_eq!(consumer_calls.load(Ordering::SeqCst), 1);

            let corp_url = format!("http://{addr}/load/corp");
            let corp_project = fetch_project_id_from_endpoints(
                &client,
                &health,
                &[&corp_url],
                "fixture-token",
                None,
                &unlicensed,
            )
            .await
            .unwrap();
            assert_eq!(corp_project, "corp-gcp-project");
            // Corp account with explicit project never triggers consumer retry.
            assert_eq!(consumer_calls.load(Ordering::SeqCst), 1);

            let unassigned_url = format!("http://{addr}/load/gcp-unassigned");
            let err = fetch_project_id_from_endpoints(
                &client,
                &health,
                &[&unassigned_url],
                "fixture-token",
                None,
                &unlicensed,
            )
            .await
            .unwrap_err();
            assert!(err.contains("cloudaicompanionProject"));
            assert_eq!(consumer_calls.load(Ordering::SeqCst), 2);

            // The consumer track would accept this account; the license must win.
            let licensed_project = fetch_project_id_from_endpoints(
                &client,
                &health,
                &[&unified_url],
                "fixture-token",
                None,
                &format!("http://{addr}/licensed"),
            )
            .await
            .unwrap();
            assert_eq!(licensed_project, "licensed-project");
            assert_eq!(consumer_calls.load(Ordering::SeqCst), 2);
        })
        .await;
        server.abort();
        result.expect("project resolver consumer-track test timed out");
    }
}
