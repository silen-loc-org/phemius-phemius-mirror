use crate::state::AppState;
use actix_web::{
    HttpResponse,
    http::header,
    web::{self, Data},
};
use std::sync::OnceLock;

static APP_CSS: OnceLock<Vec<u8>> = OnceLock::new();

fn app_css() -> &'static [u8] {
    APP_CSS.get_or_init(|| {
        [
            include_bytes!("../static/assets/styles/site-base.css").as_slice(),
            include_bytes!("../static/assets/styles/songs.css").as_slice(),
            include_bytes!("../static/assets/styles/library.css").as_slice(),
            include_bytes!("../static/assets/styles/auth.css").as_slice(),
            include_bytes!("../static/assets/styles/chat-shell.css").as_slice(),
            include_bytes!("../static/assets/styles/sql.css").as_slice(),
            include_bytes!("../static/assets/styles/chat-messages.css").as_slice(),
            include_bytes!("../static/assets/styles/shared-content.css").as_slice(),
            include_bytes!("../static/assets/styles/guest-admin.css").as_slice(),
            include_bytes!("../static/assets/styles/utilities.css").as_slice(),
            include_bytes!("../static/assets/styles/responsive.css").as_slice(),
        ]
        .concat()
    })
}

/// Serves the compiled-in static assets.
///
/// Assets are embedded in the binary at build time, so there is no disk lookup
/// and no directory traversal surface; an unknown name is a 404.
pub async fn static_asset(state: Data<AppState>, path: web::Path<String>) -> HttpResponse {
    let (content_type, contents): (&str, &'static [u8]) = match path.as_str() {
        "daisyui.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../static/assets/daisyui.css"),
        ),
        "app.css" => ("text/css; charset=utf-8", app_css()),
        "h.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/assets/h.js"),
        ),
        "hx-sse.js" => (
            "text/javascript; charset=utf-8",
            // Vendored from htmx.org 4.0.0's hx-sse extension.
            include_bytes!("../static/assets/hx-sse.js"),
        ),
        "youtube.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/assets/youtube.js"),
        ),
        "diagram.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/assets/diagram.js"),
        ),
        "theme.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/assets/theme.js"),
        ),
        "guest-invite.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../static/assets/guest-invite.js"),
        ),
        "music-spell.svg" => (
            "image/svg+xml",
            include_bytes!("../static/assets/music-spell.svg"),
        ),
        _ => return HttpResponse::NotFound().finish(),
    };
    HttpResponse::Ok()
        .insert_header((header::CACHE_CONTROL, state.config.cache_control.as_str()))
        .content_type(content_type)
        .body(contents)
}
