use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "tdsearch:";
const REC_PREFIX: &str = "tdrec:";

pub(crate) enum RouteKind {
    Search(String),
    Recommendations(String),
    Track(String),
    Album(String),
    Playlist(String),
    Mix(String),
    Artist(String),
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:(?:https?://)?(?:(?:listen|www)\.)?tidal\.com/(?:browse/)?(?P<kind>album|track|playlist|mix|artist)/)(?P<id>[A-Za-z0-9\-]+)(?:[/?#].*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid tidal regex: {e}"))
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
    if let Some(seed) = trimmed.strip_prefix(REC_PREFIX) {
        let id = seed.trim();
        return (!id.is_empty()).then(|| RouteKind::Recommendations(id.to_owned()));
    }
    let caps = url_regex().captures(trimmed)?;
    let id = caps.name("id")?.as_str().to_owned();
    match caps.name("kind")?.as_str().to_ascii_lowercase().as_str() {
        "track" => Some(RouteKind::Track(id)),
        "album" => Some(RouteKind::Album(id)),
        "playlist" => Some(RouteKind::Playlist(id)),
        "mix" => Some(RouteKind::Mix(id)),
        "artist" => Some(RouteKind::Artist(id)),
        _ => None,
    }
}
