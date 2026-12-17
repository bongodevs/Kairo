use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SourcesConfig {
    pub jiosaavn: JioSaavnConfig,
    pub spotify: SpotifyConfig,
    /// Default ordered mirror query templates (`%ISRC%`, `%QUERY%`) for metadata-only sources.
    pub mirrors: Vec<String>,
    /// Additional provider config tables (`[sources.<name>]`), parsed lazily per source.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self {
            jiosaavn: JioSaavnConfig::default(),
            spotify: SpotifyConfig::default(),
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
    pub fn validate(&self) -> Result<(), SourceConfigError> {
        if let Some(key) = &self.jiosaavn.secret_key
            && key.len() != 8
        {
            return Err(SourceConfigError::InvalidJioSaavnSecretKey);
        }
        if let Some(endpoint) = &self.jiosaavn.endpoint
            && (!(endpoint.starts_with("http://") || endpoint.starts_with("https://"))
                || endpoint.chars().any(char::is_whitespace))
        {
            return Err(SourceConfigError::InvalidJioSaavnEndpoint);
        }
        Ok(())
    }

    /// Parses an arbitrary `[sources.<name>]` subsection into a provider-specific config struct.
    pub fn section<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>, serde_json::Error> {
        self.extra.get(name).cloned().map(serde_json::from_value).transpose()
    }

    /// Returns mirror templates configured under `[sources.<name>].mirrors`, or global defaults.
    #[must_use]
    pub fn mirrors_for(&self, name: &str) -> Vec<String> {
        if name == "spotify" && !self.spotify.mirrors.is_empty() {
            return self.spotify.mirrors.clone();
        }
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

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct JioSaavnConfig {
    pub enabled: bool,
    pub secret_key: Option<String>,
    pub endpoint: Option<String>,
    pub artist_top_tracks: usize,
}

impl Default for JioSaavnConfig {
    fn default() -> Self {
        Self { enabled: true, secret_key: None, endpoint: None, artist_top_tracks: 20 }
    }
}

impl fmt::Debug for JioSaavnConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JioSaavnConfig")
            .field("enabled", &self.enabled)
            .field("secret_key", &self.secret_key.as_ref().map(|_| "<redacted>"))
            .field("endpoint", &self.endpoint)
            .field("artist_top_tracks", &self.artist_top_tracks)
            .finish()
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SpotifyConfig {
    pub enabled: bool,
    pub sp_dc: Option<String>,
    pub playlist_load_limit: usize,
    pub album_load_limit: usize,
    pub mirrors: Vec<String>,
}

impl Default for SpotifyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            sp_dc: None,
            playlist_load_limit: 6,
            album_load_limit: 6,
            mirrors: Vec::new(),
        }
    }
}

impl fmt::Debug for SpotifyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpotifyConfig")
            .field("enabled", &self.enabled)
            .field("sp_dc", &self.sp_dc.as_ref().map(|_| "<redacted>"))
            .field("playlist_load_limit", &self.playlist_load_limit)
            .field("album_load_limit", &self.album_load_limit)
            .field("mirrors", &self.mirrors)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AudioSourcesConfig {
    pub http: bool,
    pub local: bool,
    pub jiosaavn: bool,
    pub spotify: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, bool>,
}

impl Default for AudioSourcesConfig {
    fn default() -> Self {
        Self { http: true, local: false, jiosaavn: true, spotify: true, extra: BTreeMap::new() }
    }
}

impl AudioSourcesConfig {
    #[must_use]
    pub fn is_enabled(&self, name: &str) -> bool {
        match name {
            "http" => self.http,
            "local" => self.local,
            "jiosaavn" => self.jiosaavn,
            "spotify" => self.spotify,
            _ => self.extra.get(name).copied().unwrap_or(false),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceConfigError {
    #[error("jiosaavn secretKey must contain exactly 8 UTF-8 bytes")]
    InvalidJioSaavnSecretKey,
    #[error("jiosaavn endpoint must be an http or https URL without whitespace")]
    InvalidJioSaavnEndpoint,
}
