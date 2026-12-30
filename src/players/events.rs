use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use kairo_core::Millis;
use kairo_core::track::Track;
use serde_json::json;
use songbird::events::context_data::DisconnectReason;
use songbird::events::{Event, EventContext, EventHandler};
use songbird::model::CloseCode;
use songbird::tracks::PlayMode;

use super::GuildId;
use super::player::GuildPlayer;
use crate::rest::tracks::encode_snapshot;
use crate::utils::{locked, now_millis};

pub(crate) struct TrackEndHandler {
    pub(crate) player: Weak<GuildPlayer>,
    pub(crate) generation: u64,
    pub(crate) track: Track,
    pub(crate) end_reason: Arc<Mutex<Option<&'static str>>>,
    pub(crate) end_emitted: Arc<AtomicBool>,
}

#[async_trait]
impl EventHandler for TrackEndHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        let reason = locked(&self.end_reason).take().unwrap_or_else(|| match ctx {
            EventContext::Track(tracks)
                if tracks
                    .first()
                    .is_some_and(|(s, _)| matches!(s.playing, PlayMode::Errored(_))) =>
            {
                "loadFailed"
            }
            _ => "finished",
        });

        player.handle_track_end(self.generation, &self.track, &self.end_emitted, reason).await;
        Some(Event::Cancel)
    }
}

pub(crate) struct TrackErrorHandler {
    pub(crate) player: Weak<GuildPlayer>,
    pub(crate) track: Track,
    pub(crate) end_reason: Arc<Mutex<Option<&'static str>>>,
}

#[async_trait]
impl EventHandler for TrackErrorHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        *locked(&self.end_reason) = Some("loadFailed");
        let message = match ctx {
            EventContext::Track(tracks) => tracks
                .first()
                .and_then(|(s, _)| match &s.playing {
                    PlayMode::Errored(err) => Some(format!("{err:?}")),
                    _ => None,
                })
                .unwrap_or_else(|| String::from("track playback failed")),
            _ => String::from("track playback failed"),
        };
        player.emit_track_exception(&self.track, &message).await;
        None
    }
}

pub(crate) struct TrackWatchHandler {
    pub(crate) player: Weak<GuildPlayer>,
    pub(crate) generation: u64,
    pub(crate) end_ms: Arc<Mutex<Option<u64>>>,
    pub(crate) end_reason: Arc<Mutex<Option<&'static str>>>,
}

#[async_trait]
impl EventHandler for TrackWatchHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        let EventContext::Track(tracks) = ctx else {
            return None;
        };
        let (state, handle) = tracks.first()?;
        let pos_ms = u64::try_from(state.position.as_millis()).unwrap_or(0);
        let play_time_ms = u64::try_from(state.play_time.as_millis()).unwrap_or(0);
        if let Some(limit) = *locked(&self.end_ms)
            && pos_ms >= limit
        {
            *locked(&self.end_reason) = Some("finished");
            let _ = handle.stop();
            return Some(Event::Cancel);
        }
        player.on_track_tick(self.generation, pos_ms, play_time_ms);
        None
    }
}

pub(crate) struct DriverConnectHandler {
    pub(crate) player: Weak<GuildPlayer>,
}

#[async_trait]
impl EventHandler for DriverConnectHandler {
    async fn act(&self, _ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        player.sync_connected();
        None
    }
}

pub(crate) struct DriverDisconnectHandler {
    pub(crate) player: Weak<GuildPlayer>,
}

#[async_trait]
impl EventHandler for DriverDisconnectHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        // Reconcile against live driver state so a queued disconnect cannot clobber a newer connection.
        player.sync_connected();
        if let EventContext::DriverDisconnect(data) = ctx {
            let (code, reason, by_remote) = disconnect_details(data.reason);
            player.runtime.metrics.record_voice_disconnect(code, by_remote);
            let msg = json!({
                "op": "event",
                "type": "WebSocketClosedEvent",
                "guildId": player.guild_id().to_string(),
                "code": code,
                "reason": reason,
                "byRemote": by_remote,
            })
            .to_string();
            player.send_lifecycle(msg).await;
        }
        None
    }
}

fn close_reason(code: CloseCode) -> &'static str {
    match code {
        CloseCode::UnknownOpcode => "Unknown opcode",
        CloseCode::InvalidPayload => "Failed to decode payload",
        CloseCode::NotAuthenticated => "Not authenticated",
        CloseCode::AuthenticationFailed => "Authentication failed",
        CloseCode::AlreadyAuthenticated => "Already authenticated",
        CloseCode::SessionInvalid => "Session no longer valid",
        CloseCode::SessionTimeout => "Session timeout",
        CloseCode::ServerNotFound => "Server not found",
        CloseCode::UnknownProtocol => "Unknown protocol",
        CloseCode::Disconnected => "Disconnected",
        CloseCode::VoiceServerCrash => "Voice server crashed",
        CloseCode::UnknownEncryptionMode => "Unknown encryption mode",
        CloseCode::DaveProtocolRequired => "DAVE protocol required",
        CloseCode::BadRequest => "Bad request",
        CloseCode::RateLimited => "Disconnected due to rate limit",
        CloseCode::CallTerminated => "Call terminated",
    }
}

fn disconnect_details(reason: Option<DisconnectReason>) -> (u16, &'static str, bool) {
    match reason {
        Some(DisconnectReason::WsClosed(Some(code))) => (code as u16, close_reason(code), true),
        Some(DisconnectReason::WsClosed(None)) => (1006, "WebSocket connection closed", true),
        Some(DisconnectReason::TimedOut) => (1006, "Voice connection timed out", true),
        Some(DisconnectReason::Io) => (1006, "Voice connection I/O error", true),
        Some(DisconnectReason::ProtocolViolation) => (1002, "Voice protocol violation", true),
        Some(DisconnectReason::Internal) => (1011, "Internal voice driver error", false),
        Some(DisconnectReason::AttemptDiscarded) => (1000, "Connection attempt superseded", false),
        Some(DisconnectReason::Requested) | None => (1000, "Disconnected", false),
        Some(_) => (1000, "Disconnected", false),
    }
}

pub(crate) fn encode_player_update(
    guild_id: GuildId,
    position: u64,
    connected: bool,
    ping: i64,
) -> Option<String> {
    serde_json::to_string(&json!({
        "op": "playerUpdate",
        "guildId": guild_id.to_string(),
        "state": {
            "time": now_millis(),
            "position": position,
            "connected": connected,
            "ping": ping,
        }
    }))
    .ok()
}

impl GuildPlayer {
    pub(super) async fn emit_track_start(&self, track: &Track, pos_ms: u64) {
        let source = track.info().map_or("unknown", |i| i.source_name.as_str());
        self.runtime.metrics.record_track_start(source);
        let snapshot = track.snapshot(Millis::new(pos_ms));
        if let Ok(wire_track) = encode_snapshot(&snapshot, self.codecs()) {
            let msg = json!({
                "op": "event",
                "type": "TrackStartEvent",
                "guildId": self.guild_id.to_string(),
                "track": wire_track,
            })
            .to_string();
            self.emit_plugin_event(
                "track.start",
                json!({ "track": wire_track, "position": pos_ms }),
            );
            self.send_lifecycle(msg).await;
        }
    }

    pub(super) async fn emit_track_end(&self, track: &Track, reason: &'static str) {
        self.runtime.metrics.record_track_end(reason);
        let snap = track.snapshot(track.initial_position());
        if let Ok(wire_track) = encode_snapshot(&snap, self.codecs()) {
            let msg = json!({
                "op": "event",
                "type": "TrackEndEvent",
                "guildId": self.guild_id.to_string(),
                "track": wire_track,
                "reason": reason,
            })
            .to_string();
            self.emit_plugin_event("track.end", json!({ "track": wire_track, "reason": reason }));
            self.send_lifecycle(msg).await;
        }
    }

    pub(super) async fn emit_track_exception(&self, track: &Track, message: &str) {
        let source = track.info().map_or("unknown", |i| i.source_name.as_str());
        self.runtime.metrics.record_track_exception(source);
        let snap = track.snapshot(track.initial_position());
        if let Ok(wire_track) = encode_snapshot(&snap, self.codecs()) {
            let payload = json!({
                "op": "event",
                "type": "TrackExceptionEvent",
                "guildId": self.guild_id.to_string(),
                "track": wire_track,
                "exception": {
                    "message": message,
                    "severity": "common",
                    "cause": message,
                },
            })
            .to_string();
            self.emit_plugin_event(
                "track.exception",
                json!({ "track": wire_track, "message": message }),
            );
            self.send_lifecycle(payload).await;
        }
    }

    pub(super) async fn emit_track_stuck(&self, track: &Track, pos_ms: u64, threshold_ms: u64) {
        let source = track.info().map_or("unknown", |i| i.source_name.as_str());
        self.runtime.metrics.record_track_stuck(source);
        let snap = track.snapshot(Millis::new(pos_ms));
        if let Ok(wire_track) = encode_snapshot(&snap, self.codecs()) {
            let payload = json!({
                "op": "event",
                "type": "TrackStuckEvent",
                "guildId": self.guild_id.to_string(),
                "track": wire_track,
                "thresholdMs": threshold_ms,
            })
            .to_string();
            self.emit_plugin_event(
                "track.stuck",
                json!({ "track": wire_track, "position": pos_ms, "thresholdMs": threshold_ms }),
            );
            self.send_lifecycle(payload).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use kairo_core::track::codec::TrackCodecs;
    use kairo_core::track::{TrackBuilder, TrackInfo};
    use kairo_core::{Millis, SourceReference};
    use kairo_sources::{AudioSourcesConfig, LyricsConfig, SourceRegistry, SourcesConfig};
    use songbird::driver::{Bitrate, Scheduler};
    use songbird::input::Input;
    use songbird::tracks::Track as SbTrack;
    use tokio::sync::{mpsc, watch};

    use super::*;
    use crate::players::settings::PlayerRuntime;
    use crate::players::transition::{ActiveTrack, StuckState};
    use crate::server::session::{SessionSink, SessionStore, UpdateQueue};
    use crate::telemetry::metrics::AppMetrics;

    #[tokio::test]
    async fn track_stuck_fires_once_after_arming_and_leaves_track_active() {
        let sources = Arc::new(
            SourceRegistry::new(
                &AudioSourcesConfig::default(),
                &SourcesConfig::default(),
                &LyricsConfig::default(),
                Duration::from_secs(5),
            )
            .unwrap(),
        );
        let sessions = Arc::new(SessionStore::new(60));
        sessions.reserve_for("s1", 1);
        let updates = Arc::new(UpdateQueue::default());
        let (msg_tx, mut msg_rx) = mpsc::channel(16);
        let (cancel_tx, _cancel_rx) = watch::channel(None);
        sessions.attach_sink(
            "s1",
            SessionSink { messages: msg_tx, updates: Arc::clone(&updates), cancel: cancel_tx },
        );
        let runtime = PlayerRuntime {
            sources,
            codecs: Arc::new(TrackCodecs::new()),
            sessions,
            audio_bus: Arc::new(crate::plugins::AudioBus::new()),
            metrics: Arc::new(AppMetrics::default()),
            scheduler: Scheduler::default(),
            session_id: String::from("s1"),
            bitrate: Bitrate::Bits(128_000),
            connect_timeout: Duration::from_secs(5),
            default_crossfade: None,
            frame_buffer_duration: Duration::from_secs(5),
            start: Instant::now(),
            stuck_threshold: Duration::from_millis(120),
            plugins: std::sync::Weak::new(),
        };
        let player = GuildPlayer::new(GuildId::parse("1").unwrap(), runtime);
        let track = TrackBuilder::new(
            SourceReference::new("id1"),
            TrackInfo {
                identifier: "id1".into(),
                is_seekable: true,
                author: "a".into(),
                length: Some(Millis::new(60_000)),
                is_stream: false,
                title: "t".into(),
                uri: Some("http://localhost/id1.mp3".into()),
                artwork_url: None,
                isrc: None,
                source_name: "http".into(),
            },
        )
        .source_data(kairo_core::track::SourceData::Probe {
            name: String::from("mp3"),
            parameters: None,
        })
        .build();
        let sb = SbTrack::from(Input::from(Vec::<u8>::new()));
        let handle = player.with_driver(|d| d.play_only(sb));
        *locked(&player.current) = Some(ActiveTrack {
            generation: 1,
            track,
            handle,
            end_reason: Arc::new(Mutex::new(None)),
            end_emitted: Arc::new(AtomicBool::new(false)),
            end_ms: Arc::new(Mutex::new(None)),
            last_pos_ms: Arc::new(AtomicU64::new(0)),
            stuck: Arc::new(StuckState::default()),
        });
        player.generation.store(1, Ordering::Release);

        // Unarmed before first frame: waiting > threshold must not emit.
        tokio::time::sleep(Duration::from_millis(140)).await;
        player.check_stuck().await;
        assert!(msg_rx.try_recv().is_err());

        // Arm on first frame, pause beyond threshold, then resume: must not false-trigger.
        player.on_track_tick(1, 20, 20);
        player.set_paused(true);
        tokio::time::sleep(Duration::from_millis(140)).await;
        player.set_paused(false);
        player.check_stuck().await;
        assert!(msg_rx.try_recv().is_err());

        // Real stall while unpaused & armed: emits TrackStuckEvent once + update, keeps track.
        tokio::time::sleep(Duration::from_millis(140)).await;
        player.check_stuck().await;
        player.check_stuck().await;
        let ev = msg_rx.try_recv().expect("expected TrackStuckEvent");
        assert!(ev.contains("\"type\":\"TrackStuckEvent\"") && ev.contains("\"thresholdMs\":120"));
        assert!(msg_rx.try_recv().is_err(), "TrackStuckEvent must fire only once");
        assert_eq!(updates.drain().len(), 1);
        assert!(player.has_active_track());
    }

    #[tokio::test]
    async fn stress_8_guilds_shared_worker_watchdog_fires_track_stuck_on_not_ready_stall() {
        let sources = Arc::new(
            SourceRegistry::new(
                &AudioSourcesConfig::default(),
                &SourcesConfig::default(),
                &LyricsConfig::default(),
                Duration::from_secs(5),
            )
            .unwrap(),
        );
        let sessions = Arc::new(SessionStore::new(60));
        let updates = Arc::new(UpdateQueue::default());
        let shared_scheduler = super::super::build_scheduler();

        let mut players = Vec::with_capacity(8);
        let mut msg_rxs = Vec::with_capacity(8);
        for g in 0..8u64 {
            let sid = format!("s{g}");
            sessions.reserve_for(&sid, g + 1);
            let (tx, rx) = mpsc::channel(16);
            msg_rxs.push(rx);
            sessions.attach_sink(
                &sid,
                SessionSink {
                    messages: tx,
                    updates: Arc::clone(&updates),
                    cancel: watch::channel(None).0,
                },
            );
            let runtime = PlayerRuntime {
                sources: Arc::clone(&sources),
                codecs: Arc::new(TrackCodecs::new()),
                sessions: Arc::clone(&sessions),
                audio_bus: Arc::new(crate::plugins::AudioBus::new()),
                metrics: Arc::new(AppMetrics::default()),
                scheduler: shared_scheduler.clone(),
                session_id: sid,
                bitrate: Bitrate::Bits(128_000),
                connect_timeout: Duration::from_secs(5),
                default_crossfade: None,
                frame_buffer_duration: Duration::from_secs(5),
                start: Instant::now(),
                stuck_threshold: Duration::from_secs(2),
                plugins: std::sync::Weak::new(),
            };
            let guild_id = GuildId::parse(&(g + 100).to_string()).unwrap();
            let player = GuildPlayer::new(guild_id, runtime);
            let track = TrackBuilder::new(
                SourceReference::new(format!("id{g}")),
                TrackInfo {
                    identifier: format!("id{g}"),
                    is_seekable: true,
                    author: "a".into(),
                    length: Some(Millis::new(60_000)),
                    is_stream: false,
                    title: "t".into(),
                    uri: Some(format!("http://localhost/id{g}.mp3")),
                    artwork_url: None,
                    isrc: None,
                    source_name: "http".into(),
                },
            )
            .source_data(kairo_core::track::SourceData::Probe {
                name: String::from("mp3"),
                parameters: None,
            })
            .build();
            let sb = SbTrack::from(Input::from(Vec::<u8>::new()));
            let handle = player.with_driver(|d| d.play_only(sb));
            *locked(&player.current) = Some(ActiveTrack {
                generation: 1,
                track,
                handle,
                end_reason: Arc::new(Mutex::new(None)),
                end_emitted: Arc::new(AtomicBool::new(false)),
                end_ms: Arc::new(Mutex::new(None)),
                last_pos_ms: Arc::new(AtomicU64::new(0)),
                stuck: Arc::new(StuckState::default()),
            });
            player.generation.store(1, Ordering::Release);
            player.on_track_tick(1, 1000, 1000);
            players.push(player);
        }

        // Spawn real 1s Kairo watchdog loop across all 8 players (no manual single check_stuck call).
        let watchdog_players = players.clone();
        let watchdog = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.tick().await;
            for _ in 0..4 {
                interval.tick().await;
                for p in &watchdog_players {
                    p.check_stuck().await;
                }
            }
        });

        // Healthy guilds 0..7 advance position every 20ms; Guild 7 stalls in NotReady (frozen at 1000ms) for 3.2s.
        let mut tick_ms = 1000u64;
        for _ in 0..160 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            tick_ms += 20;
            for p in &players[..7] {
                p.on_track_tick(1, tick_ms, tick_ms);
            }
        }
        watchdog.await.unwrap();

        for (idx, rx) in msg_rxs[..7].iter_mut().enumerate() {
            assert!(rx.try_recv().is_err(), "healthy guild {idx} must not emit TrackStuckEvent");
        }
        let stuck_ev = msg_rxs[7]
            .try_recv()
            .expect("Guild 7 must emit TrackStuckEvent via 1s watchdog on NotReady stall");
        assert!(
            stuck_ev.contains("\"type\":\"TrackStuckEvent\"")
                && stuck_ev.contains("\"thresholdMs\":2000")
        );
        assert!(msg_rxs[7].try_recv().is_err(), "TrackStuckEvent must fire once");

        // Recover Guild 7 cleanly without position jump.
        players[7].on_track_tick(1, 1020, 1020);
        let cur = locked(&players[7].current);
        assert_eq!(cur.as_ref().unwrap().last_pos_ms.load(Ordering::Acquire), 1020);
    }
}
