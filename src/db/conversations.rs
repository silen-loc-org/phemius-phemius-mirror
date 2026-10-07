use anyhow::{Result, anyhow};
use duckdb::{Connection, params};

use super::{CONVERSATION_PAGE_SIZE, StoredConversation};

/// Inserts or updates a transcript, refusing to touch another user's row.
pub fn save_conversation(
    db: &Connection,
    user_id: &str,
    id: &str,
    model: &str,
    messages_json: &str,
) -> Result<()> {
    let updated_at = chrono::Utc::now().to_rfc3339();
    let existing_user = db
        .query_row(
            "SELECT user_id FROM ai_conversations WHERE id = ?",
            [id],
            |row| row.get::<_, String>(0),
        )
        .ok();

    match existing_user {
        Some(owner) if owner == user_id => {
            db.execute(
                "UPDATE ai_conversations SET model = ?, messages = ?, updated_at = ? WHERE id = ? AND user_id = ?",
                params![model, messages_json, updated_at, id, user_id],
            )?;
        }
        Some(_) => return Err(anyhow!("conversation belongs to another user")),
        None => {
            db.execute(
                "INSERT INTO ai_conversations (id,user_id,model,messages,created_at,updated_at) VALUES (?,?,?,?,?,?)",
                params![id, user_id, model, messages_json, updated_at, updated_at],
            )?;
        }
    }
    Ok(())
}

/// Reads one page of a user's transcripts, newest activity first.
///
/// Returns the page plus whether older transcripts remain.
pub fn stored_conversations(
    db: &Connection,
    user_id: &str,
    page: usize,
) -> Result<(Vec<StoredConversation>, bool)> {
    let offset = page
        .saturating_sub(1)
        .saturating_mul(CONVERSATION_PAGE_SIZE);
    let offset = i64::try_from(offset).unwrap_or(i64::MAX);
    let limit = i64::try_from(CONVERSATION_PAGE_SIZE + 1).unwrap_or(i64::MAX);
    let mut stmt = db.prepare(
        "SELECT id,messages,created_at,updated_at FROM ai_conversations
         WHERE user_id = ? ORDER BY updated_at DESC,id DESC LIMIT ? OFFSET ?",
    )?;
    let rows = stmt.query_map(params![user_id, limit, offset], |row| {
        Ok(StoredConversation {
            id: row.get(0)?,
            messages: row.get(1)?,
            created_at: row.get(2)?,
            updated_at: row.get(3)?,
        })
    })?;
    let mut conversations = rows.collect::<duckdb::Result<Vec<_>>>()?;
    let has_more = conversations.len() > CONVERSATION_PAGE_SIZE;
    conversations.truncate(CONVERSATION_PAGE_SIZE);
    Ok((conversations, has_more))
}
