use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "amksearch:";

pub(crate) enum RouteKind {
    Search(String),
    Song { uploader: String, slug: String },
    Album { uploader: String, slug: String },
    Playlist { uploader: String, slug: String },
    Artist(String),
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:www\.)?audiomack\.com/)(?P<uploader>[A-Za-z0-9_\-.]+)(?:/(?P<kind>(?i-u:song|album|playlist))/(?P<slug>[A-Za-z0-9_\-.]+))?/?(?:\?.*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid audiomack regex: {e}"))
    })
}

fn is_reserved_root(seg: &str) -> bool {
    matches!(
        seg.to_ascii_lowercase().as_str(),
        "" | "song"
            | "album"
            | "playlist"
            | "trending"
            | "recent"
            | "browse"
            | "search"
            | "charts"
            | "top-songs"
            | "top-albums"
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
    let uploader = caps.name("uploader")?.as_str();
    if let (Some(kind), Some(slug)) = (caps.name("kind"), caps.name("slug")) {
        let u = uploader.to_owned();
        let s = slug.as_str().to_owned();
        return match kind.as_str().to_ascii_lowercase().as_str() {
            "song" => Some(RouteKind::Song { uploader: u, slug: s }),
            "album" => Some(RouteKind::Album { uploader: u, slug: s }),
            "playlist" => Some(RouteKind::Playlist { uploader: u, slug: s }),
            _ => None,
        };
    }
    (!is_reserved_root(uploader)).then(|| RouteKind::Artist(uploader.to_owned()))
}
