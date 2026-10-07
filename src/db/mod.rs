//! `DuckDB` connection lifecycle, schema migrations, and domain queries.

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

/// Logical byte totals for song audio and its track metadata.
pub struct SongStorageUsage {
    pub song_count: i64,
    pub audio_bytes: i64,
    pub metadata_bytes: i64,
}

/// A conversion left unfinished by an earlier instance, resumed on startup.
pub type PendingAudio = (String, String, String, String, String, String, Vec<u8>);

pub use connection::LazyDatabase;
#[cfg(test)]
pub(super) use connection::{is_lock_conflict, open_database};
pub use conversations::{save_conversation, stored_conversations};
#[cfg(test)]
pub(super) use migrations::migrate;
pub use songs::{
    pending_legacy_audio, record_agent_song_change, search_songs_page, song_storage_usage,
};
#[cfg(test)]
pub(super) use users::seed_admin;
pub use users::stored_users;
