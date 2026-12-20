use std::sync::OnceLock;

use regex::Regex;

pub(crate) enum RouteKind {
    Post { sub: String, id: String },
    Short(String),
}

fn post_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:(?:www|old|new)\.)?reddit\.com/r/)(?P<sub>[A-Za-z0-9_]+)/(?i-u:comments)/(?P<id>[A-Za-z0-9]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid reddit regex: {e}"))
    })
}

fn share_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:(?:www|old)\.)?reddit\.com/r/[A-Za-z0-9_]+/s/[A-Za-z0-9]+|https?://redd\.it/[A-Za-z0-9]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid reddit short regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(crate) fn route(identifier: &str) -> Option<RouteKind> {
    let trimmed = identifier.trim();
    if let Some(caps) = post_regex().captures(trimmed) {
        return Some(RouteKind::Post {
            sub: caps.name("sub")?.as_str().to_owned(),
            id: caps.name("id")?.as_str().to_owned(),
        });
    }
    if share_regex().is_match(trimmed) {
        return Some(RouteKind::Short(trimmed.to_owned()));
    }
    None
}
