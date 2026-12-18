use std::sync::LazyLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "gnsearch:";

static GAANA_URL_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^https?://(?:www\.)?gaana\.com/(song|album|playlist|artist)/([A-Za-z0-9_-]+)(?:[/?#].*)?$",
    )
    .ok()
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RouteKind {
    Search(String),
    Song(String),
    Album(String),
    Playlist(String),
    Artist(String),
}

pub(crate) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(crate) fn route(identifier: &str) -> Option<RouteKind> {
    let trimmed = identifier.trim();
    if let Some(query) = trimmed.strip_prefix(SEARCH_PREFIX) {
        let query = query.trim();
        return (!query.is_empty()).then(|| RouteKind::Search(query.to_owned()));
    }
    let captures = GAANA_URL_RE.as_ref()?.captures(trimmed)?;
    let kind = captures.get(1)?.as_str();
    let id = captures.get(2)?.as_str().to_owned();
    match kind {
        "song" => Some(RouteKind::Song(id)),
        "album" => Some(RouteKind::Album(id)),
        "playlist" => Some(RouteKind::Playlist(id)),
        "artist" => Some(RouteKind::Artist(id)),
        _ => None,
    }
}
