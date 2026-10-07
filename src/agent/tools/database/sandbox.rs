//! A throwaway, read-only copy of the music library for the chat agent.
//!
//! The agent never runs SQL against the live database. Instead every call
//! opens a fresh in-memory `DuckDB`, copies the music metadata into it from
//! the app's own connection, runs one guarded read-only statement there, and
//! drops the database before returning. That keeps the model away from the
//! live file, from the audio blobs, and from anything but the music tables —
//! and nothing survives between calls.

use super::sqlguard::guard_read_only_sql;
use anyhow::{Context, Result};
use duckdb::{Config, Connection, params_from_iter, types::Value as DuckValue};
use serde_json::{Value as Json, json};

/// Rows handed back to the model per query, so one `SELECT *` cannot flood it.
const MAX_RESULT_ROWS: usize = 200;

/// Rows copied per call, so a huge library cannot exhaust the memory.
const MAX_COPIED_ROWS: usize = 20_000;

/// The user-facing metadata for ready tracks copied into the agent's sandbox.
///
/// Internal identifiers, upload details, processing state, and audio data stay
/// in the library and are not exposed to the agent.
const SONG_COLUMNS: &[(&str, &str)] = &[
    ("title", "VARCHAR"),
    ("artist", "VARCHAR"),
    ("album", "VARCHAR"),
    ("year", "VARCHAR"),
    ("genre", "VARCHAR"),
];

/// Runs one read-only statement against a copy of the music tables.
///
/// The SQL is parsed and checked by [`guard_read_only_sql`] first: it has to be
/// a single statement that only reads and must not name a file. The returned
/// JSON carries the column names, the rows and whether more were available.
pub fn query_songs(library: &Connection, sql: &str) -> Result<Json> {
    let statement = guard_read_only_sql(sql)?;
    let sandbox = MusicSandbox::copy_from(library)?;
    let result = sandbox.run(&statement);
    drop(sandbox);
    result
}

/// Reports the schema of the music tables, as seen by the same sandbox the
/// query tool reads, so the model always sees the shape it can query.
pub fn songs_schema(library: &Connection) -> Result<Json> {
    let sandbox = MusicSandbox::copy_from(library)?;
    let result = sandbox.schema();
    drop(sandbox);
    result
}

/// An in-memory `DuckDB` holding a copy of the music tables.
///
/// Built once per call and dropped with the value: `Drop` closes the
/// connection, which is what releases the in-memory database. There is no
/// file behind it, so nothing is left on disk or in memory afterwards.
struct MusicSandbox {
    connection: Connection,
}

impl MusicSandbox {
    /// Opens an empty in-memory database and fills it from the library.
    ///
    /// External access is switched off from the start, so even a statement
    /// that slipped past the guard would find no file or network to reach.
    /// Reads are enforced by the guard; with the copy made from Rust there is
    /// no attached file to be read-only about.
    fn copy_from(library: &Connection) -> Result<Self> {
        let config = Config::default()
            .max_memory("500MB")
            .context("could not set max memory")?
            .enable_external_access(false)
            .context("disabling external access in the sandbox")?;
        let connection = Connection::open_in_memory_with_flags(config)
            .context("opening the in-memory music sandbox")?;

        let columns = SONG_COLUMNS
            .iter()
            .map(|(name, data_type)| format!("{name} {data_type}"))
            .collect::<Vec<_>>()
            .join(", ");
        connection
            .execute_batch(&format!("CREATE TABLE songs ({columns});"))
            .context("creating the sandbox songs table")?;
        let select = SONG_COLUMNS
            .iter()
            .map(|(name, _)| (*name).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        // Match the visible library: incomplete uploads are not tracks yet.
        let select =
            format!("SELECT {select} FROM songs WHERE status = 'ready' LIMIT {MAX_COPIED_ROWS}");

        let mut read = library
            .prepare(&select)
            .context("reading the music tables for the sandbox")?;
        let mut rows = read.query([])?;
        let mut insert = connection
            .prepare(&format!(
                "INSERT INTO songs VALUES ({placeholders})",
                placeholders = SONG_COLUMNS
                    .iter()
                    .enumerate()
                    .map(|(index, _)| format!("?{}", index + 1))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .context("preparing the sandbox insert")?;
        let mut copied = 0;
        while let Some(row) = rows.next()? {
            let values = (0..SONG_COLUMNS.len())
                .map(|index| row.get::<usize, DuckValue>(index))
                .collect::<duckdb::Result<Vec<_>>>()
                .context("reading a music row for the sandbox")?;
            insert
                .execute(params_from_iter(values))
                .context("copying a music row into the sandbox")?;
            copied += 1;
        }
        if copied >= MAX_COPIED_ROWS {
            log::warn!("Music sandbox hit the copy cap of {MAX_COPIED_ROWS} rows");
        }
        log::debug!("Copied {copied} music rows into a fresh sandbox");
        Ok(Self { connection })
    }

    /// Runs a guarded statement and renders the rows as JSON.
    fn run(&self, statement: &str) -> Result<Json> {
        let mut prepared = self
            .connection
            .prepare(statement)
            .context("preparing the sandboxed query")?;

        // Rows are read before the column names are asked for: the schema only
        // becomes readable once the statement has run, and the streaming
        // reader holds the statement until it is dropped.
        let mut rows = Vec::new();
        let mut truncated = false;
        let mut reader = prepared.query([]).context("running the sandboxed query")?;
        while let Some(row) = reader.next().context("reading a sandboxed row")? {
            if rows.len() >= MAX_RESULT_ROWS {
                truncated = true;
                break;
            }
            rows.push(Json::Array(
                row_values(row).iter().map(value_to_json).collect(),
            ));
        }
        drop(reader);
        let columns = prepared.column_names();

        Ok(json!({
            "columns": columns,
            "rows": rows,
            "row_count": rows.len(),
            "truncated": truncated,
            "note": if truncated {
                "More rows matched than were returned; add a LIMIT or narrow the query."
            } else {
                "All matching rows are shown."
            },
        }))
    }

    /// Describes the copied tables and their columns.
    fn schema(&self) -> Result<Json> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT column_name, data_type FROM duckdb_columns()
                 WHERE table_name = 'songs' ORDER BY column_index",
            )
            .context("reading the sandbox schema")?;
        let mut rows = statement.query([])?;
        let mut columns = Vec::new();
        while let Some(row) = rows.next()? {
            columns.push(json!({
                "name": row.get::<_, String>(0)?,
                "type": row.get::<_, String>(1)?,
            }));
        }
        Ok(json!({
            "tables": [{
                "table": "songs",
                "row_count": self.row_count(),
                "columns": columns,
            }],
            "notes": [
                "This is a temporary in-memory copy of the music tables; the live library is never queried.",
                "Only read-only single statements are accepted, so a query cannot change anything.",
                "Only user-facing track metadata is exposed; internal IDs, upload details, status, and audio are not included.",
            ],
        }))
    }

    /// How many rows the copied table holds.
    fn row_count(&self) -> usize {
        self.connection
            .query_row("SELECT count(*) FROM songs", [], |row| row.get::<_, i64>(0))
            .unwrap_or(0)
            .max(0)
            .try_into()
            .unwrap_or(usize::MAX)
    }
}

/// Reads every column of a sandbox row, however wide the query was.
///
/// A query written by the model can project any number of columns, and the
/// row count is only known after the statement has run — which is also when
/// the streaming reader still holds it. Reading until the index runs out
/// sidesteps both.
fn row_values(row: &duckdb::Row<'_>) -> Vec<DuckValue> {
    let mut values = Vec::new();
    loop {
        match row.get::<usize, DuckValue>(values.len()) {
            Ok(value) => values.push(value),
            // Out of bounds is the end of the row; anything else renders as null.
            Err(duckdb::Error::InvalidColumnIndex(_)) => return values,
            Err(error) => {
                log::warn!("Could not read sandbox column {}: {error}", values.len());
                values.push(DuckValue::Null);
                return values;
            }
        }
    }
}

/// Renders a sandbox value as JSON, so blobs never reach the model in full.
#[allow(clippy::match_same_arms)] // the integer variants all render as numbers
fn value_to_json(value: &DuckValue) -> Json {
    match value {
        DuckValue::Null => Json::Null,
        DuckValue::Boolean(value) => json!(value),
        DuckValue::TinyInt(value) => json!(value),
        DuckValue::SmallInt(value) => json!(value),
        DuckValue::Int(value) => json!(value),
        DuckValue::BigInt(value) => json!(value),
        DuckValue::HugeInt(value) => json!(value.to_string()),
        DuckValue::UTinyInt(value) => json!(value),
        DuckValue::USmallInt(value) => json!(value),
        DuckValue::UInt(value) => json!(value),
        DuckValue::UBigInt(value) => json!(value),
        DuckValue::UHugeInt(value) => json!(value.to_string()),
        DuckValue::Float(value) => json!(value),
        DuckValue::Double(value) => json!(value),
        DuckValue::Text(value) => Json::String(value.clone()),
        DuckValue::Timestamp(unit, unit_value) | DuckValue::Time64(unit, unit_value) => {
            json!(format!("{unit:?}:{unit_value}"))
        }
        DuckValue::Date32(value) => json!(value),
        DuckValue::Interval {
            months,
            days,
            nanos,
        } => {
            json!(format!("{months}m {days}d {nanos}ns"))
        }
        DuckValue::Blob(bytes) => json!(format!("<binary, {} bytes>", bytes.len())),
        other => Json::String(format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a small library database for the sandbox tests.
    fn library() -> Connection {
        let library = Connection::open_in_memory().expect("open the library");
        library
            .execute_batch(
                "CREATE TABLE songs (
                    id VARCHAR PRIMARY KEY,
                    title VARCHAR NOT NULL,
                    artist VARCHAR NOT NULL,
                    album VARCHAR NOT NULL,
                    year VARCHAR NOT NULL,
                    genre VARCHAR NOT NULL,
                    audio BLOB NOT NULL,
                    uploaded_by VARCHAR NOT NULL,
                    uploaded_at VARCHAR NOT NULL,
                    status VARCHAR NOT NULL DEFAULT 'ready'
                );",
            )
            .expect("create the songs table");
        // Audio is inserted from Rust, the way uploads store it, so the blob
        // holds real bytes rather than a SQL literal.
        let insert = "INSERT INTO songs VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";
        let audio: Vec<u8> = vec![0x66, 0x4c, 0x61, 0x43];
        for (id, title, artist, album, year, status) in [
            (
                "song-1",
                "Blue in Green",
                "Miles Davis",
                "Kind of Blue",
                "1959",
                "ready",
            ),
            (
                "song-2",
                "So What",
                "Miles Davis",
                "Kind of Blue",
                "1959",
                "ready",
            ),
            (
                "song-3",
                "Naima",
                "John Coltrane",
                "Blue Train",
                "1957",
                "processing",
            ),
        ] {
            library
                .execute(
                    insert,
                    params_from_iter(
                        [
                            &id as &dyn duckdb::ToSql,
                            &title,
                            &artist,
                            &album,
                            &year,
                            &"Jazz",
                            &audio,
                            &"user-1",
                            &"2026-01-01",
                            &status,
                        ]
                        .iter()
                        .map(|value| value as &dyn duckdb::ToSql),
                    ),
                )
                .expect("seed the song");
        }
        library
    }

    #[test]
    fn a_query_runs_against_a_copy_of_the_music_tables() {
        let library = library();
        let result = query_songs(
            &library,
            "SELECT title, artist FROM songs WHERE artist = 'Miles Davis' ORDER BY title",
        )
        .expect("run the query");

        assert_eq!(result["columns"], json!(["title", "artist"]));
        assert_eq!(
            result["rows"],
            json!([["Blue in Green", "Miles Davis"], ["So What", "Miles Davis"]])
        );
        assert_eq!(result["row_count"], 2);
        assert_eq!(result["truncated"], false);
    }

    #[test]
    fn the_agent_copy_contains_only_user_facing_track_metadata() {
        let library = library();
        let result = query_songs(&library, "SELECT * FROM songs LIMIT 1")
            .expect("read the copied track metadata");
        assert_eq!(
            result["columns"],
            json!(["title", "artist", "album", "year", "genre"])
        );
        assert_eq!(
            result["rows"][0],
            json!([
                "Blue in Green",
                "Miles Davis",
                "Kind of Blue",
                "1959",
                "Jazz"
            ])
        );

        for technical_column in ["id", "uploaded_by", "uploaded_at", "status", "audio_bytes"] {
            let query = format!("SELECT {technical_column} FROM songs");
            assert!(
                query_songs(&library, &query).is_err(),
                "{technical_column} should not be exposed"
            );
        }

        let incomplete = query_songs(&library, "SELECT title FROM songs WHERE title = 'Naima'")
            .expect("query the ready-track copy");
        assert_eq!(incomplete["row_count"], 0);
    }

    #[test]
    fn the_schema_tool_reports_the_music_tables() {
        let library = library();
        let schema = songs_schema(&library).expect("read the schema");

        assert_eq!(schema["tables"][0]["table"], "songs");
        assert_eq!(schema["tables"][0]["row_count"], 2);
        let names = schema["tables"][0]["columns"]
            .as_array()
            .expect("columns are a list")
            .iter()
            .filter_map(|column| column["name"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["title", "artist", "album", "year", "genre"]);
    }

    #[test]
    fn writes_and_files_are_refused_before_duckdb_is_asked() {
        let library = library();
        for sql in [
            "DELETE FROM songs",
            "SELECT 1; DROP TABLE songs",
            "SELECT * FROM read_csv('/etc/passwd')",
        ] {
            assert!(
                query_songs(&library, sql).is_err(),
                "{sql} should be refused"
            );
        }
        // The library is untouched by the refused statements.
        let remaining: i64 = library
            .query_row("SELECT count(*) FROM songs", [], |row| row.get(0))
            .expect("count the songs");
        assert_eq!(remaining, 3);
    }

    #[test]
    fn the_sandbox_does_not_survive_the_call() {
        let library = library();
        query_songs(&library, "SELECT count(*) FROM songs").expect("run the query");
        // A second call gets a fresh copy, so nothing from the first is kept.
        let result = query_songs(&library, "SELECT count(*) FROM songs").expect("run again");
        assert_eq!(result["rows"], json!([[2]]), "{result}");
    }
}
