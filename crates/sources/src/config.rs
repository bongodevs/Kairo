use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const DEFAULT_ENABLED_SOURCES: &[(&str, bool)] =
    &[("jiosaavn", true), ("spotify", true), ("local", false), ("http", true)];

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

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SourcesConfig {
    /// Default ordered mirror query templates (`%ISRC%`, `%QUERY%`, `%TITLE%`, `%AUTHOR%`).
    pub mirrors: Vec<String>,
    /// Per-provider config tables (`[sources.<name>]`), parsed via `provider`.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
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

/// Enable/disable flags from `[lavalink.server.sources]`, merged onto built-in defaults.
#[derive(Debug, Clone)]
pub struct AudioSourcesConfig(BTreeMap<String, bool>);

impl Default for AudioSourcesConfig {
    fn default() -> Self {
        Self(DEFAULT_ENABLED_SOURCES.iter().map(|&(name, on)| (name.to_owned(), on)).collect())
    }
}

impl<'de> Deserialize<'de> for AudioSourcesConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let overrides = BTreeMap::<String, bool>::deserialize(deserializer)?;
        let mut map = Self::default().0;
        map.extend(overrides);
        Ok(Self(map))
    }
}

impl AudioSourcesConfig {
    #[must_use]
    pub fn is_enabled(&self, name: &str) -> bool {
        self.0.get(name).copied().unwrap_or(false)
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
