use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "ymsearch:";
const REC_PREFIX: &str = "ymrec:";

pub(crate) enum RouteKind {
    Search(String),
    Recommendations(String),
    Track { id: String, domain: String },
    Album { id: String, domain: String },
    Artist { id: String, domain: String },
    PlaylistUser { user: String, kind: String, domain: String },
    PlaylistUuid { uuid: String, domain: String },
}

fn main_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:https?://)?music\.yandex\.(?P<domain>ru|com|kz|by)/(?P<type1>artist|album|track)/(?P<id1>[0-9]+)(?:/(?P<type2>track)/(?P<id2>[0-9]+))?/?",
        )
        .unwrap_or_else(|e| unreachable!("valid yandex main regex: {e}"))
    })
}

fn playlist_user_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:https?://)?music\.yandex\.(?P<domain>ru|com|kz|by)/users/(?P<user>[0-9A-Za-z@.\-]+)/playlists/(?P<kind>[0-9]+)/?",
        )
        .unwrap_or_else(|e| unreachable!("valid yandex playlist regex: {e}"))
    })
}

fn playlist_uuid_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:https?://)?music\.yandex\.(?P<domain>ru|com|kz|by)/playlists/(?P<uuid>[0-9A-Za-z\-.]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid yandex uuid regex: {e}"))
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
        return (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| RouteKind::Recommendations(id.to_owned()));
    }
    if let Some(caps) = main_regex().captures(trimmed) {
        let domain = caps.name("domain")?.as_str().to_owned();
        let id1 = caps.name("id1")?.as_str().to_owned();
        return match caps.name("type1")?.as_str() {
            "album" => match caps.name("id2") {
                Some(id2) => Some(RouteKind::Track { id: id2.as_str().to_owned(), domain }),
                None => Some(RouteKind::Album { id: id1, domain }),
            },
            "artist" => Some(RouteKind::Artist { id: id1, domain }),
            "track" => Some(RouteKind::Track { id: id1, domain }),
            _ => None,
        };
    }
    if let Some(caps) = playlist_user_regex().captures(trimmed) {
        return Some(RouteKind::PlaylistUser {
            domain: caps.name("domain")?.as_str().to_owned(),
            user: caps.name("user")?.as_str().to_owned(),
            kind: caps.name("kind")?.as_str().to_owned(),
        });
    }
    if let Some(caps) = playlist_uuid_regex().captures(trimmed) {
        return Some(RouteKind::PlaylistUuid {
            domain: caps.name("domain")?.as_str().to_owned(),
            uuid: caps.name("uuid")?.as_str().to_owned(),
        });
    }
    None
}
