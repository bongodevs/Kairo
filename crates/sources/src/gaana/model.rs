use std::fmt::Write as _;

use aes::Aes128;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, KeyInit};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use kairo_core::track::{Playlist, Track, TrackBuilder, TrackInfo, UNKNOWN_AUTHOR};
use kairo_core::{Millis, SourceReference};
use serde_json::{Map, Value};

pub(crate) const SOURCE: &str = "gaana";
pub(crate) const MAX_TRACKS: usize = 1_000;
pub(crate) const ORIGIN: &str = "https://gaana.com/";
pub(crate) const ORIGIN_HOST: &str = "https://gaana.com";
pub(crate) const API_URL: &str = "https://gaana.com/apiv2";
pub(crate) const STREAM_API: &str = "https://gaana.com/api/stream-url";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

const HLS_BASE_URL: &str = "https://vodhlsgaana-ebw.akamaized.net/";

pub(crate) fn aes128_cbc_decrypt_in_place(key: &[u8; 16], iv: &[u8; 16], buf: &mut [u8]) {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut prev = *iv;
    for block in buf.as_chunks_mut::<16>().0 {
        let next_prev = *block;
        cipher.decrypt_block(GenericArray::from_mut_slice(block));
        for (plain, iv_byte) in block.iter_mut().zip(prev.iter()) {
            *plain ^= *iv_byte;
        }
        prev = next_prev;
    }
}

pub(crate) fn decrypt_stream_path(
    encrypted: &str,
    key: &[u8; 16],
    iv: &[u8; 16],
) -> Result<String, String> {
    let first = encrypted.chars().next().ok_or("Gaana stream_path is empty")?;
    let offset = first
        .to_digit(10)
        .and_then(|d| usize::try_from(d).ok())
        .ok_or("Gaana stream_path has invalid offset prefix")?;
    let skip = offset + 16;
    if skip >= encrypted.len() || !encrypted.is_char_boundary(skip) {
        return Err(String::from("Gaana encrypted stream_path is truncated"));
    }

    let raw_b64 = &encrypted[skip..];
    let pad = (4 - (raw_b64.len() % 4)) % 4;
    let mut padded = String::with_capacity(raw_b64.len() + pad);
    padded.push_str(raw_b64);
    for _ in 0..pad {
        padded.push('=');
    }

    let mut ciphertext = STANDARD
        .decode(padded.as_bytes())
        .map_err(|err| format!("Gaana stream_path base64 error: {err}"))?;
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err(String::from("Gaana stream_path ciphertext is not block-aligned"));
    }

    aes128_cbc_decrypt_in_place(key, iv, &mut ciphertext);
    let text: String =
        ciphertext.into_iter().filter(|b| (0x20..=0x7E).contains(b)).map(char::from).collect();
    if text.starts_with("http://") || text.starts_with("https://") {
        return Ok(text);
    }
    text.find("hls/")
        .map(|idx| format!("{HLS_BASE_URL}{}", &text[idx..]))
        .ok_or_else(|| String::from("Gaana decrypted stream_path missing hls/ path"))
}

pub(crate) fn encode_query(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

pub(crate) fn parse_track(raw: &Value, preferred_quality: &str) -> Option<Track> {
    let id = string_or_int(raw, &["track_id", "entity_id", "id"])?;
    let title = raw
        .get("track_title")
        .or_else(|| raw.get("name"))
        .or_else(|| raw.get("ti"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();

    let seokey = raw
        .get("seokey")
        .or_else(|| raw.get("seo"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let uri = Some(format!("https://gaana.com/song/{}", seokey.unwrap_or(&id)));
    let length_ms = duration_seconds(raw).saturating_mul(1_000);
    let artwork_url = artwork(raw);
    let isrc = field(raw, "isrc")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut plugin_info = Map::new();
    if let Some(key) = seokey {
        plugin_info.insert(String::from("seokey"), Value::String(key.to_owned()));
    }
    if let Some((enc_url, exp)) = extract_encrypted_url(raw, preferred_quality) {
        plugin_info.insert(String::from("encryptedUrl"), Value::String(enc_url));
        if exp > 0 {
            plugin_info.insert(String::from("encryptedUrlExp"), Value::from(exp));
        }
    }

    let info = TrackInfo {
        identifier: id.clone(),
        is_seekable: true,
        author: artists(raw),
        length: (length_ms > 0).then(|| Millis::new(length_ms)),
        is_stream: false,
        title: title.clone(),
        uri,
        source_name: String::from(SOURCE),
        artwork_url,
        isrc,
    };
    Some(
        TrackBuilder::new(SourceReference::with_title(id, title), info)
            .plugin_info(plugin_info)
            .build(),
    )
}

pub(crate) fn extract_encrypted_url(raw: &Value, preferred: &str) -> Option<(String, u64)> {
    let urls = raw.get("urls").or_else(|| entity_info(raw, "stream_url"))?;
    for quality in [preferred, "high", "auto", "medium"] {
        let Some(entry) = urls.get(quality) else {
            continue;
        };
        if let Some(msg) = entry.get("message").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            let exp = entry.get("expiryTime").and_then(Value::as_u64).unwrap_or(0);
            return Some((msg.to_owned(), exp));
        }
    }
    None
}

pub(crate) fn parse_ssr_song_track(html: &str) -> Option<Value> {
    let mut rest = html;
    while let Some(open) = rest.find("<script") {
        let after_tag = rest[open..].find('>')?;
        let body_start = open + after_tag + 1;
        let close = rest[body_start..].find("</script>")?;
        let body = rest[body_start..body_start + close].trim();
        rest = &rest[body_start + close + 9..];

        if !body.starts_with('{') || !body.contains("\"songDetail\"") {
            continue;
        }
        let Ok(root) = serde_json::from_str::<Value>(body) else {
            continue;
        };
        if let Some(track) = root.pointer("/song/songDetail/tracks/0") {
            return Some(track.clone());
        }
    }
    None
}

pub(crate) fn artwork(raw: &Value) -> Option<String> {
    ["artwork_large", "atw", "artwork", "aw"]
        .into_iter()
        .find_map(|key| field(raw, key).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .map(str::to_owned)
}

pub(crate) fn string_or_int(raw: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        let Some(val) = raw.get(key) else {
            continue;
        };
        if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s.to_owned());
        }
        if let Some(n) = val.as_u64() {
            return Some(n.to_string());
        }
        if let Some(n) = val.as_i64()
            && n >= 0
        {
            return Some(n.to_string());
        }
    }
    None
}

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
    plugin_info.insert(String::from("artworkUrl"), artwork_url.map_or(Value::Null, Value::String));
    plugin_info.insert(String::from("author"), author.map_or(Value::Null, Value::String));
    if let Some(total) = total_tracks {
        plugin_info.insert(String::from("totalTracks"), Value::from(total));
    }
    Playlist::new(name, tracks).with_plugin_info(plugin_info)
}

fn field<'a>(raw: &'a Value, key: &str) -> Option<&'a Value> {
    raw.get(key).or_else(|| entity_info(raw, key))
}

fn entity_info<'a>(raw: &'a Value, key: &str) -> Option<&'a Value> {
    raw.get("entity_info")?
        .as_array()?
        .iter()
        .find(|item| item.get("key").and_then(Value::as_str) == Some(key))
        .and_then(|item| item.get("value"))
}

fn artists(raw: &Value) -> String {
    if let Some(list) = field(raw, "artist").and_then(Value::as_array) {
        let names: Vec<&str> = list
            .iter()
            .filter_map(|entry| entry.get("name").and_then(Value::as_str))
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        if !names.is_empty() {
            return names.join(", ");
        }
    }
    if let Some(sti) =
        raw.get("sti").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
    {
        return sti
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
    }
    String::from(UNKNOWN_AUTHOR)
}

fn duration_seconds(raw: &Value) -> u64 {
    let Some(val) = field(raw, "duration") else {
        return 0;
    };
    val.as_u64()
        .or_else(|| val.as_i64().and_then(|v| u64::try_from(v).ok()))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0)
}
