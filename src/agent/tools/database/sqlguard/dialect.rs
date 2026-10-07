use sqlparser::dialect::Dialect;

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
