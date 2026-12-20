use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "mcsearch:";

pub(crate) enum RouteKind {
    Search(String),
    User(String),
    Track { username: String, slug: String },
    Playlist { username: String, slug: String },
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:www\.|m\.)?mixcloud\.com/)(?P<user>[A-Za-z0-9_.\-]+)(?:/(?:(?P<pl>(?i-u:playlists))/)?(?P<slug>[A-Za-z0-9_.\-]+))?/?(?:\?.*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid mixcloud regex: {e}"))
    })
}

fn is_reserved_user(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "" | "discover"
            | "categories"
            | "live"
            | "upload"
            | "pro"
            | "login"
            | "signup"
            | "terms"
            | "privacy"
    )
}

pub(crate) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(crate) fn route(identifier: &str) -> Option<RouteKind> {
    let trimmed = identifier.trim();
    if let Some(q) = trimmed.strip_prefix(SEARCH_PREFIX) {
        let query = q.trim();
        return (!query.is_empty()).then(|| RouteKind::Search(query.to_owned()));
    }
    let clean = trimmed.split('#').next().unwrap_or(trimmed);
    let caps = url_regex().captures(clean)?;
    let username = caps.name("user")?.as_str();
    if is_reserved_user(username) {
        return None;
    }
    if let Some(slug) = caps.name("slug") {
        let slug_str = slug.as_str().to_owned();
        if caps.name("pl").is_some() {
            return Some(RouteKind::Playlist { username: username.to_owned(), slug: slug_str });
        }
        return Some(RouteKind::Track { username: username.to_owned(), slug: slug_str });
    }
    Some(RouteKind::User(username.to_owned()))
}
