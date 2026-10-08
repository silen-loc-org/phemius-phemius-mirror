use super::metadata::parse_year;
use crate::{
    auth::{active_user, is_admin, is_guest},
    state::{AppState, database},
    views::layout,
    youtube::{self, YouTubeLinkError},
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpRequest, HttpResponse,
    http::header,
    web::{self, Data},
};
use duckdb::params;
use maud::html;
use serde::Deserialize;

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
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    }
    if is_guest(&state, identity.as_ref())? {
        return Ok(HttpResponse::Forbidden().body("Guest accounts cannot add or edit songs."));
    }
    let admin = is_admin(&state, identity.as_ref())?;
    let body = html! {
        section class="card card-border song-form-card mx-auto" {
            div class="card-body gap-4" {
                h1 class="card-title" { "Add a song" }
                form id="genre-suggest-form" hx-post="/songs/suggest-genre" hx-include="#title, #artist, #album, #year" hx-target="#genre-status" hx-swap="outerHTML" hx-indicator="#genre-loading" hx-disable="#genre-suggest-button, #title, #artist, #album, #year, #song-save" {}
                form class="stack-form" method="post" action="/songs" enctype="multipart/form-data" {
                    fieldset class="fieldset song-form-section" {
                        legend class="fieldset-legend song-form-section-title" { "Import metadata" }
                        div class="field" {
                            label class="label" for="youtube-url" { "From URL" }
                            div class="join genre-entry" {
                                input class="input input-sm join-item" id="youtube-url" type="url" placeholder="https://www.youtube.com/watch?v=…" autocomplete="url";
                                button class="btn btn-outline btn-sm join-item" id="youtube-lookup" type="button" data-endpoint="/songs/youtube-metadata" { "Get details" }
                            }
                            p class="genre-status" id="youtube-status" role="status" aria-live="polite" { "Paste a YouTube video link. If it includes a playlist, only the selected video is used." }
                        }
                    }
                    fieldset class="fieldset song-form-section" {
                        legend class="fieldset-legend song-form-section-title" { "Required details" }
                        div class="song-form-grid" {
                            div class="field" { label class="label" for="title" { "Title" } input class="input input-sm" id="title" name="title" required; }
                            div class="field" { label class="label" for="artist" { "Artist" } input class="input input-sm" id="artist" name="artist" required; }
                        }
                    }
                    fieldset class="fieldset song-form-section" {
                        legend class="fieldset-legend song-form-section-title" { "Optional details" }
                        div class="song-form-grid" {
                            div class="field" { label class="label" for="album" { "Album (optional)" } input class="input input-sm" id="album" name="album"; }
                            div class="field" { label class="label" for="year" { "Year (optional)" } input class="input input-sm" id="year" name="year" inputmode="numeric"; }
                            div class="field" {
                                label class="label" for="genre" { "Genre (optional)" }
                                div class="join genre-entry" {
                                    input class="input input-sm join-item" id="genre" name="genre";
                                    button class="btn btn-outline btn-sm join-item" id="genre-suggest-button" form="genre-suggest-form" type="submit" disabled[!state.inference.configured()] { "Auto-fill" }
                                }
                                p class="genre-status" id="genre-status" role="status" aria-live="polite" {
                                    span class="loading loading-spinner loading-xs htmx-indicator" id="genre-loading" aria-hidden="true" {}
                                    @if state.inference.configured() { "Suggest from genres already in your library." }
                                    @else { "Genre suggestions require inference to be configured." }
                                }
                            }
                            div class="field song-form-audio" { label class="label" for="audio" { "Audio file (optional)" } input class="file-input file-input-sm" id="audio" name="audio" type="file" accept="audio/*,.mp3,.wav,.flac,.m4a,.ogg,.opus,.aiff,.aif,.caf"; }
                        }
                    }
                    div class="form-actions" { button class="btn btn-primary btn-sm" id="song-save" type="submit" { "Add to library" } }
                }
            }
        }
    };
    let workspace = crate::views::library_workspace("add-song", &body, true);
    if crate::views::is_htmx(&req) {
        return Ok(crate::views::fragment("Add a song", &workspace));
    }
    Ok(layout("Add a song", &workspace, true, admin))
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
    if is_guest(&state, identity.as_ref())? {
        return Ok(HttpResponse::Forbidden().json(serde_json::json!({
            "error": "Guest accounts cannot add or edit songs."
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
    if is_guest(&state, identity.as_ref())? {
        return Ok(HttpResponse::Forbidden().body("Guest accounts cannot add or edit songs."));
    }
    let admin = is_admin(&state, identity.as_ref())?;
    let song = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db.query_row(
            "SELECT title,artist,album,COALESCE(CAST(year AS VARCHAR), ''),genre FROM songs WHERE id = ? AND status = 'ready'",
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
    Ok(layout("Edit song", &body, true, admin))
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
    if is_guest(&state, identity.as_ref())? {
        return Ok(HttpResponse::Forbidden().body("Guest accounts cannot add or edit songs."));
    }
    if form.title.trim().is_empty() || form.artist.trim().is_empty() {
        return Ok(HttpResponse::BadRequest().body("Provide a title and artist."));
    }
    let Ok(year) = parse_year(&form.year) else {
        return Ok(
            HttpResponse::BadRequest().body("Year must be a number between -32768 and 32767.")
        );
    };
    let mut db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
    let tx = db
        .transaction()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let updated = tx
        .execute(
            "UPDATE songs SET title=?,artist=?,album=?,year=?,genre=?,
                 profanity=NULL,profanity_keywords_checked=FALSE,profanity_llm_checked=FALSE
             WHERE id=? AND status='ready'",
            params![
                form.title.trim(),
                form.artist.trim(),
                form.album.trim(),
                year,
                form.genre.trim(),
                path.as_str()
            ],
        )
        .map_err(actix_web::error::ErrorInternalServerError)?;
    if updated == 0 {
        return Ok(HttpResponse::NotFound().finish());
    }
    tx.commit()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    Ok(HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/library"))
        .finish())
}
