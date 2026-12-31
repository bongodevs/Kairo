use std::collections::HashMap;
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use regex::Regex;
use serde_json::Value;

use crate::common::{self, ExtendedMeta, TrackSpec};
use crate::search::{AudioSearchResult, SearchText, SearchType, SearchTypes, collection_stub};

pub(crate) const SOURCE: &str = "applemusic";
pub(crate) const PREVIEW_LENGTH_MS: u64 = 30_000;
const COLLAB_PREFIX: &str = "https://music.apple.com/WebObjects/MZStore.woa/wa/viewCollaboration";

pub(crate) fn script_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(/assets/index[^"']+\.js)"#)
            .unwrap_or_else(|e| unreachable!("valid apple script regex: {e}"))
    })
}

pub(crate) fn jwt_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"ey[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+")
            .unwrap_or_else(|e| unreachable!("valid apple jwt regex: {e}"))
    })
}

pub(crate) fn parse_jwt_claims(token: &str) -> (u64, Option<String>) {
    let Some(payload) = token.split('.').nth(1) else {
        return (0, None);
    };
    let decoded = URL_SAFE_NO_PAD.decode(payload).or_else(|_| URL_SAFE.decode(payload)).ok();
    let Some(bytes) = decoded else {
        return (0, None);
    };
    let Ok(claims) = serde_json::from_slice::<Value>(&bytes) else {
        return (0, None);
    };
    let exp_ms = claims.get("exp").and_then(Value::as_u64).unwrap_or(0).saturating_mul(1_000);
    let origin = claims
        .pointer("/root_https_origin/0")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    (exp_ms, origin)
}

pub(crate) fn artwork_url(node: Option<&Value>) -> Option<String> {
    let node = node?;
    let template = node.get("url").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let w = node.get("width").and_then(Value::as_u64)?.to_string();
    let h = node.get("height").and_then(Value::as_u64)?.to_string();
    Some(template.replace("{w}", &w).replace("{h}", &h))
}

pub(crate) fn extract_artist_id(node: Option<&Value>) -> Option<String> {
    let url = node?
        .pointer("/attributes/artistUrl")
        .or_else(|| node?.get("artistUrl"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.starts_with(COLLAB_PREFIX))?;
    url.rsplit('/').next().filter(|s| !s.is_empty()).map(str::to_owned)
}

pub(crate) fn parse_track(
    item: &Value,
    preview: bool,
    artist_covers: &HashMap<String, String>,
    fallback_artist_art: Option<&str>,
) -> Option<Track> {
    let id = item.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let attrs = item.get("attributes")?;
    let title = attrs
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = attrs
        .get("artistName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_ms = attrs.get("durationInMillis").and_then(Value::as_u64).unwrap_or(0);
    let length_ms = if preview { PREVIEW_LENGTH_MS } else { duration_ms };

    let uri = attrs.get("url").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let album_name =
        attrs.get("albumName").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let album_url = uri.as_deref().and_then(|u| u.split('?').next().map(str::to_owned));
    let artist_url = item
        .pointer("/attributes/artistUrl")
        .or_else(|| item.get("artistUrl"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.starts_with(COLLAB_PREFIX))
        .map(str::to_owned);
    let artist_artwork_url = extract_artist_id(Some(item))
        .and_then(|aid| artist_covers.get(&aid).cloned())
        .or_else(|| fallback_artist_art.map(str::to_owned));
    let preview_url = attrs
        .pointer("/previews/0/hlsUrl")
        .or_else(|| attrs.pointer("/previews/0/url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let isrc =
        attrs.get("isrc").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);

    Some(common::build_track(TrackSpec {
        id,
        title,
        author,
        length_ms,
        uri,
        source_name: SOURCE,
        artwork_url: artwork_url(attrs.get("artwork")),
        isrc,
        meta: ExtendedMeta {
            album_name,
            album_url,
            artist_url,
            artist_artwork_url,
            preview_url,
            is_preview: preview,
        },
    }))
}

pub(crate) fn parse_search_suggestions(data: &Value, types: SearchTypes) -> AudioSearchResult {
    let mut out = AudioSearchResult::default();
    let Some(suggestions) = data.pointer("/results/suggestions").and_then(Value::as_array) else {
        return out;
    };
    let empty_covers = HashMap::new();
    for entry in suggestions {
        if entry.get("kind").and_then(Value::as_str) == Some("terms") {
            if types.contains(SearchType::Text)
                && let Some(term) = entry.get("searchTerm").and_then(Value::as_str)
            {
                out.texts.push(SearchText::new(term));
            }
            continue;
        }
        let Some(content) = entry.get("content") else {
            continue;
        };
        let Some(attrs) = content.get("attributes") else {
            continue;
        };
        let content_type = content.get("type").and_then(Value::as_str).unwrap_or_default();
        let url = attrs.get("url").and_then(Value::as_str).unwrap_or_default().to_owned();
        let artwork = artwork_url(attrs.get("artwork"));
        let name = attrs.get("name").and_then(Value::as_str).unwrap_or_default();
        match content_type {
            "songs" if types.contains(SearchType::Track) => {
                if let Some(track) = parse_track(content, false, &empty_covers, None) {
                    out.tracks.push(track);
                }
            }
            "albums" if types.contains(SearchType::Album) => {
                let author = attrs.get("artistName").and_then(Value::as_str).map(str::to_owned);
                let total = attrs.get("trackCount").and_then(Value::as_u64);
                out.albums.push(collection_stub(
                    "album",
                    name.to_owned(),
                    url,
                    artwork,
                    author,
                    total,
                ));
            }
            "artists" if types.contains(SearchType::Artist) => {
                out.artists.push(collection_stub(
                    "artist",
                    format!("{name}'s Top Tracks"),
                    url,
                    artwork,
                    (!name.is_empty()).then(|| name.to_owned()),
                    None,
                ));
            }
            "playlists" if types.contains(SearchType::Playlist) => {
                let author = attrs
                    .pointer("/data/0/attributes/curatorName")
                    .or_else(|| attrs.get("curatorName"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let total = attrs.get("trackCount").and_then(Value::as_u64);
                out.playlists.push(collection_stub(
                    "playlist",
                    name.to_owned(),
                    url,
                    artwork,
                    author,
                    total,
                ));
            }
            _ => {}
        }
    }
    out
}
