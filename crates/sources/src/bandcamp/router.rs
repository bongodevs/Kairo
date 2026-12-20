use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "bcsearch:";

pub(crate) enum RouteKind {
    Search(String),
    Track { base_url: String, url: String },
    Album { base_url: String, url: String },
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?P<base>(?i-u:https?://)(?:[^./?#]+\.)?(?i-u:bandcamp\.com))/(?P<kind>(?i-u:track|album))/(?P<slug>[A-Za-z0-9\-_]+)/?(?:\?.*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid bandcamp regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str, allow_search: bool) -> bool {
    route(identifier, allow_search).is_some()
}

pub(crate) fn route(identifier: &str, allow_search: bool) -> Option<RouteKind> {
    let trimmed = identifier.trim();
    if let Some(q) = trimmed.strip_prefix(SEARCH_PREFIX) {
        if !allow_search {
            return None;
        }
        let query = q.trim();
        return (!query.is_empty()).then(|| RouteKind::Search(query.to_owned()));
    }
    let caps = url_regex().captures(trimmed)?;
    let base_url = caps.name("base")?.as_str().to_owned();
    let kind = caps.name("kind")?.as_str();
    let clean_url = trimmed.split('#').next().unwrap_or(trimmed).to_owned();
    if kind.eq_ignore_ascii_case("album") {
        Some(RouteKind::Album { base_url, url: clean_url })
    } else {
        Some(RouteKind::Track { base_url, url: clean_url })
    }
}
