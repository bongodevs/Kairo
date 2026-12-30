use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::players::filters::FILTER_NAMES;
use crate::utils::locked;

const PING_BOUNDS_MS: [u64; 10] = [5, 10, 20, 35, 50, 75, 100, 150, 250, 500];

const KNOWN_SOURCES: &[&str] = &[
    "youtube",
    "jiosaavn",
    "spotify",
    "applemusic",
    "deezer",
    "tidal",
    "pandora",
    "amazonmusic",
    "soundcloud",
    "qobuz",
    "yandexmusic",
    "vkmusic",
    "bandcamp",
    "audiomack",
    "audius",
    "mixcloud",
    "twitch",
    "bilibili",
    "tiktok",
    "instagram",
    "reddit",
    "twitter",
    "vimeo",
    "telegram",
    "gaana",
    "flowerytts",
    "getyarn",
    "nico",
    "local",
    "http",
    "none",
    "unknown",
];

const KNOWN_ROUTES: &[&str] = &[
    "/version",
    "/v4/info",
    "/v4/stats",
    "/v4/loadtracks",
    "/v4/lyrics",
    "/v4/decodetrack",
    "/v4/decodetracks",
    "/v4/sessions/{session_id}",
    "/v4/sessions/{session_id}/players",
    "/v4/sessions/{session_id}/players/{guild_id}",
    "/v4/sessions/{session_id}/players/{guild_id}/track/lyrics",
    "/v4/routeplanner/status",
    "/v4/routeplanner/free/address",
    "/v4/routeplanner/free/all",
    "/v4/websocket",
    "/metrics",
    "unmatched",
];

pub(crate) fn intern_source(name: &str) -> &'static str {
    KNOWN_SOURCES.iter().copied().find(|&s| s == name).unwrap_or("other")
}

pub(crate) fn intern_route(path: &str) -> &'static str {
    KNOWN_ROUTES.iter().copied().find(|&r| r == path).unwrap_or("other")
}

pub(crate) struct TelemetrySummary {
    pub(crate) paused: u32,
    pub(crate) idle: u32,
    pub(crate) filtered: u32,
    pub(crate) crossfade: u32,
    pub(crate) filter_counts: [u32; FILTER_NAMES.len()],
    pub(crate) connected: u64,
    pub(crate) by_region: BTreeMap<String, u64>,
    pub(crate) by_dave: BTreeMap<u16, u64>,
    pub(crate) by_crypto: BTreeMap<&'static str, u64>,
    pub(crate) region_pings: BTreeMap<String, (i64, u64)>,
    pub(crate) ping_sum: i64,
    pub(crate) ping_count: u64,
    pub(crate) ping_min: i64,
    pub(crate) ping_max: i64,
    pub(crate) reconnects: u64,
    pub(crate) missed_heartbeats: u64,
    pub(crate) dave_transitions: u64,
    pub(crate) playing_by_source: BTreeMap<&'static str, u64>,
}

impl Default for TelemetrySummary {
    fn default() -> Self {
        Self {
            paused: 0,
            idle: 0,
            filtered: 0,
            crossfade: 0,
            filter_counts: [0; FILTER_NAMES.len()],
            connected: 0,
            by_region: BTreeMap::new(),
            by_dave: BTreeMap::new(),
            by_crypto: BTreeMap::new(),
            region_pings: BTreeMap::new(),
            ping_sum: 0,
            ping_count: 0,
            ping_min: i64::MAX,
            ping_max: 0,
            reconnects: 0,
            missed_heartbeats: 0,
            dave_transitions: 0,
            playing_by_source: BTreeMap::new(),
        }
    }
}

pub(crate) struct AtomicHist<const N: usize> {
    bounds: [u64; N],
    buckets: [AtomicU64; N],
    overflow: AtomicU64,
    sum: AtomicU64,
}

impl<const N: usize> AtomicHist<N> {
    const fn new(bounds: [u64; N]) -> Self {
        Self {
            bounds,
            buckets: [const { AtomicU64::new(0) }; N],
            overflow: AtomicU64::new(0),
            sum: AtomicU64::new(0),
        }
    }

    pub(crate) fn observe(&self, value_ms: u64) {
        self.sum.fetch_add(value_ms, Ordering::Relaxed);
        match self.bounds.iter().position(|&b| value_ms <= b) {
            Some(idx) => {
                self.buckets[idx].fetch_add(1, Ordering::Relaxed);
            }
            None => {
                self.overflow.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub(crate) fn write_prometheus(&self, out: &mut String, name: &str) {
        let mut cum = 0u64;
        for (bound, bucket) in self.bounds.iter().zip(self.buckets.iter()) {
            cum = cum.saturating_add(bucket.load(Ordering::Relaxed));
            let _ = writeln!(out, "{name}_bucket{{le=\"{bound}\"}} {cum}");
        }
        cum = cum.saturating_add(self.overflow.load(Ordering::Relaxed));
        let _ = writeln!(out, "{name}_bucket{{le=\"+Inf\"}} {cum}");
        let _ = writeln!(out, "{name}_sum {}", self.sum.load(Ordering::Relaxed));
        let _ = writeln!(out, "{name}_count {cum}");
    }
}

pub(crate) struct FrameWindow {
    last_sent: u64,
    last_nulled: u64,
    window_sent: u64,
    window_nulled: u64,
    has_window: bool,
    ticks: u64,
}

impl FrameWindow {
    const fn new() -> Self {
        Self {
            last_sent: 0,
            last_nulled: 0,
            window_sent: 0,
            window_nulled: 0,
            has_window: false,
            ticks: 0,
        }
    }

    fn tick(&mut self, total_sent: u64, total_nulled: u64) {
        self.ticks = self.ticks.saturating_add(1);
        if self.ticks < 60 {
            return;
        }
        self.ticks = 0;
        self.window_sent = total_sent.saturating_sub(self.last_sent);
        self.window_nulled = total_nulled.saturating_sub(self.last_nulled);
        self.last_sent = total_sent;
        self.last_nulled = total_nulled;
        self.has_window = true;
    }

    fn snapshot(&self, playing_players: u32) -> Option<(u64, u64, i64)> {
        if !self.has_window || playing_players == 0 {
            return None;
        }
        let n = u64::from(playing_players);
        let sent = self.window_sent / n;
        let nulled = self.window_nulled / n;
        let expected = i64::try_from(n.saturating_mul(3000)).unwrap_or(i64::MAX);
        let actual =
            i64::try_from(self.window_sent.saturating_add(self.window_nulled)).unwrap_or(i64::MAX);
        let deficit = expected.saturating_sub(actual) / i64::from(playing_players);
        Some((sent, nulled, deficit))
    }
}

pub(crate) struct AppMetrics {
    pub(crate) loadtracks: Mutex<BTreeMap<(&'static str, &'static str), u64>>,
    pub(crate) http_requests: Mutex<BTreeMap<(&'static str, u16), u64>>,
    pub(crate) ws_connections: [AtomicU64; 2],
    pub(crate) ws_disconnects: AtomicU64,
    pub(crate) tracks_started: Mutex<BTreeMap<&'static str, u64>>,
    pub(crate) tracks_ended: Mutex<BTreeMap<&'static str, u64>>,
    pub(crate) track_exceptions: Mutex<BTreeMap<&'static str, u64>>,
    pub(crate) track_stuck: Mutex<BTreeMap<&'static str, u64>>,
    pub(crate) player_seeks: AtomicU64,
    pub(crate) voice_connects: Mutex<BTreeMap<(String, &'static str), u64>>,
    pub(crate) voice_disconnects: Mutex<BTreeMap<(u16, bool), u64>>,
    pub(crate) voice_ping: AtomicHist<10>,
    pub(crate) retired_voice_reconnects: AtomicU64,
    pub(crate) retired_voice_missed_heartbeats: AtomicU64,
    pub(crate) retired_voice_dave_transitions: AtomicU64,
    pub(crate) streams_created: AtomicU64,
    pub(crate) stream_frames: AtomicU64,
    pub(crate) stream_backpressure: AtomicU64,
    pub(crate) streams_dropped: AtomicU64,
    pub(crate) plugin_rest_requests: AtomicU64,
    pub(crate) plugin_rest_errors: AtomicU64,
    frame_window: Mutex<FrameWindow>,
}

impl Default for AppMetrics {
    fn default() -> Self {
        Self {
            loadtracks: Mutex::new(BTreeMap::new()),
            http_requests: Mutex::new(BTreeMap::new()),
            ws_connections: [const { AtomicU64::new(0) }; 2],
            ws_disconnects: AtomicU64::new(0),
            tracks_started: Mutex::new(BTreeMap::new()),
            tracks_ended: Mutex::new(BTreeMap::new()),
            track_exceptions: Mutex::new(BTreeMap::new()),
            track_stuck: Mutex::new(BTreeMap::new()),
            player_seeks: AtomicU64::new(0),
            voice_connects: Mutex::new(BTreeMap::new()),
            voice_disconnects: Mutex::new(BTreeMap::new()),
            voice_ping: AtomicHist::new(PING_BOUNDS_MS),
            retired_voice_reconnects: AtomicU64::new(0),
            retired_voice_missed_heartbeats: AtomicU64::new(0),
            retired_voice_dave_transitions: AtomicU64::new(0),
            streams_created: AtomicU64::new(0),
            stream_frames: AtomicU64::new(0),
            stream_backpressure: AtomicU64::new(0),
            streams_dropped: AtomicU64::new(0),
            plugin_rest_requests: AtomicU64::new(0),
            plugin_rest_errors: AtomicU64::new(0),
            frame_window: Mutex::new(FrameWindow::new()),
        }
    }
}

impl AppMetrics {
    pub(crate) fn record_load(&self, source: &str, result: &'static str) {
        *locked(&self.loadtracks).entry((intern_source(source), result)).or_insert(0) += 1;
    }

    pub(crate) fn record_http(&self, route: &'static str, status: u16) {
        *locked(&self.http_requests).entry((route, status)).or_insert(0) += 1;
    }

    pub(crate) fn record_ws_connect(&self, resumed: bool) {
        self.ws_connections[usize::from(resumed)].fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_ws_disconnect(&self) {
        self.ws_disconnects.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_track_start(&self, source: &str) {
        *locked(&self.tracks_started).entry(intern_source(source)).or_insert(0) += 1;
    }

    pub(crate) fn record_track_end(&self, reason: &'static str) {
        *locked(&self.tracks_ended).entry(reason).or_insert(0) += 1;
    }

    pub(crate) fn record_track_exception(&self, source: &str) {
        *locked(&self.track_exceptions).entry(intern_source(source)).or_insert(0) += 1;
    }

    pub(crate) fn record_track_stuck(&self, source: &str) {
        *locked(&self.track_stuck).entry(intern_source(source)).or_insert(0) += 1;
    }

    pub(crate) fn record_stream_created(&self) {
        self.streams_created.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_stream_frame(&self) {
        self.stream_frames.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_stream_backpressure(&self) {
        self.stream_backpressure.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_stream_dropped(&self) {
        self.streams_dropped.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_plugin_rest(&self, error: bool) {
        self.plugin_rest_requests.fetch_add(1, Ordering::Relaxed);
        if error {
            self.plugin_rest_errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn record_seek(&self) {
        self.player_seeks.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_voice_connect(&self, endpoint: &str, ok: bool) {
        let region = voice_region(endpoint).to_ascii_lowercase();
        let result = if ok { "ok" } else { "error" };
        *locked(&self.voice_connects).entry((region, result)).or_insert(0) += 1;
    }

    pub(crate) fn record_voice_disconnect(&self, code: u16, by_remote: bool) {
        *locked(&self.voice_disconnects).entry((code, by_remote)).or_insert(0) += 1;
    }

    pub(crate) fn observe_voice_ping(&self, ping_ms: i64) {
        if let Ok(ms) = u64::try_from(ping_ms) {
            self.voice_ping.observe(ms);
        }
    }

    pub(crate) fn retire_driver_counters(
        &self,
        reconnects: u64,
        missed_heartbeats: u64,
        dave_transitions: u64,
    ) {
        self.retired_voice_reconnects.fetch_add(reconnects, Ordering::Relaxed);
        self.retired_voice_missed_heartbeats.fetch_add(missed_heartbeats, Ordering::Relaxed);
        self.retired_voice_dave_transitions.fetch_add(dave_transitions, Ordering::Relaxed);
    }

    pub(crate) fn tick_frame_window(&self, total_sent: u64, total_nulled: u64) {
        locked(&self.frame_window).tick(total_sent, total_nulled);
    }

    pub(crate) fn frame_window_snapshot(&self, playing_players: u32) -> Option<(u64, u64, i64)> {
        locked(&self.frame_window).snapshot(playing_players)
    }
}

pub(crate) fn voice_region(endpoint: &str) -> &str {
    let trimmed = endpoint.trim();
    let host =
        trimmed.strip_prefix("wss://").or_else(|| trimmed.strip_prefix("ws://")).unwrap_or(trimmed);
    let host = host.split(['/', ':']).next().unwrap_or(host);
    let first = host.split('.').next().unwrap_or(host);
    let region = if let Some(rest) = first.strip_prefix("c-") {
        let pop = rest.split('-').next().unwrap_or(rest);
        pop.trim_end_matches(|c: char| c.is_ascii_digit())
    } else {
        first.trim_end_matches(|c: char| c.is_ascii_digit())
    };
    if region.is_empty() { "unknown" } else { region }
}

pub(crate) fn escape_label(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}
