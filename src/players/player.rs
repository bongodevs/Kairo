use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kairo_core::Millis;
use kairo_core::filters::Filters;
use kairo_core::track::codec::TrackCodecs;
use kairo_core::track::{Track, TrackSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use songbird::Config as DriverConfig;
use songbird::driver::{Bitrate, Scheduler, SchedulerConfig, SchedulerMode};
use songbird::events::{Event, EventData, TrackEvent};
use songbird::id::{ChannelId, GuildId as SbGuildId, UserId};
use songbird::tracks::{Track as SbTrack, TrackHandle};
use songbird::{ConnectionInfo, CoreEvent, Driver};

use super::GuildId;
use super::events::{
    DriverDisconnectHandler, EndTimeWatchHandler, TrackEndHandler, TrackErrorHandler,
    encode_player_update,
};
use super::filter_chain::KairoFilterChain;
use crate::session::SessionStore;
use crate::sources::SourceRegistry;
use crate::tracks::encode_snapshot;
use crate::utils::locked;

pub(crate) fn build_scheduler() -> Scheduler {
    let mut cfg = SchedulerConfig::default();
    if let Some(n) = NonZeroUsize::new(8) {
        cfg.strategy = SchedulerMode::MaxPerThread(n);
    }
    cfg.move_expensive_tasks = true;
    Scheduler::new(cfg)
}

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
    pub(crate) scheduler: Scheduler,
    pub(crate) session_id: String,
    pub(crate) bitrate: Bitrate,
    pub(crate) connect_timeout: Duration,
}

struct ActiveTrack {
    generation: u64,
    track: Track,
    handle: TrackHandle,
    end_reason: Arc<Mutex<Option<&'static str>>>,
}

impl Clone for ActiveTrack {
    fn clone(&self) -> Self {
        Self {
            generation: self.generation,
            track: self.track.make_clone(),
            handle: self.handle.clone(),
            end_reason: Arc::clone(&self.end_reason),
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
    pub(crate) connected: Arc<AtomicBool>,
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

    pub(crate) fn codecs(&self) -> &TrackCodecs {
        &self.runtime.codecs
    }

    pub(crate) fn is_playing(&self) -> bool {
        locked(&self.current).is_some() && !self.paused.load(Ordering::Acquire)
    }

    pub(crate) fn has_active_track(&self) -> bool {
        locked(&self.current).is_some()
    }

    pub(crate) async fn snapshot(&self) -> PlayerSnapshot {
        let active = locked(&self.current).clone();
        let (connected, ping) = self.connection_state();
        let (track, position) = match active {
            Some(active) => {
                let fallback = active.track.initial_position().get();
                let pos = if connected {
                    match tokio::time::timeout(Duration::from_millis(50), active.handle.get_info())
                        .await
                    {
                        Ok(Ok(info)) => {
                            u64::try_from(info.position.as_millis()).unwrap_or(u64::MAX)
                        }
                        _ => fallback,
                    }
                } else {
                    fallback
                };
                (Some(active.track.snapshot(Millis::new(pos))), pos)
            }
            None => (None, 0),
        };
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

    pub(crate) async fn emit_update(&self) {
        if let Some(msg) = self.update_message().await {
            self.runtime.sessions.send_update(&self.runtime.session_id, self.guild_id, msg);
        }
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

        let connect_fut = self.with_driver(|driver| {
            let info = ConnectionInfo {
                channel_id: ChannelId(channel),
                endpoint: voice.endpoint.clone(),
                guild_id: SbGuildId(guild),
                session_id: voice.session_id.clone(),
                token: voice.token.clone(),
                user_id: UserId(user),
            };
            driver.connect(info)
        });
        connect_fut.await.map_err(|e| e.to_string())?;
        self.connected.store(true, Ordering::Release);
        *locked(&self.voice) = voice;
        Ok(true)
    }

    fn with_driver<R>(self: &Arc<Self>, f: impl FnOnce(&mut Driver) -> R) -> R {
        let mut guard = locked(&self.driver);
        let driver = guard.get_or_insert_with(|| {
            let cfg = DriverConfig::default()
                .use_softclip(true)
                .driver_timeout(Some(self.runtime.connect_timeout))
                .scheduler(self.runtime.scheduler.clone());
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
            driver
        });
        f(driver)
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

        let vol = f32::from(self.volume.load(Ordering::Acquire)) / 100.0;
        let mut sb_track = SbTrack::from(input).volume(vol);
        if pause {
            sb_track = sb_track.pause();
        }

        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let end_reason = Arc::new(Mutex::new(None));

        sb_track.events.add_event(
            EventData::new(
                Event::Track(TrackEvent::End),
                TrackEndHandler {
                    player: Arc::downgrade(self),
                    generation,
                    track: track.make_clone(),
                    end_reason: Arc::clone(&end_reason),
                },
            ),
            Duration::ZERO,
        );
        sb_track.events.add_event(
            EventData::new(
                Event::Track(TrackEvent::Error),
                TrackErrorHandler {
                    player: Arc::downgrade(self),
                    track: track.make_clone(),
                    end_reason: Arc::clone(&end_reason),
                },
            ),
            Duration::ZERO,
        );

        let handle = self.with_driver(|driver| {
            if let Some(prev) = locked(&self.current).take() {
                *locked(&prev.end_reason) = Some("replaced");
            }
            driver.play_only(sb_track)
        });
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
        *locked(&self.current) = Some(ActiveTrack { generation, track, handle, end_reason });
        self.runtime.sessions.set_player_playing(&self.runtime.session_id, self.guild_id, !pause);

        if let Ok(wire_track) = encode_snapshot(&snapshot, &self.runtime.codecs) {
            let msg = json!({
                "op": "event",
                "type": "TrackStartEvent",
                "guildId": self.guild_id.to_string(),
                "track": wire_track,
            })
            .to_string();
            self.send_lifecycle(msg).await;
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
        let has_track = if let Some(active) = locked(&self.current).as_ref() {
            if paused {
                let _ = active.handle.pause();
            } else {
                let _ = active.handle.play();
            }
            true
        } else {
            false
        };
        if has_track {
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
        if let Some(active) = locked(&self.current).as_mut()
            && let Some(end_ms) = end_ms
        {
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

    pub(super) fn clear_generation(&self, generation: u64) {
        let cleared = {
            let mut current = locked(&self.current);
            if current.as_ref().is_some_and(|a| a.generation == generation) {
                *current = None;
                true
            } else {
                false
            }
        };
        if cleared {
            self.runtime.sessions.set_player_playing(
                &self.runtime.session_id,
                self.guild_id,
                false,
            );
        }
    }

    pub(super) fn mark_disconnected(&self) {
        self.connected.store(false, Ordering::Release);
    }

    pub(super) async fn send_lifecycle(&self, msg: String) {
        self.runtime.sessions.send_lifecycle(&self.runtime.session_id, msg).await;
    }
}

pub(crate) fn parse_guild_id(raw: &str) -> Option<GuildId> {
    u64::from_str(raw).ok().map(GuildId::new)
}
