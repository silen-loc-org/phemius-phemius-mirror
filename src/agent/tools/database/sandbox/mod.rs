//! A throwaway, read-only copy of the music library for the chat agent.
//!
//! The agent never runs SQL against the live database. Instead the first tool
//! call in each request opens a fresh in-memory `DuckDB` and copies the music
//! metadata into it. Further calls in that request run guarded read-only
//! statements against the same sandbox; it is dropped when the request ends.
//! That keeps the model away from the live file, audio blobs, and anything but
//! the music tables, without sharing a sandbox across requests.

use super::sqlguard::guard_read_only_sql;
use anyhow::{Context, Result, anyhow};
use duckdb::{Config, Connection, appender_params_from_iter, types::Value as DuckValue};
use serde_json::{Value as Json, json};
use std::sync::{Arc, Mutex, MutexGuard};

/// Rows handed back to the model per query, so one `SELECT *` cannot flood it.
const MAX_RESULT_ROWS: usize = 200;

/// Rows copied per request, so a huge library cannot exhaust the memory.
const MAX_COPIED_ROWS: usize = 20_000;

/// The user-facing metadata for ready tracks copied into the agent's sandbox.
///
/// Internal identifiers, upload details, processing state, and audio data stay
/// in the library and are not exposed to the agent.
const SONG_COLUMNS: &[(&str, &str)] = &[
    ("title", "VARCHAR"),
    ("artist", "VARCHAR"),
    ("album", "VARCHAR"),
    ("year", "SMALLINT"),
    ("genre", "VARCHAR"),
];

/// Runs one read-only statement against a copy of the music tables.
///
/// The SQL is parsed and checked by [`guard_read_only_sql`] first: it has to be
/// a single statement that only reads and must not name a file. The returned
/// JSON carries the column names, the rows and whether more were available.
#[cfg(test)]
pub fn query_songs(library: &Connection, sql: &str, guest: bool) -> Result<Json> {
    SandboxSession::default().query_songs(library, sql, guest)
}

/// Reports the schema of the music tables, as seen by the same sandbox the
/// query tool reads, so the model always sees the shape it can query.
#[cfg(test)]
pub fn songs_schema(library: &Connection, guest: bool) -> Result<Json> {
    SandboxSession::default().songs_schema(library, guest)
}

/// A fresh sandbox shared by tool calls made during one request.
///
/// The session is created per request and never stored in application state.
/// Its mutex protects `DuckDB`'s non-`Sync` connection while allowing the
/// session handle to move to Actix's blocking pool.
#[derive(Clone, Default)]
pub struct SandboxSession {
    sandbox: Arc<Mutex<Option<MusicSandbox>>>,
}

impl SandboxSession {
    /// Runs a guarded statement in this request's sandbox, creating it on first use.
    pub fn query_songs(&self, library: &Connection, sql: &str, guest: bool) -> Result<Json> {
        let statement = guard_read_only_sql(sql)?;
        let sandbox = self.lock_or_create(library, guest)?;
        sandbox
            .as_ref()
            .expect("sandbox was initialized")
            .run(&statement)
    }

    /// Returns the schema from this request's sandbox, creating it on first use.
    pub fn songs_schema(&self, library: &Connection, guest: bool) -> Result<Json> {
        let sandbox = self.lock_or_create(library, guest)?;
        sandbox.as_ref().expect("sandbox was initialized").schema()
    }

    fn lock_or_create(
        &self,
        library: &Connection,
        guest: bool,
    ) -> Result<MutexGuard<'_, Option<MusicSandbox>>> {
        let mut sandbox = self
            .sandbox
            .lock()
            .map_err(|error| anyhow!("music sandbox session lock was poisoned: {error}"))?;
        if sandbox.is_none() {
            *sandbox = Some(MusicSandbox::copy_from(library, guest)?);
        }
        Ok(sandbox)
    }
}

/// An in-memory `DuckDB` holding a copy of the music tables.
///
/// Built once per request and dropped with the session: `Drop` closes the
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
    fn copy_from(library: &Connection, guest: bool) -> Result<Self> {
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
        let visibility = if guest {
            " AND profanity IS NOT TRUE"
        } else {
            ""
        };
        let select = format!(
            "SELECT {select} FROM songs WHERE status = 'ready'{visibility} LIMIT {MAX_COPIED_ROWS}"
        );

        let mut read = library
            .prepare(&select)
            .context("reading the music tables for the sandbox")?;
        let mut rows = read.query([])?;
        let mut copied_rows = Vec::with_capacity(MAX_COPIED_ROWS);
        while let Some(row) = rows.next()? {
            let values = (0..SONG_COLUMNS.len())
                .map(|index| row.get::<usize, DuckValue>(index))
                .collect::<duckdb::Result<Vec<_>>>()
                .context("reading a music row for the sandbox")?;
            copied_rows.push(values);
        }
        let copied = copied_rows.len();
        if copied >= MAX_COPIED_ROWS {
            log::warn!("Music sandbox hit the copy cap of {MAX_COPIED_ROWS} rows");
        }
        let mut appender = connection
            .appender("songs")
            .context("opening the sandbox songs appender")?;
        appender
            .append_rows(
                copied_rows
                    .iter()
                    .map(|values| appender_params_from_iter(values.iter())),
            )
            .context("bulk-appending music rows into the sandbox")?;
        appender
            .flush()
            .context("flushing music rows into the sandbox")?;
        drop(appender);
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
mod tests;
