use std::sync::OnceLock;

use regex::Regex;

pub(crate) enum RouteKind {
    Video { id: VideoId, page: Option<usize> },
    Short(String),
}

pub(crate) enum VideoId {
    Bvid(String),
    Aid(String),
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:www\.|m\.)?bilibili\.com/video/)(?P<id>BV[A-Za-z0-9]+|av[0-9]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid bilibili regex: {e}"))
    })
}

fn short_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?i-u:https?://b23\.tv/)[A-Za-z0-9]+")
            .unwrap_or_else(|e| unreachable!("valid bilibili short regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(crate) fn route(identifier: &str) -> Option<RouteKind> {
    let trimmed = identifier.trim();
    if short_regex().is_match(trimmed) {
        return Some(RouteKind::Short(trimmed.to_owned()));
    }
    let caps = url_regex().captures(trimmed)?;
    let raw_id = caps.name("id")?.as_str();
    let id = if raw_id.to_ascii_lowercase().starts_with("av") {
        VideoId::Aid(raw_id[2..].to_owned())
    } else {
        VideoId::Bvid(raw_id.to_owned())
    };
    let page = trimmed.split_once('?').and_then(|(_, qs)| {
        qs.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == "p").then(|| v.split('#').next().and_then(|n| n.parse::<usize>().ok())).flatten()
        })
    });
    Some(RouteKind::Video { id, page })
}
