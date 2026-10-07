use crate::config::APP_VERSION;
use actix_web::HttpResponse;
use maud::{DOCTYPE, Markup, html};

/// Wraps page content in the site shell as an HTML response.
#[allow(clippy::needless_pass_by_value)]
pub fn layout(title: &str, body: Markup, logged_in: bool) -> HttpResponse {
    HttpResponse::Ok()
        .content_type("text/html; charset=utf-8")
        .body(layout_markup(title, &body, logged_in).into_string())
}

/// The site shell: document head, asset links, header navigation, and page slot.
///
/// Asset URLs carry the app version so a new release busts browser caches.
#[allow(clippy::needless_pass_by_value)]
pub fn layout_markup(title: &str, body: &Markup, logged_in: bool) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" data-theme="scholastic" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                link rel="icon" type="image/svg+xml" href=(format!("/assets/music-spell.svg?v={APP_VERSION}"));
                title { (title) " · Phemius" }
                link rel="preconnect" href="https://fonts.googleapis.com";
                link rel="preconnect" href="https://fonts.gstatic.com" crossorigin="anonymous";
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
                                    li { a href="/library" { "Library" } }
                                    li { a href="/docs" { "Docs" } }
                                    li { a class="nav-add" href="/songs/new" { "+ Add music" } }
                                    li { a href="/debug" { "Debug" } }
                                    li {
                                        form class="account" method="post" action="/auth/logout" {
                                            button class="btn btn-ghost btn-sm" type="submit" { "Log out" }
                                        }
                                    }
                                } @else {
                                    li { a href="/auth/login" { "Log in" } }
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
