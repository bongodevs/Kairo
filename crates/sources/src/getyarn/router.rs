use std::sync::OnceLock;

use regex::Regex;

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:www\.)?getyarn\.io/yarn-clip/)(?P<id>[A-Za-z0-9_-]+)(?:[/?#].*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid getyarn regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str) -> bool {
    clip_id(identifier).is_some()
}

pub(crate) fn clip_id(identifier: &str) -> Option<String> {
    url_regex().captures(identifier.trim())?.name("id").map(|m| m.as_str().to_owned())
}
