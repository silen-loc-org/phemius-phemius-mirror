//! The two tools the chat agent gets for reading the music library.
//!
//! Both are thin, model-facing wrappers around [`database`]: a query
//! tool that runs one guarded read-only statement against a synchronized,
//! file-backed metadata cache, and a discovery tool that returns its schema.

mod database;

pub use self::database::AgentSongCache;
use self::database::{query_songs, songs_schema};
use crate::state::{AppState, database};
use actix_web::web::{self, Data};
use serde_json::Value as Json;

/// The identifier the model uses to run a query.
pub const QUERY_TOOL: &str = "db_query";

/// The identifier the model uses to read the schema.
pub const DISCOVERY_TOOL: &str = "db_discovery";

/// A tool call parsed out of the model's reply.
#[derive(Debug, Clone)]
pub enum ToolCall {
    Query { sql: String },
    Discovery,
}

/// A tool answer, ready to be handed back to the model.
#[derive(Debug)]
pub struct ToolOutput(pub Json);

impl ToolCall {
    /// Parses a tool call from the model's reply.
    ///
    /// Models routinely wrap their call in fences or explanation, so any JSON
    /// object that names one of the tools is accepted and the rest ignored.
    pub fn parse(reply: &str) -> Option<Self> {
        let payload = extract_json_object(reply)?;
        match payload.get("tool")?.as_str()?.trim() {
            QUERY_TOOL => Some(Self::Query {
                sql: payload
                    .get("sql")
                    .and_then(Json::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            }),
            DISCOVERY_TOOL => Some(Self::Discovery),
            _ => None,
        }
    }

    /// Synchronizes the file-backed cache, then renders the answer.
    ///
    /// The blocking `DuckDB` work happens on the blocking pool, so the async
    /// worker keeps answering while the cache is synchronized and queried.
    pub async fn execute(self, state: &Data<AppState>) -> ToolOutput {
        let state = state.clone();
        let job = move || -> Json {
            let library = match database(&state) {
                Ok(library) => library,
                Err(error) => {
                    log::warn!("Music sandbox could not reach the library: {error:#}");
                    return serde_json::json!({
                        "error": "The music library is not available right now."
                    });
                }
            };
            if let Err(error) = state.agent_song_cache.sync(&library) {
                log::warn!("Agent metadata cache could not synchronize: {error:#}");
                return serde_json::json!({
                    "error": "The music library cache is not available right now."
                });
            }
            drop(library);
            match self {
                Self::Query { sql } => {
                    query_songs(&state.agent_song_cache, &sql).unwrap_or_else(|error| {
                        log::info!("Rejected sandbox query: {error:#}");
                        serde_json::json!({ "error": format!("{error:#}") })
                    })
                }
                Self::Discovery => songs_schema(&state.agent_song_cache).unwrap_or_else(|error| {
                    log::warn!("Music schema discovery failed: {error:#}");
                    serde_json::json!({ "error": format!("{error:#}") })
                }),
            }
        };
        ToolOutput(match web::block(job).await {
            Ok(payload) => payload,
            Err(error) => {
                log::warn!("Music sandbox job failed: {error}");
                serde_json::json!({ "error": "The music sandbox failed to run the tool." })
            }
        })
    }
}

impl std::fmt::Display for ToolCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Query { sql } => write!(formatter, "{QUERY_TOOL}({sql})"),
            Self::Discovery => write!(formatter, "{DISCOVERY_TOOL}()"),
        }
    }
}

/// The system message that tells the model about its tools.
///
/// The schema is spelled out so a first query is usually right, and the
/// protocol is deliberately tiny: one JSON object per reply, results arrive as
/// the next message.
pub fn system_prompt() -> String {
    format!(
        "You are the music assistant for a private library. You may read the \
         library's music database with tools. Choose tools based on the \
         question: use a database tool only when the user asks about this \
         library's contents or when the answer depends on its data. Do not use \
         tools for greetings, general-knowledge questions, opinions, or creative \
         tasks that do not depend on the library; answer those directly. Never \
         guess library-specific facts. Use schema discovery only if you need \
         schema details not already given below. To use a tool, reply with a \
         single JSON object and nothing else; the result comes back as the \
         next message. When you know the answer, reply in Markdown and stop \
         calling tools. Use headings and lists when they make an answer easier \
         to scan, but keep simple answers concise. For song results, make the \
         title and artist prominent and list album, year, and genre as concise \
         bullets; mark missing metadata as not listed. Do not wrap normal \
         answers in code fences.\n\n\
         Tools:\n\
         - {{\"tool\": \"{DISCOVERY_TOOL}\"}}: see what data the library exposes.\n\
         - {{\"tool\": \"{QUERY_TOOL}\", \"sql\": \"...\"}}: run one read-only SQL \
          statement against a synchronized file-backed metadata cache.\n\n\
         The copy holds only user-facing track metadata in `songs`: title, \
         artist, album, year, and genre. Internal IDs, upload details, \
         processing status, and audio data are not exposed.\n\
         Query rules: exactly one statement, read-only (SELECT and friends \
         only), no file or network access, and a LIMIT to keep answers small. \
         Matching is case-insensitive with ILIKE."
    )
}

/// Extracts a JSON object from a model reply, ignoring prose around it.
fn extract_json_object(reply: &str) -> Option<Json> {
    let trimmed = reply.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if start >= end {
        return None;
    }
    serde_json::from_str(trimmed[start..=end].trim()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_calls_are_parsed_from_json_replies() {
        let parsed = ToolCall::parse(r#"{"tool": "db_discovery"}"#).expect("parsed discovery");
        assert!(matches!(parsed, ToolCall::Discovery));

        let parsed = ToolCall::parse(
            "Sure, let me look that up.\n```json\n{\"tool\": \"db_query\", \"sql\": \"SELECT 1\"}\n```",
        )
        .expect("parsed query");
        match parsed {
            ToolCall::Query { sql } => assert_eq!(sql, "SELECT 1"),
            ToolCall::Discovery => panic!("should be a query call"),
        }
    }

    #[test]
    fn prose_and_unknown_tools_are_not_tool_calls() {
        assert!(ToolCall::parse("Your library holds 42 jazz albums.").is_none());
        assert!(ToolCall::parse(r#"{"tool": "read_files"}"#).is_none());
        assert!(ToolCall::parse("").is_none());
    }

    #[test]
    fn system_prompt_makes_database_use_conditional_on_the_question() {
        let prompt = system_prompt();

        assert!(prompt.contains("use a database tool only when the user asks about this"));
        assert!(prompt.contains("Do not use tools for greetings, general-knowledge questions"));
        assert!(prompt.contains("Never guess library-specific facts."));
    }
}
