use async_trait::async_trait;
use kairo_core::track::{Track, UNKNOWN_AUTHOR};
use serde_json::{Map, Value, json};

use super::{AudioLyrics, LyricsLine, LyricsProvider};
use crate::common::clean_opt;
use crate::source::SourceContext;

const YTM_SEARCH: &str = "https://music.youtube.com/youtubei/v1/search?prettyPrint=false";
const YTM_NEXT: &str = "https://music.youtube.com/youtubei/v1/next?prettyPrint=false";
const YTM_BROWSE: &str = "https://music.youtube.com/youtubei/v1/browse?prettyPrint=false";
const ONLY_TRACKS_PARAM: &str = "EgWKAQIIAWoMEAMQBBAJEAoQBRAV";

pub(crate) struct YoutubeLyrics {
    client: crate::outbound::MediaClient,
}

impl YoutubeLyrics {
    pub(crate) fn new(client: crate::outbound::MediaClient) -> Self {
        Self { client }
    }

    async fn post_ytm(&self, url: &str, body: Value) -> Result<Value, String> {
        let res = self
            .client
            .post(url)
            .header("Referer", "https://music.youtube.com/")
            .header("Origin", "https://music.youtube.com")
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("YouTube Music request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("YouTube Music returned HTTP {}", res.status()));
        }
        res.json::<Value>()
            .await
            .map_err(|e| format!("invalid YouTube Music JSON: {}", e.without_url()))
    }

    async fn search_video_id(&self, query: &str) -> Result<Option<String>, String> {
        let body = json!({
            "context": android_music_context(),
            "query": query,
            "params": ONLY_TRACKS_PARAM,
        });
        let val = self.post_ytm(YTM_SEARCH, body).await?;
        Ok(find_first_video_id(&val))
    }

    async fn fetch_lyrics(&self, video_id: &str) -> Result<Option<AudioLyrics>, String> {
        let next = self
            .post_ytm(
                YTM_NEXT,
                json!({
                    "context": android_music_context(),
                    "videoId": video_id,
                }),
            )
            .await?;
        let Some(browse_id) = find_lyrics_browse_id(&next) else {
            return Ok(None);
        };
        let browse = self
            .post_ytm(
                YTM_BROWSE,
                json!({
                    "context": android_music_context(),
                    "browseId": browse_id,
                }),
            )
            .await?;
        Ok(parse_browse_lyrics(&browse))
    }
}

#[async_trait]
impl LyricsProvider for YoutubeLyrics {
    fn name(&self) -> &'static str {
        "youtube"
    }

    async fn load_lyrics(
        &self,
        track: &Track,
        _ctx: &SourceContext,
    ) -> Result<Option<AudioLyrics>, String> {
        let Some(info) = track.info() else {
            return Ok(None);
        };
        let video_id = if info.source_name == "youtube" {
            Some(info.identifier.clone())
        } else if let Some(isrc) = info.isrc.as_deref().filter(|s| !s.trim().is_empty()) {
            self.search_video_id(isrc.trim()).await?
        } else {
            let q = if info.author.trim().is_empty() || info.author == UNKNOWN_AUTHOR {
                info.title.trim().to_owned()
            } else {
                format!("{} - {}", info.title.trim(), info.author.trim())
            };
            self.search_video_id(&q).await?
        };
        let Some(id) = video_id else {
            return Ok(None);
        };
        self.fetch_lyrics(&id).await
    }
}

fn android_music_context() -> Value {
    json!({
        "client": {
            "clientName": "ANDROID_MUSIC",
            "clientVersion": "6.42.52",
            "hl": "en",
            "gl": "US"
        }
    })
}

fn find_first_video_id(node: &Value) -> Option<String> {
    match node {
        Value::Object(map) => {
            if let Some(id) =
                map.get("watchEndpoint").and_then(|w| w.get("videoId")).and_then(Value::as_str)
                && !id.is_empty()
            {
                return Some(id.to_owned());
            }
            for child in map.values() {
                if let Some(found) = find_first_video_id(child) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_first_video_id),
        _ => None,
    }
}

fn find_lyrics_browse_id(node: &Value) -> Option<String> {
    match node {
        Value::Object(map) => {
            if let Some(id) =
                map.get("browseEndpoint").and_then(|b| b.get("browseId")).and_then(Value::as_str)
                && id.starts_with("MPLYt")
            {
                return Some(id.to_owned());
            }
            for child in map.values() {
                if let Some(found) = find_lyrics_browse_id(child) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_lyrics_browse_id),
        _ => None,
    }
}

fn parse_browse_lyrics(root: &Value) -> Option<AudioLyrics> {
    if let Some(timed) = find_object_key(root, "timedLyricsModel")
        && let Some(data) = timed.get("lyricsData")
    {
        let provider =
            clean_opt(data.get("sourceMessage").and_then(Value::as_str).map(str::to_owned));
        let mut lines = Vec::new();
        let mut text_parts = Vec::new();
        for item in data.get("lyrics").and_then(Value::as_array).into_iter().flatten() {
            let Some(line) = item.get("lyricLine").and_then(Value::as_str) else {
                continue;
            };
            let start = item
                .pointer("/cueRange/startTimeMilliseconds")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                .unwrap_or(0);
            let end = item
                .pointer("/cueRange/endTimeMilliseconds")
                .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                .unwrap_or(start);
            text_parts.push(line.to_owned());
            lines.push(LyricsLine {
                timestamp: start,
                duration: Some(end.saturating_sub(start)),
                line: line.to_owned(),
                plugin: Map::new(),
            });
        }
        if !lines.is_empty() {
            return Some(AudioLyrics {
                source_name: String::from("youtube"),
                provider,
                text: Some(text_parts.join("\n")),
                lines: Some(lines),
                plugin: Map::new(),
            });
        }
    }

    if let Some(shelf) = find_object_key(root, "musicDescriptionShelfRenderer") {
        let text = collect_runs(shelf.get("description"));
        let provider = collect_runs(shelf.get("footer"));
        if let Some(body) = clean_opt(text) {
            return Some(AudioLyrics {
                source_name: String::from("youtube"),
                provider: clean_opt(provider),
                text: Some(body),
                lines: None,
                plugin: Map::new(),
            });
        }
    }
    None
}

fn find_object_key<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    match node {
        Value::Object(map) => {
            if let Some(v) = map.get(key) {
                return Some(v);
            }
            map.values().find_map(|v| find_object_key(v, key))
        }
        Value::Array(arr) => arr.iter().find_map(|v| find_object_key(v, key)),
        _ => None,
    }
}

fn collect_runs(node: Option<&Value>) -> Option<String> {
    let runs = node?.get("runs")?.as_array()?;
    let joined: String =
        runs.iter().filter_map(|r| r.get("text").and_then(Value::as_str)).collect();
    (!joined.is_empty()).then_some(joined)
}
