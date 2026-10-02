use crate::{
    auth::current_user,
    config::APP_VERSION,
    db::{self, StoredConversation},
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
use maud::{Markup, html};
use serde::Deserialize;
use uuid::Uuid;

/// Tool round trips allowed per turn before the model is asked to answer.
const MAX_TOOL_ROUNDS: usize = 8;

/// Characters forwarded per token event when the reply is streamed.
const TOKEN_CHUNK_CHARS: usize = 96;

#[derive(Deserialize)]
pub struct ChatRequest {
    messages: Vec<ChatMessage>,
    conversation_id: Option<String>,
}

#[derive(Deserialize)]
pub struct PageQuery {
    page: Option<usize>,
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

impl Rejection {
    fn to_response(&self) -> HttpResponse {
        HttpResponse::build(self.status).json(serde_json::json!({ "error": self.message }))
    }
}

/// Checks the session, the transcript, and ownership of an existing conversation.
fn accept_turn(
    state: &Data<AppState>,
    identity: Option<&Identity>,
    request: &ChatRequest,
) -> std::result::Result<AcceptedTurn, Rejection> {
    if current_user(identity).is_none() {
        return Err(Rejection {
            status: StatusCode::UNAUTHORIZED,
            message: "Please log in to use chat.",
        });
    }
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
    let user_id = current_user(identity).unwrap_or_default();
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
    request: web::Json<ChatRequest>,
) -> Result<HttpResponse, Error> {
    let AcceptedTurn {
        user_id,
        conversation_id,
    } = match accept_turn(&state, identity.as_ref(), &request) {
        Ok(turn) => turn,
        Err(rejection) => return Ok(rejection.to_response()),
    };

    let model = state.config.inference_model.clone();
    let mut messages = request.messages.clone();
    let reply = match agent_turn(&state, &model, &messages).await {
        Ok(reply) => reply,
        Err(error) => {
            log::warn!("Agent turn failed: {error:#}");
            return Ok(HttpResponse::BadGateway().json(serde_json::json!({
                "error": "The reply could not be generated. Please try again."
            })));
        }
    };
    if reply.trim().is_empty() {
        return Ok(HttpResponse::BadGateway().json(serde_json::json!({
            "error": "The inference service returned an empty response."
        })));
    }

    messages.push(ChatMessage {
        role: "assistant".to_string(),
        content: reply.clone(),
    });
    let state = state.clone();
    let conversation_id_for_stream = conversation_id.clone();
    let user_id_for_stream = user_id.clone();
    let stream = async_stream::stream! {
        // The agent loop has already produced the whole reply, so it is
        // forwarded in token-sized pieces for the browser transcript.
        for chunk in token_chunks(&reply) {
            yield Ok::<Bytes, Error>(inference::sse_event(
                "token",
                &serde_json::json!({"text": chunk}),
            ));
        }
        match store_reply(&state, &user_id_for_stream, &conversation_id_for_stream, &model, &messages) {
            Ok(()) => {
                yield Ok(inference::sse_event(
                    "done",
                    &serde_json::json!({"conversation_id": conversation_id_for_stream}),
                ));
            }
            Err(error) => {
                log::error!("Could not persist AI conversation {conversation_id_for_stream}: {error:#}");
                yield Ok(inference::sse_event(
                    "error",
                    &serde_json::json!({"error": "The reply was generated but could not be saved. Please try again."}),
                ));
            }
        }
    };
    Ok(HttpResponse::Ok()
        .insert_header((header::CONTENT_TYPE, "text/event-stream"))
        .insert_header((header::CACHE_CONTROL, "no-cache, no-transform"))
        .insert_header(("X-Accel-Buffering", "no"))
        .streaming(stream))
}

/// Runs the model with its tools until it answers in prose.
///
/// Each round sends the whole transcript; a reply that is a tool call runs
/// the tool against the sandbox and the result joins the transcript as the
/// next message. A reply that is not a tool call is the answer. After
/// [`MAX_TOOL_ROUNDS`] calls the model is asked to answer with what it has,
/// so a turn always ends with something to read.
async fn agent_turn(
    state: &Data<AppState>,
    model: &str,
    messages: &[ChatMessage],
) -> anyhow::Result<String> {
    let mut history = vec![ChatMessage {
        role: "system".to_string(),
        content: dbtools::system_prompt(),
    }];
    history.extend(messages.iter().cloned());

    for round in 0..MAX_TOOL_ROUNDS {
        let reply = complete(state, model, &history).await?;
        let Some(call) = dbtools::ToolCall::parse(&reply) else {
            return Ok(reply);
        };
        let label = call.to_string();
        log::info!("Chat agent calls {label} (round {})", round + 1);
        let dbtools::ToolOutput(result) = call.execute(state).await;
        history.push(ChatMessage {
            role: "assistant".to_string(),
            content: reply,
        });
        history.push(ChatMessage {
            role: "user".to_string(),
            content: format!("tool result for {label}:\n{result}"),
        });
    }
    history.push(ChatMessage {
        role: "user".to_string(),
        content: "No more tool calls. Answer the user now in prose with what you have.".to_string(),
    });
    complete(state, model, &history).await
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

/// Splits a reply into token-sized pieces without splitting a character.
fn token_chunks(reply: &str) -> Vec<&str> {
    reply
        .char_indices()
        .map(|(index, _)| index)
        .step_by(TOKEN_CHUNK_CHARS)
        .chain([reply.len()])
        .collect::<Vec<_>>()
        .windows(2)
        .map(|window| &reply[window[0]..window[1]])
        .filter(|chunk| !chunk.is_empty())
        .collect()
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
                div class="chat-welcome" {
                    img class="chat-mark" src=(format!("/assets/music-spell.svg?v={APP_VERSION}")) alt="" aria-hidden="true";
                    h2 { "Your conversation starts here" }
                    p { "Ask anything, or let the conversation find its way." }
                }
            }
            form class="chat-composer" id="chat-form" aria-label="Message composer" data-endpoint="/chat" {
                textarea class="textarea" id="chat-input" name="message" placeholder="Message Phemius…" aria-label="Message" rows="3" required {}
                button class="btn btn-primary" id="chat-send" type="submit" disabled[!inference_configured] { "Send" }
                p class="chat-note" id="chat-status" role="status" {
                    @if inference_configured { "Powered by OpenCode Inference · Enter to send, Shift+Enter for a new line" }
                    @else { "Inference endpoint is not configured" }
                }
            }
        }
    }
}

pub async fn debug_page(
    state: Data<AppState>,
    identity: Option<Identity>,
    query: web::Query<PageQuery>,
) -> Result<HttpResponse, Error> {
    let Some(user_id) = current_user(identity.as_ref()) else {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    };
    let page = query.page.unwrap_or(1).max(1);
    let (conversations, has_more) = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db::stored_conversations(&db, &user_id, page)
            .map_err(actix_web::error::ErrorInternalServerError)?
    };
    let body = html! {
        div class="page-head" {
            div class="page-title" {
                p class="eyebrow" { "DATABASE INSPECTOR" }
                h1 { "AI conversations" }
            }
        }
        p class="page-meta" { "Your saved chat transcripts, newest activity first." }
        div class="debug-table-wrap" {
            table class="debug-table" {
                thead { tr { th { "Conversation" } th { "Messages" } th { "Created" } th { "Updated" } } }
                tbody id="conversation-rows" {
                    (conversation_rows(&conversations, page, has_more))
                }
            }
        }
    };
    Ok(layout("AI conversation debug", body, true))
}

/// The htmx fragment appended when the inspector scrolls into more rows.
pub async fn debug_conversations_page(
    state: Data<AppState>,
    identity: Option<Identity>,
    query: web::Query<PageQuery>,
) -> Result<HttpResponse, Error> {
    let Some(user_id) = current_user(identity.as_ref()) else {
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

fn conversation_rows(conversations: &[StoredConversation], page: usize, has_more: bool) -> Markup {
    html! {
        @for conversation in conversations {
            tr {
                td class="debug-id" { (conversation.id) }
                td {
                    @let messages = serde_json::from_str::<serde_json::Value>(&conversation.messages)
                        .and_then(|value| serde_json::to_string_pretty(&value))
                        .unwrap_or_else(|_| conversation.messages.clone());
                    details {
                        summary { "View transcript" }
                        pre class="debug-json" { (messages) }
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
                td colspan="4" class="debug-loading" { "Loading more conversations…" }
            }
        }
    }
}
