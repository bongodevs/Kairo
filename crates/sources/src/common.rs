use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kairo_core::track::{Playlist, Track, TrackBuilder, TrackInfo};
use kairo_core::{ExceptionSeverity, Millis, SourceReference};
use reqwest::redirect::Policy;
use serde_json::{Map, Value};

use crate::source::LoadOutcome;

pub(crate) struct TrackSpec {
    pub id: String,
    pub title: String,
    pub author: String,
    pub length_ms: u64,
    pub uri: Option<String>,
    pub source_name: &'static str,
    pub artwork_url: Option<String>,
    pub isrc: Option<String>,
    pub meta: ExtendedMeta,
}

#[derive(Default)]
pub(crate) struct ExtendedMeta {
    pub album_name: Option<String>,
    pub album_url: Option<String>,
    pub artist_url: Option<String>,
    pub artist_artwork_url: Option<String>,
    pub preview_url: Option<String>,
    pub is_preview: bool,
}

#[must_use]
pub(crate) fn build_track(spec: TrackSpec) -> Track {
    let info = TrackInfo {
        identifier: spec.id.clone(),
        is_seekable: true,
        author: spec.author,
        length: (spec.length_ms > 0).then(|| Millis::new(spec.length_ms)),
        is_stream: false,
        title: spec.title.clone(),
        uri: spec.uri,
        source_name: spec.source_name.to_owned(),
        artwork_url: spec.artwork_url,
        isrc: spec.isrc,
    };

    let mut plugin_info = Map::new();
    insert_opt(&mut plugin_info, "albumName", spec.meta.album_name);
    insert_opt(&mut plugin_info, "albumUrl", spec.meta.album_url);
    insert_opt(&mut plugin_info, "artistUrl", spec.meta.artist_url);
    insert_opt(&mut plugin_info, "artistArtworkUrl", spec.meta.artist_artwork_url);
    insert_opt(&mut plugin_info, "previewUrl", spec.meta.preview_url);
    plugin_info.insert(String::from("isPreview"), Value::Bool(spec.meta.is_preview));
    plugin_info.insert(String::from("isLocal"), Value::Bool(false));

    TrackBuilder::new(SourceReference::with_title(spec.id, spec.title), info)
        .plugin_info(plugin_info)
        .build()
}

#[must_use]
pub(crate) fn build_live_track(
    id: String,
    title: String,
    author: String,
    uri: Option<String>,
    source_name: &'static str,
    artwork_url: Option<String>,
) -> Track {
    let info = TrackInfo {
        identifier: id.clone(),
        is_seekable: false,
        author,
        length: None,
        is_stream: true,
        title: title.clone(),
        uri,
        source_name: source_name.to_owned(),
        artwork_url,
        isrc: None,
    };
    TrackBuilder::new(SourceReference::with_title(id, title), info).build()
}

#[must_use]
pub(crate) fn playlist_with_meta(
    kind: &str,
    name: String,
    tracks: Vec<Track>,
    url: String,
    artwork_url: Option<String>,
    author: Option<String>,
    total_tracks: Option<u64>,
) -> Playlist {
    let mut plugin_info = Map::new();
    plugin_info.insert(String::from("type"), Value::String(kind.to_owned()));
    plugin_info.insert(String::from("url"), Value::String(url));
    insert_opt(&mut plugin_info, "artworkUrl", artwork_url);
    insert_opt(&mut plugin_info, "author", author);
    if let Some(total) = total_tracks {
        plugin_info.insert(String::from("totalTracks"), Value::from(total));
    }
    Playlist::new(name, tracks).with_plugin_info(plugin_info)
}

pub(crate) fn insert_opt(map: &mut Map<String, Value>, key: &str, value: Option<String>) {
    map.insert(key.to_owned(), value.map_or(Value::Null, Value::String));
}

#[must_use]
pub(crate) fn id_str(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Some(u.to_string())
            } else {
                n.as_i64().filter(|&i| i >= 0).map(|i| i.to_string())
            }
        }
        _ => None,
    }
}

#[must_use]
pub(crate) fn clean_opt(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

pub(crate) fn parse_tracks(
    arr: Option<&Value>,
    f: impl FnMut(&Value) -> Option<Track>,
) -> Vec<Track> {
    arr.and_then(Value::as_array)
        .map(|items| items.iter().filter_map(f).collect())
        .unwrap_or_default()
}

#[must_use]
pub(crate) fn no_redirect_client(timeout: Duration, fallback: &reqwest::Client) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(Policy::none())
        .build()
        .unwrap_or_else(|_| fallback.clone())
}

#[must_use]
pub(crate) fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            let hi = (byte >> 4) & 0x0f;
            let lo = byte & 0x0f;
            out.push(hex_digit(hi));
            out.push(hex_digit(lo));
        }
    }
    out
}

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0' + nibble),
        _ => char::from(b'A' + (nibble - 10)),
    }
}

#[must_use]
pub(crate) fn decode_uri_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[must_use]
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[must_use]
pub(crate) fn load_error(message: String, severity: ExceptionSeverity) -> LoadOutcome {
    LoadOutcome::Error { cause: message.clone(), message, severity }
}

#[must_use]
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
