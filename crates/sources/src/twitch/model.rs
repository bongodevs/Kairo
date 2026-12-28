pub(crate) const SOURCE: &str = "twitch";
pub(crate) const TWITCH_URL: &str = "https://www.twitch.tv";
pub(crate) const GQL_URL: &str = "https://gql.twitch.tv/gql";
pub(crate) const USHER_BASE: &str = "https://usher.ttvnw.net/api/channel/hls";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

pub(crate) const METADATA_HASH: &str =
    "ad022ca32220d5523d03a23cbcb5beaa1e0999889c1f8f78f9f2520dafb5cae6";

pub(crate) fn preview_thumbnail(channel: &str) -> String {
    format!("https://static-cdn.jtvnw.net/previews-ttv/live_user_{channel}-440x248.jpg")
}

pub(crate) fn extract_between<'a>(haystack: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let after = haystack.split_once(start)?.1;
    after.split_once(end).map(|(body, _)| body)
}

/// Parses an HLS master playlist and returns the `audio_only` variant URL when present,
/// otherwise falling back to the lowest-bandwidth or last media playlist URL.
pub(crate) fn pick_stream_playlist_url(m3u8: &str) -> Option<String> {
    let mut audio_only_mode = false;
    let mut last_url: Option<String> = None;

    for raw in m3u8.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            audio_only_mode = line.contains("audio_only");
            continue;
        }
        if audio_only_mode {
            return Some(line.to_owned());
        }
        last_url = Some(line.to_owned());
    }
    last_url
}
