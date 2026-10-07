//! Runs a chat turn, including any library-tool round trips.

use super::{inference, tools};
use crate::state::AppState;
use actix_web::web::Data;

/// Tool round trips allowed per turn before the model is asked to answer.
const MAX_TOOL_ROUNDS: usize = 8;

/// The final reply and tool round trips produced during one agent turn.
pub(crate) struct AgentTurn {
    pub(crate) reply: String,
    pub(crate) tool_trace: Vec<inference::ChatMessage>,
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
/// transcript, but are not included in the browser's chat history. A reply
/// that is not a tool call is the answer. After [`MAX_TOOL_ROUNDS`] calls the
/// model is asked to answer with what it has, so a turn always ends with
/// something to read.
pub(crate) async fn run_turn(
    state: &Data<AppState>,
    model: &str,
    messages: &[inference::ChatMessage],
) -> anyhow::Result<AgentTurn> {
    let mut history = vec![inference::ChatMessage {
        role: "system".to_string(),
        content: tools::system_prompt(),
    }];
    history.extend(messages.iter().cloned());
    let mut tool_trace = Vec::new();

    for round in 0..MAX_TOOL_ROUNDS {
        let reply = complete(state, model, &history).await?;
        let Some(call) = tools::ToolCall::parse(&reply) else {
            return Ok(AgentTurn { reply, tool_trace });
        };
        let label = call.to_string();
        log::info!("Chat agent calls {label} (round {})", round + 1);
        let tools::ToolOutput(result) = call.execute(state).await;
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
    }
    history.push(inference::ChatMessage {
        role: "user".to_string(),
        content: "No more tool calls. Answer the user now in Markdown with what you have. Keep simple answers concise.".to_string(),
    });
    let reply = complete(state, model, &history).await?;
    Ok(AgentTurn { reply, tool_trace })
}

/// One non-streaming model call over the whole history.
async fn complete(
    state: &Data<AppState>,
    model: &str,
    history: &[inference::ChatMessage],
) -> anyhow::Result<String> {
    let (url, payload) = inference::request(&state.inference.api, model, history);
    let response = state
        .inference
        .http
        .post(url)
        .json(&payload)
        .send()
        .await?
        .error_for_status()?;
    let body: serde_json::Value = response.json().await?;
    inference::response_text(&body)
        .ok_or_else(|| anyhow::anyhow!("the inference service returned no text"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
