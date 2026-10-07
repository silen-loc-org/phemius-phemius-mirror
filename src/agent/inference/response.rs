pub fn content_text(content: &serde_json::Value) -> Option<String> {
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
