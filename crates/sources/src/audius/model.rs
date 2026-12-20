use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track, id_str};

pub(crate) const SOURCE: &str = "audius";

pub(crate) fn best_artwork(val: Option<&Value>) -> Option<String> {
    let obj = val?.as_object()?;
    for key in ["1000x1000", "480x480", "150x150"] {
        if let Some(url) = obj.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Some(url.to_owned());
        }
    }
    obj.values().find_map(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
}

pub(crate) fn parse_track(item: &Value) -> Option<Track> {
    if item.get("is_streamable").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let id = id_str(item.get("id"))?;
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = item
        .pointer("/user/name")
        .or_else(|| item.pointer("/user/handle"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_s = item.get("duration").and_then(Value::as_u64).unwrap_or(0);
    let uri = item
        .get("permalink")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|p| if p.starts_with("http") { p.to_owned() } else { format!("https://audius.co{p}") })
        .or_else(|| Some(format!("https://audius.co/tracks/{id}")));
    let artist_url = item
        .pointer("/user/handle")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|h| format!("https://audius.co/{h}"));
    let artist_artwork_url = best_artwork(item.pointer("/user/profile_picture"));
    let isrc =
        item.get("isrc").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);

    Some(build_track(TrackSpec {
        id,
        title,
        author,
        length_ms: duration_s.saturating_mul(1_000),
        uri,
        source_name: SOURCE,
        artwork_url: best_artwork(item.get("artwork")),
        isrc,
        meta: ExtendedMeta { artist_url, artist_artwork_url, ..ExtendedMeta::default() },
    }))
}
