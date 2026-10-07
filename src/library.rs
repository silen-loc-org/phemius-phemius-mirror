use crate::{
    auth::active_user,
    db::{self, Song},
    state::{AppState, database},
    views::layout,
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpRequest, HttpResponse,
    http::header,
    web::{self, Data},
};
use maud::{Markup, html};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
}

/// Reads the `q` search term from the query string, tolerating malformed input.
pub fn search_term(req: &HttpRequest) -> String {
    web::Query::<SearchQuery>::from_query(req.query_string())
        .map(|query| query.into_inner().q.unwrap_or_default())
        .unwrap_or_default()
}

pub async fn library(
    state: Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    }
    let query = search_term(&req);
    let songs = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db::search_songs(&db, &query).map_err(actix_web::error::ErrorInternalServerError)?
    };
    let body = html! {
        div class="page-head" {
            div class="page-title" {
                p class="eyebrow" { "THE COLLECTION" }
                h1 { "Your library" }
            }
            a class="btn btn-primary btn-sm" href="/songs/new" { "+ Add a song" }
        }
        form class="library-search join" method="get" action="/" {
            input class="input join-item" type="search" name="q" placeholder="Search titles, artists, albums…" value=(query) aria-label="Search songs" hx-get="/songs/search" hx-target="#library-results" hx-trigger="input changed delay:250ms, search" hx-swap="innerHTML";
            button class="btn btn-outline join-item" type="submit" { "Search" }
        }
        div id="library-results" aria-live="polite" {
            (library_results(&songs, &query))
        }
    };
    Ok(layout("Your music library", body, true))
}

/// The htmx fragment backing the library's live search box.
pub async fn library_search(
    state: Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::Unauthorized().finish());
    }
    let query = search_term(&req);
    let songs = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db::search_songs(&db, &query).map_err(actix_web::error::ErrorInternalServerError)?
    };
    Ok(HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(library_results(&songs, &query).into_string()))
}

/// Renders the song list, or the empty state when there is nothing to show.
pub fn library_results(songs: &[Song], query: &str) -> Markup {
    html! {
        @if !query.is_empty() {
            p class="page-meta" { "Showing " (songs.len()) " matches for “" (query) "”" }
        }
        @if songs.is_empty() {
            section class="card card-dash empty-state" {
                div class="card-body" {
                    h2 class="card-title" {
                        @if query.is_empty() { "Your library is ready" } @else { "No songs found" }
                    }
                    p {
                        @if query.is_empty() { "Add a song to get your collection started." }
                        @else { "Try another title, artist, album, or genre." }
                    }
                    @if query.is_empty() {
                        div class="card-actions guest-actions" {
                            a class="btn btn-primary" href="/songs/new" { "Add your first song" }
                        }
                    }
                }
            }
        } @else {
            section class="list task-list" aria-label="Songs" {
                    @for song in songs {
                        article class="list-row task" {
                            div class="task-body list-col-grow" {
                                h2 class="task-title" { (song.title) }
                                p class="task-note" {
                                    (song.artist)
                                    @if !song.album.is_empty() { " · " (song.album) }
                                    @if !song.genre.is_empty() { " · " (song.genre) }
                                    @if !song.year.is_empty() { " · " (song.year) }
                                }
                            }
                            div class="task-side" {
                                a class="btn btn-outline" href=(format!("/songs/{}/edit", song.id)) { "Edit" }
                                @if song.has_audio {
                                    audio controls preload="none" { source src=(format!("/songs/{}/audio", song.id)) type="audio/flac"; }
                                }
                            }
                        }
                    }
            }
        }
    }
}
