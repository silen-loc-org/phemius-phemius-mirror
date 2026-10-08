use anyhow::Result;
use duckdb::{Connection, params};

use super::StoredApiKey;

/// Saves an API key's hash; the original secret is not retained.
pub fn store_api_key(
    db: &Connection,
    id: &str,
    name: &str,
    key_hash: &str,
    created_at: &str,
) -> Result<()> {
    db.execute(
        "INSERT INTO api_keys (id,name,key_hash,created_at) VALUES (?,?,?,?)",
        params![id, name, key_hash, created_at],
    )?;
    Ok(())
}

/// Checks whether a hash belongs to a non-revoked key.
pub fn api_key_is_active(db: &Connection, key_hash: &str) -> Result<bool> {
    let count = db.query_row(
        "SELECT COUNT(*) FROM api_keys WHERE key_hash = ? AND revoked_at IS NULL",
        [key_hash],
        |row| row.get::<_, i64>(0),
    )?;
    Ok(count > 0)
}

/// Lists API keys newest first without exposing the stored hashes.
pub fn stored_api_keys(db: &Connection) -> Result<Vec<StoredApiKey>> {
    let mut stmt = db.prepare(
        "SELECT id,name,created_at,revoked_at FROM api_keys ORDER BY created_at DESC,id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredApiKey {
            id: row.get(0)?,
            name: row.get(1)?,
            created_at: row.get(2)?,
            revoked_at: row.get(3)?,
        })
    })?;
    rows.collect::<duckdb::Result<Vec<_>>>().map_err(Into::into)
}

/// Revokes a key once. Returns false if it does not exist or is already revoked.
pub fn revoke_api_key(db: &Connection, id: &str, revoked_at: &str) -> Result<bool> {
    let updated = db.execute(
        "UPDATE api_keys SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL",
        params![revoked_at, id],
    )?;
    Ok(updated > 0)
}
