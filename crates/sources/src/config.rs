use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct SourcesConfig {
    pub jiosaavn: JioSaavnConfig,
    /// Additional provider config tables (`[sources.<name>]`), parsed lazily per source.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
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
    #[serde(flatten)]
    pub extra: BTreeMap<String, bool>,
}

impl Default for AudioSourcesConfig {
    fn default() -> Self {
        Self { http: true, local: false, jiosaavn: true, extra: BTreeMap::new() }
    }
}

impl AudioSourcesConfig {
    #[must_use]
    pub fn is_enabled(&self, name: &str) -> bool {
        match name {
            "http" => self.http,
            "local" => self.local,
            "jiosaavn" => self.jiosaavn,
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

    #[test]
    fn extra_sources_and_sections_are_extensible() {
        let enabled: AudioSourcesConfig =
            serde_json::from_str(r#"{"http":false,"spotify":true}"#).unwrap();
        assert!(!enabled.is_enabled("http"));
        assert!(enabled.is_enabled("spotify"));
        assert!(!enabled.is_enabled("deezer"));

        #[derive(Deserialize, PartialEq, Debug)]
        struct CustomCfg {
            market: String,
        }
        let cfg: SourcesConfig = serde_json::from_str(r#"{"spotify":{"market":"IN"}}"#).unwrap();
        assert_eq!(
            cfg.section::<CustomCfg>("spotify").unwrap(),
            Some(CustomCfg { market: "IN".into() })
        );
    }
}
