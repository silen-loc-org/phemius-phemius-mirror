use actix_web::web::Bytes;
use anyhow::Result;
use serde::{Deserialize, Serialize};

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

/// Builds a non-streaming request for the provider family that owns `model`.
///
/// Unknown model names fall back to `OpenAI` chat completions, which is the
/// dialect most gateways speak.
pub fn request(api: &str, model: &str, messages: &[ChatMessage]) -> (String, serde_json::Value) {
    if model.starts_with("gpt-") {
        let input = messages
            .iter()
            .map(|message| serde_json::json!({"role": message.role, "content": message.content}))
            .collect::<Vec<_>>();
        (
            format!("{api}/openai/v1/responses"),
            serde_json::json!({"model": model, "input": input}),
        )
    } else if model.starts_with("claude-") || model.starts_with("qwen") {
        (
            format!("{api}/anthropic/v1/messages"),
            serde_json::json!({"model": model, "max_tokens": 2048, "messages": messages}),
        )
    } else if model.starts_with("gemini-") {
        let contents = messages
            .iter()
            .map(|message| {
                serde_json::json!({
                    "role": if message.role == "assistant" { "model" } else { "user" },
                    "parts": [{"text": message.content}],
                })
            })
            .collect::<Vec<_>>();
        (
            format!("{api}/google/v1beta/models/{model}:generateContent"),
            serde_json::json!({"contents": contents}),
        )
    } else {
        (
            format!("{api}/openai/v1/chat/completions"),
            serde_json::json!({"model": model, "messages": messages}),
        )
    }
}

/// As [`request`], but asking the provider to stream its reply.
///
/// Gemini enables streaming through the URL suffix instead of a body field,
/// so `stream` is removed again for that family.
pub fn stream_request(
    api: &str,
    model: &str,
    messages: &[ChatMessage],
) -> (String, serde_json::Value) {
    let (mut url, mut payload) = request(api, model, messages);
    payload["stream"] = serde_json::Value::Bool(true);
    if model.starts_with("gemini-") {
        url = url.replace(":generateContent", ":streamGenerateContent?alt=sse");
        payload
            .as_object_mut()
            .map(|object| object.remove("stream"));
    }
    (url, payload)
}

/// Extracts the reply text from a non-streaming response of any provider.
pub fn response_text(response: &serde_json::Value) -> Option<String> {
    if let Some(text) = response
        .pointer("/choices/0/message/content")
        .and_then(serde_json::Value::as_str)
    {
        return Some(text.to_string());
    }
    if let Some(items) = response.get("output").and_then(serde_json::Value::as_array) {
        let text = items
            .iter()
            .flat_map(|item| {
                item.get("content")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
            })
            .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join("");
        if !text.is_empty() {
            return Some(text);
        }
    }
    for pointer in ["/content", "/candidates/0/content/parts"] {
        if let Some(parts) = response
            .pointer(pointer)
            .and_then(serde_json::Value::as_array)
        {
            let text = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    response
        .pointer("/choices/0/message/content/0/text")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// Formats one server-sent event frame.
pub fn sse_event(event: &str, data: &serde_json::Value) -> Bytes {
    Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
}

/// Locates the next frame boundary as `(frame end, delimiter length)`.
///
/// Bytes may arrive split across chunks, so the caller keeps the leftover
/// buffer and retries. Both `\n\n` and `\r\n\r\n` delimiters are accepted,
/// and whichever appears first wins.
pub fn find_sse_frame_end(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer.windows(2).position(|window| window == b"\n\n");
    let crlf = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| (position, 4));
    match (lf, crlf) {
        (Some(lf), Some((crlf, 4))) if crlf < lf => Some((crlf, 4)),
        (Some(lf), _) => Some((lf, 2)),
        (None, crlf) => crlf,
    }
}

/// Pulls the `data:` payload out of a frame, skipping the terminator marker.
pub fn sse_frame_data(frame: &[u8]) -> Option<String> {
    let frame = String::from_utf8_lossy(frame);
    let data = frame
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|line| line.strip_prefix(' ').unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    (!data.is_empty() && data != "[DONE]").then_some(data)
}

/// Extracts an incremental token from a streamed provider event.
pub fn stream_delta(model: &str, data: &str) -> Option<String> {
    let event = serde_json::from_str::<serde_json::Value>(data).ok()?;
    let text = if model.starts_with("gpt-") {
        event.get("delta").and_then(serde_json::Value::as_str)
    } else if model.starts_with("claude-") || model.starts_with("qwen") {
        event
            .pointer("/delta/text")
            .and_then(serde_json::Value::as_str)
    } else if model.starts_with("gemini-") {
        event
            .pointer("/candidates/0/content/parts/0/text")
            .and_then(serde_json::Value::as_str)
    } else {
        event
            .pointer("/choices/0/delta/content")
            .and_then(serde_json::Value::as_str)
    };
    text.filter(|text| !text.is_empty()).map(str::to_string)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inference_models_use_their_api_family_and_parse_text() {
        let messages = vec![
            ChatMessage {
                role: "user".to_string(),
                content: "Hi".to_string(),
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "Hello".to_string(),
            },
            ChatMessage {
                role: "user".to_string(),
                content: "Again".to_string(),
            },
        ];

        let (url, payload) = request("https://example.test/inference", "kimi-k2.6", &messages);
        assert_eq!(
            url,
            "https://example.test/inference/openai/v1/chat/completions"
        );
        assert_eq!(payload["messages"].as_array().map(Vec::len), Some(3));

        let (url, payload) = request("https://example.test/inference", "gpt-5.5", &messages);
        assert_eq!(url, "https://example.test/inference/openai/v1/responses");
        assert_eq!(payload["input"].as_array().map(Vec::len), Some(3));

        let (url, payload) = request(
            "https://example.test/inference",
            "claude-sonnet-4-6",
            &messages,
        );
        assert_eq!(url, "https://example.test/inference/anthropic/v1/messages");
        assert_eq!(payload["max_tokens"], 2048);

        let (url, payload) = request(
            "https://example.test/inference",
            "gemini-3.1-pro",
            &messages,
        );
        assert_eq!(
            url,
            "https://example.test/inference/google/v1beta/models/gemini-3.1-pro:generateContent"
        );
        assert_eq!(payload["contents"][1]["role"], "model");

        let openai = serde_json::json!({"choices": [{"message": {"content": "OpenAI reply"}}]});
        let anthropic = serde_json::json!({"content": [{"type": "text", "text": "Claude reply"}]});
        let gemini =
            serde_json::json!({"candidates": [{"content": {"parts": [{"text": "Gemini reply"}]}}]});
        assert_eq!(response_text(&openai).as_deref(), Some("OpenAI reply"));
        assert_eq!(response_text(&anthropic).as_deref(), Some("Claude reply"));
        assert_eq!(response_text(&gemini).as_deref(), Some("Gemini reply"));
    }

    #[test]
    fn inference_stream_requests_enable_provider_streaming_and_parse_deltas() {
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            content: "Hi".to_string(),
        }];
        let (_, openai) = stream_request("https://example.test/inference", "kimi-k2.6", &messages);
        assert_eq!(openai["stream"], true);
        assert_eq!(
            stream_delta(
                "kimi-k2.6",
                r#"{"choices":[{"delta":{"content":"Hello"}}]}"#
            )
            .as_deref(),
            Some("Hello")
        );

        let (url, gemini) = stream_request(
            "https://example.test/inference",
            "gemini-3.1-pro",
            &messages,
        );
        assert!(url.ends_with(":streamGenerateContent?alt=sse"));
        assert!(gemini.get("stream").is_none());
        assert_eq!(
            stream_delta(
                "claude-sonnet-4-6",
                r#"{"type":"content_block_delta","delta":{"text":"world"}}"#
            )
            .as_deref(),
            Some("world")
        );
    }

    #[test]
    fn frames_are_split_on_both_line_feed_delimiters() {
        let (frame_end, delimiter_len) =
            find_sse_frame_end(b"data: a\n\ndata: b").expect("find LF-delimited frame");
        assert_eq!((frame_end, delimiter_len), (7, 2));

        let (frame_end, delimiter_len) =
            find_sse_frame_end(b"data: a\r\n\r\nrest").expect("find CRLF-delimited frame");
        assert_eq!((frame_end, delimiter_len), (7, 4));

        assert!(find_sse_frame_end(b"data: a").is_none());
        assert_eq!(sse_frame_data(b"data: hello").as_deref(), Some("hello"));
        assert!(sse_frame_data(b"data: [DONE]").is_none());
    }

    #[test]
    fn turns_must_end_with_a_user_message() {
        let user = ChatMessage {
            role: "user".to_string(),
            content: "Hi".to_string(),
        };
        assert!(validate_turn(std::slice::from_ref(&user)).is_ok());
        assert!(validate_turn(&[]).is_err());

        let assistant_last = ChatMessage {
            role: "assistant".to_string(),
            content: "Hello".to_string(),
        };
        assert!(validate_turn(&[user.clone(), assistant_last]).is_err());
        assert!(
            validate_turn(&[
                user,
                ChatMessage {
                    role: "system".to_string(),
                    content: "x".to_string()
                }
            ])
            .is_err()
        );
    }
}
