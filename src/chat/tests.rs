use super::*;

#[test]
fn markdown_replies_are_rendered_as_safe_html() {
    let html = markdown::to_html("## Hi, *Saturn*! 🪐\n\n<script>alert(1)</script>");

    assert!(html.contains("<h2>Hi, <em>Saturn</em>! 🪐</h2>"));
    assert!(!html.contains("<script>"));
}

#[test]
fn chat_page_uses_the_native_htmx_sse_pattern() {
    let page = chat_page(true).into_string();

    assert!(page.contains("href=\"/sql\""));
    assert!(page.contains("aria-current=\"page\""));
    assert!(page.contains("hx-post=\"/chat\""));
    assert!(page.contains("hx-target=\"#chat-messages\""));
    assert!(page.contains("hx-swap=\"beforeend scroll:bottom\""));
    assert!(page.contains("hx-disable=\"find fieldset\""));
    assert!(page.contains("aria-keyshortcuts=\"Enter\""));
    assert!(page.contains("enterkeyhint=\"send\""));
    assert!(!page.contains("<textarea"));
    assert!(!page.contains("hx-indicator"));
    assert!(!page.contains("A QUIET PLACE TO THINK"));
    assert!(!page.contains("What’s on your mind?"));
    assert!(!page.contains("A simple chat, ready for a conversation."));
    assert!(!page.contains("Powered by OpenCode Inference"));
    assert!(!page.contains("Enter to send, Shift+Enter for a new line"));
}

#[test]
fn pending_and_streamed_replies_live_in_the_phemius_chat_message() {
    let pending = assistant_pending_markup("chat-reply-123").into_string();
    let update = assistant_reply_update_markup("chat-reply-123", "Hello").into_string();

    assert!(pending.contains("Phemius is thinking through your library…"));
    assert!(pending.contains("id=\"chat-reply-123\""));
    assert!(!pending.contains("chat-bubble"));
    assert!(update.contains("hx-swap-oob=\"innerHTML\""));
    assert!(update.contains("<p>Hello</p>"));
}

#[test]
fn chat_starts_with_a_custom_empty_state_and_uses_custom_message_markup() {
    let page = chat_page(true).into_string();
    let user = user_message_markup("Hello").into_string();

    assert!(page.contains("A conversation with your music."));
    assert!(user.contains("chat-message-user"));
    assert!(!user.contains("chat-end"));
    assert!(!user.contains("chat-bubble"));
}

#[test]
fn user_message_markup_escapes_html() {
    let html = user_message_markup("<script>alert(1)</script>").into_string();

    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.contains("<script>"));
}

#[test]
fn htmx_form_turn_appends_the_user_message_and_treats_empty_id_as_new() {
    let request = chat_request_from_form(ChatForm {
        message: "  Hello  ".to_string(),
        messages: "[]".to_string(),
        conversation_id: String::new(),
    })
    .expect("valid form transcript");

    assert_eq!(request.messages.len(), 1);
    assert_eq!(request.messages[0].role, "user");
    assert_eq!(request.messages[0].content, "Hello");
    assert_eq!(request.conversation_id, None);
}
