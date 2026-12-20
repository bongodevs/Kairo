use std::sync::OnceLock;

use regex::Regex;

pub(crate) enum RouteKind {
    Video(String),
    Short(String),
}

fn video_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:www\.|m\.)?tiktok\.com/@)[A-Za-z0-9_.\-]+/(?i-u:video|photo)/(?P<id>[0-9]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid tiktok regex: {e}"))
    })
}

fn short_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?i-u:https?://(?:(?:vm|vt)\.tiktok\.com|www\.tiktok\.com/t)/)[A-Za-z0-9]+")
            .unwrap_or_else(|e| unreachable!("valid tiktok short regex: {e}"))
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
    if video_regex().is_match(trimmed) {
        let clean =
            trimmed.split('#').next().unwrap_or(trimmed).split('?').next().unwrap_or(trimmed);
        return Some(RouteKind::Video(clean.to_owned()));
    }
    None
}
