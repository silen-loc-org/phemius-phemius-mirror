use crate::{
    agent::{
        self,
        inference::{self, ChatMessage},
    },
    auth::{active_user, is_guest},
    db,
    state::{AppState, database},
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpResponse,
    http::{StatusCode, header},
    web::{self, Bytes, Data},
};
use duckdb::params;
use futures_util::StreamExt;
use serde::Deserialize;
use uuid::Uuid;

use super::markup::{
    assistant_error_update_markup, assistant_pending_markup, assistant_reply_update_markup,
    assistant_thinking_update_markup, chat_error_markup, chat_state_markup, user_message_markup,
};

#[derive(Deserialize)]
pub struct ChatRequest {
    pub(super) messages: Vec<ChatMessage>,
    pub(super) conversation_id: Option<String>,
}

#[derive(Deserialize)]
pub struct ChatForm {
    pub(super) message: String,
    pub(super) messages: String,
    #[serde(default)]
    pub(super) conversation_id: String,
}

/// A validated chat turn, ready to be forwarded upstream.
struct AcceptedTurn {
    user_id: String,
    conversation_id: String,
    guest: bool,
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

pub fn chat_request_from_form(form: ChatForm) -> Result<ChatRequest, serde_json::Error> {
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
    let Ok(guest) = is_guest(state, identity) else {
        return Err(Rejection {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "Account authentication is temporarily unavailable.",
        });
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
        guest,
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
        guest,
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

    let stream = chat_response_stream(state, user_id, conversation_id, request.messages, guest);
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
    guest: bool,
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
            guest,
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
