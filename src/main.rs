use actix_identity::{Identity, IdentityMiddleware};
use actix_multipart::Multipart;
use actix_session::{SessionMiddleware, storage::CookieSessionStore};
use actix_web::{
    App, Error, HttpMessage, HttpRequest, HttpResponse, HttpServer, Responder,
    cookie::{Key, time::Duration},
    http::{StatusCode, header},
    middleware::Logger,
    web::{self, Bytes, Data},
};
use anyhow::{Context, Result, anyhow};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use duckdb::{Connection, params};
use flacenc::{bitsink::ByteSink, component::BitRepr, error::Verify, source::MemSource};
use futures_util::{StreamExt, TryStreamExt};
use maud::{DOCTYPE, Markup, html};
use metaflac::Tag as FlacTag;
use rand::rngs::OsRng;
use serde::Deserialize;
use std::{
    env,
    io::Cursor,
    sync::{Mutex, MutexGuard, Once, OnceLock},
};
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
const DEFAULT_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

struct Config {
    port: u16,
    db_path: String,
    reset_db: bool,
    invite_secret: Option<String>,
    inference_api: String,
    inference_api_key: Option<String>,
    inference_model: String,
    session_key: Key,
    cache_control: String,
}

struct AppState {
    db: LazyDatabase,
    pending_resumed: Once,
    inference: InferenceClient,
    config: Config,
}

/// Holds the `DuckDB` connection until the first request needs it.
///
/// Startup deliberately does not touch the database: a new instance binds its
/// port and answers `/up` even while the previous instance still holds the
/// `DuckDB` file lock, so a restart does not have to wait for the old process to
/// exit. The schema migration runs once, on first use, and later calls reuse the
/// same connection. If the lock is still held at that point the request fails
/// with an explanatory error and the next request tries again.
struct LazyDatabase {
    path: String,
    reset_db: bool,
    connection: OnceLock<Mutex<Connection>>,
    /// Serializes the one-time open so concurrent first requests share a
    /// single attempt instead of racing on the database file.
    opening: Mutex<()>,
}

impl LazyDatabase {
    fn new(path: String, reset_db: bool) -> Self {
        Self {
            path,
            reset_db,
            connection: OnceLock::new(),
            opening: Mutex::new(()),
        }
    }

    /// Opens and migrates the database unless it is already open.
    fn open(&self) -> Result<()> {
        if self.connection.get().is_some() {
            return Ok(());
        }
        let _opening = self
            .opening
            .lock()
            .map_err(|error| anyhow!("database open lock poisoned: {error}"))?;
        if self.connection.get().is_some() {
            return Ok(());
        }
        match open_database(&self.path, self.reset_db) {
            Ok(connection) => {
                log::info!("Opened DuckDB at {}", self.path);
                let _ = self.connection.set(Mutex::new(connection));
                Ok(())
            }
            Err(error) => {
                let details = format!("{error:#}");
                if is_lock_conflict(&details) {
                    log::warn!(
                        "DuckDB at {} is locked by another instance ({details}); retrying on the next request",
                        self.path
                    );
                    return Err(anyhow!(
                        "DuckDB at {} is locked by another running instance; stop that instance or point DB_PATH at a different file",
                        self.path
                    ));
                }
                log::error!("Could not open DuckDB at {}: {details}", self.path);
                Err(error)
            }
        }
    }

    /// The shared connection, opening the database on first use.
    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.open()?;
        self.connection
            .get()
            .expect("connection initialized above")
            .lock()
            .map_err(|error| anyhow!("database mutex poisoned: {error}"))
    }
}

struct InferenceClient {
    http: reqwest::Client,
    api: String,
}

impl InferenceClient {
    fn new(api: String, api_key: Option<&str>) -> Result<Self> {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(key) = api_key {
            headers.insert(
                reqwest::header::AUTHORIZATION,
                reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))?,
            );
        }
        Ok(Self {
            http: reqwest::Client::builder()
                .default_headers(headers)
                .timeout(std::time::Duration::from_secs(90))
                .build()?,
            api,
        })
    }

    fn configured(&self) -> bool {
        !self.api.is_empty()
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
    has_audio: bool,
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

#[derive(Clone, Deserialize, serde::Serialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Deserialize)]
struct ChatRequest {
    messages: Vec<ChatMessage>,
    conversation_id: Option<String>,
}

#[derive(Deserialize)]
struct GenreSuggestionRequest {
    title: String,
    artist: String,
    album: String,
    year: String,
}

#[derive(Deserialize)]
struct EditSongForm {
    title: String,
    artist: String,
    album: String,
    year: String,
    genre: String,
}

const CONVERSATION_PAGE_SIZE: usize = 20;

struct StoredConversation {
    id: String,
    messages: String,
    created_at: String,
    updated_at: String,
}

/// Opens `DuckDB` at `path`, migrating the schema and applying `RESET_DB`.
///
/// Only called from [`LazyDatabase::open`], so the schema changes run exactly
/// once per process. A lock conflict is reported to the caller instead of being
/// waited out: the HTTP server is already listening, so the next request can
/// succeed once the other instance has released the file.
fn open_database(path: &str, reset_db: bool) -> Result<Connection> {
    if reset_db && std::path::Path::new(path).exists() {
        std::fs::remove_file(path).with_context(|| format!("removing database at {path}"))?;
    }
    let connection = Connection::open(path).with_context(|| format!("opening DuckDB at {path}"))?;
    migrate(&connection)?;
    if reset_db {
        seed_admin(&connection)?;
        log::info!("Seeded admin account; log in with username 'admin' and password 'admin'");
    }
    Ok(connection)
}

fn is_lock_conflict(message: &str) -> bool {
    message.contains("Could not set lock") || message.contains("Conflicting lock")
}

fn migrate(connection: &Connection) -> Result<()> {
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
        CREATE TABLE IF NOT EXISTS ai_conversations (
            id VARCHAR PRIMARY KEY,
            user_id VARCHAR NOT NULL,
            model VARCHAR NOT NULL,
            messages VARCHAR NOT NULL,
            created_at VARCHAR NOT NULL,
            updated_at VARCHAR NOT NULL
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
    Ok(())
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
    let pending = match state.db.connection() {
        Ok(db) => match pending_legacy_audio(&db) {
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

/// The shared database handle used by request handlers.
///
/// `DuckDB` is opened and migrated on the first call, so a fresh instance serves
/// `/up` while a previous one may still hold the file lock. Once the database is
/// available, conversions left unfinished by an earlier instance are resumed.
fn database(state: &Data<AppState>) -> Result<MutexGuard<'_, Connection>> {
    state.db.open()?;
    state
        .pending_resumed
        .call_once(|| queue_legacy_transcodes(state));
    state.db.connection()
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
        html lang="en" data-theme="scholastic" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                link rel="icon" type="image/svg+xml" href=(format!("/assets/music-spell.svg?v={APP_VERSION}"));
                title { (title) " · Phemius" }
                link rel="preconnect" href="https://fonts.googleapis.com";
                link rel="preconnect" href="https://fonts.gstatic.com" crossorigin="anonymous";
                link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=DM+Sans:wght@400;500;600;700&family=IBM+Plex+Mono:wght@400;500;600&family=Literata:opsz,wght@7..72,400;7..72,500;7..72,600;7..72,700&display=swap";
                link rel="stylesheet" href=(format!("/assets/daisyui.css?v={APP_VERSION}"));
                link rel="stylesheet" href=(format!("/assets/app.css?v={APP_VERSION}"));
                script src=(format!("/assets/h.js?v={APP_VERSION}")) defer {};
                script src=(format!("/assets/chat.js?v={APP_VERSION}")) defer {};
            }
            body {
                header class="site-header" {
                    div class="navbar header-inner" {
                        a class="brand" href="/" aria-label="Phemius home" {
                            img class="brand-mark" src=(format!("/assets/music-spell.svg?v={APP_VERSION}")) alt="" aria-hidden="true";
                            span { "Phemius" }
                        }
                        nav class="primary-nav" aria-label="Primary" {
                        @if logged_in {
                            a class="nav-link" href="/" { "Chat" }
                            a class="nav-link" href="/library" { "Library" }
                            a class="nav-link nav-add" href="/songs/new" { "+ Add music" }
                        } @else {
                            a class="nav-link" href="/auth/login" { "Log in" }
                        }
                        }
                        @if logged_in {
                            form class="account" method="post" action="/auth/logout" { button class="btn btn-ghost btn-sm" type="submit" { "Log out" } }
                            a class="nav-link nav-debug" href="/debug" { "Debug" }
                        }
                    }
                }
                main class="page-shell" { (body) }
            }
        }
    }
}

async fn static_asset(state: Data<AppState>, path: web::Path<String>) -> HttpResponse {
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
        "chat.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/assets/chat.js"),
        ),
        "music-spell.svg" => (
            "image/svg+xml",
            include_bytes!("../static/assets/music-spell.svg"),
        ),
        _ => return HttpResponse::NotFound().finish(),
    };
    HttpResponse::Ok()
        .insert_header((header::CACHE_CONTROL, state.config.cache_control.as_str()))
        .content_type(content_type)
        .body(contents)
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

fn seed_admin(db: &Connection) -> Result<()> {
    db.execute(
        "INSERT INTO users (id,username,email,password_hash,created_at) VALUES (?,?,?,?,?)",
        params![
            Uuid::new_v4().to_string(),
            "admin",
            Option::<String>::None,
            password_hash("admin")?,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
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
    let body = chat_page(state.inference.configured());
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
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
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

fn chat_page(inference_configured: bool) -> Markup {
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

#[allow(clippy::too_many_lines)]
async fn chat(
    state: Data<AppState>,
    identity: Option<Identity>,
    request: web::Json<ChatRequest>,
) -> Result<HttpResponse, Error> {
    if current_user(identity.as_ref()).is_none() {
        return Ok(HttpResponse::Unauthorized().json(serde_json::json!({
            "error": "Please log in to use chat."
        })));
    }
    if !state.inference.configured() {
        return Ok(HttpResponse::ServiceUnavailable().json(serde_json::json!({
            "error": "The inference endpoint is not configured."
        })));
    }
    if request.messages.is_empty()
        || request.messages.len() > 40
        || request
            .messages
            .last()
            .is_none_or(|message| message.role != "user")
        || request.messages.iter().any(|message| {
            !matches!(message.role.as_str(), "user" | "assistant")
                || message.content.trim().is_empty()
                || message.content.len() > 10_000
        })
    {
        return Ok(HttpResponse::BadRequest().json(serde_json::json!({
            "error": "Send up to 40 non-empty user and assistant messages, with your message last."
        })));
    }
    let conversation_id = match request.conversation_id.as_deref() {
        Some(id) if Uuid::parse_str(id).is_ok() => id.to_string(),
        Some(_) => {
            return Ok(HttpResponse::BadRequest().json(serde_json::json!({
                "error": "Choose a valid conversation."
            })));
        }
        None => Uuid::new_v4().to_string(),
    };
    if request.conversation_id.is_some() {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        let owned_by_user = db
            .query_row(
                "SELECT COUNT(*) FROM ai_conversations WHERE id = ? AND user_id = ?",
                params![
                    conversation_id,
                    current_user(identity.as_ref()).unwrap_or_default()
                ],
                |row| row.get::<_, i64>(0),
            )
            .map_err(actix_web::error::ErrorInternalServerError)?
            > 0;
        if !owned_by_user {
            return Ok(HttpResponse::NotFound().json(serde_json::json!({
                "error": "Conversation not found."
            })));
        }
    }

    let model = &state.config.inference_model;
    let (url, payload) = inference_stream_request(&state.inference.api, model, &request.messages);

    let upstream = match state.inference.http.post(url).json(&payload).send().await {
        Ok(response) => response,
        Err(error) => {
            log::warn!("Inference request failed: {error}");
            return Ok(HttpResponse::BadGateway().json(serde_json::json!({
                "error": "Could not reach the inference service. Please try again."
            })));
        }
    };
    if !upstream.status().is_success() {
        let response = upstream
            .json::<serde_json::Value>()
            .await
            .unwrap_or_default();
        let message = response
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            .or_else(|| {
                response
                    .pointer("/error")
                    .and_then(serde_json::Value::as_str)
            })
            .unwrap_or("The inference service could not complete your request.");
        return Ok(HttpResponse::BadGateway().json(serde_json::json!({"error": message})));
    }

    let mut upstream = upstream.bytes_stream();
    let state = state.clone();
    let user_id = current_user(identity.as_ref()).unwrap_or_default();
    let conversation_id_for_stream = conversation_id.clone();
    let model = model.clone();
    let mut messages = request.messages.clone();
    let stream = async_stream::stream! {
        let mut buffer = Vec::new();
        let mut reply = String::new();
        let mut stream_error = None;
        while let Some(chunk) = upstream.next().await {
            match chunk {
                Ok(chunk) => {
                    buffer.extend_from_slice(&chunk);
                    while let Some((frame_end, delimiter_len)) = find_sse_frame_end(&buffer) {
                        let frame: Vec<u8> = buffer.drain(..frame_end).collect();
                        buffer.drain(..delimiter_len);
                        if let Some(data) = sse_frame_data(&frame)
                            && let Some(token) = inference_delta(&model, &data)
                        {
                            reply.push_str(&token);
                            yield Ok::<Bytes, Error>(sse_event("token", &serde_json::json!({"text": token})));
                        }
                    }
                }
                Err(error) => {
                    log::warn!("Inference stream failed: {error}");
                    stream_error = Some("The inference stream was interrupted. Please try again.");
                    break;
                }
            }
        }
        if stream_error.is_none() && !buffer.is_empty()
            && let Some(data) = sse_frame_data(&buffer)
            && let Some(token) = inference_delta(&model, &data)
        {
            reply.push_str(&token);
            yield Ok(sse_event("token", &serde_json::json!({"text": token})));
        }
        if let Some(message) = stream_error {
            yield Ok(sse_event("error", &serde_json::json!({"error": message})));
        } else if reply.trim().is_empty() {
            yield Ok(sse_event("error", &serde_json::json!({"error": "The inference service returned an empty response."})));
        } else {
            messages.push(ChatMessage { role: "assistant".to_string(), content: reply });
            let saved = database(&state)
                .and_then(|db| save_conversation(&db, &user_id, &conversation_id_for_stream, &model, &messages));
            if let Err(error) = saved {
                log::error!("Could not persist AI conversation {conversation_id_for_stream}: {error}");
                yield Ok(sse_event("error", &serde_json::json!({"error": "The reply was generated but could not be saved. Please try again."})));
            } else {
                yield Ok(sse_event("done", &serde_json::json!({"conversation_id": conversation_id_for_stream})));
            }
        }
    };
    Ok(HttpResponse::Ok()
        .insert_header((header::CONTENT_TYPE, "text/event-stream"))
        .insert_header((header::CACHE_CONTROL, "no-cache, no-transform"))
        .insert_header(("X-Accel-Buffering", "no"))
        .streaming(stream))
}

fn sse_event(event: &str, data: &serde_json::Value) -> Bytes {
    Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
}

fn find_sse_frame_end(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer.windows(2).position(|window| window == b"\n\n");
    let crlf = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| (position, 4));
    match (lf, crlf) {
        (Some(lf), Some((crlf, 4))) if crlf < lf => Some((crlf, 4)),
        (Some(lf), _) => Some((lf, 2)),
        (None, crlf) => crlf,
    }
}

fn sse_frame_data(frame: &[u8]) -> Option<String> {
    let frame = String::from_utf8_lossy(frame);
    let data = frame
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(|line| line.strip_prefix(' ').unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n");
    (!data.is_empty() && data != "[DONE]").then_some(data)
}

fn inference_delta(model: &str, data: &str) -> Option<String> {
    let event = serde_json::from_str::<serde_json::Value>(data).ok()?;
    let text = if model.starts_with("gpt-") {
        event.get("delta").and_then(serde_json::Value::as_str)
    } else if model.starts_with("claude-") || model.starts_with("qwen") {
        event
            .pointer("/delta/text")
            .and_then(serde_json::Value::as_str)
    } else if model.starts_with("gemini-") {
        event
            .pointer("/candidates/0/content/parts/0/text")
            .and_then(serde_json::Value::as_str)
    } else {
        event
            .pointer("/choices/0/delta/content")
            .and_then(serde_json::Value::as_str)
    };
    text.filter(|text| !text.is_empty()).map(str::to_string)
}

fn save_conversation(
    db: &Connection,
    user_id: &str,
    id: &str,
    model: &str,
    messages: &[ChatMessage],
) -> Result<()> {
    let messages = serde_json::to_string(messages)?;
    let updated_at = chrono::Utc::now().to_rfc3339();
    let existing_user = db
        .query_row(
            "SELECT user_id FROM ai_conversations WHERE id = ?",
            [id],
            |row| row.get::<_, String>(0),
        )
        .ok();

    match existing_user {
        Some(owner) if owner == user_id => {
            db.execute(
                "UPDATE ai_conversations SET model = ?, messages = ?, updated_at = ? WHERE id = ? AND user_id = ?",
                params![model, messages, updated_at, id, user_id],
            )?;
        }
        Some(_) => return Err(anyhow!("conversation belongs to another user")),
        None => {
            db.execute(
                "INSERT INTO ai_conversations (id,user_id,model,messages,created_at,updated_at) VALUES (?,?,?,?,?,?)",
                params![id, user_id, model, messages, updated_at, updated_at],
            )?;
        }
    }
    Ok(())
}

fn stored_conversations(
    db: &Connection,
    user_id: &str,
    page: usize,
) -> Result<(Vec<StoredConversation>, bool)> {
    let offset = page
        .saturating_sub(1)
        .saturating_mul(CONVERSATION_PAGE_SIZE);
    let offset = i64::try_from(offset).unwrap_or(i64::MAX);
    let limit = i64::try_from(CONVERSATION_PAGE_SIZE + 1).unwrap_or(i64::MAX);
    let mut stmt = db.prepare(
        "SELECT id,messages,created_at,updated_at FROM ai_conversations
         WHERE user_id = ? ORDER BY updated_at DESC,id DESC LIMIT ? OFFSET ?",
    )?;
    let rows = stmt.query_map(params![user_id, limit, offset], |row| {
        Ok(StoredConversation {
            id: row.get(0)?,
            messages: row.get(1)?,
            created_at: row.get(2)?,
            updated_at: row.get(3)?,
        })
    })?;
    let mut conversations = rows.collect::<duckdb::Result<Vec<_>>>()?;
    let has_more = conversations.len() > CONVERSATION_PAGE_SIZE;
    conversations.truncate(CONVERSATION_PAGE_SIZE);
    Ok((conversations, has_more))
}

#[derive(Deserialize)]
struct PageQuery {
    page: Option<usize>,
}

async fn debug_page(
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
        stored_conversations(&db, &user_id, page)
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

async fn debug_conversations_page(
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
        stored_conversations(&db, &user_id, page)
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

fn inference_request(
    api: &str,
    model: &str,
    messages: &[ChatMessage],
) -> (String, serde_json::Value) {
    if model.starts_with("gpt-") {
        let input = messages
            .iter()
            .map(|message| serde_json::json!({"role": message.role, "content": message.content}))
            .collect::<Vec<_>>();
        (
            format!("{api}/openai/v1/responses"),
            serde_json::json!({"model": model, "input": input}),
        )
    } else if model.starts_with("claude-") || model.starts_with("qwen") {
        (
            format!("{api}/anthropic/v1/messages"),
            serde_json::json!({"model": model, "max_tokens": 2048, "messages": messages}),
        )
    } else if model.starts_with("gemini-") {
        let contents = messages
            .iter()
            .map(|message| {
                serde_json::json!({
                    "role": if message.role == "assistant" { "model" } else { "user" },
                    "parts": [{"text": message.content}],
                })
            })
            .collect::<Vec<_>>();
        (
            format!("{api}/google/v1beta/models/{model}:generateContent"),
            serde_json::json!({"contents": contents}),
        )
    } else {
        (
            format!("{api}/openai/v1/chat/completions"),
            serde_json::json!({"model": model, "messages": messages}),
        )
    }
}

fn inference_stream_request(
    api: &str,
    model: &str,
    messages: &[ChatMessage],
) -> (String, serde_json::Value) {
    let (mut url, mut payload) = inference_request(api, model, messages);
    payload["stream"] = serde_json::Value::Bool(true);
    if model.starts_with("gemini-") {
        url = url.replace(":generateContent", ":streamGenerateContent?alt=sse");
        payload
            .as_object_mut()
            .map(|object| object.remove("stream"));
    }
    (url, payload)
}

fn inference_text(response: &serde_json::Value) -> Option<String> {
    if let Some(text) = response
        .pointer("/choices/0/message/content")
        .and_then(serde_json::Value::as_str)
    {
        return Some(text.to_string());
    }
    if let Some(items) = response.get("output").and_then(serde_json::Value::as_array) {
        let text = items
            .iter()
            .flat_map(|item| {
                item.get("content")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
            })
            .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join("");
        if !text.is_empty() {
            return Some(text);
        }
    }
    for pointer in ["/content", "/candidates/0/content/parts"] {
        if let Some(parts) = response
            .pointer(pointer)
            .and_then(serde_json::Value::as_array)
        {
            let text = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    response
        .pointer("/choices/0/message/content/0/text")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

#[derive(Deserialize)]
struct GenreDecision {
    genre: String,
    confidence: Option<f64>,
}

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

fn existing_genre<'a>(candidate: &str, genres: &'a [String]) -> Option<&'a str> {
    genres
        .iter()
        .find(|genre| genre.trim().eq_ignore_ascii_case(candidate.trim()))
        .map(String::as_str)
}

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
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        search_songs(&db, &query).map_err(actix_web::error::ErrorInternalServerError)?
    };
    Ok(HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(library_results(&songs, &query).into_string()))
}

async fn suggest_genre(
    state: Data<AppState>,
    identity: Option<Identity>,
    request: web::Json<GenreSuggestionRequest>,
) -> Result<HttpResponse, Error> {
    if current_user(identity.as_ref()).is_none() {
        return Ok(HttpResponse::Unauthorized().finish());
    }
    if !state.inference.configured() {
        return Ok(HttpResponse::ServiceUnavailable().json(serde_json::json!({
            "error": "Genre suggestions are not configured."
        })));
    }

    let song = request.into_inner();
    let genres = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        let mut statement = db
            .prepare("SELECT DISTINCT trim(genre) FROM songs WHERE trim(genre) <> '' ORDER BY 1")
            .map_err(actix_web::error::ErrorInternalServerError)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(actix_web::error::ErrorInternalServerError)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(actix_web::error::ErrorInternalServerError)?
    };

    let primary = request_genre_decision(&state.inference, "jev-1.13", &song, &genres, true).await;
    let selected = primary.ok().and_then(|decision| {
        if decision.confidence.unwrap_or_default() < 0.7 {
            return None;
        }
        existing_genre(&decision.genre, &genres).map(str::to_string)
    });
    let genre = if let Some(genre) = selected {
        genre
    } else {
        let decision =
            request_genre_decision(&state.inference, "gpt-5-nano", &song, &genres, false)
                .await
                .map_err(actix_web::error::ErrorBadGateway)?;
        if genres.is_empty() {
            decision.genre.trim().to_string()
        } else {
            existing_genre(&decision.genre, &genres)
                .unwrap_or_default()
                .to_string()
        }
    };

    Ok(HttpResponse::Ok().json(serde_json::json!({ "genre": genre })))
}

async fn request_genre_decision(
    inference: &InferenceClient,
    model: &str,
    song: &GenreSuggestionRequest,
    genres: &[String],
    require_confidence: bool,
) -> Result<GenreDecision> {
    let messages = genre_messages(song, genres, require_confidence);
    let (url, payload) = inference_request(&inference.api, model, &messages);
    let response = inference
        .http
        .post(url)
        .json(&payload)
        .send()
        .await?
        .error_for_status()?;
    let response: serde_json::Value = response.json().await?;
    let text =
        inference_text(&response).ok_or_else(|| anyhow!("empty genre inference response"))?;
    parse_genre_decision(&text).ok_or_else(|| anyhow!("invalid genre inference response"))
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

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

fn search_songs(db: &Connection, query: &str) -> Result<Vec<Song>> {
    let mut stmt = db.prepare(
            "SELECT id,title,artist,album,year,genre,audio != X'' FROM songs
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
            has_audio: row.get(6)?,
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
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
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
    let mut db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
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
    let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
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

async fn new_song_page(state: Data<AppState>, identity: Option<Identity>) -> HttpResponse {
    if current_user(identity.as_ref()).is_none() {
        return HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish();
    }
    let body = html! {
        section class="card song-form-card mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "GROW YOUR LIBRARY" }
                h1 class="card-title" { "Add a song" }
                p class="opacity-70" { "Only title and artist are required. All other details, including audio, are optional. Audio files up to 100 MB are converted to FLAC and stored in the DuckDB library." }
                form class="stack-form" method="post" action="/songs" enctype="multipart/form-data" {
                    div class="song-form-section" {
                        h2 class="song-form-section-title" { "Required details" }
                        div class="song-form-grid" {
                            div class="field" { label for="title" { "Title" } input class="input" id="title" name="title" required; }
                            div class="field" { label for="artist" { "Artist" } input class="input" id="artist" name="artist" required; }
                        }
                    }
                    div class="song-form-section" {
                        h2 class="song-form-section-title" { "Optional details" }
                        div class="song-form-grid" {
                            div class="field" { label for="album" { "Album (optional)" } input class="input" id="album" name="album"; }
                            div class="field" { label for="year" { "Year (optional)" } input class="input" id="year" name="year" inputmode="numeric"; }
                            div class="field" {
                                label for="genre" { "Genre (optional)" }
                                div class="genre-entry" {
                                    input class="input" id="genre" name="genre";
                                    button class="btn btn-outline genre-suggest" type="button" data-endpoint="/songs/suggest-genre" disabled[!state.inference.configured()] { "Auto-fill" }
                                }
                                p class="genre-status" id="genre-status" role="status" {
                                    @if state.inference.configured() { "Suggest from genres already in your library." }
                                    @else { "Genre suggestions require inference to be configured." }
                                }
                            }
                            div class="field song-form-audio" { label for="audio" { "Audio file (optional)" } input class="input" id="audio" name="audio" type="file" accept="audio/*,.mp3,.wav,.flac,.m4a,.ogg,.opus,.aiff,.aif,.caf"; }
                        }
                    }
                    div class="form-actions" { button class="btn btn-primary" type="submit" { "Add to library" } }
                }
            }
        }
    };
    layout("Add a song", body, true)
}

async fn edit_song_page(
    path: web::Path<String>,
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if current_user(identity.as_ref()).is_none() {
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
        section class="card max-w-sm mx-auto" {
            div class="card-body gap-4" {
                p class="eyebrow" { "YOUR COLLECTION" }
                h1 class="card-title" { "Edit song" }
                p class="opacity-70" { "Update this song’s details. Its audio file will be kept as is." }
                form class="stack-form" method="post" action=(format!("/songs/{id}")) {
                    div class="field" { label for="title" { "Title" } input class="input" id="title" name="title" value=(title) required; }
                    div class="field" { label for="artist" { "Artist" } input class="input" id="artist" name="artist" value=(artist) required; }
                    div class="field" { label for="album" { "Album (optional)" } input class="input" id="album" name="album" value=(album); }
                    div class="field" { label for="year" { "Year (optional)" } input class="input" id="year" name="year" value=(year) inputmode="numeric"; }
                    div class="field" {
                        label for="genre" { "Genre (optional)" }
                        div class="genre-entry" {
                            input class="input" id="genre" name="genre" value=(genre);
                            button class="btn btn-outline genre-suggest" type="button" data-endpoint="/songs/suggest-genre" disabled[!state.inference.configured()] { "Auto-fill" }
                        }
                        p class="genre-status" id="genre-status" role="status" {
                            @if state.inference.configured() { "Suggest from genres already in your library." }
                            @else { "Genre suggestions require inference to be configured." }
                        }
                    }
                    div class="form-actions" {
                        a class="btn btn-outline" href="/library" { "Cancel" }
                        button class="btn btn-primary" type="submit" { "Save changes" }
                    }
                }
            }
        }
    };
    Ok(layout("Edit song", body, true))
}

async fn update_song(
    path: web::Path<String>,
    form: web::Form<EditSongForm>,
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if current_user(identity.as_ref()).is_none() {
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
    if title.trim().is_empty() || artist.trim().is_empty() {
        return Ok(HttpResponse::BadRequest().body("Provide a title and artist."));
    }
    if audio.is_empty() {
        let id = Uuid::new_v4().to_string();
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db.execute(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status) VALUES (?,?,?,?,?,?,X'',?,?,?)",
            params![id, title.trim(), artist.trim(), album, year, genre, user_id, chrono::Utc::now().to_rfc3339(), "ready"],
        ).map_err(actix_web::error::ErrorInternalServerError)?;
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/"))
            .finish());
    }
    let id = Uuid::new_v4().to_string();
    {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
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
    let reset_db = env::var("RESET_DB").is_ok_and(|value| value == "true");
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
        reset_db,
        invite_secret: env::var("INVITE_SECRET")
            .ok()
            .filter(|secret| !secret.is_empty()),
        inference_api: env::var("INFERENCE_API")
            .unwrap_or_else(|_| "https://opencode.ai/inference".to_string())
            .trim_end_matches('/')
            .to_string(),
        inference_api_key: env::var("GO_AI_API_KEY")
            .or_else(|_| env::var("INFERENCE_API_KEY"))
            .ok()
            .filter(|key| !key.trim().is_empty()),
        inference_model: env::var("INFERENCE_MODEL").unwrap_or_else(|_| "gpt-5-nano".to_string()),
        session_key,
        cache_control: env::var("CACHE_CONTROL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CACHE_CONTROL.to_string()),
    })
}

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    let _ = dotenvy::dotenv();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let config = config_from_env().expect("valid application configuration");
    let port = config.port;
    let state = Data::new(AppState {
        db: LazyDatabase::new(config.db_path.clone(), config.reset_db),
        pending_resumed: Once::new(),
        inference: InferenceClient::new(
            config.inference_api.clone(),
            config.inference_api_key.as_deref(),
        )
        .expect("valid inference client configuration"),
        config,
    });
    log::info!("Phemius listening on http://0.0.0.0:{port}; DuckDB opens on first request");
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
            .route("/chat", web::post().to(chat))
            .route("/library", web::get().to(library))
            .route("/debug", web::get().to(debug_page))
            .route(
                "/debug/conversations",
                web::get().to(debug_conversations_page),
            )
            .route("/songs/search", web::get().to(library_search))
            .route("/songs/suggest-genre", web::post().to(suggest_genre))
            .route("/songs/{id}/edit", web::get().to(edit_song_page))
            .route("/songs/{id}", web::post().to(update_song))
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
        let db = open_database(":memory:", false).expect("initialize in-memory DuckDB");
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
    fn conversations_persist_and_are_paged_per_user() {
        let db = open_database(":memory:", false).expect("initialize in-memory DuckDB");
        let messages = vec![
            ChatMessage {
                role: "user".to_string(),
                content: "Hello".to_string(),
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "Hi there".to_string(),
            },
        ];
        for index in 0..=CONVERSATION_PAGE_SIZE {
            save_conversation(
                &db,
                "user-1",
                &format!("conversation-{index:02}"),
                "test-model",
                &messages,
            )
            .expect("save conversation");
        }
        save_conversation(&db, "user-2", "another-user", "test-model", &messages)
            .expect("save another user's conversation");

        let (first_page, has_more) =
            stored_conversations(&db, "user-1", 1).expect("read first conversation page");
        assert_eq!(first_page.len(), CONVERSATION_PAGE_SIZE);
        assert!(has_more);
        assert!(first_page.iter().all(|conversation| {
            conversation.messages.contains("Hello")
                && !conversation.created_at.is_empty()
                && !conversation.updated_at.is_empty()
        }));

        let (second_page, has_more) =
            stored_conversations(&db, "user-1", 2).expect("read second conversation page");
        assert_eq!(second_page.len(), 1);
        assert!(!has_more);
        assert_eq!(
            stored_conversations(&db, "user-2", 1)
                .expect("read another user's page")
                .0
                .len(),
            1
        );
    }

    #[test]
    fn recovery_queries_handle_blob_audio() {
        let db = open_database(":memory:", false).expect("initialize in-memory DuckDB");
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
    fn lazy_database_defers_open_until_first_use_and_opens_only_once() {
        let path = std::env::temp_dir().join(format!("phemius-lazy-{}.duckdb", Uuid::new_v4()));
        let path = path.to_string_lossy().into_owned();
        let lazy = LazyDatabase::new(path.clone(), false);

        // Nothing is created before the first call: startup never blocks on DuckDB.
        assert!(!std::path::Path::new(&path).exists());
        lazy.open().expect("open on first use");
        assert!(std::path::Path::new(&path).exists());

        {
            let db = lazy.connection().expect("shared connection");
            db.execute(
                "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
                 VALUES ('song-1','Title','Artist','','','',X'0102','user-1','2026-01-01','ready')",
                [],
            )
            .expect("insert through the lazy connection");
        }

        // A later call reuses the same connection and still sees the data.
        let db = lazy.connection().expect("reused connection");
        let title: String = db
            .query_row("SELECT title FROM songs WHERE id = 'song-1'", [], |row| {
                row.get(0)
            })
            .expect("read row written earlier");
        assert_eq!(title, "Title");
        drop(db);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn lock_conflicts_are_recognized_in_duckdb_errors() {
        assert!(is_lock_conflict(
            "IO Error: Could not set lock on file \"phemius.duckdb\": Conflicting lock is held"
        ));
        assert!(is_lock_conflict("Conflicting lock is held in file"));
        assert!(!is_lock_conflict(
            "Catalog Error: Table with name users does not exist"
        ));
    }

    #[test]
    fn ranges_support_both_explicit_and_suffix_forms() {
        assert_eq!(parse_byte_range("bytes=2-5", 10), Some((2, 5)));
        assert_eq!(parse_byte_range("bytes=7-", 10), Some((7, 9)));
        assert_eq!(parse_byte_range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(parse_byte_range("bytes=12-", 10), None);
    }

    #[test]
    fn inference_models_use_their_api_family_and_parse_text() {
        let messages = vec![
            ChatMessage {
                role: "user".to_string(),
                content: "Hi".to_string(),
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "Hello".to_string(),
            },
            ChatMessage {
                role: "user".to_string(),
                content: "Again".to_string(),
            },
        ];

        let (url, payload) =
            inference_request("https://example.test/inference", "kimi-k2.6", &messages);
        assert_eq!(
            url,
            "https://example.test/inference/openai/v1/chat/completions"
        );
        assert_eq!(payload["messages"].as_array().map(Vec::len), Some(3));

        let (url, payload) =
            inference_request("https://example.test/inference", "gpt-5.5", &messages);
        assert_eq!(url, "https://example.test/inference/openai/v1/responses");
        assert_eq!(payload["input"].as_array().map(Vec::len), Some(3));

        let (url, payload) = inference_request(
            "https://example.test/inference",
            "claude-sonnet-4-6",
            &messages,
        );
        assert_eq!(url, "https://example.test/inference/anthropic/v1/messages");
        assert_eq!(payload["max_tokens"], 2048);

        let (url, payload) = inference_request(
            "https://example.test/inference",
            "gemini-3.1-pro",
            &messages,
        );
        assert_eq!(
            url,
            "https://example.test/inference/google/v1beta/models/gemini-3.1-pro:generateContent"
        );
        assert_eq!(payload["contents"][1]["role"], "model");

        let openai = serde_json::json!({"choices": [{"message": {"content": "OpenAI reply"}}]});
        let anthropic = serde_json::json!({"content": [{"type": "text", "text": "Claude reply"}]});
        let gemini =
            serde_json::json!({"candidates": [{"content": {"parts": [{"text": "Gemini reply"}]}}]});
        assert_eq!(inference_text(&openai).as_deref(), Some("OpenAI reply"));
        assert_eq!(inference_text(&anthropic).as_deref(), Some("Claude reply"));
        assert_eq!(inference_text(&gemini).as_deref(), Some("Gemini reply"));
    }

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
    fn inference_stream_requests_enable_provider_streaming_and_parse_deltas() {
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            content: "Hi".to_string(),
        }];
        let (_, openai) =
            inference_stream_request("https://example.test/inference", "kimi-k2.6", &messages);
        assert_eq!(openai["stream"], true);
        assert_eq!(
            inference_delta(
                "kimi-k2.6",
                r#"{"choices":[{"delta":{"content":"Hello"}}]}"#
            )
            .as_deref(),
            Some("Hello")
        );

        let (url, gemini) = inference_stream_request(
            "https://example.test/inference",
            "gemini-3.1-pro",
            &messages,
        );
        assert!(url.ends_with(":streamGenerateContent?alt=sse"));
        assert!(gemini.get("stream").is_none());
        assert_eq!(
            inference_delta(
                "claude-sonnet-4-6",
                r#"{"type":"content_block_delta","delta":{"text":"world"}}"#
            )
            .as_deref(),
            Some("world")
        );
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

    #[test]
    fn reset_seed_creates_admin_with_hashed_password() {
        let db = open_database(":memory:", false).expect("initialize in-memory DuckDB");
        seed_admin(&db).expect("seed admin");

        let (username, hash) = db
            .query_row("SELECT username,password_hash FROM users", [], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("read seeded admin");
        assert_eq!(username, "admin");
        assert!(verify_password("admin", &hash));
        assert!(!verify_password("wrong password", &hash));
    }
}
