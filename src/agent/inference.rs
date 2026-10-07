use actix_web::web::Bytes;
use anyhow::{Context, Result};
use futures_util::{Stream, StreamExt};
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

#[derive(Clone, Copy)]
enum StreamFormat {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Gemini,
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
        // Anthropic keeps instructions out of the transcript: system messages
        // become the top-level `system` field instead.
        let (system, turns) = messages
            .iter()
            .enumerate()
            .partition::<Vec<_>, _>(|(_, message)| message.role == "system");
        let system = system
            .iter()
            .map(|(_, message)| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let turns = turns
            .iter()
            .map(|(_, message)| serde_json::json!({"role": message.role, "content": message.content}))
            .collect::<Vec<_>>();
        let mut payload =
            serde_json::json!({"model": model, "max_tokens": 2048, "messages": turns});
        if !system.is_empty() {
            payload["system"] = serde_json::Value::String(system);
        }
        (format!("{api}/anthropic/v1/messages"), payload)
    } else if model.starts_with("gemini-") {
        let (system, contents) = messages
            .iter()
            .enumerate()
            .partition::<Vec<_>, _>(|(_, message)| message.role == "system");
        let contents = contents
            .iter()
            .map(|(_, message)| {
                serde_json::json!({
                    "role": if message.role == "assistant" { "model" } else { "user" },
                    "parts": [{"text": message.content}],
                })
            })
            .collect::<Vec<_>>();
        let mut payload = serde_json::json!({"contents": contents});
        if !system.is_empty() {
            let system = system
                .iter()
                .map(|(_, message)| message.content.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            payload["system_instruction"] = serde_json::json!({"parts": [{"text": system}]});
        }
        (
            format!("{api}/google/v1beta/models/{model}:generateContent"),
            payload,
        )
    } else {
        (
            format!("{api}/openai/v1/chat/completions"),
            serde_json::json!({"model": model, "messages": messages}),
        )
    }
}

/// Starts a streaming completion for the provider family that owns `model`.
pub async fn stream(
    client: &InferenceClient,
    model: &str,
    messages: &[ChatMessage],
) -> Result<TextStream> {
    let (url, payload, format) = streaming_request(&client.api, model, messages);
    let response = client
        .http
        .post(url)
        .json(&payload)
        .send()
        .await?
        .error_for_status()?;

    Ok(read_text_stream(response.bytes_stream(), format))
}

fn streaming_request(
    api: &str,
    model: &str,
    messages: &[ChatMessage],
) -> (String, serde_json::Value, StreamFormat) {
    let (mut url, mut payload) = request(api, model, messages);
    let format = if model.starts_with("gpt-") {
        payload["stream"] = serde_json::Value::Bool(true);
        StreamFormat::OpenAiResponses
    } else if model.starts_with("claude-") || model.starts_with("qwen") {
        payload["stream"] = serde_json::Value::Bool(true);
        StreamFormat::Anthropic
    } else if model.starts_with("gemini-") {
        url = url.replace(":generateContent", ":streamGenerateContent?alt=sse");
        StreamFormat::Gemini
    } else {
        payload["stream"] = serde_json::Value::Bool(true);
        StreamFormat::OpenAiChat
    };
    (url, payload, format)
}

fn read_text_stream<S, B>(body: S, format: StreamFormat) -> TextStream
where
    S: Stream<Item = std::result::Result<B, reqwest::Error>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
{
    Box::pin(async_stream::try_stream! {
        let mut body = Box::pin(body);
        let mut bytes = Vec::new();
        let mut event_data = String::new();

        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(chunk?.as_ref());
            while let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') {
                let line: Vec<_> = bytes.drain(..=newline).collect();
                if let Some(text) = read_sse_line(&line[..line.len() - 1], &mut event_data, format)? {
                    yield text;
                }
            }
        }

        if !bytes.is_empty()
        {
            match read_sse_line(&bytes, &mut event_data, format)? {
                Some(text) => yield text,
                None => {},
            }
        }
        if !event_data.is_empty()
        {
            match read_stream_event(&event_data, format)? {
                Some(text) => yield text,
                None => {},
            }
        }
    })
}

fn read_sse_line(
    line: &[u8],
    event_data: &mut String,
    format: StreamFormat,
) -> Result<Option<String>> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.is_empty() {
        if event_data.is_empty() {
            return Ok(None);
        }
        return read_stream_event(&std::mem::take(event_data), format);
    }

    let Some(data) = line.strip_prefix(b"data:") else {
        return Ok(None);
    };
    let data = data.strip_prefix(b" ").unwrap_or(data);
    let data = std::str::from_utf8(data).context("inference stream contained invalid UTF-8")?;
    if !event_data.is_empty() {
        event_data.push('\n');
    }
    event_data.push_str(data);
    Ok(None)
}

fn read_stream_event(data: &str, format: StreamFormat) -> Result<Option<String>> {
    if data == "[DONE]" {
        return Ok(None);
    }
    let event: serde_json::Value =
        serde_json::from_str(data).context("inference stream returned invalid JSON")?;
    if let Some(message) = event
        .pointer("/error/message")
        .or_else(|| event.pointer("/response/error/message"))
        .and_then(serde_json::Value::as_str)
    {
        anyhow::bail!("inference stream failed: {message}");
    }

    let text = match format {
        StreamFormat::OpenAiChat => event
            .pointer("/choices/0/delta/content")
            .and_then(content_text),
        StreamFormat::OpenAiResponses => (event.get("type").and_then(serde_json::Value::as_str)
            == Some("response.output_text.delta"))
        .then(|| event.get("delta").and_then(serde_json::Value::as_str))
        .flatten()
        .map(str::to_string),
        StreamFormat::Anthropic => (event.get("type").and_then(serde_json::Value::as_str)
            == Some("content_block_delta"))
        .then(|| {
            event
                .pointer("/delta/text")
                .and_then(serde_json::Value::as_str)
        })
        .flatten()
        .map(str::to_string),
        StreamFormat::Gemini => response_text(&event),
    };
    Ok(text.filter(|text| !text.is_empty()))
}

fn content_text(content: &serde_json::Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_string());
    }
    let text = content
        .as_array()?
        .iter()
        .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
        .collect::<String>();
    (!text.is_empty()).then_some(text)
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
    fn system_messages_leave_the_transcript_in_the_dialects_that_require_it() {
        let messages = vec![
            ChatMessage {
                role: "system".to_string(),
                content: "Be brief.".to_string(),
            },
            ChatMessage {
                role: "user".to_string(),
                content: "Hi".to_string(),
            },
        ];

        let (_, payload) = request(
            "https://example.test/inference",
            "claude-sonnet-4-6",
            &messages,
        );
        assert_eq!(payload["system"], "Be brief.");
        assert_eq!(payload["messages"].as_array().map(Vec::len), Some(1));

        let (_, payload) = request(
            "https://example.test/inference",
            "gemini-3.1-pro",
            &messages,
        );
        assert_eq!(
            payload["system_instruction"]["parts"][0]["text"],
            "Be brief."
        );
        assert_eq!(payload["contents"].as_array().map(Vec::len), Some(1));

        // The OpenAI families keep the system message in the transcript.
        let (_, payload) = request("https://example.test/inference", "gpt-5.5", &messages);
        assert_eq!(payload["input"].as_array().map(Vec::len), Some(2));
        assert_eq!(payload["input"][0]["role"], "system");
    }

    #[test]
    fn streaming_requests_use_each_providers_streaming_endpoint() {
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            content: "Hi".to_string(),
        }];

        let (url, payload, format) =
            streaming_request("https://example.test/inference", "kimi-k2.6", &messages);
        assert!(url.ends_with("/openai/v1/chat/completions"));
        assert_eq!(payload["stream"], true);
        assert!(matches!(format, StreamFormat::OpenAiChat));

        let (url, payload, format) =
            streaming_request("https://example.test/inference", "gpt-5.5", &messages);
        assert!(url.ends_with("/openai/v1/responses"));
        assert_eq!(payload["stream"], true);
        assert!(matches!(format, StreamFormat::OpenAiResponses));

        let (url, payload, format) = streaming_request(
            "https://example.test/inference",
            "claude-sonnet-4-6",
            &messages,
        );
        assert!(url.ends_with("/anthropic/v1/messages"));
        assert_eq!(payload["stream"], true);
        assert!(matches!(format, StreamFormat::Anthropic));

        let (url, _payload, format) = streaming_request(
            "https://example.test/inference",
            "gemini-3.1-pro",
            &messages,
        );
        assert!(url.ends_with(":streamGenerateContent?alt=sse"));
        assert!(matches!(format, StreamFormat::Gemini));
    }

    #[test]
    fn sse_html_fragments_are_sent_as_unnamed_multiline_events() {
        let frame = sse_data_event("<p>Hello</p>\n<p>World</p>");

        assert_eq!(
            std::str::from_utf8(&frame).expect("SSE is UTF-8"),
            "data: <p>Hello</p>\ndata: <p>World</p>\n\n"
        );
    }

    #[test]
    fn streaming_provider_events_extract_text_deltas() {
        assert_eq!(
            read_stream_event(
                r#"{"choices":[{"delta":{"content":"chat"}}]}"#,
                StreamFormat::OpenAiChat,
            )
            .expect("OpenAI chat delta parses")
            .as_deref(),
            Some("chat")
        );
        assert_eq!(
            read_stream_event(
                r#"{"type":"response.output_text.delta","delta":"responses"}"#,
                StreamFormat::OpenAiResponses,
            )
            .expect("OpenAI Responses delta parses")
            .as_deref(),
            Some("responses")
        );
        assert_eq!(
            read_stream_event(
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Claude"}}"#,
                StreamFormat::Anthropic,
            )
            .expect("Anthropic delta parses")
            .as_deref(),
            Some("Claude")
        );
        assert_eq!(
            read_stream_event(
                r#"{"candidates":[{"content":{"parts":[{"text":"Gemini"}]}}]}"#,
                StreamFormat::Gemini,
            )
            .expect("Gemini delta parses")
            .as_deref(),
            Some("Gemini")
        );
    }

    #[test]
    fn streaming_sse_parser_handles_crlf_and_multibyte_text() {
        let mut data = String::new();
        assert_eq!(
            read_sse_line(
                "data: {\"choices\":[{\"delta\":{\"content\":\"音\"}}]}\r".as_bytes(),
                &mut data,
                StreamFormat::OpenAiChat,
            )
            .expect("data line parses"),
            None
        );
        assert_eq!(
            read_sse_line(b"\r", &mut data, StreamFormat::OpenAiChat)
                .expect("event parses")
                .as_deref(),
            Some("音")
        );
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
