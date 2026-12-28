use std::sync::OnceLock;

use regex::Regex;

pub(crate) struct TweetRoute {
    pub user: String,
    pub id: String,
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:(?:www\.|mobile\.)?(?:twitter|x)\.com)/)(?:(?P<user>[A-Za-z0-9_]+)|(?i-u:i/web))/status/(?P<id>[0-9]+)",
        )
        .unwrap_or_else(|e| unreachable!("valid twitter regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(crate) fn route(identifier: &str) -> Option<TweetRoute> {
    let caps = url_regex().captures(identifier.trim())?;
    let user = caps.name("user").map_or("i", |m| m.as_str()).to_owned();
    let id = caps.name("id")?.as_str().to_owned();
    Some(TweetRoute { user, id })
}
