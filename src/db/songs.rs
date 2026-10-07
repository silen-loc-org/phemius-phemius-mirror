use anyhow::Result;
use duckdb::{Connection, params};

use super::{PendingAudio, Song};

/// Searches ready songs by title, artist, album, or genre.
///
/// An empty `query` lists the library, ordered by artist then title.
pub fn search_songs(db: &Connection, query: &str) -> Result<Vec<Song>> {
    let mut stmt = db.prepare(
            "SELECT id,title,artist,album,COALESCE(CAST(year AS VARCHAR), ''),genre,audio != X'' FROM songs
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
/// Loads conversions that have not been stored yet, so they can be resumed.
pub fn pending_legacy_audio(db: &Connection) -> Result<Vec<PendingAudio>> {
    let mut stmt = db.prepare(
        "SELECT id,title,artist,album,COALESCE(CAST(year AS VARCHAR), ''),genre,audio FROM songs WHERE status = 'processing' AND audio != X''",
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
