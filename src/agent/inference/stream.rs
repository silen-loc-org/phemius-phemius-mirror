use super::{
    ChatMessage, InferenceClient, TextStream,
    request::{StreamFormat, streaming_request},
    response::{content_text, response_text},
};
use anyhow::{Context, Result};
use futures_util::{Stream, StreamExt};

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

pub fn read_sse_line(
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

pub fn read_stream_event(data: &str, format: StreamFormat) -> Result<Option<String>> {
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
