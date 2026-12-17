use std::sync::LazyLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "spsearch:";
const RECOMMENDATIONS_PREFIX: &str = "sprec:";
const PREVIEW_PREFIX: &str = "spprev:";

static SPOTIFY_URL_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^https?://(?:www\.)?open\.spotify\.com/(?:intl-[a-zA-Z-]+/)?(?:user/[a-zA-Z0-9_-]+/)?(track|album|playlist|artist)/([a-zA-Z0-9_-]+)",
    )
    .ok()
});

static SHARE_URL_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^https?://(?:open\.spotify\.com/s|spotify\.link)/[a-zA-Z0-9_-]+").ok()
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RouteKind {
    Search(String),
    Recommendations(String),
    ShareUrl(String),
    Track(String),
    Album(String),
    Playlist(String),
    Artist(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Route {
    pub(crate) kind: RouteKind,
    pub(crate) preview: bool,
}

pub(crate) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(crate) fn route(identifier: &str) -> Option<Route> {
    let trimmed = identifier.trim();
    if let Some(rest) = trimmed.strip_prefix(PREVIEW_PREFIX) {
        return route_inner(rest.trim()).map(|kind| Route { kind, preview: true });
    }
    route_inner(trimmed).map(|kind| Route { kind, preview: false })
}

fn route_inner(input: &str) -> Option<RouteKind> {
    if let Some(query) = input.strip_prefix(SEARCH_PREFIX) {
        let query = query.trim();
        return (!query.is_empty()).then(|| RouteKind::Search(query.to_owned()));
    }
    if let Some(seed) = input.strip_prefix(RECOMMENDATIONS_PREFIX) {
        let id = seed.trim().strip_prefix("spotify:track:").unwrap_or(seed.trim());
        return (!id.is_empty()).then(|| RouteKind::Recommendations(id.to_owned()));
    }
    if let Some(id) = input.strip_prefix("spotify:track:") {
        return (!id.is_empty()).then(|| RouteKind::Track(id.to_owned()));
    }
    if let Some(id) = input.strip_prefix("spotify:album:") {
        return (!id.is_empty()).then(|| RouteKind::Album(id.to_owned()));
    }
    if let Some(id) = input.strip_prefix("spotify:playlist:") {
        return (!id.is_empty()).then(|| RouteKind::Playlist(id.to_owned()));
    }
    if let Some(id) = input.strip_prefix("spotify:artist:") {
        return (!id.is_empty()).then(|| RouteKind::Artist(id.to_owned()));
    }
    if SHARE_URL_RE.as_ref().is_some_and(|re| re.is_match(input)) {
        return Some(RouteKind::ShareUrl(input.to_owned()));
    }
    let captures = SPOTIFY_URL_RE.as_ref()?.captures(input)?;
    let kind = captures.get(1)?.as_str();
    let id = captures.get(2)?.as_str().to_owned();
    match kind {
        "track" => Some(RouteKind::Track(id)),
        "album" => Some(RouteKind::Album(id)),
        "playlist" => Some(RouteKind::Playlist(id)),
        "artist" => Some(RouteKind::Artist(id)),
        _ => None,
    }
}
