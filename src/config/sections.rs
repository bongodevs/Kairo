use std::collections::BTreeMap;
use std::fmt;

use kairo_filter::CrossfadeOptions;
pub use kairo_sources::config::{AudioSourcesConfig, JioSaavnConfig, SourcesConfig};
use serde::Deserialize;

pub use crate::players::settings::CrossfadeCurve;
use crate::players::settings::{
    default_crossfade_duration_ms, default_manual_crossfade_duration_ms,
    resolve_crossfade_durations,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCrossfadeConfig {
    #[serde(default, alias = "enabled")]
    enable: bool,
    #[serde(default)]
    duration_ms: Option<u64>,
    #[serde(default)]
    manual_duration_ms: Option<u64>,
    #[serde(default)]
    curve: CrossfadeCurve,
    #[serde(default = "default_true")]
    gapless: bool,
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
        let raw = RawCrossfadeConfig::deserialize(deserializer)?;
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
        Self {
            enable: false,
            duration_ms: default_crossfade_duration_ms(),
            manual_duration_ms: default_manual_crossfade_duration_ms(),
            curve: CrossfadeCurve::SCurve,
            gapless: true,
        }
    }
}

impl CrossfadeConfig {
    #[must_use]
    pub fn to_engine(&self) -> Option<CrossfadeOptions> {
        let duration_ms = if self.enable { self.duration_ms } else { 0 };
        if duration_ms == 0 && !self.gapless {
            return None;
        }
        Some(CrossfadeOptions {
            duration_ms,
            manual_duration_ms: self.manual_duration_ms,
            curve: self.curve.to_engine(),
            gapless: self.gapless,
        })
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

pub(super) const fn default_true() -> bool {
    true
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
const fn default_max_payload_length() -> usize {
    10_000
}
const fn default_max_file_size() -> LogSize {
    LogSize(1024 * 1024 * 1024)
}
const fn default_max_history() -> usize {
    30
}
