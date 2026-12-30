use std::fmt::Write as _;
use std::sync::atomic::Ordering;

use super::metrics::{AppMetrics, TelemetrySummary, escape_label};
use super::stats::{LOG_COUNTERS, SystemSample};
use crate::players::filters::FILTER_NAMES;
use crate::server::AppState;
use crate::utils::{locked, now_millis};

pub(crate) async fn render_prometheus(state: &AppState) -> String {
    let sys = state.cpu.sample_detailed(state.cores);
    let uptime = u64::try_from(state.start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (players, playing_players) = state.sessions.player_totals();
    let (sessions_open, sessions_paused) = state.sessions.session_counts();

    let mut summary = TelemetrySummary::default();
    state.sessions.visit_players(|player| player.summarize_telemetry(&mut summary));

    let sched = state.scheduler.metrics();
    let worker_stats = state.scheduler.worker_thread_stats().await.unwrap_or_default();
    let m = &state.metrics;

    let mut out = String::with_capacity(4096);
    write_system(&mut out, state.cores, &sys, uptime);
    write_server(&mut out, sessions_open, sessions_paused, m);
    write_players(&mut out, players, playing_players, &summary, m);
    write_voice(&mut out, &summary, &sched, &worker_stats, m);
    write_sources(&mut out, &summary, m);
    write_plugins(&mut out, state, m);
    metric(&mut out, "kairo_scraped_timestamp_ms", "gauge", now_millis());
    out
}

fn metric(out: &mut String, name: &str, kind: &str, val: impl std::fmt::Display) {
    let _ = writeln!(out, "# TYPE {name} {kind}\n{name} {val}");
}

fn write_system(out: &mut String, cores: u32, sys: &SystemSample, uptime: u64) {
    metric(out, "kairo_uptime_millis", "counter", uptime);
    metric(out, "kairo_cpu_cores", "gauge", cores);
    metric(out, "kairo_cpu_system_load", "gauge", format!("{:.6}", sys.system_load));
    metric(out, "kairo_cpu_process_load", "gauge", format!("{:.6}", sys.process_load));
    metric(out, "kairo_memory_used_bytes", "gauge", sys.memory.used);
    metric(out, "kairo_memory_free_bytes", "gauge", sys.memory.free);
    metric(out, "kairo_memory_reservable_bytes", "gauge", sys.memory.reservable);
    metric(out, "kairo_system_memory_total_bytes", "gauge", sys.system_total_bytes);
    metric(out, "kairo_system_memory_used_bytes", "gauge", sys.system_used_bytes);
    metric(out, "kairo_process_open_fds", "gauge", sys.open_fds);
}

fn write_server(out: &mut String, open: usize, paused: usize, m: &AppMetrics) {
    metric(out, "kairo_sessions_open", "gauge", open);
    metric(out, "kairo_sessions_paused", "gauge", paused);

    let _ = writeln!(out, "# TYPE kairo_ws_connections_total counter");
    let _ = writeln!(
        out,
        "kairo_ws_connections_total{{resumed=\"false\"}} {}",
        m.ws_connections[0].load(Ordering::Relaxed)
    );
    let _ = writeln!(
        out,
        "kairo_ws_connections_total{{resumed=\"true\"}} {}",
        m.ws_connections[1].load(Ordering::Relaxed)
    );
    metric(out, "kairo_ws_disconnects_total", "counter", m.ws_disconnects.load(Ordering::Relaxed));

    let _ = writeln!(out, "# TYPE kairo_log_events_total counter");
    for (level, count) in LOG_COUNTERS.snapshot() {
        let _ = writeln!(out, "kairo_log_events_total{{level=\"{level}\"}} {count}");
    }

    let http = locked(&m.http_requests);
    if !http.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_http_requests_total counter");
        for ((path, status), count) in &*http {
            let _ = writeln!(
                out,
                "kairo_http_requests_total{{path=\"{path}\",status=\"{status}\"}} {count}"
            );
        }
    }
}

fn write_players(
    out: &mut String,
    players: u32,
    playing: u32,
    s: &TelemetrySummary,
    m: &AppMetrics,
) {
    metric(out, "kairo_players", "gauge", players);
    metric(out, "kairo_playing_players", "gauge", playing);
    metric(out, "kairo_paused_players", "gauge", s.paused);
    metric(out, "kairo_idle_players", "gauge", s.idle);
    metric(out, "kairo_players_filtered", "gauge", s.filtered);
    metric(out, "kairo_players_crossfade", "gauge", s.crossfade);

    let _ = writeln!(out, "# TYPE kairo_filter_active_players gauge");
    for (name, &count) in FILTER_NAMES.iter().zip(&s.filter_counts) {
        if count > 0 {
            let _ = writeln!(out, "kairo_filter_active_players{{filter=\"{name}\"}} {count}");
        }
    }

    metric(out, "kairo_player_seeks_total", "counter", m.player_seeks.load(Ordering::Relaxed));
    write_source_counter(out, "kairo_tracks_started_total", &locked(&m.tracks_started));

    let ended = locked(&m.tracks_ended);
    if !ended.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_tracks_ended_total counter");
        for (reason, count) in &*ended {
            let _ = writeln!(out, "kairo_tracks_ended_total{{reason=\"{reason}\"}} {count}");
        }
    }
    write_source_counter(out, "kairo_track_exceptions_total", &locked(&m.track_exceptions));
    write_source_counter(out, "kairo_track_stuck_total", &locked(&m.track_stuck));
}

fn write_voice(
    out: &mut String,
    s: &TelemetrySummary,
    sched: &songbird::driver::SchedulerMetrics,
    worker_stats: &[std::sync::Arc<songbird::driver::LiveStatBlock>],
    m: &AppMetrics,
) {
    metric(out, "kairo_voice_connections", "gauge", s.connected);
    if !s.by_region.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_voice_connections_by_region gauge");
        for (region, count) in &s.by_region {
            let r = escape_label(region);
            let _ = writeln!(out, "kairo_voice_connections_by_region{{region=\"{r}\"}} {count}");
        }
    }
    if !s.by_dave.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_voice_dave_connections gauge");
        for (ver, count) in &s.by_dave {
            let _ = writeln!(out, "kairo_voice_dave_connections{{version=\"{ver}\"}} {count}");
        }
    }
    if !s.by_crypto.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_voice_crypto_connections gauge");
        for (mode, count) in &s.by_crypto {
            let _ = writeln!(out, "kairo_voice_crypto_connections{{mode=\"{mode}\"}} {count}");
        }
    }

    let ping_avg = if s.ping_count > 0 { s.ping_sum as f64 / s.ping_count as f64 } else { 0.0 };
    let ping_min = if s.ping_count > 0 { s.ping_min } else { 0 };
    metric(out, "kairo_voice_ping_avg_ms", "gauge", format!("{ping_avg:.2}"));
    metric(out, "kairo_voice_ping_min_ms", "gauge", ping_min);
    metric(out, "kairo_voice_ping_max_ms", "gauge", s.ping_max);
    if !s.region_pings.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_voice_region_ping_avg_ms gauge");
        for (region, (sum, cnt)) in &s.region_pings {
            let r = escape_label(region);
            let avg = *sum as f64 / (*cnt).max(1) as f64;
            let _ = writeln!(out, "kairo_voice_region_ping_avg_ms{{region=\"{r}\"}} {avg:.2}");
        }
    }
    let _ = writeln!(out, "# TYPE kairo_voice_ping_ms histogram");
    m.voice_ping.write_prometheus(out, "kairo_voice_ping_ms");

    let connects = locked(&m.voice_connects);
    if !connects.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_voice_connect_total counter");
        for ((region, result), count) in &*connects {
            let r = escape_label(region);
            let _ = writeln!(
                out,
                "kairo_voice_connect_total{{region=\"{r}\",result=\"{result}\"}} {count}"
            );
        }
    }
    let disconnects = locked(&m.voice_disconnects);
    if !disconnects.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_voice_disconnects_total counter");
        for ((code, by_remote), count) in &*disconnects {
            let _ = writeln!(
                out,
                "kairo_voice_disconnects_total{{code=\"{code}\",by_remote=\"{by_remote}\"}} {count}"
            );
        }
    }

    metric(
        out,
        "kairo_voice_reconnects_total",
        "counter",
        m.retired_voice_reconnects.load(Ordering::Relaxed).saturating_add(s.reconnects),
    );
    metric(
        out,
        "kairo_voice_missed_heartbeats_total",
        "counter",
        m.retired_voice_missed_heartbeats
            .load(Ordering::Relaxed)
            .saturating_add(s.missed_heartbeats),
    );
    metric(
        out,
        "kairo_voice_dave_transitions_total",
        "counter",
        m.retired_voice_dave_transitions.load(Ordering::Relaxed).saturating_add(s.dave_transitions),
    );
    metric(out, "kairo_voice_dave_encrypt_errors_total", "counter", sched.dave_encrypt_errors);
    metric(out, "kairo_voice_packets_sent_total", "counter", sched.packets_sent);
    metric(out, "kairo_voice_packets_wouldblock_total", "counter", sched.packets_wouldblock);
    metric(out, "kairo_voice_packets_errors_total", "counter", sched.packet_errors);
    metric(out, "kairo_voice_keepalives_sent_total", "counter", sched.keepalives_sent);
    metric(
        out,
        "kairo_voice_frames_sent_total",
        "counter",
        sched.frames_passthrough.saturating_add(sched.frames_mixed),
    );
    metric(out, "kairo_voice_frames_passthrough_total", "counter", sched.frames_passthrough);
    metric(out, "kairo_voice_frames_mixed_total", "counter", sched.frames_mixed);
    metric(out, "kairo_voice_frames_silence_total", "counter", sched.frames_silence);
    metric(out, "kairo_voice_frames_nulled_total", "counter", sched.frames_nulled);
    metric(out, "kairo_voice_frames_errors_total", "counter", sched.frame_errors);

    let mut cost_max = 0u64;
    let mut cost_sum = 0u64;
    for w in worker_stats {
        let cost = w.last_compute_cost_ns();
        cost_max = cost_max.max(cost);
        cost_sum = cost_sum.saturating_add(cost);
    }
    let cost_avg = if worker_stats.is_empty() { 0 } else { cost_sum / worker_stats.len() as u64 };
    metric(out, "kairo_voice_scheduler_workers", "gauge", sched.worker_threads);
    metric(out, "kairo_voice_scheduler_tasks_total", "gauge", sched.total_mixers);
    metric(out, "kairo_voice_scheduler_tasks_live", "gauge", sched.live_mixers);
    metric(out, "kairo_voice_scheduler_migrations_total", "counter", sched.migrations);
    metric(out, "kairo_voice_scheduler_ticks_total", "counter", sched.ticks);
    metric(out, "kairo_voice_scheduler_tick_overruns_total", "counter", sched.tick_overruns);
    metric(out, "kairo_voice_scheduler_compute_cost_ns_max", "gauge", cost_max);
    metric(out, "kairo_voice_scheduler_compute_cost_ns_avg", "gauge", cost_avg);
}

fn write_sources(out: &mut String, s: &TelemetrySummary, m: &AppMetrics) {
    if !s.playing_by_source.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_playing_by_source gauge");
        for (src, count) in &s.playing_by_source {
            let _ = writeln!(out, "kairo_playing_by_source{{source=\"{src}\"}} {count}");
        }
    }
    let loads = locked(&m.loadtracks);
    if !loads.is_empty() {
        let _ = writeln!(out, "# TYPE kairo_loadtracks_total counter");
        for ((source, result), count) in &*loads {
            let _ = writeln!(
                out,
                "kairo_loadtracks_total{{source=\"{source}\",result=\"{result}\"}} {count}"
            );
        }
    }
}

fn write_source_counter(
    out: &mut String,
    name: &str,
    entries: &std::collections::BTreeMap<&'static str, u64>,
) {
    if entries.is_empty() {
        return;
    }
    let _ = writeln!(out, "# TYPE {name} counter");
    for (source, count) in entries {
        let _ = writeln!(out, "{name}{{source=\"{source}\"}} {count}");
    }
}

fn write_plugins(out: &mut String, state: &AppState, m: &AppMetrics) {
    metric(out, "kairo_plugin_streams_active", "gauge", state.streams.active_count());
    metric(
        out,
        "kairo_plugin_streams_created_total",
        "counter",
        m.streams_created.load(Ordering::Relaxed),
    );
    metric(
        out,
        "kairo_plugin_stream_frames_total",
        "counter",
        m.stream_frames.load(Ordering::Relaxed),
    );
    metric(
        out,
        "kairo_plugin_stream_backpressure_total",
        "counter",
        m.stream_backpressure.load(Ordering::Relaxed),
    );
    metric(
        out,
        "kairo_plugin_streams_dropped_total",
        "counter",
        m.streams_dropped.load(Ordering::Relaxed),
    );
    metric(
        out,
        "kairo_plugin_rest_requests_total",
        "counter",
        m.plugin_rest_requests.load(Ordering::Relaxed),
    );
    metric(
        out,
        "kairo_plugin_rest_errors_total",
        "counter",
        m.plugin_rest_errors.load(Ordering::Relaxed),
    );
    let _ = writeln!(out, "# TYPE kairo_plugin_loaded gauge");
    for plugin in state.plugins.info() {
        let caps = plugin.capabilities.join(",");
        let _ = writeln!(
            out,
            "kairo_plugin_loaded{{plugin=\"{}\",version=\"{}\",capabilities=\"{}\"}} 1",
            escape_label(&plugin.name),
            escape_label(&plugin.version),
            escape_label(&caps),
        );
    }
}
