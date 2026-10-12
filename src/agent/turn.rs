//! Runs a chat turn, including any library-tool round trips.

use super::{inference, tools};
use crate::state::AppState;
use actix_web::web::Data;
use futures_util::{Stream, StreamExt};
use std::pin::Pin;

/// Tool round trips allowed per turn before the model is asked to answer.
const MAX_TOOL_ROUNDS: usize = 8;

/// The final reply and tool round trips produced during one agent turn.
pub(crate) struct AgentTurn {
    pub(crate) reply: String,
    pub(crate) tool_trace: Vec<inference::ChatMessage>,
}

/// Updates produced while the model is deciding whether to call a library
/// tool, then streaming the user-facing answer.
pub(crate) enum TurnEvent {
    ReplyChunk(String),
    Thinking,
    Finished(AgentTurn),
}

impl AgentTurn {
    /// Adds internal tool round trips to the persisted transcript without
    /// changing the browser-supplied conversation used for later turns.
    pub(crate) fn saved_transcript(
        &self,
        messages: &[inference::ChatMessage],
    ) -> Vec<inference::ChatMessage> {
        let mut transcript = messages.to_vec();
        transcript.extend_from_slice(&self.tool_trace);
        transcript.push(inference::ChatMessage {
            role: "assistant".to_string(),
            content: self.reply.clone(),
        });
        transcript
    }
}

/// Runs the model with its tools until it answers in Markdown.
///
/// Each round sends the whole transcript; a reply that is a tool call runs
/// the tool against the sandbox and the result joins the transcript as the
/// next message. Those tool round trips are also returned for the saved debug
/// transcript, but are not included in the browser's chat history. The start
/// of a possible JSON tool call is held back so it is never shown as an answer;
/// normal Markdown answer chunks are forwarded as they arrive. After
/// [`MAX_TOOL_ROUNDS`] calls the model is asked to answer with what it has.
pub(crate) fn run_turn(
    state: Data<AppState>,
    model: String,
    messages: Vec<inference::ChatMessage>,
    guest: bool,
) -> Pin<Box<dyn Stream<Item = anyhow::Result<TurnEvent>> + Send>> {
    Box::pin(async_stream::try_stream! {
        let mut history = vec![inference::ChatMessage {
            role: "system".to_string(),
            content: tools::system_prompt(),
        }];
        history.extend(messages);
        let mut tool_trace = Vec::new();
        let tool_session = tools::SandboxSession::default();

        for round in 0..MAX_TOOL_ROUNDS {
            let mut reply = String::new();
            let mut held_prefix = String::new();
            let mut stream_reply = false;
            let mut response = inference::stream(&state.inference, &model, &history).await?;
            while let Some(delta) = response.next().await {
                let delta = delta?;
                reply.push_str(&delta);
                if stream_reply {
                    yield TurnEvent::ReplyChunk(delta);
                    continue;
                }

                held_prefix.push_str(&delta);
                match possible_tool_prefix(&held_prefix) {
                    None | Some(true) => {}
                    Some(false) => {
                        stream_reply = true;
                        yield TurnEvent::ReplyChunk(std::mem::take(&mut held_prefix));
                    }
                }
            }

            if reply.trim().is_empty() {
                Err(anyhow::anyhow!("the inference service returned an empty response"))?;
            }
            if let Some(call) = tools::ToolCall::parse(&reply) {
                if stream_reply {
                    yield TurnEvent::Thinking;
                }
                let label = call.to_string();
                log::info!("Chat agent calls {label} (round {})", round + 1);
                let tools::ToolOutput(result) = call.execute(&state, guest, &tool_session).await;
                let tool_call = inference::ChatMessage {
                    role: "assistant".to_string(),
                    content: reply,
                };
                let tool_result = inference::ChatMessage {
                    role: "user".to_string(),
                    content: format!("tool result for {label}:\n{result}"),
                };
                history.push(tool_call.clone());
                history.push(tool_result.clone());
                tool_trace.extend([tool_call, tool_result]);
                continue;
            }
            if !stream_reply {
                yield TurnEvent::ReplyChunk(std::mem::take(&mut held_prefix));
            }

            yield TurnEvent::Finished(AgentTurn { reply, tool_trace });
            return;
        }

        history.push(inference::ChatMessage {
            role: "user".to_string(),
            content: "No more tool calls. Answer the user now in Markdown with what you have. Keep simple answers concise.".to_string(),
        });
        let mut reply = String::new();
        let mut response = inference::stream(&state.inference, &model, &history).await?;
        while let Some(delta) = response.next().await {
            let delta = delta?;
            reply.push_str(&delta);
            yield TurnEvent::ReplyChunk(delta);
        }
        if reply.trim().is_empty() {
            Err(anyhow::anyhow!("the inference service returned an empty response"))?;
        }
        yield TurnEvent::Finished(AgentTurn { reply, tool_trace });
    })
}

/// Whether a partial reply could still be a tool call. Strict tool replies
/// start with a JSON object; fenced JSON replies are also kept internal.
fn possible_tool_prefix(reply: &str) -> Option<bool> {
    let trimmed = reply.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        return Some(true);
    }
    if let Some(fence) = trimmed.strip_prefix("```") {
        let Some((language, _)) = fence.split_once('\n') else {
            return (fence.len() >= 24).then_some(false);
        };
        return Some(matches!(language.trim(), "" | "json" | "JSON"));
    }
    if "```".starts_with(trimmed) {
        return None;
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn possible_tool_prefix_holds_back_json_calls_but_streams_markdown() {
        assert_eq!(possible_tool_prefix(" {\"tool\":"), Some(true));
        assert_eq!(possible_tool_prefix("Here is the answer"), Some(false));
        assert_eq!(possible_tool_prefix("```json\n"), Some(true));
        assert_eq!(possible_tool_prefix("```sql\nSELECT 1"), Some(false));
        assert_eq!(possible_tool_prefix("``"), None);
    }

    #[test]
    fn saved_transcript_includes_tool_calls_and_results_before_the_answer() {
        let messages = vec![inference::ChatMessage {
            role: "user".to_string(),
            content: "Find Naima".to_string(),
        }];
        let turn = AgentTurn {
            reply: "Naima".to_string(),
            tool_trace: vec![
                inference::ChatMessage {
                    role: "assistant".to_string(),
                    content: r#"{"tool":"db_query","sql":"SELECT title FROM songs"}"#.to_string(),
                },
                inference::ChatMessage {
                    role: "user".to_string(),
                    content: "tool result for db_query(SELECT title FROM songs):\n[{\"title\":\"Naima\"}]"
                        .to_string(),
                },
            ],
        };

        let transcript = turn.saved_transcript(&messages);

        assert_eq!(transcript.len(), 4);
        assert_eq!(transcript[0].content, "Find Naima");
        assert!(transcript[1].content.contains("SELECT title FROM songs"));
        assert!(transcript[2].content.contains("Naima"));
        assert_eq!(transcript[3].content, "Naima");
        assert_eq!(
            messages.len(),
            1,
            "the browser conversation stays unchanged"
        );
    }
}
