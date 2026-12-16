use std::collections::BTreeSet;
use std::fmt;

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SourcesConfig {
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub jiosaavn: JioSaavnConfig,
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
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JioSaavnConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub secret_key: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default = "default_artist_tracks")]
    pub artist_top_tracks: usize,
    #[serde(default = "default_true")]
    pub mirror: bool,
}

impl Default for JioSaavnConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            secret_key: None,
            endpoint: None,
            artist_top_tracks: default_artist_tracks(),
            mirror: true,
        }
    }
}

impl fmt::Debug for JioSaavnConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JioSaavnConfig")
            .field("enabled", &self.enabled)
            .field("secret_key", &self.secret_key.as_ref().map(|_| "<redacted>"))
            .field("endpoint", &self.endpoint)
            .field("artist_top_tracks", &self.artist_top_tracks)
            .field("mirror", &self.mirror)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioSourcesConfig {
    #[serde(default = "default_true")]
    pub http: bool,
    #[serde(default)]
    pub local: bool,
    #[serde(default = "default_true")]
    pub jiosaavn: bool,
}

impl Default for AudioSourcesConfig {
    fn default() -> Self {
        Self { http: true, local: false, jiosaavn: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackPlaceholder {
    Isrc,
    Query,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackProvider {
    pub source: String,
    pub template: String,
    pub placeholder: FallbackPlaceholder,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceConfigError {
    #[error("jiosaavn secretKey must contain exactly 8 UTF-8 bytes")]
    InvalidJioSaavnSecretKey,
    #[error("jiosaavn endpoint must be an http or https URL without whitespace")]
    InvalidJioSaavnEndpoint,
    #[error("fallback provider {entry:?} must be source:template with %ISRC% or %QUERY%")]
    InvalidProvider { entry: String },
    #[error("fallback provider {entry:?} names unknown source {source_name:?}")]
    UnknownProvider { entry: String, source_name: String },
}

pub fn resolve_providers<'a>(
    providers: &[String],
    sources: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<FallbackProvider>, SourceConfigError> {
    let known: BTreeSet<&str> = sources.into_iter().collect();
    let mut resolved = Vec::with_capacity(providers.len());
    for entry in providers {
        let Some((source, template)) = entry.split_once(':') else {
            return Err(SourceConfigError::InvalidProvider { entry: entry.clone() });
        };
        if source.is_empty() || template.is_empty() {
            return Err(SourceConfigError::InvalidProvider { entry: entry.clone() });
        }
        if !known.contains(source) {
            return Err(SourceConfigError::UnknownProvider {
                entry: entry.clone(),
                source_name: source.to_owned(),
            });
        }
        let has_isrc = template.contains("%ISRC%");
        let has_query = template.contains("%QUERY%");
        let placeholder = match (has_isrc, has_query) {
            (true, false) => FallbackPlaceholder::Isrc,
            (false, true) => FallbackPlaceholder::Query,
            _ => return Err(SourceConfigError::InvalidProvider { entry: entry.clone() }),
        };
        resolved.push(FallbackProvider {
            source: source.to_owned(),
            template: template.to_owned(),
            placeholder,
        });
    }
    Ok(resolved)
}

const fn default_true() -> bool {
    true
}

const fn default_artist_tracks() -> usize {
    20
}
