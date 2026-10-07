//! Read-only SQL validation for the agent and direct SQL workspace.

mod dialect;
mod guard;
#[cfg(test)]
mod tests;

pub use dialect::MusicDialect;
#[cfg(test)]
pub(super) use guard::MAX_SQL_LEN;
pub use guard::guard_read_only_sql;
