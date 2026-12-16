use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kairo_core::Millis;
use kairo_core::filters::Filters;
use kairo_core::track::{Track, TrackSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use songbird::Config as DriverConfig;
use songbird::driver::{Bitrate, Scheduler, SchedulerConfig, SchedulerMode};
use songbird::events::{Event, EventContext, EventHandler, TrackEvent};
use songbird::id::{ChannelId, GuildId as SbGuildId, UserId};
use songbird::tracks::{PlayMode, Track as SbTrack, TrackHandle};
use songbird::{ConnectionInfo, CoreEvent, Driver};

use super::GuildId;
use super::filter_chain::KairoFilterChain;
use crate::session::SessionStore;
use crate::sources::SourceRegistry;
use crate::tracks::encode_snapshot;
use crate::utils::{locked, now_millis};

static SHARED_SCHEDULER: LazyLock<Scheduler> = LazyLock::new(|| {
    let mut cfg = SchedulerConfig::default();
    if let Some(n) = NonZeroUsize::new(8) {
        cfg.strategy = SchedulerMode::MaxPerThread(n);
    }
    cfg.move_expensive_tasks = true;
    Scheduler::new(cfg)
});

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
    pub(crate) codecs: Arc<kairo_core::track::codec::TrackCodecs>,
    pub(crate) sessions: Arc<SessionStore>,
    pub(crate) session_id: String,
    pub(crate) bitrate: Bitrate,
    pub(crate) update_interval: Duration,
    pub(crate) connect_timeout: Duration,
}

struct ActiveTrack {
    generation: u64,
    track: Track,
    handle: TrackHandle,
    end_reason: Arc<Mutex<Option<&'static str>>>,
    end_time_ms: Option<u64>,
}

impl Clone for ActiveTrack {
    fn clone(&self) -> Self {
        Self {
            generation: self.generation,
            track: self.track.make_clone(),
            handle: self.handle.clone(),
            end_reason: Arc::clone(&self.end_reason),
            end_time_ms: self.end_time_ms,
        }
    }
}

pub(crate) struct PlayerSnapshot {
    pub(crate) track: Option<TrackSnapshot>,
    pub(crate) position: u64,
    pub(crate) volume: u16,
    pub(crate) paused: bool,
    pub(crate) connected: bool,
    pub(crate) ping: i64,
    pub(crate) voice: VoiceState,
    pub(crate) filters: Map<String, Value>,
}

pub(crate) struct GuildPlayer {
    guild_id: GuildId,
    runtime: PlayerRuntime,
    driver: Mutex<Option<Driver>>,
    voice_connect: tokio::sync::Mutex<()>,
    current: Mutex<Option<ActiveTrack>>,
    generation: AtomicU64,
    volume: AtomicU16,
    paused: AtomicBool,
    connected: Arc<AtomicBool>,
    voice: Mutex<VoiceState>,
    filters: Mutex<Filters>,
    filters_wire: Mutex<Map<String, Value>>,
}

impl GuildPlayer {
    pub(crate) fn new(guild_id: GuildId, runtime: PlayerRuntime) -> Arc<Self> {
        let mut filters_wire = Map::new();
        filters_wire.insert(String::from("pluginFilters"), Value::Object(Map::new()));
        Arc::new(Self {
            guild_id,
            runtime,
            driver: Mutex::new(None),
            voice_connect: tokio::sync::Mutex::new(()),
            current: Mutex::new(None),
            generation: AtomicU64::new(0),
            volume: AtomicU16::new(100),
            paused: AtomicBool::new(false),
            connected: Arc::new(AtomicBool::new(false)),
            voice: Mutex::new(VoiceState::default()),
            filters: Mutex::new(Filters::default()),
            filters_wire: Mutex::new(filters_wire),
        })
    }

    pub(crate) const fn guild_id(&self) -> GuildId {
        self.guild_id
    }

    pub(crate) fn codecs(&self) -> &kairo_core::track::codec::TrackCodecs {
        &self.runtime.codecs
    }

    pub(crate) fn is_playing(&self) -> bool {
        locked(&self.current).is_some() && !self.paused.load(Ordering::Acquire)
    }

    pub(crate) async fn snapshot(&self) -> PlayerSnapshot {
        let active = locked(&self.current).clone();
        let (track, position) = match active {
            Some(active) => {
                let pos = match active.handle.get_info().await {
                    Ok(info) => u64::try_from(info.position.as_millis()).unwrap_or(u64::MAX),
                    Err(_) => active.track.initial_position().get(),
                };
                (Some(active.track.snapshot(Millis::new(pos))), pos)
            }
            None => (None, 0),
        };
        let (connected, ping) = self.connection_state();
        PlayerSnapshot {
            track,
            position,
            volume: self.volume.load(Ordering::Acquire),
            paused: self.paused.load(Ordering::Acquire),
            connected,
            ping,
            voice: locked(&self.voice).clone(),
            filters: locked(&self.filters_wire).clone(),
        }
    }

    pub(crate) async fn update_message(&self) -> Option<String> {
        let snap = self.snapshot().await;
        encode_player_update(self.guild_id, snap.position, snap.connected, snap.ping)
    }

    pub(crate) fn connection_state(&self) -> (bool, i64) {
        let connected = self.connected.load(Ordering::Acquire);
        let ping = if connected {
            locked(&self.driver).as_ref().map_or(-1, Driver::ping_millis)
        } else {
            -1
        };
        (connected, ping)
    }

    pub(crate) async fn connect_voice(
        self: &Arc<Self>,
        channel_id: u64,
        user_id: u64,
        voice: VoiceState,
    ) -> Result<bool, String> {
        let _guard = self.voice_connect.lock().await;
        if *locked(&self.voice) == voice && self.connected.load(Ordering::Acquire) {
            return Ok(false);
        }
        let Some(channel) = std::num::NonZeroU64::new(channel_id) else {
            return Err(String::from("channelId must be non-zero"));
        };
        let Some(user) = std::num::NonZeroU64::new(user_id) else {
            return Err(String::from("userId must be non-zero"));
        };
        let Some(guild) = std::num::NonZeroU64::new(self.guild_id.get()) else {
            return Err(String::from("guildId must be non-zero"));
        };

        let driver = self.ensure_driver();
        let mut driver_conn = driver.clone();
        let info = ConnectionInfo {
            channel_id: ChannelId(channel),
            endpoint: voice.endpoint.clone(),
            guild_id: SbGuildId(guild),
            session_id: voice.session_id.clone(),
            token: voice.token.clone(),
            user_id: UserId(user),
        };
        driver_conn.connect(info).await.map_err(|e| e.to_string())?;
        self.connected.store(true, Ordering::Release);
        *locked(&self.voice) = voice;
        Ok(true)
    }

    fn ensure_driver(self: &Arc<Self>) -> Driver {
        let mut guard = locked(&self.driver);
        if let Some(driver) = guard.as_ref() {
            return driver.clone();
        }
        let cfg = DriverConfig::default()
            .use_softclip(true)
            .driver_timeout(Some(self.runtime.connect_timeout))
            .scheduler(SHARED_SCHEDULER.clone());
        let mut driver = Driver::new(cfg);
        driver.set_bitrate(self.runtime.bitrate);
        let filters = *locked(&self.filters);
        if let Ok(chain) = KairoFilterChain::new(filters) {
            driver.set_filters(vec![Box::new(chain)]);
        }
        driver.add_global_event(
            Event::Core(CoreEvent::DriverDisconnect),
            DriverDisconnectHandler { player: Arc::downgrade(self) },
        );
        driver.add_global_event(
            Event::Periodic(self.runtime.update_interval, None),
            PeriodicUpdateHandler { player: Arc::downgrade(self) },
        );
        *guard = Some(driver.clone());
        driver
    }

    pub(crate) async fn play(
        self: &Arc<Self>,
        mut track: Track,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
        pause: bool,
    ) -> Result<(), String> {
        let input = self.runtime.sources.open_input(&track).await?;
        let pos_ms = start_ms.unwrap_or_else(|| track.initial_position().get());
        track.set_initial_position(Millis::new(pos_ms));
        let snapshot = track.snapshot(Millis::new(pos_ms));

        let vol = self.volume.load(Ordering::Acquire) as f32 / 100.0;
        let mut sb_track = SbTrack::from(input).volume(vol);
        if pause {
            sb_track = sb_track.pause();
        }

        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let end_reason = Arc::new(Mutex::new(None));

        let mut driver = self.ensure_driver();
        if let Some(prev) = locked(&self.current).take() {
            *locked(&prev.end_reason) = Some("replaced");
        }
        let handle = driver.play_only(sb_track);

        let _ = handle.add_event(
            Event::Track(TrackEvent::End),
            TrackEndHandler {
                player: Arc::downgrade(self),
                generation,
                track: track.make_clone(),
                end_reason: Arc::clone(&end_reason),
            },
        );
        let _ = handle.add_event(
            Event::Track(TrackEvent::Error),
            TrackErrorHandler {
                player: Arc::downgrade(self),
                track: track.make_clone(),
                end_reason: Arc::clone(&end_reason),
            },
        );
        if let Some(end_ms) = end_ms {
            let _ = handle.add_event(
                Event::Periodic(Duration::from_millis(50), None),
                EndTimeWatchHandler {
                    end_ms,
                    end_reason: Arc::clone(&end_reason),
                    handle: handle.clone(),
                },
            );
        }

        if pos_ms > 0 {
            let _ = handle.seek_async(Duration::from_millis(pos_ms)).await;
        }

        self.paused.store(pause, Ordering::Release);
        *locked(&self.current) =
            Some(ActiveTrack { generation, track, handle, end_reason, end_time_ms: end_ms });
        self.runtime.sessions.set_player_playing(&self.runtime.session_id, self.guild_id, !pause);

        if let Ok(wire_track) = encode_snapshot(&snapshot, &self.runtime.codecs) {
            let msg = json!({
                "op": "event",
                "type": "TrackStartEvent",
                "guildId": self.guild_id.to_string(),
                "track": wire_track,
            })
            .to_string();
            self.runtime.sessions.send_lifecycle(&self.runtime.session_id, msg).await;
        }
        Ok(())
    }

    pub(crate) fn stop(&self) {
        if let Some(active) = locked(&self.current).as_ref() {
            *locked(&active.end_reason) = Some("stopped");
            let _ = active.handle.stop();
        }
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if let Some(active) = locked(&self.current).as_ref() {
            if paused {
                let _ = active.handle.pause();
            } else {
                let _ = active.handle.play();
            }
            self.runtime.sessions.set_player_playing(
                &self.runtime.session_id,
                self.guild_id,
                !paused,
            );
        }
    }

    pub(crate) fn set_volume(&self, volume: u16) {
        let clamped = volume.min(1000);
        self.volume.store(clamped, Ordering::Release);
        if let Some(active) = locked(&self.current).as_ref() {
            let _ = active.handle.set_volume(f32::from(clamped) / 100.0);
        }
    }

    pub(crate) async fn seek(&self, position_ms: u64) -> Result<(), String> {
        let handle = locked(&self.current).as_ref().map(|a| a.handle.clone());
        if let Some(handle) = handle {
            handle
                .seek_async(Duration::from_millis(position_ms))
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub(crate) fn set_end_time(&self, end_ms: Option<u64>) {
        if let Some(active) = locked(&self.current).as_mut() {
            active.end_time_ms = end_ms;
            if let Some(end_ms) = end_ms {
                let _ = active.handle.add_event(
                    Event::Periodic(Duration::from_millis(50), None),
                    EndTimeWatchHandler {
                        end_ms,
                        end_reason: Arc::clone(&active.end_reason),
                        handle: active.handle.clone(),
                    },
                );
            }
        }
    }

    pub(crate) fn set_filters(
        &self,
        filters: Filters,
        wire: Map<String, Value>,
    ) -> Result<(), String> {
        let chain = KairoFilterChain::new(filters).map_err(|e| e.to_string())?;
        *locked(&self.filters) = filters;
        *locked(&self.filters_wire) = wire;
        if let Some(driver) = locked(&self.driver).as_mut() {
            driver.set_filters(vec![Box::new(chain)]);
        }
        Ok(())
    }

    pub(crate) async fn shutdown(&self) {
        let _guard = self.voice_connect.lock().await;
        if let Some(active) = locked(&self.current).take() {
            *locked(&active.end_reason) = Some("cleanup");
            let _ = active.handle.stop();
        }
        if let Some(mut driver) = locked(&self.driver).take() {
            driver.stop();
            driver.leave();
        }
        self.connected.store(false, Ordering::Release);
        self.runtime.sessions.set_player_playing(&self.runtime.session_id, self.guild_id, false);
    }

    pub(crate) fn has_active_track(&self) -> bool {
        locked(&self.current).is_some()
    }
}

struct TrackEndHandler {
    player: std::sync::Weak<GuildPlayer>,
    generation: u64,
    track: Track,
    end_reason: Arc<Mutex<Option<&'static str>>>,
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

        {
            let mut current = locked(&player.current);
            if current.as_ref().is_some_and(|a| a.generation == self.generation) {
                *current = None;
                player.runtime.sessions.set_player_playing(
                    &player.runtime.session_id,
                    player.guild_id,
                    false,
                );
            }
        }

        let snap = self.track.snapshot(self.track.initial_position());
        if let Ok(wire_track) = encode_snapshot(&snap, &player.runtime.codecs) {
            let msg = json!({
                "op": "event",
                "type": "TrackEndEvent",
                "guildId": player.guild_id.to_string(),
                "track": wire_track,
                "reason": reason,
            })
            .to_string();
            player.runtime.sessions.send_lifecycle(&player.runtime.session_id, msg).await;
        }
        Some(Event::Cancel)
    }
}

struct TrackErrorHandler {
    player: std::sync::Weak<GuildPlayer>,
    track: Track,
    end_reason: Arc<Mutex<Option<&'static str>>>,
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
        let snap = self.track.snapshot(self.track.initial_position());
        if let Ok(wire_track) = encode_snapshot(&snap, &player.runtime.codecs) {
            let payload = json!({
                "op": "event",
                "type": "TrackExceptionEvent",
                "guildId": player.guild_id.to_string(),
                "track": wire_track,
                "exception": {
                    "message": message,
                    "severity": "common",
                    "cause": message,
                },
            })
            .to_string();
            player.runtime.sessions.send_lifecycle(&player.runtime.session_id, payload).await;
        }
        None
    }
}

struct EndTimeWatchHandler {
    end_ms: u64,
    end_reason: Arc<Mutex<Option<&'static str>>>,
    handle: TrackHandle,
}

#[async_trait]
impl EventHandler for EndTimeWatchHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        if let EventContext::Track(tracks) = ctx
            && let Some((state, _)) = tracks.first()
            && u64::try_from(state.position.as_millis()).unwrap_or(0) >= self.end_ms
        {
            *locked(&self.end_reason) = Some("finished");
            let _ = self.handle.stop();
            return Some(Event::Cancel);
        }
        None
    }
}

struct DriverDisconnectHandler {
    player: std::sync::Weak<GuildPlayer>,
}

#[async_trait]
impl EventHandler for DriverDisconnectHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        player.connected.store(false, Ordering::Release);
        if let EventContext::DriverDisconnect(data) = ctx {
            let (code, reason, by_remote) = match &data.reason {
                Some(songbird::events::context_data::DisconnectReason::WsClosed(Some(code))) => {
                    (*code as u16, format!("{code:?}"), true)
                }
                Some(other) => (1000, format!("{other:?}"), false),
                None => (1000, String::from("disconnected"), false),
            };
            let msg = json!({
                "op": "event",
                "type": "WebSocketClosedEvent",
                "guildId": player.guild_id.to_string(),
                "code": code,
                "reason": reason,
                "byRemote": by_remote,
            })
            .to_string();
            player.runtime.sessions.send_lifecycle(&player.runtime.session_id, msg).await;
        }
        None
    }
}

struct PeriodicUpdateHandler {
    player: std::sync::Weak<GuildPlayer>,
}

#[async_trait]
impl EventHandler for PeriodicUpdateHandler {
    async fn act(&self, _ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        if player.has_active_track()
            && let Some(msg) = player.update_message().await
        {
            player.runtime.sessions.send_update(&player.runtime.session_id, player.guild_id, msg);
        }
        None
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

pub(crate) fn parse_guild_id(raw: &str) -> Option<GuildId> {
    u64::from_str(raw).ok().map(GuildId::new)
}
