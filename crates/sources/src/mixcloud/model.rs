use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track};

pub(crate) const SOURCE: &str = "mixcloud";
const STREAM_XOR_KEY: &[u8] = b"IFYOUWANTTHEARTISTSTOGETPAIDDONOTDOWNLOADFROMMIXCLOUD";

pub(crate) fn decrypt_stream_url(encoded: &str) -> Result<String, String> {
    let raw = STANDARD
        .decode(encoded.trim())
        .map_err(|e| format!("invalid Mixcloud stream payload: {e}"))?;
    let bytes: Vec<u8> = raw
        .iter()
        .enumerate()
        .map(|(i, &b)| b ^ STREAM_XOR_KEY[i % STREAM_XOR_KEY.len()])
        .collect();
    String::from_utf8(bytes).map_err(|e| format!("Mixcloud decrypted URL is not UTF-8: {e}"))
}

pub(crate) fn best_picture(pictures: Option<&Value>) -> Option<String> {
    let obj = pictures?.as_object()?;
    for key in ["1024wx1024h", "768wx768h", "extra_large", "640wx640h", "large", "medium"] {
        if let Some(url) = obj.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            return Some(url.to_owned());
        }
    }
    obj.values().find_map(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
}

pub(crate) fn parse_rest_track(item: &Value) -> Option<Track> {
    let key = item.get("key").and_then(Value::as_str)?.trim_matches('/');
    let mut parts = key.split('/');
    let user = parts.next()?.trim();
    let slug = parts.next()?.trim();
    if user.is_empty() || slug.is_empty() {
        return None;
    }
    let id = format!("{user}/{slug}");
    let title = item
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = item
        .pointer("/user/name")
        .or_else(|| item.pointer("/user/username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let length_ms =
        item.get("audio_length").and_then(Value::as_u64).unwrap_or(0).saturating_mul(1_000);
    let uri = item
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| Some(format!("https://www.mixcloud.com/{id}/")));
    let artwork_url = best_picture(item.get("pictures"));
    let artist_url = item
        .pointer("/user/url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let artist_artwork_url = best_picture(item.pointer("/user/pictures"));

    Some(build_track(TrackSpec {
        id,
        title,
        author,
        length_ms,
        uri,
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta { artist_url, artist_artwork_url, ..ExtendedMeta::default() },
    }))
}

pub(crate) fn parse_graphql_track(username: &str, slug: &str, node: &Value) -> Option<Track> {
    let title = node
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = node
        .pointer("/owner/displayName")
        .or_else(|| node.pointer("/owner/username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(username)
        .to_owned();
    let length_ms =
        node.get("audioLength").and_then(Value::as_u64).unwrap_or(0).saturating_mul(1_000);
    let artwork_url = node
        .pointer("/picture/url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let artist_url = Some(format!("https://www.mixcloud.com/{username}/"));
    let uri = Some(format!("https://www.mixcloud.com/{username}/{slug}/"));

    Some(build_track(TrackSpec {
        id: format!("{username}/{slug}"),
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
