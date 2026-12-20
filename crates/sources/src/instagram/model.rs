use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track};

pub(crate) const SOURCE: &str = "instagram";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

pub(crate) fn extract_embed_media(html: &str) -> Option<Value> {
    for marker in [
        "window.__additionalDataLoaded('extra',",
        "window.__additionalDataLoaded(\"extra\",",
        "\"shortcode_media\":",
    ] {
        if let Some((_, rest)) = html.split_once(marker)
            && let Some(json) = extract_json_object(rest.trim_start())
        {
            if let Some(inner) = json.get("shortcode_media") {
                return Some(inner.clone());
            }
            return Some(json);
        }
    }
    None
}

fn extract_json_object(input: &str) -> Option<Value> {
    if !input.starts_with('{') {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_string {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
            continue;
        }
        if in_string {
            continue;
        }
        match ch {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return serde_json::from_str(&input[..=idx]).ok();
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn unescape_json_url(raw: &str) -> String {
    raw.replace("\\/", "/").replace("\\u0026", "&")
}

pub(crate) fn video_url(media: &Value) -> Option<String> {
    media
        .get("video_url")
        .or_else(|| media.pointer("/video_versions/0/url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(unescape_json_url)
}

pub(crate) fn parse_track(media: &Value, kind: &str, code: &str) -> Option<Track> {
    video_url(media)?;
    let title = media
        .pointer("/edge_media_to_caption/edges/0/node/text")
        .or_else(|| media.pointer("/caption/text"))
        .or_else(|| media.get("title"))
        .and_then(Value::as_str)
        .map(|s| s.lines().next().unwrap_or("").trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let username = media
        .pointer("/owner/username")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let author = media
        .pointer("/owner/full_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(username)
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let length_ms = media
        .get("video_duration")
        .and_then(Value::as_f64)
        .filter(|&d| d.is_finite() && d > 0.0)
        .map_or(0, |secs| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let ms = (secs * 1000.0).round() as u64;
            ms
        });
    let artwork_url = media
        .get("display_url")
        .or_else(|| media.get("thumbnail_src"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(unescape_json_url);
    let artist_url = username.map(|u| format!("https://www.instagram.com/{u}/"));
    let uri = Some(format!("https://www.instagram.com/{kind}/{code}/"));

    Some(build_track(TrackSpec {
        id: format!("{kind}:{code}"),
        title,
        author,
        length_ms,
        uri,
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta { artist_url, ..ExtendedMeta::default() },
    }))
}
