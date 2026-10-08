use anyhow::Result;
use duckdb::{Connection, params};

use super::{
    PendingAudio, ProfanityCandidate, ProfanitySummary, SONG_PAGE_SIZE, Song, SongMetadata,
    SongStorageUsage,
};

/// Reads a page of songs in a stable order for API clients to iterate.
pub fn metadata_songs_page(
    db: &Connection,
    page: usize,
    page_size: usize,
) -> Result<(Vec<SongMetadata>, bool)> {
    let offset = page.saturating_sub(1).saturating_mul(page_size);
    let offset = i64::try_from(offset).unwrap_or(i64::MAX);
    let limit = i64::try_from(page_size.saturating_add(1)).unwrap_or(i64::MAX);
    let mut stmt = db.prepare(
        "SELECT id,title,artist,album,year,genre,uploaded_at,profanity FROM songs
         ORDER BY TRY_CAST(uploaded_at AS TIMESTAMPTZ) DESC NULLS LAST,
                  uploaded_at DESC,artist,title,album,id
         LIMIT ? OFFSET ?",
    )?;
    let rows = stmt.query_map(duckdb::params![limit, offset], |row| {
        Ok(SongMetadata {
            id: row.get(0)?,
            title: row.get(1)?,
            artist: row.get(2)?,
            album: row.get(3)?,
            year: row.get(4)?,
            genre: row.get(5)?,
            created_at: row.get(6)?,
            profanity: row.get(7)?,
        })
    })?;
    let mut songs = rows.collect::<duckdb::Result<Vec<_>>>()?;
    let has_more = songs.len() > page_size;
    songs.truncate(page_size);
    Ok((songs, has_more))
}

/// Returns logical byte totals for audio and track metadata across all songs.
pub fn song_storage_usage(db: &Connection) -> Result<SongStorageUsage> {
    db.query_row(
        "SELECT COUNT(*),
                CAST(COALESCE(SUM(
                    CASE WHEN audio = X'' THEN 0 ELSE octet_length(audio) END
                ), 0) AS BIGINT),
                CAST(COALESCE(SUM(
                    octet_length(encode(title)) + octet_length(encode(artist))
                    + octet_length(encode(album)) + octet_length(encode(genre))
                    + CASE WHEN year IS NULL THEN 0 ELSE 2 END
                ), 0) AS BIGINT)
         FROM songs",
        [],
        |row| {
            Ok(SongStorageUsage {
                song_count: row.get(0)?,
                audio_bytes: row.get(1)?,
                metadata_bytes: row.get(2)?,
            })
        },
    )
    .map_err(Into::into)
}

/// Reads one page of ready songs matching a search term.
///
/// Returns the page plus whether more matching songs remain.
pub fn search_songs_page(
    db: &Connection,
    query: &str,
    page: usize,
    hide_profane: bool,
) -> Result<(Vec<Song>, bool)> {
    let offset = page.saturating_sub(1).saturating_mul(SONG_PAGE_SIZE);
    let offset = i64::try_from(offset).unwrap_or(i64::MAX);
    let limit = i64::try_from(SONG_PAGE_SIZE + 1).unwrap_or(i64::MAX);
    let mut stmt = db.prepare(
        "SELECT id,title,artist,album,COALESCE(CAST(year AS VARCHAR), ''),genre,audio != X'',profanity FROM songs
         WHERE status = 'ready' AND (? = FALSE OR profanity IS NOT TRUE)
           AND (? = '' OR title ILIKE '%' || ? || '%' OR artist ILIKE '%' || ? || '%'
             OR album ILIKE '%' || ? || '%' OR genre ILIKE '%' || ? || '%')
         ORDER BY artist,title LIMIT ? OFFSET ?",
    )?;
    let rows = stmt.query_map(
        params![
            hide_profane,
            query,
            query,
            query,
            query,
            query,
            limit,
            offset
        ],
        |row| {
            Ok(Song {
                id: row.get(0)?,
                title: row.get(1)?,
                artist: row.get(2)?,
                album: row.get(3)?,
                year: row.get(4)?,
                genre: row.get(5)?,
                has_audio: row.get(6)?,
                profanity: row.get(7)?,
            })
        },
    )?;
    let mut songs = rows.collect::<duckdb::Result<Vec<_>>>()?;
    let has_more = songs.len() > SONG_PAGE_SIZE;
    songs.truncate(SONG_PAGE_SIZE);
    Ok((songs, has_more))
}

/// Lists ready tracks that still need the requested classification pass.
pub fn profanity_candidates(db: &Connection, llm: bool) -> Result<Vec<ProfanityCandidate>> {
    let condition = if llm {
        "profanity IS NOT TRUE AND COALESCE(profanity_llm_checked,FALSE) = FALSE"
    } else {
        "COALESCE(profanity_keywords_checked,FALSE) = FALSE"
    };
    let mut stmt = db.prepare(&format!(
        "SELECT id,title,artist,album,genre FROM songs
         WHERE status = 'ready' AND {condition}
         ORDER BY artist,title,id"
    ))?;
    let rows = stmt.query_map([], |row| {
        Ok(ProfanityCandidate {
            id: row.get(0)?,
            title: row.get(1)?,
            artist: row.get(2)?,
            album: row.get(3)?,
            genre: row.get(4)?,
        })
    })?;
    rows.collect::<duckdb::Result<Vec<_>>>().map_err(Into::into)
}

/// Marks a song as checked by the deterministic English/German word list.
pub fn save_profanity_keyword_result(db: &Connection, id: &str, flagged: bool) -> Result<()> {
    db.execute(
        "UPDATE songs SET profanity=CASE WHEN ? THEN TRUE ELSE COALESCE(profanity,FALSE) END,
             profanity_keywords_checked=TRUE WHERE id=?",
        params![flagged, id],
    )?;
    Ok(())
}

/// Stores an LLM result without ever clearing a previous profanity flag.
pub fn save_profanity_llm_result(db: &Connection, id: &str, flagged: bool) -> Result<()> {
    db.execute(
        "UPDATE songs SET profanity=CASE WHEN ? THEN TRUE ELSE COALESCE(profanity,FALSE) END,
             profanity_llm_checked=TRUE WHERE id=? AND profanity IS NOT TRUE",
        params![flagged, id],
    )?;
    Ok(())
}

/// Reads the overall classifier status for the admin screen.
pub fn profanity_summary(db: &Connection) -> Result<ProfanitySummary> {
    db.query_row(
        "SELECT COUNT(*),
                COUNT(*) FILTER (WHERE profanity IS TRUE),
                COUNT(*) FILTER (WHERE profanity_keywords_checked),
                COUNT(*) FILTER (WHERE profanity_llm_checked)
         FROM songs WHERE status = 'ready'",
        [],
        |row| {
            Ok(ProfanitySummary {
                total: row.get(0)?,
                flagged: row.get(1)?,
                keywords_checked: row.get(2)?,
                llm_checked: row.get(3)?,
            })
        },
    )
    .map_err(Into::into)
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
