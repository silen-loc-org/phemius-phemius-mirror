//! `DuckDB` connection lifecycle, schema migrations, and domain queries.

mod api_keys;
mod connection;
mod conversations;
mod migrations;
mod songs;
#[cfg(test)]
mod tests;
mod users;

pub const CONVERSATION_PAGE_SIZE: usize = 20;
pub const SONG_PAGE_SIZE: usize = 50;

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
    pub profanity: Option<bool>,
}

/// Metadata returned by the authenticated song API, without audio data.
#[derive(serde::Serialize)]
pub struct SongMetadata {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: Option<i16>,
    pub genre: String,
    pub created_at: String,
    pub profanity: Option<bool>,
}

/// Text metadata provided to the background profanity-classification jobs.
pub struct ProfanityCandidate {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
}

/// Aggregate classification state shown on the administrator page.
pub struct ProfanitySummary {
    pub total: i64,
    pub flagged: i64,
    pub keywords_checked: i64,
    pub llm_checked: i64,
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
    pub expires_at: Option<String>,
}

/// An API key shown in the admin key manager. The secret hash is never exposed.
pub struct StoredApiKey {
    pub id: String,
    pub name: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

/// Logical byte totals for song audio and its track metadata.
pub struct SongStorageUsage {
    pub song_count: i64,
    pub audio_bytes: i64,
    pub metadata_bytes: i64,
}

/// A conversion left unfinished by an earlier instance, resumed on startup.
pub type PendingAudio = (String, String, String, String, String, String, Vec<u8>);

pub use api_keys::{api_key_is_active, revoke_api_key, store_api_key, stored_api_keys};
pub use connection::LazyDatabase;
#[cfg(test)]
pub(super) use connection::{is_lock_conflict, open_database};
pub use conversations::{save_conversation, stored_conversations};
#[cfg(test)]
pub(super) use migrations::migrate;
pub use songs::{
    metadata_songs_page, pending_legacy_audio, profanity_candidates, profanity_summary,
    save_profanity_keyword_result, save_profanity_llm_result, search_songs_page,
    song_storage_usage,
};
#[cfg(test)]
pub(super) use users::seed_admin;
pub use users::stored_users;
