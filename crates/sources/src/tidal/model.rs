use std::sync::OnceLock;

use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use regex::Regex;
use serde_json::Value;

use crate::common::{self, ExtendedMeta, TrackSpec, id_str};

pub(crate) const SOURCE: &str = "tidal";
pub(crate) const USER_AGENT: &str = "TIDAL/3704 CFNetwork/1220.1 Darwin/20.3.0";

pub(crate) fn client_id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"clientId[ \t]*[:=][ \t]*"([^"]+)""#)
            .unwrap_or_else(|e| unreachable!("valid tidal clientId regex: {e}"))
    })
}

pub(crate) fn cover_url(val: Option<&Value>, size: &str) -> Option<String> {
    let raw = val?.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    Some(format!("https://resources.tidal.com/images/{}/{size}.jpg", raw.replace('-', "/")))
}

pub(crate) fn parse_track(item: &Value) -> Option<Track> {
    let audio = item.get("item").filter(|v| !v.is_null()).unwrap_or(item);
    let id = id_str(audio.get("id"))?;
    let duration_s = audio.get("duration").and_then(Value::as_u64).unwrap_or(0);
    if duration_s == 0 {
        return None;
    }
    let title = audio
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = audio
        .get("artists")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("name").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from(UNKNOWN_AUTHOR));
    let uri = audio.get("url").and_then(Value::as_str).filter(|s| !s.is_empty()).map_or_else(
        || Some(format!("https://tidal.com/browse/track/{id}")),
        |u| Some(u.to_owned()),
    );
    let artwork = cover_url(audio.pointer("/album/cover"), "1280x1280");
    let album_name = audio
        .pointer("/album/title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let album_url = id_str(audio.pointer("/album/id"))
        .map(|aid| format!("https://tidal.com/browse/album/{aid}"));
    let artist_url = id_str(audio.pointer("/artists/0/id"))
        .map(|aid| format!("https://tidal.com/browse/artist/{aid}"));
    let isrc =
        audio.get("isrc").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);

    Some(common::build_track(TrackSpec {
        id: id.clone(),
        title,
        author,
        length_ms: duration_s.saturating_mul(1_000),
        uri,
        source_name: SOURCE,
        artwork_url: artwork,
        isrc,
        meta: ExtendedMeta {
            album_name,
            album_url,
            artist_url,
            artist_artwork_url: None,
            preview_url: None,
            is_preview: false,
        },
    }))
}
