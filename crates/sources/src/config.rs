use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const DEFAULT_ENABLED_SOURCES: &[(&str, bool)] =
    &[("jiosaavn", true), ("spotify", true), ("local", false), ("http", true)];

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SourcesConfig {
    /// Default ordered mirror query templates (`%ISRC%`, `%QUERY%`, `%TITLE%`, `%AUTHOR%`).
    pub mirrors: Vec<String>,
    /// Per-provider config tables (`[sources.<name>]`), parsed lazily per source via `section`.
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
    /// Parses an arbitrary `[sources.<name>]` subsection into a provider-specific config struct.
    pub fn section<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>, serde_json::Error> {
        self.extra.get(name).cloned().map(serde_json::from_value).transpose()
    }

    /// Returns mirror templates configured under `[sources.<name>].mirrors`, or global defaults.
    #[must_use]
    pub fn mirrors_for(&self, name: &str) -> Vec<String> {
        #[derive(Deserialize)]
        struct Override {
            #[serde(default)]
            mirrors: Vec<String>,
        }
        if let Ok(Some(cfg)) = self.section::<Override>(name)
            && !cfg.mirrors.is_empty()
        {
            return cfg.mirrors;
        }
        self.mirrors.clone()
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
