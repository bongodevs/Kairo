use std::sync::OnceLock;

use regex::Regex;

use super::region::Region;

const SEARCH_PREFIX: &str = "azsearch:";

pub(crate) enum RouteKind {
    Search(String),
    Track { id: String, region: Option<Region> },
    Album { id: String, region: Option<Region> },
    Playlist { id: String, region: Option<Region> },
    Artist { id: String, region: Option<Region> },
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i-u)^https?://(?:www\.)?music\.amazon\.[a-z.]+/(?P<kind>tracks|albums|playlists|artists)/(?P<id>[A-Za-z0-9\-_]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid amazonmusic regex: {e}"))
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
    let caps = url_regex().captures(trimmed)?;
    let id = caps.name("id")?.as_str().to_owned();
    let region = Region::from_url(trimmed);
    match caps.name("kind")?.as_str().to_ascii_lowercase().as_str() {
        "tracks" => Some(RouteKind::Track { id, region }),
        "albums" => Some(RouteKind::Album { id, region }),
        "playlists" => Some(RouteKind::Playlist { id, region }),
        "artists" => Some(RouteKind::Artist { id, region }),
        _ => None,
    }
}
