use crate::{agent::InferenceClient, config::Config, db::LazyDatabase, youtube::YouTubeClient};
use actix_web::web::Data;
use anyhow::Result;
use duckdb::Connection;
use std::sync::{Mutex, MutexGuard, Once};

/// In-process progress for the single background profanity/content-filter job.
#[derive(Clone)]
pub struct ProfanityJobStatus {
    pub mode: String,
    pub running: bool,
    pub total: usize,
    pub processed: usize,
    pub flagged: usize,
    pub failures: usize,
}

/// State shared by every request handler.
pub struct AppState {
    pub db: LazyDatabase,
    /// Guards the one-time resume of conversions left over from a previous run.
    pub pending_resumed: Once,
    pub inference: InferenceClient,
    pub youtube: YouTubeClient,
    pub config: Config,
    pub profanity_job: Mutex<Option<ProfanityJobStatus>>,
}

/// The shared database handle used by request handlers.
///
/// `DuckDB` is opened and migrated on the first call, so a fresh instance serves
/// `/up` while a previous one may still hold the file lock. Once the database is
/// available, conversions left unfinished by an earlier instance are resumed.
pub fn database(state: &Data<AppState>) -> Result<MutexGuard<'_, Connection>> {
    state.db.open()?;
    state
        .pending_resumed
        .call_once(|| crate::songs::queue_legacy_transcodes(state));
    state.db.connection()
}
