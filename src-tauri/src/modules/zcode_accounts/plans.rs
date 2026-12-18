//! Account-owned grants and quotas. Names, models and periods come from billing,
//! so weekend gifts and future plans do not need another hardcoded model table.
use super::{format::CatalogModel, oauth};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const BILLING_URL: &str = "https://zcode.z.ai/api/v1/zcode-plan/billing";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub id: String,
    pub name: String,
    pub models: Vec<String>,
    pub meter: String,
    pub unit: String,
    pub amount: Option<u64>,
    pub period: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub id: String,
    pub instance_id: String,
    pub name: String,
    pub description: String,
    pub status: String,
    pub starts_at: Option<i64>,
    pub ends_at: Option<i64>,
    pub grants: Vec<Grant>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Quota {
    pub id: String,
    pub plan_id: String,
    pub instance_id: String,
    pub grant_id: String,
    pub name: String,
    pub models: Vec<String>,
    pub unit: String,
    pub total: Option<u64>,
    pub used: Option<u64>,
    pub available: Option<u64>,
    pub resets_at: Option<i64>,
    pub expires_at: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub checked_at: i64,
    pub server_time: i64,
    pub plans: Vec<Plan>,
    pub quotas: Vec<Quota>,
    pub offers: Vec<Plan>,
    pub offers_error: Option<String>,
}

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn timestamp(v: &Value, key: &str) -> Option<i64> {
    let v = v.get(key)?;
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .map(super::format::normalize_unix_seconds)
        .filter(|time| *time > 0)
}

fn units(v: &Value, key: &str) -> Option<u64> {
    let v = v.get(key)?;
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

fn items<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn model_ids(v: &Value) -> Vec<String> {
    let mut models = Vec::new();
    for cap in items(v, "capabilities").filter_map(Value::as_str) {
        let Some((kind, id)) = cap.split_once(':') else {
            continue;
        };
        let id = id.trim();
        if kind.trim().eq_ignore_ascii_case("model")
            && valid_model(id)
            && !models.iter().any(|m: &String| m.eq_ignore_ascii_case(id))
        {
            models.push(id.to_string());
        }
    }
    // Compatibility with older billing responses, as in the official client.
    if models.is_empty() {
        let name = text(v, "show_name");
        if valid_model(&name) {
            models.push(name);
        }
    }
    models
}

fn valid_model(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

fn parse_plan(v: &Value) -> Option<Plan> {
    let id = text(v, "plan_id");
    if id.is_empty() {
        return None;
    }
    let name = text(v, "name");
    Some(Plan {
        name: if name.is_empty() { id.clone() } else { name },
        id,
        instance_id: text(v, "user_plan_id"),
        description: text(v, "description"),
        status: text(v, "status"),
        starts_at: timestamp(v, "starts_at"),
        ends_at: timestamp(v, "ends_at"),
        grants: items(v, "entitlements")
            .map(|g| Grant {
                id: text(g, "entitlement_id"),
                name: text(g, "show_name"),
                models: model_ids(g),
                meter: text(g, "meter"),
                unit: text(g, "unit_type"),
                amount: units(g, "grant_units"),
                period: text(g, "period"),
            })
            .collect(),
    })
}

impl Plan {
    fn active(&self, now: i64) -> bool {
        self.status.eq_ignore_ascii_case("active")
            && self.starts_at.is_none_or(|time| time <= now)
            && self.ends_at.is_none_or(|time| time > now)
    }

    pub fn owns(&self, quota: &Quota) -> bool {
        if !quota.instance_id.is_empty() && !self.instance_id.is_empty() {
            self.instance_id == quota.instance_id
        } else {
            self.id == quota.plan_id
        }
    }
}

impl Snapshot {
    pub fn cached(value: Option<&Value>) -> Option<Self> {
        serde_json::from_value(value?.clone()).ok()
    }

    pub fn parse(balance: &Value, preview: &Value, checked_at: i64) -> Result<Self, String> {
        let data = balance
            .get("data")
            .ok_or("ZCode billing response is missing data")?;
        if !data.get("plans").is_some_and(Value::is_array)
            || !data.get("balances").is_some_and(Value::is_array)
        {
            return Err("ZCode billing response is missing plan or quota lists".into());
        }
        let plans: Vec<Plan> = items(data, "plans").filter_map(parse_plan).collect();
        let quotas = items(data, "balances")
            .filter(|q| text(q, "meter") == "model_usage")
            .map(|q| {
                let total = units(q, "total_units");
                let used = units(q, "used_units");
                let remaining =
                    units(q, "remaining_units").or_else(|| Some(total?.saturating_sub(used?)));
                Quota {
                    id: text(q, "bucket_id"),
                    plan_id: text(q, "plan_id"),
                    instance_id: text(q, "user_plan_id"),
                    grant_id: text(q, "entitlement_id"),
                    name: text(q, "show_name"),
                    models: model_ids(q),
                    unit: text(q, "unit_type"),
                    total,
                    used,
                    available: units(q, "available_units").or_else(|| {
                        remaining.map(|n| n.saturating_sub(units(q, "reserved_units").unwrap_or(0)))
                    }),
                    resets_at: timestamp(q, "period_end"),
                    expires_at: timestamp(q, "expires_at"),
                }
            })
            .collect();
        Ok(Self {
            checked_at,
            server_time: timestamp(data, "server_time").unwrap_or(checked_at),
            plans,
            quotas,
            offers: items(&preview["data"], "plans")
                .filter_map(parse_plan)
                .collect(),
            offers_error: None,
        })
    }

    fn now(&self) -> i64 {
        self.server_time.saturating_add(
            chrono::Utc::now()
                .timestamp()
                .saturating_sub(self.checked_at)
                .max(0),
        )
    }

    fn usable_quota(&self, quota: &Quota, require_remaining: bool) -> bool {
        let now = self.now();
        quota.expires_at.is_none_or(|time| time > now)
            && self.plans.iter().any(|p| p.active(now) && p.owns(quota))
            && (!require_remaining || quota.available.is_some_and(|n| n > 0))
    }

    pub fn supports(&self, model: &str) -> bool {
        self.quotas.iter().any(|q| {
            self.usable_quota(q, true) && q.models.iter().any(|id| id.eq_ignore_ascii_case(model))
        })
    }

    pub fn models(&self) -> Vec<CatalogModel> {
        let mut models: Vec<CatalogModel> = Vec::new();
        for quota in self.quotas.iter().filter(|q| self.usable_quota(q, false)) {
            for id in &quota.models {
                if !models.iter().any(|m| m.slug.eq_ignore_ascii_case(id)) {
                    models.push(CatalogModel {
                        slug: id.clone(),
                        display_name: if quota.models.len() == 1 && !quota.name.is_empty() {
                            quota.name.clone()
                        } else {
                            id.clone()
                        },
                    });
                }
            }
        }
        models
    }

    pub fn label(&self) -> Option<String> {
        let names: Vec<_> = self
            .plans
            .iter()
            .filter(|p| p.active(self.now()))
            .map(|p| p.name.as_str())
            .collect();
        (!names.is_empty()).then(|| names.join(" + "))
    }
}

async fn read(response: reqwest::Response) -> Result<Value, String> {
    let status = response.status();
    if !status.is_success() {
        return Err(format!("ZCode billing returned HTTP {}", status.as_u16()));
    }
    let value: Value = response
        .json()
        .await
        .map_err(|_| "ZCode billing returned an invalid response")?;
    if value
        .get("code")
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
        != Some(0)
    {
        return Err("ZCode billing request was rejected".into());
    }
    Ok(value)
}

async fn get(token: &str, path: &str) -> Result<Value, String> {
    let response = oauth::client()?
        .get(format!("{BILLING_URL}/{path}"))
        .query(&[
            ("app_version", oauth::app_version()),
            ("platform", oauth::client_platform()),
        ])
        .headers(oauth::zcode_client_headers())
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| "Could not connect to ZCode billing")?;
    read(response).await
}

pub(super) async fn fetch(token: &str) -> Result<Snapshot, String> {
    let (balance, preview) = tokio::join!(get(token, "balance"), get(token, "preview"));
    let (preview, error) = match preview {
        Ok(value) => (value, None),
        Err(error) => (Value::Null, Some(error)),
    };
    let mut snapshot = Snapshot::parse(&balance?, &preview, chrono::Utc::now().timestamp())?;
    snapshot.offers_error = error;
    Ok(snapshot)
}

pub(super) async fn claim(token: &str, plan_id: &str) -> Result<(), String> {
    let response = oauth::client()?
        .post(format!("{BILLING_URL}/claim"))
        .headers(oauth::zcode_client_headers())
        .bearer_auth(token)
        .header("X-App-Version", oauth::app_version())
        .header("X-Platform", oauth::client_platform())
        .json(&serde_json::json!({ "plan_id": plan_id }))
        .send()
        .await
        .map_err(|_| "Could not connect to ZCode plan claim service")?;
    read(response).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> Value {
        json!({"data":{"server_time":1000,"plans":[
            {"plan_id":"start","user_plan_id":"start-a","name":"Start","status":"active","ends_at":2000},
            {"plan_id":"weekend-future-id","user_plan_id":"gift-b","name":"Weekend Gift","status":"active","ends_at":1800}
        ],"balances":[
            {"bucket_id":"a","plan_id":"start","user_plan_id":"start-a","meter":"model_usage","show_name":"GLM-5.4","capabilities":["model:glm-5.4"],"available_units":0,"total_units":3000000,"expires_at":1800},
            {"bucket_id":"b","plan_id":"weekend-future-id","user_plan_id":"gift-b","meter":"model_usage","show_name":"GLM-5.4","capabilities":["model:glm-5.4","model:future-model"],"available_units":"300000","expires_at":1800}
        ]}})
    }

    #[test]
    fn all_grants_share_models_without_hardcoded_plan_names_or_amounts() {
        let s = Snapshot::parse(&fixture(), &json!({}), chrono::Utc::now().timestamp()).unwrap();
        assert_eq!(s.plans.len(), 2);
        assert_eq!(s.models().len(), 2);
        assert!(s.supports("GLM-5.4"));
        assert!(s.supports("future-model"));
        assert!(!s.supports("glm-5.2"));
        assert_eq!(s.label().as_deref(), Some("Start + Weekend Gift"));
    }

    #[test]
    fn exhausted_expired_and_foreign_plan_buckets_do_not_grant_access() {
        for value in [json!(0), json!(-1), json!(null)] {
            let mut data = fixture();
            data["data"]["balances"][1]["available_units"] = value;
            let s = Snapshot::parse(&data, &json!({}), chrono::Utc::now().timestamp()).unwrap();
            assert!(!s.supports("glm-5.4"));
        }
        let mut data = fixture();
        data["data"]["plans"][1]["status"] = json!("expired");
        let s = Snapshot::parse(&data, &json!({}), chrono::Utc::now().timestamp()).unwrap();
        assert!(!s.supports("glm-5.4"));
        data["data"]["plans"][1]["status"] = json!("active");
        data["data"]["balances"][1]["user_plan_id"] = json!("another-instance");
        let s = Snapshot::parse(&data, &json!({}), chrono::Utc::now().timestamp()).unwrap();
        assert!(!s.supports("future-model"));
    }

    #[test]
    fn empty_authoritative_plan_response_clears_membership() {
        let s = Snapshot::parse(
            &json!({"data":{"plans":[],"balances":[]}}),
            &json!({}),
            chrono::Utc::now().timestamp(),
        )
        .unwrap();
        assert!(s.models().is_empty());
        assert!(!s.supports("glm-5.2"));
        assert!(Snapshot::parse(&json!({"data":{}}), &json!({}), 1).is_err());
    }

    #[test]
    fn claimable_offers_are_distinct_from_already_granted_quotas() {
        let preview = json!({"data":{"plans":[{"plan_id":"new-gift","name":"New Gift","entitlements":[{"show_name":"future","capabilities":["model:not-granted-yet"],"grant_units":300000,"period":"one_time"}]}]}});
        let s = Snapshot::parse(&fixture(), &preview, chrono::Utc::now().timestamp()).unwrap();
        assert_eq!(s.offers.len(), 1);
        assert_eq!(s.offers[0].grants[0].amount, Some(300000));
        assert!(!s.supports("not-granted-yet"));
    }
}
