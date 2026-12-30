use std::time::{Duration, Instant};

use kairo_core::track::TrackSnapshot;
use kairo_core::track::codec::TrackCodecs;
use kairo_filter::{
    CrossfadeCurve as EngineCrossfadeCurve, CrossfadeOptions, TapeCurve as EngineTapeCurve,
    TapeOptions,
};
use kairo_sources::SourceRegistry;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use songbird::driver::{Bitrate, Scheduler};
use std::sync::Arc;

use crate::plugins::AudioBus;
use crate::server::SessionStore;
use crate::telemetry::metrics::AppMetrics;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VoiceState {
    pub(crate) token: String,
    pub(crate) endpoint: String,
    pub(crate) session_id: String,
    pub(crate) channel_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PlayerRuntime {
    pub(crate) sources: Arc<SourceRegistry>,
    pub(crate) codecs: Arc<TrackCodecs>,
    pub(crate) sessions: Arc<SessionStore>,
    pub(crate) audio_bus: Arc<AudioBus>,
    pub(crate) metrics: Arc<AppMetrics>,
    pub(crate) scheduler: Scheduler,
    pub(crate) session_id: String,
    pub(crate) bitrate: Bitrate,
    pub(crate) connect_timeout: Duration,
    pub(crate) default_crossfade: Option<CrossfadeOptions>,
    pub(crate) frame_buffer_duration: Duration,
    pub(crate) start: Instant,
    pub(crate) stuck_threshold: Duration,
    pub(crate) plugins: std::sync::Weak<crate::plugins::PluginManager>,
}

pub(crate) struct PlayerSnapshot {
    pub(crate) track: Option<TrackSnapshot>,
    pub(crate) next_track: Option<TrackSnapshot>,
    pub(crate) crossfade: CrossfadeSettings,
    pub(crate) position: u64,
    pub(crate) volume: u16,
    pub(crate) paused: bool,
    pub(crate) connected: bool,
    pub(crate) ping: i64,
    pub(crate) voice: VoiceState,
    pub(crate) filters: Map<String, Value>,
}

pub(crate) const fn default_crossfade_duration_ms() -> u64 {
    6_000
}

pub(crate) const fn default_manual_crossfade_duration_ms() -> u64 {
    3_500
}

const fn default_tape_duration_ms() -> u64 {
    500
}

const MAX_TAPE_DURATION_MS: u64 = 60_000;

/// Fade easing as written in TOML and on the wire.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CrossfadeCurve {
    Linear,
    Exp,
    Log,
    #[default]
    SCurve,
    Sinusoidal,
}

impl CrossfadeCurve {
    #[must_use]
    pub const fn to_engine(self) -> EngineCrossfadeCurve {
        match self {
            Self::Linear => EngineCrossfadeCurve::Linear,
            Self::Exp => EngineCrossfadeCurve::Exponential,
            Self::Log => EngineCrossfadeCurve::Logarithmic,
            Self::SCurve => EngineCrossfadeCurve::SCurve,
            Self::Sinusoidal => EngineCrossfadeCurve::Sinusoidal,
        }
    }

    #[must_use]
    pub const fn from_engine(curve: EngineCrossfadeCurve) -> Self {
        match curve {
            EngineCrossfadeCurve::Linear => Self::Linear,
            EngineCrossfadeCurve::Exponential => Self::Exp,
            EngineCrossfadeCurve::Logarithmic => Self::Log,
            EngineCrossfadeCurve::SCurve => Self::SCurve,
            EngineCrossfadeCurve::Sinusoidal => Self::Sinusoidal,
        }
    }
}

pub(crate) fn resolve_crossfade_durations(
    enable: bool,
    duration_ms: Option<u64>,
    manual_duration_ms: Option<u64>,
) -> (u64, u64) {
    let duration = duration_ms.unwrap_or_else(default_crossfade_duration_ms);
    let manual = manual_duration_ms.unwrap_or_else(|| {
        if enable && duration_ms.is_some() {
            duration
        } else {
            default_manual_crossfade_duration_ms()
        }
    });
    (duration, manual)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCrossfadeSettings {
    #[serde(default, alias = "enabled")]
    enable: bool,
    #[serde(default)]
    duration_ms: Option<u64>,
    #[serde(default)]
    manual_duration_ms: Option<u64>,
    #[serde(default)]
    curve: CrossfadeCurve,
    #[serde(default)]
    gapless: bool,
}

/// Per-player transition settings (`crossfade` on player PATCH/GET).
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CrossfadeSettings {
    pub(crate) enable: bool,
    pub(crate) duration_ms: u64,
    pub(crate) manual_duration_ms: u64,
    pub(crate) curve: CrossfadeCurve,
    pub(crate) gapless: bool,
}

impl<'de> Deserialize<'de> for CrossfadeSettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = RawCrossfadeSettings::deserialize(deserializer)?;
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

impl Default for CrossfadeSettings {
    fn default() -> Self {
        Self {
            enable: false,
            duration_ms: default_crossfade_duration_ms(),
            manual_duration_ms: default_manual_crossfade_duration_ms(),
            curve: CrossfadeCurve::SCurve,
            gapless: false,
        }
    }
}

impl CrossfadeSettings {
    #[must_use]
    pub(crate) fn to_engine(self) -> Option<CrossfadeOptions> {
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

    #[must_use]
    pub(crate) fn from_engine(options: Option<CrossfadeOptions>) -> Self {
        match options {
            Some(opts) => Self {
                enable: opts.duration_ms > 0,
                duration_ms: opts.duration_ms,
                manual_duration_ms: opts.manual_duration_ms,
                curve: CrossfadeCurve::from_engine(opts.curve),
                gapless: opts.gapless,
            },
            None => Self::default(),
        }
    }
}

/// Ramp easing for [`TapeSettings`].
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TapeCurve {
    Linear,
    Exponential,
    #[default]
    SCurve,
    Quad,
}

/// Per-player pause/resume tape ramp (`tape` on player PATCH).
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct TapeSettings {
    pub(crate) enable: bool,
    #[serde(default = "default_tape_duration_ms")]
    pub(crate) duration_ms: u64,
    pub(crate) curve: TapeCurve,
}

impl Default for TapeSettings {
    fn default() -> Self {
        Self { enable: false, duration_ms: default_tape_duration_ms(), curve: TapeCurve::SCurve }
    }
}

impl TapeSettings {
    #[must_use]
    pub(crate) fn to_engine(self) -> Option<TapeOptions> {
        if !self.enable {
            return None;
        }
        Some(TapeOptions {
            duration_ms: self.duration_ms.min(MAX_TAPE_DURATION_MS),
            curve: match self.curve {
                TapeCurve::Linear => EngineTapeCurve::Linear,
                TapeCurve::Exponential => EngineTapeCurve::Exponential,
                TapeCurve::SCurve => EngineTapeCurve::SCurve,
                TapeCurve::Quad => EngineTapeCurve::Quad,
            },
        })
    }
}
