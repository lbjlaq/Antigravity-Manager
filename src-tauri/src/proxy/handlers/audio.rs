use axum::{
    extract::{Multipart, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::proxy::{
    audio::{extract_transcription_text, resolve_transcription_model, AudioProcessor},
    server::AppState,
};

struct PreparedAudioTranscription {
    raw_model: String,
    resolved_model: String,
    gemini_request: Value,
}

enum PreparedAudioOutcome {
    Ready(PreparedAudioTranscription),
    Reject(Response),
}

fn openai_audio_error_response(
    status: StatusCode,
    error_type: &str,
    code: &str,
    message: impl Into<String>,
    account_email: Option<&str>,
    mapped_model: Option<&str>,
) -> Response {
    let mut response = (
        status,
        Json(json!({
            "error": {
                "message": message.into(),
                "type": error_type,
                "code": code,
            }
        })),
    )
        .into_response();

    if let Some(email) = account_email.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(val) = HeaderValue::from_str(email) {
            response.headers_mut().insert("X-Account-Email", val);
        }
    }
    if let Some(model) = mapped_model.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(val) = HeaderValue::from_str(model) {
            response.headers_mut().insert("X-Mapped-Model", val);
        }
    }
    response
}

async fn prepare_audio_transcription_request(
    custom_mapping: &RwLock<HashMap<String, String>>,
    mut multipart: Multipart,
) -> PreparedAudioOutcome {
    let mut audio_data: Option<Vec<u8>> = None;
    let mut filename: Option<String> = None;
    let mut raw_model = String::new();
    let mut prompt = "Generate a transcript of the speech.".to_string();

    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(e) => {
                return PreparedAudioOutcome::Reject(openai_audio_error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_multipart",
                    format!("解析表单失败: {}", e),
                    None,
                    None,
                ));
            }
        };
        let name = field.name().unwrap_or("").to_string();

        match name.as_str() {
            "file" => {
                filename = field.file_name().map(|s| s.to_string());
                match field.bytes().await {
                    Ok(bytes) => audio_data = Some(bytes.to_vec()),
                    Err(e) => {
                        return PreparedAudioOutcome::Reject(openai_audio_error_response(
                            StatusCode::BAD_REQUEST,
                            "invalid_request_error",
                            "invalid_file",
                            format!("读取文件失败: {}", e),
                            None,
                            None,
                        ));
                    }
                }
            }
            "model" => {
                if let Ok(val) = field.text().await {
                    raw_model = val;
                }
            }
            "prompt" => {
                if let Ok(val) = field.text().await {
                    if !val.trim().is_empty() {
                        prompt = val;
                    }
                }
            }
            _ => {}
        }
    }

    let resolved_model = {
        let guard = custom_mapping.read().await;
        resolve_transcription_model(&raw_model, &guard)
    };
    let resolved_model = match resolved_model {
        Ok(model) => model,
        Err(msg) => {
            return PreparedAudioOutcome::Reject(openai_audio_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "model_not_supported",
                msg,
                None,
                None,
            ));
        }
    };

    let Some(audio_bytes) = audio_data else {
        return PreparedAudioOutcome::Reject(openai_audio_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "missing_file",
            "缺少音频文件",
            None,
            Some(&resolved_model),
        ));
    };

    let Some(file_name) = filename else {
        return PreparedAudioOutcome::Reject(openai_audio_error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "missing_filename",
            "无法获取文件名",
            None,
            Some(&resolved_model),
        ));
    };

    info!(
        "收到音频转录请求: 文件={}, 大小={} bytes, raw_model={}, resolved_model={}",
        file_name,
        audio_bytes.len(),
        if raw_model.trim().is_empty() {
            "<default>"
        } else {
            raw_model.trim()
        },
        resolved_model
    );

    let mime_type = match AudioProcessor::detect_mime_type(&file_name) {
        Ok(mime) => mime,
        Err(e) => {
            return PreparedAudioOutcome::Reject(openai_audio_error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "unsupported_audio_format",
                e,
                None,
                Some(&resolved_model),
            ));
        }
    };

    if AudioProcessor::exceeds_size_limit(audio_bytes.len()) {
        let size_mb = audio_bytes.len() as f64 / (1024.0 * 1024.0);
        return PreparedAudioOutcome::Reject(openai_audio_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_request_error",
            "audio_too_large",
            format!(
                "音频文件过大 ({:.1} MB)。最大支持 15 MB (约 16 分钟 MP3)。建议: 1) 压缩音频质量 2) 分段上传",
                size_mb
            ),
            None,
            Some(&resolved_model),
        ));
    }

    debug!("使用 Inline Data 方式处理");
    let base64_audio = AudioProcessor::encode_to_base64(&audio_bytes);

    let gemini_request = json!({
        "contents": [{
            "role": "user",
            "parts": [
                {"text": prompt},
                {
                    "inlineData": {
                        "mimeType": mime_type,
                        "data": base64_audio
                    }
                }
            ]
        }]
    });

    PreparedAudioOutcome::Ready(PreparedAudioTranscription {
        raw_model,
        resolved_model,
        gemini_request,
    })
}

/// 处理音频转录请求 (OpenAI Whisper API 兼容)
pub async fn handle_audio_transcription(
    State(state): State<AppState>,
    user_identity: Option<
        axum::extract::Extension<crate::proxy::middleware::auth::UserTokenIdentity>,
    >,
    multipart: Multipart,
) -> Response {
    let PreparedAudioTranscription {
        raw_model,
        resolved_model,
        gemini_request,
    } = match prepare_audio_transcription_request(&state.custom_mapping, multipart).await {
        PreparedAudioOutcome::Ready(prepared) => prepared,
        PreparedAudioOutcome::Reject(err_resp) => return err_resp,
    };

    if let Some(ext) = user_identity.as_ref() {
        let req_model = if raw_model.trim().is_empty() {
            resolved_model.as_str()
        } else {
            raw_model.trim()
        };
        if !ext.0.allows_model_request(req_model, Some(&resolved_model)) {
            return openai_audio_error_response(
                StatusCode::FORBIDDEN,
                "permission_error",
                "model_not_allowed",
                format!("Model '{}' is not permitted for this API token", req_model),
                Some("token model restricted"),
                Some(&resolved_model),
            );
        }
    }

    let allowed_accounts = user_identity
        .as_ref()
        .and_then(|id| id.allowed_accounts())
        .cloned();
    let token_manager = state.token_manager;
    let upstream = state.upstream.clone();
    let pool_size = token_manager.len().max(1);
    let max_attempts = crate::proxy::pipeline::rotation::calculate_max_retry_attempts(pool_size);
    let mut attempted_accounts = HashSet::new();
    let mut force_rotate = false;
    let mut last_email: Option<String> = None;
    let mut last_status = StatusCode::SERVICE_UNAVAILABLE;
    let mut last_error = "No available accounts for audio transcription".to_string();

    for attempt in 0..max_attempts {
        let (access_token, project_id, email, account_id, _wait_ms) = match token_manager
            .get_token_scoped(
                "text",
                force_rotate,
                None,
                &resolved_model,
                &attempted_accounts,
                allowed_accounts.as_ref(),
            )
            .await
        {
            Ok(creds) => creds,
            Err(e) => {
                last_status = StatusCode::SERVICE_UNAVAILABLE;
                last_error = e;
                break;
            }
        };

        last_email = Some(email.clone());
        info!(
            "音频转录尝试 {}/{}: 使用账号 {}, 模型={}",
            attempt + 1,
            max_attempts,
            email,
            resolved_model
        );

        let wrapped_body = json!({
            "project": project_id,
            "requestId": format!("audio-{}", Uuid::new_v4()),
            "request": gemini_request.clone(),
            "model": resolved_model,
            "userAgent": "antigravity",
            "requestType": "text"
        });

        let response = match upstream
            .call_v1_internal(
                "generateContent",
                &access_token,
                wrapped_body,
                None,
                Some(account_id.as_str()),
            )
            .await
        {
            Ok(call_result) => call_result.response,
            Err(e) => {
                let clean = crate::proxy::upstream::client::strip_internal_markers(&e);
                let terminal = crate::proxy::pipeline::terminal::classify(&e);
                last_status = terminal
                    .map(|t| t.disposition().status)
                    .unwrap_or(StatusCode::BAD_GATEWAY);
                last_error = format!("上游请求失败: {}", clean);
                if terminal.is_none() {
                    token_manager.mark_account_transient_failure(&account_id, 30, &e);
                }
                if attempt + 1 < max_attempts
                    && !terminal.is_some_and(|t| t.disposition().stop_rotation)
                    && !matches!(
                        last_status,
                        StatusCode::GATEWAY_TIMEOUT | StatusCode::REQUEST_TIMEOUT
                    )
                {
                    crate::proxy::pipeline::rotation::record_attempted_account(
                        &mut attempted_accounts,
                        &account_id,
                        pool_size,
                        &mut force_rotate,
                    );
                    continue;
                }
                break;
            }
        };

        let status = response.status();
        if !status.is_success() {
            let status_code = status.as_u16();
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let error_text = response
                .text()
                .await
                .unwrap_or_else(|_| "Unknown error".to_string());
            let retry_delay_ms = crate::proxy::upstream::retry::parse_retry_delay_with_source(
                &error_text,
                retry_after.as_deref(),
            )
            .map(|d| d.actual_wait_ms());

            let classification = crate::proxy::pipeline::UpstreamClassification::classify(
                status_code,
                &error_text,
                retry_after.as_deref(),
            );
            if classification.should_lock_account_on_attempt(
                status_code,
                &error_text,
                retry_after.as_deref(),
                attempt,
            ) {
                let needs_refresh = token_manager
                    .mark_rate_limited_fast(
                        &email,
                        status_code,
                        retry_after.as_deref(),
                        &error_text,
                        Some(&resolved_model),
                    )
                    .await;
                if needs_refresh {
                    token_manager
                        .refresh_quota_lock_after_fast_mark(&email, Some(&resolved_model))
                        .await;
                }
            }

            last_status = match status_code {
                400 | 404 | 413 | 429 | 503 => status,
                529 => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::BAD_GATEWAY,
            };
            last_error = format!("Gemini API 错误 (HTTP {}): {}", status_code, error_text);

            if attempt + 1 < max_attempts
                && matches!(status_code, 401 | 403 | 429 | 500 | 502 | 503 | 504 | 529)
            {
                crate::proxy::pipeline::rotation::record_attempted_account(
                    &mut attempted_accounts,
                    &account_id,
                    pool_size,
                    &mut force_rotate,
                );
                let wait_ms = if pool_size > 1 && attempt + 1 < pool_size {
                    50
                } else {
                    retry_delay_ms.unwrap_or(1000).clamp(200, 15_000)
                };
                warn!(
                    "[Audio] 上游返回 HTTP {}，等待 {}ms 后重试 ({}/{})",
                    status_code,
                    wait_ms,
                    attempt + 1,
                    max_attempts
                );
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }
            break;
        }

        let result: Value = match response.json().await {
            Ok(v) => v,
            Err(e) => {
                last_status = StatusCode::BAD_GATEWAY;
                last_error = format!("解析响应失败: {}", e);
                break;
            }
        };

        let inner_response = result.get("response").unwrap_or(&result);
        match extract_transcription_text(inner_response) {
            Ok(text) => {
                token_manager.mark_account_success(&account_id);
                info!("音频转录完成，返回 {} 字符", text.len());
                return (
                    StatusCode::OK,
                    [
                        ("X-Account-Email", email.as_str()),
                        ("X-Mapped-Model", resolved_model.as_str()),
                    ],
                    Json(json!({
                        "text": text
                    })),
                )
                    .into_response();
            }
            Err(msg) => {
                last_status = StatusCode::BAD_GATEWAY;
                last_error = msg;
                if attempt + 1 < max_attempts && pool_size > 1 {
                    crate::proxy::pipeline::rotation::record_attempted_account(
                        &mut attempted_accounts,
                        &account_id,
                        pool_size,
                        &mut force_rotate,
                    );
                    continue;
                }
                break;
            }
        }
    }

    openai_audio_error_response(
        last_status,
        "upstream_error",
        "transcription_failed",
        last_error,
        last_email.as_deref(),
        Some(&resolved_model),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request, routing::post, Router};
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn test_prepare_handler(
        State(custom_mapping): State<Arc<RwLock<HashMap<String, String>>>>,
        multipart: Multipart,
    ) -> Response {
        match prepare_audio_transcription_request(&custom_mapping, multipart).await {
            PreparedAudioOutcome::Ready(prepared) => (
                StatusCode::OK,
                Json(json!({
                    "resolved_model": prepared.resolved_model,
                    "gemini_request": prepared.gemini_request,
                })),
            )
                .into_response(),
            PreparedAudioOutcome::Reject(resp) => resp,
        }
    }

    fn build_multipart_request(model: &str) -> Request<Body> {
        let boundary = "----agAudioTestBoundary";
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(b"RIFF\x24\x00\x00\x00WAVEfmt ");
        body.extend_from_slice(
            format!(
                "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n--{boundary}--\r\n"
            )
            .as_bytes(),
        );

        Request::builder()
            .method("POST")
            .uri("/v1/audio/transcriptions")
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap()
    }

    #[tokio::test]
    async fn prepare_audio_transcription_validates_model_and_sets_user_role() {
        let app = Router::new()
            .route("/v1/audio/transcriptions", post(test_prepare_handler))
            .with_state(Arc::new(RwLock::new(HashMap::new())));

        let ok_resp = app
            .clone()
            .oneshot(build_multipart_request("whisper-1"))
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let ok_bytes = axum::body::to_bytes(ok_resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let ok_json: Value = serde_json::from_slice(&ok_bytes).unwrap();
        assert_eq!(
            ok_json["resolved_model"],
            crate::proxy::audio::DEFAULT_TRANSCRIPTION_MODEL
        );
        assert_eq!(ok_json["gemini_request"]["contents"][0]["role"], "user");

        let bad_resp = app
            .oneshot(build_multipart_request("gemini-2.5-flash-lite"))
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
        let bad_bytes = axum::body::to_bytes(bad_resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let bad_json: Value = serde_json::from_slice(&bad_bytes).unwrap();
        assert_eq!(bad_json["error"]["code"], "model_not_supported");
    }
}
