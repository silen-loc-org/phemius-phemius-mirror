use crate::auth::password_hash;
use anyhow::Result;
use duckdb::{Connection, params};
use uuid::Uuid;

use super::StoredUser;

pub fn seed_admin(db: &Connection, username: &str) -> Result<()> {
    db.execute(
        "INSERT INTO users (id,username,email,password_hash,created_at) VALUES (?,?,?,?,?)",
        params![
            Uuid::new_v4().to_string(),
            username,
            Option::<String>::None,
            password_hash("admin")?,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}
/// Lists accounts for the admin user manager, oldest first.
pub fn stored_users(db: &Connection) -> Result<Vec<StoredUser>> {
    let mut stmt = db.prepare(
        "SELECT id,username,email,created_at,expires_at FROM users ORDER BY created_at,id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredUser {
            id: row.get(0)?,
            username: row.get(1)?,
            email: row.get(2)?,
            created_at: row.get(3)?,
            expires_at: row.get(4)?,
        })
    })?;
    rows.collect::<duckdb::Result<Vec<_>>>().map_err(Into::into)
}
