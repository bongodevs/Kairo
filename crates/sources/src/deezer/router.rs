use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "dzsearch:";
const ISRC_PREFIX: &str = "dzisrc:";
const PREVIEW_PREFIX: &str = "dzprev:";
const REC_PREFIX: &str = "dzrec:";
const SHARE_PREFIX_A: &str = "https://deezer.page.link/";
const SHARE_PREFIX_B: &str = "https://link.deezer.com/";

pub(crate) enum RouteKind {
    Search(String),
    Isrc(String),
    Recommendations(RecSeed),
    Share(String),
    Track(String),
    Album(String),
    Playlist(String),
    Artist(String),
}

pub(crate) enum RecSeed {
    Artist(String),
    Track(String),
}

pub(crate) struct Route {
    pub preview: bool,
    pub kind: RouteKind,
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i-u)^(?:https?://)?(?:www\.)?deezer\.com/(?:[a-z]{2}/)?(?P<kind>track|album|playlist|artist)/(?P<id>[0-9]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid deezer regex: {e}"))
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
    if let Some(q) = body.strip_prefix(SEARCH_PREFIX) {
        let query = q.trim();
        return (!query.is_empty())
            .then(|| Route { preview, kind: RouteKind::Search(query.to_owned()) });
    }
    if let Some(code) = body.strip_prefix(ISRC_PREFIX) {
        let isrc = code.trim();
        return (!isrc.is_empty())
            .then(|| Route { preview, kind: RouteKind::Isrc(isrc.to_owned()) });
    }
    if let Some(seed) = body.strip_prefix(REC_PREFIX) {
        let s = seed.trim();
        if s.is_empty() {
            return None;
        }
        let rec = if let Some(aid) = s.strip_prefix("artist=") {
            RecSeed::Artist(aid.trim().to_owned())
        } else {
            RecSeed::Track(s.strip_prefix("track=").unwrap_or(s).trim().to_owned())
        };
        return Some(Route { preview, kind: RouteKind::Recommendations(rec) });
    }
    if body.starts_with(SHARE_PREFIX_A) || body.starts_with(SHARE_PREFIX_B) {
        return Some(Route { preview, kind: RouteKind::Share(body.to_owned()) });
    }
    let caps = url_regex().captures(body)?;
    let id = caps.name("id")?.as_str().to_owned();
    let kind = match caps.name("kind")?.as_str().to_ascii_lowercase().as_str() {
        "track" => RouteKind::Track(id),
        "album" => RouteKind::Album(id),
        "playlist" => RouteKind::Playlist(id),
        "artist" => RouteKind::Artist(id),
        _ => return None,
    };
    Some(Route { preview, kind })
}
