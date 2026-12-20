use std::sync::OnceLock;

use regex::Regex;

pub(crate) struct MediaRoute {
    pub kind: String,
    pub code: String,
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:www\.|m\.)?instagram\.com/)(?P<kind>(?i-u:p|reel|reels|tv))/(?P<code>[A-Za-z0-9_\-]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid instagram regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(crate) fn route(identifier: &str) -> Option<MediaRoute> {
    let caps = url_regex().captures(identifier.trim())?;
    let kind = caps.name("kind")?.as_str().to_ascii_lowercase();
    let code = caps.name("code")?.as_str().to_owned();
    Some(MediaRoute { kind, code })
}
