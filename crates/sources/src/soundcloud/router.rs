use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "scsearch:";

pub(crate) enum RouteKind {
    Search { query: String, offset: usize, limit: usize },
    ShortLink { url: String, use_head: bool },
    Likes { user: String, url: String },
    ResolveUrl(String),
}

fn indexed_search_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^scsearch\[([0-9]{1,9}),([0-9]{1,9})\]:[ \t]*(.+?)[ \t]*$")
            .unwrap_or_else(|e| unreachable!("valid sc indexed search regex: {e}"))
    })
}

fn mobile_short_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:https?://)?soundcloud\.app\.goo\.gl/[A-Za-z0-9\-_]+/?(?:\?.*)?$")
            .unwrap_or_else(|e| unreachable!("valid sc mobile regex: {e}"))
    })
}

fn on_short_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^https?://on\.soundcloud\.com/[A-Za-z0-9\-_]+/?(?:\?.*)?$")
            .unwrap_or_else(|e| unreachable!("valid sc short regex: {e}"))
    })
}

fn likes_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:https?://)?(?:www\.|m\.)?soundcloud\.com/([A-Za-z0-9\-_]+)/likes/?(?:\?.*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid sc likes regex: {e}"))
    })
}

fn resource_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:https?://)?(?:www\.|m\.)?soundcloud\.com/[A-Za-z0-9\-_:]+/(?:sets/)?[A-Za-z0-9\-_:]+(?:/[A-Za-z0-9\-_:]+)?(?:\?.*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid sc resource regex: {e}"))
    })
}

pub(crate) fn non_mobile_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("https://m.") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://m.") {
        format!("http://{rest}")
    } else if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        format!("https://{}", trimmed.strip_prefix("m.").unwrap_or(trimmed))
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn matches(identifier: &str, allow_search: bool) -> bool {
    route(identifier, allow_search).is_some()
}

pub(crate) fn route(identifier: &str, allow_search: bool) -> Option<RouteKind> {
    let trimmed = identifier.trim();
    if let Some(caps) = indexed_search_regex().captures(trimmed) {
        if !allow_search {
            return None;
        }
        let offset = caps.get(1)?.as_str().parse().ok()?;
        let limit = caps.get(2)?.as_str().parse::<usize>().ok()?.clamp(1, 200);
        let query = caps.get(3)?.as_str().trim().to_owned();
        return (!query.is_empty()).then_some(RouteKind::Search { query, offset, limit });
    }
    if let Some(q) = trimmed.strip_prefix(SEARCH_PREFIX) {
        if !allow_search {
            return None;
        }
        let query = q.trim();
        return (!query.is_empty()).then(|| RouteKind::Search {
            query: query.to_owned(),
            offset: 0,
            limit: 10,
        });
    }
    if mobile_short_regex().is_match(trimmed) {
        return Some(RouteKind::ShortLink { url: non_mobile_url(trimmed), use_head: false });
    }
    if on_short_regex().is_match(trimmed) {
        return Some(RouteKind::ShortLink { url: trimmed.to_owned(), use_head: true });
    }
    if let Some(caps) = likes_regex().captures(trimmed) {
        let user = caps.get(1)?.as_str().to_owned();
        return Some(RouteKind::Likes { user, url: non_mobile_url(trimmed) });
    }
    if resource_regex().is_match(trimmed) {
        return Some(RouteKind::ResolveUrl(non_mobile_url(trimmed)));
    }
    None
}
