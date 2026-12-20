use kairo_core::track::Track;

use crate::common::{ExtendedMeta, TrackSpec, build_track, unescape_html};

pub(crate) const SOURCE: &str = "telegram";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (compatible; Kairo/0.1)";

pub(crate) fn extract_media_url(html: &str) -> Option<String> {
    for tag in ["<video", "<audio"] {
        if let Some((_, block)) = html.split_once(tag)
            && let Some(tag_end) = block.split_once('>')
            && let Some((_, after_src)) = tag_end.0.split_once("src=\"")
            && let Some((url, _)) = after_src.split_once('"')
            && (url.starts_with("http://") || url.starts_with("https://"))
            && !url.contains(".m3u8")
        {
            return Some(url.replace("&amp;", "&"));
        }
    }
    None
}

fn extract_span_text(html: &str, class_marker: &str) -> Option<String> {
    let rest = html.split_once(class_marker)?.1;
    let body = rest.split_once('>')?.1.split_once("</div>").or_else(|| rest.split_once("</a>"))?.0;
    let mut out = String::with_capacity(body.len());
    let mut in_tag = false;
    for ch in body.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let clean = unescape_html(&out);
    let first_line = clean.lines().next().unwrap_or("").trim();
    (!first_line.is_empty()).then(|| first_line.to_owned())
}

fn extract_artwork(html: &str) -> Option<String> {
    if let Some((_, after)) = html.split_once("poster=\"")
        && let Some((url, _)) = after.split_once('"')
        && url.starts_with("http")
    {
        return Some(url.to_owned());
    }
    if let Some((_, after)) = html.split_once("background-image:url('")
        && let Some((url, _)) = after.split_once('\'')
        && url.starts_with("http")
    {
        return Some(url.to_owned());
    }
    None
}

pub(crate) fn parse_track(html: &str, channel: &str, msg_id: &str) -> Option<Track> {
    extract_media_url(html)?;
    let author = extract_span_text(html, "tgme_widget_message_author_name")
        .unwrap_or_else(|| channel.to_owned());
    let title = extract_span_text(html, "tgme_widget_message_text")
        .unwrap_or_else(|| format!("Telegram {channel}/{msg_id}"));
    let uri = Some(format!("https://t.me/{channel}/{msg_id}"));
    let artist_url = Some(format!("https://t.me/{channel}"));

    Some(build_track(TrackSpec {
        id: format!("{channel}/{msg_id}"),
        title,
        author,
        length_ms: 0,
        uri,
        source_name: SOURCE,
        artwork_url: extract_artwork(html),
        isrc: None,
        meta: ExtendedMeta { artist_url, ..ExtendedMeta::default() },
    }))
}
