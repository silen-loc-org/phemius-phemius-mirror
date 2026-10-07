use anyhow::{Context, Result, anyhow};
use duckdb::{Config, Connection, OptionalExt, params};
use std::{
    fs,
    path::Path,
    sync::{Mutex, MutexGuard, OnceLock},
};

const CACHE_SCHEMA_VERSION: i32 = 1;
const CACHE_MEMORY_LIMIT: &str = "500MB";
const MAX_CACHE_DELTA_ROWS: i64 = 50_000;

/// Durable, metadata-only copy of ready songs for agent queries.
///
/// The cache is file-backed, and its base snapshot is overlaid with a small
/// change table so normal edits do not require copying the whole catalog.
pub struct AgentSongCache {
    path: String,
    connection: OnceLock<Mutex<Connection>>,
    opening: Mutex<()>,
}

impl AgentSongCache {
    pub fn new(path: String) -> Self {
        Self {
            path,
            connection: OnceLock::new(),
            opening: Mutex::new(()),
        }
    }

    /// Applies committed song changes from the source DB before an agent read.
    pub fn sync(&self, source: &Connection) -> Result<()> {
        let mut cache = self.connection()?;
        sync_cache(&mut cache, source)
    }

    pub fn query(&self, sql: &str) -> Result<serde_json::Value> {
        let cache = self.connection()?;
        let mut statement = cache
            .prepare(sql)
            .context("preparing the agent-cache query")?;
        let mut rows = statement
            .query([])
            .context("running the agent-cache query")?;
        let mut output_rows = Vec::new();
        let mut truncated = false;
        while let Some(row) = rows.next().context("reading an agent-cache row")? {
            if output_rows.len() >= super::MAX_RESULT_ROWS {
                truncated = true;
                break;
            }
            output_rows.push(serde_json::Value::Array(
                super::row_values(row)
                    .iter()
                    .map(super::value_to_json)
                    .collect(),
            ));
        }
        drop(rows);
        let columns = statement.column_names();
        Ok(serde_json::json!({
            "columns": columns,
            "rows": output_rows,
            "row_count": output_rows.len(),
            "truncated": truncated,
            "note": if truncated {
                "More rows matched than were returned; add a LIMIT or narrow the query."
            } else {
                "All matching rows are shown."
            },
        }))
    }

    pub fn schema(&self) -> Result<serde_json::Value> {
        let cache = self.connection()?;
        let row_count: i64 = cache
            .query_row("SELECT COUNT(*) FROM songs", [], |row| row.get(0))
            .context("counting cached songs")?;
        Ok(serde_json::json!({
            "tables": [{
                "table": "songs",
                "row_count": row_count,
                "columns": [
                    { "name": "title", "type": "VARCHAR" },
                    { "name": "artist", "type": "VARCHAR" },
                    { "name": "album", "type": "VARCHAR" },
                    { "name": "year", "type": "SMALLINT" },
                    { "name": "genre", "type": "VARCHAR" },
                ],
            }],
            "notes": [
                "Queries use a file-backed metadata cache refreshed from the library.",
                "Only ready-track metadata is exposed; audio and internal data are not in the cache.",
                "Only read-only single statements against songs are accepted.",
            ],
        }))
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        if self.connection.get().is_none() {
            let _opening = self
                .opening
                .lock()
                .map_err(|error| anyhow!("agent cache open lock poisoned: {error}"))?;
            if self.connection.get().is_none() {
                let path = Path::new(&self.path);
                if let Some(parent) = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                {
                    fs::create_dir_all(parent).with_context(|| {
                        format!("creating agent cache directory {}", parent.display())
                    })?;
                }
                let temp_directory = format!("{}.tmp", self.path);
                let config = Config::default()
                    .max_memory(CACHE_MEMORY_LIMIT)
                    .context("setting agent cache memory limit")?
                    .with("temp_directory", temp_directory)
                    .context("setting agent cache spill directory")?
                    .with("max_temp_directory_size", "10GB")
                    .context("setting agent cache spill limit")?
                    .enable_external_access(false)
                    .context("disabling external access in the agent cache")?;
                let connection = Connection::open_with_flags(&self.path, config)
                    .with_context(|| format!("opening agent cache at {}", self.path))?;
                initialize_cache(&connection)?;
                let _ = self.connection.set(Mutex::new(connection));
            }
        }
        self.connection
            .get()
            .expect("agent cache initialized above")
            .lock()
            .map_err(|error| anyhow!("agent cache connection lock poisoned: {error}"))
    }
}

fn initialize_cache(cache: &Connection) -> Result<()> {
    cache.execute_batch(
        "CREATE TABLE IF NOT EXISTS _phemius_agent_cache_state (
            id INTEGER PRIMARY KEY,
            schema_version INTEGER NOT NULL,
            source_id VARCHAR NOT NULL,
            source_revision BIGINT NOT NULL
        );
        INSERT INTO _phemius_agent_cache_state (id,schema_version,source_id,source_revision)
            VALUES (1,0,'',-1) ON CONFLICT DO NOTHING;
        CREATE TABLE IF NOT EXISTS _phemius_agent_song_base (
            song_id VARCHAR NOT NULL,
            title VARCHAR NOT NULL,
            artist VARCHAR NOT NULL,
            album VARCHAR NOT NULL,
            year SMALLINT,
            genre VARCHAR NOT NULL
        );
        CREATE TABLE IF NOT EXISTS _phemius_agent_song_delta (
            song_id VARCHAR PRIMARY KEY,
            is_ready BOOLEAN NOT NULL,
            title VARCHAR,
            artist VARCHAR,
            album VARCHAR,
            year SMALLINT,
            genre VARCHAR
        );
        CREATE OR REPLACE VIEW songs AS
            SELECT base.title, base.artist, base.album, base.year, base.genre
            FROM _phemius_agent_song_base AS base
            WHERE NOT EXISTS (
                SELECT 1 FROM _phemius_agent_song_delta AS changes
                WHERE changes.song_id = base.song_id
            )
            UNION ALL
            SELECT changes.title, changes.artist, changes.album, changes.year, changes.genre
            FROM _phemius_agent_song_delta AS changes
            WHERE changes.is_ready;",
    )?;
    Ok(())
}

fn sync_cache(cache: &mut Connection, source: &Connection) -> Result<()> {
    let (source_id, source_revision): (String, i64) = source.query_row(
        "SELECT source_id,revision FROM agent_cache_revision WHERE id = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let (schema_version, cached_source_id, cached_revision): (i32, String, i64) = cache.query_row(
        "SELECT schema_version,source_id,source_revision
             FROM _phemius_agent_cache_state WHERE id = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;

    if schema_version != CACHE_SCHEMA_VERSION
        || cached_source_id != source_id
        || cached_revision < 0
        || cached_revision > source_revision
    {
        return rebuild(cache, source, &source_id, source_revision);
    }

    let changed_song_ids = {
        let mut statement = source.prepare(
            "SELECT song_id FROM agent_song_changes WHERE revision > ? ORDER BY revision",
        )?;
        let rows = statement.query_map([cached_revision], |row| row.get::<_, String>(0))?;
        rows.collect::<duckdb::Result<Vec<_>>>()?
    };
    let delta_count: i64 = cache.query_row(
        "SELECT COUNT(*) FROM _phemius_agent_song_delta",
        [],
        |row| row.get(0),
    )?;
    if delta_count + i64::try_from(changed_song_ids.len()).unwrap_or(i64::MAX)
        >= MAX_CACHE_DELTA_ROWS
    {
        return rebuild(cache, source, &source_id, source_revision);
    }

    if !changed_song_ids.is_empty() {
        let tx = cache.transaction()?;
        for song_id in &changed_song_ids {
            let current_song = source
                .query_row(
                    "SELECT id,title,artist,album,year,genre FROM songs
                     WHERE id = ? AND status = 'ready'",
                    [song_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<i16>>(4)?,
                            row.get::<_, String>(5)?,
                        ))
                    },
                )
                .optional()?;
            if let Some((id, title, artist, album, year, genre)) = current_song {
                tx.execute(
                    "INSERT INTO _phemius_agent_song_delta
                        (song_id,is_ready,title,artist,album,year,genre)
                     VALUES (?,TRUE,?,?,?,?,?)
                     ON CONFLICT (song_id) DO UPDATE SET
                        is_ready=TRUE,title=excluded.title,artist=excluded.artist,
                        album=excluded.album,year=excluded.year,genre=excluded.genre",
                    params![id, title, artist, album, year, genre],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO _phemius_agent_song_delta
                        (song_id,is_ready,title,artist,album,year,genre)
                     VALUES (?,FALSE,NULL,NULL,NULL,NULL,NULL)
                     ON CONFLICT (song_id) DO UPDATE SET
                        is_ready=FALSE,title=NULL,artist=NULL,album=NULL,year=NULL,genre=NULL",
                    [song_id],
                )?;
            }
        }
        tx.execute(
            "UPDATE _phemius_agent_cache_state
             SET schema_version=?,source_id=?,source_revision=? WHERE id=1",
            params![CACHE_SCHEMA_VERSION, source_id, source_revision],
        )?;
        tx.commit()?;
    } else if cached_revision != source_revision {
        cache.execute(
            "UPDATE _phemius_agent_cache_state SET source_revision=? WHERE id=1",
            [source_revision],
        )?;
    }

    source.execute(
        "DELETE FROM agent_song_changes WHERE revision <= ?",
        [source_revision],
    )?;
    Ok(())
}

fn rebuild(
    cache: &mut Connection,
    source: &Connection,
    source_id: &str,
    source_revision: i64,
) -> Result<()> {
    log::info!("Rebuilding agent metadata cache from the library");
    let tx = cache.transaction()?;
    tx.execute("DELETE FROM _phemius_agent_song_base", [])?;
    tx.execute("DELETE FROM _phemius_agent_song_delta", [])?;
    let mut statement = source
        .prepare("SELECT id,title,artist,album,year,genre FROM songs WHERE status = 'ready'")?;
    let mut rows = statement.query([])?;
    let mut copied = 0_usize;
    {
        let mut appender = tx.appender("_phemius_agent_song_base")?;
        while let Some(row) = rows.next()? {
            appender.append_row(params![
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<i16>>(4)?,
                row.get::<_, String>(5)?,
            ])?;
            copied += 1;
        }
        appender.flush()?;
    }
    tx.execute(
        "UPDATE _phemius_agent_cache_state
         SET schema_version=?,source_id=?,source_revision=? WHERE id=1",
        params![CACHE_SCHEMA_VERSION, source_id, source_revision],
    )?;
    tx.commit()?;
    source.execute(
        "DELETE FROM agent_song_changes WHERE revision <= ?",
        [source_revision],
    )?;
    log::info!("Agent metadata cache rebuilt with {copied} ready songs");
    Ok(())
}
