use std::fmt;

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SourcesConfig {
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

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AudioSourcesConfig {
    pub http: bool,
    pub local: bool,
    pub jiosaavn: bool,
}

impl Default for AudioSourcesConfig {
    fn default() -> Self {
        Self { http: true, local: false, jiosaavn: true }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_config_validates_secret_key_and_endpoint() {
        let mut cfg = SourcesConfig::default();
        assert!(cfg.validate().is_ok());

        cfg.jiosaavn.secret_key = Some(String::from("short"));
        assert_eq!(cfg.validate(), Err(SourceConfigError::InvalidJioSaavnSecretKey));

        cfg.jiosaavn.secret_key = Some(String::from("12345678"));
        cfg.jiosaavn.endpoint = Some(String::from("ftp://bad host"));
        assert_eq!(cfg.validate(), Err(SourceConfigError::InvalidJioSaavnEndpoint));

        cfg.jiosaavn.endpoint = Some(String::from("https://www.jiosaavn.com/api.php"));
        assert!(cfg.validate().is_ok());
    }
}
