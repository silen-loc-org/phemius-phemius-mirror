use crate::auth::password_hash;
use anyhow::{Context, Result, anyhow};
use duckdb::{Connection, params};
use std::sync::{Mutex, MutexGuard, OnceLock};
use uuid::Uuid;

pub const CONVERSATION_PAGE_SIZE: usize = 20;

/// A song as shown in the library list, without its audio blob.
#[derive(Clone)]
pub struct Song {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: String,
    pub genre: String,
    pub has_audio: bool,
}

/// A saved chat transcript, as shown in the debug inspector.
pub struct StoredConversation {
    pub id: String,
    pub messages: String,
    pub created_at: String,
    pub updated_at: String,
}

/// An account shown in the admin user manager.
pub struct StoredUser {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub created_at: String,
}

/// A conversion left unfinished by an earlier instance, resumed on startup.
pub type PendingAudio = (String, String, String, String, String, String, Vec<u8>);

/// Holds the `DuckDB` connection until the first request needs it.
///
/// Startup deliberately does not touch the database: a new instance binds its
/// port and answers `/up` even while the previous instance still holds the
/// `DuckDB` file lock, so a restart does not have to wait for the old process to
/// exit. The schema migration runs once, on first use, and later calls reuse the
/// same connection. If the lock is still held at that point the request fails
/// with an explanatory error and the next request tries again.
pub struct LazyDatabase {
    path: String,
    reset_db: bool,
    admin_username: Option<String>,
    connection: OnceLock<Mutex<Connection>>,
    /// Serializes the one-time open so concurrent first requests share a
    /// single attempt instead of racing on the database file.
    opening: Mutex<()>,
}

impl LazyDatabase {
    pub fn new(path: String, reset_db: bool, admin_username: Option<String>) -> Self {
        Self {
            path,
            reset_db,
            admin_username,
            connection: OnceLock::new(),
            opening: Mutex::new(()),
        }
    }

    /// Opens and migrates the database unless it is already open.
    pub fn open(&self) -> Result<()> {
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
        match open_database(&self.path, self.reset_db, self.admin_username.as_deref()) {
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
    pub fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.open()?;
        self.connection
            .get()
            .expect("connection initialized above")
            .lock()
            .map_err(|error| anyhow!("database mutex poisoned: {error}"))
    }
}

/// Opens `DuckDB` at `path`, migrating the schema and applying `RESET_DB`.
///
/// Only called from [`LazyDatabase::open`], so the schema changes run exactly
/// once per process. A lock conflict is reported to the caller instead of being
/// waited out: the HTTP server is already listening, so the next request can
/// succeed once the other instance has released the file.
pub fn open_database(
    path: &str,
    reset_db: bool,
    admin_username: Option<&str>,
) -> Result<Connection> {
    if reset_db && std::path::Path::new(path).exists() {
        std::fs::remove_file(path).with_context(|| format!("removing database at {path}"))?;
    }
    let connection = Connection::open(path).with_context(|| format!("opening DuckDB at {path}"))?;
    migrate(&connection)?;
    if reset_db {
        let username = admin_username.unwrap_or("admin");
        seed_admin(&connection, username)?;
        log::info!("Seeded admin account; log in with username '{username}' and password 'admin'");
    }
    Ok(connection)
}

/// Whether a `DuckDB` error message describes a file held by another process.
pub fn is_lock_conflict(message: &str) -> bool {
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
            created_at VARCHAR NOT NULL,
            expires_at VARCHAR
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
    // Existing databases have invites without an expiration timestamp. They
    // are treated as expired, while newly generated invitations get a deadline.
    let _ = connection.execute("ALTER TABLE invites ADD COLUMN expires_at VARCHAR", []);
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

/// Creates the configured admin account used by `RESET_DB` instances.
pub fn seed_admin(db: &Connection, username: &str) -> Result<()> {
    db.execute(
        "INSERT INTO users (id,username,email,password_hash,created_at) VALUES (?,?,?,?,?)",
        params![
            Uuid::new_v4().to_string(),
            username,
            Option::<String>::None,
            password_hash("admin")?,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}

/// Searches ready songs by title, artist, album, or genre.
///
/// An empty `query` lists the library, ordered by artist then title.
pub fn search_songs(db: &Connection, query: &str) -> Result<Vec<Song>> {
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

/// Inserts or updates a transcript, refusing to touch another user's row.
pub fn save_conversation(
    db: &Connection,
    user_id: &str,
    id: &str,
    model: &str,
    messages_json: &str,
) -> Result<()> {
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
                params![model, messages_json, updated_at, id, user_id],
            )?;
        }
        Some(_) => return Err(anyhow!("conversation belongs to another user")),
        None => {
            db.execute(
                "INSERT INTO ai_conversations (id,user_id,model,messages,created_at,updated_at) VALUES (?,?,?,?,?,?)",
                params![id, user_id, model, messages_json, updated_at, updated_at],
            )?;
        }
    }
    Ok(())
}

/// Reads one page of a user's transcripts, newest activity first.
///
/// Returns the page plus whether older transcripts remain.
pub fn stored_conversations(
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

/// Lists accounts for the admin user manager, oldest first.
pub fn stored_users(db: &Connection) -> Result<Vec<StoredUser>> {
    let mut stmt =
        db.prepare("SELECT id,username,email,created_at FROM users ORDER BY created_at,id")?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredUser {
            id: row.get(0)?,
            username: row.get(1)?,
            email: row.get(2)?,
            created_at: row.get(3)?,
        })
    })?;
    rows.collect::<duckdb::Result<Vec<_>>>().map_err(Into::into)
}

/// Loads conversions that have not been stored yet, so they can be resumed.
pub fn pending_legacy_audio(db: &Connection) -> Result<Vec<PendingAudio>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duckdb_stores_flac_blobs_and_searches_track_metadata() {
        let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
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
        let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
        let messages =
            r#"[{"role":"user","content":"Hello"},{"role":"assistant","content":"Hi there"}]"#;
        for index in 0..=CONVERSATION_PAGE_SIZE {
            save_conversation(
                &db,
                "user-1",
                &format!("conversation-{index:02}"),
                "test-model",
                messages,
            )
            .expect("save conversation");
        }
        save_conversation(&db, "user-2", "another-user", "test-model", messages)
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
    fn conversations_cannot_be_overwritten_across_users() {
        let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
        save_conversation(&db, "user-1", "shared-id", "test-model", "[]").expect("save owner");
        assert!(
            save_conversation(&db, "user-2", "shared-id", "test-model", "[]").is_err(),
            "a second user must not overwrite the transcript"
        );
    }

    #[test]
    fn recovery_queries_handle_blob_audio() {
        let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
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
        let lazy = LazyDatabase::new(path.clone(), false, None);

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
    fn reset_seed_creates_admin_with_hashed_password() {
        let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
        seed_admin(&db, "admin").expect("seed admin");

        let (username, hash) = db
            .query_row("SELECT username,password_hash FROM users", [], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .expect("read seeded admin");
        assert_eq!(username, "admin");
        assert!(crate::auth::verify_password("admin", &hash));
        assert!(!crate::auth::verify_password("wrong password", &hash));
    }

    #[test]
    fn invitation_tokens_are_valid_only_before_their_expiration() {
        let db = open_database(":memory:", false, None).expect("initialize in-memory DuckDB");
        let now = chrono::Utc::now();
        db.execute(
            "INSERT INTO invites (token,created_at,expires_at) VALUES (?,?,?),(?,?,?)",
            params![
                "expired",
                now.to_rfc3339(),
                (now - chrono::Duration::seconds(1)).to_rfc3339(),
                "active",
                now.to_rfc3339(),
                (now + chrono::Duration::days(1)).to_rfc3339(),
            ],
        )
        .expect("insert test invitations");

        let valid: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM invites WHERE expires_at::TIMESTAMPTZ > current_timestamp",
                [],
                |row| row.get(0),
            )
            .expect("count valid invitations");
        assert_eq!(valid, 1);
    }
}
