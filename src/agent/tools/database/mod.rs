//! Read-only database access used by the agent's music-library tools.

mod sandbox;
mod sqlguard;

pub use sandbox::{AgentSongCache, query_songs, songs_schema};
