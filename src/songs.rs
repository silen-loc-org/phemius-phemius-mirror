use crate::{
    audio::{self, TrackMetadata},
    auth::active_user,
    db,
    state::{AppState, database},
    views::layout,
    youtube::{self, YouTubeLinkError},
};
use actix_identity::Identity;
use actix_multipart::Multipart;
use actix_web::{
    Error, HttpRequest, HttpResponse,
    http::header,
    web::{self, Data},
};
use duckdb::params;
use futures_util::TryStreamExt;
use maud::html;
use serde::Deserialize;
use uuid::Uuid;

/// Largest audio upload accepted, guarding both memory and request size.
pub const MAX_AUDIO_SIZE: usize = 100 * 1024 * 1024;

#[derive(Deserialize)]
pub struct EditSongForm {
    title: String,
    artist: String,
    album: String,
    year: String,
    genre: String,
}

#[derive(Deserialize)]
pub struct YouTubeMetadataRequest {
    url: String,
}

pub async fn new_song_page(
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    }
    let body = html! {
        section class="card card-border song-form-card mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "GROW YOUR LIBRARY" }
                h1 class="card-title" { "Add a song" }
                p class="opacity-70" { "Paste a YouTube video link to fill in its title and artist. Playlist imports are not supported yet. Other details are optional; audio files up to 100 MB are converted to FLAC and stored in the DuckDB library." }
                form id="genre-suggest-form" hx-post="/songs/suggest-genre" hx-include="#title, #artist, #album, #year" hx-target="#genre-status" hx-swap="outerHTML" hx-indicator="#genre-loading" hx-disable="#genre-suggest-button, #title, #artist, #album, #year, #song-save" {}
                form class="stack-form" method="post" action="/songs" enctype="multipart/form-data" {
                    fieldset class="fieldset song-form-section" {
                        legend class="fieldset-legend song-form-section-title" { "Import metadata" }
                        div class="field" {
                            label class="label" for="youtube-url" { "From URL" }
                            div class="join genre-entry" {
                                input class="input join-item" id="youtube-url" type="url" placeholder="https://www.youtube.com/watch?v=…" autocomplete="url";
                                button class="btn btn-outline join-item" id="youtube-lookup" type="button" data-endpoint="/songs/youtube-metadata" { "Get details" }
                            }
                            p class="genre-status" id="youtube-status" role="status" aria-live="polite" { "Paste a YouTube video link. If it includes a playlist, only the selected video is used." }
                        }
                    }
                    fieldset class="fieldset song-form-section" {
                        legend class="fieldset-legend song-form-section-title" { "Required details" }
                        div class="song-form-grid" {
                            div class="field" { label class="label" for="title" { "Title" } input class="input" id="title" name="title" required; }
                            div class="field" { label class="label" for="artist" { "Artist" } input class="input" id="artist" name="artist" required; }
                        }
                    }
                    fieldset class="fieldset song-form-section" {
                        legend class="fieldset-legend song-form-section-title" { "Optional details" }
                        div class="song-form-grid" {
                            div class="field" { label class="label" for="album" { "Album (optional)" } input class="input" id="album" name="album"; }
                            div class="field" { label class="label" for="year" { "Year (optional)" } input class="input" id="year" name="year" inputmode="numeric"; }
                            div class="field" {
                                label class="label" for="genre" { "Genre (optional)" }
                                div class="join genre-entry" {
                                    input class="input join-item" id="genre" name="genre";
                                    button class="btn btn-outline join-item" id="genre-suggest-button" form="genre-suggest-form" type="submit" disabled[!state.inference.configured()] { "Auto-fill" }
                                }
                                p class="genre-status" id="genre-status" role="status" aria-live="polite" {
                                    span class="loading loading-spinner loading-xs htmx-indicator" id="genre-loading" aria-hidden="true" {}
                                    @if state.inference.configured() { "Suggest from genres already in your library." }
                                    @else { "Genre suggestions require inference to be configured." }
                                }
                            }
                            div class="field song-form-audio" { label class="label" for="audio" { "Audio file (optional)" } input class="file-input" id="audio" name="audio" type="file" accept="audio/*,.mp3,.wav,.flac,.m4a,.ogg,.opus,.aiff,.aif,.caf"; }
                        }
                    }
                    div class="form-actions" { button class="btn btn-primary" id="song-save" type="submit" { "Add to library" } }
                }
            }
        }
    };
    Ok(layout("Add a song", body, true))
}

/// Looks up metadata for one `YouTube` video. Playlist parameters are ignored
/// when the URL also identifies a video; playlist-only URLs are not supported.
pub async fn youtube_metadata(
    state: Data<AppState>,
    identity: Option<Identity>,
    request: web::Json<YouTubeMetadataRequest>,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::Unauthorized().json(serde_json::json!({
            "error": "Sign in to look up YouTube metadata."
        })));
    }
    if request.url.len() > 2_048 {
        return Ok(HttpResponse::BadRequest().json(serde_json::json!({
            "error": "The URL is too long."
        })));
    }
    let video_id = match youtube::video_id(&request.url) {
        Ok(video_id) => video_id,
        Err(YouTubeLinkError::PlaylistOnly) => {
            return Ok(HttpResponse::BadRequest().json(serde_json::json!({
                "error": "Playlist imports are not supported yet. Paste a link to a video instead."
            })));
        }
        Err(YouTubeLinkError::Invalid) => {
            return Ok(HttpResponse::BadRequest().json(serde_json::json!({
                "error": "Enter a valid YouTube video URL."
            })));
        }
    };

    match state.youtube.fetch_metadata(&video_id).await {
        Ok(Some(metadata)) => Ok(HttpResponse::Ok().json(metadata)),
        Ok(None) => Ok(HttpResponse::UnprocessableEntity().json(serde_json::json!({
            "error": "YouTube did not return metadata for that video. It may be unavailable or private."
        }))),
        Err(error) => {
            log::warn!("Could not retrieve YouTube metadata: {error}");
            Ok(HttpResponse::BadGateway().json(serde_json::json!({
                "error": "YouTube metadata could not be retrieved. Please try again."
            })))
        }
    }
}

pub async fn edit_song_page(
    path: web::Path<String>,
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    }
    let song = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db.query_row(
            "SELECT title,artist,album,year,genre FROM songs WHERE id = ? AND status = 'ready'",
            [path.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
    };
    let Ok((title, artist, album, year, genre)) = song else {
        return Ok(HttpResponse::NotFound().finish());
    };
    let id = path.into_inner();
    let body = html! {
        section class="card card-border max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "YOUR COLLECTION" }
                h1 class="card-title" { "Edit song" }
                p class="opacity-70" { "Update this song’s details. Its audio file will be kept as is." }
                form id="genre-suggest-form" hx-post="/songs/suggest-genre" hx-include="#title, #artist, #album, #year" hx-target="#genre-status" hx-swap="outerHTML" hx-indicator="#genre-loading" hx-disable="#genre-suggest-button, #title, #artist, #album, #year, #song-save" {}
                form class="stack-form" method="post" action=(format!("/songs/{id}")) {
                    div class="field" { label class="label" for="title" { "Title" } input class="input" id="title" name="title" value=(title) required; }
                    div class="field" { label class="label" for="artist" { "Artist" } input class="input" id="artist" name="artist" value=(artist) required; }
                    div class="field" { label class="label" for="album" { "Album (optional)" } input class="input" id="album" name="album" value=(album); }
                    div class="field" { label class="label" for="year" { "Year (optional)" } input class="input" id="year" name="year" value=(year) inputmode="numeric"; }
                    div class="field" {
                        label class="label" for="genre" { "Genre (optional)" }
                        div class="join genre-entry" {
                            input class="input join-item" id="genre" name="genre" value=(genre);
                            button class="btn btn-outline join-item" id="genre-suggest-button" form="genre-suggest-form" type="submit" disabled[!state.inference.configured()] { "Auto-fill" }
                        }
                        p class="genre-status" id="genre-status" role="status" aria-live="polite" {
                            span class="loading loading-spinner loading-xs htmx-indicator" id="genre-loading" aria-hidden="true" {}
                            @if state.inference.configured() { "Suggest from genres already in your library." }
                            @else { "Genre suggestions require inference to be configured." }
                        }
                    }
                    div class="form-actions" {
                        a class="btn btn-outline" href="/library" { "Cancel" }
                        button class="btn btn-primary" id="song-save" type="submit" { "Save changes" }
                    }
                }
            }
        }
    };
    Ok(layout("Edit song", body, true))
}

pub async fn update_song(
    path: web::Path<String>,
    form: web::Form<EditSongForm>,
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    }
    if form.title.trim().is_empty() || form.artist.trim().is_empty() {
        return Ok(HttpResponse::BadRequest().body("Provide a title and artist."));
    }
    let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
    let updated = db
        .execute(
            "UPDATE songs SET title=?,artist=?,album=?,year=?,genre=? WHERE id=? AND status='ready'",
            params![
                form.title.trim(),
                form.artist.trim(),
                form.album.trim(),
                form.year.trim(),
                form.genre.trim(),
                path.as_str()
            ],
        )
        .map_err(actix_web::error::ErrorInternalServerError)?;
    if updated == 0 {
        return Ok(HttpResponse::NotFound().finish());
    }
    Ok(HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/library"))
        .finish())
}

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
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db.execute(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status) VALUES (?,?,?,?,?,?,X'',?,?,?)",
            params![id, metadata.title.trim(), metadata.artist.trim(), metadata.album, metadata.year, metadata.genre, user_id, chrono::Utc::now().to_rfc3339(), status],
        ).map_err(actix_web::error::ErrorInternalServerError)?;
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

/// Converts a song's audio to FLAC and marks the row ready.
///
/// The row is deleted if the conversion fails or the result cannot be stored,
/// so a broken upload never leaves a half-populated song behind.
pub fn persist_converted_audio(state: &AppState, id: &str, source: &[u8], metadata: TrackMetadata) {
    let Ok(converted) = audio::convert_to_flac(source, metadata) else {
        if let Ok(db) = state.db.connection() {
            let _ = db.execute("DELETE FROM songs WHERE id = ?", [id]);
        }
        log::warn!("Failed to decode or encode uploaded audio for song {id}");
        return;
    };
    if let Ok(db) = state.db.connection()
        && let Err(error) = db.execute(
            "UPDATE songs SET title=?,artist=?,album=?,year=?,genre=?,audio=?,status='ready' WHERE id=?",
            params![converted.title, converted.artist, converted.album, converted.year, converted.genre, converted.flac, id],
        )
    {
        log::error!("Could not save FLAC for song {id}: {error}");
        let _ = db.execute("DELETE FROM songs WHERE id = ?", [id]);
    }
}

/// Resumes conversions interrupted by a restart.
///
/// Runs once, on the first request that finds the database available. Rows left
/// mid-conversion with no audio are dropped, and the rest are re-queued.
pub fn queue_legacy_transcodes(state: &Data<AppState>) {
    let pending = match state.db.connection() {
        Ok(db) => match db::pending_legacy_audio(&db) {
            Ok(pending) => pending,
            Err(error) => {
                log::error!("Could not resume pending audio conversions: {error}");
                return;
            }
        },
        Err(error) => {
            log::error!("Could not open the database to resume audio conversions: {error}");
            return;
        }
    };
    if let Ok(db) = state.db.connection()
        && let Err(error) = db.execute(
            "DELETE FROM songs WHERE status = 'processing' AND audio = X''",
            [],
        )
    {
        log::error!("Could not remove interrupted empty audio jobs: {error}");
    }
    for (id, title, artist, album, year, genre, audio) in pending {
        let state = state.clone();
        let metadata = TrackMetadata {
            title,
            artist,
            album,
            year,
            genre,
        };
        tokio::task::spawn_blocking(move || {
            persist_converted_audio(&state, &id, &audio, metadata);
        });
    }
}

pub async fn play_song(
    path: web::Path<String>,
    state: Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::Unauthorized().finish());
    }
    let audio = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db.query_row(
            "SELECT audio FROM songs WHERE id = ? AND status = 'ready'",
            [path.as_str()],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .ok()
    };
    match audio {
        Some(bytes) => {
            if let Some(range) = req
                .headers()
                .get(header::RANGE)
                .and_then(|value| value.to_str().ok())
            {
                if let Some((start, end)) = parse_byte_range(range, bytes.len()) {
                    let partial = bytes[start..=end].to_vec();
                    return Ok(HttpResponse::PartialContent()
                        .insert_header((header::CONTENT_TYPE, "audio/flac"))
                        .insert_header((header::ACCEPT_RANGES, "bytes"))
                        .insert_header((
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{}", bytes.len()),
                        ))
                        .insert_header((header::CONTENT_LENGTH, partial.len()))
                        .body(partial));
                }
                return Ok(HttpResponse::RangeNotSatisfiable()
                    .insert_header((header::CONTENT_RANGE, format!("bytes */{}", bytes.len())))
                    .finish());
            }
            Ok(HttpResponse::Ok()
                .insert_header((header::CONTENT_TYPE, "audio/flac"))
                .insert_header((header::ACCEPT_RANGES, "bytes"))
                .body(bytes))
        }
        None => Ok(HttpResponse::NotFound().finish()),
    }
}

/// Parses a single-range `Range` header into inclusive byte offsets.
///
/// Only `bytes=` ranges are supported; anything else (including multi-range
/// requests) yields `None` so the caller can answer 416.
fn parse_byte_range(range: &str, length: usize) -> Option<(usize, usize)> {
    let range = range.strip_prefix("bytes=")?;
    if range.contains(',') || length == 0 {
        return None;
    }
    let (start, end) = range.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<usize>().ok()?.min(length);
        if suffix == 0 {
            return None;
        }
        return Some((length - suffix, length - 1));
    }
    let start = start.parse::<usize>().ok()?;
    let end = if end.is_empty() {
        length - 1
    } else {
        end.parse::<usize>().ok()?.min(length - 1)
    };
    (start < length && end >= start).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_support_both_explicit_and_suffix_forms() {
        assert_eq!(parse_byte_range("bytes=2-5", 10), Some((2, 5)));
        assert_eq!(parse_byte_range("bytes=7-", 10), Some((7, 9)));
        assert_eq!(parse_byte_range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(parse_byte_range("bytes=12-", 10), None);
    }

    #[test]
    fn malformed_or_multi_ranges_are_rejected() {
        assert_eq!(parse_byte_range("items=0-1", 10), None);
        assert_eq!(parse_byte_range("bytes=0-1,4-5", 10), None);
        assert_eq!(parse_byte_range("bytes=5-2", 10), None);
        assert_eq!(parse_byte_range("bytes=-0", 10), None);
        assert_eq!(parse_byte_range("bytes=0-9", 0), None);
    }
}
