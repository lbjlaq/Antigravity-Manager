//! Gemini 内容安全 / 策略拒绝统一解析与分类（Pipeline First）
//!
//! 统一覆盖：
//! 1. 输入阶段拦截：`promptFeedback.blockReason`（含 `blockReasonMessage`、`safetyRatings`），即使无 `candidates`；
//! 2. 生成阶段拦截：`candidates[].finishReason` 为明确策略拒绝原因
//!    （`SAFETY`、`PROHIBITED_CONTENT`、`BLOCKLIST`、`RECITATION`、`SPII`、
//!    `IMAGE_SAFETY`、`IMAGE_PROHIBITED_CONTENT`、`IMAGE_RECITATION`、`MODEL_ARMOR`、`JAILBREAK`）。

use serde_json::{json, Value};

/// Gemini 明确表示内容安全 / 策略 / 版权复述拒绝的 `finishReason` 集合
pub const SAFETY_REJECTION_FINISH_REASONS: &[&str] = &[
    "SAFETY",
    "PROHIBITED_CONTENT",
    "BLOCKLIST",
    "RECITATION",
    "SPII",
    "IMAGE_SAFETY",
    "IMAGE_PROHIBITED_CONTENT",
    "IMAGE_RECITATION",
    "MODEL_ARMOR",
    "JAILBREAK",
];

/// 安全拒绝来源阶段
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyRejectionSource {
    PromptFeedback,
    CandidateFinishReason,
}

impl SafetyRejectionSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PromptFeedback => "prompt_feedback",
            Self::CandidateFinishReason => "candidate_finish_reason",
        }
    }
}

/// 协议无关的 Gemini 安全/策略拒绝结构化诊断
#[derive(Debug, Clone, PartialEq)]
pub struct GeminiSafetyRejection {
    pub source: SafetyRejectionSource,
    pub block_reason: Option<String>,
    pub block_reason_message: Option<String>,
    pub finish_reason: Option<String>,
    pub finish_message: Option<String>,
    pub safety_ratings: Option<Value>,
}

/// 判断 `finishReason` 是否属于 Gemini 明确的安全/策略拒绝终止原因
pub fn is_safety_rejection_finish_reason(reason: &str) -> bool {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return false;
    }
    let upper = trimmed.to_ascii_uppercase();
    SAFETY_REJECTION_FINISH_REASONS
        .iter()
        .any(|known| *known == upper)
}

/// 判断 `promptFeedback.blockReason` 是否属于明确的输入拦截原因
pub fn is_prompt_block_reason(reason: &str) -> bool {
    let trimmed = reason.trim();
    if trimmed.is_empty() {
        return false;
    }
    let upper = trimmed.to_ascii_uppercase();
    !matches!(upper.as_str(), "BLOCK_REASON_UNSPECIFIED" | "NONE")
}

/// 从 `promptFeedback` JSON 对象提取有效的 `blockReason`
pub fn extract_prompt_block_reason(feedback: &Value) -> Option<&str> {
    feedback
        .get("blockReason")
        .or_else(|| feedback.get("block_reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| is_prompt_block_reason(reason))
}

impl GeminiSafetyRejection {
    pub fn extract_prompt_feedback(payload: &Value) -> Option<Self> {
        let raw = payload.get("response").unwrap_or(payload);
        let feedback = raw
            .get("promptFeedback")
            .or_else(|| raw.get("prompt_feedback"))?;
        let block_reason = extract_prompt_block_reason(feedback)?.to_string();
        let block_reason_message = feedback
            .get("blockReasonMessage")
            .or_else(|| feedback.get("block_reason_message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let safety_ratings = feedback
            .get("safetyRatings")
            .or_else(|| feedback.get("safety_ratings"))
            .filter(|v| !v.is_null())
            .cloned();

        Some(Self {
            source: SafetyRejectionSource::PromptFeedback,
            block_reason: Some(block_reason),
            block_reason_message,
            finish_reason: None,
            finish_message: None,
            safety_ratings,
        })
    }

    pub fn extract_candidate_rejection(payload: &Value) -> Option<Self> {
        let raw = payload.get("response").unwrap_or(payload);
        if let Some(candidates) = raw.get("candidates").and_then(Value::as_array) {
            for candidate in candidates {
                if let Some(fr) = candidate
                    .get("finishReason")
                    .or_else(|| candidate.get("finish_reason"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|reason| is_safety_rejection_finish_reason(reason))
                {
                    let finish_message = candidate
                        .get("finishMessage")
                        .or_else(|| candidate.get("finish_message"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let safety_ratings = candidate
                        .get("safetyRatings")
                        .or_else(|| candidate.get("safety_ratings"))
                        .filter(|v| !v.is_null())
                        .cloned();

                    return Some(Self {
                        source: SafetyRejectionSource::CandidateFinishReason,
                        block_reason: None,
                        block_reason_message: None,
                        finish_reason: Some(fr.to_string()),
                        finish_message,
                        safety_ratings,
                    });
                }
            }
        }

        if let Some(fr) = raw
            .get("finishReason")
            .or_else(|| raw.get("finish_reason"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|reason| is_safety_rejection_finish_reason(reason))
        {
            let finish_message = raw
                .get("finishMessage")
                .or_else(|| raw.get("finish_message"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let safety_ratings = raw
                .get("safetyRatings")
                .or_else(|| raw.get("safety_ratings"))
                .filter(|v| !v.is_null())
                .cloned();
            return Some(Self {
                source: SafetyRejectionSource::CandidateFinishReason,
                block_reason: None,
                block_reason_message: None,
                finish_reason: Some(fr.to_string()),
                finish_message,
                safety_ratings,
            });
        }

        None
    }

    pub fn extract_from_gemini_payload(payload: &Value) -> Option<Self> {
        Self::extract_prompt_feedback(payload)
            .or_else(|| Self::extract_candidate_rejection(payload))
    }

    pub fn from_parts(
        prompt_feedback: Option<&Value>,
        finish_reason: Option<&str>,
        finish_message: Option<&str>,
        candidate_safety_ratings: Option<&Value>,
    ) -> Option<Self> {
        if let Some(feedback) = prompt_feedback {
            if let Some(block_reason) = extract_prompt_block_reason(feedback) {
                let block_reason_message = feedback
                    .get("blockReasonMessage")
                    .or_else(|| feedback.get("block_reason_message"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let safety_ratings = feedback
                    .get("safetyRatings")
                    .or_else(|| feedback.get("safety_ratings"))
                    .filter(|v| !v.is_null())
                    .cloned();
                return Some(Self {
                    source: SafetyRejectionSource::PromptFeedback,
                    block_reason: Some(block_reason.to_string()),
                    block_reason_message,
                    finish_reason: None,
                    finish_message: None,
                    safety_ratings,
                });
            }
        }

        if let Some(fr) = finish_reason
            .map(str::trim)
            .filter(|reason| is_safety_rejection_finish_reason(reason))
        {
            return Some(Self {
                source: SafetyRejectionSource::CandidateFinishReason,
                block_reason: None,
                block_reason_message: None,
                finish_reason: Some(fr.to_string()),
                finish_message: finish_message
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                safety_ratings: candidate_safety_ratings.filter(|v| !v.is_null()).cloned(),
            });
        }

        None
    }

    pub fn merge_from(&mut self, newer: Self) {
        if self.block_reason.is_none() {
            self.block_reason = newer.block_reason;
        }
        if self.block_reason_message.is_none() {
            self.block_reason_message = newer.block_reason_message;
        }
        if self.finish_reason.is_none() {
            self.finish_reason = newer.finish_reason;
        }
        if self.finish_message.is_none() {
            self.finish_message = newer.finish_message;
        }
        if self.safety_ratings.is_none() {
            self.safety_ratings = newer.safety_ratings;
        }
    }

    pub fn primary_reason(&self) -> &str {
        self.block_reason
            .as_deref()
            .or(self.finish_reason.as_deref())
            .unwrap_or("SAFETY")
    }

    /// 供下游人类与程序共同识别的结构化拒绝说明
    pub fn summary_message(&self) -> String {
        match self.source {
            SafetyRejectionSource::PromptFeedback => {
                let reason = self.block_reason.as_deref().unwrap_or("SAFETY");
                if let Some(msg) = self.block_reason_message.as_deref() {
                    format!(
                        "Request was blocked by safety policy (blockReason: {}): {}",
                        reason, msg
                    )
                } else {
                    format!(
                        "Request was blocked by safety policy (blockReason: {}).",
                        reason
                    )
                }
            }
            SafetyRejectionSource::CandidateFinishReason => {
                let reason = self.finish_reason.as_deref().unwrap_or("SAFETY");
                if let Some(msg) = self.finish_message.as_deref() {
                    format!(
                        "Content generation was blocked by safety policy (finishReason: {}): {}",
                        reason, msg
                    )
                } else {
                    format!(
                        "Content generation was blocked by safety policy (finishReason: {}).",
                        reason
                    )
                }
            }
        }
    }

    /// 保留完整上游安全诊断元数据（`blockReason`、`blockReasonMessage`、`finishReason`、`finishMessage`、`safetyRatings`）
    pub fn diagnostic_details(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("source".to_string(), json!(self.source.as_str()));
        if let Some(ref reason) = self.block_reason {
            map.insert("blockReason".to_string(), json!(reason));
        }
        if let Some(ref msg) = self.block_reason_message {
            map.insert("blockReasonMessage".to_string(), json!(msg));
        }
        if let Some(ref reason) = self.finish_reason {
            map.insert("finishReason".to_string(), json!(reason));
        }
        if let Some(ref msg) = self.finish_message {
            map.insert("finishMessage".to_string(), json!(msg));
        }
        if let Some(ref ratings) = self.safety_ratings {
            map.insert("safetyRatings".to_string(), ratings.clone());
        }
        Value::Object(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_extract_prompt_feedback_safety_without_candidates() {
        let payload = json!({
            "promptFeedback": {
                "blockReason": "SAFETY",
                "blockReasonMessage": "Prompt violated safety guidelines",
                "safetyRatings": [
                    { "category": "HARM_CATEGORY_DANGEROUS_CONTENT", "probability": "HIGH", "blocked": true }
                ]
            },
            "usageMetadata": { "promptTokenCount": 42, "totalTokenCount": 42 }
        });

        let rejection = GeminiSafetyRejection::extract_from_gemini_payload(&payload)
            .expect("must detect promptFeedback.blockReason=SAFETY");
        assert_eq!(rejection.source, SafetyRejectionSource::PromptFeedback);
        assert_eq!(rejection.block_reason.as_deref(), Some("SAFETY"));
        assert_eq!(
            rejection.block_reason_message.as_deref(),
            Some("Prompt violated safety guidelines")
        );
        assert!(rejection.safety_ratings.is_some());
        assert_eq!(rejection.primary_reason(), "SAFETY");
        assert!(rejection.summary_message().contains("blockReason: SAFETY"));
        assert!(rejection
            .summary_message()
            .contains("Prompt violated safety guidelines"));

        let details = rejection.diagnostic_details();
        assert_eq!(details["source"], "prompt_feedback");
        assert_eq!(details["blockReason"], "SAFETY");
        assert_eq!(
            details["blockReasonMessage"],
            "Prompt violated safety guidelines"
        );
        assert_eq!(
            details["safetyRatings"][0]["category"],
            "HARM_CATEGORY_DANGEROUS_CONTENT"
        );
    }

    #[test]
    fn test_empty_or_unspecified_prompt_feedback_is_not_rejection() {
        for payload in [
            json!({ "promptFeedback": {} }),
            json!({ "promptFeedback": { "blockReason": "BLOCK_REASON_UNSPECIFIED" } }),
            json!({ "promptFeedback": { "blockReason": "NONE" } }),
            json!({ "promptFeedback": { "blockReason": "   " } }),
            json!({ "candidates": [{ "finishReason": "STOP" }] }),
            json!({ "candidates": [{ "finishReason": "MAX_TOKENS" }] }),
        ] {
            assert!(
                GeminiSafetyRejection::extract_from_gemini_payload(&payload).is_none(),
                "must not misclassify non-rejection payload: {payload}"
            );
        }
    }

    #[test]
    fn test_all_safety_rejection_finish_reasons_detected() {
        for reason in [
            "SAFETY",
            "PROHIBITED_CONTENT",
            "BLOCKLIST",
            "RECITATION",
            "SPII",
            "IMAGE_SAFETY",
            "IMAGE_PROHIBITED_CONTENT",
            "IMAGE_RECITATION",
            "MODEL_ARMOR",
            "JAILBREAK",
            "safety",
        ] {
            assert!(
                is_safety_rejection_finish_reason(reason),
                "expected {reason} to be recognized as safety rejection"
            );
            let payload = json!({
                "candidates": [{
                    "finishReason": reason,
                    "finishMessage": format!("Blocked due to {reason}"),
                    "safetyRatings": [{ "category": "HARM_CATEGORY_HARASSMENT", "probability": "MEDIUM" }]
                }]
            });
            let rejection = GeminiSafetyRejection::extract_from_gemini_payload(&payload)
                .expect("must extract candidate safety rejection");
            assert_eq!(
                rejection.source,
                SafetyRejectionSource::CandidateFinishReason
            );
            assert_eq!(rejection.finish_reason.as_deref(), Some(reason));
            assert!(rejection
                .summary_message()
                .contains(&format!("finishReason: {reason}")));
            assert_eq!(rejection.diagnostic_details()["finishReason"], reason);
            assert!(rejection.diagnostic_details()["safetyRatings"].is_array());
        }
    }

    #[test]
    fn test_merge_preserves_prompt_feedback_and_candidate_metadata() {
        let mut first = GeminiSafetyRejection::extract_from_gemini_payload(&json!({
            "promptFeedback": {
                "blockReason": "SAFETY",
                "blockReasonMessage": "Blocked input"
            }
        }))
        .unwrap();
        let second = GeminiSafetyRejection::extract_from_gemini_payload(&json!({
            "candidates": [{
                "finishReason": "PROHIBITED_CONTENT",
                "finishMessage": "Prohibited output",
                "safetyRatings": [{ "category": "HARM_CATEGORY_HATE_SPEECH", "probability": "HIGH" }]
            }]
        }))
        .unwrap();

        first.merge_from(second);
        assert_eq!(first.source, SafetyRejectionSource::PromptFeedback);
        assert_eq!(first.block_reason.as_deref(), Some("SAFETY"));
        assert_eq!(first.block_reason_message.as_deref(), Some("Blocked input"));
        assert_eq!(first.finish_reason.as_deref(), Some("PROHIBITED_CONTENT"));
        assert_eq!(first.finish_message.as_deref(), Some("Prohibited output"));
        assert!(first.safety_ratings.is_some());
    }
}
