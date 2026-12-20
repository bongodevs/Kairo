use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track};

pub(crate) const SOURCE: &str = "reddit";
pub(crate) const USER_AGENT: &str = "rust:kairo:0.1 (by /u/kairo_audio)";

pub(crate) enum RedditMedia {
    Direct(String),
    HostedVideo { dash_url: Option<String>, hls_url: Option<String>, fallback_url: String },
}

fn is_direct_audio_url(url: &str) -> bool {
    let path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    [".mp3", ".m4a", ".ogg", ".opus", ".wav", ".flac", ".aac"].iter().any(|ext| path.ends_with(ext))
}

pub(crate) fn post_data(listing: &Value) -> Option<&Value> {
    listing
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|item| item.pointer("/data/children/0/data"))
        .or_else(|| listing.pointer("/data/children/0/data"))
}

pub(crate) fn extract_media(post: &Value) -> Option<RedditMedia> {
    if let Some(url) = post.get("url").and_then(Value::as_str).filter(|u| is_direct_audio_url(u)) {
        return Some(RedditMedia::Direct(url.to_owned()));
    }
    let video = post
        .pointer("/secure_media/reddit_video")
        .or_else(|| post.pointer("/media/reddit_video"))
        .or_else(|| post.pointer("/crosspost_parent_list/0/secure_media/reddit_video"))
        .or_else(|| post.pointer("/crosspost_parent_list/0/media/reddit_video"))?;
    let fallback_url = video.get("fallback_url").and_then(Value::as_str).map(str::to_owned)?;
    let dash_url =
        video.get("dash_url").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let hls_url =
        video.get("hls_url").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    Some(RedditMedia::HostedVideo { dash_url, hls_url, fallback_url })
}

pub(crate) fn extract_dash_audio_url(mpd: &str, dash_url: &str) -> Option<String> {
    let base = dash_url.rsplit_once('/').map(|(prefix, _)| prefix)?;
    let audio_section =
        mpd.split("<AdaptationSet").find(|block| block.contains("contentType=\"audio\""))?;
    let after_tag = audio_section.split_once("<BaseURL>")?.1;
    let file = after_tag.split_once("</BaseURL>")?.0.trim();
    if file.is_empty() {
        return None;
    }
    if file.starts_with("http://") || file.starts_with("https://") {
        Some(file.to_owned())
    } else {
        Some(format!("{base}/{file}"))
    }
}

pub(crate) fn parse_track(post: &Value, sub: &str, id: &str) -> Option<Track> {
    extract_media(post)?;
    let title = post
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = post
        .get("author")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_s = post
        .pointer("/secure_media/reddit_video/duration")
        .or_else(|| post.pointer("/media/reddit_video/duration"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let artwork_url = post
        .pointer("/preview/images/0/source/url")
        .or_else(|| post.get("thumbnail"))
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("http"))
        .map(|s| s.replace("&amp;", "&"));
    let uri = post
        .get("permalink")
        .and_then(Value::as_str)
        .map(|p| format!("https://www.reddit.com{p}"))
        .or_else(|| Some(format!("https://www.reddit.com/r/{sub}/comments/{id}/")));

    Some(build_track(TrackSpec {
        id: format!("{sub}:{id}"),
        title,
        author: format!("u/{author}"),
        length_ms: duration_s.saturating_mul(1_000),
        uri,
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta {
            artist_url: Some(format!("https://www.reddit.com/user/{author}/")),
            ..ExtendedMeta::default()
        },
    }))
}
