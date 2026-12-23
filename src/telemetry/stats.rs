use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use sysinfo::{Pid, ProcessRefreshKind, RefreshKind, System};
use tracing::Level;
use tracing_subscriber::Layer;

use crate::server::AppState;
use crate::utils::{locked, now_millis};

static LOG_COUNTERS: LogCounters = LogCounters::new();

struct LogCounters {
    trace: AtomicU64,
    debug: AtomicU64,
    info: AtomicU64,
    warn: AtomicU64,
    error: AtomicU64,
}

impl LogCounters {
    const fn new() -> Self {
        Self {
            trace: AtomicU64::new(0),
            debug: AtomicU64::new(0),
            info: AtomicU64::new(0),
            warn: AtomicU64::new(0),
            error: AtomicU64::new(0),
        }
    }

    fn inc(&self, level: Level) {
        let counter = match level {
            Level::TRACE => &self.trace,
            Level::DEBUG => &self.debug,
            Level::INFO => &self.info,
            Level::WARN => &self.warn,
            Level::ERROR => &self.error,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> [(&'static str, u64); 5] {
        [
            ("trace", self.trace.load(Ordering::Relaxed)),
            ("debug", self.debug.load(Ordering::Relaxed)),
            ("info", self.info.load(Ordering::Relaxed)),
            ("warn", self.warn.load(Ordering::Relaxed)),
            ("error", self.error.load(Ordering::Relaxed)),
        ]
    }
}

/// Counts emitted tracing events per level for Prometheus metrics.
pub(crate) struct CountingLayer;

impl<S: tracing::Subscriber> Layer<S> for CountingLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        LOG_COUNTERS.inc(*event.metadata().level());
    }
}

#[derive(Default)]
pub(crate) struct SearchMetrics {
    counts: Mutex<BTreeMap<(String, &'static str), u64>>,
}

impl SearchMetrics {
    pub(crate) fn record_load(&self, source: &str, result: &'static str) {
        let mut counts = locked(&self.counts);
        *counts.entry((source.to_owned(), result)).or_insert(0) += 1;
    }

    fn snapshot(&self) -> Vec<(String, &'static str, u64)> {
        locked(&self.counts)
            .iter()
            .map(|((source, result), count)| (source.clone(), *result, *count))
            .collect()
    }
}

pub(crate) struct CpuSampler {
    system: Mutex<Option<System>>,
}

impl Default for CpuSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuSampler {
    pub(crate) fn new() -> Self {
        let system = System::new_with_specifics(
            RefreshKind::nothing().with_processes(ProcessRefreshKind::everything()),
        )
        .ok()
        .map(|mut s| {
            s.refresh_all();
            s
        });
        Self { system: Mutex::new(system) }
    }

    pub(crate) fn sample(&self, cores: u32) -> (f64, f64, MemoryStats) {
        let mut guard = locked(&self.system);
        let Some(system) = guard.as_mut() else {
            return (0.0, 0.0, MemoryStats { free: 0, used: 0, allocated: 0, reservable: 0 });
        };
        system.refresh_memory();
        let pid = Pid::from_u32(std::process::id());
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        system.refresh_cpu_usage();

        let system_load = f64::from(system.global_cpu_usage()) / 100.0;
        let process_load = system
            .process(pid)
            .map_or(0.0, |p| f64::from(p.cpu_usage()) / (100.0 * f64::from(cores.max(1))));

        let process = system.process(pid);
        let used = process.map_or(0, sysinfo::Process::memory);
        let reservable = process
            .and_then(sysinfo::Process::cgroup_limits)
            .map_or(system.total_memory(), |limits| limits.total_memory);
        let mem = MemoryStats {
            free: reservable.saturating_sub(used),
            used,
            allocated: used,
            reservable,
        };
        (system_load.clamp(0.0, 1.0), process_load.clamp(0.0, 1.0), mem)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryStats {
    pub(crate) free: u64,
    pub(crate) used: u64,
    pub(crate) allocated: u64,
    pub(crate) reservable: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CpuStats {
    pub(crate) cores: u32,
    pub(crate) system_load: f64,
    pub(crate) lavalink_load: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FrameStatsPayload {
    pub(crate) sent: u64,
    pub(crate) nulled: u64,
    pub(crate) deficit: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StatsPayload {
    pub(crate) players: u32,
    pub(crate) playing_players: u32,
    pub(crate) uptime: u64,
    pub(crate) memory: MemoryStats,
    pub(crate) cpu: CpuStats,
    pub(crate) frame_stats: Option<FrameStatsPayload>,
}

pub(crate) fn collect_stats(state: &AppState, include_frame_stats: bool) -> StatsPayload {
    let (players, playing_players) = state.sessions.player_totals();
    let (system_load, lavalink_load, memory) = state.cpu.sample(state.cores);
    let uptime = u64::try_from(state.start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let frame_stats =
        include_frame_stats.then_some(FrameStatsPayload { sent: 0, nulled: 0, deficit: 0 });
    StatsPayload {
        players,
        playing_players,
        uptime,
        memory,
        cpu: CpuStats { cores: state.cores, system_load, lavalink_load },
        frame_stats,
    }
}

pub(crate) fn stats_ws_message(state: &AppState) -> Option<String> {
    #[derive(Serialize)]
    struct WsStats<'a> {
        op: &'static str,
        #[serde(flatten)]
        stats: &'a StatsPayload,
    }
    let stats = collect_stats(state, true);
    serde_json::to_string(&WsStats { op: "stats", stats: &stats }).ok()
}

pub(crate) fn render_prometheus(state: &AppState) -> String {
    let stats = collect_stats(state, false);
    let mut out = String::with_capacity(1024);
    for (name, kind, val) in [
        ("kairo_players", "gauge", format!("{}", stats.players)),
        ("kairo_playing_players", "gauge", format!("{}", stats.playing_players)),
        ("kairo_uptime_millis", "counter", format!("{}", stats.uptime)),
        ("kairo_memory_used_bytes", "gauge", format!("{}", stats.memory.used)),
        ("kairo_cpu_system_load", "gauge", format!("{:.6}", stats.cpu.system_load)),
        ("kairo_cpu_process_load", "gauge", format!("{:.6}", stats.cpu.lavalink_load)),
    ] {
        let _ = writeln!(out, "# TYPE {name} {kind}\n{name} {val}");
    }
    for (level, count) in LOG_COUNTERS.snapshot() {
        let _ = writeln!(out, "kairo_log_events_total{{level=\"{level}\"}} {count}");
    }
    for (source, result, count) in state.search_metrics.snapshot() {
        let _ = writeln!(
            out,
            "kairo_loadtracks_total{{source=\"{source}\",result=\"{result}\"}} {count}"
        );
    }
    let _ = writeln!(out, "kairo_scraped_timestamp_ms {}", now_millis());
    out
}

#[cfg(test)]
mod tests {
    use super::CpuSampler;

    #[test]
    fn memory_reports_current_process_resident_bytes() {
        let (_, _, memory) = CpuSampler::new().sample(1);
        assert!(memory.used > 0);
        assert_eq!(memory.used, memory.allocated);
        assert_eq!(memory.free, memory.reservable.saturating_sub(memory.used));
    }
}
