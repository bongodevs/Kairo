use async_trait::async_trait;
use kairo_core::track::{Track, UNKNOWN_AUTHOR};
use serde_json::{Map, Value};

use super::{AudioLyrics, LyricsProvider, parse_lrc_lines};
use crate::common::{clean_opt, encode_uri_component};
use crate::source::SourceContext;

const API_BASE: &str = "https://lrclib.net/api/search";
const USER_AGENT: &str =
    concat!("Kairo/", env!("CARGO_PKG_VERSION"), " (https://github.com/bongodevs/Kairo)");

pub(crate) struct LrcLibLyrics {
    client: crate::outbound::MediaClient,
}

impl LrcLibLyrics {
    pub(crate) fn new(client: crate::outbound::MediaClient) -> Self {
        Self { client }
    }

    async fn query_api(&self, qs: &str) -> Result<Vec<Value>, String> {
        let res = self
            .client
            .get(format!("{API_BASE}?{qs}"))
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("LRCLIB request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(Vec::new());
        }
        if !res.status().is_success() {
            return Err(format!("LRCLIB returned HTTP {}", res.status()));
        }
        res.json::<Vec<Value>>().await.map_err(|e| format!("invalid LRCLIB JSON: {e}"))
    }
}

#[async_trait]
impl LyricsProvider for LrcLibLyrics {
    fn name(&self) -> &'static str {
        "lrclib"
    }

    async fn load_lyrics(
        &self,
        track: &Track,
        _ctx: &SourceContext,
    ) -> Result<Option<AudioLyrics>, String> {
        let Some(info) = track.info() else {
            return Ok(None);
        };
        let title = info.title.trim();
        if title.is_empty() {
            return Ok(None);
        }
        let author = info.author.trim();
        let has_author = !author.is_empty() && author != UNKNOWN_AUTHOR;

        let mut qs = format!("track_name={}", encode_uri_component(title));
        if has_author {
            qs.push_str("&artist_name=");
            qs.push_str(&encode_uri_component(author));
        }
        let mut items = self.query_api(&qs).await?;
        if items.is_empty() && has_author {
            let fallback_q = format!("{title} {author}");
            items = self.query_api(&format!("q={}", encode_uri_component(&fallback_q))).await?;
        }

        let picked = items
            .iter()
            .find(|item| {
                item.get("syncedLyrics")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
            })
            .or_else(|| items.first());
        let Some(first) = picked else {
            return Ok(None);
        };

        let plain = clean_opt(first.get("plainLyrics").and_then(Value::as_str).map(str::to_owned));
        let synced = first.get("syncedLyrics").and_then(Value::as_str).unwrap_or("");
        let (_, lines) = parse_lrc_lines(synced, None, false, false);
        if plain.is_none() && lines.is_empty() {
            return Ok(None);
        }

        Ok(Some(AudioLyrics {
            source_name: String::from("LRCLIB"),
            provider: Some(String::from("LRCLIB")),
            text: plain,
            lines: (!lines.is_empty()).then_some(lines),
            plugin: Map::new(),
        }))
    }
}
