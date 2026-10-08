//! Phemius: a small, private music library with an AI chat companion.
//!
//! `main` only wires the server together; behaviour lives in the modules below:
//!
//! - [`config`]: environment-driven settings
//! - [`db`]: `DuckDB` schema, lazy connection, and queries
//! - [`agent`]: inference, turn orchestration, and guarded library tools
//! - [`state`]: shared per-application state
//! - [`agent::inference`]: inference gateway client and SSE helpers
//! - [`audio`]: decoding and FLAC encoding
//! - [`auth`], [`library`], [`songs`], [`chat`], [`genre`]: request handlers
//! - [`views`], [`assets`]: markup shell and embedded static files

mod agent;
mod api;
mod assets;
mod audio;
mod auth;
mod chat;
mod config;
mod db;
mod docs;
mod genre;
mod library;
mod profanity;
mod songs;
mod sql;
mod state;
mod views;
mod youtube;

use crate::{
    agent::InferenceClient, config::SESSION_COOKIE_NAME, db::LazyDatabase, songs::MAX_AUDIO_SIZE,
    state::AppState, youtube::YouTubeClient,
};
use actix_identity::{Identity, IdentityMiddleware};
use actix_session::{SessionMiddleware, storage::CookieSessionStore};
use actix_web::{
    App, Error, HttpResponse, HttpServer, Responder,
    cookie::time::Duration,
    middleware::Logger,
    web::{self, Data},
};
use maud::html;
use std::{env, sync::Once};

async fn up() -> impl Responder {
    HttpResponse::Ok().body("up")
}

async fn version() -> impl Responder {
    HttpResponse::Ok().json(serde_json::json!({"version": env!("CARGO_PKG_VERSION")}))
}

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    let _ = dotenvy::dotenv();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let config = config::from_env().expect("valid application configuration");
    let port = config.port;
    let state = Data::new(AppState {
        db: LazyDatabase::new(
            config.db_path.clone(),
            config.reset_db,
            config.admin_username.clone(),
        ),
        pending_resumed: Once::new(),
        inference: InferenceClient::new(
            config.inference_api.clone(),
            config.inference_api_key.as_deref(),
        )
        .expect("valid inference client configuration"),
        youtube: YouTubeClient::new().expect("valid YouTube client configuration"),
        config,
        profanity_job: std::sync::Mutex::new(None),
    });
    log::info!("Phemius listening on http://0.0.0.0:{port}; DuckDB opens on first request");
    HttpServer::new(move || {
        App::new()
            .app_data(state.clone())
            .app_data(web::PayloadConfig::new(MAX_AUDIO_SIZE + 1024 * 1024))
            .app_data(web::FormConfig::default().limit(4 * 1024 * 1024))
            .app_data(web::JsonConfig::default().limit(1024 * 1024).error_handler(
                |error, _request| {
                    use actix_web::ResponseError;
                    let status = error.status_code();
                    actix_web::error::InternalError::from_response(
                        error,
                        HttpResponse::build(status)
                            .json(serde_json::json!({"error": "Invalid JSON request."})),
                    )
                    .into()
                },
            ))
            .wrap(Logger::default())
            .wrap(IdentityMiddleware::default())
            .wrap(
                SessionMiddleware::builder(
                    CookieSessionStore::default(),
                    state.config.session_key.clone(),
                )
                .cookie_name(SESSION_COOKIE_NAME.to_string())
                .cookie_secure(env::var("COOKIE_SECURE").is_ok_and(|value| value == "true"))
                .session_lifecycle(
                    actix_session::config::PersistentSession::default()
                        .session_ttl(Duration::days(30)),
                )
                .build(),
            )
            .route("/up", web::get().to(up))
            .route("/version", web::get().to(version))
            .route("/assets/{file}", web::get().to(assets::static_asset))
            .route("/", web::get().to(home))
            .route("/chat", web::post().to(chat::chat))
            .route("/docs", web::get().to(docs::page))
            .route("/api-docs", web::get().to(docs::api_page))
            .service(
                web::resource("/api/v1/songs")
                    .route(web::get().to(api::get_songs))
                    .route(web::post().to(api::add_songs)),
            )
            .route("/admin/api-keys", web::get().to(api::api_keys_page))
            .route("/admin/api-keys", web::post().to(api::create_api_key))
            .route("/admin/profanity", web::get().to(profanity::admin_page))
            .route("/admin/profanity", web::post().to(profanity::start_job))
            .route(
                "/admin/api-keys/{id}/revoke",
                web::post().to(api::revoke_api_key),
            )
            .route("/sql", web::get().to(sql::page))
            .route("/sql", web::post().to(sql::query))
            .route("/library", web::get().to(library::library))
            .route("/debug", web::get().to(chat::debug_page))
            .route(
                "/debug/conversations",
                web::get().to(chat::debug_conversations_page),
            )
            .route(
                "/debug/users/{id}/password",
                web::post().to(auth::reset_user_password),
            )
            .route(
                "/debug/users/{id}/delete",
                web::post().to(auth::remove_user),
            )
            .route("/songs/search", web::get().to(library::library_search))
            .route("/songs/page", web::get().to(library::library_page))
            .route("/songs/import", web::post().to(library::csv_import))
            .route("/songs/suggest-genre", web::post().to(genre::suggest_genre))
            .route(
                "/songs/youtube-metadata",
                web::post().to(songs::youtube_metadata),
            )
            .route("/songs/new", web::get().to(songs::new_song_page))
            .route("/songs", web::post().to(songs::upload_song))
            .route("/songs/{id}/edit", web::get().to(songs::edit_song_page))
            .route("/songs/{id}", web::post().to(songs::update_song))
            .route("/songs/{id}/audio", web::get().to(songs::play_song))
            .route("/auth/login", web::get().to(auth::login_page))
            .route("/auth/login", web::post().to(auth::login))
            .route("/auth/signup", web::get().to(auth::signup_page))
            .route("/auth/signup", web::post().to(auth::signup))
            .route("/auth/invites", web::get().to(auth::invite_page))
            .route("/auth/invites", web::post().to(auth::create_invite))
            .route("/auth/guests", web::post().to(auth::create_guest_invite))
            .route("/auth/guest", web::get().to(auth::guest_login_page))
            .route("/auth/guest/claim", web::post().to(auth::guest_claim))
            .route("/auth/logout", web::post().to(auth::logout))
    })
    .bind(("0.0.0.0", port))?
    .run()
    .await
}

/// Landing page: a pitch for guests, the chat surface for signed-in users.
async fn home(state: Data<AppState>, identity: Option<Identity>) -> Result<HttpResponse, Error> {
    if auth::active_user(&state, identity.as_ref())?.is_none() {
        let body = html! {
            section class="hero guest-landing" {
                div class="hero-content" {
                    div class="guest-copy" {
                        p class="eyebrow" { "YOUR MUSIC, YOUR SPACE" }
                        h1 { "A home for every song." }
                        p class="guest-intro" { "Keep your music collection together. Add tracks in common audio formats, search your library, and listen right from your browser." }
                        div class="guest-actions" {
                            a class="btn btn-primary" href="/auth/login" { "Log in to your library" }
                            @if auth::invites_enabled(&state) {
                                a class="link link-primary" href="/auth/signup" { "Have an invitation? Create an account" }
                            }
                        }
                    }
                }
            }
        };
        return Ok(views::layout(
            "Your music library",
            &body,
            false,
            false,
            false,
        ));
    }
    let admin = auth::is_admin(&state, identity.as_ref())?;
    let can_edit_songs = !auth::is_guest(&state, identity.as_ref())?;
    let body = chat::chat_page(state.inference.configured());
    Ok(views::layout("Chat", &body, true, admin, can_edit_songs))
}
