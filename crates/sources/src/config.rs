use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Shared `[sources.<name>]` settings reused by every provider backend.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderConfig {
    pub enabled: bool,
    pub playlist_load_limit: usize,
    pub album_load_limit: usize,
    #[serde(alias = "artistTopTracks")]
    pub artist_load_limit: usize,
    pub mirrors: Vec<String>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            playlist_load_limit: 6,
            album_load_limit: 6,
            artist_load_limit: 20,
            mirrors: Vec::new(),
        }
    }
}

/// Empty options placeholder for providers that only use `ProviderConfig`.
#[derive(Debug, Default, Deserialize)]
pub struct NoOptions {}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SourcesConfig {
    /// Default ordered mirror query templates (`%ISRC%`, `%QUERY%`, `%TITLE%`, `%AUTHOR%`).
    pub mirrors: Vec<String>,
    /// Per-provider config tables (`[sources.<name>]`), parsed via `provider`.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl std::fmt::Debug for SourcesConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourcesConfig").field("sources", &self.extra.keys()).finish_non_exhaustive()
    }
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self {
            mirrors: vec![
                String::from("ytsearch:\"%ISRC%\""),
                String::from("ytsearch:%QUERY%"),
                String::from("jssearch:%QUERY%"),
            ],
            extra: BTreeMap::new(),
        }
    }
}

impl SourcesConfig {
    /// Parses `[sources.<name>]` into shared `ProviderConfig` plus provider-specific options `T`.
    /// Returns `None` if `[sources.<name>].enabled` is `false`.
    #[must_use]
    pub fn provider<T: DeserializeOwned + Default>(
        &self,
        name: &str,
    ) -> Option<(ProviderConfig, T)> {
        let mut common = ProviderConfig::default();
        let mut opts = T::default();
        if let Some(value) = self.extra.get(name) {
            match serde_json::from_value::<ProviderConfig>(value.clone()) {
                Ok(parsed) => common = parsed,
                Err(err) => tracing::warn!(source = name, %err, "invalid common source config"),
            }
            match serde_json::from_value::<T>(value.clone()) {
                Ok(parsed) => opts = parsed,
                Err(err) => tracing::warn!(source = name, %err, "invalid source options"),
            }
        }
        if !common.enabled {
            return None;
        }
        if common.mirrors.is_empty() {
            common.mirrors.clone_from(&self.mirrors);
        }
        Some((common, opts))
    }
}

/// Enable/disable flags from `[kairo.sources]`. Any unmentioned built-in except `local` defaults on.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct AudioSourcesConfig(BTreeMap<String, bool>);

impl AudioSourcesConfig {
    #[must_use]
    pub fn is_enabled(&self, name: &str) -> bool {
        self.0.get(name).copied().unwrap_or(name != "local")
    }
}

/// `[lyrics]` configuration controlling provider enablement and fallback order.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LyricsConfig {
    /// Priority order from highest to lowest when `skipTrackSource=true` or track-source misses.
    pub sources: Vec<String>,
    /// Per-provider enable flags (`[lyrics.providers]`). Missing entries default to `true`.
    pub providers: BTreeMap<String, bool>,
}

impl Default for LyricsConfig {
    fn default() -> Self {
        Self {
            sources: vec![
                String::from("spotify"),
                String::from("youtube"),
                String::from("deezer"),
                String::from("yandexmusic"),
                String::from("vkmusic"),
                String::from("lrclib"),
            ],
            providers: BTreeMap::new(),
        }
    }
}

impl LyricsConfig {
    #[must_use]
    pub fn is_enabled(&self, name: &str) -> bool {
        let canonical = canonical_lyrics_name(name);
        self.providers
            .iter()
            .find(|(k, _)| canonical_lyrics_name(k) == canonical)
            .is_none_or(|(_, &v)| v)
    }

    #[must_use]
    pub fn priority_index(&self, name: &str) -> usize {
        let canonical = canonical_lyrics_name(name);
        self.sources
            .iter()
            .position(|entry| canonical_lyrics_name(entry) == canonical)
            .unwrap_or(usize::MAX)
    }
}

#[must_use]
pub fn canonical_lyrics_name(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "lrclib" | "lrc_lib" | "lrc-lib" => String::from("lrclib"),
        "yandexmusic" | "yandex_music" | "yandex-music" => String::from("yandexmusic"),
        "vkmusic" | "vk_music" | "vk-music" => String::from("vkmusic"),
        other => other.to_owned(),
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{provider} config invalid: {reason}")]
pub struct SourceConfigError {
    pub provider: &'static str,
    pub reason: &'static str,
}

impl SourceConfigError {
    #[must_use]
    pub const fn new(provider: &'static str, reason: &'static str) -> Self {
        Self { provider, reason }
    }
}
