use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kairo_core::Millis;
use kairo_core::filters::Filters;
use kairo_core::track::Track;
use kairo_core::track::codec::TrackCodecs;
use kairo_filter::{CrossfadeOptions, KairoFilterChain, TapeController, TapeOptions};
use serde_json::{Map, Value};
use songbird::Config as DriverConfig;
use songbird::events::{Event, EventData, TrackEvent};
use songbird::id::{ChannelId, GuildId as SbGuildId, UserId};
use songbird::tracks::Track as SbTrack;
use songbird::{ConnectionInfo, CoreEvent, Driver};

use super::GuildId;
use super::events::{
    DriverConnectHandler, DriverDisconnectHandler, TrackEndHandler, TrackErrorHandler,
    TrackWatchHandler, encode_player_update,
};
use super::filters::active_filter_mask;
pub(crate) use super::settings::{CrossfadeSettings, PlayerRuntime, PlayerSnapshot, VoiceState};
use super::transition::{ActiveTrack, FadeState, PreparedNext, StuckState, TrackInit};
use crate::plugins::filters::PluginFilterChain;
use crate::telemetry::metrics::{TelemetrySummary, intern_source, voice_region};
use crate::utils::locked;

pub(crate) struct GuildPlayer {
    pub(crate) guild_id: GuildId,
    pub(super) runtime: PlayerRuntime,
    driver: Mutex<Option<Driver>>,
    voice_connect: tokio::sync::Mutex<()>,
    pub(super) current: Mutex<Option<ActiveTrack>>,
    pub(super) next_track: Mutex<Option<Track>>,
    crossfade_override: Mutex<Option<Option<CrossfadeOptions>>>,
    pub(super) fade_state: Mutex<FadeState>,
    pub(super) fade_events: tokio::sync::Mutex<()>,
    pub(super) prepared_next: Mutex<Option<PreparedNext>>,
    pub(super) tape: Arc<TapeController>,
    pub(super) generation: AtomicU64,
    volume: AtomicU16,
    pub(super) paused: AtomicBool,
    pub(crate) connected: Arc<AtomicBool>,
    voice: Mutex<VoiceState>,
    filters: Mutex<Filters>,
    filters_wire: Mutex<Map<String, Value>>,
    pending_filters: Mutex<Option<Vec<Box<dyn songbird::driver::AudioFilter>>>>,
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
            next_track: Mutex::new(None),
            crossfade_override: Mutex::new(None),
            fade_state: Mutex::new(FadeState::Idle),
            fade_events: tokio::sync::Mutex::new(()),
            prepared_next: Mutex::new(None),
            tape: Arc::new(TapeController::new()),
            generation: AtomicU64::new(0),
            volume: AtomicU16::new(100),
            paused: AtomicBool::new(false),
            connected: Arc::new(AtomicBool::new(false)),
            voice: Mutex::new(VoiceState::default()),
            filters: Mutex::new(Filters::default()),
            filters_wire: Mutex::new(filters_wire),
            pending_filters: Mutex::new(None),
        })
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.runtime.session_id
    }

    pub(crate) fn emit_plugin_event(&self, event: &str, data: Value) {
        let Some(plugins) = self.runtime.plugins.upgrade() else {
            return;
        };
        let payload = match data {
            Value::Object(mut map) => {
                map.insert(
                    String::from("sessionId"),
                    Value::String(self.runtime.session_id.clone()),
                );
                map.insert(String::from("guildId"), Value::String(self.guild_id.to_string()));
                Value::Object(map)
            }
            other => {
                serde_json::json!({ "sessionId": self.runtime.session_id, "guildId": self.guild_id.to_string(), "data": other })
            }
        };
        plugins.emit_event(event, payload);
    }

    pub(crate) fn guild_id(&self) -> GuildId {
        self.guild_id
    }

    pub(crate) fn summarize_telemetry(&self, out: &mut TelemetrySummary) {
        let paused_flag = self.paused.load(Ordering::Acquire);
        let (has_track, playing, src) = {
            let current = locked(&self.current);
            let src = current
                .as_ref()
                .and_then(|c| c.track.info())
                .map(|i| intern_source(&i.source_name));
            (current.is_some(), current.is_some() && !paused_flag, src)
        };
        if has_track && paused_flag {
            out.paused += 1;
        } else if !has_track {
            out.idle += 1;
        }
        if playing && let Some(src) = src {
            *out.playing_by_source.entry(src).or_insert(0) += 1;
        }

        let mask = active_filter_mask(&locked(&self.filters));
        if mask != 0 {
            out.filtered += 1;
            for (idx, slot) in out.filter_counts.iter_mut().enumerate() {
                if mask & (1 << idx) != 0 {
                    *slot += 1;
                }
            }
        }
        if self.effective_crossfade_options().is_some() {
            out.crossfade += 1;
        }

        let driver_stats = locked(&self.driver).as_ref().map(Driver::stats).unwrap_or_default();
        out.reconnects = out.reconnects.saturating_add(driver_stats.reconnects);
        out.missed_heartbeats =
            out.missed_heartbeats.saturating_add(driver_stats.missed_heartbeats);
        out.dave_transitions = out.dave_transitions.saturating_add(driver_stats.dave_transitions);

        let connected = driver_stats.crypto_mode.is_some();
        self.connected.store(connected, Ordering::Release);
        if !connected {
            return;
        }
        out.connected += 1;
        let region_key = {
            let voice = locked(&self.voice);
            if voice.endpoint.is_empty() {
                String::from("none")
            } else {
                voice_region(&voice.endpoint).to_ascii_lowercase()
            }
        };
        *out.by_dave.entry(driver_stats.dave_version).or_insert(0) += 1;
        *out.by_crypto.entry(driver_stats.crypto_mode.unwrap_or("unknown")).or_insert(0) += 1;
        if driver_stats.ping_ms >= 0 {
            out.ping_sum = out.ping_sum.saturating_add(driver_stats.ping_ms);
            out.ping_count += 1;
            out.ping_min = out.ping_min.min(driver_stats.ping_ms);
            out.ping_max = out.ping_max.max(driver_stats.ping_ms);
            let entry = out.region_pings.entry(region_key.clone()).or_insert((0, 0));
            entry.0 = entry.0.saturating_add(driver_stats.ping_ms);
            entry.1 += 1;
        }
        *out.by_region.entry(region_key).or_insert(0) += 1;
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

    pub(crate) fn active_track(&self) -> Option<Track> {
        locked(&self.current).as_ref().map(|c| c.track.make_clone())
    }

    pub(super) fn master_volume_gain(&self) -> f32 {
        f32::from(self.volume.load(Ordering::Acquire)) / 100.0
    }

    pub(super) fn now_ms(&self) -> u64 {
        u64::try_from(self.runtime.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub(super) fn on_track_tick(self: &Arc<Self>, generation: u64, pos_ms: u64, play_time_ms: u64) {
        if !self.paused.load(Ordering::Acquire)
            && let Some(stuck) = locked(&self.current)
                .as_ref()
                .filter(|c| c.generation == generation)
                .map(|c| Arc::clone(&c.stuck))
        {
            stuck.record(self.now_ms(), play_time_ms);
        }
        self.poll_transition(generation, pos_ms);
    }

    pub(crate) async fn check_stuck(self: &Arc<Self>) {
        if self.paused.load(Ordering::Acquire) {
            return;
        }
        let threshold_ms =
            u64::try_from(self.runtime.stuck_threshold.as_millis()).unwrap_or(u64::MAX);
        if threshold_ms == 0 {
            return;
        }
        let snapshot = {
            let guard = locked(&self.current);
            guard.as_ref().map(|c| {
                (
                    c.generation,
                    c.track.make_clone(),
                    c.last_pos_ms.load(Ordering::Acquire),
                    Arc::clone(&c.stuck),
                )
            })
        };
        let Some((generation, track, pos_ms, stuck)) = snapshot else {
            return;
        };
        let now_ms = self.now_ms();
        if !stuck.is_due(now_ms, threshold_ms) {
            return;
        }
        let still_valid = !self.paused.load(Ordering::Acquire)
            && locked(&self.current).as_ref().is_some_and(|c| c.generation == generation);
        if !still_valid || !stuck.claim() {
            return;
        }
        tracing::warn!(guild = %self.guild_id, threshold_ms, pos_ms, "track playback stuck");
        self.emit_track_stuck(&track, pos_ms, threshold_ms).await;
        self.emit_update().await;
    }

    fn reset_stuck_clock(&self) {
        if let Some(active) = locked(&self.current).as_ref() {
            active.stuck.reset_clock(self.now_ms());
        }
    }

    pub(crate) fn effective_crossfade_options(&self) -> Option<CrossfadeOptions> {
        locked(&self.crossfade_override).unwrap_or(self.runtime.default_crossfade)
    }

    pub(crate) fn set_crossfade(&self, override_opts: Option<Option<CrossfadeOptions>>) {
        *locked(&self.crossfade_override) = override_opts;
    }

    pub(crate) fn set_next_track(&self, track: Option<Track>) {
        self.clear_prepared();
        *locked(&self.next_track) = track;
    }

    pub(crate) fn set_tape(&self, options: Option<TapeOptions>) {
        self.tape.set_options(options);
        if let Some(opts) = options {
            let _ = opts;
            if self.paused.load(Ordering::Acquire) {
                self.tape.snap_paused();
            }
        } else if self.paused.load(Ordering::Acquire) {
            if let Some(active) = locked(&self.current).as_ref() {
                let _ = active.handle.pause();
            }
            if let Some(handle) = self.fade_handle() {
                let _ = handle.pause();
            }
        }
    }

    pub(crate) async fn snapshot(&self) -> PlayerSnapshot {
        let active = locked(&self.current).clone();
        let next_track =
            locked(&self.next_track).as_ref().map(|t| t.snapshot(t.initial_position()));
        let crossfade = CrossfadeSettings::from_engine(self.effective_crossfade_options());
        let (connected, ping) = self.connection_state();
        let (track, position) = match active {
            Some(active) => {
                let fallback = active.last_pos_ms.load(Ordering::Acquire);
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
            next_track,
            crossfade,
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
        let stats = locked(&self.driver).as_ref().map(Driver::stats).unwrap_or_default();
        let connected = stats.crypto_mode.is_some();
        self.connected.store(connected, Ordering::Release);
        let ping = if connected { stats.ping_ms } else { -1 };
        (connected, ping)
    }

    pub(crate) async fn connect_voice(
        self: &Arc<Self>,
        channel_id: u64,
        user_id: u64,
        voice: VoiceState,
    ) -> Result<bool, String> {
        let _guard = self.voice_connect.lock().await;
        if *locked(&self.voice) == voice && self.sync_connected() {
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

        let endpoint = voice.endpoint.clone();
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
        let res = connect_fut.await;
        self.runtime.metrics.record_voice_connect(&endpoint, res.is_ok());
        res.map_err(|e| e.to_string())?;
        self.connected.store(true, Ordering::Release);
        *locked(&self.voice) = voice;
        Ok(true)
    }

    pub(super) fn with_driver<R>(self: &Arc<Self>, f: impl FnOnce(&mut Driver) -> R) -> R {
        let mut guard = locked(&self.driver);
        let driver = guard.get_or_insert_with(|| {
            let cfg = DriverConfig::default()
                .use_softclip(true)
                .driver_timeout(Some(self.runtime.connect_timeout))
                .frame_buffer_duration(self.runtime.frame_buffer_duration)
                .async_frame_buffering(true)
                .scheduler(self.runtime.scheduler.clone());
            let mut driver = Driver::new(cfg);
            driver.set_bitrate(self.runtime.bitrate);
            let guild_id = self.guild_id.get();
            // Install the tap permanently; AudioTap::is_active gates it on live
            // subscriptions so an idle tap adds no decode/encode and keeps upstream
            // Opus passthrough intact.
            let audio_bus = Arc::clone(&self.runtime.audio_bus);
            driver.set_audio_tap(Some(Arc::new(crate::plugins::GuildAudioTap {
                bus: audio_bus,
                guild_id,
            })));
            let filters = *locked(&self.filters);
            let wire = locked(&self.filters_wire).clone();
            // Reuse chains built while no driver existed so plugin filter instances
            // are not duplicated or prematurely destroyed.
            let chains = locked(&self.pending_filters)
                .take()
                .unwrap_or_else(|| self.build_filter_chains(filters, &wire));
            if !chains.is_empty() {
                driver.set_filters(chains);
            }
            driver.add_global_event(
                Event::Core(CoreEvent::DriverConnect),
                DriverConnectHandler { player: Arc::downgrade(self) },
            );
            driver.add_global_event(
                Event::Core(CoreEvent::DriverReconnect),
                DriverConnectHandler { player: Arc::downgrade(self) },
            );
            driver.add_global_event(
                Event::Core(CoreEvent::DriverDisconnect),
                DriverDisconnectHandler { player: Arc::downgrade(self) },
            );
            driver
        });
        f(driver)
    }

    pub(super) fn build_sb_track(self: &Arc<Self>, init: TrackInit<'_>) -> SbTrack {
        let mut sb_track = SbTrack::from(init.input).volume(init.volume);
        if init.paused {
            sb_track = sb_track.pause();
        }
        sb_track.events.add_event(
            EventData::new(
                Event::Track(TrackEvent::End),
                TrackEndHandler {
                    player: Arc::downgrade(self),
                    generation: init.generation,
                    track: init.track.make_clone(),
                    end_reason: Arc::clone(&init.end_reason),
                    end_emitted: init.end_emitted,
                },
            ),
            Duration::ZERO,
        );
        sb_track.events.add_event(
            EventData::new(
                Event::Track(TrackEvent::Error),
                TrackErrorHandler {
                    player: Arc::downgrade(self),
                    track: init.track.make_clone(),
                    end_reason: Arc::clone(&init.end_reason),
                },
            ),
            Duration::ZERO,
        );
        sb_track.events.add_event(
            EventData::new(
                Event::Periodic(Duration::from_millis(20), None),
                TrackWatchHandler {
                    player: Arc::downgrade(self),
                    generation: init.generation,
                    end_ms: init.end_ms,
                    end_reason: init.end_reason,
                },
            ),
            Duration::ZERO,
        );
        sb_track
    }

    pub(crate) async fn play(
        self: &Arc<Self>,
        track: Track,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
        pause: bool,
    ) -> Result<(), String> {
        self.start_track(track, start_ms, end_ms, pause, true).await
    }

    pub(super) async fn start_track(
        self: &Arc<Self>,
        track: Track,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
        pause: bool,
        clear_pending: bool,
    ) -> Result<(), String> {
        if clear_pending {
            self.clear_prepared();
            self.clear_fade("replaced").await;
            *locked(&self.next_track) = None;
        }
        let input = self.runtime.sources.open_input(&track).await?;
        self.start_with_input(track, input, start_ms, end_ms, pause, clear_pending).await
    }

    pub(super) async fn start_with_input(
        self: &Arc<Self>,
        mut track: Track,
        input: songbird::input::Input,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
        pause: bool,
        snap_tape: bool,
    ) -> Result<(), String> {
        let pos_ms = start_ms.unwrap_or_else(|| track.initial_position().get());
        track.set_initial_position(Millis::new(pos_ms));
        if snap_tape {
            if pause {
                self.tape.snap_paused();
            } else {
                self.tape.snap_playing();
            }
        }

        let vol = self.master_volume_gain();
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let end_reason = Arc::new(Mutex::new(None));
        let end_emitted = Arc::new(AtomicBool::new(false));
        let end_ms = Arc::new(Mutex::new(end_ms));
        let last_pos_ms = Arc::new(AtomicU64::new(pos_ms));
        let stuck = Arc::new(StuckState::default());

        let sb_track = self.build_sb_track(TrackInit {
            track: &track,
            input,
            volume: vol,
            paused: pause || pos_ms > 0,
            generation,
            end_reason: Arc::clone(&end_reason),
            end_emitted: Arc::clone(&end_emitted),
            end_ms: Arc::clone(&end_ms),
        });

        let handle = self.with_driver(|driver| {
            if let Some(prev) = locked(&self.current).take() {
                *locked(&prev.end_reason) = Some("replaced");
            }
            driver.play_only(sb_track)
        });

        if pos_ms > 0 {
            let _ = self.seek_handle(&handle, pos_ms).await;
            if !pause {
                let _ = handle.play();
            }
        }

        self.paused.store(pause, Ordering::Release);
        *locked(&self.current) = Some(ActiveTrack {
            generation,
            track: track.make_clone(),
            handle,
            end_reason,
            end_emitted,
            end_ms,
            last_pos_ms,
            stuck,
        });
        self.runtime.sessions.set_player_playing(&self.runtime.session_id, self.guild_id, !pause);
        self.emit_track_start(&track, pos_ms).await;
        Ok(())
    }

    pub(crate) async fn stop(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.clear_prepared();
        self.clear_fade("stopped").await;
        *locked(&self.next_track) = None;
        self.tape.snap_playing();
        // Lavalink reports the track as gone in the same response, so end it here
        // instead of waiting for the mixer, which only runs once voice is connected.
        let active = locked(&self.current).take();
        if let Some(active) = active {
            *locked(&active.end_reason) = Some("stopped");
            let _ = active.handle.stop();
            self.runtime.sessions.set_player_playing(
                &self.runtime.session_id,
                self.guild_id,
                false,
            );
            if !active.end_emitted.swap(true, Ordering::AcqRel) {
                self.emit_track_end(&active.track, "stopped").await;
            }
        }
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        if !paused {
            // Reset stuck timer before unpausing so pause duration cannot false-trigger.
            self.reset_stuck_clock();
        }
        self.paused.store(paused, Ordering::Release);
        let handles = {
            let mut list = Vec::with_capacity(2);
            if let Some(active) = locked(&self.current).as_ref() {
                list.push(active.handle.clone());
            }
            if let Some(handle) = self.fade_handle() {
                list.push(handle);
            }
            list
        };
        let has_track = !handles.is_empty();
        if paused {
            self.tape.begin_pause(handles);
        } else {
            self.tape.begin_resume();
            for handle in handles {
                let _ = handle.play();
            }
        }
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
        let gain = f32::from(clamped) / 100.0;
        if self.has_active_fade() {
            if let Some(driver) = locked(&self.driver).as_mut() {
                driver.set_crossfade_volume(gain);
            }
        } else if let Some(active) = locked(&self.current).as_ref() {
            let _ = active.handle.set_volume(gain);
        }
    }

    pub(crate) async fn seek(&self, position_ms: u64) -> Result<(), String> {
        self.clear_prepared();
        self.reset_fade_for_seek().await;
        self.reset_stuck_clock();
        self.tape.reset();
        let (handle, last_pos) = {
            let guard = locked(&self.current);
            (
                guard.as_ref().map(|a| a.handle.clone()),
                guard.as_ref().map(|a| Arc::clone(&a.last_pos_ms)),
            )
        };
        if let Some(handle) = handle {
            self.runtime.metrics.record_seek();
            let _ = handle.set_volume(self.master_volume_gain());
            self.seek_handle(&handle, position_ms).await?;
            if let Some(last_pos) = last_pos {
                last_pos.store(position_ms, Ordering::Release);
            }
            self.reset_stuck_clock();
        }
        Ok(())
    }

    /// The mixer only processes commands while voice is connected; before that the seek is
    /// queued so the REST request does not hang.
    async fn seek_handle(
        &self,
        handle: &songbird::tracks::TrackHandle,
        position_ms: u64,
    ) -> Result<(), String> {
        let position = Duration::from_millis(position_ms);
        if self.sync_connected() {
            handle.seek_async(position).await.map(drop).map_err(|e| e.to_string())
        } else {
            drop(handle.seek(position));
            Ok(())
        }
    }

    pub(crate) fn set_end_time(&self, end_ms: Option<u64>) {
        if let Some(active) = locked(&self.current).as_ref() {
            *locked(&active.end_ms) = end_ms;
        }
    }

    fn build_filter_chains(
        &self,
        filters: Filters,
        wire: &Map<String, Value>,
    ) -> Vec<Box<dyn songbird::driver::AudioFilter>> {
        let mut chains: Vec<Box<dyn songbird::driver::AudioFilter>> = Vec::new();
        if let Ok(chain) = KairoFilterChain::with_tape(filters, Some(Arc::clone(&self.tape))) {
            chains.push(Box::new(chain));
        }
        if let Some(plugins) = self.runtime.plugins.upgrade()
            && let Some(map) = wire.get("pluginFilters").and_then(Value::as_object)
        {
            let mut instances = Vec::new();
            for (name, value) in map {
                if value.is_null() {
                    continue;
                }
                if let Some(instance) = plugins.create_filter_instance(
                    &self.runtime.session_id,
                    self.guild_id.get(),
                    name,
                    value.clone(),
                ) {
                    instances.push(instance);
                }
            }
            if !instances.is_empty() {
                chains.push(Box::new(PluginFilterChain::new(plugins, instances)));
            }
        }
        chains
    }

    pub(crate) fn set_filters(
        &self,
        filters: Filters,
        wire: Map<String, Value>,
    ) -> Result<(), String> {
        if KairoFilterChain::with_tape(filters, Some(Arc::clone(&self.tape))).is_err() {
            return Err(String::from("invalid filter configuration"));
        }
        let chains = self.build_filter_chains(filters, &wire);
        *locked(&self.filters) = filters;
        *locked(&self.filters_wire) = wire;
        if let Some(driver) = locked(&self.driver).as_mut() {
            *locked(&self.pending_filters) = None;
            driver.set_filters(chains);
        } else {
            // Keep filter instances (and their plugin handles) alive until a driver exists.
            *locked(&self.pending_filters) = Some(chains);
        }
        Ok(())
    }

    pub(crate) async fn shutdown(&self) {
        let _guard = self.voice_connect.lock().await;
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.clear_prepared();
        self.clear_fade("cleanup").await;
        *locked(&self.pending_filters) = None;
        *locked(&self.next_track) = None;
        self.tape.set_options(None);
        if let Some(active) = locked(&self.current).take() {
            *locked(&active.end_reason) = Some("cleanup");
            let _ = active.handle.stop();
        }
        if let Some(mut driver) = locked(&self.driver).take() {
            let stats = driver.stats();
            self.runtime.metrics.retire_driver_counters(
                stats.reconnects,
                stats.missed_heartbeats,
                stats.dave_transitions,
            );
            driver.stop();
            driver.leave();
        }
        self.connected.store(false, Ordering::Release);
        self.runtime.sessions.set_player_playing(&self.runtime.session_id, self.guild_id, false);
    }

    pub(super) fn clear_generation(&self, generation: u64) -> bool {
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
        cleared
    }

    pub(super) fn sync_connected(&self) -> bool {
        let connected = locked(&self.driver)
            .as_ref()
            .is_some_and(|driver| driver.stats().crypto_mode.is_some());
        self.connected.store(connected, Ordering::Release);
        connected
    }

    pub(super) async fn send_lifecycle(&self, msg: String) {
        self.runtime.sessions.send_lifecycle(&self.runtime.session_id, msg).await;
    }
}
