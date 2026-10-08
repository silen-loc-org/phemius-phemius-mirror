use crate::config::APP_VERSION;
use actix_web::HttpResponse;
use maud::{DOCTYPE, Markup, html};

/// Wraps page content in the site shell as an HTML response.
pub fn layout(
    title: &str,
    body: &Markup,
    logged_in: bool,
    is_admin: bool,
    can_edit_songs: bool,
) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(layout_markup(title, body, logged_in, is_admin, can_edit_songs).into_string())
}

/// The site shell: document head, asset links, header navigation, and page slot.
///
/// Asset URLs carry the app version so a new release busts browser caches.
pub fn layout_markup(
    title: &str,
    body: &Markup,
    logged_in: bool,
    is_admin: bool,
    can_edit_songs: bool,
) -> Markup {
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
                                    li {
                                        details class="dropdown nav-dropdown" {
                                            summary class="nav-group-label" { "Library" }
                                            ul class="menu menu-sm dropdown-content bg-base-100 rounded-box z-20 mt-3 w-48 p-2 shadow" {
                                                li { a href="/library" { "Your library" } }
                                                @if can_edit_songs {
                                                    li { a class="nav-add" href="/songs/new" { "+ Add music" } }
                                                }
                                            }
                                        }
                                    }
                                    li {
                                        details class="dropdown nav-dropdown" {
                                            summary class="nav-group-label" { "Docs" }
                                            ul class="menu menu-sm dropdown-content bg-base-100 rounded-box z-20 mt-3 w-48 p-2 shadow" {
                                                @if logged_in {
                                                    li { a href="/docs" { "Agent SQL" } }
                                                    li { a href="/docs?tab=about" { "About" } }
                                                }
                                                li { a href="/api-docs" { "API reference" } }
                                            }
                                        }
                                    }
                                    @if is_admin {
                                        li {
                                            details class="dropdown nav-dropdown" {
                                                summary class="nav-group-label" { "Admin" }
                                                ul class="menu menu-sm dropdown-content bg-base-100 rounded-box z-20 mt-3 w-52 p-2 shadow" {
                                                    li { a href="/debug" { "Debug" } }
                                                    li { a href="/admin/api-keys" { "API keys" } }
                                                    li { a href="/admin/profanity" { "Profanity filter" } }
                                                }
                                            }
                                        }
                                    }
                                    li {
                                        form class="account" method="post" action="/auth/logout" {
                                            button class="btn btn-ghost btn-sm" type="submit" { "Log out" }
                                        }
                                    }
                                } @else {
                                    li {
                                        details class="dropdown nav-dropdown" {
                                            summary class="nav-group-label" { "Docs" }
                                            ul class="menu menu-sm dropdown-content bg-base-100 rounded-box z-20 mt-3 w-48 p-2 shadow" {
                                                li { a href="/api-docs" { "API reference" } }
                                            }
                                        }
                                    }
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
                                        span class="theme-toggle-label" { "Dark" }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_navigation_is_admin_only() {
        let body = html! { p { "Page" } };

        let member_page = layout_markup("Page", &body, true, false, true).into_string();
        let admin_page = layout_markup("Page", &body, true, true, true).into_string();

        assert!(!member_page.contains("href=\"/debug\""));
        assert!(!member_page.contains("href=\"/admin/api-keys\""));
        assert!(!member_page.contains("Profanity filter"));
        assert!(!member_page.contains("summary class=\"nav-group-label\">Admin"));
        assert!(admin_page.contains("href=\"/debug\""));
        assert!(admin_page.contains("href=\"/admin/api-keys\""));
        assert!(admin_page.contains("href=\"/admin/profanity\""));
        assert!(admin_page.contains("summary class=\"nav-group-label\">Admin"));
    }

    #[test]
    fn navigation_groups_library_and_documentation_links() {
        let body = html! { p { "Page" } };
        let member_page = layout_markup("Page", &body, true, false, true).into_string();

        assert!(member_page.contains("href=\"/\">Chat"));
        assert!(member_page.contains("summary class=\"nav-group-label\">Library"));
        assert!(member_page.contains("href=\"/library\">Your library"));
        assert!(member_page.contains("href=\"/songs/new\">+ Add music"));
        assert!(member_page.contains("summary class=\"nav-group-label\">Docs"));
        assert!(member_page.contains("href=\"/docs\">Agent SQL"));
        assert!(member_page.contains("href=\"/api-docs\">API reference"));
    }

    #[test]
    fn add_music_navigation_is_hidden_for_guests() {
        let body = html! { p { "Page" } };
        let guest_page = layout_markup("Page", &body, true, false, false).into_string();

        assert!(!guest_page.contains("href=\"/songs/new\""));
    }

    #[test]
    fn public_navigation_keeps_api_docs_available_without_an_account() {
        let body = html! { p { "Page" } };
        let public_page = layout_markup("Page", &body, false, false, false).into_string();

        assert!(public_page.contains("summary class=\"nav-group-label\">Docs"));
        assert!(public_page.contains("href=\"/api-docs\">API reference"));
        assert!(!public_page.contains("href=\"/docs\""));
        assert!(!public_page.contains("summary class=\"nav-group-label\">Admin"));
    }

    #[test]
    fn theme_toggle_is_available_to_all_visitors() {
        let body = html! { p { "Page" } };
        let guest_page = layout_markup("Page", &body, false, false, false).into_string();

        assert!(guest_page.contains("data-theme=\"eink-light\""));
        assert!(guest_page.contains("/assets/theme.js?"));
        assert!(guest_page.contains("data-theme-toggle"));
        assert!(guest_page.contains("data-theme-icon=\"sun\""));
        assert!(guest_page.contains("data-theme-icon=\"moon\""));
        assert!(guest_page.contains("Switch to dark mode"));
    }
}
