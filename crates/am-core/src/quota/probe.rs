use super::QuotaClient;
use serde::Serialize;
use serde_json::{json, Value};

const MODEL: &str = "gemini-4-hydrogen-low";

#[derive(Serialize)]
pub struct AccountProbe {
    pub status: &'static str,
    pub model: &'static str,
    pub http_status: u16,
    pub appeal_url: Option<String>,
    pub validation_url: Option<String>,
}

fn https_link(value: Option<&Value>) -> Option<String> {
    let url = reqwest::Url::parse(value?.as_str()?).ok()?;
    (url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

fn classify(code: u16, body: &Value) -> AccountProbe {
    let error = &body["error"];
    let mut appeal = https_link(error.get("appeal_url"));
    let mut validation = https_link(error.get("validation_url"));
    let mut banned = false;
    let mut verify = false;
    for detail in error["details"].as_array().into_iter().flatten() {
        let metadata = &detail["metadata"];
        appeal = appeal.or_else(|| https_link(metadata.get("appeal_url")));
        validation = validation.or_else(|| https_link(metadata.get("validation_url")));
        for link in detail["links"].as_array().into_iter().flatten() {
            let label = link["description"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if label.contains("appeal") {
                appeal = appeal.or_else(|| https_link(link.get("url")));
            }
            if label.contains("verif") || label.contains("validat") {
                validation = validation.or_else(|| https_link(link.get("url")));
            }
        }
        let reason = detail["reason"].as_str().unwrap_or_default();
        banned |= matches!(
            reason,
            "TOS_VIOLATION" | "ACCOUNT_SUSPENDED" | "ACCOUNT_BANNED"
        );
        verify |= reason == "VALIDATION_REQUIRED";
    }
    let message = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let status = match code {
        200..=299
            if body
                .pointer("/response/candidates")
                .or_else(|| body.get("candidates"))
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty()) =>
        {
            "available"
        }
        403 if verify || validation.is_some() || message.contains("verify your account") => {
            "verification"
        }
        403 if banned
            || message.contains("account has been suspended")
            || message.contains("account has been disabled for violation") =>
        {
            "suspended"
        }
        403 => "denied",
        401 => "unauthorized",
        429 => "limited",
        _ => "unknown",
    };
    AccountProbe {
        status,
        model: MODEL,
        http_status: code,
        appeal_url: appeal,
        validation_url: validation,
    }
}

impl QuotaClient {
    pub async fn probe_generation(
        &self,
        token: &str,
        project: &str,
    ) -> anyhow::Result<AccountProbe> {
        let body = json!({
            "project": project, "model": MODEL, "userAgent": "antigravity",
            "requestId": format!("agent-{}", uuid::Uuid::new_v4()),
            "request": { "contents": [{"role": "user", "parts": [{"text":"hi"}]}],
                         "generationConfig": {"maxOutputTokens": 16} }
        });
        let response = self
            .client
            .post("https://daily-cloudcode-pa.googleapis.com/v1internal:generateContent")
            .timeout(std::time::Duration::from_secs(15))
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, &self.ua)
            .json(&body)
            .send()
            .await?;
        let code = response.status().as_u16();
        let payload = response.json::<Value>().await.unwrap_or(Value::Null);
        Ok(classify(code, &payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classifies_generation_and_preserves_action_links() {
        assert_eq!(
            classify(200, &json!({"response":{"candidates":[{}]}})).status,
            "available"
        );
        assert_eq!(classify(200, &json!({})).status, "unknown");
        let response = json!({"error":{"details":[{"reason":"ACCOUNT_SUSPENDED","metadata":{"appeal_url":"https://support.google.com/test?a=1&b=2"}}]}});
        let result = classify(403, &response);
        assert_eq!(result.status, "suspended");
        assert_eq!(
            result.appeal_url.as_deref(),
            Some("https://support.google.com/test?a=1&b=2")
        );
        assert_eq!(
            classify(
                403,
                &json!({"error":{"details":[{"reason":"VALIDATION_REQUIRED"}]}})
            )
            .status,
            "verification"
        );
        assert_eq!(classify(403, &json!({})).status, "denied");
        assert_eq!(classify(429, &response).status, "limited");
        assert!(https_link(Some(&json!("file:///tmp/link"))).is_none());
    }
}
