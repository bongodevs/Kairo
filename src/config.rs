use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fmt, fs, io};

use kairo_filter::CrossfadeOptions;
pub use kairo_sources::config::{
    AudioSourcesConfig, LyricsConfig, SourceConfigError as ConfigValidationError, SourcesConfig,
};
use serde::Deserialize;

pub use crate::players::settings::CrossfadeCurve;
use crate::players::settings::resolve_crossfade_durations;

/// Top-level server configuration parsed from `config.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub kairo: EngineConfig,
    pub metrics: MetricsConfig,
    pub logging: LoggingConfig,
    pub sources: SourcesConfig,
    pub lyrics: LyricsConfig,
    pub crossfade: CrossfadeConfig,
    pub plugins: Vec<PluginConfig>,
    #[serde(alias = "pluginsDir")]
    pub plugins_dir: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginConfig {
    /// Native Rust plugin without the `kairo_` prefix, e.g. `libexample.so`.
    pub path: Option<String>,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    pub config: toml::Table,
}

impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            path: None,
            name: String::new(),
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            enabled: true,
            config: toml::Table::new(),
        }
    }
}

const fn enabled_by_default() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ServerConfig {
    pub address: String,
    pub port: u16,
    pub http2: Http2Config,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self { address: String::from("0.0.0.0"), port: 2333, http2: Http2Config::default() }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Http2Config {
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EngineConfig {
    pub password: Option<String>,
    pub player_update_interval: u64,
    pub buffer_duration_ms: Option<i64>,
    pub frame_buffer_duration_ms: u64,
    pub track_stuck_threshold_ms: u64,
    pub opus_encoding_quality: Option<i64>,
    pub opus_encoding_bitrate: Option<i64>,
    pub resampling_quality: Option<String>,
    pub use_seek_ghosting: bool,
    pub session_timeout: u64,
    pub sources: AudioSourcesConfig,
    pub filters: BTreeMap<String, bool>,
    pub timeouts: TimeoutsConfig,
    pub http_config: Option<HttpProxyConfig>,
    pub ratelimit: Option<RateLimitConfig>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            password: None,
            player_update_interval: 5,
            buffer_duration_ms: None,
            frame_buffer_duration_ms: 5_000,
            track_stuck_threshold_ms: 10_000,
            opus_encoding_quality: None,
            opus_encoding_bitrate: None,
            resampling_quality: None,
            use_seek_ghosting: true,
            session_timeout: 60,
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

    /// Raw frame buffer duration; Songbird performs ceiling-division and clamping once in `frame_slots`.
    #[must_use]
    pub fn frame_buffer_duration(&self) -> Duration {
        Duration::from_millis(self.frame_buffer_duration_ms)
    }

    #[must_use]
    pub fn stuck_threshold(&self) -> Duration {
        let ms = if self.track_stuck_threshold_ms < 100 {
            10_000
        } else {
            self.track_stuck_threshold_ms
        };
        Duration::from_millis(ms)
    }
}

#[derive(Debug, Clone)]
pub struct CrossfadeConfig {
    pub enable: bool,
    pub duration_ms: u64,
    pub manual_duration_ms: u64,
    pub curve: CrossfadeCurve,
    pub gapless: bool,
}

impl<'de> Deserialize<'de> for CrossfadeConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(default, rename_all = "camelCase")]
        struct Raw {
            #[serde(alias = "enabled")]
            enable: bool,
            duration_ms: Option<u64>,
            manual_duration_ms: Option<u64>,
            curve: CrossfadeCurve,
            gapless: bool,
        }
        impl Default for Raw {
            fn default() -> Self {
                Self {
                    enable: false,
                    duration_ms: None,
                    manual_duration_ms: None,
                    curve: CrossfadeCurve::SCurve,
                    gapless: true,
                }
            }
        }
        let raw = Raw::deserialize(deserializer)?;
        let (duration_ms, manual_duration_ms) =
            resolve_crossfade_durations(raw.enable, raw.duration_ms, raw.manual_duration_ms);
        Ok(Self {
            enable: raw.enable,
            duration_ms,
            manual_duration_ms,
            curve: raw.curve,
            gapless: raw.gapless,
        })
    }
}

impl Default for CrossfadeConfig {
    fn default() -> Self {
        let (duration_ms, manual_duration_ms) = resolve_crossfade_durations(false, None, None);
        Self {
            enable: false,
            duration_ms,
            manual_duration_ms,
            curve: CrossfadeCurve::SCurve,
            gapless: true,
        }
    }
}

impl CrossfadeConfig {
    #[must_use]
    pub fn to_engine(&self) -> Option<CrossfadeOptions> {
        let duration_ms = if self.enable { self.duration_ms } else { 0 };
        (duration_ms > 0 || self.gapless).then(|| CrossfadeOptions {
            duration_ms,
            manual_duration_ms: self.manual_duration_ms,
            curve: self.curve.to_engine(),
            gapless: self.gapless,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TimeoutsConfig {
    pub connect_timeout_ms: u64,
    pub connection_request_timeout_ms: u64,
    pub socket_timeout_ms: u64,
}

impl Default for TimeoutsConfig {
    fn default() -> Self {
        Self {
            connect_timeout_ms: 3_000,
            connection_request_timeout_ms: 3_000,
            socket_timeout_ms: 3_000,
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HttpProxyConfig {
    pub proxy_host: String,
    pub proxy_port: u16,
    pub proxy_user: String,
    pub proxy_password: String,
}

impl Default for HttpProxyConfig {
    fn default() -> Self {
        Self {
            proxy_host: String::new(),
            proxy_port: 3128,
            proxy_user: String::new(),
            proxy_password: String::new(),
        }
    }
}

impl fmt::Debug for HttpProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpProxyConfig")
            .field("proxy_host", &self.proxy_host)
            .field("proxy_port", &self.proxy_port)
            .field("proxy_user", &self.proxy_user)
            .field("proxy_password", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RateLimitConfig {
    pub ip_blocks: Vec<String>,
    pub excluded_ips: Vec<String>,
    pub strategy: String,
    pub retry_limit: i32,
    pub search_triggers_fail: bool,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            ip_blocks: Vec::new(),
            excluded_ips: Vec::new(),
            strategy: String::from("RotateOnBan"),
            retry_limit: -1,
            search_triggers_fail: true,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MetricsConfig {
    pub prometheus: PrometheusConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PrometheusConfig {
    pub enabled: bool,
    pub endpoint: String,
}

impl Default for PrometheusConfig {
    fn default() -> Self {
        Self { enabled: false, endpoint: String::from("/metrics") }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LoggingConfig {
    pub level: String,
    pub levels: BTreeMap<String, String>,
    pub color: bool,
    pub banner: bool,
    pub request: RequestLoggingConfig,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: String::from("info"),
            levels: BTreeMap::new(),
            color: true,
            banner: true,
            request: RequestLoggingConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RequestLoggingConfig {
    pub enabled: bool,
    pub include_client_info: bool,
    pub include_headers: bool,
    pub include_query_string: bool,
    pub include_payload: bool,
    pub max_payload_length: usize,
    pub before_request: bool,
}

impl Default for RequestLoggingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            include_client_info: false,
            include_headers: false,
            include_query_string: true,
            include_payload: true,
            max_payload_length: 10_000,
            before_request: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("failed to parse config {path}: {source}")]
    Parse { path: PathBuf, source: toml::de::Error },
    #[error("invalid environment override {name}={value}: {reason}")]
    Env { name: &'static str, value: String, reason: String },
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
        config.apply_env()?;
        config.validate()?;
        Ok(config)
    }

    pub fn apply_env(&mut self) -> Result<(), ConfigError> {
        if let Ok(raw) = std::env::var("KAIRO_PORT") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                self.server.port = trimmed.parse::<u16>().map_err(|err| ConfigError::Env {
                    name: "KAIRO_PORT",
                    value: raw,
                    reason: err.to_string(),
                })?;
            }
        }
        if let Ok(raw) = std::env::var("KAIRO_ADDRESS") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                self.server.address = trimmed.to_owned();
            }
        }
        if let Ok(raw) = std::env::var("KAIRO_PASSWORD") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                self.kairo.password = Some(trimmed.to_owned());
            }
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ConfigValidationError> {
        Ok(())
    }
}
