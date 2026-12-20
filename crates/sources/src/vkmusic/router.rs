use std::sync::OnceLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "vksearch:";
const REC_PREFIX: &str = "vkrec:";

pub(crate) enum RouteKind {
    Search(String),
    Recommendations(String),
    Track(String),
    Playlist { owner: String, id: String, access_key: Option<String> },
    Artist(String),
}

fn playlist_header_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:https?://)?(?:www\.)?vk\.(?:com|ru)/audios[0-9]+\?q=[^&]+&z=audio_playlist(?P<owner>-?[A-Za-z0-9]+)_(?P<id>-?[A-Za-z0-9]+)(?:_(?P<access>[^/?#&]+))?",
        )
        .unwrap_or_else(|e| unreachable!("valid vk header regex: {e}"))
    })
}

fn playlist_type_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:https?://)?(?:www\.)?vk\.(?:com|ru)/music/(?:playlist|album)/(?P<owner>-?[A-Za-z0-9]+)_(?P<id>-?[A-Za-z0-9]+)(?:_(?P<access>[^/?#]+))?",
        )
        .unwrap_or_else(|e| unreachable!("valid vk playlist regex: {e}"))
    })
}

fn track_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?:https?://)?(?:www\.)?vk\.(?:com|ru)/audio(?P<owner>-?[0-9]+)_(?P<id>-?[0-9]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid vk track regex: {e}"))
    })
}

fn artist_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:https?://)?(?:www\.)?vk\.(?:com|ru)/artist/(?P<id>[^/?#]+)")
            .unwrap_or_else(|e| unreachable!("valid vk artist regex: {e}"))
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
    if let Some(caps) = playlist_header_regex()
        .captures(trimmed)
        .or_else(|| playlist_type_regex().captures(trimmed))
    {
        return Some(RouteKind::Playlist {
            owner: caps.name("owner")?.as_str().to_owned(),
            id: caps.name("id")?.as_str().to_owned(),
            access_key: caps.name("access").map(|m| m.as_str().to_owned()),
        });
    }
    if let Some(caps) = track_regex().captures(trimmed) {
        return Some(RouteKind::Track(format!(
            "{}_{}",
            caps.name("owner")?.as_str(),
            caps.name("id")?.as_str()
        )));
    }
    if let Some(caps) = artist_regex().captures(trimmed) {
        return Some(RouteKind::Artist(caps.name("id")?.as_str().to_owned()));
    }
    None
}
