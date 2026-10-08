//! Song forms, ingest, conversion, and playback.

pub const MAX_AUDIO_SIZE: usize = 100 * 1024 * 1024;

pub mod forms;
pub(crate) mod metadata;
mod playback;
mod transcode;
mod upload;

pub use forms::{edit_song_page, new_song_page, update_song, youtube_metadata};
pub use playback::play_song;
pub use transcode::queue_legacy_transcodes;
pub use upload::upload_song;
