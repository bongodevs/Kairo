use std::sync::OnceLock;

use regex::Regex;

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:(?:www\.|player\.)?vimeo\.com)/(?:video/)?)(?P<id>[0-9]+)(?:/(?P<hash>[A-Za-z0-9]+))?(?:[/?#].*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid vimeo regex: {e}"))
    })
}

pub(crate) fn matches(identifier: &str) -> bool {
    video_id(identifier).is_some()
}

pub(crate) fn video_id(identifier: &str) -> Option<(String, Option<String>)> {
    let caps = url_regex().captures(identifier.trim())?;
    let id = caps.name("id")?.as_str().to_owned();
    let hash = caps.name("hash").map(|m| m.as_str().to_owned());
    Some((id, hash))
}
