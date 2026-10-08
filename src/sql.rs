//! A direct SQL workspace backed by the same guarded sandbox as the agent.

use crate::{
    agent::tools::ToolCall,
    auth::{active_user, is_admin, is_guest},
    state::AppState,
    views::layout,
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpRequest, HttpResponse,
    http::header,
    web::{self, Data},
};
use maud::{Markup, html};
use serde::Deserialize;
use serde_json::Value;

const STARTER_QUERY: &str =
    "SELECT title, artist, album, year, genre\nFROM songs\nORDER BY artist, title\nLIMIT 25;";

#[derive(Deserialize)]
pub struct SqlForm {
    query: String,
}

/// Serves the SQL workspace to signed-in users.
pub async fn page(
    state: Data<AppState>,
    identity: Option<Identity>,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    }

    let admin = is_admin(&state, identity.as_ref())?;
    let guest = is_guest(&state, identity.as_ref())?;
    let can_edit_songs = !guest;
    Ok(layout(
        "SQL",
        &sql_workspace(STARTER_QUERY, None),
        true,
        admin,
        can_edit_songs,
    ))
}

/// Executes a query through the agent's guarded, fresh in-memory sandbox.
pub async fn query(
    state: Data<AppState>,
    identity: Option<Identity>,
    request: HttpRequest,
    form: web::Form<SqlForm>,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    }
    let admin = is_admin(&state, identity.as_ref())?;
    let guest = is_guest(&state, identity.as_ref())?;
    let can_edit_songs = !guest;

    let sql = form.query.trim().to_string();
    let output = ToolCall::Query { sql: sql.clone() }
        .execute(&state, guest)
        .await;
    let results = sql_result_markup(&sql, &output.0);

    if request.headers().contains_key("HX-Request") {
        return Ok(HttpResponse::Ok()
            .content_type("text/html; charset=utf-8")
            .body(results.into_string()));
    }

    Ok(layout(
        "SQL",
        &sql_workspace(&sql, Some(results)),
        true,
        admin,
        can_edit_songs,
    ))
}

fn sql_workspace(query: &str, results: Option<Markup>) -> Markup {
    html! {
        section class="chat-page sql-page" aria-label="SQL workspace" {
            nav class="tabs tabs-border workspace-tabs" aria-label="Workspace" {
                a class="tab" href="/" { "Chat" }
                a class="tab tab-active" href="/sql" aria-current="page" { "SQL" }
            }
            div class="sql-space" id="sql-results" aria-label="Query results" aria-live="polite" {
                @if let Some(results) = results {
                    (results)
                } @else {
                    div class="sql-empty" {
                        span class="chat-empty-mark" aria-hidden="true" { "SQL" }
                        h1 { "Query your library directly." }
                        p { "Run read-only SQL against the file-backed cache of ready-track metadata. Start with the songs table below." }
                    }
                }
            }
            form class="chat-composer sql-composer" aria-label="SQL query" hx-post="/sql" hx-target="#sql-results" hx-swap="innerHTML" hx-disable="find fieldset" {
                fieldset {
                    textarea class="textarea" id="sql-input" name="query" aria-label="SQL query" spellcheck="false" autocapitalize="off" autocomplete="off" required { (query) }
                    button class="btn btn-primary" type="submit" {
                        span { "Run" }
                        svg viewBox="0 0 20 20" fill="none" aria-hidden="true" {
                            path d="M3.5 10h12m-5-5 5 5-5 5" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round";
                        }
                    }
                }
                p class="sql-note" {
                    "Read-only sandbox · one statement · songs(title, artist, album, year, genre) · results capped at 200 rows"
                }
            }
        }
    }
}

fn sql_result_markup(sql: &str, result: &Value) -> Markup {
    if let Some(error) = result.get("error").and_then(Value::as_str) {
        return html! {
            section class="sql-output" aria-label="Query error" {
                div class="alert alert-error" role="alert" { (error) }
                details class="sql-query-details" {
                    summary { "Query" }
                    pre class="sql-query" { (sql) }
                }
            }
        };
    }

    let Some(columns) = result.get("columns").and_then(Value::as_array) else {
        return html! {
            section class="sql-output" aria-label="Query error" {
                div class="alert alert-error" role="alert" { "The sandbox returned an unexpected result." }
            }
        };
    };
    let rows = result
        .get("rows")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let row_count = result
        .get("row_count")
        .and_then(Value::as_u64)
        .unwrap_or(rows.len() as u64);
    let truncated = result
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let note = result
        .get("note")
        .and_then(Value::as_str)
        .unwrap_or("Query completed.");

    html! {
        section class="sql-output" aria-label="Query results" {
            div class="sql-result-head" {
                div {
                    p class="sql-result-kicker" { "QUERY COMPLETE" }
                    h1 { "Results" }
                }
                span class="badge badge-outline" { (row_count) " rows" }
            }
            details class="sql-query-details" {
                summary { "Executed SQL" }
                pre class="sql-query" { (sql) }
            }
            @if !columns.is_empty() {
                div class="debug-table-wrap sql-table-wrap" {
                    table class="table table-sm table-zebra sql-table" {
                        thead {
                            tr {
                                @for column in columns {
                                    th { (column.as_str().unwrap_or("column")) }
                                }
                            }
                        }
                        tbody {
                            @for row in rows {
                                tr {
                                    @for index in 0..columns.len() {
                                        td { (row.as_array().and_then(|values| values.get(index)).map_or_else(|| "NULL".to_string(), sql_value)) }
                                    }
                                }
                            }
                            @if rows.is_empty() {
                                tr class="sql-no-rows" {
                                    td colspan=(columns.len()) { "No rows matched this query." }
                                }
                            }
                        }
                    }
                }
            } @else {
                p class="sql-no-rows" { "The query completed without tabular results." }
            }
            p class="sql-result-note" {
                @if truncated {
                    span class="badge badge-warning" { "Truncated" }
                    " "
                }
                (note)
            }
        }
    }
}

fn sql_value(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_string(),
        Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sql_workspace_has_chat_tabs_and_keeps_the_editor_at_the_bottom() {
        let page = sql_workspace("SELECT 1", None).into_string();

        assert!(page.contains("href=\"/\""));
        assert!(page.contains("href=\"/sql\" aria-current=\"page\""));
        assert!(page.contains("hx-post=\"/sql\""));
        assert!(page.contains("hx-target=\"#sql-results\""));
        assert!(page.contains("id=\"sql-results\""));
        assert!(page.contains("id=\"sql-input\""));
        assert!(page.find("id=\"sql-results\"").unwrap() < page.find("id=\"sql-input\"").unwrap());
        assert!(page.contains("Read-only sandbox"));
    }

    #[test]
    fn results_render_rows_and_escape_sql_and_values() {
        let result = json!({
            "columns": ["title"],
            "rows": [["<script>alert(1)</script>"]],
            "row_count": 1,
            "truncated": false,
            "note": "All matching rows are shown."
        });
        let markup = sql_result_markup("SELECT '<script>'", &result).into_string();

        assert!(markup.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(markup.contains("SELECT '"));
        assert!(markup.contains("&lt;script&gt;"));
        assert!(!markup.contains("<script>"));
        assert!(markup.contains("1 rows"));
    }

    #[test]
    fn errors_from_the_shared_sandbox_are_rendered_as_alerts() {
        let markup = sql_result_markup(
            "DELETE FROM songs",
            &json!({ "error": "The music sandbox only runs read-only queries." }),
        )
        .into_string();

        assert!(markup.contains("role=\"alert\""));
        assert!(markup.contains("only runs read-only queries"));
        assert!(markup.contains("DELETE FROM songs"));
    }
}
