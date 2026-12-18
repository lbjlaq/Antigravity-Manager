//! Shared upstream HTTP & SSE wire helpers for built-in provider pools.

use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::Value;
use std::pin::Pin;
use std::time::Duration;

pub(super) const MAX_SSE_FRAME_BYTES: usize = 24 * 1024 * 1024;

pub type CanonicalStream = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

pub enum CanonicalReply {
    Json(Value),
    Stream(CanonicalStream),
}

#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
    pub retry_after: Option<String>,
    pub openai_body: Option<Value>,
    pub request_id: Option<String>,
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
            openai_body: None,
            request_id: None,
        }
    }
}

pub(super) fn sse_frames(response: reqwest::Response) -> impl Stream<Item = Result<String, String>> {
    async_stream::try_stream! {
        let mut upstream = response.bytes_stream();
        let mut pending = Vec::<u8>::new();
        let mut data = String::new();
        while let Some(chunk) = upstream.next().await {
            let chunk = chunk.map_err(|e| e.without_url().to_string())?;
            if pending.len() + data.len() + chunk.len() > MAX_SSE_FRAME_BYTES {
                Err("Upstream SSE frame exceeded 24 MiB".to_string())?;
            }
            pending.extend_from_slice(&chunk);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = pending.drain(..=end).collect();
                let line = std::str::from_utf8(&line).map_err(|_| "Invalid UTF-8 in upstream SSE".to_string())?
                    .trim_end_matches(['\r', '\n']);
                if let Some(value) = line.strip_prefix("data:") {
                    if !data.is_empty() { data.push('\n'); }
                    data.push_str(value.strip_prefix(' ').unwrap_or(value));
                } else if line.is_empty() && !data.is_empty() {
                    yield std::mem::take(&mut data);
                }
            }
        }
    }
}

pub(super) fn api_client(timeout: Duration) -> Result<reqwest::Client, ApiError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout.min(Duration::from_secs(
            crate::proxy::get_upload_timeout_config().connect_secs.max(1),
        )))
        .timeout(timeout)
        .build()
        .map_err(|_| ApiError::new(500, "Could not create API account client"))
}
