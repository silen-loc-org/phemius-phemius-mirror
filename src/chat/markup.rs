use maud::{Markup, PreEscaped, html};

pub fn chat_page(inference_configured: bool) -> Markup {
    html! {
        section class="chat-page" aria-label="Chat" {
            nav class="tabs tabs-border workspace-tabs" aria-label="Workspace" {
                a class="tab tab-active" href="/" aria-current="page" { "Chat" }
                a class="tab" href="/sql" { "SQL" }
            }
            div class="chat-space" id="chat-messages" aria-label="Chat conversation" aria-live="polite" {
                div class="chat-empty" {
                    span class="chat-empty-mark" aria-hidden="true" { "P" }
                    h1 { "A conversation with your music." }
                    p { "Ask about your library, find a favorite, or discover what to play next." }
                }
            }
            form class="chat-composer" id="chat-form" aria-label="Message composer" hx-post="/chat" hx-target="#chat-messages" hx-swap="beforeend scroll:bottom" hx-disable="find fieldset" {
                input type="hidden" id="chat-history" name="messages" value="[]";
                input type="hidden" id="chat-conversation-id" name="conversation_id" value="";
                fieldset {
                    input class="input" id="chat-input" name="message" placeholder="Message Phemius…" aria-label="Message" aria-keyshortcuts="Enter" enterkeyhint="send" required;
                    button class="btn btn-primary" id="chat-send" type="submit" disabled[!inference_configured] {
                        span { "Send" }
                        svg viewBox="0 0 20 20" fill="none" aria-hidden="true" {
                            path d="M3.5 10h12m-5-5 5 5-5 5" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round";
                        }
                    }
                }
                @if !inference_configured {
                    p class="chat-note" id="chat-status" role="status" {
                        "Inference endpoint is not configured"
                    }
                }
            }
        }
    }
}

pub fn user_message_markup(content: &str) -> Markup {
    html! {
        article class="chat-message chat-message-user" aria-label="You" {
            div class="chat-message-meta" { "You" }
            div class="chat-message-content" { (content) }
        }
    }
}

pub fn assistant_pending_markup(reply_id: &str) -> Markup {
    html! {
        article class="chat-message chat-message-assistant" aria-label="Assistant" {
            span class="chat-assistant-mark" aria-hidden="true" { "P" }
            div class="chat-message-main" {
                div class="chat-message-meta" { "Phemius" }
                div class="chat-message-content" id=(reply_id) {
                    div class="chat-thinking" role="status" {
                        span class="loading loading-spinner loading-sm" aria-hidden="true" {}
                        span { "Phemius is thinking through your library…" }
                    }
                }
            }
        }
    }
}

pub fn assistant_reply_update_markup(reply_id: &str, reply: &str) -> Markup {
    html! {
        div id=(reply_id) class="chat-message-content" hx-swap-oob="innerHTML" {
            (PreEscaped(markdown::to_html(reply)))
        }
    }
}

pub(super) fn assistant_thinking_update_markup(reply_id: &str) -> Markup {
    html! {
        div id=(reply_id) class="chat-message-content" hx-swap-oob="innerHTML" {
            div class="chat-thinking" role="status" {
                span class="loading loading-spinner loading-sm" aria-hidden="true" {}
                span { "Phemius is thinking through your library…" }
            }
        }
    }
}

pub(super) fn assistant_error_update_markup(reply_id: &str, message: &str) -> Markup {
    html! {
        div id=(reply_id) class="chat-message-content" hx-swap-oob="innerHTML" {
            p class="text-error" role="alert" { (message) }
        }
    }
}

pub(super) fn chat_error_markup(message: &str) -> Markup {
    html! {
        article class="chat-message chat-message-assistant" aria-label="Phemius error" role="alert" {
            span class="chat-assistant-mark" aria-hidden="true" { "P" }
            div class="chat-message-main" {
                div class="chat-message-meta" { "Phemius" }
                div class="chat-message-content chat-message-error" { (message) }
            }
        }
    }
}

pub(super) fn chat_state_markup(messages: &str, conversation_id: &str) -> Markup {
    html! {
        input type="hidden" id="chat-history" name="messages" value=(messages) hx-swap-oob="outerHTML";
        input type="hidden" id="chat-conversation-id" name="conversation_id" value=(conversation_id) hx-swap-oob="outerHTML";
        input class="input" id="chat-input" name="message" placeholder="Message Phemius…" aria-label="Message" aria-keyshortcuts="Enter" enterkeyhint="send" required hx-swap-oob="outerHTML";
    }
}
