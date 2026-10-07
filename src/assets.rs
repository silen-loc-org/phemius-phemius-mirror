use crate::state::AppState;
use actix_web::{
    HttpResponse,
    http::header,
    web::{self, Data},
};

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
        "app.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../static/assets/app.css"),
        ),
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
