use crate::{
    auth::{active_user, is_guest},
    state::{AppState, database},
};
use actix_identity::Identity;
use actix_web::{
    Error, HttpRequest, HttpResponse,
    http::header,
    web::{self, Data},
};

pub async fn play_song(
    path: web::Path<String>,
    state: Data<AppState>,
    identity: Option<Identity>,
    req: HttpRequest,
) -> Result<HttpResponse, Error> {
    if active_user(&state, identity.as_ref())?.is_none() {
        return Ok(HttpResponse::Unauthorized().finish());
    }
    let guest = is_guest(&state, identity.as_ref())?;
    let audio = {
        let db = database(&state).map_err(actix_web::error::ErrorInternalServerError)?;
        db.query_row(
            "SELECT audio FROM songs WHERE id = ? AND status = 'ready'
             AND (? = FALSE OR profanity IS NOT TRUE)",
            duckdb::params![path.as_str(), guest],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .ok()
    };
    match audio {
        Some(bytes) => {
            if let Some(range) = req
                .headers()
                .get(header::RANGE)
                .and_then(|value| value.to_str().ok())
            {
                if let Some((start, end)) = parse_byte_range(range, bytes.len()) {
                    let partial = bytes[start..=end].to_vec();
                    return Ok(HttpResponse::PartialContent()
                        .insert_header((header::CONTENT_TYPE, "audio/flac"))
                        .insert_header((header::ACCEPT_RANGES, "bytes"))
                        .insert_header((
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{}", bytes.len()),
                        ))
                        .insert_header((header::CONTENT_LENGTH, partial.len()))
                        .body(partial));
                }
                return Ok(HttpResponse::RangeNotSatisfiable()
                    .insert_header((header::CONTENT_RANGE, format!("bytes */{}", bytes.len())))
                    .finish());
            }
            Ok(HttpResponse::Ok()
                .insert_header((header::CONTENT_TYPE, "audio/flac"))
                .insert_header((header::ACCEPT_RANGES, "bytes"))
                .body(bytes))
        }
        None => Ok(HttpResponse::NotFound().finish()),
    }
}

/// Parses a single-range `Range` header into inclusive byte offsets.
///
/// Only `bytes=` ranges are supported; anything else (including multi-range
/// requests) yields `None` so the caller can answer 416.
fn parse_byte_range(range: &str, length: usize) -> Option<(usize, usize)> {
    let range = range.strip_prefix("bytes=")?;
    if range.contains(',') || length == 0 {
        return None;
    }
    let (start, end) = range.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<usize>().ok()?.min(length);
        if suffix == 0 {
            return None;
        }
        return Some((length - suffix, length - 1));
    }
    let start = start.parse::<usize>().ok()?;
    let end = if end.is_empty() {
        length - 1
    } else {
        end.parse::<usize>().ok()?.min(length - 1)
    };
    (start < length && end >= start).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]

    fn ranges_support_both_explicit_and_suffix_forms() {
        assert_eq!(parse_byte_range("bytes=2-5", 10), Some((2, 5)));

        assert_eq!(parse_byte_range("bytes=7-", 10), Some((7, 9)));

        assert_eq!(parse_byte_range("bytes=-3", 10), Some((7, 9)));

        assert_eq!(parse_byte_range("bytes=12-", 10), None);
    }

    #[test]

    fn malformed_or_multi_ranges_are_rejected() {
        assert_eq!(parse_byte_range("items=0-1", 10), None);

        assert_eq!(parse_byte_range("bytes=0-1,4-5", 10), None);

        assert_eq!(parse_byte_range("bytes=5-2", 10), None);

        assert_eq!(parse_byte_range("bytes=-0", 10), None);

        assert_eq!(parse_byte_range("bytes=0-9", 0), None);
    }
}
