use anyhow::{Result, anyhow, bail};
use sqlparser::{
    ast::{Expr, Query, SetExpr, Statement, TableFactor, Visit, Visitor},
    parser::Parser,
};
use std::{collections::HashSet, ops::ControlFlow};

use super::MusicDialect;

/// Longest query the agent may send, in bytes.
pub const MAX_SQL_LEN: usize = 8_000;

/// Table functions the sandbox may read: `DuckDB`'s own catalogue plus the
/// generators that need no files. Anything else, such as `read_csv` or
/// `glob`, is refused while parsing.
const SAFE_TABLE_FUNCTIONS: &[&str] = &["generate_series", "range", "unnest"];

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
    let mut cte_names = CteNames::default();
    let _ = statement.visit(&mut cte_names);
    if let ControlFlow::Break(reason) = statement.visit(&mut ReadOnlyGuard {
        cte_names: &cte_names.0,
    }) {
        bail!("{reason}");
    }
    Ok(statement.to_string())
}

/// Walks a parsed statement and reports the first thing it must not do.
///
/// The walk covers the whole tree, so a write hidden in a CTE or a subquery
/// is caught just like a top-level one.
#[derive(Default)]
struct CteNames(HashSet<String>);

impl Visitor for CteNames {
    type Break = String;

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Self::Break> {
        if let Some(with) = &query.with {
            self.0.extend(
                with.cte_tables
                    .iter()
                    .map(|cte| unquoted(&cte.alias.name.value)),
            );
        }
        ControlFlow::Continue(())
    }
}

struct ReadOnlyGuard<'a> {
    cte_names: &'a HashSet<String>,
}

impl Visitor for ReadOnlyGuard<'_> {
    type Break = String;

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<Self::Break> {
        match statement {
            // Reading the catalogue is read-only too, so `SHOW` and `DESCRIBE`
            // are welcome alongside queries.
            Statement::Query(_) => ControlFlow::Continue(()),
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
            TableFactor::Table { name, .. } => check_relation(&name.to_string(), self.cte_names),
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
fn check_relation(name: &str, cte_names: &HashSet<String>) -> ControlFlow<String> {
    let trimmed = name.trim().trim_matches(['"', '`', '\'']);
    let relation = unquoted(trimmed);
    if trimmed.is_empty()
        || trimmed.contains(['/', '\\', ':', '@'])
        || has_file_extension(trimmed)
        || (!matches!(relation.as_str(), "songs") && !cte_names.contains(&relation))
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
