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
