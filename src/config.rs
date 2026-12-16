use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fmt, fs, io};

use kairo_filter::CrossfadeOptions;
pub use kairo_sources::config::{
    AudioSourcesConfig, JioSaavnConfig, SourceConfigError as ConfigValidationError, SourcesConfig,
};
use serde::Deserialize;

pub use crate::players::settings::CrossfadeCurve;
use crate::players::settings::resolve_crossfade_durations;

/// Top-level server configuration parsed from `config.toml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub lavalink: LavalinkConfig,
    pub metrics: MetricsConfig,
    pub logging: LoggingConfig,
    pub sources: SourcesConfig,
    pub crossfade: CrossfadeConfig,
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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct LavalinkConfig {
    pub server: EngineConfig,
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
    pub format: LogFormat,
    pub timestamps: bool,
    pub show_target: bool,
    pub color: bool,
    pub banner: bool,
    pub file: Option<LogFileConfig>,
    pub request: RequestLoggingConfig,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: String::from("info"),
            levels: BTreeMap::new(),
            format: LogFormat::default(),
            timestamps: true,
            show_target: true,
            color: true,
            banner: true,
            file: None,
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Compact,
    Pretty,
    Json,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogFileConfig {
    pub path: String,
    #[serde(default = "default_max_file_size")]
    pub max_file_size: LogSize,
    #[serde(default = "default_max_history")]
    pub max_history: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogSize(pub u64);

impl<'de> Deserialize<'de> for LogSize {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Text(String),
            Bytes(u64),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Bytes(b) => Ok(Self(b)),
            Raw::Text(t) => parse_size(&t).map(Self).map_err(serde::de::Error::custom),
        }
    }
}

fn parse_size(text: &str) -> Result<u64, String> {
    const UNITS: [(&str, u64); 4] =
        [("GB", 1024 * 1024 * 1024), ("MB", 1024 * 1024), ("KB", 1024), ("B", 1)];
    let upper = text.trim().to_ascii_uppercase();
    let (digits, mult) = UNITS
        .into_iter()
        .find_map(|(suffix, factor)| upper.strip_suffix(suffix).map(|rest| (rest, factor)))
        .unwrap_or((upper.as_str(), 1));
    let amount = digits.trim().parse::<u64>().map_err(|_| format!("invalid log size: {text:?}"))?;
    amount.checked_mul(mult).ok_or_else(|| format!("log size overflow: {text:?}"))
}

const fn default_max_file_size() -> LogSize {
    LogSize(1024 * 1024 * 1024)
}
const fn default_max_history() -> usize {
    30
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
