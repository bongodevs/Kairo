use std::sync::OnceLock;

use regex::Regex;

pub(crate) struct PostRoute {
    pub channel: String,
    pub msg_id: String,
}

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:t\.me|telegram\.me)/)(?:(?i-u:s)/)?(?P<channel>[A-Za-z0-9_]+)/(?P<id>[0-9]+)(?:[/?#].*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid telegram regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(crate) fn route(identifier: &str) -> Option<PostRoute> {
    let caps = url_regex().captures(identifier.trim())?;
    let channel = caps.name("channel")?.as_str().to_owned();
    let msg_id = caps.name("id")?.as_str().to_owned();
    Some(PostRoute { channel, msg_id })
}
