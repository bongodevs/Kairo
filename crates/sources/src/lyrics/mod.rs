mod lrclib;
mod youtube;

use std::sync::Arc;

use async_trait::async_trait;
use kairo_core::track::Track;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{LyricsConfig, canonical_lyrics_name};
use crate::deezer::DeezerSource;
use crate::source::SourceContext;
use crate::spotify::SpotifySource;
use crate::vkmusic::VkMusicSource;
use crate::yandexmusic::YandexMusicSource;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LyricsLine {
    pub timestamp: u64,
    pub duration: Option<u64>,
    pub line: String,
    pub plugin: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AudioLyrics {
    pub source_name: String,
    pub provider: Option<String>,
    pub text: Option<String>,
    pub lines: Option<Vec<LyricsLine>>,
    pub plugin: Map<String, Value>,
}

#[async_trait]
pub(crate) trait LyricsProvider: Send + Sync {
    fn name(&self) -> &'static str;
    async fn load_lyrics(
        &self,
        track: &Track,
        ctx: &SourceContext,
    ) -> Result<Option<AudioLyrics>, String>;
}

pub(crate) struct SourceLyricsHandles {
    pub spotify: Option<Arc<SpotifySource>>,
    pub deezer: Option<Arc<DeezerSource>>,
    pub yandexmusic: Option<Arc<YandexMusicSource>>,
    pub vkmusic: Option<Arc<VkMusicSource>>,
}

#[derive(Default)]
pub struct LyricsRegistry {
    providers: Vec<Arc<dyn LyricsProvider>>,
}

impl LyricsRegistry {
    pub(crate) fn build(
        cfg: &LyricsConfig,
        handles: SourceLyricsHandles,
        youtube: &SourceContext,
        lrclib: &SourceContext,
    ) -> Self {
        let mut providers: Vec<Arc<dyn LyricsProvider>> = Vec::new();
        if cfg.is_enabled("spotify")
            && let Some(src) = handles.spotify
            && src.has_sp_dc()
        {
            providers.push(Arc::new(SpotifyLyrics(src)));
        }
        if cfg.is_enabled("youtube") {
            providers.push(Arc::new(youtube::YoutubeLyrics::new(youtube.http().clone())));
        }
        if cfg.is_enabled("deezer")
            && let Some(src) = handles.deezer
        {
            providers.push(Arc::new(DeezerLyrics(src)));
        }
        if cfg.is_enabled("yandexmusic")
            && let Some(src) = handles.yandexmusic
        {
            providers.push(Arc::new(YandexLyrics(src)));
        }
        if cfg.is_enabled("vkmusic")
            && let Some(src) = handles.vkmusic
        {
            providers.push(Arc::new(VkLyrics(src)));
        }
        if cfg.is_enabled("lrclib") {
            providers.push(Arc::new(lrclib::LrcLibLyrics::new(lrclib.http().clone())));
        }
        providers.sort_by_key(|p| cfg.priority_index(p.name()));
        tracing::info!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "lyrics providers ready"
        );
        Self { providers }
    }

    #[must_use]
    pub fn provider_names(&self) -> Vec<&'static str> {
        self.providers.iter().map(|p| p.name()).collect()
    }

    pub async fn load_lyrics(
        &self,
        track: &Track,
        skip_track_source: bool,
        ctx: &SourceContext,
    ) -> Option<AudioLyrics> {
        let track_source =
            track.info().map(|i| canonical_lyrics_name(&i.source_name)).unwrap_or_default();
        let mut skipped_idx = None;
        if !skip_track_source
            && !track_source.is_empty()
            && let Some((idx, provider)) =
                self.providers.iter().enumerate().find(|(_, p)| p.name() == track_source)
        {
            skipped_idx = Some(idx);
            match provider.load_lyrics(track, ctx).await {
                Ok(Some(lyrics)) if has_content(&lyrics) => return Some(lyrics),
                Ok(_) => {}
                Err(err) => {
                    tracing::debug!(provider = provider.name(), %err, "track-source lyrics failed");
                }
            }
        }
        for (idx, provider) in self.providers.iter().enumerate() {
            if skipped_idx == Some(idx) {
                continue;
            }
            match provider.load_lyrics(track, ctx).await {
                Ok(Some(lyrics)) if has_content(&lyrics) => return Some(lyrics),
                Ok(_) => {}
                Err(err) => {
                    tracing::debug!(provider = provider.name(), %err, "lyrics fallback failed");
                }
            }
        }
        None
    }
}

fn has_content(lyrics: &AudioLyrics) -> bool {
    lyrics.lines.as_ref().is_some_and(|l| !l.is_empty())
        || lyrics.text.as_deref().is_some_and(|t| !t.trim().is_empty())
}

pub(crate) fn parse_lrc_lines(
    raw: &str,
    track_duration_ms: Option<u64>,
    fill_durations: bool,
    skip_empty: bool,
) -> (Option<String>, Vec<LyricsLine>) {
    let mut parsed: Vec<(u64, String)> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        let Some((tag, body)) = rest.split_once(']') else {
            continue;
        };
        let Some(ts_ms) = parse_lrc_timestamp(tag) else {
            continue;
        };
        let text = body.trim().to_owned();
        if skip_empty && text.is_empty() {
            continue;
        }
        parsed.push((ts_ms, text));
    }

    if parsed.is_empty() {
        return (None, Vec::new());
    }

    let mut all_text = String::new();
    let mut out = Vec::with_capacity(parsed.len());
    for i in 0..parsed.len() {
        let (ts, ref text) = parsed[i];
        let duration = if fill_durations {
            let next_ts = parsed
                .get(i + 1)
                .map_or_else(|| track_duration_ms.unwrap_or(ts), |(next, _)| *next);
            Some(next_ts.saturating_sub(ts))
        } else {
            None
        };
        if fill_durations && !text.is_empty() {
            if !all_text.is_empty() {
                all_text.push('\n');
            }
            all_text.push_str(text);
        }
        out.push(LyricsLine { timestamp: ts, duration, line: text.clone(), plugin: Map::new() });
    }

    let joined = (!all_text.is_empty()).then_some(all_text);
    (joined, out)
}

fn parse_lrc_timestamp(tag: &str) -> Option<u64> {
    let (min_raw, sec_raw) = tag.trim().split_once(':')?;
    let mins = min_raw.trim().parse::<u64>().ok()?;
    let secs_clean = sec_raw.trim().replace(':', ".");
    let secs = secs_clean.parse::<f64>().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let sub_ms = (secs * 1_000.0).round() as u64;
    Some(mins.saturating_mul(60_000).saturating_add(sub_ms))
}

struct SpotifyLyrics(Arc<SpotifySource>);

#[async_trait]
impl LyricsProvider for SpotifyLyrics {
    fn name(&self) -> &'static str {
        "spotify"
    }

    async fn load_lyrics(
        &self,
        track: &Track,
        _ctx: &SourceContext,
    ) -> Result<Option<AudioLyrics>, String> {
        let Some(info) = track.info() else {
            return Ok(None);
        };
        let track_id = if info.source_name == "spotify" {
            Some(info.identifier.clone())
        } else {
            self.0.find_track_id(&info.title, &info.author, info.isrc.as_deref()).await
        };
        let Some(id) = track_id else {
            return Ok(None);
        };
        self.0.get_lyrics(&id).await
    }
}

struct DeezerLyrics(Arc<DeezerSource>);

#[async_trait]
impl LyricsProvider for DeezerLyrics {
    fn name(&self) -> &'static str {
        "deezer"
    }

    async fn load_lyrics(
        &self,
        track: &Track,
        _ctx: &SourceContext,
    ) -> Result<Option<AudioLyrics>, String> {
        let Some(info) = track.info() else {
            return Ok(None);
        };
        let track_id = if info.source_name == "deezer" {
            Some(info.identifier.clone())
        } else {
            self.0.find_track_id(&info.title, &info.author, info.isrc.as_deref()).await
        };
        let Some(id) = track_id else {
            return Ok(None);
        };
        self.0.get_lyrics(&id).await
    }
}

struct YandexLyrics(Arc<YandexMusicSource>);

#[async_trait]
impl LyricsProvider for YandexLyrics {
    fn name(&self) -> &'static str {
        "yandexmusic"
    }

    async fn load_lyrics(
        &self,
        track: &Track,
        _ctx: &SourceContext,
    ) -> Result<Option<AudioLyrics>, String> {
        self.0.load_track_lyrics(track).await
    }
}

struct VkLyrics(Arc<VkMusicSource>);

#[async_trait]
impl LyricsProvider for VkLyrics {
    fn name(&self) -> &'static str {
        "vkmusic"
    }

    async fn load_lyrics(
        &self,
        track: &Track,
        _ctx: &SourceContext,
    ) -> Result<Option<AudioLyrics>, String> {
        self.0.load_track_lyrics(track).await
    }
}

#[cfg(test)]
mod tests {
    use super::parse_lrc_lines;

    #[test]
    fn lrc_parser_skips_metadata_and_computes_durations() {
        let raw = "[ti:Test]\n[00:01.50] First line\n[00:04.00] Second line\n";
        let (text, lines) = parse_lrc_lines(raw, Some(7_000), true, true);
        assert_eq!(text.as_deref(), Some("First line\nSecond line"));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].timestamp, 1_500);
        assert_eq!(lines[0].duration, Some(2_500));
        assert_eq!(lines[1].timestamp, 4_000);
        assert_eq!(lines[1].duration, Some(3_000));
    }
}
