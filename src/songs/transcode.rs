use super::metadata::parse_year;
use crate::{
    audio::{self, TrackMetadata},
    db,
    state::AppState,
};
use actix_web::web::Data;
use duckdb::params;

/// Converts a song's audio to FLAC and marks the row ready.
///
/// The row is deleted if the conversion fails or the result cannot be stored,
/// so a broken upload never leaves a half-populated song behind.
pub(super) fn persist_converted_audio(
    state: &AppState,
    id: &str,
    source: &[u8],
    metadata: TrackMetadata,
) {
    let Ok(converted) = audio::convert_to_flac(source, metadata) else {
        if let Ok(db) = state.db.connection() {
            let _ = db.execute("DELETE FROM songs WHERE id = ?", [id]);
        }
        log::warn!("Failed to decode or encode uploaded audio for song {id}");
        return;
    };
    let year = match parse_year(&converted.year) {
        Ok(year) => year,
        Err(error) => {
            if let Ok(db) = state.db.connection() {
                let _ = db.execute("DELETE FROM songs WHERE id = ?", [id]);
            }
            log::warn!("Could not store invalid year for song {id}: {error}");
            return;
        }
    };
    if let Ok(mut db) = state.db.connection() {
        let result = (|| {
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE songs SET title=?,artist=?,album=?,year=?,genre=?,audio=?,status='ready',
                     profanity=NULL,profanity_keywords_checked=FALSE,profanity_llm_checked=FALSE
                 WHERE id=?",
                params![
                    converted.title,
                    converted.artist,
                    converted.album,
                    year,
                    converted.genre,
                    converted.flac,
                    id
                ],
            )?;
            tx.commit()?;
            Ok::<(), anyhow::Error>(())
        })();
        if let Err(error) = result {
            log::error!("Could not save FLAC for song {id}: {error}");
            let _ = db.execute("DELETE FROM songs WHERE id = ?", [id]);
        }
    }
}

/// Resumes conversions interrupted by a restart.
///
/// Runs once, on the first request that finds the database available. Rows left
/// mid-conversion with no audio are dropped, and the rest are re-queued.
pub fn queue_legacy_transcodes(state: &Data<AppState>) {
    let pending = match state.db.connection() {
        Ok(db) => match db::pending_legacy_audio(&db) {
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
