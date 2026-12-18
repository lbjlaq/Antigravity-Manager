//! Protocol-independent execution for configured text-model sources.
use crate::proxy::api_accounts::{ApiBackend, RoutedAccount};
use crate::proxy::upstream::openai_compatible::{self, ApiError, CanonicalReply};
use axum::http::HeaderMap;
use serde_json::Value;
use std::collections::HashSet;

pub(crate) async fn execute(
    account: &RoutedAccount,
    headers: &HeaderMap,
    model: &str,
    mut canonical: Value,
    stream: bool,
    timeout_secs: u64,
    allowed_accounts: Option<&HashSet<String>>,
) -> Result<(Option<String>, CanonicalReply), ApiError> {
    let request = if canonical.get("request").is_some() {
        canonical.get_mut("request").expect("request exists")
    } else {
        &mut canonical
    };
    crate::proxy::mappers::common_utils::sanitize_gemini_payload_inline_data(request);
    crate::proxy::mappers::prompt_sanitizer::PromptSanitizer::sanitize_gemini_payload(request);
    super::InboundThinkingPipeline::align_google_request_prefix_topology_with_model(
        request, model, None,
    );
    let timeout_secs = super::budget::remaining_secs()
        .unwrap_or(timeout_secs)
        .min(timeout_secs)
        .max(1);
    match &account.backend {
        ApiBackend::Codex => {
            let (account_id, reply) = crate::proxy::upstream::codex::send(
                headers,
                model,
                &canonical,
                stream,
                timeout_secs,
                allowed_accounts,
            )
            .await?;
            Ok((Some(account_id), reply))
        }
        ApiBackend::Freepi => {
            let (account_id, reply) = crate::proxy::upstream::freepi::send(
                headers,
                model,
                &canonical,
                stream,
                timeout_secs,
                allowed_accounts,
            )
            .await?;
            Ok((Some(account_id), reply))
        }
        ApiBackend::Qwen => {
            let (account_id, reply) = crate::proxy::upstream::qwen::send(
                headers,
                model,
                &canonical,
                stream,
                timeout_secs,
                allowed_accounts,
            )
            .await?;
            Ok((Some(account_id), reply))
        }
        ApiBackend::Workbuddy => {
            let (account_id, reply) = crate::proxy::upstream::workbuddy::send(
                headers,
                model,
                &canonical,
                stream,
                timeout_secs,
                allowed_accounts,
            )
            .await?;
            Ok((Some(account_id), reply))
        }
        ApiBackend::Zcode => {
            let (account_id, reply) = crate::proxy::upstream::zcode::send(
                headers,
                model,
                &canonical,
                stream,
                timeout_secs,
                allowed_accounts,
            )
            .await?;
            Ok((Some(account_id), reply))
        }
    }
}
