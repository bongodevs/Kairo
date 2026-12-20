use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "amsearch:";
const PREVIEW_PREFIX: &str = "amprev:";

pub(crate) enum RouteKind {
    Search(String),
    Song { id: String, country: Option<String> },
    Album { id: String, country: Option<String> },
    Playlist { id: String, country: Option<String> },
    Artist { id: String, country: Option<String> },
}

pub(crate) struct Route {
    pub preview: bool,
    pub kind: RouteKind,
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:(?:https?://)?(?:www\.)?music\.apple\.com/(?:(?P<country>[a-z]{2})/)?(?P<kind>album|playlist|artist|song))(?:/[^/?#]+)?/(?P<id>[A-Za-z0-9\-.]+)(?:\?i=(?P<track_id>[0-9]+))?",
        )
        .unwrap_or_else(|e| unreachable!("valid applemusic regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(crate) fn route(identifier: &str) -> Option<Route> {
    let trimmed = identifier.trim();
    let (body, preview) = match trimmed.strip_prefix(PREVIEW_PREFIX) {
        Some(rest) => (rest.trim(), true),
        None => (trimmed, false),
    };
    if let Some(query) = body.strip_prefix(SEARCH_PREFIX) {
        let q = query.trim();
        return (!q.is_empty()).then(|| Route { preview, kind: RouteKind::Search(q.to_owned()) });
    }
    let caps = url_regex().captures(body)?;
    let country = caps.name("country").map(|m| m.as_str().to_ascii_lowercase());
    let id = caps.name("id")?.as_str().to_owned();
    let kind_str = caps.name("kind")?.as_str();
    let kind = match kind_str.to_ascii_lowercase().as_str() {
        "song" => RouteKind::Song { id, country },
        "album" => match caps.name("track_id") {
            Some(tid) => RouteKind::Song { id: tid.as_str().to_owned(), country },
            None => RouteKind::Album { id, country },
        },
        "playlist" => RouteKind::Playlist { id, country },
        "artist" => RouteKind::Artist { id, country },
        _ => return None,
    };
    Some(Route { preview, kind })
}
