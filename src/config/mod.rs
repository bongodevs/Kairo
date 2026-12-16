use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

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

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SourcesConfig {
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub jiosaavn: JioSaavnConfig,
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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossfadeConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub duration_ms: u64,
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

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeoutsConfig {
    #[serde(default = "default_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_timeout_ms")]
    pub connection_request_timeout_ms: u64,
    #[serde(default = "default_timeout_ms")]
    pub socket_timeout_ms: u64,
}

impl Default for TimeoutsConfig {
    fn default() -> Self {
        Self {
            connect_timeout_ms: default_timeout_ms(),
            connection_request_timeout_ms: default_timeout_ms(),
            socket_timeout_ms: default_timeout_ms(),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HttpProxyConfig {
    #[serde(default)]
    pub proxy_host: String,
    #[serde(default = "default_proxy_port")]
    pub proxy_port: u16,
    #[serde(default)]
    pub proxy_user: String,
    #[serde(default)]
    pub proxy_password: String,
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
#[serde(rename_all = "camelCase")]
pub struct RateLimitConfig {
    #[serde(default)]
    pub ip_blocks: Vec<String>,
    #[serde(default)]
    pub excluded_ips: Vec<String>,
    #[serde(default = "default_rate_limit_strategy")]
    pub strategy: String,
    #[serde(default = "default_retry_limit")]
    pub retry_limit: i32,
    #[serde(default = "default_true")]
    pub search_triggers_fail: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MetricsConfig {
    #[serde(default)]
    pub prometheus: PrometheusConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrometheusConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_metrics_endpoint")]
    pub endpoint: String,
}

impl Default for PrometheusConfig {
    fn default() -> Self {
        Self { enabled: false, endpoint: default_metrics_endpoint() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoggingConfig {
    #[serde(default = "default_log_level")]
    pub level: String,
    #[serde(default)]
    pub levels: BTreeMap<String, String>,
    #[serde(default)]
    pub format: LogFormat,
    #[serde(default = "default_true")]
    pub timestamps: bool,
    #[serde(default = "default_true")]
    pub show_target: bool,
    #[serde(default = "default_true")]
    pub color: bool,
    #[serde(default = "default_true")]
    pub banner: bool,
    #[serde(default)]
    pub file: Option<LogFileConfig>,
    #[serde(default)]
    pub request: RequestLoggingConfig,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: default_log_level(),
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
#[serde(rename_all = "camelCase")]
pub struct RequestLoggingConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub include_client_info: bool,
    #[serde(default)]
    pub include_headers: bool,
    #[serde(default = "default_true")]
    pub include_query_string: bool,
    #[serde(default = "default_true")]
    pub include_payload: bool,
    #[serde(default = "default_max_payload_length")]
    pub max_payload_length: usize,
    #[serde(default)]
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
            max_payload_length: default_max_payload_length(),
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
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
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
    let upper = text.trim().to_ascii_uppercase();
    let (digits, mult) = if let Some(v) = upper.strip_suffix("GB") {
        (v, 1024 * 1024 * 1024)
    } else if let Some(v) = upper.strip_suffix("MB") {
        (v, 1024 * 1024)
    } else if let Some(v) = upper.strip_suffix("KB") {
        (v, 1024)
    } else if let Some(v) = upper.strip_suffix('B') {
        (v, 1)
    } else {
        (upper.as_str(), 1)
    };
    let amount = digits.trim().parse::<u64>().map_err(|_| format!("invalid log size: {text:?}"))?;
    amount.checked_mul(mult).ok_or_else(|| format!("log size overflow: {text:?}"))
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
pub enum ConfigValidationError {
    #[error("jiosaavn secretKey must contain exactly 8 UTF-8 bytes")]
    InvalidJioSaavnSecretKey,
    #[error("jiosaavn endpoint must be an http or https URL without whitespace")]
    InvalidJioSaavnEndpoint,
    #[error("fallback provider {entry:?} must be source:template with %ISRC% or %QUERY%")]
    InvalidProvider { entry: String },
    #[error("fallback provider {entry:?} names unknown source {source_name:?}")]
    UnknownProvider { entry: String, source_name: String },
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
        let config: Self = toml::from_str(&raw)
            .map_err(|source| ConfigError::Parse { path: path.to_path_buf(), source })?;
        config.validate()?;
        Ok(config)
    }

    #[must_use]
    pub fn jiosaavn_enabled(&self) -> bool {
        self.lavalink.server.sources.jiosaavn && self.sources.jiosaavn.enabled
    }

    pub fn validate(&self) -> Result<(), ConfigValidationError> {
        if let Some(key) = &self.sources.jiosaavn.secret_key
            && key.len() != 8
        {
            return Err(ConfigValidationError::InvalidJioSaavnSecretKey);
        }
        if let Some(endpoint) = &self.sources.jiosaavn.endpoint
            && (!(endpoint.starts_with("http://") || endpoint.starts_with("https://"))
                || endpoint.chars().any(char::is_whitespace))
        {
            return Err(ConfigValidationError::InvalidJioSaavnEndpoint);
        }
        Ok(())
    }
}

pub fn resolve_providers<'a>(
    providers: &[String],
    sources: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<FallbackProvider>, ConfigValidationError> {
    let known: BTreeSet<&str> = sources.into_iter().collect();
    let mut resolved = Vec::with_capacity(providers.len());
    for entry in providers {
        let Some((source, template)) = entry.split_once(':') else {
            return Err(ConfigValidationError::InvalidProvider { entry: entry.clone() });
        };
        if source.is_empty() || template.is_empty() {
            return Err(ConfigValidationError::InvalidProvider { entry: entry.clone() });
        }
        if !known.contains(source) {
            return Err(ConfigValidationError::UnknownProvider {
                entry: entry.clone(),
                source_name: source.to_owned(),
            });
        }
        let has_isrc = template.contains("%ISRC%");
        let has_query = template.contains("%QUERY%");
        let placeholder = match (has_isrc, has_query) {
            (true, false) => FallbackPlaceholder::Isrc,
            (false, true) => FallbackPlaceholder::Query,
            _ => return Err(ConfigValidationError::InvalidProvider { entry: entry.clone() }),
        };
        resolved.push(FallbackProvider {
            source: source.to_owned(),
            template: template.to_owned(),
            placeholder,
        });
    }
    Ok(resolved)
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
const fn default_timeout_ms() -> u64 {
    3_000
}
const fn default_proxy_port() -> u16 {
    3128
}
fn default_rate_limit_strategy() -> String {
    String::from("RotateOnBan")
}
const fn default_retry_limit() -> i32 {
    -1
}
fn default_metrics_endpoint() -> String {
    String::from("/metrics")
}
fn default_log_level() -> String {
    String::from("info")
}
const fn default_true() -> bool {
    true
}
const fn default_max_payload_length() -> usize {
    10_000
}
const fn default_max_file_size() -> LogSize {
    LogSize(1024 * 1024 * 1024)
}
const fn default_max_history() -> usize {
    30
}
const fn default_artist_tracks() -> usize {
    20
}
