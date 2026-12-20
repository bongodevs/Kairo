use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track, id_str};

pub(crate) const SOURCE: &str = "audiomack";

pub(crate) fn image_url(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => (!s.trim().is_empty()).then(|| s.trim().to_owned()),
        Value::Object(map) => {
            for key in ["image_base", "image", "large", "medium"] {
                if let Some(s) = map.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    return Some(s.to_owned());
                }
            }
            None
        }
        _ => None,
    }
}

fn duration_ms(val: Option<&Value>) -> u64 {
    let secs = match val {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    };
    secs.saturating_mul(1_000)
}

pub(crate) fn parse_track(item: &Value) -> Option<Track> {
    let id = id_str(item.get("id"))?;
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = item
        .get("artist")
        .or_else(|| item.pointer("/uploader/name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let uploader_slug = item
        .pointer("/uploader/url_slug")
        .or_else(|| item.get("uploader_url_slug"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let slug =
        item.get("url_slug").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let uri = item
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|u| {
            if u.starts_with("http") { u.to_owned() } else { format!("https://audiomack.com/{u}") }
        })
        .or_else(|| {
            uploader_slug.zip(slug).map(|(u, s)| format!("https://audiomack.com/{u}/song/{s}"))
        });
    let artist_url = uploader_slug.map(|u| format!("https://audiomack.com/{u}"));
    let artist_artwork_url = image_url(item.pointer("/uploader/image"));
    let album_name = item
        .get("album")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let artwork_url = image_url(item.get("image")).or_else(|| image_url(item.get("image_base")));
    let isrc =
        item.get("isrc").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);

    Some(build_track(TrackSpec {
        id,
        title,
        author,
        length_ms: duration_ms(item.get("duration")),
        uri,
        source_name: SOURCE,
        artwork_url,
        isrc,
        meta: ExtendedMeta {
            album_name,
            artist_url,
            artist_artwork_url,
            ..ExtendedMeta::default()
        },
    }))
}
