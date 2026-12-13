//! The Prometheus metrics endpoint.
//!
//! Exposes the node's `lavalink_*` gauges in the Prometheus text exposition format, version 0.0.4.
//! Gated on `metrics.prometheus.enabled`, registered at `metrics.prometheus.endpoint`, and exempt
//! from auth so a scraper needs no credentials.

use std::fmt::Write;

use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};

use crate::node::metrics::{Counters, COUNTERS};
use crate::node::AppState;
use crate::protocol::stats::Stats;

const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// `GET {metrics.prometheus.endpoint}`, render the `lavalink_*` gauges and counters.
pub async fn metrics(State(state): State<AppState>) -> Response {
    let body = render(&state.build_stats(None), &COUNTERS);
    ([(header::CONTENT_TYPE, CONTENT_TYPE)], body).into_response()
}
fn render(stats: &Stats, counters: &Counters) -> String {
    let mut out = String::new();
    let memory_help = "Memory statistics in bytes.";
    let cpu_help = "CPU statistics.";

    gauge(
        &mut out,
        "lavalink_players_total",
        "Total number of players connected.",
        stats.players as f64,
    );
    gauge(
        &mut out,
        "lavalink_playing_players_total",
        "Number of players currently playing audio.",
        stats.playing_players as f64,
    );
    gauge(
        &mut out,
        "lavalink_uptime_milliseconds",
        "Uptime of the node in milliseconds.",
        stats.uptime as f64,
    );
    gauge(
        &mut out,
        "lavalink_memory_free_bytes",
        &format!("{memory_help} (Free)"),
        stats.memory.free as f64,
    );
    gauge(
        &mut out,
        "lavalink_memory_used_bytes",
        &format!("{memory_help} (Used)"),
        stats.memory.used as f64,
    );
    gauge(
        &mut out,
        "lavalink_memory_allocated_bytes",
        &format!("{memory_help} (Allocated)"),
        stats.memory.allocated as f64,
    );
    gauge(
        &mut out,
        "lavalink_memory_reservable_bytes",
        &format!("{memory_help} (Reservable)"),
        stats.memory.reservable as f64,
    );
    gauge(
        &mut out,
        "lavalink_cpu_cores",
        &format!("{cpu_help} (Cores)"),
        stats.cpu.cores as f64,
    );
    gauge(
        &mut out,
        "lavalink_cpu_system_load_percentage",
        &format!("{cpu_help} (System Load)"),
        stats.cpu.system_load,
    );
    gauge(
        &mut out,
        "lavalink_cpu_lavalink_load_percentage",
        &format!("{cpu_help} (LL Load)"),
        stats.cpu.lavalink_load,
    );
    runtime_metrics(&mut out);
    counter_families(&mut out, counters);
    out
}

// Append the two `_total` counter families, one series per recorded label pair.
fn counter_families(out: &mut String, counters: &Counters) {
    counter(
        out,
        "lavalink_tracks_played_total",
        "Total number of tracks played by source",
        ["source", "guild_id"],
        counters.plays(),
    );
    counter(
        out,
        "lavalink_item_load_results_total",
        "Total number of audio item load results by source and result type",
        ["source", "result"],
        counters.loads(),
    );
}

fn counter(
    out: &mut String,
    name: &str,
    help: &str,
    labels: [&str; 2],
    rows: Vec<((String, String), u64)>,
) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} counter");
    for ((first, second), count) in rows {
        let _ = writeln!(
            out,
            "{name}{{{}=\"{first}\",{}=\"{second}\"}} {count}",
            labels[0], labels[1]
        );
    }
}

// Tokio runtime families (`kairo_runtime_*`), stable metrics only: per-worker
// cumulative busy seconds (use `rate()` for busy %), alive tasks, global queue.
// Blocking-pool gauges need `--cfg tokio_unstable` (see `runtime_metrics`) and
// are deliberately not exported: a global rustflag would silently drop out from
// under any user with their own RUSTFLAGS set.
fn runtime_metrics(out: &mut String) {
    let m = tokio::runtime::Handle::current().metrics();
    gauge(
        out,
        "kairo_runtime_workers",
        "Tokio worker threads.",
        m.num_workers() as f64,
    );
    gauge(
        out,
        "kairo_runtime_alive_tasks",
        "Tasks currently alive in the runtime.",
        m.num_alive_tasks() as f64,
    );
    gauge(
        out,
        "kairo_runtime_global_queue_depth",
        "Tasks pending in the runtime global queue.",
        m.global_queue_depth() as f64,
    );
    // Cumulative per-worker busy time; `rate(kairo_runtime_worker_busy_seconds_total[1m])`
    // is the worker busy fraction.
    let _ = writeln!(
        out,
        "# HELP kairo_runtime_worker_busy_seconds_total Cumulative worker busy time in seconds."
    );
    let _ = writeln!(
        out,
        "# TYPE kairo_runtime_worker_busy_seconds_total counter"
    );
    for worker in 0..m.num_workers() {
        let secs = m.worker_total_busy_duration(worker).as_secs_f64();
        let _ = writeln!(
            out,
            "kairo_runtime_worker_busy_seconds_total{{worker=\"{worker}\"}} {secs}"
        );
    }
}

// Append one gauge family to `out`: its `# HELP` line, its `# TYPE` line, then the value.
fn gauge(out: &mut String, name: &str, help: &str, value: f64) {
    // `writeln!` to a String is infallible.
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} gauge");
    let _ = writeln!(out, "{name} {value}");
}

#[cfg(test)]
mod tests {
    use super::*;

    // Both counter families must carry their labels plus the HELP/TYPE lines; a scrape parser
    // rejects a labelled series whose family is not declared.
    #[test]
    fn counters_are_exported_with_their_labels() {
        let recorded = Counters::default();
        recorded.record_play("youtube", 42);
        recorded.record_play("youtube", 42);
        recorded.record_load("soundcloud", "playlist");

        let mut out = String::new();
        counter_families(&mut out, &recorded);

        assert!(out.contains(
            "# HELP lavalink_tracks_played_total Total number of tracks played by source"
        ));
        assert!(out.contains("# TYPE lavalink_tracks_played_total counter"));
        assert!(out.contains("lavalink_tracks_played_total{source=\"youtube\",guild_id=\"42\"} 2"));
        assert!(out.contains("# TYPE lavalink_item_load_results_total counter"));
        assert!(out.contains(
            "lavalink_item_load_results_total{source=\"soundcloud\",result=\"playlist\"} 1"
        ));
    }
}
