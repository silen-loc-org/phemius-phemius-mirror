use crate::{
    agent::{
        self,
        inference::{self, ChatMessage},
    },
    auth::{active_user, is_admin},
    db::{self, StoredConversation, StoredUser},
    state::{AppState, database},
    views::layout,
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpResponse,
    http::{StatusCode, header},
    web::{self, Bytes, Data},
};
use duckdb::params;
use futures_util::StreamExt;
use maud::{Markup, PreEscaped, html};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Deserialize)]
pub struct ChatRequest {
    messages: Vec<ChatMessage>,
    conversation_id: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct ChatForm {
    message: String,
    messages: String,
    #[serde(default)]
    conversation_id: String,
}

#[derive(Deserialize)]
pub struct PageQuery {
    page: Option<usize>,
    tab: Option<String>,
    notice: Option<String>,
}

/// A validated chat turn, ready to be forwarded upstream.
struct AcceptedTurn {
    user_id: String,
    conversation_id: String,
}

/// Why a chat turn was refused, so the browser gets a specific reason.
struct Rejection {
    status: StatusCode,
    message: &'static str,
}

fn chat_error_response(status: StatusCode, message: &str, htmx: bool) -> HttpResponse {
    if htmx {
        HttpResponse::Ok()
            .content_type("text/html; charset=utf-8")
            .body(chat_error_markup(message).into_string())
    } else {
        HttpResponse::build(status).json(serde_json::json!({ "error": message }))
    }
}

fn chat_request_from_form(form: ChatForm) -> Result<ChatRequest, serde_json::Error> {
    let mut messages = serde_json::from_str::<Vec<ChatMessage>>(&form.messages)?;
    messages.push(ChatMessage {
        role: "user".to_string(),
        content: form.message.trim().to_string(),
    });
    Ok(ChatRequest {
        messages,
        conversation_id: (!form.conversation_id.is_empty()).then_some(form.conversation_id),
    })
}

/// Checks the session, the transcript, and ownership of an existing conversation.
fn accept_turn(
    state: &Data<AppState>,
    identity: Option<&Identity>,
    request: &ChatRequest,
) -> std::result::Result<AcceptedTurn, Rejection> {
    let user_id = match active_user(state, identity) {
        Ok(Some(user_id)) => user_id,
        Ok(None) => {
            return Err(Rejection {
                status: StatusCode::UNAUTHORIZED,
                message: "Please log in to use chat.",
            });
        }
        Err(_) => {
            return Err(Rejection {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: "Account authentication is temporarily unavailable.",
            });
        }
    };
    if !state.inference.configured() {
        return Err(Rejection {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "The inference endpoint is not configured.",
        });
    }
    if inference::validate_turn(&request.messages).is_err() {
        return Err(Rejection {
            status: StatusCode::BAD_REQUEST,
            message: "Send up to 40 non-empty user and assistant messages, with your message last.",
        });
    }
    let conversation_id = match request.conversation_id.as_deref() {
        Some(id) if Uuid::parse_str(id).is_ok() => id.to_string(),
        Some(_) => {
            return Err(Rejection {
                status: StatusCode::BAD_REQUEST,
                message: "Choose a valid conversation.",
            });
        }
        None => Uuid::new_v4().to_string(),
    };
    if request.conversation_id.is_some() && !conversation_owned(state, &conversation_id, &user_id) {
        return Err(Rejection {
            status: StatusCode::NOT_FOUND,
            message: "Conversation not found.",
        });
    }
    Ok(AcceptedTurn {
        user_id,
        conversation_id,
    })
}

pub async fn chat(
    state: Data<AppState>,
    identity: Option<Identity>,
    request: web::Either<web::Json<ChatRequest>, web::Form<ChatForm>>,
) -> Result<HttpResponse, Error> {
    let (request, htmx) = match request {
        web::Either::Left(request) => (request.into_inner(), false),
        web::Either::Right(form) => {
            let Ok(request) = chat_request_from_form(form.into_inner()) else {
                return Ok(chat_error_response(
                    StatusCode::BAD_REQUEST,
                    "The conversation could not be read. Please try again.",
                    true,
                ));
            };
            (request, true)
        }
    };
    let AcceptedTurn {
        user_id,
        conversation_id,
    } = match accept_turn(&state, identity.as_ref(), &request) {
        Ok(turn) => turn,
        Err(rejection) => {
            return Ok(chat_error_response(
                rejection.status,
                rejection.message,
                htmx,
            ));
        }
    };

    let stream = chat_response_stream(state, user_id, conversation_id, request.messages);
    Ok(HttpResponse::Ok()
        .insert_header((header::CONTENT_TYPE, "text/event-stream"))
        .insert_header((header::CACHE_CONTROL, "no-cache, no-transform"))
        .insert_header(("X-Accel-Buffering", "no"))
        .streaming(stream))
}

fn chat_response_stream(
    state: Data<AppState>,
    user_id: String,
    conversation_id: String,
    conversation_messages: Vec<ChatMessage>,
) -> impl futures_util::Stream<Item = Result<Bytes, Error>> {
    let model = state.config.inference_model.clone();
    let user_message = conversation_messages
        .last()
        .expect("validated chat turn ends with a user message")
        .content
        .clone();
    let reply_id = format!("chat-reply-{}", Uuid::new_v4().simple());
    let rendered_user_message = user_message_markup(&user_message).into_string();
    let rendered_pending = assistant_pending_markup(&reply_id).into_string();
    async_stream::stream! {
        yield Ok::<Bytes, Error>(inference::sse_data_event(&rendered_user_message));
        yield Ok(inference::sse_data_event(&rendered_pending));

        let mut turn_stream = agent::run_turn(
            state.clone(),
            model.clone(),
            conversation_messages.clone(),
        );
        let mut completed_turn = None;
        let mut streamed_reply = String::new();
        while let Some(event) = turn_stream.next().await {
            match event {
                Ok(agent::turn::TurnEvent::ReplyChunk(chunk)) => {
                    streamed_reply.push_str(&chunk);
                    let update = assistant_reply_update_markup(&reply_id, &streamed_reply).into_string();
                    yield Ok(inference::sse_data_event(&update));
                }
                Ok(agent::turn::TurnEvent::Thinking) => {
                    streamed_reply.clear();
                    let update = assistant_thinking_update_markup(&reply_id).into_string();
                    yield Ok(inference::sse_data_event(&update));
                }
                Ok(agent::turn::TurnEvent::Finished(turn)) => {
                    completed_turn = Some(turn);
                    break;
                }
                Err(error) => {
                    log::warn!("Agent turn failed: {error:#}");
                    let update = assistant_error_update_markup(
                        &reply_id,
                        "The reply could not be generated. Please try again.",
                    ).into_string();
                    yield Ok(inference::sse_data_event(&update));
                    return;
                }
            }
        }

        let Some(turn) = completed_turn else {
            let update = assistant_error_update_markup(
                &reply_id,
                "The reply could not be generated. Please try again.",
            ).into_string();
            yield Ok(inference::sse_data_event(&update));
            return;
        };
        if turn.reply.trim().is_empty() {
            let update = assistant_error_update_markup(
                &reply_id,
                "The inference service returned an empty response.",
            ).into_string();
            yield Ok(inference::sse_data_event(&update));
            return;
        }

        let messages = turn.saved_transcript(&conversation_messages);
        if let Err(error) = store_reply(&state, &user_id, &conversation_id, &model, &messages) {
            log::error!("Could not persist AI conversation {conversation_id}: {error:#}");
            let update = assistant_error_update_markup(
                &reply_id,
                "The reply was generated but could not be saved. Please try again.",
            ).into_string();
            yield Ok(inference::sse_data_event(&update));
            return;
        }

        let mut browser_messages = conversation_messages;
        browser_messages.push(ChatMessage {
            role: "assistant".to_string(),
            content: turn.reply,
        });
        let browser_messages_json = match serde_json::to_string(&browser_messages) {
            Ok(messages) => messages,
            Err(error) => {
                log::error!("Could not serialize browser chat history: {error}");
                return;
            }
        };
        let rendered_state = chat_state_markup(&browser_messages_json, &conversation_id).into_string();
        yield Ok(inference::sse_data_event(&rendered_state));
    }
}

/// Whether the given transcript id belongs to `user_id`.
///
/// A false result is reported as "not found" so an id from another account
/// cannot be probed for existence.
fn conversation_owned(state: &Data<AppState>, conversation_id: &str, user_id: &str) -> bool {
    let Ok(db) = database(state) else {
        return false;
    };
    db.query_row(
        "SELECT COUNT(*) FROM ai_conversations WHERE id = ? AND user_id = ?",
        params![conversation_id, user_id],
        |row| row.get::<_, i64>(0),
    )
    .is_ok_and(|count| count > 0)
}

/// Persists the completed turn, reporting serialization failures as errors.
fn store_reply(
    state: &Data<AppState>,
    user_id: &str,
    conversation_id: &str,
    model: &str,
    messages: &[ChatMessage],
) -> anyhow::Result<()> {
    let messages_json = serde_json::to_string(messages)?;
    let db = database(state)?;
    db::save_conversation(&db, user_id, conversation_id, model, &messages_json)
}

pub fn chat_page(inference_configured: bool) -> Markup {
    html! {
        section class="chat-page" aria-label="Chat" {
            div class="chat-space" id="chat-messages" aria-label="Chat conversation" aria-live="polite" {
                div class="chat-empty" {
                    span class="chat-empty-mark" aria-hidden="true" { "P" }
                    p class="chat-empty-kicker" { "A LISTENING COMPANION" }
                    h1 { "A conversation with your music." }
                    p { "Explore your library one question at a time." }
                }
            }
            form class="chat-composer" id="chat-form" aria-label="Message composer" hx-post="/chat" hx-target="#chat-messages" hx-swap="beforeend scroll:bottom" hx-disable="find fieldset" {
                input type="hidden" id="chat-history" name="messages" value="[]";
                input type="hidden" id="chat-conversation-id" name="conversation_id" value="";
                fieldset {
                    textarea class="textarea" id="chat-input" name="message" placeholder="Message Phemius…" aria-label="Message" rows="2" required {}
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

fn user_message_markup(content: &str) -> Markup {
    html! {
        article class="chat-message chat-message-user" aria-label="You" {
            div class="chat-message-meta" { "You" }
            div class="chat-message-content" { (content) }
        }
    }
}

fn assistant_pending_markup(reply_id: &str) -> Markup {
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

fn assistant_reply_update_markup(reply_id: &str, reply: &str) -> Markup {
    html! {
        div id=(reply_id) class="chat-message-content" hx-swap-oob="innerHTML" {
            (PreEscaped(markdown::to_html(reply)))
        }
    }
}

fn assistant_thinking_update_markup(reply_id: &str) -> Markup {
    html! {
        div id=(reply_id) class="chat-message-content" hx-swap-oob="innerHTML" {
            div class="chat-thinking" role="status" {
                span class="loading loading-spinner loading-sm" aria-hidden="true" {}
                span { "Phemius is thinking through your library…" }
            }
        }
    }
}

fn assistant_error_update_markup(reply_id: &str, message: &str) -> Markup {
    html! {
        div id=(reply_id) class="chat-message-content" hx-swap-oob="innerHTML" {
            p class="text-error" role="alert" { (message) }
        }
    }
}

fn chat_error_markup(message: &str) -> Markup {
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

fn chat_state_markup(messages: &str, conversation_id: &str) -> Markup {
    html! {
        input type="hidden" id="chat-history" name="messages" value=(messages) hx-swap-oob="outerHTML";
        input type="hidden" id="chat-conversation-id" name="conversation_id" value=(conversation_id) hx-swap-oob="outerHTML";
        textarea class="textarea" id="chat-input" name="message" placeholder="Message Phemius…" aria-label="Message" rows="2" required hx-swap-oob="outerHTML" {}
    }
}

pub async fn debug_page(
    state: Data<AppState>,
    identity: Option<Identity>,
    query: web::Query<PageQuery>,
) -> Result<HttpResponse, Error> {
    let Some(user_id) = active_user(&state, identity.as_ref())? else {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    };
    let admin = is_admin(&state, identity.as_ref())?;
    let users_tab = query.tab.as_deref() == Some("users");
    if users_tab && !admin {
        return Ok(HttpResponse::Forbidden().finish());
    }
    let page = query.page.unwrap_or(1).max(1);
    let (conversations, has_more, users) = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        if users_tab {
            (
                Vec::new(),
                false,
                db::stored_users(&db).map_err(actix_web::error::ErrorInternalServerError)?,
            )
        } else {
            let (conversations, has_more) = db::stored_conversations(&db, &user_id, page)
                .map_err(actix_web::error::ErrorInternalServerError)?;
            (conversations, has_more, Vec::new())
        }
    };
    let body = html! {
        div class="page-head" {
            div class="page-title" {
                p class="eyebrow" { "DATABASE INSPECTOR" }
                h1 { @if users_tab { "Manage users" } @else { "AI conversations" } }
            }
        }
        @if admin {
            nav class="tabs tabs-border debug-tabs" role="tablist" aria-label="Debug sections" {
                a role="tab" aria-selected=(!users_tab) class=(if users_tab { "tab" } else { "tab tab-active" }) href="/debug" { "Conversations" }
                a role="tab" aria-selected=(users_tab) class=(if users_tab { "tab tab-active" } else { "tab" }) href="/debug?tab=users" { "Users" }
            }
        }
        @if users_tab {
            p class="page-meta" { "Manage accounts on this instance. Removing an account also deletes its saved conversations." }
            @match query.notice.as_deref() {
                Some("password-reset") => div class="alert alert-success debug-notice" role="status" { "Password updated." },
                Some("user-removed") => div class="alert alert-success debug-notice" role="status" { "User and saved conversations removed." },
                _ => {},
            }
            div class="debug-table-wrap" {
                table class="table table-sm debug-table user-table" {
                    thead { tr { th { "Username" } th { "Email" } th { "Created" } th { "Reset password" } th { "Account" } } }
                    tbody { (user_rows(&users, state.config.admin_username.as_deref(), &user_id)) }
                }
            }
        } @else {
            p class="page-meta" { "Your saved chat transcripts, newest activity first." }
            div class="debug-table-wrap" {
                table class="table table-sm debug-table" {
                    thead { tr { th { "Conversation" } th { "Messages" } th { "Created" } th { "Updated" } } }
                    tbody id="conversation-rows" {
                        (conversation_rows(&conversations, page, has_more))
                    }
                }
            }
        }
    };
    Ok(layout(
        if users_tab {
            "Manage users"
        } else {
            "AI conversation debug"
        },
        body,
        true,
    ))
}

/// The htmx fragment appended when the inspector scrolls into more rows.
pub async fn debug_conversations_page(
    state: Data<AppState>,
    identity: Option<Identity>,
    query: web::Query<PageQuery>,
) -> Result<HttpResponse, Error> {
    let Some(user_id) = active_user(&state, identity.as_ref())? else {
        return Ok(HttpResponse::Unauthorized().finish());
    };
    let page = query.page.unwrap_or(1).max(1);
    let (conversations, has_more) = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db::stored_conversations(&db, &user_id, page)
            .map_err(actix_web::error::ErrorInternalServerError)?
    };
    Ok(HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(conversation_rows(&conversations, page, has_more).into_string()))
}

fn user_rows(users: &[StoredUser], admin_username: Option<&str>, current_user_id: &str) -> Markup {
    html! {
        @for user in users {
            tr {
                td class="user-name" { (user.username) }
                td { (user.email.as_deref().filter(|email| !email.is_empty()).unwrap_or("—")) }
                td { (user.created_at) }
                td {
                    form class="user-password-form" method="post" action=(format!("/debug/users/{}/password", user.id)) {
                        input class="input input-sm" type="password" name="password" placeholder="New password" minlength="8" maxlength="1024" autocomplete="new-password" aria-label=(format!("New password for {}", user.username)) required;
                        button class="btn btn-outline btn-sm" type="submit" { "Reset" }
                    }
                }
                td {
                    @if admin_username != Some(user.username.as_str()) && user.id != current_user_id {
                        form method="post" action=(format!("/debug/users/{}/delete", user.id)) onsubmit="return confirm('Remove this user and their saved conversations?');" {
                            button class="btn btn-error btn-sm" type="submit" { "Remove" }
                        }
                    } @else {
                        span class="badge badge-neutral user-protected" { "Admin" }
                    }
                }
            }
        }
        @if users.is_empty() {
            tr class="debug-empty" { td colspan="5" { "No accounts were found." } }
        }
    }
}

fn conversation_rows(conversations: &[StoredConversation], page: usize, has_more: bool) -> Markup {
    html! {
        @for conversation in conversations {
            tr {
                td class="debug-id" { (conversation.id) }
                td {
                    @let messages = serde_json::from_str::<serde_json::Value>(&conversation.messages)
                        .and_then(|value| serde_json::to_string_pretty(&value))
                        .unwrap_or_else(|_| conversation.messages.clone());
                    details class="collapse debug-transcript" {
                        summary class="collapse-title" { "View transcript" }
                        div class="collapse-content" {
                            pre class="debug-json" { (messages) }
                        }
                    }
                }
                td { (conversation.created_at) }
                td { (conversation.updated_at) }
            }
        }
        @if conversations.is_empty() && page == 1 {
            tr class="debug-empty" { td colspan="4" { "No conversations have been saved yet." } }
        }
        @if has_more {
            tr hx-get=(format!("/debug/conversations?page={}", page + 1)) hx-swap="outerHTML" hx-trigger="revealed" {
                td colspan="4" class="debug-loading" {
                    span class="loading loading-spinner loading-xs" aria-hidden="true" {}
                    " Loading more conversations…"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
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

        assert!(page.contains("hx-post=\"/chat\""));
        assert!(page.contains("hx-target=\"#chat-messages\""));
        assert!(page.contains("hx-swap=\"beforeend scroll:bottom\""));
        assert!(page.contains("hx-disable=\"find fieldset\""));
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
}
