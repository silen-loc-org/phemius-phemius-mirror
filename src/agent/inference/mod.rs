//! Provider-independent inference client and helpers.

mod request;
mod response;
mod stream;
#[cfg(test)]
mod tests;

use actix_web::web::Bytes;
use anyhow::Result;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;

/// One message in a chat transcript, shared by the chat and genre features.
#[derive(Clone, Deserialize, Serialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

/// HTTP client for the configured inference gateway.
///
/// The gateway speaks several provider dialects behind one URL, so the model
/// name decides the request shape; see [`request`].
pub struct InferenceClient {
    pub http: reqwest::Client,
    pub api: String,
}

/// A stream of text deltas from an inference provider.
pub type TextStream = Pin<Box<dyn Stream<Item = Result<String>> + Send>>;

impl InferenceClient {
    pub fn new(api: String, api_key: Option<&str>) -> Result<Self> {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(key) = api_key {
            headers.insert(
                reqwest::header::AUTHORIZATION,
                reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))?,
            );
        }
        Ok(Self {
            http: reqwest::Client::builder()
                .default_headers(headers)
                .timeout(std::time::Duration::from_secs(90))
                .build()?,
            api,
        })
    }

    /// Whether an inference endpoint was configured at all.
    pub fn configured(&self) -> bool {
        !self.api.is_empty()
    }
}
/// Formats one unnamed SSE event carrying an HTML fragment.
pub fn sse_data_event(data: &str) -> Bytes {
    let normalized = data.replace("\r\n", "\n").replace('\r', "\n");
    let mut frame = String::with_capacity(normalized.len() + 8);
    for line in normalized.split('\n') {
        frame.push_str("data: ");
        frame.push_str(line);
        frame.push('\n');
    }
    frame.push('\n');
    Bytes::from(frame)
}
/// Validates a chat turn before it is forwarded upstream.
pub fn validate_turn(messages: &[ChatMessage]) -> std::result::Result<(), &'static str> {
    if messages.is_empty()
        || messages.len() > 40
        || messages.last().is_none_or(|message| message.role != "user")
        || messages.iter().any(|message| {
            !matches!(message.role.as_str(), "user" | "assistant")
                || message.content.trim().is_empty()
                || message.content.len() > 10_000
        })
    {
        return Err("Send up to 40 non-empty user and assistant messages, with your message last.");
    }
    Ok(())
}

pub use request::request;
#[cfg(test)]
pub(super) use request::{StreamFormat, streaming_request};
pub use response::response_text;
pub use stream::stream;
#[cfg(test)]
pub(super) use stream::{read_sse_line, read_stream_event};
