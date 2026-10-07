use super::ChatMessage;

#[derive(Clone, Copy)]
pub enum StreamFormat {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
    Gemini,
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
pub fn streaming_request(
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
