use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track, id_str};

pub(crate) const SOURCE: &str = "bandcamp";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

pub(crate) fn extract_tralbum(html: &str) -> Result<Value, String> {
    const MARKER: &str = "data-tralbum=\"";
    let rest = html
        .split_once(MARKER)
        .map(|(_, tail)| tail)
        .ok_or_else(|| String::from("Bandcamp page missing data-tralbum metadata"))?;
    let raw = rest
        .split_once('"')
        .map(|(json_attr, _)| json_attr)
        .ok_or_else(|| String::from("Bandcamp data-tralbum attribute truncated"))?;
    let decoded = unescape_html(raw);
    serde_json::from_str(&decoded).map_err(|e| format!("invalid Bandcamp metadata JSON: {e}"))
}

pub(crate) fn unescape_html(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    input
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub(crate) fn artwork_url(tralbum: &Value) -> Option<String> {
    let raw = id_str(tralbum.get("art_id"))?;
    if raw.len() >= 10 {
        Some(format!("https://f4.bcbits.com/img/a{raw}_1.png"))
    } else {
        Some(format!("https://f4.bcbits.com/img/a{raw:0>10}_1.png"))
    }
}

pub(crate) fn parse_tralbum_track(
    item: &Value,
    base_url: &str,
    artist: &str,
    artwork_url: Option<&str>,
    isrc: Option<String>,
    album_name: Option<String>,
    album_url: Option<String>,
) -> Option<Track> {
    let link = item.get("title_link").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    let track_url = if link.starts_with("http://") || link.starts_with("https://") {
        link.to_owned()
    } else {
        format!("{}{}", base_url.trim_end_matches('/'), link)
    };
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let length_ms = item
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|&d| d.is_finite() && d > 0.0)
        .map_or(0, |secs| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let ms = (secs * 1000.0).round() as u64;
            ms
        });
    let author = if artist.trim().is_empty() { UNKNOWN_AUTHOR } else { artist.trim() }.to_owned();

    Some(build_track(TrackSpec {
        id: track_url.clone(),
        title,
        author,
        length_ms,
        uri: Some(track_url),
        source_name: SOURCE,
        artwork_url: artwork_url.map(str::to_owned),
        isrc,
        meta: ExtendedMeta { album_name, album_url, ..ExtendedMeta::default() },
    }))
}

pub(crate) fn parse_search_item(item: &Value) -> Option<Track> {
    if item.get("type").and_then(Value::as_str) != Some("t") {
        return None;
    }
    let url = item
        .get("item_url_path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .split('?')
        .next()?
        .to_owned();
    let title = item
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = item
        .get("band_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let artwork_url = item
        .get("img")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| artwork_url(item));
    let album_name = item
        .get("album_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Some(build_track(TrackSpec {
        id: url.clone(),
        title,
        author,
        length_ms: 0,
        uri: Some(url),
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta { album_name, ..ExtendedMeta::default() },
    }))
}

pub(crate) fn extract_stream_url(tralbum: &Value) -> Option<String> {
    let file_obj = tralbum.pointer("/trackinfo/0/file")?.as_object()?;
    let raw = file_obj
        .get("mp3-128")
        .or_else(|| file_obj.values().next())
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    Some(unescape_html(raw))
}
