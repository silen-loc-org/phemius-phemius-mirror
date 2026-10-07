use anyhow::Result;
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};

/// A `YouTube` HTTP client kept separate from the authenticated inference client.
pub struct YouTubeClient {
    http: Client,
}

impl YouTubeClient {
    pub fn new() -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: Client::builder()
                .user_agent(concat!("Phemius/", env!("CARGO_PKG_VERSION")))
                .timeout(std::time::Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }

    /// Fetches public video metadata through `YouTube`'s oEmbed endpoint.
    pub async fn fetch_metadata(&self, video_id: &str) -> Result<Option<SongMetadata>> {
        let canonical_url = format!("https://www.youtube.com/watch?v={video_id}");
        let response = self
            .http
            .get("https://www.youtube.com/oembed")
            .query(&[("url", canonical_url.as_str()), ("format", "json")])
            .send()
            .await?;

        if matches!(
            response.status(),
            StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
        ) {
            return Ok(None);
        }
        let oembed = response
            .error_for_status()?
            .json::<OEmbedResponse>()
            .await?;
        Ok(song_metadata(&oembed))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum YouTubeLinkError {
    Invalid,
    PlaylistOnly,
}

/// Extracts a video ID from supported `YouTube` video URL forms.
///
/// A playlist parameter is deliberately ignored when a video ID is present;
/// playlist-only links receive a distinct error for the UI to explain.
pub fn video_id(input: &str) -> Result<String, YouTubeLinkError> {
    let url = Url::parse(input.trim()).map_err(|_| YouTubeLinkError::Invalid)?;
    if !matches!(url.scheme(), "https" | "http")
        || url.username() != ""
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(YouTubeLinkError::Invalid);
    }

    let host = url.host_str().ok_or(YouTubeLinkError::Invalid)?;
    let (candidate, has_playlist) = match host {
        "youtu.be" => (
            url.path_segments()
                .and_then(|mut segments| segments.next())
                .map(str::to_string),
            url.query_pairs().any(|(key, _)| key == "list"),
        ),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" => {
            let has_playlist = url.query_pairs().any(|(key, _)| key == "list");
            let candidate = if url.path() == "/watch" {
                url.query_pairs()
                    .find(|(key, _)| key == "v")
                    .map(|(_, value)| value.into_owned())
            } else {
                let mut segments = url.path_segments().ok_or(YouTubeLinkError::Invalid)?;
                match (segments.next(), segments.next()) {
                    (Some("shorts" | "embed" | "live"), Some(id)) => Some(id.to_string()),
                    _ => None,
                }
            };
            (candidate, has_playlist || url.path() == "/playlist")
        }
        _ => return Err(YouTubeLinkError::Invalid),
    };

    let Some(candidate) = candidate else {
        return Err(if has_playlist {
            YouTubeLinkError::PlaylistOnly
        } else {
            YouTubeLinkError::Invalid
        });
    };
    if candidate.len() != 11
        || !candidate
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Err(YouTubeLinkError::Invalid);
    }
    Ok(candidate)
}

#[derive(Debug, Deserialize)]
struct OEmbedResponse {
    #[serde(rename = "type")]
    kind: String,
    title: String,
    #[serde(default, rename = "author_name")]
    author: String,
}

/// Metadata returned to the add-song form. oEmbed only supplies a video title
/// and its `YouTube` channel; the remaining catalog fields are intentionally blank.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct SongMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: String,
    pub genre: String,
}

fn song_metadata(oembed: &OEmbedResponse) -> Option<SongMetadata> {
    if oembed.kind != "video" || oembed.title.trim().is_empty() {
        return None;
    }

    let title = oembed.title.trim();
    let artist = oembed.author.trim();
    let (title, artist) = split_artist_track(title, artist)
        .unwrap_or_else(|| (title.to_string(), artist.to_string()));
    Some(SongMetadata {
        title,
        artist,
        album: String::new(),
        year: String::new(),
        genre: String::new(),
    })
}

/// Splits a conventional "Artist - Track" title only when its artist matches
/// the channel `YouTube` reports, avoiding guesses from unrelated title text.
fn split_artist_track(title: &str, author: &str) -> Option<(String, String)> {
    if author.is_empty() {
        return None;
    }
    for separator in [" - ", " – ", " — "] {
        let Some((left, right)) = title.split_once(separator) else {
            continue;
        };
        if left.trim().eq_ignore_ascii_case(author) && !right.trim().is_empty() {
            return Some((right.trim().to_string(), author.to_string()));
        }
        if right.trim().eq_ignore_ascii_case(author) && !left.trim().is_empty() {
            return Some((left.trim().to_string(), author.to_string()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_video_id_and_ignores_tracking_parameters() {
        assert_eq!(
            video_id("https://www.youtube.com/watch?v=ow2kA6ghvv0&pp=ygUEc29uZw%3D%3D"),
            Ok("ow2kA6ghvv0".to_string())
        );
        assert_eq!(
            video_id(
                "https://www.youtube.com/watch?v=DYeBlXsa22U&list=PLcXHEWBQ6JYkc5dBgDKkN4AZcx91rnTcA"
            ),
            Ok("DYeBlXsa22U".to_string())
        );
        assert_eq!(
            video_id("https://youtu.be/ow2kA6ghvv0?t=12"),
            Ok("ow2kA6ghvv0".to_string())
        );
        assert_eq!(
            video_id("https://www.youtube.com/shorts/ow2kA6ghvv0"),
            Ok("ow2kA6ghvv0".to_string())
        );
    }

    #[test]
    fn playlist_only_links_are_distinguished_from_invalid_urls() {
        assert_eq!(
            video_id("https://www.youtube.com/playlist?list=PLcXHEWBQ6JYkc5dBgDKkN4AZcx91rnTcA"),
            Err(YouTubeLinkError::PlaylistOnly)
        );
        assert_eq!(
            video_id("https://youtube.com.evil.example/watch?v=ow2kA6ghvv0"),
            Err(YouTubeLinkError::Invalid)
        );
        assert_eq!(
            video_id("https://www.youtube.com/watch?v=short"),
            Err(YouTubeLinkError::Invalid)
        );
    }

    #[test]
    fn metadata_splits_artist_track_only_when_artist_matches_channel() {
        let metadata = song_metadata(&OEmbedResponse {
            kind: "video".to_string(),
            title: "KatzPascale - GBTC".to_string(),
            author: "KatzPascale".to_string(),
        })
        .expect("video metadata");
        assert_eq!(metadata.title, "GBTC");
        assert_eq!(metadata.artist, "KatzPascale");
        assert_eq!(metadata.album, "");
        assert_eq!(metadata.year, "");
        assert_eq!(metadata.genre, "");

        let fallback = song_metadata(&OEmbedResponse {
            kind: "video".to_string(),
            title: "A title without an artist delimiter".to_string(),
            author: "Channel name".to_string(),
        })
        .expect("video metadata");
        assert_eq!(fallback.title, "A title without an artist delimiter");
        assert_eq!(fallback.artist, "Channel name");
    }
}
