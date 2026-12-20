use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "ausearch:";

pub(crate) enum RouteKind {
    Search(String),
    User(String),
    Resolve(String),
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:www\.)?audius\.co/)(?P<handle>[A-Za-z0-9_\-.]+)(?:/(?P<rest>.+))?$",
        )
        .unwrap_or_else(|e| unreachable!("valid audius regex: {e}"))
    })
}

fn is_reserved_root(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().as_str(),
        "" | "tracks"
            | "feed"
            | "trending"
            | "explore"
            | "search"
            | "upload"
            | "settings"
            | "login"
            | "signup"
    )
}

pub(crate) fn matches(identifier: &str, allow_search: bool) -> bool {
    route(identifier, allow_search).is_some()
}

pub(crate) fn route(identifier: &str, allow_search: bool) -> Option<RouteKind> {
    let trimmed = identifier.trim();
    if let Some(q) = trimmed.strip_prefix(SEARCH_PREFIX) {
        if !allow_search {
            return None;
        }
        let query = q.trim();
        return (!query.is_empty()).then(|| RouteKind::Search(query.to_owned()));
    }
    let clean = trimmed.split('#').next().unwrap_or(trimmed).split('?').next().unwrap_or(trimmed);
    let caps = url_regex().captures(clean)?;
    let handle = caps.name("handle")?.as_str();
    let rest = caps.name("rest").map(|m| m.as_str().trim_end_matches('/')).unwrap_or("");
    if rest.is_empty() {
        if is_reserved_root(handle) {
            return None;
        }
        return Some(RouteKind::User(handle.to_owned()));
    }
    Some(RouteKind::Resolve(clean.to_owned()))
}
