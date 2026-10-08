use crate::{
    auth::{active_user, is_admin, is_guest},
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

mod csv_import;
pub use csv_import::csv_import;

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub tab: Option<String>,
}

#[derive(Deserialize)]
pub struct SongPageQuery {
    pub q: Option<String>,
    pub page: Option<usize>,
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
    let guest = is_guest(&state, identity.as_ref())?;
    let can_edit_songs = !guest;
    let admin = is_admin(&state, identity.as_ref())?;
    let query = search_term(&req);
    let selected_tab = web::Query::<SearchQuery>::from_query(req.query_string())
        .ok()
        .and_then(|query| query.into_inner().tab)
        .filter(|tab| tab == "import" && can_edit_songs)
        .map_or("songs", |_| "import");
    let body = if selected_tab == "import" {
        csv_import_markup(&state)
    } else {
        let (songs, has_more) = {
            let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
            db::search_songs_page(&db, &query, 1, guest)
                .map_err(actix_web::error::ErrorInternalServerError)?
        };
        html! {
            div class="page-head" {
                div class="page-title" {
                    p class="eyebrow" { "THE COLLECTION" }
                    h1 { "Your library" }
                }
            }
            form class="library-search join" method="get" action="/library" {
                input class="input join-item" type="search" name="q" placeholder="Search titles, artists, albums…" value=(query) aria-label="Search songs" hx-get="/songs/search" hx-target="#library-results" hx-trigger="input changed delay:250ms, search" hx-swap="innerHTML";
                button class="btn btn-outline join-item" type="submit" { "Search" }
            }
            div id="library-results" aria-live="polite" {
                (library_results(&songs, &query, has_more, 1, can_edit_songs))
            }
        }
    };
    let workspace = crate::views::library_workspace(selected_tab, &body, can_edit_songs);
    let page_title = if selected_tab == "import" {
        "Import CSV"
    } else {
        "Your music library"
    };
    if crate::views::is_htmx(&req) {
        return Ok(crate::views::fragment(page_title, workspace));
    }
    Ok(layout(page_title, &workspace, true, admin))
}

fn csv_import_markup(state: &AppState) -> Markup {
    html! {
        section class="docs-page csv-import-page" aria-label="Import songs from CSV" {
            div class="page-head" {
                div class="page-title" {
                    p class="eyebrow" { "THE COLLECTION" }
                    h1 { "Import songs from CSV" }
                }
            }
            section class="card card-border csv-import-card" {
                div class="card-body gap-3" {
                    p class="opacity-70" { "Choose a CSV file and preview the detected columns. Extra columns are ignored." }
                    @if !state.inference.configured() {
                        div class="alert alert-warning" role="status" { "CSV column matching requires inference to be configured." }
                    }
                    form id="csv-import-form" hx-post="/songs/import" hx-target="#csv-import-preview" hx-swap="innerHTML" hx-encoding="multipart/form-data" hx-indicator="#csv-preview-loading" {
                        div class="field" {
                            label class="label" for="csv-file" { "CSV file" }
                            input class="file-input file-input-sm" id="csv-file" type="file" name="csv_file" accept=".csv,text/csv" required;
                            p class="field-hint" { "Supports headered or headerless CSV files up to 5 MB." }
                        }
                        div class="form-actions" {
                            button class="btn btn-primary btn-sm" type="submit" disabled[!state.inference.configured()] {
                                span class="loading loading-spinner loading-xs htmx-indicator" id="csv-preview-loading" aria-hidden="true" {}
                                "Preview columns"
                            }
                        }
                        div id="csv-import-preview" aria-live="polite" {}
                    }
                }
            }
        }
    }
}

pub async fn library_search(
    state: Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::Unauthorized().finish());
    }
    let guest = is_guest(&state, identity.as_ref())?;
    let can_edit_songs = !guest;
    let query = search_term(&req);
    let (songs, has_more) = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db::search_songs_page(&db, &query, 1, guest)
            .map_err(actix_web::error::ErrorInternalServerError)?
    };
    Ok(HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(library_results(&songs, &query, has_more, 1, can_edit_songs).into_string()))
}

pub async fn library_page(
    state: Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::Unauthorized().finish());
    }
    let guest = is_guest(&state, identity.as_ref())?;
    let can_edit_songs = !guest;
    let query = match web::Query::<SongPageQuery>::from_query(req.query_string()) {
        Ok(query) => query.into_inner(),
        Err(_) => SongPageQuery {
            q: None,
            page: None,
        },
    };
    let search = query.q.unwrap_or_default();
    let page = query.page.unwrap_or(1).max(1);
    let (songs, has_more) = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db::search_songs_page(&db, &search, page, guest)
            .map_err(actix_web::error::ErrorInternalServerError)?
    };
    Ok(HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(song_rows(&songs, &search, page, has_more, can_edit_songs).into_string()))
}

/// Renders the song list, or the empty state when there is nothing to show.
pub fn library_results(
    songs: &[Song],
    query: &str,
    has_more: bool,
    page: usize,
    can_edit_songs: bool,
) -> Markup {
    html! {
        @if !query.is_empty() {
            p class="page-meta" { "Search results for “" (query) "”" }
        }
        @if songs.is_empty() {
            section class="card card-dash empty-state" {
                div class="card-body" {
                    h2 class="card-title" {
                        @if query.is_empty() { "Your library is ready" } @else { "No songs found" }
                    }
                    p {
                        @if query.is_empty() {
                            @if can_edit_songs { "Add a song to get your collection started." }
                            @else { "Your collection is ready to browse." }
                        } @else {
                            "Try another title, artist, album, or genre."
                        }
                    }
                    @if query.is_empty() && can_edit_songs {
                        div class="card-actions guest-actions" {
                            a class="btn btn-primary" href="/songs/new" { "Add your first song" }
                        }
                    }
                }
            }
        } @else {
            section class="list task-list" aria-label="Songs" {
                (song_rows(songs, query, page, has_more, can_edit_songs))
            }
        }
    }
}

fn song_rows(
    songs: &[Song],
    query: &str,
    page: usize,
    has_more: bool,
    can_edit_songs: bool,
) -> Markup {
    let query_json = serde_json::to_string(query).unwrap_or_else(|_| "\"\"".to_string());
    html! {
        @for song in songs {
            article class="list-row task" {
                div class="task-body list-col-grow" {
                    h2 class="task-title" {
                        (song.title)
                        @if song.profanity == Some(true) {
                            span class="badge badge-ghost content-flag" { "Profanity / sexual content" }
                        }
                    }
                    p class="task-note" {
                        (song.artist)
                        @if !song.album.is_empty() { " · " (song.album) }
                        @if !song.genre.is_empty() { " · " (song.genre) }
                        @if !song.year.is_empty() { " · " (song.year) }
                    }
                }
                div class="task-side" {
                    @if can_edit_songs {
                        a class="btn btn-outline" href=(format!("/songs/{}/edit", song.id)) { "Edit" }
                    }
                    @if song.has_audio {
                        audio controls preload="none" { source src=(format!("/songs/{}/audio", song.id)) type="audio/flac"; }
                    }
                }
            }
        }
        @if has_more {
            div class="library-load-more" hx-get=(format!("/songs/page?page={}", page.saturating_add(1))) hx-vals=(format!(r#"{{"q":{query_json}}}"#)) hx-swap="outerHTML" hx-trigger="revealed" role="status" {
                span class="loading loading-spinner loading-sm" aria-hidden="true" {}
                " Loading more songs…"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_library_markup_hides_song_editing_controls() {
        let markup = library_results(&[], "", false, 1, false).into_string();

        assert!(!markup.contains("/songs/new"));
        assert!(!markup.contains("Import CSV"));
        assert!(markup.contains("Your collection is ready to browse."));

        let songs = [Song {
            id: "song-1".to_string(),
            title: "A song".to_string(),
            artist: "An artist".to_string(),
            album: String::new(),
            year: String::new(),
            genre: String::new(),
            has_audio: false,
            profanity: None,
        }];
        let guest_rows = library_results(&songs, "", false, 1, false).into_string();
        let member_rows = library_results(&songs, "", false, 1, true).into_string();

        assert!(!guest_rows.contains("/songs/song-1/edit"));
        assert!(member_rows.contains("/songs/song-1/edit"));

        let flagged = Song {
            profanity: Some(true),
            ..songs[0].clone()
        };
        let flagged_row = library_results(&[flagged], "", false, 1, true).into_string();
        assert!(flagged_row.contains("Profanity / sexual content"));
    }
}
