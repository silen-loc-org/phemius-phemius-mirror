use anyhow::Result;
use duckdb::Connection;

pub fn migrate(connection: &Connection) -> Result<()> {
    create_base_tables(connection)?;
    migrate_auth_schema(connection)?;
    migrate_song_schema(connection)?;
    Ok(())
}

fn create_base_tables(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS users (
            id VARCHAR PRIMARY KEY,
            username VARCHAR UNIQUE NOT NULL,
            email VARCHAR,
            password_hash VARCHAR NOT NULL,
            created_at VARCHAR NOT NULL,
            expires_at VARCHAR
        );
        CREATE TABLE IF NOT EXISTS invites (
            token VARCHAR PRIMARY KEY,
            created_at VARCHAR NOT NULL,
            expires_at VARCHAR
        );
        CREATE TABLE IF NOT EXISTS guest_invites (
            token VARCHAR PRIMARY KEY,
            created_at VARCHAR NOT NULL,
            expires_at VARCHAR NOT NULL
        );
        CREATE TABLE IF NOT EXISTS api_keys (
            id VARCHAR PRIMARY KEY,
            name VARCHAR NOT NULL,
            key_hash VARCHAR UNIQUE NOT NULL,
            created_at VARCHAR NOT NULL,
            revoked_at VARCHAR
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
            year SMALLINT,
            genre VARCHAR NOT NULL,
            filename VARCHAR NOT NULL,
            audio BLOB NOT NULL,
            uploaded_by VARCHAR NOT NULL,
            uploaded_at VARCHAR NOT NULL,
            status VARCHAR NOT NULL DEFAULT 'ready'
        );",
    )?;
    Ok(())
}

fn migrate_auth_schema(connection: &Connection) -> Result<()> {
    // Existing databases have invites without an expiration timestamp. They
    // are treated as expired, while newly generated invitations get a deadline.
    if !has_column(connection, "invites", "expires_at")? {
        connection.execute("ALTER TABLE invites ADD COLUMN expires_at VARCHAR", [])?;
    }
    // Permanent accounts have no expiry; guest accounts receive one at creation.
    if !has_column(connection, "users", "expires_at")? {
        connection.execute("ALTER TABLE users ADD COLUMN expires_at VARCHAR", [])?;
    }
    // Guest QR codes are reusable passes, not credentials for a pre-created
    // user. Preserve existing tokens and deadlines while removing their old
    // one-user association.
    if has_column(connection, "guest_invites", "user_id")? {
        connection.execute_batch("ALTER TABLE guest_invites DROP COLUMN user_id")?;
    }
    Ok(())
}

fn migrate_song_schema(connection: &Connection) -> Result<()> {
    let legacy_mp3_rows = has_column(connection, "songs", "mime_type")?;
    // DuckDB won't alter a table while an index depends on it. This index is
    // recreated after all song schema migrations have completed.
    connection.execute_batch("DROP INDEX IF EXISTS songs_search_idx;")?;
    // Upgrade databases created before asynchronous FLAC ingest.
    if !has_column(connection, "songs", "status")? {
        connection.execute(
            "ALTER TABLE songs ADD COLUMN status VARCHAR DEFAULT 'ready'",
            [],
        )?;
    }
    if !has_column(connection, "songs", "profanity")? {
        connection.execute("ALTER TABLE songs ADD COLUMN profanity BOOLEAN", [])?;
    }
    if !has_column(connection, "songs", "profanity_keywords_checked")? {
        connection.execute(
            "ALTER TABLE songs ADD COLUMN profanity_keywords_checked BOOLEAN DEFAULT FALSE",
            [],
        )?;
    }
    if !has_column(connection, "songs", "profanity_llm_checked")? {
        connection.execute(
            "ALTER TABLE songs ADD COLUMN profanity_llm_checked BOOLEAN DEFAULT FALSE",
            [],
        )?;
    }
    if legacy_mp3_rows {
        connection.execute("UPDATE songs SET status = 'processing'", [])?;
    }
    if has_column(connection, "songs", "mime_type")? {
        connection.execute("ALTER TABLE songs DROP COLUMN mime_type", [])?;
    }
    if has_column(connection, "songs", "filename")? {
        connection.execute("ALTER TABLE songs DROP COLUMN filename", [])?;
    }
    let year_type: String = connection.query_row(
        "SELECT data_type FROM information_schema.columns WHERE table_name = 'songs' AND column_name = 'year'",
        [],
        |row| row.get(0),
    )?;
    if year_type != "SMALLINT" {
        // Older databases stored years as text, including empty or malformed
        // values. Convert valid years and treat the rest as unknown (NULL).
        connection.execute_batch(
            "ALTER TABLE songs ALTER COLUMN year DROP NOT NULL;
             ALTER TABLE songs ALTER COLUMN year TYPE SMALLINT
                 USING TRY_CAST(NULLIF(TRIM(year), '') AS SMALLINT);",
        )?;
    }
    connection
        .execute_batch("CREATE INDEX IF NOT EXISTS songs_search_idx ON songs (artist, title);")?;
    Ok(())
}

fn has_column(connection: &Connection, table: &str, column: &str) -> Result<bool> {
    let count = connection.query_row(
        "SELECT COUNT(*) FROM information_schema.columns WHERE table_name = ? AND column_name = ?",
        [table, column],
        |row| row.get::<_, i64>(0),
    )?;
    Ok(count > 0)
}
