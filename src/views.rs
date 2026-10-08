use crate::config::APP_VERSION;
use actix_web::HttpResponse;
use maud::{DOCTYPE, Markup, html};

/// Wraps page content in the site shell as an HTML response.
pub fn layout(title: &str, body: &Markup, logged_in: bool, is_admin: bool) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(layout_markup(title, body, logged_in, is_admin).into_string())
}

/// The site shell: document head, asset links, header navigation, and page slot.
///
/// Asset URLs carry the app version so a new release busts browser caches.
pub fn layout_markup(title: &str, body: &Markup, logged_in: bool, is_admin: bool) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" data-theme="eink-light" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                link rel="icon" type="image/svg+xml" href=(format!("/assets/music-spell.svg?v={APP_VERSION}"));
                title { (title) " · Phemius" }
                link rel="preconnect" href="https://fonts.googleapis.com";
                link rel="preconnect" href="https://fonts.gstatic.com" crossorigin="anonymous";
                script src=(format!("/assets/theme.js?v={APP_VERSION}")) {};
                link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=DM+Sans:wght@400;500;600;700&family=IBM+Plex+Mono:wght@400;500;600&family=Literata:opsz,wght@7..72,400;7..72,500;7..72,600;7..72,700&display=swap";
                link rel="stylesheet" href=(format!("/assets/daisyui.css?v={APP_VERSION}"));
                link rel="stylesheet" href=(format!("/assets/app.css?v={APP_VERSION}"));
                script src=(format!("/assets/h.js?v={APP_VERSION}")) defer {};
                script src=(format!("/assets/hx-sse.js?v={APP_VERSION}")) defer {};
                script src=(format!("/assets/youtube.js?v={APP_VERSION}")) defer {};
                script src=(format!("/assets/diagram.js?v={APP_VERSION}")) defer {};
            }
            body {
                header class="site-header" {
                    div class="navbar header-inner" {
                        a class="brand" href="/" aria-label="Phemius home" {
                            img class="brand-mark" src=(format!("/assets/music-spell.svg?v={APP_VERSION}")) alt="" aria-hidden="true";
                            span { "Phemius" }
                        }
                        nav class="primary-nav" aria-label="Primary" {
                            ul class="menu menu-horizontal primary-nav-links" {
                                @if logged_in {
                                    li { a href="/" { "Chat" } }
                                    li { a href="/library" { "Library" } }
                                    li { a href="/docs" { "Docs" } }
                                    @if is_admin {
                                        li { a href="/admin" { "Admin" } }
                                    }
                                    li {
                                        form class="account" method="post" action="/auth/logout" {
                                            button class="btn btn-ghost btn-sm" type="submit" { "Log out" }
                                        }
                                    }
                                } @else {
                                    li { a href="/docs" { "Docs" } }
                                    li { a href="/api-docs" { "API reference" } }
                                    li { a href="/auth/login" { "Log in" } }
                                }
                                li {
                                    button class="btn btn-ghost btn-sm theme-toggle" type="button" data-theme-toggle aria-label="Switch to dark mode" title="Switch to dark mode" aria-pressed="false" {
                                        svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="theme-toggle-icon" data-theme-icon="sun" hidden aria-hidden="true" {
                                            path stroke-linecap="round" stroke-linejoin="round" d="M12 3v2.25m6.364.386-1.591 1.591M21 12h-2.25m-.386 6.364-1.591-1.591M12 18.75V21m-4.773-4.227-1.591 1.591M5.25 12H3m4.227-4.773L5.636 5.636M15.75 12a3.75 3.75 0 1 1-7.5 0 3.75 3.75 0 0 1 7.5 0Z";
                                        }
                                        svg xmlns="http://www.w3.org/2000/svg" fill="none" viewBox="0 0 24 24" stroke-width="1.5" stroke="currentColor" class="theme-toggle-icon" data-theme-icon="moon" aria-hidden="true" {
                                            path stroke-linecap="round" stroke-linejoin="round" d="M21.752 15.002A9.718 9.718 0 0 1 18 15.75c-5.385 0-9.75-4.365-9.75-9.75 0-1.33.266-2.598.748-3.752A9.753 9.753 0 0 0 3 10.5c0 5.385 4.365 9.75 9.75 9.75a9.753 9.753 0 0 0 8.999-5.248Z";
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                main class="page-shell" { (body) }
            }
        }
    }
}

/// HTMX tab navigation shared by the pages in the library workspace.
pub fn library_tabs(active: &str, can_edit_songs: bool) -> Markup {
    html! {
        nav class="tabs tabs-box section-tabs" role="tablist" aria-label="Library sections" {
            a role="tab" aria-selected=(active == "songs") class=(if active == "songs" { "tab tab-active" } else { "tab" }) href="/library" hx-get="/library" hx-target="#library-workspace" hx-swap="outerHTML" hx-push-url="true" { "Your library" }
            @if can_edit_songs {
                a role="tab" aria-selected=(active == "add-song") class=(if active == "add-song" { "tab tab-active" } else { "tab" }) href="/songs/new" hx-get="/songs/new" hx-target="#library-workspace" hx-swap="outerHTML" hx-push-url="true" { "Add music" }
                a role="tab" aria-selected=(active == "import") class=(if active == "import" { "tab tab-active" } else { "tab" }) href="/library?tab=import" hx-get="/library?tab=import" hx-target="#library-workspace" hx-swap="outerHTML" hx-push-url="true" { "Import CSV" }
            }
        }
    }
}

/// The replaceable library workspace, including its tabs and selected page.
pub fn library_workspace(active: &str, content: &Markup, can_edit_songs: bool) -> Markup {
    html! {
        div id="library-workspace" {
            (library_tabs(active, can_edit_songs))
            div class="section-tab-panel" { (content) }
        }
    }
}

/// HTMX tab navigation shared by the administrator workspace.
pub fn admin_workspace(active: &str, content: &Markup) -> Markup {
    html! {
        div id="admin-workspace" {
            nav class="tabs tabs-box section-tabs" role="tablist" aria-label="Admin sections" {
                a role="tab" aria-selected=(active == "debug") class=(if active == "debug" { "tab tab-active" } else { "tab" }) href="/admin" hx-get="/admin" hx-target="#admin-workspace" hx-swap="outerHTML" hx-push-url="true" { "Debug" }
                a role="tab" aria-selected=(active == "api-keys") class=(if active == "api-keys" { "tab tab-active" } else { "tab" }) href="/admin/api-keys" hx-get="/admin/api-keys" hx-target="#admin-workspace" hx-swap="outerHTML" hx-push-url="true" { "API keys" }
                a role="tab" aria-selected=(active == "profanity") class=(if active == "profanity" { "tab tab-active" } else { "tab" }) href="/admin/profanity" hx-get="/admin/profanity" hx-target="#admin-workspace" hx-swap="outerHTML" hx-push-url="true" { "Profanity filter" }
            }
            div class="section-tab-panel" { (content) }
        }
    }
}

/// HTMX tab navigation shared by the documentation workspace.
pub fn docs_workspace(active: &str, content: &Markup) -> Markup {
    html! {
        div id="docs-workspace" {
            nav class="tabs tabs-box section-tabs" role="tablist" aria-label="Documentation sections" {
                a role="tab" aria-selected=(active == "agent-sql") class=(if active == "agent-sql" { "tab tab-active" } else { "tab" }) href="/docs" hx-get="/docs" hx-target="#docs-workspace" hx-swap="outerHTML" hx-push-url="true" { "Agent SQL" }
                a role="tab" aria-selected=(active == "about") class=(if active == "about" { "tab tab-active" } else { "tab" }) href="/docs?tab=about" hx-get="/docs?tab=about" hx-target="#docs-workspace" hx-swap="outerHTML" hx-push-url="true" { "About" }
                a role="tab" aria-selected=(active == "api") class=(if active == "api" { "tab tab-active" } else { "tab" }) href="/api-docs" hx-get="/api-docs" hx-target="#docs-workspace" hx-swap="outerHTML" hx-push-url="true" { "API reference" }
            }
            div class="section-tab-panel" { (content) }
        }
    }
}

/// Returns whether the current request is an HTMX request.
pub fn is_htmx(req: &actix_web::HttpRequest) -> bool {
    req.headers().contains_key("HX-Request")
}

/// Returns a markup fragment without the shared document shell.
pub fn fragment(title: &str, markup: &Markup) -> HttpResponse {
    let response = html! {
        title { (title) " · Phemius" }
        (markup)
    };
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(response.into_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_navigation_is_admin_only() {
        let body = html! { p { "Page" } };

        let member_page = layout_markup("Page", &body, true, false).into_string();
        let admin_page = layout_markup("Page", &body, true, true).into_string();

        assert!(!member_page.contains("href=\"/admin\""));
        assert!(!member_page.contains("href=\"/admin/api-keys\""));
        assert!(!member_page.contains("Profanity filter"));
        assert!(admin_page.contains("href=\"/admin\">Admin"));
        assert!(!admin_page.contains("dropdown"));
    }

    #[test]
    fn primary_navigation_links_to_pages_without_dropdowns() {
        let body = html! { p { "Page" } };
        let member_page = layout_markup("Page", &body, true, false).into_string();

        assert!(member_page.contains("href=\"/\">Chat"));
        assert!(member_page.contains("href=\"/library\">Library"));
        assert!(member_page.contains("href=\"/docs\">Docs"));
        assert!(!member_page.contains("/songs/new"));
        assert!(!member_page.contains("/docs?tab=about"));
        assert!(!member_page.contains("dropdown"));
    }

    #[test]
    fn section_navigation_uses_htmx_tabs() {
        let content = html! { p { "Panel" } };
        let library = library_workspace("songs", &content, true).into_string();
        let admin = admin_workspace("debug", &content).into_string();
        let docs = docs_workspace("agent-sql", &content).into_string();
        let public_docs = docs_workspace("api", &content).into_string();

        assert!(library.contains("hx-get=\"/songs/new\""));
        assert!(library.contains("hx-target=\"#library-workspace\""));
        assert!(admin.contains("hx-get=\"/admin/api-keys\""));
        assert!(admin.contains("hx-get=\"/admin/profanity\""));
        assert!(docs.contains("hx-get=\"/docs?tab=about\""));
        assert!(docs.contains("hx-get=\"/api-docs\""));
        assert!(public_docs.contains("/docs?tab=about"));
        assert!(public_docs.contains(">Agent SQL</a>"));
        assert!(public_docs.contains("/api-docs"));
        assert!(!library.contains("dropdown"));
        assert!(!admin.contains("dropdown"));
        assert!(!docs.contains("dropdown"));
    }

    #[test]
    fn add_music_tab_is_hidden_for_guests() {
        let guest_tabs = library_tabs("songs", false).into_string();

        assert!(!guest_tabs.contains("/songs/new"));
    }

    #[test]
    fn public_navigation_exposes_docs_without_an_account() {
        let body = html! { p { "Page" } };
        let public_page = layout_markup("Page", &body, false, false).into_string();

        assert!(public_page.contains("href=\"/docs\">Docs"));
        assert!(public_page.contains("href=\"/api-docs\">API reference"));
        assert!(!public_page.contains("dropdown"));
    }

    #[test]
    fn theme_toggle_is_available_to_all_visitors() {
        let body = html! { p { "Page" } };
        let guest_page = layout_markup("Page", &body, false, false).into_string();

        assert!(guest_page.contains("data-theme=\"eink-light\""));
        assert!(guest_page.contains("/assets/theme.js?"));
        assert!(guest_page.contains("data-theme-toggle"));
        assert!(guest_page.contains("data-theme-icon=\"sun\""));
        assert!(guest_page.contains("data-theme-icon=\"moon\""));
        assert!(guest_page.contains("Switch to dark mode"));
        assert!(!guest_page.contains("theme-toggle-label"));
    }
}
