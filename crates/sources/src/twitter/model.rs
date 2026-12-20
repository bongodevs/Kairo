use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track};

pub(crate) const SOURCE: &str = "twitter";
pub(crate) const USER_AGENT: &str = "Kairo/0.1";

pub(crate) fn syndication_token(id_str: &str) -> String {
    let Ok(id) = id_str.parse::<u64>() else {
        return String::from("0");
    };
    let val = (id as f64 / 1e15) * std::f64::consts::PI;
    let integer_part = val.trunc() as u64;
    let mut frac = val.fract();
    let mut out = format_base36(integer_part);
    for _ in 0..10 {
        frac *= 36.0;
        let digit = (frac.trunc() as u32).min(35);
        frac = frac.fract();
        if digit != 0 {
            out.push(base36_char(digit));
        }
    }
    let trimmed: String = out.chars().filter(|&c| c != '0').collect();
    if trimmed.is_empty() { String::from("1") } else { trimmed }
}

fn format_base36(mut n: u64) -> String {
    if n == 0 {
        return String::from("0");
    }
    let mut buf = Vec::new();
    while n > 0 {
        buf.push(base36_char((n % 36) as u32));
        n /= 36;
    }
    buf.into_iter().rev().collect()
}

fn base36_char(d: u32) -> char {
    match d {
        0..=9 => char::from(b'0' + d as u8),
        10..=35 => char::from(b'a' + (d - 10) as u8),
        _ => '0',
    }
}

pub(crate) fn extract_fx_video(tweet: &Value) -> Option<(String, Option<String>, u64)> {
    let vid =
        tweet.pointer("/media/videos/0").or_else(|| tweet.pointer("/quote/media/videos/0"))?;
    let url = vid.get("url").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let thumb = vid
        .get("thumbnail_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let dur_ms = vid
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|&d| d.is_finite() && d > 0.0)
        .map_or(0, |s| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let ms = (s * 1000.0).round() as u64;
            ms
        });
    Some((url, thumb, dur_ms))
}

pub(crate) fn parse_fx_track(tweet: &Value, user_hint: &str, id: &str) -> Option<Track> {
    let (_, thumb, length_ms) = extract_fx_video(tweet)?;
    let title = tweet
        .get("text")
        .and_then(Value::as_str)
        .map(|s| s.lines().next().unwrap_or("").trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let screen_name = tweet
        .pointer("/author/screen_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(user_hint);
    let author = tweet
        .pointer("/author/name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(screen_name)
        .to_owned();
    let artist_url = tweet
        .pointer("/author/url")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| Some(format!("https://x.com/{screen_name}")));
    let artist_artwork_url = tweet
        .pointer("/author/avatar_url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let uri = Some(format!("https://x.com/{screen_name}/status/{id}"));

    Some(build_track(TrackSpec {
        id: format!("{screen_name}:{id}"),
        title,
        author: if author.is_empty() { UNKNOWN_AUTHOR.to_owned() } else { author },
        length_ms,
        uri,
        source_name: SOURCE,
        artwork_url: thumb,
        isrc: None,
        meta: ExtendedMeta { artist_url, artist_artwork_url, ..ExtendedMeta::default() },
    }))
}

pub(crate) fn extract_syndication_video(root: &Value) -> Option<(String, Option<String>, u64)> {
    let media =
        root.pointer("/mediaDetails/0").or_else(|| root.pointer("/quoted_tweet/mediaDetails/0"))?;
    let variants = media.pointer("/video_info/variants").and_then(Value::as_array)?;
    let best = variants
        .iter()
        .filter(|v| v.get("content_type").and_then(Value::as_str) == Some("video/mp4"))
        .max_by_key(|v| v.get("bitrate").and_then(Value::as_u64).unwrap_or(0))
        .or_else(|| variants.first())?;
    let url = best.get("url").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let thumb = media
        .get("media_url_https")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let dur_ms = media.pointer("/video_info/duration_millis").and_then(Value::as_u64).unwrap_or(0);
    Some((url, thumb, dur_ms))
}

pub(crate) fn parse_syndication_track(root: &Value, user_hint: &str, id: &str) -> Option<Track> {
    let (_, thumb, length_ms) = extract_syndication_video(root)?;
    let title = root
        .get("text")
        .and_then(Value::as_str)
        .map(|s| s.lines().next().unwrap_or("").trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let screen_name = root
        .pointer("/user/screen_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(user_hint);
    let author = root
        .pointer("/user/name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(screen_name)
        .to_owned();
    let artist_artwork_url = root
        .pointer("/user/profile_image_url_https")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let uri = Some(format!("https://x.com/{screen_name}/status/{id}"));

    Some(build_track(TrackSpec {
        id: format!("{screen_name}:{id}"),
        title,
        author,
        length_ms,
        uri,
        source_name: SOURCE,
        artwork_url: thumb,
        isrc: None,
        meta: ExtendedMeta {
            artist_url: Some(format!("https://x.com/{screen_name}")),
            artist_artwork_url,
            ..ExtendedMeta::default()
        },
    }))
}
