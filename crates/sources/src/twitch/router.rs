use std::sync::OnceLock;

use regex::Regex;

fn url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"^(?i-u:https?://(?:www\.|go\.|m\.)?twitch\.tv/)(?P<channel>[A-Za-z0-9_]+)(?:[/?#].*)?$",
        )
        .unwrap_or_else(|e| unreachable!("valid twitch regex: {e}"))
    })
}

fn is_reserved(channel: &str) -> bool {
    matches!(
        channel.to_ascii_lowercase().as_str(),
        "" | "directory"
            | "videos"
            | "downloads"
            | "jobs"
            | "settings"
            | "subscriptions"
            | "wallet"
            | "inventory"
            | "drops"
            | "p"
            | "u"
            | "popout"
            | "moderator"
    )
}

pub(crate) fn matches(identifier: &str) -> bool {
    channel_from_url(identifier).is_some()
}

pub(crate) fn channel_from_url(identifier: &str) -> Option<String> {
    let trimmed = identifier.trim();
    let caps = url_regex().captures(trimmed)?;
    let channel = caps.name("channel")?.as_str().to_ascii_lowercase();
    (!is_reserved(&channel)).then_some(channel)
}
