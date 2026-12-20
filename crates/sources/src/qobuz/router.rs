use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "qbsearch:";
const ISRC_PREFIX: &str = "qbisrc:";
const REC_PREFIX: &str = "qbrec:";

pub(crate) enum RouteKind {
    Search(String),
    Isrc(String),
    Recommendations(String),
    Track(String),
    Album(String),
    Playlist(String),
    Artist(String),
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:(?:https?://)?(?:www\.|play\.|open\.)?qobuz\.com/)(?:(?:[a-zA-Z]{2}-[a-zA-Z]{2}/)?(?P<kind>(?i-u:album|playlist|track|artist))/(?:.+?/)?(?P<id>[a-zA-Z0-9]+)|(?P<kind2>(?i-u:playlist))/(?P<id2>[0-9]+))",
        )
        .unwrap_or_else(|e| unreachable!("valid qobuz regex: {e}"))
    })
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
    if let Some(code) = trimmed.strip_prefix(ISRC_PREFIX) {
        let isrc = code.trim();
        return (!isrc.is_empty()).then(|| RouteKind::Isrc(isrc.to_owned()));
    }
    if let Some(seed) = trimmed.strip_prefix(REC_PREFIX) {
        let id = seed.trim();
        return (!id.is_empty()).then(|| RouteKind::Recommendations(id.to_owned()));
    }
    let caps = url_regex().captures(trimmed)?;
    let kind = caps.name("kind").or_else(|| caps.name("kind2"))?.as_str();
    let id = caps.name("id").or_else(|| caps.name("id2"))?.as_str().to_owned();
    match kind.to_ascii_lowercase().as_str() {
        "track" => Some(RouteKind::Track(id)),
        "album" => Some(RouteKind::Album(id)),
        "playlist" => Some(RouteKind::Playlist(id)),
        "artist" => Some(RouteKind::Artist(id)),
        _ => None,
    }
}
