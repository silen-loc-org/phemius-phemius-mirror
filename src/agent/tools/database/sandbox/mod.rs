//! Read-only queries against the file-backed agent metadata cache.

mod cache;
#[cfg(test)]
mod tests;

use super::sqlguard::guard_read_only_sql;
use anyhow::Result;
use duckdb::types::Value as DuckValue;
use serde_json::{Value as Json, json};

pub use cache::AgentSongCache;

/// Rows handed back to the model per query, so one `SELECT *` cannot flood it.
pub(super) const MAX_RESULT_ROWS: usize = 200;

/// Runs one guarded read-only statement against the synchronized metadata cache.
pub fn query_songs(cache: &AgentSongCache, sql: &str) -> Result<Json> {
    let statement = guard_read_only_sql(sql)?;
    cache.query(&statement)
}

/// Reports the schema and ready-song count available to the agent.
pub fn songs_schema(cache: &AgentSongCache) -> Result<Json> {
    cache.schema()
}

/// Reads every projected column, regardless of its width.
fn row_values(row: &duckdb::Row<'_>) -> Vec<DuckValue> {
    let mut values = Vec::new();
    loop {
        match row.get::<usize, DuckValue>(values.len()) {
            Ok(value) => values.push(value),
            Err(duckdb::Error::InvalidColumnIndex(_)) => return values,
            Err(error) => {
                log::warn!(
                    "Could not read agent-cache column {}: {error}",
                    values.len()
                );
                values.push(DuckValue::Null);
                return values;
            }
        }
    }
}

/// Renders `DuckDB` values as JSON.
fn value_to_json(value: &DuckValue) -> Json {
    match value {
        DuckValue::Null => Json::Null,
        DuckValue::Boolean(value) => json!(value),
        DuckValue::TinyInt(value) => json!(value),
        DuckValue::SmallInt(value) => json!(value),
        DuckValue::Int(value) | DuckValue::Date32(value) => json!(value),
        DuckValue::BigInt(value) => json!(value),
        DuckValue::HugeInt(value) => json!(value.to_string()),
        DuckValue::UTinyInt(value) => json!(value),
        DuckValue::USmallInt(value) => json!(value),
        DuckValue::UInt(value) => json!(value),
        DuckValue::UBigInt(value) => json!(value),
        DuckValue::UHugeInt(value) => json!(value.to_string()),
        DuckValue::Float(value) => json!(value),
        DuckValue::Double(value) => json!(value),
        DuckValue::Text(value) => Json::String(value.clone()),
        DuckValue::Timestamp(unit, unit_value) | DuckValue::Time64(unit, unit_value) => {
            json!(format!("{unit:?}:{unit_value}"))
        }
        DuckValue::Interval {
            months,
            days,
            nanos,
        } => json!(format!("{months}m {days}d {nanos}ns")),
        DuckValue::Blob(bytes) => json!(format!("<binary, {} bytes>", bytes.len())),
        other => Json::String(format!("{other:?}")),
    }
}
