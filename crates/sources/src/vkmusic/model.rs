use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{self, ExtendedMeta, TrackSpec, id_str};
use crate::search::collection_stub;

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

pub(crate) fn parse_playlist_stubs(
    items: Option<&Value>,
    kind: &str,
) -> Vec<kairo_core::track::Playlist> {
    items
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let owner = id_str(item.get("owner_id"))?;
            let id = id_str(item.get("id"))?;
            let title = item.get("title").and_then(Value::as_str).unwrap_or_default();
            let access = item
                .get("access_key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or_else(String::new, |k| format!("_{k}"));
            let artwork = item
                .pointer("/photo/photo_600")
                .or_else(|| item.pointer("/thumbs/0/photo_600"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let author = item
                .get("main_artists")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| a.get("name").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty());
            let total = item.get("count").and_then(Value::as_u64);
            Some(collection_stub(
                kind,
                title.to_owned(),
                format!("https://vk.com/music/{kind}/{owner}_{id}{access}"),
                artwork,
                author,
                total,
            ))
        })
        .collect()
}

pub(crate) fn parse_artist_stubs(items: Option<&Value>) -> Vec<kairo_core::track::Playlist> {
    items
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|artist| {
            let name = artist.get("name").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let domain = artist.get("domain").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let artwork = artist
                .get("photo")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter().max_by_key(|p| p.get("width").and_then(Value::as_u64).unwrap_or(0))
                })
                .and_then(|p| p.get("url"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            Some(collection_stub(
                "artist",
                format!("{name}'s Top Tracks"),
                format!("https://vk.com/artist/{domain}"),
                artwork,
                Some(name.to_owned()),
                Some(0),
            ))
        })
        .collect()
}
