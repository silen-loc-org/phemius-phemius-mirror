//! Standalone documentation pages, separate from the chat and debug workspaces.

use crate::{
    auth::{active_user, is_admin, is_guest},
    views::layout,
};
use actix_identity::Identity;
use actix_web::{Error, HttpResponse, http::header, web, web::Data};
use maud::{Markup, PreEscaped, html};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct DocsQuery {
    tab: Option<String>,
}

/// Serves the documentation workspace to signed-in users.
pub async fn page(
    identity: Option<Identity>,
    query: web::Query<DocsQuery>,
    state: Data<crate::state::AppState>,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::SeeOther()
            .insert_header((header::LOCATION, "/auth/login"))
            .finish());
    }
    let admin = is_admin(&state, identity.as_ref())?;
    let can_edit_songs = !is_guest(&state, identity.as_ref())?;

    let about_tab = query.tab.as_deref() == Some("about");
    let title = if about_tab {
        "About Phemius"
    } else {
        "Agent SQL documentation"
    };
    Ok(layout(
        title,
        &documentation_page(about_tab),
        true,
        admin,
        can_edit_songs,
    ))
}

/// Serves the Song API reference as its own public documentation page.
pub async fn api_page(
    identity: Option<Identity>,
    state: Data<crate::state::AppState>,
) -> Result<HttpResponse, Error> {
    let logged_in = active_user(&state, identity.as_ref())?.is_some();
    let admin = is_admin(&state, identity.as_ref())?;
    let can_edit_songs = !is_guest(&state, identity.as_ref())?;
    let documentation = render_markdown(include_str!("../docs/song-api.md"));
    let body = html! {
        section class="docs-page" aria-label="Song API documentation" {
            div class="page-head" {
                div class="page-title" {
                    p class="eyebrow" { "PHEMIUS API REFERENCE" }
                    h1 { "Song metadata API" }
                }
            }
            div class="agent-docs" {
                section class="card card-border agent-doc-card" {
                    div class="card-body agent-doc-content" { (documentation) }
                }
            }
        }
    };
    Ok(layout("Song API", &body, logged_in, admin, can_edit_songs))
}

fn documentation_page(about_tab: bool) -> Markup {
    let (title, source) = if about_tab {
        ("About Phemius", include_str!("../docs/about.md"))
    } else {
        (
            "Agent SQL documentation",
            include_str!("../docs/agent-sql.md"),
        )
    };
    let documentation = render_markdown(source);

    html! {
        section class="docs-page" aria-label="Documentation" {
            div class="page-head" {
                div class="page-title" {
                    p class="eyebrow" { "PHEMIUS GUIDE" }
                    h1 { (title) }
                }
            }
            nav class="tabs tabs-border debug-tabs" role="tablist" aria-label="Documentation tabs" {
                a role="tab" aria-selected=(!about_tab) class=(if about_tab { "tab" } else { "tab tab-active" }) href="/docs" { "Agent SQL" }
                a role="tab" aria-selected=(about_tab) class=(if about_tab { "tab tab-active" } else { "tab" }) href="/docs?tab=about" { "About" }
            }
            div class="agent-docs" {
                section class="card card-border agent-doc-card" {
                    div class="card-body agent-doc-content" {
                        (documentation)
                    }
                }
            }
        }
    }
}

/// Renders Markdown normally, replacing Mermaid fences with native SVG output.
fn render_markdown(source: &str) -> Markup {
    const MERMAID_OPEN: &str = "```mermaid\n";

    let mut html = String::new();
    let mut remaining = source;

    while let Some((markdown, after_open)) = remaining.split_once(MERMAID_OPEN) {
        html.push_str(&markdown::to_html(markdown));

        let Some((diagram, after_close)) = after_open.split_once("\n```") else {
            html.push_str(&markdown::to_html(&format!("{MERMAID_OPEN}{after_open}")));
            return PreEscaped(html);
        };

        match mermaid_rs_renderer::render(diagram) {
            Ok(svg) => {
                html.push_str("<figure class=\"mermaid-diagram\">\n");
                html.push_str(&svg);
                html.push_str("\n</figure>\n");
            }
            Err(error) => {
                log::warn!("could not render Mermaid diagram in docs: {error}");
                html.push_str(&markdown::to_html(&format!("{MERMAID_OPEN}{diagram}\n```")));
            }
        }

        remaining = after_close.strip_prefix('\n').unwrap_or(after_close);
    }

    html.push_str(&markdown::to_html(remaining));
    PreEscaped(html)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documentation_sections_have_independent_tabs() {
        let sql_page = documentation_page(false).into_string();
        let about_page = documentation_page(true).into_string();

        assert!(sql_page.contains("href=\"/docs?tab=about\""));
        assert!(sql_page.contains("Agent SQL: how it works"));
        assert!(sql_page.contains("class=\"mermaid-diagram\""));
        assert!(sql_page.contains("<svg"));
        assert!(!sql_page.contains("language-mermaid"));
        assert!(about_page.contains("href=\"/docs\""));
        assert!(about_page.contains("About Phemius"));
        assert!(!sql_page.contains("A conversation with your music."));
        assert!(
            render_markdown(include_str!("../docs/song-api.md"))
                .into_string()
                .contains("/api/v1/songs")
        );
    }
}
