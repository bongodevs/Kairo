use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use md5::{Digest, Md5};
use regex::Regex;
use serde_json::Value;

use crate::common::{self, ExtendedMeta, TrackSpec, id_str};

pub(crate) const SOURCE: &str = "qobuz";

fn bundle_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"<script src="(/resources/[0-9]+\.[0-9]+\.[0-9]+-[a-z][0-9]{3}/bundle\.js)""#)
            .unwrap_or_else(|e| unreachable!("valid qobuz bundle regex: {e}"))
    })
}

fn app_id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"production:\{api:\{appId:"(.*?)",appSecret:"#)
            .unwrap_or_else(|e| unreachable!("valid qobuz appId regex: {e}"))
    })
}

fn seed_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\):[a-z]\.initialSeed\("(.*?)",window\.utimezone\.([a-z]+)\)"#)
            .unwrap_or_else(|e| unreachable!("valid qobuz seed regex: {e}"))
    })
}

pub(crate) fn extract_app_credentials(login_html: &str) -> Option<String> {
    bundle_regex().captures(login_html)?.get(1).map(|m| m.as_str().to_owned())
}

pub(crate) fn parse_bundle_credentials(bundle_js: &str) -> Result<(String, String), String> {
    let app_id = app_id_regex()
        .captures(bundle_js)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_owned())
        .ok_or_else(|| String::from("Qobuz appId not found in bundle"))?;

    let seed_caps = seed_regex()
        .captures(bundle_js)
        .ok_or_else(|| String::from("Qobuz seed not found in bundle"))?;
    let seed = seed_caps.get(1).map_or("", |m| m.as_str());
    let tz_raw = seed_caps.get(2).map_or("", |m| m.as_str());
    let mut chars = tz_raw.chars();
    let tz_cap = match chars.next() {
        Some(first) => {
            format!("{}{}", first.to_ascii_uppercase(), chars.as_str().to_ascii_lowercase())
        }
        None => return Err(String::from("Qobuz timezone empty")),
    };

    let info_pattern = format!(r#"timezones:\[.*?name:.*?/{tz_cap}",info:"(.*?)",extras:"(.*?)""#);
    let info_re = Regex::new(&info_pattern).map_err(|e| format!("Qobuz timezone regex: {e}"))?;
    let info_caps = info_re
        .captures(bundle_js)
        .ok_or_else(|| String::from("Qobuz timezone extras not found"))?;
    let combined = format!(
        "{seed}{}{}",
        info_caps.get(1).map_or("", |m| m.as_str()),
        info_caps.get(2).map_or("", |m| m.as_str())
    );
    if combined.len() <= 44 {
        return Err(String::from("Qobuz appSecret seed shorter than 44 chars"));
    }
    let b64 = &combined[..combined.len() - 44];
    let decoded =
        STANDARD.decode(b64).map_err(|e| format!("Qobuz appSecret base64 decode failed: {e}"))?;
    let app_secret =
        String::from_utf8(decoded).map_err(|e| format!("Qobuz appSecret not UTF-8: {e}"))?;
    Ok((app_id, app_secret))
}

pub(crate) fn sign_file_url(track_id: &str, unix_ts: u64, app_secret: &str) -> String {
    let raw =
        format!("trackgetFileUrlformat_id5intentstreamtrack_id{track_id}{unix_ts}{app_secret}");
    hex::encode(Md5::digest(raw.as_bytes()))
}

pub(crate) fn parse_track(item: &Value, fallback_album: Option<&Value>) -> Option<Track> {
    let id = id_str(item.get("id"))?;
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();

    let album = item.get("album").filter(|v| !v.is_null()).or(fallback_album);
    let (author, artist_url) = if let Some(artist) = item.get("artist").filter(|a| a.is_object()) {
        (
            artist
                .pointer("/name/display")
                .or_else(|| artist.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(UNKNOWN_AUTHOR)
                .to_owned(),
            id_str(artist.get("id")).map(|aid| format!("https://open.qobuz.com/artist/{aid}")),
        )
    } else if let Some(artist) = item.get("performer").filter(|a| a.is_object()) {
        (
            artist
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(UNKNOWN_AUTHOR)
                .to_owned(),
            id_str(artist.get("id")).map(|aid| format!("https://open.qobuz.com/artist/{aid}")),
        )
    } else {
        (
            album
                .and_then(|a| a.pointer("/artist/name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(UNKNOWN_AUTHOR)
                .to_owned(),
            album
                .and_then(|a| id_str(a.pointer("/artist/id")))
                .map(|aid| format!("https://open.qobuz.com/artist/{aid}")),
        )
    };

    let duration_s = item.get("duration").and_then(Value::as_u64).unwrap_or(0);
    let artwork = album
        .and_then(|a| a.pointer("/image/large"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let album_name = album
        .and_then(|a| a.get("title"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let album_url = album
        .and_then(|a| id_str(a.get("id")))
        .map(|aid| format!("https://open.qobuz.com/album/{aid}"));
    let artist_art = album
        .and_then(|a| a.pointer("/artist/image"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let isrc =
        item.get("isrc").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);

    Some(common::build_track(TrackSpec {
        id: id.clone(),
        title,
        author,
        length_ms: duration_s.saturating_mul(1_000),
        uri: Some(format!("https://open.qobuz.com/track/{id}")),
        source_name: SOURCE,
        artwork_url: artwork,
        isrc,
        meta: ExtendedMeta {
            album_name,
            album_url,
            artist_url,
            artist_artwork_url: artist_art,
            preview_url: None,
            is_preview: false,
        },
    }))
}
