//! Token-authenticated metadata API and administrator API-key management.

use crate::{
    auth::{active_user, is_admin},
    db::{self, StoredApiKey},
    state::{AppState, database},
    views::layout,
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpRequest, HttpResponse,
    http::{StatusCode, header},
    web::{self, Data},
};
use duckdb::{Connection, params};
use maud::{Markup, html};
use rand::{RngCore, rngs::OsRng};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fmt::Display, sync::MutexGuard};
use uuid::Uuid;

const MAX_BATCH_SIZE: usize = 100;
const MAX_METADATA_FIELD_LENGTH: usize = 500;
const SONGS_PER_PAGE: usize = 1_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchSongRequest {
    songs: Vec<ApiSong>,
}

#[derive(Deserialize)]
pub struct SongsQuery {
    page: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiSong {
    title: String,
    artist: String,
    #[serde(default)]
    album: Option<String>,
    #[serde(default)]
    year: Option<i64>,
    #[serde(default)]
    genre: Option<String>,
}

struct ValidSong {
    title: String,
    artist: String,
    album: String,
    year: Option<i16>,
    genre: String,
}

/// Adds a batch of metadata-only tracks using a bearer API key.
pub async fn add_songs(
    request: HttpRequest,
    state: Data<AppState>,
    body: web::Json<BatchSongRequest>,
) -> Result<HttpResponse, Error> {
    let mut db = match authorized_database(&state, &request) {
        Ok(db) => db,
        Err(error) => return Ok(api_database_error_response(error)),
    };

    let songs = match validate_songs(body.into_inner().songs) {
        Ok(songs) => songs,
        Err(message) => return Ok(json_error(StatusCode::BAD_REQUEST, &message)),
    };
    let uploaded_at = chrono::Utc::now().to_rfc3339();
    let tx = match db.transaction() {
        Ok(tx) => tx,
        Err(error) => return Ok(api_internal_error(error)),
    };
    let mut inserted = 0;
    let mut enriched = 0;
    let mut results = Vec::with_capacity(songs.len());
    for song in songs {
        let (id, created, added_metadata) = match save_song(&tx, &song, &uploaded_at) {
            Ok(result) => result,
            Err(error) => return Ok(api_internal_error(error)),
        };
        inserted += usize::from(created);
        enriched += usize::from(added_metadata);
        results.push(serde_json::json!({
            "id": id,
            "created": created,
            "enriched": added_metadata,
        }));
    }
    if let Err(error) = tx.commit() {
        return Ok(api_internal_error(error));
    }

    Ok(HttpResponse::Ok().json(serde_json::json!({
        "inserted": inserted,
        "enriched": enriched,
        "skipped_duplicates": results.len() - inserted,
        "songs": results,
    })))
}

/// Returns all song metadata in stable 1,000-row pages.
pub async fn get_songs(
    request: HttpRequest,
    state: Data<AppState>,
    query: web::Query<SongsQuery>,
) -> Result<HttpResponse, Error> {
    let db = match authorized_database(&state, &request) {
        Ok(db) => db,
        Err(error) => return Ok(api_database_error_response(error)),
    };
    let page = query.page.unwrap_or(1);
    if page == 0 {
        return Ok(json_error(
            StatusCode::BAD_REQUEST,
            "Page numbers start at 1.",
        ));
    }
    let (songs, has_more) = match db::metadata_songs_page(&db, page, SONGS_PER_PAGE) {
        Ok(result) => result,
        Err(error) => return Ok(api_internal_error(error)),
    };
    Ok(HttpResponse::Ok().json(serde_json::json!({
        "page": page,
        "per_page": SONGS_PER_PAGE,
        "has_more": has_more,
        "next_page": has_more.then_some(page.saturating_add(1)),
        "songs": songs,
    })))
}

enum ApiDatabaseError {
    Unauthorized,
    Internal(String),
}

fn authorized_database<'a>(
    state: &'a Data<AppState>,
    request: &HttpRequest,
) -> Result<MutexGuard<'a, Connection>, ApiDatabaseError> {
    let Some(key) = bearer_token(request) else {
        return Err(ApiDatabaseError::Unauthorized);
    };
    let key_hash = hash_api_key(key);
    let db = database(state).map_err(|error| ApiDatabaseError::Internal(error.to_string()))?;
    let is_active = db::api_key_is_active(&db, &key_hash)
        .map_err(|error| ApiDatabaseError::Internal(error.to_string()))?;
    if is_active {
        Ok(db)
    } else {
        Err(ApiDatabaseError::Unauthorized)
    }
}

fn api_database_error_response(error: ApiDatabaseError) -> HttpResponse {
    match error {
        ApiDatabaseError::Unauthorized => unauthorized(),
        ApiDatabaseError::Internal(error) => api_internal_error(error),
    }
}

/// Inserts a new track or fills in optional values that are blank on an
/// existing exact title-and-artist match. Existing populated metadata is kept.
fn save_song(
    db: &duckdb::Connection,
    song: &ValidSong,
    uploaded_at: &str,
) -> anyhow::Result<(String, bool, bool)> {
    let existing_count: i64 = db.query_row(
        "SELECT COUNT(*) FROM songs WHERE title = ? AND artist = ?",
        params![song.title, song.artist],
        |row| row.get(0),
    )?;
    if existing_count > 0 {
        let (id, album, year, genre) = db.query_row(
            "SELECT id,album,year,genre FROM songs WHERE title = ? AND artist = ? ORDER BY id LIMIT 1",
            params![song.title, song.artist],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i16>>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?;
        let album_update =
            (album.trim().is_empty() && !song.album.is_empty()).then(|| song.album.clone());
        let year_update = year.is_none().then_some(song.year).flatten();
        let genre_update =
            (genre.trim().is_empty() && !song.genre.is_empty()).then(|| song.genre.clone());
        let enriched = album_update.is_some() || year_update.is_some() || genre_update.is_some();
        if enriched {
            db.execute(
                "UPDATE songs SET album=COALESCE(?,album),year=COALESCE(?,year),genre=COALESCE(?,genre),
                     profanity=NULL,profanity_keywords_checked=FALSE,profanity_llm_checked=FALSE WHERE id=?",
                params![album_update, year_update, genre_update, id],
            )?;
        }
        return Ok((id, false, enriched));
    }

    let id = Uuid::new_v4().to_string();
    db.execute(
        "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
         VALUES (?,?,?,?,?,?,X'','api',?,'ready')",
        params![
            id,
            song.title,
            song.artist,
            song.album,
            song.year,
            song.genre,
            uploaded_at
        ],
    )?;
    Ok((id, true, false))
}

fn validate_songs(songs: Vec<ApiSong>) -> Result<Vec<ValidSong>, String> {
    if songs.is_empty() {
        return Err("Provide at least one song.".to_string());
    }
    if songs.len() > MAX_BATCH_SIZE {
        return Err(format!(
            "A request can contain at most {MAX_BATCH_SIZE} songs."
        ));
    }

    songs
        .into_iter()
        .enumerate()
        .map(|(index, song)| {
            let field = |name: &str| format!("songs[{index}].{name}");
            let title = song.title.trim();
            if title.is_empty() {
                return Err(format!("{} must not be empty.", field("title")));
            }
            if title.chars().count() > MAX_METADATA_FIELD_LENGTH {
                return Err(format!(
                    "{} must be at most {MAX_METADATA_FIELD_LENGTH} characters.",
                    field("title")
                ));
            }

            let artist = song.artist.trim();
            if artist.is_empty() {
                return Err(format!("{} must not be empty.", field("artist")));
            }
            if artist.chars().count() > MAX_METADATA_FIELD_LENGTH {
                return Err(format!(
                    "{} must be at most {MAX_METADATA_FIELD_LENGTH} characters.",
                    field("artist")
                ));
            }

            let album = optional_metadata(song.album, &field("album"))?;
            let genre = optional_metadata(song.genre, &field("genre"))?;
            let year = song.year.map(i16::try_from).transpose().map_err(|_| {
                format!(
                    "{} must be a number between -32768 and 32767.",
                    field("year")
                )
            })?;

            Ok(ValidSong {
                title: title.to_string(),
                artist: artist.to_string(),
                album,
                year,
                genre,
            })
        })
        .collect()
}

fn optional_metadata(value: Option<String>, field: &str) -> Result<String, String> {
    let value = value.unwrap_or_default();
    let value = value.trim();
    if value.chars().count() > MAX_METADATA_FIELD_LENGTH {
        return Err(format!(
            "{field} must be at most {MAX_METADATA_FIELD_LENGTH} characters."
        ));
    }
    Ok(value.to_string())
}

fn bearer_token(request: &HttpRequest) -> Option<&str> {
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let (scheme, token) = authorization.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Bearer")
        || token.is_empty()
        || token.trim() != token
        || token.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(token)
}

fn unauthorized() -> HttpResponse {
    HttpResponse::Unauthorized()
        .insert_header((header::WWW_AUTHENTICATE, "Bearer"))
        .json(serde_json::json!({"error": "A valid bearer API key is required."}))
}

fn json_error(status: StatusCode, message: &str) -> HttpResponse {
    HttpResponse::build(status).json(serde_json::json!({"error": message}))
}

fn api_internal_error(error: impl Display) -> HttpResponse {
    log::error!("Song API request failed: {error}");
    json_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "The server could not save the batch.",
    )
}

#[derive(Deserialize)]
pub struct ApiKeyForm {
    name: String,
}

#[derive(Deserialize)]
pub struct ApiKeysQuery {
    notice: Option<String>,
}

/// Admin-only screen for creating and revoking API keys.
pub async fn api_keys_page(
    state: Data<AppState>,
    identity: Option<Identity>,
    query: web::Query<ApiKeysQuery>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if let Some(response) = admin_denial(&state, identity.as_ref())? {
        return Ok(response);
    }
    let keys = load_api_keys(&state)?;
    Ok(keys_response(
        &keys,
        query.notice.as_deref(),
        None,
        None,
        crate::views::is_htmx(&req),
    ))
}

/// Creates a key and returns its secret only in this response.
pub async fn create_api_key(
    state: Data<AppState>,
    identity: Option<Identity>,
    form: web::Form<ApiKeyForm>,
) -> Result<HttpResponse, Error> {
    if let Some(response) = admin_denial(&state, identity.as_ref())? {
        return Ok(response);
    }
    let name = form.name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        let keys = load_api_keys(&state)?;
        return Ok(keys_response(
            &keys,
            None,
            None,
            Some("Enter a key name of 1–80 characters."),
            false,
        ));
    }

    let secret = generate_api_key();
    let id = Uuid::new_v4().to_string();
    let created_at = chrono::Utc::now().to_rfc3339();
    let key_hash = hash_api_key(&secret);
    {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db::store_api_key(&db, &id, name, &key_hash, &created_at)
            .map_err(actix_web::error::ErrorInternalServerError)?;
    }
    let keys = load_api_keys(&state)?;
    Ok(keys_response(&keys, None, Some(&secret), None, false))
}

/// Revokes an active key. Revoked keys cannot be re-enabled.
pub async fn revoke_api_key(
    path: web::Path<String>,
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if let Some(response) = admin_denial(&state, identity.as_ref())? {
        return Ok(response);
    }
    let revoked = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db::revoke_api_key(&db, path.as_str(), &chrono::Utc::now().to_rfc3339())
            .map_err(actix_web::error::ErrorInternalServerError)?
    };
    if !revoked {
        return Ok(HttpResponse::NotFound().finish());
    }
    Ok(HttpResponse::SeeOther()
        .insert_header((header::LOCATION, "/admin/api-keys?notice=key-revoked"))
        .finish())
}

fn admin_denial(
    state: &Data<AppState>,
    identity: Option<&Identity>,
) -> Result<Option<HttpResponse>, Error> {
    if is_admin(state, identity)? {
        return Ok(None);
    }
    Ok(Some(if active_user(state, identity)?.is_some() {
        HttpResponse::Forbidden().body("Only the configured admin can manage API keys.")
    } else {
        HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish()
    }))
}

fn load_api_keys(state: &Data<AppState>) -> Result<Vec<StoredApiKey>, Error> {
    let db = database(state).map_err(actix_web::error::ErrorInternalServerError)?;
    db::stored_api_keys(&db).map_err(actix_web::error::ErrorInternalServerError)
}

fn keys_response(
    keys: &[StoredApiKey],
    notice: Option<&str>,
    generated_secret: Option<&str>,
    error: Option<&str>,
    is_htmx: bool,
) -> HttpResponse {
    let panel = api_keys_markup(keys, notice, generated_secret, error);
    let workspace = crate::views::admin_workspace("api-keys", &panel);
    let mut response = if is_htmx {
        crate::views::fragment("API keys", &workspace)
    } else {
        layout("API keys", &workspace, true, true)
    };
    if generated_secret.is_some() {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            actix_web::http::header::HeaderValue::from_static("no-store"),
        );
    }
    response
}

fn api_keys_markup(
    keys: &[StoredApiKey],
    notice: Option<&str>,
    generated_secret: Option<&str>,
    error: Option<&str>,
) -> Markup {
    html! {
        section class="docs-page" aria-label="API key management" {
            div class="page-head" {
                div class="page-title" {
                    p class="eyebrow" { "ADMINISTRATION" }
                    h1 { "API keys" }
                }
            }
            p class="page-meta" {
                "Create keys for trusted integrations that add track metadata. "
                a class="link" href="/api-docs" { "Read the Song API documentation." }
            }
            @if let Some(secret) = generated_secret {
                div class="alert alert-warning" role="alert" {
                    div {
                        strong { "Copy this key now. " }
                        "It will not be shown again."
                        pre class="debug-json" { (secret) }
                    }
                }
            }
            @if let Some(message) = error {
                div class="alert alert-error" role="alert" { (message) }
            }
            @if notice == Some("key-revoked") {
                div class="alert alert-success" role="status" { "API key revoked." }
            }
            section class="card card-border" {
                div class="card-body" {
                    h2 class="card-title" { "Generate a key" }
                    form class="stack-form" method="post" action="/admin/api-keys" {
                        div class="field" {
                            label class="label" for="api-key-name" { "Name" }
                            input class="input" id="api-key-name" name="name" maxlength="80" placeholder="e.g. Import script" required;
                        }
                        div class="form-actions" {
                            button class="btn btn-primary" type="submit" { "Generate API key" }
                        }
                    }
                }
            }
            h2 class="section-title" { "Existing keys" }
            div class="debug-table-wrap" {
                table class="table table-sm debug-table" {
                    thead { tr { th { "Name" } th { "Created" } th { "Status" } th { "" } } }
                    tbody {
                        @for key in keys {
                            tr {
                                td { (key.name) }
                                td { (key.created_at) }
                                td {
                                    @if key.revoked_at.is_some() {
                                        span class="badge badge-neutral" { "Revoked" }
                                    } @else {
                                        span class="badge badge-success" { "Active" }
                                    }
                                }
                                td {
                                    @if key.revoked_at.is_none() {
                                        form method="post" action=(format!("/admin/api-keys/{}/revoke", key.id)) onsubmit="return confirm('Revoke this API key? Integrations using it will stop working.');" {
                                            button class="btn btn-error btn-sm" type="submit" { "Revoke" }
                                        }
                                    }
                                }
                            }
                        }
                        @if keys.is_empty() {
                            tr class="debug-empty" { td colspan="4" { "No API keys have been generated." } }
                        }
                    }
                }
            }
        }
    }
}

fn generate_api_key() -> String {
    let mut bytes = [0_u8; 32];
    OsRng.fill_bytes(&mut bytes);
    format!("phm_{}", encode_hex(&bytes))
}

fn hash_api_key(key: &str) -> String {
    encode_hex(&Sha256::digest(key.as_bytes()))
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_metadata_fields_are_accepted_and_validated() {
        let request: BatchSongRequest = serde_json::from_str(
            r#"{"songs":[{"title":" Blue in Green ","artist":"Miles Davis","year":1959}]}"#,
        )
        .expect("deserialize valid metadata request");
        let songs = validate_songs(request.songs).expect("validate metadata");
        assert_eq!(songs[0].title, "Blue in Green");
        assert_eq!(songs[0].artist, "Miles Davis");
        assert_eq!(songs[0].album, "");
        assert_eq!(songs[0].year, Some(1959));

        assert!(
            serde_json::from_str::<BatchSongRequest>(
                r#"{"songs":[{"title":"Track","artist":"Artist","audio":"..."}]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn batches_with_invalid_metadata_are_rejected() {
        let songs = vec![
            ApiSong {
                title: "First".to_string(),
                artist: "Artist".to_string(),
                album: None,
                year: None,
                genre: None,
            },
            ApiSong {
                title: "Second".to_string(),
                artist: "Artist".to_string(),
                album: None,
                year: Some(32768),
                genre: None,
            },
        ];
        assert!(validate_songs(songs).is_err());
    }

    #[test]
    fn api_key_hashing_is_deterministic_and_generated_keys_are_random() {
        assert_eq!(hash_api_key("same-key"), hash_api_key("same-key"));
        assert_ne!(hash_api_key("first-key"), hash_api_key("second-key"));
        let first = generate_api_key();
        let second = generate_api_key();
        assert!(first.starts_with("phm_"));
        assert_eq!(first.len(), 68);
        assert_ne!(first, second);
    }

    #[test]
    fn matching_songs_only_gain_missing_optional_metadata() {
        let mut db =
            crate::db::open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
        db.execute(
            "INSERT INTO songs (id,title,artist,album,year,genre,audio,uploaded_by,uploaded_at,status)
             VALUES ('existing','Blue in Green','Miles Davis','',NULL,'Existing genre',?,'user','2026-01-01','ready')",
            [vec![0x01_u8, 0x02]],
        )
        .expect("insert existing track");

        let tx = db.transaction().expect("start metadata upsert transaction");
        let first = ValidSong {
            title: "Blue in Green".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            year: Some(1959),
            genre: "New genre".to_string(),
        };
        let (id, created, enriched) =
            save_song(&tx, &first, "2026-02-01").expect("enrich existing track");
        assert_eq!(id, "existing");
        assert!(!created);
        assert!(enriched);

        let second = ValidSong {
            album: "A different album".to_string(),
            year: Some(1960),
            genre: "A different genre".to_string(),
            ..first
        };
        let (_, created, enriched) =
            save_song(&tx, &second, "2026-02-02").expect("leave populated metadata alone");
        assert!(!created);
        assert!(!enriched);
        tx.commit().expect("commit metadata upserts");

        let (album, year, genre, audio) = db
            .query_row(
                "SELECT album,year,genre,audio FROM songs WHERE id='existing'",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i16>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                    ))
                },
            )
            .expect("read enriched track");
        assert_eq!(album, "Kind of Blue");
        assert_eq!(year, Some(1959));
        assert_eq!(genre, "Existing genre");
        assert_eq!(audio, [0x01, 0x02]);

        let tx = db
            .transaction()
            .expect("start case-sensitive duplicate check");
        let case_variant = ValidSong {
            title: "blue in Green".to_string(),
            artist: "Miles Davis".to_string(),
            album: String::new(),
            year: None,
            genre: String::new(),
        };
        let (variant_id, created, _) =
            save_song(&tx, &case_variant, "2026-02-03").expect("insert case variant");
        assert!(created);
        assert_ne!(variant_id, "existing");
        tx.commit().expect("commit case-sensitive insertion");
    }
}
