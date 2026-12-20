use std::sync::LazyLock;

use regex::Regex;

const SEARCH_PREFIX: &str = "ytsearch:";
const MUSIC_SEARCH_PREFIX: &str = "ytmsearch:";

const PROTOCOL: &str = "(?:https?://)?";
const DOMAIN: &str = r"(?:(?:www\.|m\.|music\.)?youtube\.com|(?:www\.)?youtube-nocookie\.com)";
const SHORT_DOMAIN: &str = r"(?:www\.)?youtu\.be";

static VIDEO_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_-]{11}$").unwrap_or_else(|_| unreachable!()));
static PLAYLIST_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:PL|UU|OLAK5uy_)[a-zA-Z0-9_-]+$").unwrap_or_else(|_| unreachable!())
});
static MAIN_DOMAIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("^{PROTOCOL}{DOMAIN}/.*")).unwrap_or_else(|_| unreachable!())
});
static SHORT_HAND_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("^{PROTOCOL}(?:{DOMAIN}/(?:live|embed|shorts)|{SHORT_DOMAIN})/.+"))
        .unwrap_or_else(|_| unreachable!())
});

pub fn matches(
    identifier: &str,
    allow_search: bool,
    allow_direct_video_ids: bool,
    allow_direct_playlist_ids: bool,
) -> bool {
    let input = identifier.trim();
    if input.is_empty() {
        return false;
    }
    if input.starts_with(SEARCH_PREFIX) || input.starts_with(MUSIC_SEARCH_PREFIX) {
        return allow_search;
    }
    if MAIN_DOMAIN_RE.is_match(input) || SHORT_HAND_RE.is_match(input) {
        return true;
    }
    if allow_direct_video_ids && VIDEO_ID_RE.is_match(input) {
        return true;
    }
    allow_direct_playlist_ids && PLAYLIST_ID_RE.is_match(input)
}
