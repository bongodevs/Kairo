use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track};

pub(crate) const SOURCE: &str = "vimeo";

pub(crate) enum VimeoPlayback {
    Progressive(String),
    Hls(String),
}

pub(crate) fn parse_api_track(id: &str, data: &Value) -> Option<Track> {
    let title = data
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = data
        .pointer("/uploader/name")
        .or_else(|| data.pointer("/user/name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_s = data.get("duration").and_then(Value::as_u64).unwrap_or(0);
    let artwork_url = data
        .pointer("/pictures/base_link")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Some(build_track(TrackSpec {
        id: id.to_owned(),
        title,
        author,
        length_ms: duration_s.saturating_mul(1_000),
        uri: Some(format!("https://vimeo.com/{id}")),
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta::default(),
    }))
}

pub(crate) fn parse_config_track(id: &str, cfg: &Value) -> Option<Track> {
    extract_playback(cfg)?;
    let title = cfg
        .pointer("/video/title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = cfg
        .pointer("/video/owner/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_s = cfg.pointer("/video/duration").and_then(Value::as_u64).unwrap_or(0);
    let artwork_url = cfg
        .pointer("/video/thumbs/base")
        .or_else(|| cfg.pointer("/video/thumbs/640"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Some(build_track(TrackSpec {
        id: id.to_owned(),
        title,
        author,
        length_ms: duration_s.saturating_mul(1_000),
        uri: Some(format!("https://vimeo.com/{id}")),
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta::default(),
    }))
}

pub(crate) fn extract_playback(cfg: &Value) -> Option<VimeoPlayback> {
    let files = cfg.pointer("/request/files")?;
    if let Some(url) =
        files.pointer("/progressive/0/url").and_then(Value::as_str).filter(|s| !s.is_empty())
    {
        return Some(VimeoPlayback::Progressive(url.to_owned()));
    }
    let hls = files.get("hls")?;
    let cdns = hls.get("cdns")?.as_object()?;
    let default_cdn = hls.get("default_cdn").and_then(Value::as_str).unwrap_or("");
    let url = cdns
        .get(default_cdn)
        .or_else(|| cdns.values().next())
        .and_then(|c| c.get("url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    Some(VimeoPlayback::Hls(url.to_owned()))
}

pub(crate) fn extract_hls_audio_url(master_m3u8: &str, base_url: &str) -> Option<String> {
    let base_prefix = base_url.split('?').next().unwrap_or(base_url);
    let mut base_dir = base_prefix.rsplit_once('/').map_or(base_prefix, |(d, _)| d);

    for raw in master_m3u8.lines() {
        let line = raw.trim();
        if !line.starts_with("#EXT-X-MEDIA:") || !line.contains("TYPE=AUDIO") {
            continue;
        }
        let after = line.split_once("URI=\"")?.1;
        let uri = after.split_once('"')?.0;
        if uri.starts_with("http://") || uri.starts_with("https://") {
            return Some(uri.to_owned());
        }
        let mut rel = uri;
        while let Some(rest) = rel.strip_prefix("../") {
            rel = rest;
            if let Some((parent, _)) = base_dir.rsplit_once('/') {
                base_dir = parent;
            }
        }
        return Some(format!("{base_dir}/{}", rel.trim_start_matches('/')));
    }
    None
}
