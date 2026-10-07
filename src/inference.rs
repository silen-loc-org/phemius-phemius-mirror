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
    fn sse_html_fragments_are_sent_as_unnamed_multiline_events() {
        let frame = sse_data_event("<p>Hello</p>\n<p>World</p>");

        assert_eq!(
            std::str::from_utf8(&frame).expect("SSE is UTF-8"),
            "data: <p>Hello</p>\ndata: <p>World</p>\n\n"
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
