use kairo_core::track::{Track, UNKNOWN_TITLE};

use crate::common::{ExtendedMeta, TrackSpec, build_track, clean_opt, unescape_html};

pub(crate) const SOURCE: &str = "getyarn";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

fn extract_attr(tag: &str, attr: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut rest = lower.as_str();
    let mut offset = 0usize;
    while let Some(pos) = rest.find(attr) {
        let after_idx = offset + pos + attr.len();
        let before_ok = pos == 0 || rest.as_bytes()[pos - 1].is_ascii_whitespace();
        let tail = tag.get(after_idx..).unwrap_or("");
        let trimmed = tail.trim_start();
        if before_ok && let Some(after_eq) = trimmed.strip_prefix('=') {
            let val_start = after_eq.trim_start();
            let quote = val_start.as_bytes().first().copied();
            if let Some(q @ (b'"' | b'\'')) = quote
                && let Some(end) = val_start[1..].find(char::from(q))
            {
                return clean_opt(Some(unescape_html(&val_start[1..1 + end])));
            }
        }
        offset += pos + attr.len();
        rest = &lower[offset..];
    }
    None
}

pub(crate) fn extract_meta(html: &str, name: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut idx = 0usize;
    while let Some(rel) = lower[idx..].find("<meta") {
        let start = idx + rel;
        let Some(end_rel) = lower[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + end_rel + 1];
        let key = extract_attr(tag, "property").or_else(|| extract_attr(tag, "name"));
        if key.is_some_and(|k| k.eq_ignore_ascii_case(name))
            && let Some(val) = extract_attr(tag, "content")
        {
            return Some(val);
        }
        idx = start + end_rel + 1;
    }
    None
}

pub(crate) fn extract_video_url(html: &str) -> Option<String> {
    extract_meta(html, "og:video:secure_url")
        .or_else(|| extract_meta(html, "og:video"))
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
}

pub(crate) fn parse_track(html: &str, clip_id: &str) -> Option<Track> {
    extract_video_url(html)?;
    let title = extract_meta(html, "og:title").unwrap_or_else(|| String::from(UNKNOWN_TITLE));
    let artwork_url = extract_meta(html, "og:image");
    Some(build_track(TrackSpec {
        id: clip_id.to_owned(),
        title,
        author: String::from("Unknown"),
        length_ms: 0,
        uri: Some(format!("https://getyarn.io/yarn-clip/{clip_id}")),
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta::default(),
    }))
}
