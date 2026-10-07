//! Guard rails for the SQL the chat agent is allowed to run.
//!
//! The agent never queries the library database directly: [`crate::agent::tools`]
//! copies the music tables into a throwaway in-memory `DuckDB` first, and the
//! statement only ever runs there. This module is the second line of defence —
//! the SQL is parsed with [`sqlparser`] and has to come back as a single,
//! read-only query that cannot reach the filesystem or the network.

use anyhow::{Result, anyhow, bail};
use sqlparser::{
    ast::{Expr, Query, SetExpr, Statement, TableFactor, Visit, Visitor},
    dialect::Dialect,
    parser::Parser,
};
use std::ops::ControlFlow;

/// Longest query the agent may send, in bytes.
pub const MAX_SQL_LEN: usize = 8_000;

/// Table functions the sandbox may read: `DuckDB`'s own catalogue plus the
/// generators that need no files. Anything else, such as `read_csv` or
/// `glob`, is refused while parsing.
const SAFE_TABLE_FUNCTIONS: &[&str] = &[
    "duckdb_columns",
    "duckdb_databases",
    "duckdb_functions",
    "duckdb_indexes",
    "duckdb_settings",
    "duckdb_tables",
    "duckdb_types",
    "generate_series",
    "range",
    "unnest",
];

/// Scalar functions that read or write outside the database.
///
/// The sandbox runs with `enable_external_access` off, so these fail there
/// too; listing them keeps the refusal early and legible to the model.
const FILE_FUNCTIONS: &[&str] = &[
    "glob",
    "read_blob",
    "read_csv",
    "read_csv_auto",
    "read_json",
    "read_json_auto",
    "read_ndjson",
    "read_ndjson_auto",
    "read_parquet",
    "read_text",
    "read_xlsx",
    "write_blob",
    "write_csv",
    "write_json",
    "write_parquet",
];

/// The SQL dialect of the music sandbox.
///
/// `sqlparser` ships a `DuckDbDialect`, and it also understands `INSTALL`,
/// `LOAD` and `DETACH` — statements a read-only sandbox has no business
/// running. This dialect keeps `DuckDB`'s query syntax, the part the agent
/// actually writes, and leaves those three out so they fail while parsing
/// instead of reaching the engine.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MusicDialect;

impl Dialect for MusicDialect {
    fn is_identifier_start(&self, ch: char) -> bool {
        ch.is_alphabetic() || ch == '_'
    }

    fn is_identifier_part(&self, ch: char) -> bool {
        ch.is_alphabetic() || ch.is_ascii_digit() || ch == '$' || ch == '_'
    }

    /// See <https://duckdb.org/docs/stable/sql/dialect/keywords_and_identifiers>
    fn identifier_quote_style(&self, _identifier: &str) -> Option<char> {
        Some('"')
    }

    /// See <https://duckdb.org/docs/stable/sql/query_syntax/from>
    fn supports_from_first_select(&self) -> bool {
        true
    }

    /// See <https://duckdb.org/docs/stable/sql/expressions/star#excluding-columns>
    fn supports_select_wildcard_exclude(&self) -> bool {
        true
    }

    /// See <https://duckdb.org/docs/stable/sql/query_syntax/select#replace-clause>
    fn supports_select_wildcard_replace(&self) -> bool {
        true
    }

    /// See <https://duckdb.org/docs/stable/sql/query_syntax/orderby>
    fn supports_order_by_all(&self) -> bool {
        true
    }

    /// See <https://duckdb.org/docs/stable/sql/query_syntax/aggregates#filtered-aggregate-functions>
    fn supports_filter_during_aggregation(&self) -> bool {
        true
    }

    fn supports_group_by_expr(&self) -> bool {
        true
    }

    /// See <https://duckdb.org/docs/stable/sql/functions/lambda>
    fn supports_lambda_functions(&self) -> bool {
        true
    }

    /// `DuckDB` uses this syntax for `STRUCT`s and `MAP`s.
    fn supports_dictionary_syntax(&self) -> bool {
        true
    }

    fn support_map_literal_syntax(&self) -> bool {
        true
    }

    fn supports_array_typedef_with_brackets(&self) -> bool {
        true
    }

    /// See <https://duckdb.org/docs/stable/sql/functions/operators>
    fn supports_pipe_operator(&self) -> bool {
        true
    }

    fn supports_bitwise_shift_operators(&self) -> bool {
        true
    }

    fn supports_named_fn_args_with_eq_operator(&self) -> bool {
        true
    }

    fn supports_named_fn_args_with_assignment_operator(&self) -> bool {
        true
    }

    /// See <https://duckdb.org/docs/stable/sql/functions/date#part-specifiers>
    fn allow_extract_single_quotes(&self) -> bool {
        true
    }

    fn supports_comma_separated_trim(&self) -> bool {
        true
    }

    fn supports_numeric_literal_underscores(&self) -> bool {
        true
    }

    /// `DuckDB` supports `NOTNULL` as an alias for `IS NOT NULL`.
    fn supports_notnull_operator(&self) -> bool {
        true
    }

    fn supports_explain_with_utility_options(&self) -> bool {
        true
    }

    fn supports_trailing_commas(&self) -> bool {
        true
    }

    // Extension and database management stay switched off on purpose: the
    // sandbox never installs, loads or detaches anything.
    fn supports_install(&self) -> bool {
        false
    }

    fn supports_load_extension(&self) -> bool {
        false
    }

    fn supports_detach(&self) -> bool {
        false
    }
}

/// Parses `sql` and returns the one read-only statement it contains.
///
/// The returned text is the printed AST, so comments are gone and what runs is
/// exactly what was inspected.
pub fn guard_read_only_sql(sql: &str) -> Result<String> {
    if sql.trim().is_empty() {
        bail!("The query is empty.");
    }
    if sql.len() > MAX_SQL_LEN {
        bail!("Keep the query under {MAX_SQL_LEN} characters.");
    }
    let statements = Parser::parse_sql(&MusicDialect, sql)
        .map_err(|error| anyhow!("The query could not be parsed: {error}"))?;
    let [statement] = statements.as_slice() else {
        bail!(
            "Run exactly one statement per call; this query holds {}.",
            statements.len()
        );
    };
    if let ControlFlow::Break(reason) = statement.visit(&mut ReadOnlyGuard) {
        bail!("{reason}");
    }
    Ok(statement.to_string())
}

/// Walks a parsed statement and reports the first thing it must not do.
///
/// The walk covers the whole tree, so a write hidden in a CTE or a subquery
/// is caught just like a top-level one.
struct ReadOnlyGuard;

impl Visitor for ReadOnlyGuard {
    type Break = String;

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<Self::Break> {
        match statement {
            // Reading the catalogue is read-only too, so `SHOW` and `DESCRIBE`
            // are welcome alongside queries.
            Statement::Query(_)
            | Statement::ShowTables { .. }
            | Statement::ShowColumns { .. }
            | Statement::ExplainTable { .. } => ControlFlow::Continue(()),
            // `EXPLAIN ANALYZE INSERT ...` really does run the statement, so the
            // inner one has to earn its place.
            Statement::Explain { statement, .. } if is_read_only(statement) => {
                ControlFlow::Continue(())
            }
            _ => ControlFlow::Break(not_read_only()),
        }
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Self::Break> {
        match query.body.as_ref() {
            SetExpr::Select(_)
            | SetExpr::Query(_)
            | SetExpr::SetOperation { .. }
            | SetExpr::Values(_)
            | SetExpr::Table(_) => ControlFlow::Continue(()),
            // `INSERT`, `UPDATE`, `DELETE` and `MERGE` are all reachable as a
            // query body, which is how a write hides inside a `WITH` clause.
            _ => ControlFlow::Break(not_read_only()),
        }
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<Self::Break> {
        match factor {
            // A `Table` with arguments is how `DuckDB` spells a table function,
            // and that is the shape that reaches the filesystem.
            TableFactor::Table { name, args, .. } if args.is_some() => {
                check_table_function(&name.to_string())
            }
            TableFactor::Table { name, .. } => check_relation(&name.to_string()),
            TableFactor::Derived { .. } | TableFactor::UNNEST { .. } => ControlFlow::Continue(()),
            // `TABLE(...)` prints as the call itself, so the name is whatever
            // precedes the parenthesis; a non-call never passes the list.
            TableFactor::TableFunction { expr, .. } => {
                let printed = expr.to_string();
                check_table_function(printed.split('(').next().unwrap_or(&printed))
            }
            TableFactor::Function { name, .. } => check_table_function(&name.to_string()),
            _ => ControlFlow::Break(not_read_only()),
        }
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
        if let Expr::Function(function) = expr {
            let name = unquoted(&function.name.to_string());
            if FILE_FUNCTIONS.contains(&name.as_str()) {
                return ControlFlow::Break(format!(
                    "`{name}` is not available in the music sandbox."
                ));
            }
        }
        // `read_blob`/`read_text` also reach the filesystem when they appear as
        // a bare function call, and `SELECT * FROM read_csv(...)` is caught as
        // a table function above; this covers the scalar spellings.
        if let Expr::Identifier(identifier) = expr
            && FILE_FUNCTIONS.contains(&unquoted(&identifier.value).as_str())
        {
            return ControlFlow::Break(format!(
                "`{}` is not available in the music sandbox.",
                identifier.value
            ));
        }
        ControlFlow::Continue(())
    }
}

/// Whether a statement only reads.
fn is_read_only(statement: &Statement) -> bool {
    matches!(
        statement,
        Statement::Query(_)
            | Statement::ShowTables { .. }
            | Statement::ShowColumns { .. }
            | Statement::ExplainTable { .. }
    )
}

/// The refusal shared by every write-shaped statement.
fn not_read_only() -> String {
    "The music sandbox only runs read-only queries, so this statement was refused.".to_string()
}

/// Checks a relation name, which may not be a path dressed up as a table.
///
/// `DuckDB` lets `FROM 'songs.csv'` read a file, and a bare `songs.parquet` name
/// is a table function; the sandbox has one real table, so anything carrying a
/// path separator or a file extension is refused before it reaches the engine.
fn check_relation(name: &str) -> ControlFlow<String> {
    let trimmed = name.trim().trim_matches(['"', '`', '\'']);
    if trimmed.is_empty() || trimmed.contains(['/', '\\', ':', '@']) || has_file_extension(trimmed)
    {
        ControlFlow::Break(format!("`{name}` is not available in the music sandbox."))
    } else {
        ControlFlow::Continue(())
    }
}

/// Checks a table function against the small list the sandbox may read.
fn check_table_function(name: &str) -> ControlFlow<String> {
    if SAFE_TABLE_FUNCTIONS.contains(&unquoted(name).as_str()) {
        ControlFlow::Continue(())
    } else {
        ControlFlow::Break(format!("`{name}` is not available in the music sandbox."))
    }
}

/// Whether a name looks like `something.csv` rather than a table.
fn has_file_extension(name: &str) -> bool {
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !extension.is_empty()
        && extension.len() <= 8
        && extension
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
        && matches!(
            extension.to_lowercase().as_str(),
            "csv" | "tsv" | "parquet" | "json" | "ndjson" | "jsonl" | "xlsx" | "db" | "duckdb"
        )
}

/// Lower-cases a printed name and strips the quotes the dialect may have added.
fn unquoted(name: &str) -> String {
    name.replace(['"', '`'], "").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_against_the_music_table_pass() {
        let allowed = [
            "SELECT title, artist FROM songs LIMIT 10",
            "select artist, count(*) as tracks from songs group by artist",
            "FROM songs SELECT title, album",
            "SELECT * FROM songs WHERE title ILIKE '%blue%'",
            "WITH recent AS (SELECT * FROM songs) SELECT count(*) FROM recent",
            "SELECT * EXCLUDE (genre) FROM songs",
            "SELECT genre, count(*) FROM songs GROUP BY ALL",
            "SELECT count(*) FILTER (WHERE genre = 'Jazz') FROM songs",
            "SELECT * FROM duckdb_columns()",
            "SELECT * FROM generate_series(1, 3)",
            "EXPLAIN SELECT * FROM songs",
            "EXPLAIN ANALYZE SELECT * FROM songs",
            "DESCRIBE songs",
            "SHOW TABLES",
            "SELECT 1;",
        ];
        for sql in allowed {
            assert!(guard_read_only_sql(sql).is_ok(), "{sql} should be allowed");
        }
    }

    #[test]
    fn only_one_statement_is_run_per_call() {
        for sql in [
            "SELECT 1; SELECT 2",
            "SELECT 1; DROP TABLE songs",
            "SELECT * FROM songs; DELETE FROM songs",
        ] {
            assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
        }
    }

    #[test]
    fn statements_that_change_data_are_refused() {
        for sql in [
            "INSERT INTO songs (title) VALUES ('x')",
            "UPDATE songs SET genre = 'Jazz'",
            "DELETE FROM songs",
            "CREATE TABLE t (x INTEGER)",
            "DROP TABLE songs",
            "ALTER TABLE songs ADD COLUMN x VARCHAR",
            "TRUNCATE songs",
            "ATTACH 'other.duckdb' AS other",
            "COPY songs TO '/tmp/songs.csv'",
            "COPY (SELECT 1) TO '/tmp/x.parquet'",
            "SET threads = 4",
            "CALL pragma_version()",
            "PRAGMA database_list",
            "INSTALL httpfs",
            "LOAD httpfs",
            "DETACH other",
            "PREPARE p AS SELECT 1",
        ] {
            assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
        }
    }

    #[test]
    fn writes_hidden_in_subqueries_are_refused() {
        for sql in [
            "WITH wiped AS (DELETE FROM songs RETURNING title) SELECT * FROM wiped",
            "EXPLAIN ANALYZE DELETE FROM songs",
            "SELECT * FROM songs WHERE EXISTS (INSERT INTO songs (title) VALUES ('x'))",
        ] {
            assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
        }
        assert!(guard_read_only_sql("SELECT (SELECT count(*) FROM songs) AS total").is_ok());
    }

    #[test]
    fn a_file_name_cannot_stand_in_for_a_table() {
        for sql in [
            "SELECT * FROM 'songs.csv'",
            "SELECT * FROM songs.csv",
            "SELECT * FROM \"/tmp/songs.duckdb\"",
            "SELECT * FROM read_csv_auto('songs.csv')",
        ] {
            assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
        }
    }

    #[test]
    fn reading_files_and_writing_them_are_refused() {
        for sql in [
            "SELECT * FROM read_csv('/etc/passwd')",
            "SELECT * FROM read_parquet('songs.parquet')",
            "SELECT * FROM glob('**/*.csv')",
            "SELECT read_blob('/etc/hostname')",
            "SELECT read_text('/etc/hostname') AS host",
            "SELECT * FROM '/tmp/songs.csv'",
        ] {
            assert!(guard_read_only_sql(sql).is_err(), "{sql} should be refused");
        }
    }

    #[test]
    fn empty_and_huge_queries_are_refused() {
        assert!(guard_read_only_sql("").is_err());
        assert!(guard_read_only_sql("   \n\t ").is_err());
        assert!(guard_read_only_sql("-- just a comment").is_err());
        assert!(guard_read_only_sql(&format!("SELECT '{}'", "x".repeat(MAX_SQL_LEN))).is_err());
    }

    #[test]
    fn comments_and_strings_do_not_hide_a_second_statement() {
        assert!(guard_read_only_sql("SELECT ';' AS semicolon").is_ok());
        assert!(guard_read_only_sql("SELECT 'delete from songs' AS note").is_ok());
        assert!(guard_read_only_sql("-- SELECT 1\nSELECT 2").is_ok());
        assert!(guard_read_only_sql("SELECT 'unterminated ; DROP TABLE songs").is_err());
    }

    #[test]
    fn the_guarded_sql_is_what_will_run() {
        let guarded = guard_read_only_sql("select title /* the song */ from songs")
            .expect("comment stripped from the statement");
        assert!(!guarded.contains("the song"), "{guarded}");
        assert!(guarded.to_lowercase().contains("from songs"), "{guarded}");
    }
}
