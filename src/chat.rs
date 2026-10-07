use crate::{
    auth::{active_user, is_admin},
    db::{self, StoredConversation, StoredUser},
    dbtools,
    inference::{self, ChatMessage},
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
use maud::{Markup, PreEscaped, html};
use serde::Deserialize;
use uuid::Uuid;

/// Tool round trips allowed per turn before the model is asked to answer.
const MAX_TOOL_ROUNDS: usize = 8;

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

    let model = state.config.inference_model.clone();
    let turn = match agent_turn(&state, &model, &request.messages).await {
        Ok(turn) => turn,
        Err(error) => {
            log::warn!("Agent turn failed: {error:#}");
            return Ok(chat_error_response(
                StatusCode::BAD_GATEWAY,
                "The reply could not be generated. Please try again.",
                htmx,
            ));
        }
    };
    let reply = turn.reply;
    if reply.trim().is_empty() {
        return Ok(chat_error_response(
            StatusCode::BAD_GATEWAY,
            "The inference service returned an empty response.",
            htmx,
        ));
    }

    let messages = saved_transcript(&request.messages, &turn.tool_trace, &reply);
    if let Err(error) = store_reply(&state, &user_id, &conversation_id, &model, &messages) {
        log::error!("Could not persist AI conversation {conversation_id}: {error:#}");
        return Ok(chat_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "The reply was generated but could not be saved. Please try again.",
            htmx,
        ));
    }

    let user_message = request
        .messages
        .last()
        .expect("validated chat turn ends with a user message")
        .content
        .clone();
    let mut browser_messages = request.messages.clone();
    browser_messages.push(ChatMessage {
        role: "assistant".to_string(),
        content: reply.clone(),
    });
    let browser_messages_json = serde_json::to_string(&browser_messages)?;
    let rendered_user_message = user_message_markup(&user_message).into_string();
    let rendered_reply = assistant_message_markup(&markdown::to_html(&reply)).into_string();
    let rendered_state = chat_state_markup(&browser_messages_json, &conversation_id).into_string();
    let stream = async_stream::stream! {
        yield Ok::<Bytes, Error>(inference::sse_data_event(&rendered_user_message));
        yield Ok(inference::sse_data_event(&rendered_reply));
        yield Ok(inference::sse_data_event(&rendered_state));
    };
    Ok(HttpResponse::Ok()
        .insert_header((header::CONTENT_TYPE, "text/event-stream"))
        .insert_header((header::CACHE_CONTROL, "no-cache, no-transform"))
        .insert_header(("X-Accel-Buffering", "no"))
        .streaming(stream))
}

/// The final reply and tool round trips produced during one agent turn.
struct AgentTurn {
    reply: String,
    tool_trace: Vec<ChatMessage>,
}

/// Runs the model with its tools until it answers in Markdown.
///
/// Each round sends the whole transcript; a reply that is a tool call runs
/// the tool against the sandbox and the result joins the transcript as the
/// next message. Those tool round trips are also returned for the saved debug
/// transcript, but are not included in the browser's chat history. A reply
/// that is not a tool call is the answer. After [`MAX_TOOL_ROUNDS`] calls the
/// model is asked to answer with what it has, so a turn always ends with
/// something to read.
async fn agent_turn(
    state: &Data<AppState>,
    model: &str,
    messages: &[ChatMessage],
) -> anyhow::Result<AgentTurn> {
    let mut history = vec![ChatMessage {
        role: "system".to_string(),
        content: dbtools::system_prompt(),
    }];
    history.extend(messages.iter().cloned());
    let mut tool_trace = Vec::new();

    for round in 0..MAX_TOOL_ROUNDS {
        let reply = complete(state, model, &history).await?;
        let Some(call) = dbtools::ToolCall::parse(&reply) else {
            return Ok(AgentTurn { reply, tool_trace });
        };
        let label = call.to_string();
        log::info!("Chat agent calls {label} (round {})", round + 1);
        let dbtools::ToolOutput(result) = call.execute(state).await;
        let tool_call = ChatMessage {
            role: "assistant".to_string(),
            content: reply,
        };
        let tool_result = ChatMessage {
            role: "user".to_string(),
            content: format!("tool result for {label}:\n{result}"),
        };
        history.push(tool_call.clone());
        history.push(tool_result.clone());
        tool_trace.extend([tool_call, tool_result]);
    }
    history.push(ChatMessage {
        role: "user".to_string(),
        content: "No more tool calls. Answer the user now in Markdown with what you have. Keep simple answers concise.".to_string(),
    });
    let reply = complete(state, model, &history).await?;
    Ok(AgentTurn { reply, tool_trace })
}

/// Adds internal tool round trips to the persisted transcript, keeping them
/// out of the browser-supplied conversation used for later turns.
fn saved_transcript(
    messages: &[ChatMessage],
    tool_trace: &[ChatMessage],
    reply: &str,
) -> Vec<ChatMessage> {
    let mut transcript = messages.to_vec();
    transcript.extend_from_slice(tool_trace);
    transcript.push(ChatMessage {
        role: "assistant".to_string(),
        content: reply.to_string(),
    });
    transcript
}

/// One non-streaming model call over the whole history.
async fn complete(
    state: &Data<AppState>,
    model: &str,
    history: &[ChatMessage],
) -> anyhow::Result<String> {
    let (url, payload) = inference::request(&state.inference.api, model, history);
    let response = state
        .inference
        .http
        .post(url)
        .json(&payload)
        .send()
        .await?
        .error_for_status()?;
    let body: serde_json::Value = response.json().await?;
    inference::response_text(&body)
        .ok_or_else(|| anyhow::anyhow!("the inference service returned no text"))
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
        section class="chat-page" aria-labelledby="chat-title" {
            div class="chat-heading" {
                p class="eyebrow" { "A QUIET PLACE TO THINK" }
                h1 id="chat-title" { "What’s on your mind?" }
                p { "A simple chat, ready for a conversation." }
            }
            div class="chat-space" id="chat-messages" aria-label="Chat conversation" aria-live="polite" {
            }
            form class="chat-composer" id="chat-form" aria-label="Message composer" hx-post="/chat" hx-target="#chat-messages" hx-swap="beforeend scroll:bottom" hx-disable="find fieldset" hx-indicator="#chat-thinking" {
                input type="hidden" id="chat-history" name="messages" value="[]";
                input type="hidden" id="chat-conversation-id" name="conversation_id" value="";
                fieldset {
                    textarea class="textarea" id="chat-input" name="message" placeholder="Message Phemius…" aria-label="Message" rows="3" required {}
                    button class="btn btn-primary" id="chat-send" type="submit" disabled[!inference_configured] { "Send" }
                }
                div class="chat-thinking htmx-indicator" id="chat-thinking" role="status" {
                    span class="loading loading-spinner loading-sm" aria-hidden="true" {}
                    span { "Phemius is thinking through your library…" }
                }
                p class="chat-note" id="chat-status" role="status" {
                    @if inference_configured { "Powered by OpenCode Inference · Enter to send, Shift+Enter for a new line" }
                    @else { "Inference endpoint is not configured" }
                }
            }
        }
    }
}

fn user_message_markup(content: &str) -> Markup {
    html! {
        article class="chat chat-end chat-message chat-message-user" aria-label="You" {
            div class="chat-header" { "You" }
            div class="chat-bubble chat-message-content" { (content) }
        }
    }
}

fn assistant_message_markup(rendered_markdown: &str) -> Markup {
    html! {
        article class="chat chat-start chat-message chat-message-assistant" aria-label="Assistant" {
            div class="chat-header" { "Phemius" }
            div class="chat-bubble chat-message-content" { (PreEscaped(rendered_markdown)) }
        }
    }
}

fn chat_error_markup(message: &str) -> Markup {
    html! {
        article class="chat chat-start chat-message chat-message-assistant" aria-label="Phemius error" role="alert" {
            div class="chat-header" { "Phemius" }
            div class="chat-bubble chat-bubble-error chat-message-content" { (message) }
        }
    }
}

fn chat_state_markup(messages: &str, conversation_id: &str) -> Markup {
    html! {
        input type="hidden" id="chat-history" name="messages" value=(messages) hx-swap-oob="outerHTML";
        input type="hidden" id="chat-conversation-id" name="conversation_id" value=(conversation_id) hx-swap-oob="outerHTML";
        textarea class="textarea" id="chat-input" name="message" placeholder="Message Phemius…" aria-label="Message" rows="3" required hx-swap-oob="outerHTML" {}
        p class="chat-note" id="chat-status" role="status" hx-swap-oob="outerHTML" {
            "Powered by OpenCode Inference · Enter to send, Shift+Enter for a new line"
        }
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
    fn saved_transcript_includes_tool_calls_and_results_before_the_answer() {
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            content: "Find Naima".to_string(),
        }];
        let tool_trace = vec![
            ChatMessage {
                role: "assistant".to_string(),
                content: r#"{"tool":"db_query","sql":"SELECT title FROM songs"}"#.to_string(),
            },
            ChatMessage {
                role: "user".to_string(),
                content:
                    "tool result for db_query(SELECT title FROM songs):\n[{\"title\":\"Naima\"}]"
                        .to_string(),
            },
        ];

        let transcript = saved_transcript(&messages, &tool_trace, "Naima");

        assert_eq!(transcript.len(), 4);
        assert_eq!(transcript[0].content, "Find Naima");
        assert!(transcript[1].content.contains("SELECT title FROM songs"));
        assert!(transcript[2].content.contains("Naima"));
        assert_eq!(transcript[3].content, "Naima");
        assert_eq!(
            messages.len(),
            1,
            "the browser conversation stays unchanged"
        );
    }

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
        assert!(page.contains("class=\"loading loading-spinner loading-sm\""));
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
