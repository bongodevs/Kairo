use std::sync::OnceLock;

use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use regex::Regex;
use serde_json::Value;

use crate::common::{self, ExtendedMeta, TrackSpec};

pub(crate) const SOURCE: &str = "soundcloud";

pub(crate) fn page_script_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"https://[A-Za-z0-9\-.]+/assets/[a-f0-9\-]+\.js")
            .unwrap_or_else(|e| unreachable!("valid sc script regex: {e}"))
    })
}

pub(crate) fn client_id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"[^_]client_id:"([a-zA-Z0-9\-_]+)""#)
            .unwrap_or_else(|e| unreachable!("valid sc client_id regex: {e}"))
    })
}

pub(crate) fn liked_user_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#""urn":"soundcloud:users:([0-9]+)","username":"([^"]+)""#)
            .unwrap_or_else(|e| unreachable!("valid sc liked regex: {e}"))
    })
}

pub(crate) fn pick_transcoding_identifier(track: &Value) -> Option<String> {
    let transcodings = track.pointer("/media/transcodings")?.as_array()?;
    let auth = track
        .get("track_authorization")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let attach_auth = |url: &str| match auth {
        Some(tok) if !url.contains("track_authorization=") => {
            let sep = if url.contains('?') { '&' } else { '?' };
            format!("{url}{sep}track_authorization={}", common::encode_uri_component(tok))
        }
        _ => url.to_owned(),
    };

    let mut opus_hls = None;
    let mut aac_hls = None;
    let mut mp3_hls = None;
    let mut mp3_prog = None;

    for tc in transcodings {
        let Some(url) = tc.get("url").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let proto = tc.pointer("/format/protocol").and_then(Value::as_str).unwrap_or("");
        let mime = tc.pointer("/format/mime_type").and_then(Value::as_str).unwrap_or("");
        if proto == "hls" && mime.contains("ogg") && opus_hls.is_none() {
            opus_hls = Some(format!("O:{}", attach_auth(url)));
        } else if proto == "hls" && mime.contains("mp4") && aac_hls.is_none() {
            aac_hls = Some(format!("U:{}", attach_auth(url)));
        } else if proto == "hls"
            && mime.contains("mpeg")
            && !mime.contains("mpegurl")
            && mp3_hls.is_none()
        {
            mp3_hls = Some(format!("U:{}", attach_auth(url)));
        } else if proto == "progressive"
            && mime.contains("mpeg")
            && !mime.contains("mpegurl")
            && mp3_prog.is_none()
        {
            mp3_prog = Some(format!("M:{}", attach_auth(url)));
        }
    }
    opus_hls.or(aac_hls).or(mp3_prog).or(mp3_hls)
}

pub(crate) fn parse_track(track: &Value, filter_previews: bool) -> Option<Track> {
    if track.get("policy").and_then(Value::as_str) == Some("BLOCK") {
        return None;
    }
    if filter_previews
        && track.get("monetization_model").and_then(Value::as_str) == Some("SUB_HIGH_TIER")
    {
        return None;
    }
    let identifier = pick_transcoding_identifier(track)?;
    let title = track
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = track
        .pointer("/user/username")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let length_ms = track
        .get("full_duration")
        .or_else(|| track.get("duration"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let uri = track
        .get("permalink_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let artwork = track
        .get("artwork_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace("-large.", "-t500x500."))
        .or_else(|| {
            track
                .pointer("/user/avatar_url")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
    let isrc = track
        .pointer("/publisher_metadata/isrc")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let artist_url = track
        .pointer("/user/permalink_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Some(common::build_track(TrackSpec {
        id: identifier,
        title,
        author,
        length_ms,
        uri,
        source_name: SOURCE,
        artwork_url: artwork,
        isrc,
        meta: ExtendedMeta {
            album_name: None,
            album_url: None,
            artist_url,
            artist_artwork_url: None,
            preview_url: None,
            is_preview: false,
        },
    }))
}
