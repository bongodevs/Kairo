use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{self, ExtendedMeta, TrackSpec, id_str};

pub(crate) const SOURCE: &str = "vkmusic";

pub(crate) fn parse_track(item: &Value) -> Option<Track> {
    let preview_url = item.get("url").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let owner = id_str(item.get("owner_id"))?;
    let tid = id_str(item.get("id"))?;
    let full_id = format!("{owner}_{tid}");
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = item
        .get("artist")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_s = item.get("duration").and_then(Value::as_u64).unwrap_or(0);
    let album_name = item
        .pointer("/album/title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let album_url =
        match (id_str(item.pointer("/album/owner_id")), id_str(item.pointer("/album/id"))) {
            (Some(ao), Some(ai)) => Some(format!("https://vk.com/music/album/{ao}_{ai}")),
            _ => None,
        };
    let artwork = item
        .pointer("/album/thumb/photo_600")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let artist_url = item
        .pointer("/main_artists/0/domain")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|d| format!("https://vk.com/artist/{d}"));

    Some(common::build_track(TrackSpec {
        id: full_id.clone(),
        title,
        author,
        length_ms: duration_s.saturating_mul(1_000),
        uri: Some(format!("https://vk.com/audio{full_id}")),
        source_name: SOURCE,
        artwork_url: artwork,
        isrc: None,
        meta: ExtendedMeta {
            album_name,
            album_url,
            artist_url,
            artist_artwork_url: None,
            preview_url: Some(preview_url),
            is_preview: false,
        },
    }))
}
