use actix_identity::{Identity, IdentityMiddleware};
use actix_multipart::Multipart;
use actix_session::{SessionMiddleware, storage::CookieSessionStore};
use actix_web::{
    App, Error, HttpMessage, HttpRequest, HttpResponse, HttpServer, Responder,
    cookie::{Key, time::Duration},
    http::{StatusCode, header},
    middleware::Logger,
    web::{self, Data},
};
use anyhow::{Context, Result, anyhow};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use duckdb::{Connection, params};
use flacenc::{bitsink::ByteSink, component::BitRepr, error::Verify, source::MemSource};
use futures_util::TryStreamExt;
use maud::{DOCTYPE, Markup, html};
use metaflac::Tag as FlacTag;
use rand::rngs::OsRng;
use serde::Deserialize;
use std::{env, io::Cursor, sync::Mutex};
use symphonia::core::{
    audio::{AudioBuffer, Signal},
    codecs::DecoderOptions,
    errors::Error as SymphoniaError,
    formats::FormatOptions,
    io::{MediaSourceStream, MediaSourceStreamOptions},
    meta::{MetadataOptions, StandardTagKey, Value},
    probe::Hint,
    sample::i24,
};
use uuid::Uuid;

const SESSION_COOKIE_NAME: &str = "phemius_session";
const MAX_AUDIO_SIZE: usize = 100 * 1024 * 1024;

struct Config {
    port: u16,
    db_path: String,
    invite_secret: Option<String>,
    inference_api: String,
    inference_api_key: Option<String>,
    session_key: Key,
}

struct AppState {
    db: Mutex<Connection>,
    inference: InferenceClient,
    config: Config,
}

struct InferenceClient {
    _http: reqwest::Client,
    api: String,
    api_key: Option<String>,
}

impl InferenceClient {
    fn new(api: String, api_key: Option<String>) -> Result<Self> {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(key) = &api_key {
            headers.insert(
                reqwest::header::AUTHORIZATION,
                reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))?,
            );
        }
        Ok(Self {
            _http: reqwest::Client::builder()
                .default_headers(headers)
                .build()?,
            api,
            api_key,
        })
    }

    fn configured(&self) -> bool {
        !self.api.is_empty()
    }

    fn has_api_key(&self) -> bool {
        self.api_key.is_some()
    }
}

#[derive(Clone)]
struct Song {
    id: String,
    title: String,
    artist: String,
    album: String,
    year: String,
    genre: String,
}

struct ConvertedSong {
    flac: Vec<u8>,
    title: String,
    artist: String,
    album: String,
    year: String,
    genre: String,
}

#[derive(Deserialize)]
struct LoginForm {
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct SignupForm {
    username: String,
    email: String,
    password: String,
    invite: String,
}

#[derive(Deserialize)]
struct InviteForm {
    invite_secret: String,
}

fn database(path: &str) -> Result<Connection> {
    let connection = Connection::open(path).with_context(|| format!("opening DuckDB at {path}"))?;
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS users (
            id VARCHAR PRIMARY KEY,
            username VARCHAR UNIQUE NOT NULL,
            email VARCHAR,
            password_hash VARCHAR NOT NULL,
            created_at VARCHAR NOT NULL
        );
        CREATE TABLE IF NOT EXISTS invites (
            token VARCHAR PRIMARY KEY,
            created_at VARCHAR NOT NULL
        );
        CREATE TABLE IF NOT EXISTS songs (
            id VARCHAR PRIMARY KEY,
            title VARCHAR NOT NULL,
            artist VARCHAR NOT NULL,
            album VARCHAR NOT NULL,
            year VARCHAR NOT NULL,
            genre VARCHAR NOT NULL,
            filename VARCHAR NOT NULL,
            audio BLOB NOT NULL,
            uploaded_by VARCHAR NOT NULL,
            uploaded_at VARCHAR NOT NULL,
            status VARCHAR NOT NULL DEFAULT 'ready'
        );",
    )?;
    let legacy_mp3_rows = connection
        .query_row(
            "SELECT COUNT(*) FROM information_schema.columns WHERE table_name = 'songs' AND column_name = 'mime_type'",
            [],
            |row| row.get::<_, i64>(0),
        )?
        > 0;
    // Upgrade databases created before asynchronous FLAC ingest.
    let _ = connection.execute(
        "ALTER TABLE songs ADD COLUMN status VARCHAR DEFAULT 'ready'",
        [],
    );
    if legacy_mp3_rows {
        connection.execute("UPDATE songs SET status = 'processing'", [])?;
    }
    let _ = connection.execute("ALTER TABLE songs DROP COLUMN mime_type", []);
    let _ = connection.execute("ALTER TABLE songs DROP COLUMN filename", []);
    connection
        .execute_batch("CREATE INDEX IF NOT EXISTS songs_search_idx ON songs (artist, title);")?;
    Ok(connection)
}

type PendingAudio = (String, String, String, String, String, String, Vec<u8>);

fn pending_legacy_audio(db: &Connection) -> Result<Vec<PendingAudio>> {
    let mut stmt = db.prepare(
        "SELECT id,title,artist,album,year,genre,audio FROM songs WHERE status = 'processing' AND audio != X''",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
        ))
    })?;
    rows.collect::<duckdb::Result<Vec<_>>>().map_err(Into::into)
}

fn queue_legacy_transcodes(state: &Data<AppState>) {
    let pending = match state.db.lock() {
        Ok(db) => match pending_legacy_audio(&db) {
            Ok(pending) => pending,
            Err(error) => {
                log::error!("Could not resume pending audio conversions: {error}");
                return;
            }
        },
        Err(error) => {
            log::error!("Could not lock database to resume audio conversions: {error}");
            return;
        }
    };
    if let Ok(db) = state.db.lock()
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

#[allow(clippy::needless_pass_by_value)]
fn layout(title: &str, body: Markup, logged_in: bool) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(layout_markup(title, &body, logged_in).into_string())
}

#[allow(clippy::needless_pass_by_value)]
fn layout_markup(title: &str, body: &Markup, logged_in: bool) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · Phemius" }
                link rel="stylesheet" href="/assets/daisyui.css";
                link rel="stylesheet" href="/assets/app.css";
                script src="/assets/h.js" defer {};
            }
            body {
                header class="site-header" {
                    div class="header-inner" {
                        a class="brand" href="/" { "♫ Phemius" }
                nav class="primary-nav" aria-label="Primary" {
                        @if logged_in {
                            a href="/" { "Chat" }
                            a href="/library" { "Library" }
                            a href="/songs/new" { "Add music" }
                        } @else {
                            a href="/auth/login" { "Log in" }
                        }
                        }
                        @if logged_in {
                            form class="account" method="post" action="/auth/logout" { button class="link-button" type="submit" { "Log out" } }
                        }
                    }
                }
                main class="page-shell" { (body) }
            }
        }
    }
}

async fn static_asset(path: web::Path<String>) -> HttpResponse {
    let (content_type, contents): (&str, &'static [u8]) = match path.as_str() {
        "daisyui.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../static/assets/daisyui.css"),
        ),
        "app.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../static/assets/app.css"),
        ),
        "h.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/assets/h.js"),
        ),
        _ => return HttpResponse::NotFound().finish(),
    };
    HttpResponse::Ok().content_type(content_type).body(contents)
}

fn current_user(identity: Option<&Identity>) -> Option<String> {
    identity?.id().ok()
}

fn password_hash(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|error| anyhow!(error.to_string()))?
        .to_string())
}

fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

async fn up() -> impl Responder {
    HttpResponse::Ok().body("up")
}

async fn version() -> impl Responder {
    HttpResponse::Ok().json(serde_json::json!({"version": env!("CARGO_PKG_VERSION")}))
}

async fn home(state: Data<AppState>, identity: Option<Identity>) -> Result<HttpResponse, Error> {
    if current_user(identity.as_ref()).is_none() {
        let body = html! {
            section class="guest-landing" {
                p class="eyebrow" { "YOUR MUSIC, YOUR SPACE" }
                h1 { "A home for every song." }
                p class="guest-intro" { "Keep your music collection together. Add tracks in common audio formats, search your library, and listen right from your browser." }
                div class="guest-actions" {
                    a class="btn btn-primary" href="/auth/login" { "Log in to your library" }
                    a class="text-link" href="/auth/signup" { "Have an invite? Create an account" }
                }
            }
        };
        return Ok(layout("Your music library", body, false));
    }
    let body = chat_placeholder(state.inference.configured(), state.inference.has_api_key());
    Ok(layout("Chat", body, true))
}

async fn library(
    state: Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if current_user(identity.as_ref()).is_none() {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    }
    let query = web::Query::<SearchQuery>::from_query(req.query_string())
        .map(|query| query.into_inner().q.unwrap_or_default())
        .unwrap_or_default();
    let songs = {
        let db = state
            .db
            .lock()
            .map_err(|error| actix_web::error::ErrorInternalServerError(error.to_string()))?;
        search_songs(&db, &query).map_err(actix_web::error::ErrorInternalServerError)?
    };
    let body = html! {
        div class="page-head" {
            div class="page-title" {
                p class="eyebrow" { "THE COLLECTION" }
                h1 { "Your library" }
            }
            a class="btn btn-primary" href="/songs/new" { "+ Add a song" }
        }
        form class="flex gap-4 mb-4" method="get" action="/" {
            input class="input" type="search" name="q" placeholder="Search titles, artists, albums…" value=(query) aria-label="Search songs" hx-get="/songs/search" hx-target="#library-results" hx-trigger="input changed delay:250ms, search" hx-swap="innerHTML";
            button class="btn btn-outline" type="submit" { "Search" }
        }
        div id="library-results" aria-live="polite" {
            (library_results(&songs, &query))
        }
    };
    Ok(layout("Your music library", body, true))
}

fn chat_placeholder(inference_configured: bool, has_api_key: bool) -> Markup {
    html! {
        section class="chat-page" aria-labelledby="chat-title" {
            div class="chat-heading" {
                p class="eyebrow" { "A QUIET PLACE TO THINK" }
                h1 id="chat-title" { "What’s on your mind?" }
                p { "A simple chat, ready for a conversation." }
            }
            div class="chat-space" aria-label="Chat conversation" {
                div class="chat-welcome" {
                    div class="chat-mark" aria-hidden="true" { "✳" }
                    h2 { "Your conversation starts here" }
                    p { "Messages and replies will appear in this space." }
                }
            }
            form class="chat-composer" aria-label="Message composer" {
                textarea class="textarea" placeholder="Message Phemius…" aria-label="Message" disabled {}
                button class="btn btn-primary" type="button" disabled { "Send" }
                p class="chat-note" {
                    "Chat is coming soon"
                    @if !inference_configured { " · Inference endpoint not configured" }
                    @if inference_configured && !has_api_key { " · Inference API key not set" }
                }
            }
        }
    }
}

async fn library_search(
    state: Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if current_user(identity.as_ref()).is_none() {
        return Ok(HttpResponse::Unauthorized().finish());
    }
    let query = web::Query::<SearchQuery>::from_query(req.query_string())
        .map(|query| query.into_inner().q.unwrap_or_default())
        .unwrap_or_default();
    let songs = {
        let db = state
            .db
            .lock()
            .map_err(|error| actix_web::error::ErrorInternalServerError(error.to_string()))?;
        search_songs(&db, &query).map_err(actix_web::error::ErrorInternalServerError)?
    };
    Ok(HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(library_results(&songs, &query).into_string()))
}

fn library_results(songs: &[Song], query: &str) -> Markup {
    html! {
        @if !query.is_empty() {
            p class="page-meta" { "Showing " (songs.len()) " matches for “" (query) "”" }
        }
        @if songs.is_empty() {
            section class="empty-state" {
                h2 {
                    @if query.is_empty() { "Your library is ready" } @else { "No songs found" }
                }
                p {
                    @if query.is_empty() { "Add a song to get your collection started." }
                    @else { "Try another title, artist, album, or genre." }
                }
                @if query.is_empty() {
                    div class="guest-actions" {
                        a class="btn btn-primary" href="/songs/new" { "Add your first song" }
                    }
                }
            }
        } @else {
            section class="task-list" aria-label="Songs" {
                    @for song in songs {
                        article class="task" {
                            div class="task-body" {
                                h2 class="task-title" { (song.title) }
                                p class="task-note" {
                                    (song.artist)
                                    @if !song.album.is_empty() { " · " (song.album) }
                                    @if !song.genre.is_empty() { " · " (song.genre) }
                                    @if !song.year.is_empty() { " · " (song.year) }
                                }
                            }
                            div class="task-side" {
                                audio controls preload="none" { source src=(format!("/songs/{}/audio", song.id)) type="audio/flac"; }
                            }
                        }
                    }
            }
        }
    }
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

fn search_songs(db: &Connection, query: &str) -> Result<Vec<Song>> {
    let mut stmt = db.prepare(
            "SELECT id,title,artist,album,year,genre FROM songs
         WHERE status = 'ready' AND (? = '' OR title ILIKE '%' || ? || '%' OR artist ILIKE '%' || ? || '%'
            OR album ILIKE '%' || ? || '%' OR genre ILIKE '%' || ? || '%')
         ORDER BY artist,title LIMIT 250",
    )?;
    let rows = stmt.query_map(params![query, query, query, query, query], |row| {
        Ok(Song {
            id: row.get(0)?,
            title: row.get(1)?,
            artist: row.get(2)?,
            album: row.get(3)?,
            year: row.get(4)?,
            genre: row.get(5)?,
        })
    })?;
    rows.collect::<duckdb::Result<Vec<_>>>().map_err(Into::into)
}

async fn login_page() -> HttpResponse {
    let body = html! {
        section class="login-panel" {
            div class="login-intro" {
                p class="eyebrow" { "WELCOME BACK" }
                h1 { "Welcome back." }
                p { "Sign in to continue to Phemius." }
            }
            (login_form())
            p class="login-footnote" { "Need an account? " a class="link" href="/auth/signup" { "Sign up with an invite" } }
        }
    };
    layout("Log in", body, false)
}

fn login_form() -> Markup {
    html! {
        form class="stack-form" method="post" action="/auth/login" {
            div class="field" { label for="username" { "Username" } input class="input" id="username" name="username" required autofocus; }
            div class="field" { label for="password" { "Password" } input class="input" id="password" name="password" type="password" required; }
            div class="form-actions" { button class="btn btn-primary" type="submit" { "Log in" } }
        }
    }
}

async fn login(
    form: web::Form<LoginForm>,
    state: Data<AppState>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    let found = {
        let db = state
            .db
            .lock()
            .map_err(|error| actix_web::error::ErrorInternalServerError(error.to_string()))?;
        db.query_row(
            "SELECT id,password_hash FROM users WHERE username = ?",
            [&form.username],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .ok()
    };
    if let Some((id, _hash)) = found.filter(|(_, hash)| verify_password(&form.password, hash)) {
        Identity::login(&req.extensions(), id)
            .map_err(actix_web::error::ErrorInternalServerError)?;
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/"))
            .finish());
    }
    Ok(HttpResponse::build(StatusCode::UNAUTHORIZED)
        .content_type("text/html; charset=utf-8")
        .body(
            layout_markup(
                "Log in",
                &login_form_error("That username and password didn’t match."),
                false,
            )
            .into_string(),
        ))
}

fn login_form_error(message: &str) -> Markup {
    html! {
        section class="login-panel" {
            div class="login-intro" {
                p class="eyebrow" { "WELCOME BACK" }
                h1 { "Welcome back." }
                p { "Sign in to continue to Phemius." }
            }
            div class="alert alert-error" role="alert" {
                p { (message) }
            }
            (login_form())
            p class="login-footnote" { a class="link" href="/auth/signup" { "Sign up with an invite" } }
        }
    }
}

async fn signup_page(state: Data<AppState>, query: web::Query<SignupQuery>) -> HttpResponse {
    if !invites_enabled(&state) {
        return HttpResponse::NotFound().finish();
    }
    let body = html! {
        section class="card max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "JOIN THE COLLECTION" }
                h1 class="card-title" { "Create your account" }
                p class="opacity-70" { "An invitation is needed to join this private library." }
                form class="stack-form" method="post" action=(format!("/auth/signup{}", query.invite.as_deref().map(|invite| format!("?invite={invite}")).unwrap_or_default())) {
                    div class="field" { label for="invite" { "Invite code" } input class="input" id="invite" name="invite" value=(query.invite.as_deref().unwrap_or("")) required; }
                    div class="field" { label for="username" { "Username" } input class="input" id="username" name="username" minlength="3" maxlength="32" required; }
                    div class="field" { label for="email" { "Email (optional)" } input class="input" id="email" name="email" type="email"; }
                    div class="field" { label for="password" { "Password" } input class="input" id="password" name="password" type="password" minlength="8" required; }
                    div class="form-actions" { button class="btn btn-primary" type="submit" { "Create account" } }
                }
            }
        }
    };
    layout("Create account", body, false)
}

#[derive(Deserialize)]
struct SignupQuery {
    invite: Option<String>,
}

fn invites_enabled(state: &AppState) -> bool {
    state
        .config
        .invite_secret
        .as_ref()
        .is_some_and(|secret| !secret.is_empty())
}

async fn signup(
    form: web::Form<SignupForm>,
    query: web::Query<SignupQuery>,
    state: Data<AppState>,
) -> Result<HttpResponse, Error> {
    if !invites_enabled(&state) {
        return Ok(HttpResponse::NotFound().finish());
    }
    if form.username.trim().len() < 3 || form.username.trim().len() > 32 || form.password.len() < 8
    {
        return Ok(HttpResponse::BadRequest()
            .body("Username must be 3–32 characters and password at least 8 characters."));
    }
    let password_hash =
        password_hash(&form.password).map_err(actix_web::error::ErrorInternalServerError)?;
    let invite = if form.invite.trim().is_empty() {
        query.invite.as_deref().unwrap_or_default()
    } else {
        form.invite.trim()
    };
    let mut db = state
        .db
        .lock()
        .map_err(|error| actix_web::error::ErrorInternalServerError(error.to_string()))?;
    let tx = db
        .transaction()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let valid = tx
        .query_row(
            "SELECT COUNT(*) FROM invites WHERE token = ?",
            [invite],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0)
        > 0;
    if !valid {
        return Ok(
            HttpResponse::BadRequest().body("That invite is invalid or has already been used.")
        );
    }
    let user_id = Uuid::new_v4().to_string();
    let email = form.email.trim();
    let email = (!email.is_empty()).then_some(email);
    if let Err(error) = tx.execute(
        "INSERT INTO users (id,username,email,password_hash,created_at) VALUES (?,?,?,?,?)",
        params![
            user_id,
            form.username.trim(),
            email,
            password_hash,
            chrono::Utc::now().to_rfc3339()
        ],
    ) {
        log::debug!("Signup insert rejected: {error}");
        return Ok(HttpResponse::Conflict().body("That username is already taken."));
    }
    tx.execute("DELETE FROM invites WHERE token = ?", [invite])
        .map_err(actix_web::error::ErrorInternalServerError)?;
    tx.commit()
        .map_err(actix_web::error::ErrorInternalServerError)?;
    Ok(HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/auth/login"))
        .finish())
}

async fn invite_page(state: Data<AppState>) -> HttpResponse {
    if !invites_enabled(&state) {
        return HttpResponse::NotFound().finish();
    }
    let body = html! {
        section class="card max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "LIBRARY ADMIN" }
                h1 class="card-title" { "Create an invite" }
                p class="opacity-70" { "Enter the configured invite secret to generate a one-time signup link." }
                form class="stack-form" method="post" action="/auth/invites" {
                    div class="field" { label for="invite_secret" { "Invite secret" } input class="input" id="invite_secret" name="invite_secret" type="password" required; }
                    div class="form-actions" { button class="btn btn-primary" type="submit" { "Generate invite link" } }
                }
            }
        }
    };
    layout("Create an invite", body, false)
}

async fn create_invite(
    form: web::Form<InviteForm>,
    state: Data<AppState>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if state
        .config
        .invite_secret
        .as_deref()
        .is_none_or(|secret| secret != form.invite_secret)
    {
        return Ok(HttpResponse::Unauthorized().body("Invalid invite secret."));
    }
    let token = Uuid::new_v4().to_string();
    let db = state
        .db
        .lock()
        .map_err(|error| actix_web::error::ErrorInternalServerError(error.to_string()))?;
    db.execute(
        "INSERT INTO invites (token,created_at) VALUES (?,?)",
        params![token, chrono::Utc::now().to_rfc3339()],
    )
    .map_err(actix_web::error::ErrorInternalServerError)?;
    let connection_info = req.connection_info();
    let link = format!(
        "{}://{}/auth/signup?invite={token}",
        connection_info.scheme(),
        connection_info.host()
    );
    log::info!("Generated invite link: {link}");
    let body = html! {
        section class="card max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "INVITE READY" }
                h1 class="card-title" { "Share the link" }
                p class="opacity-70" { "This link can be used once to create an account." }
                p { a class="link link-primary" href=(link) { (link) } }
                a class="btn btn-outline" href="/auth/invites" { "Create another" }
            }
        }
    };
    Ok(layout("Invite created", body, false))
}

async fn logout(identity: Identity) -> HttpResponse {
    identity.logout();
    HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/"))
        .finish()
}

async fn new_song_page(identity: Option<Identity>) -> HttpResponse {
    if current_user(identity.as_ref()).is_none() {
        return HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish();
    }
    let body = html! {
        section class="card max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "GROW YOUR LIBRARY" }
                h1 class="card-title" { "Add a song" }
                p class="opacity-70" { "Audio files up to 100 MB are converted to FLAC and stored in the DuckDB library." }
                form class="stack-form" method="post" action="/songs" enctype="multipart/form-data" {
                    div class="field" { label for="title" { "Title" } input class="input" id="title" name="title" required; }
                    div class="field" { label for="artist" { "Artist" } input class="input" id="artist" name="artist" required; }
                    div class="field" { label for="album" { "Album" } input class="input" id="album" name="album"; }
                    div class="field" { label for="year" { "Year" } input class="input" id="year" name="year" inputmode="numeric"; }
                    div class="field" { label for="genre" { "Genre" } input class="input" id="genre" name="genre"; }
                    div class="field" { label for="audio" { "Audio file" } input class="input" id="audio" name="audio" type="file" accept="audio/*,.mp3,.wav,.flac,.m4a,.ogg,.opus,.aiff,.aif,.caf" required; }
                    div class="form-actions" { button class="btn btn-primary" type="submit" { "Add to library" } }
                }
            }
        }
    };
    layout("Add a song", body, true)
}

async fn upload_song(
    mut multipart: Multipart,
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    let Some(user_id) = current_user(identity.as_ref()) else {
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
    if title.trim().is_empty() || artist.trim().is_empty() || audio.is_empty() {
        return Ok(HttpResponse::BadRequest().body("Provide a title, artist, and audio file."));
    }
    let id = Uuid::new_v4().to_string();
    {
        let db = state
            .db
            .lock()
            .map_err(|error| actix_web::error::ErrorInternalServerError(error.to_string()))?;
        db.execute(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status) VALUES (?,?,?,?,?,?,X'',?,?,?)",
            params![id, title.trim(), artist.trim(), album, year, genre, user_id, chrono::Utc::now().to_rfc3339(), "processing"],
        ).map_err(actix_web::error::ErrorInternalServerError)?;
    }
    let state_for_job = state.clone();
    let song_id = id.clone();
    let metadata = TrackMetadata {
        title,
        artist,
        album,
        year,
        genre,
    };
    tokio::task::spawn_blocking(move || {
        persist_converted_audio(&state_for_job, &song_id, &audio, metadata);
    });
    Ok(HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/"))
        .finish())
}

fn persist_converted_audio(state: &AppState, id: &str, source: &[u8], metadata: TrackMetadata) {
    let Ok(converted) = convert_to_flac(source, metadata) else {
        if let Ok(db) = state.db.lock() {
            let _ = db.execute("DELETE FROM songs WHERE id = ?", [id]);
        }
        log::warn!("Failed to decode or encode uploaded audio for song {id}");
        return;
    };
    if let Ok(db) = state.db.lock()
        && let Err(error) = db.execute(
            "UPDATE songs SET title=?,artist=?,album=?,year=?,genre=?,audio=?,status='ready' WHERE id=?",
            params![converted.title, converted.artist, converted.album, converted.year, converted.genre, converted.flac, id],
        )
    {
        log::error!("Could not save FLAC for song {id}: {error}");
        let _ = db.execute("DELETE FROM songs WHERE id = ?", [id]);
    }
}

async fn play_song(
    path: web::Path<String>,
    state: Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if current_user(identity.as_ref()).is_none() {
        return Ok(HttpResponse::Unauthorized().finish());
    }
    let audio = {
        let db = state
            .db
            .lock()
            .map_err(|error| actix_web::error::ErrorInternalServerError(error.to_string()))?;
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

#[allow(clippy::too_many_lines)]
fn convert_to_flac(source: &[u8], form: TrackMetadata) -> Result<ConvertedSong> {
    let media = MediaSourceStream::new(
        Box::new(Cursor::new(source.to_vec())),
        MediaSourceStreamOptions::default(),
    );
    let hint = Hint::new();
    let probe = symphonia::default::get_probe().format(
        &hint,
        media,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    )?;
    let mut format = probe.format;
    let track = format
        .default_track()
        .ok_or_else(|| anyhow!("audio file has no audio track"))?;
    let track_id = track.id;
    let params = track.codec_params.clone();
    let mut metadata = form;
    let mut source_tags = Vec::new();
    if let Some(revision) = format.metadata().skip_to_latest() {
        for tag in revision.tags() {
            let value = match &tag.value {
                Value::String(value) => value.clone(),
                Value::UnsignedInt(value) => value.to_string(),
                Value::SignedInt(value) => value.to_string(),
                _ => continue,
            };
            source_tags.push((tag.key.clone(), value.clone()));
            let field = match tag.std_key {
                Some(StandardTagKey::TrackTitle) => Some(&mut metadata.title),
                Some(StandardTagKey::Artist) => Some(&mut metadata.artist),
                Some(StandardTagKey::Album) => Some(&mut metadata.album),
                Some(
                    StandardTagKey::Date
                    | StandardTagKey::ReleaseDate
                    | StandardTagKey::OriginalDate,
                ) => Some(&mut metadata.year),
                Some(StandardTagKey::Genre) => Some(&mut metadata.genre),
                _ => None,
            };
            if let Some(field) = field
                && field.is_empty()
            {
                *field = value;
            }
        }
    }
    let mut audio_decoder =
        symphonia::default::get_codecs().make(&params, &DecoderOptions::default())?;
    let mut samples = Vec::new();
    let mut sample_rate = None;
    let mut channels = None;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(error))
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(error) => return Err(error.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let audio_buf = match audio_decoder.decode(&packet) {
            Ok(audio_buf) => audio_buf,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(error) => return Err(error.into()),
        };
        let spec = *audio_buf.spec();
        let num_channels = spec.channels.count();
        if num_channels == 0 || num_channels > 8 {
            return Err(anyhow!("unsupported audio channel count: {num_channels}"));
        }
        if sample_rate.is_some_and(|rate| rate != spec.rate)
            || channels.is_some_and(|count| count != num_channels)
        {
            return Err(anyhow!("audio stream changes format during decoding"));
        }
        sample_rate = Some(spec.rate);
        channels = Some(num_channels);
        let mut integer_audio = AudioBuffer::<i24>::new(audio_buf.capacity() as u64, spec);
        audio_buf.convert(&mut integer_audio);
        for frame in 0..integer_audio.frames() {
            for channel in 0..num_channels {
                samples.push(integer_audio.chan(channel)[frame].inner());
            }
        }
    }
    let sample_rate =
        sample_rate.ok_or_else(|| anyhow!("audio file contains no decodable samples"))?;
    let channels = channels.ok_or_else(|| anyhow!("audio file contains no channels"))?;
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, error)| anyhow!("invalid FLAC encoder configuration: {error}"))?;
    let pcm = MemSource::from_samples(&samples, channels, 24, sample_rate as usize);
    let stream = flacenc::encode_with_fixed_block_size(&config, pcm, config.block_size)
        .map_err(|error| anyhow!("FLAC encoding failed: {error}"))?;
    let mut sink = ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|error| anyhow!("FLAC stream serialization failed: {error}"))?;
    let mut flac = sink.into_inner();
    if flac.is_empty() || !flac.starts_with(b"fLaC") {
        return Err(anyhow!("FLAC encoder returned an invalid stream"));
    }
    let original_metadata_end = flac_metadata_end(&flac)?;
    let mut tag = FlacTag::read_from(&mut Cursor::new(flac.as_slice()))?;
    for (key, value) in source_tags {
        tag.set_vorbis(key, vec![value]);
    }
    tag.set_vorbis("TITLE", vec![metadata.title.clone()]);
    tag.set_vorbis("ARTIST", vec![metadata.artist.clone()]);
    if !metadata.album.is_empty() {
        tag.set_vorbis("ALBUM", vec![metadata.album.clone()]);
    }
    if !metadata.year.is_empty() {
        tag.set_vorbis("DATE", vec![metadata.year.clone()]);
    }
    if !metadata.genre.is_empty() {
        tag.set_vorbis("GENRE", vec![metadata.genre.clone()]);
    }
    let mut tagged = Vec::new();
    tag.write_to(&mut tagged)?;
    if original_metadata_end > flac.len() {
        return Err(anyhow!("invalid FLAC metadata length"));
    }
    tagged.extend_from_slice(&flac[original_metadata_end..]);
    flac.clear();
    Ok(ConvertedSong {
        flac: tagged,
        title: metadata.title,
        artist: metadata.artist,
        album: metadata.album,
        year: metadata.year,
        genre: metadata.genre,
    })
}

fn flac_metadata_end(flac: &[u8]) -> Result<usize> {
    if !flac.starts_with(b"fLaC") {
        return Err(anyhow!("invalid FLAC header"));
    }
    let mut offset = 4;
    loop {
        let header = flac
            .get(offset..offset + 4)
            .ok_or_else(|| anyhow!("truncated FLAC metadata"))?;
        let is_last = header[0] & 0x80 != 0;
        let block_length =
            (usize::from(header[1]) << 16) | (usize::from(header[2]) << 8) | usize::from(header[3]);
        offset = offset
            .checked_add(4 + block_length)
            .ok_or_else(|| anyhow!("FLAC metadata length overflow"))?;
        if offset > flac.len() {
            return Err(anyhow!("truncated FLAC metadata block"));
        }
        if is_last {
            return Ok(offset);
        }
    }
}

struct TrackMetadata {
    title: String,
    artist: String,
    album: String,
    year: String,
    genre: String,
}

fn config_from_env() -> Result<Config> {
    let db_path = env::var("DB_PATH").unwrap_or_else(|_| "phemius.duckdb".to_string());
    if env::var("RESET_DB").is_ok_and(|value| value == "true")
        && std::path::Path::new(&db_path).exists()
    {
        std::fs::remove_file(&db_path)
            .with_context(|| format!("removing database at {db_path}"))?;
    }
    let session_key = if let Ok(secret) = env::var("SESSION_SECRET") {
        Key::try_from(secret.as_bytes())
            .map_err(|_| anyhow!("SESSION_SECRET must contain at least 64 bytes"))?
    } else {
        log::warn!("SESSION_SECRET is unset; sessions will be invalidated when the app restarts");
        Key::generate()
    };
    Ok(Config {
        port: env::var("PORT")
            .ok()
            .and_then(|port| port.parse().ok())
            .unwrap_or(8080),
        db_path,
        invite_secret: env::var("INVITE_SECRET")
            .ok()
            .filter(|secret| !secret.is_empty()),
        inference_api: env::var("INFERENCE_API")
            .unwrap_or_else(|_| "https://opencode.ai/inference".to_string())
            .trim_end_matches('/')
            .to_string(),
        inference_api_key: env::var("INFERENCE_API_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty()),
        session_key,
    })
}

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let config = config_from_env().expect("valid application configuration");
    let connection = database(&config.db_path).expect("DuckDB initialization failed");
    let port = config.port;
    let state = Data::new(AppState {
        db: Mutex::new(connection),
        inference: InferenceClient::new(
            config.inference_api.clone(),
            config.inference_api_key.clone(),
        )
        .expect("valid inference client configuration"),
        config,
    });
    queue_legacy_transcodes(&state);
    log::info!("Phemius listening on http://0.0.0.0:{port}");
    HttpServer::new(move || {
        App::new()
            .app_data(state.clone())
            .app_data(web::PayloadConfig::new(MAX_AUDIO_SIZE + 1024 * 1024))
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
            .route("/assets/{file}", web::get().to(static_asset))
            .route("/", web::get().to(home))
            .route("/library", web::get().to(library))
            .route("/songs/search", web::get().to(library_search))
            .route("/auth/login", web::get().to(login_page))
            .route("/auth/login", web::post().to(login))
            .route("/auth/signup", web::get().to(signup_page))
            .route("/auth/signup", web::post().to(signup))
            .route("/auth/invites", web::get().to(invite_page))
            .route("/auth/invites", web::post().to(create_invite))
            .route("/auth/logout", web::post().to(logout))
            .route("/songs/new", web::get().to(new_song_page))
            .route("/songs", web::post().to(upload_song))
            .route("/songs/{id}/audio", web::get().to(play_song))
    })
    .bind(("0.0.0.0", port))?
    .run()
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duckdb_stores_flac_blobs_and_searches_track_metadata() {
        let db = database(":memory:").expect("initialize in-memory DuckDB");
        db.execute(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
             VALUES (?,?,?,?,?,?,?,?,?,?)",
            params![
                "song-1", "Blue in Green", "Miles Davis", "Kind of Blue", "1959", "Jazz",
                vec![0x66_u8, 0x4c, 0x61, 0x43], "user-1", "2026-01-01", "ready"
            ],
        ).expect("insert test song");

        let results = search_songs(&db, "miles").expect("search by artist");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "Blue in Green");
        assert_eq!(search_songs(&db, "jazz").expect("search by genre").len(), 1);

        let stored_audio: Vec<u8> = db
            .query_row("SELECT audio FROM songs WHERE id = ?", ["song-1"], |row| {
                row.get(0)
            })
            .expect("read stored FLAC bytes");
        assert_eq!(stored_audio, [0x66, 0x4c, 0x61, 0x43]);
        assert_eq!(search_songs(&db, "").expect("list songs").len(), 1);
    }

    #[test]
    fn recovery_queries_handle_blob_audio() {
        let db = database(":memory:").expect("initialize in-memory DuckDB");
        db.execute_batch(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
             VALUES ('pending-with-audio','Title','Artist','','','',X'0102','user-1','2026-01-01','processing'),
                    ('pending-empty','Title','Artist','','','',X'','user-1','2026-01-01','processing');",
        )
        .expect("insert pending songs");

        let pending = pending_legacy_audio(&db).expect("load pending audio");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, "pending-with-audio");

        db.execute(
            "DELETE FROM songs WHERE status = 'processing' AND audio = X''",
            [],
        )
        .expect("remove empty pending audio");
        let remaining: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM songs WHERE status = 'processing'",
                [],
                |row| row.get(0),
            )
            .expect("count pending songs");
        assert_eq!(remaining, 1);
    }

    #[test]
    fn ranges_support_both_explicit_and_suffix_forms() {
        assert_eq!(parse_byte_range("bytes=2-5", 10), Some((2, 5)));
        assert_eq!(parse_byte_range("bytes=7-", 10), Some((7, 9)));
        assert_eq!(parse_byte_range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(parse_byte_range("bytes=12-", 10), None);
    }

    #[test]
    fn transcodes_wav_to_tagged_flac_in_memory() {
        let samples: Vec<i16> = (0..800).map(|sample| sample * 20 - 8_000).collect();
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        let data_length = u32::try_from(samples.len() * 2).expect("small WAV test data");
        wav.extend_from_slice(&(36_u32 + data_length).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&8_000_u32.to_le_bytes());
        wav.extend_from_slice(&16_000_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_length.to_le_bytes());
        for sample in samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }

        let converted = convert_to_flac(
            &wav,
            TrackMetadata {
                title: "Form title".to_string(),
                artist: "Form artist".to_string(),
                album: String::new(),
                year: String::new(),
                genre: String::new(),
            },
        )
        .expect("convert WAV");
        assert!(converted.flac.starts_with(b"fLaC"));
        assert_eq!(converted.title, "Form title");
        assert_eq!(converted.artist, "Form artist");
        let tags = FlacTag::read_from(&mut Cursor::new(converted.flac.as_slice()))
            .expect("read FLAC tags");
        assert_eq!(
            tags.get_vorbis("TITLE")
                .and_then(|mut values| values.next()),
            Some("Form title")
        );
    }

    #[test]
    fn passwords_are_hashed_and_verified() {
        let hash = password_hash("correct horse battery staple").expect("hash password");
        assert!(verify_password("correct horse battery staple", &hash));
        assert!(!verify_password("wrong password", &hash));
    }
}
