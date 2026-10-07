use crate::{
    audio::TrackMetadata,
    auth::{active_user, is_guest},
    db,
    state::{AppState, database},
};
use actix_identity::Identity;
use actix_multipart::Multipart;
use actix_web::{Error, HttpResponse, http::header, web::Data};
use duckdb::params;
use futures_util::TryStreamExt;
use uuid::Uuid;

use super::{MAX_AUDIO_SIZE, metadata::parse_year, transcode::persist_converted_audio};

/// Stores an uploaded song, converting any audio on a background thread.
///
/// The row is inserted as `processing` first so the song is never visible
/// without audio; the conversion later fills in the FLAC and flips the status.
pub async fn upload_song(
    mut multipart: Multipart,
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    let Some(user_id) = active_user(&state, identity.as_ref())? else {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    };
    if is_guest(&state, identity.as_ref())? {
        return Ok(HttpResponse::Forbidden().body("Guest accounts cannot add or edit songs."));
    }
    let mut title = String::new();
    let mut artist = String::new();
    let mut album = String::new();
    let mut year = String::new();
    let mut genre = String::new();
    let mut audio = Vec::new();
    while let Some(mut field) = multipart.try_next().await? {
        let name = field.name().unwrap_or("").to_string();
        if name == "audio" {
            while let Some(chunk) = field.try_next().await? {
                if audio.len() + chunk.len() > MAX_AUDIO_SIZE {
                    return Ok(HttpResponse::PayloadTooLarge()
                        .body("Audio files must be 100 MB or smaller."));
                }
                audio.extend_from_slice(&chunk);
            }
        } else {
            let mut value = Vec::new();
            while let Some(chunk) = field.try_next().await? {
                value.extend_from_slice(&chunk);
            }
            let value = String::from_utf8_lossy(&value).trim().to_string();
            match name.as_str() {
                "title" => title = value,
                "artist" => artist = value,
                "album" => album = value,
                "year" => year = value,
                "genre" => genre = value,
                _ => {}
            }
        }
    }
    if title.trim().is_empty() || artist.trim().is_empty() {
        return Ok(HttpResponse::BadRequest().body("Provide a title and artist."));
    }
    let Ok(year_value) = parse_year(&year) else {
        return Ok(
            HttpResponse::BadRequest().body("Year must be a number between -32768 and 32767.")
        );
    };
    let id = Uuid::new_v4().to_string();
    let metadata = TrackMetadata {
        title,
        artist,
        album,
        year,
        genre,
    };
    let status = if audio.is_empty() {
        "ready"
    } else {
        "processing"
    };
    {
        let mut db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        let tx = db
            .transaction()
            .map_err(actix_web::error::ErrorInternalServerError)?;
        tx.execute(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status) VALUES (?,?,?,?,?,?,X'',?,?,?)",
            params![id, metadata.title.trim(), metadata.artist.trim(), metadata.album, year_value, metadata.genre, user_id, chrono::Utc::now().to_rfc3339(), status],
        ).map_err(actix_web::error::ErrorInternalServerError)?;
        if status == "ready" {
            db::record_agent_song_change(&tx, &id)
                .map_err(actix_web::error::ErrorInternalServerError)?;
        }
        tx.commit()
            .map_err(actix_web::error::ErrorInternalServerError)?;
    }
    if !audio.is_empty() {
        let state_for_job = state.clone();
        let song_id = id.clone();
        tokio::task::spawn_blocking(move || {
            persist_converted_audio(&state_for_job, &song_id, &audio, metadata);
        });
    }
    Ok(HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/"))
        .finish())
}
