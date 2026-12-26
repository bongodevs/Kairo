use std::sync::OnceLock;

use regex::Regex;

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:(?:www\.|sp\.)?nicovideo\.jp/watch/|nico\.ms/))(?P<id>(?:[a-z]{2})?[0-9]+)(?:[/?#].*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid nico regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str) -> bool {
    video_id(identifier).is_some()
}

pub(crate) fn video_id(identifier: &str) -> Option<String> {
    url_regex().captures(identifier.trim())?.name("id").map(|m| m.as_str().to_owned())
}
