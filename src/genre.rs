use crate::{
    agent::inference::{self, ChatMessage, InferenceClient},
    auth::{active_user, is_guest},
    state::{AppState, database},
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpResponse,
    http::StatusCode,
    web::{self, Data},
};
use anyhow::{Result, anyhow};
use maud::{Markup, html};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct GenreSuggestionRequest {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: String,
}

/// A genre the model picked, with its self-reported confidence.
#[derive(Deserialize)]
pub struct GenreDecision {
    pub genre: String,
    pub confidence: Option<f64>,
}

/// Model used for the first, conservative pass; it must reuse an existing genre.
const CLASSIFIER_MODEL: &str = "jev-1.13";
/// Model used for the fallback pass, which may invent a new genre.
const FALLBACK_MODEL: &str = "gpt-5-nano";
/// Minimum confidence before the first pass is trusted.
const CONFIDENCE_THRESHOLD: f64 = 0.7;

/// Suggests a genre, preferring one already used in the library.
///
/// Two passes: a classifier that must pick from the existing genres, then a
/// general model only if the classifier is unsure or nothing matches.
pub async fn suggest_genre(
    state: Data<AppState>,
    identity: Option<Identity>,
    request: web::Either<web::Json<GenreSuggestionRequest>, web::Form<GenreSuggestionRequest>>,
) -> Result<HttpResponse, Error> {
    let (song, htmx) = match request {
        web::Either::Left(request) => (request.into_inner(), false),
        web::Either::Right(request) => (request.into_inner(), true),
    };
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(genre_error_response(
            StatusCode::UNAUTHORIZED,
            "Please sign in before requesting a genre suggestion.",
            htmx,
        ));
    }
    if is_guest(&state, identity.as_ref())? {
        return Ok(genre_error_response(
            StatusCode::FORBIDDEN,
            "Guest accounts cannot add or edit songs.",
            htmx,
        ));
    }
    if !state.inference.configured() {
        return Ok(genre_error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Genre suggestions are not configured.",
            htmx,
        ));
    }

    let genres = match library_genres(&state) {
        Ok(genres) => genres,
        Err(error) => {
            log::warn!("Could not load genres for suggestion: {error}");
            return Ok(genre_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The library genres could not be loaded. Please try again.",
                htmx,
            ));
        }
    };

    let primary =
        request_genre_decision(&state.inference, CLASSIFIER_MODEL, &song, &genres, true).await;
    let selected = primary.ok().and_then(|decision| {
        if decision.confidence.unwrap_or_default() < CONFIDENCE_THRESHOLD {
            return None;
        }
        existing_genre(&decision.genre, &genres).map(str::to_string)
    });
    let genre = if let Some(genre) = selected {
        genre
    } else {
        let decision =
            match request_genre_decision(&state.inference, FALLBACK_MODEL, &song, &genres, false)
                .await
            {
                Ok(decision) => decision,
                Err(error) => {
                    log::warn!("Genre suggestion failed: {error:#}");
                    return Ok(genre_error_response(
                        StatusCode::BAD_GATEWAY,
                        "A genre suggestion could not be completed. Please try again.",
                        htmx,
                    ));
                }
            };
        if genres.is_empty() {
            decision.genre.trim().to_string()
        } else {
            existing_genre(&decision.genre, &genres)
                .unwrap_or_default()
                .to_string()
        }
    };

    if htmx {
        Ok(HttpResponse::Ok()
            .content_type("text/html; charset=utf-8")
            .body(genre_success_markup(&genre).into_string()))
    } else {
        Ok(HttpResponse::Ok().json(serde_json::json!({ "genre": genre })))
    }
}

fn genre_error_response(status: StatusCode, message: &str, htmx: bool) -> HttpResponse {
    if htmx {
        HttpResponse::Ok()
            .content_type("text/html; charset=utf-8")
            .body(genre_status_markup(message, true).into_string())
    } else {
        HttpResponse::build(status).json(serde_json::json!({ "error": message }))
    }
}

fn genre_success_markup(genre: &str) -> Markup {
    let status = if genre.is_empty() {
        "No suitable genre found.".to_string()
    } else {
        format!("Suggested “{genre}”.")
    };
    html! {
        input type="text" class="input join-item" id="genre" name="genre" value=(genre) hx-swap-oob="outerHTML";
        (genre_status_markup(&status, false))
    }
}

fn genre_status_markup(message: &str, is_error: bool) -> Markup {
    html! {
        p class=(if is_error { "genre-status chat-status-error" } else { "genre-status" }) id="genre-status" role="status" aria-live="polite" {
            span class="loading loading-spinner loading-xs htmx-indicator" id="genre-loading" aria-hidden="true" {}
            (message)
        }
    }
}

/// Every distinct non-empty genre already present in the library.
fn library_genres(state: &Data<AppState>) -> Result<Vec<String>, Error> {
    let db = database(state).map_err(actix_web::error::ErrorInternalServerError)?;
    let mut statement = db
        .prepare("SELECT DISTINCT trim(genre) FROM songs WHERE trim(genre) <> '' ORDER BY 1")
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(actix_web::error::ErrorInternalServerError)?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(actix_web::error::ErrorInternalServerError)
}

/// Asks one model to classify the track and parses its JSON answer.
async fn request_genre_decision(
    inference_client: &InferenceClient,
    model: &str,
    song: &GenreSuggestionRequest,
    genres: &[String],
    require_confidence: bool,
) -> Result<GenreDecision> {
    let messages = genre_messages(song, genres, require_confidence);
    let (url, payload) = inference::request(&inference_client.api, model, &messages);
    let response = inference_client
        .http
        .post(url)
        .json(&payload)
        .send()
        .await?
        .error_for_status()?;
    let response: serde_json::Value = response.json().await?;
    let text = inference::response_text(&response)
        .ok_or_else(|| anyhow!("empty genre inference response"))?;
    parse_genre_decision(&text).ok_or_else(|| anyhow!("invalid genre inference response"))
}

/// Parses a genre decision, tolerating a fenced `json` code block.
fn parse_genre_decision(text: &str) -> Option<GenreDecision> {
    let text = text.trim();
    let text = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .unwrap_or(text)
        .trim();
    let text = text.strip_suffix("```").unwrap_or(text).trim();
    serde_json::from_str(text).ok()
}

/// Resolves a candidate genre to the library's own spelling, if it has one.
fn existing_genre<'a>(candidate: &str, genres: &'a [String]) -> Option<&'a str> {
    genres
        .iter()
        .find(|genre| genre.trim().eq_ignore_ascii_case(candidate.trim()))
        .map(String::as_str)
}

/// Builds the classification prompt for a single model pass.
fn genre_messages(
    song: &GenreSuggestionRequest,
    genres: &[String],
    require_confidence: bool,
) -> Vec<ChatMessage> {
    let options = serde_json::to_string(genres).unwrap_or_else(|_| "[]".to_string());
    let system = if require_confidence {
        "Classify the music track into exactly one of the provided existing genres. Return only JSON with keys genre and confidence, where confidence is a number from 0 to 1. If none fit, return an empty genre and confidence 0."
    } else if genres.is_empty() {
        "Choose the most appropriate single genre for this music track. Return only JSON with keys genre and confidence, where confidence is a number from 0 to 1. Use an empty genre if the track cannot be classified."
    } else {
        "Choose the best matching genre from the provided existing genres. You must return one of those exact genre names, or an empty genre if none fit. Return only JSON with keys genre and confidence, where confidence is a number from 0 to 1."
    };
    vec![
        ChatMessage {
            role: "system".to_string(),
            content: system.to_string(),
        },
        ChatMessage {
            role: "user".to_string(),
            content: format!(
                "Track metadata:\n{}\nExisting genre options: {}",
                serde_json::json!({
                    "title": song.title,
                    "artist": song.artist,
                    "album": song.album,
                    "year": song.year,
                }),
                options,
            ),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn genre_decisions_parse_and_only_match_existing_genres_case_insensitively() {
        let decision =
            parse_genre_decision("```json\n{\"genre\":\"jazz\",\"confidence\":0.92}\n```")
                .expect("parse model response");
        let genres = vec!["Jazz".to_string(), "Rock".to_string()];
        assert_eq!(decision.genre, "jazz");
        assert_eq!(decision.confidence, Some(0.92));
        assert_eq!(existing_genre(&decision.genre, &genres), Some("Jazz"));
        assert_eq!(existing_genre("Blues", &genres), None);
        assert!(parse_genre_decision("not json").is_none());
    }

    #[test]
    fn prompts_ask_for_json_and_mention_existing_options() {
        let song = GenreSuggestionRequest {
            title: "Blue in Green".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            year: "1959".to_string(),
        };
        let messages = genre_messages(&song, &["Jazz".to_string()], true);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "system");
        assert!(messages[0].content.contains("confidence"));
        assert!(messages[1].content.contains("Miles Davis"));
        assert!(messages[1].content.contains("Jazz"));
    }

    #[test]
    fn htmx_suggestion_returns_oob_genre_input_and_live_status() {
        let html = genre_success_markup("Jazz").into_string();

        assert!(html.contains("id=\"genre\" name=\"genre\" value=\"Jazz\""));
        assert!(html.contains("hx-swap-oob=\"outerHTML\""));
        assert!(html.contains("id=\"genre-status\""));
        assert!(html.contains("Suggested “Jazz”."));
    }
}
