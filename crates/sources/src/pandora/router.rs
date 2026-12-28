use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "pdsearch:";
const REC_PREFIX: &str = "pdrec:";

pub(crate) enum RouteKind {
    Search(String),
    Recommendations(String),
    Track(String),
    Album(String),
    Artist { id: String, all_songs: bool },
    Playlist(String),
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"https?://(?:www\.)?pandora\.com/(?:playlist/(?P<pl>PL:[0-9:]+)|artist/(?:[A-Za-z0-9_-]+/)*(?P<id>(?:TR|AL|AR)[A-Za-z0-9]+))",
        )
        .unwrap_or_else(|e| unreachable!("valid pandora regex: {e}"))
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
    if let Some(pl) = caps.name("pl") {
        return Some(RouteKind::Playlist(pl.as_str().to_owned()));
    }
    let id = caps.name("id")?.as_str().to_owned();
    if id.starts_with("TR") {
        Some(RouteKind::Track(id))
    } else if id.starts_with("AL") {
        Some(RouteKind::Album(id))
    } else if id.starts_with("AR") {
        Some(RouteKind::Artist { id, all_songs: trimmed.contains("/artist/all-songs/") })
    } else {
        None
    }
}
