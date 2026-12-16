mod sections;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use kairo_sources::config::{
    FallbackPlaceholder, FallbackProvider, SourceConfigError as ConfigValidationError,
    resolve_providers,
};
use serde::Deserialize;

use self::sections::default_true;
pub use self::sections::{
    AudioSourcesConfig, CrossfadeConfig, CrossfadeCurve, HttpProxyConfig, JioSaavnConfig,
    LogFileConfig, LogFormat, LogSize, LoggingConfig, MetricsConfig, PrometheusConfig,
    RateLimitConfig, RequestLoggingConfig, SourcesConfig, TimeoutsConfig,
};

/// Top-level server configuration parsed from `config.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub lavalink: LavalinkConfig,
    #[serde(default)]
    pub metrics: MetricsConfig,
    #[serde(default)]
    pub logging: LoggingConfig,
    #[serde(default)]
    pub sources: SourcesConfig,
    #[serde(default)]
    pub crossfade: CrossfadeConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    #[serde(default = "default_address")]
    pub address: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub http2: Http2Config,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self { address: default_address(), port: default_port(), http2: Http2Config::default() }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Http2Config {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LavalinkConfig {
    #[serde(default)]
    pub server: EngineConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineConfig {
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "default_player_update_interval")]
    pub player_update_interval: u64,
    #[serde(default)]
    pub buffer_duration_ms: Option<i64>,
    #[serde(default = "default_frame_buffer_duration")]
    pub frame_buffer_duration_ms: u64,
    #[serde(default = "default_track_stuck_threshold")]
    pub track_stuck_threshold_ms: u64,
    #[serde(default)]
    pub opus_encoding_quality: Option<i64>,
    #[serde(default)]
    pub opus_encoding_bitrate: Option<i64>,
    #[serde(default)]
    pub resampling_quality: Option<String>,
    #[serde(default = "default_true")]
    pub use_seek_ghosting: bool,
    #[serde(default = "default_session_timeout")]
    pub session_timeout: u64,
    #[serde(default)]
    pub sources: AudioSourcesConfig,
    #[serde(default)]
    pub filters: BTreeMap<String, bool>,
    #[serde(default)]
    pub timeouts: TimeoutsConfig,
    #[serde(default)]
    pub http_config: Option<HttpProxyConfig>,
    #[serde(default)]
    pub ratelimit: Option<RateLimitConfig>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            password: None,
            player_update_interval: default_player_update_interval(),
            buffer_duration_ms: None,
            frame_buffer_duration_ms: default_frame_buffer_duration(),
            track_stuck_threshold_ms: default_track_stuck_threshold(),
            opus_encoding_quality: None,
            opus_encoding_bitrate: None,
            resampling_quality: None,
            use_seek_ghosting: true,
            session_timeout: default_session_timeout(),
            sources: AudioSourcesConfig::default(),
            filters: BTreeMap::new(),
            timeouts: TimeoutsConfig::default(),
            http_config: None,
            ratelimit: None,
        }
    }
}

impl EngineConfig {
    #[must_use]
    pub fn opus_bitrate(&self) -> songbird::driver::Bitrate {
        match self.opus_encoding_bitrate {
            Some(bps) if (8_000..=320_000).contains(&bps) => {
                songbird::driver::Bitrate::Bits(bps as i32)
            }
            _ => songbird::driver::Bitrate::Bits(128_000),
        }
    }

    #[must_use]
    pub fn voice_connect_timeout(&self) -> Duration {
        Duration::from_millis(self.timeouts.connect_timeout_ms.max(100))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("failed to parse config {path}: {source}")]
    Parse { path: PathBuf, source: toml::de::Error },
    #[error(transparent)]
    Validation(#[from] ConfigValidationError),
}

impl Config {
    #[must_use]
    pub fn defaults() -> Self {
        Self::default()
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path)
            .map_err(|source| ConfigError::Read { path: path.to_path_buf(), source })?;
        let mut config: Self = toml::from_str(&raw)
            .map_err(|source| ConfigError::Parse { path: path.to_path_buf(), source })?;
        if config.sources.jiosaavn.secret_key.is_none()
            && let Ok(env_key) = std::env::var("KAIRO_JIOSAAVN_SECRET_KEY")
            && !env_key.is_empty()
        {
            config.sources.jiosaavn.secret_key = Some(env_key);
        }
        config.validate()?;
        Ok(config)
    }

    #[must_use]
    pub fn jiosaavn_enabled(&self) -> bool {
        self.lavalink.server.sources.jiosaavn && self.sources.jiosaavn.enabled
    }

    pub fn validate(&self) -> Result<(), ConfigValidationError> {
        self.sources.validate()
    }
}

fn default_address() -> String {
    String::from("0.0.0.0")
}
const fn default_port() -> u16 {
    2333
}
const fn default_player_update_interval() -> u64 {
    5
}
const fn default_frame_buffer_duration() -> u64 {
    5_000
}
const fn default_track_stuck_threshold() -> u64 {
    10_000
}
const fn default_session_timeout() -> u64 {
    60
}
