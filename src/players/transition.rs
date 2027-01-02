use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kairo_core::track::Track;
use kairo_filter::{CrossfadeCurve, CrossfadeOptions};
use songbird::driver::CrossfadeSpec;
use songbird::events::{Event, EventData, TrackEvent};
use songbird::input::Input;
use songbird::input::codecs::{get_codec_registry, get_probe};
use songbird::tracks::TrackHandle;
use tokio::task::JoinHandle;

use super::GuildPlayer;
use super::events::CrossfadeStartHandler;
use crate::utils::locked;

const PREFETCH_LEAD_MS: u64 = 10_000;
const MIN_AUTO_FADE_MS: u64 = 200;

pub(super) type OpenSlot = Arc<tokio::sync::Mutex<Option<Result<Input, String>>>>;

#[derive(Default)]
pub(super) struct StuckState {
    armed: AtomicBool,
    emitted: AtomicBool,
    last_progress_ms: AtomicU64,
    last_play_time_ms: AtomicU64,
    pending_seeks: AtomicUsize,
}

impl StuckState {
    pub(super) fn record(&self, now_ms: u64, play_time_ms: u64) {
        if !self.armed.load(Ordering::Acquire) {
            self.last_play_time_ms.store(play_time_ms, Ordering::Release);
            self.last_progress_ms.store(now_ms, Ordering::Release);
            self.armed.store(true, Ordering::Release);
            return;
        }
        let prev = self.last_play_time_ms.load(Ordering::Acquire);
        if play_time_ms > prev {
            self.last_play_time_ms.store(play_time_ms, Ordering::Release);
            self.last_progress_ms.store(now_ms, Ordering::Release);
        }
    }

    pub(super) fn reset_clock(&self, now_ms: u64) {
        if self.armed.load(Ordering::Acquire) {
            self.last_progress_ms.store(now_ms, Ordering::Release);
        }
    }

    pub(super) fn is_due(&self, now_ms: u64, threshold_ms: u64) -> bool {
        self.armed.load(Ordering::Acquire)
            && self.pending_seeks.load(Ordering::Acquire) == 0
            && !self.emitted.load(Ordering::Acquire)
            && now_ms.saturating_sub(self.last_progress_ms.load(Ordering::Acquire)) >= threshold_ms
    }

    pub(super) fn claim(&self) -> bool {
        self.pending_seeks.load(Ordering::Acquire) == 0
            && self
                .emitted
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
    }

    pub(super) fn release_claim(&self) {
        self.emitted.store(false, Ordering::Release);
    }

    pub(super) fn begin_seek(&self, start: Instant) -> PendingSeek<'_> {
        self.pending_seeks.fetch_add(1, Ordering::AcqRel);
        PendingSeek { stuck: self, start }
    }
}

pub(super) struct PendingSeek<'a> {
    stuck: &'a StuckState,
    start: Instant,
}

impl Drop for PendingSeek<'_> {
    fn drop(&mut self) {
        let now_ms = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.stuck.reset_clock(now_ms);
        self.stuck.pending_seeks.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) struct ActiveTrack {
    pub(super) generation: u64,
    pub(super) track: Track,
    pub(super) handle: TrackHandle,
    pub(super) end_reason: Arc<std::sync::Mutex<Option<&'static str>>>,
    pub(super) end_emitted: Arc<AtomicBool>,
    pub(super) end_ms: Arc<std::sync::Mutex<Option<u64>>>,
    pub(super) last_pos_ms: Arc<AtomicU64>,
    pub(super) stuck: Arc<StuckState>,
}

impl Clone for ActiveTrack {
    fn clone(&self) -> Self {
        Self {
            generation: self.generation,
            track: self.track.make_clone(),
            handle: self.handle.clone(),
            end_reason: Arc::clone(&self.end_reason),
            end_emitted: Arc::clone(&self.end_emitted),
            end_ms: Arc::clone(&self.end_ms),
            last_pos_ms: Arc::clone(&self.last_pos_ms),
            stuck: Arc::clone(&self.stuck),
        }
    }
}

pub(super) struct TrackInit<'a> {
    pub(super) track: &'a Track,
    pub(super) input: Input,
    pub(super) volume: f32,
    pub(super) paused: bool,
    pub(super) generation: u64,
    pub(super) end_reason: Arc<std::sync::Mutex<Option<&'static str>>>,
    pub(super) end_emitted: Arc<AtomicBool>,
    pub(super) end_ms: Arc<std::sync::Mutex<Option<u64>>>,
}

pub(super) struct PreparedNext {
    pub(super) generation: u64,
    refresh_at: Option<Instant>,
    task: JoinHandle<()>,
    slot: OpenSlot,
}

pub(super) struct PendingFade {
    pub(super) out_generation: u64,
    pub(super) in_track: Track,
    pub(super) slot: OpenSlot,
    task: JoinHandle<()>,
}

pub(super) struct ActiveFade {
    pub(super) out_generation: u64,
    pub(super) in_generation: u64,
    pub(super) in_track: Track,
    pub(super) in_handle: TrackHandle,
    pub(super) in_end_reason: Arc<std::sync::Mutex<Option<&'static str>>>,
    pub(super) in_end_emitted: Arc<AtomicBool>,
    pub(super) in_end_ms: Arc<std::sync::Mutex<Option<u64>>>,
    announced: bool,
}

#[derive(Default)]
pub(super) enum FadeState {
    #[default]
    Idle,
    Pending(PendingFade),
    Active(ActiveFade),
}

impl ActiveFade {
    fn into_active_track(self) -> ActiveTrack {
        let initial_pos = self.in_track.initial_position().get();
        ActiveTrack {
            generation: self.in_generation,
            track: self.in_track,
            handle: self.in_handle,
            end_reason: self.in_end_reason,
            end_emitted: self.in_end_emitted,
            end_ms: self.in_end_ms,
            last_pos_ms: Arc::new(AtomicU64::new(initial_pos)),
            stuck: Arc::new(StuckState::default()),
        }
    }
}

fn track_end_ms(track: &Track, end_ms: Option<u64>) -> Option<u64> {
    let info = track.info().filter(|i| !i.is_stream)?;
    match (info.length.map(|m| m.get()), end_ms) {
        (Some(len), Some(end)) => Some(len.min(end)),
        (Some(len), None) => Some(len),
        (None, Some(end)) => Some(end),
        (None, None) => None,
    }
}

pub(super) fn auto_fade_start_ms(
    track: &Track,
    end_ms: Option<u64>,
    options: Option<CrossfadeOptions>,
) -> Option<u64> {
    let opts = options.filter(|o| o.duration_ms > 0)?;
    let track_end = track_end_ms(track, end_ms)?;
    let remaining = track_end.checked_sub(track.initial_position().get())?;
    (remaining > opts.duration_ms).then(|| track_end.saturating_sub(opts.duration_ms))
}

fn transition_window(
    track: &Track,
    end_ms: Option<u64>,
    options: Option<CrossfadeOptions>,
) -> Option<(u64, Option<u64>, bool)> {
    let end = track_end_ms(track, end_ms);
    if let Some(start_ms) = auto_fade_start_ms(track, end_ms, options) {
        return Some((start_ms, end, true));
    }
    if options.is_some_and(|o| o.gapless) {
        return end.map(|ms| (ms, Some(ms), false));
    }
    None
}

fn open_in_background(
    sources: Arc<kairo_sources::SourceRegistry>,
    track: Track,
) -> (OpenSlot, JoinHandle<()>) {
    let slot: OpenSlot = Arc::new(tokio::sync::Mutex::new(None));
    // Hold the slot mutex before spawning so any awaiter waits for open+probe to finish.
    let prelocked = slot.clone().try_lock_owned().ok();
    let task_slot = Arc::clone(&slot);
    let task = tokio::spawn(async move {
        let mut guard = match prelocked {
            Some(g) => g,
            None => task_slot.lock_owned().await,
        };
        let res = match sources.open_input(&track).await {
            Ok(input) => input
                .make_playable_async(get_codec_registry(), get_probe())
                .await
                .map_err(|err| format!("failed to prepare track: {err}")),
            Err(err) => Err(err),
        };
        *guard = Some(res);
    });
    (slot, task)
}

async fn take_open_input(slot: &OpenSlot) -> Result<Input, String> {
    let mut guard = slot.lock().await;
    guard.take().unwrap_or_else(|| Err(String::from("prepared input unavailable")))
}

impl GuildPlayer {
    pub(super) fn has_active_fade(&self) -> bool {
        matches!(*locked(&self.fade_state), FadeState::Active(_))
    }

    pub(super) fn fade_handle(&self) -> Option<TrackHandle> {
        match &*locked(&self.fade_state) {
            FadeState::Active(fade) => Some(fade.in_handle.clone()),
            FadeState::Idle | FadeState::Pending(_) => None,
        }
    }

    pub(super) fn clear_prepared(&self) {
        if let Some(prep) = locked(&self.prepared_next).take() {
            prep.task.abort();
        }
    }

    pub(super) async fn clear_fade(&self, reason: &'static str) {
        let _events = self.fade_events.lock().await;
        self.clear_fade_locked(reason).await;
    }

    pub(super) async fn clear_fade_locked(&self, reason: &'static str) {
        let taken = std::mem::take(&mut *locked(&self.fade_state));
        match taken {
            FadeState::Idle => {}
            FadeState::Pending(pending) => pending.task.abort(),
            FadeState::Active(fade) => {
                *locked(&fade.in_end_reason) = Some(reason);
                fade.in_end_emitted.store(true, Ordering::Release);
                let announced = fade.announced;
                let _ = fade.in_handle.stop();
                if announced {
                    self.emit_track_end(&fade.in_track, reason).await;
                }
            }
        }
    }

    pub(super) async fn reset_fade_for_seek(&self) {
        let _events = self.fade_events.lock().await;
        let taken = std::mem::take(&mut *locked(&self.fade_state));
        let restored = match taken {
            FadeState::Idle => None,
            FadeState::Pending(pending) => {
                pending.task.abort();
                Some(pending.in_track)
            }
            FadeState::Active(fade) => {
                *locked(&fade.in_end_reason) = Some("replaced");
                fade.in_end_emitted.store(true, Ordering::Release);
                let announced = fade.announced;
                let _ = fade.in_handle.stop();
                if announced {
                    self.emit_track_end(&fade.in_track, "replaced").await;
                }
                Some(fade.in_track)
            }
        };
        if let Some(track) = restored {
            let mut next = locked(&self.next_track);
            if next.is_none() {
                *next = Some(track);
            }
        }
    }

    fn take_prepared(&self, generation: u64) -> Option<PreparedNext> {
        let mut guard = locked(&self.prepared_next);
        if guard.as_ref().is_some_and(|p| p.generation == generation) { guard.take() } else { None }
    }

    fn take_queued_track(&self, generation: u64) -> Option<(Track, Option<PreparedNext>)> {
        let mut next = locked(&self.next_track);
        let track = next.take()?;
        Some((track, self.take_prepared(generation)))
    }

    pub(crate) fn set_next_track(&self, track: Option<Track>) {
        let fade = locked(&self.fade_state);
        {
            let mut next = locked(&self.next_track);
            self.clear_prepared();
            *next = track;
        }
        if !self.effective_crossfade_options().is_some_and(|o| o.manual_duration_ms > 0) {
            return;
        }
        let generation = match &*fade {
            FadeState::Active(fade) => {
                track_end_ms(&fade.in_track, None).map(|_| fade.in_generation)
            }
            FadeState::Idle => locked(&self.current).as_ref().and_then(|current| {
                track_end_ms(&current.track, *locked(&current.end_ms)).map(|_| current.generation)
            }),
            FadeState::Pending(_) => None,
        };
        if let Some(generation) = generation {
            self.prefetch_next(generation, true);
        }
    }

    fn prefetch_next(&self, generation: u64, early: bool) {
        let next = locked(&self.next_track);
        let Some(next) = next.as_ref() else {
            return;
        };
        if early && !next.info().is_some_and(|info| !info.is_stream && info.length.is_some()) {
            return;
        }
        let mut prepared = locked(&self.prepared_next);
        if let Some(prep) = prepared.as_mut().filter(|p| p.generation == generation) {
            if early || prep.refresh_at.is_none() {
                return;
            }
            let failed =
                prep.slot.try_lock().is_ok_and(|slot| slot.as_ref().is_some_and(Result::is_err));
            if !failed && prep.refresh_at.is_some_and(|at| Instant::now() < at) {
                prep.refresh_at = None;
                return;
            }
        }
        if let Some(stale) = prepared.take() {
            stale.task.abort();
        }
        let (slot, task) = open_in_background(Arc::clone(&self.runtime.sources), next.make_clone());
        // Refresh an early-opened stream at the usual automatic prefetch window.
        let refresh_at = early.then(|| Instant::now() + Duration::from_millis(PREFETCH_LEAD_MS));
        *prepared = Some(PreparedNext { generation, refresh_at, task, slot });
    }

    pub(crate) async fn transition_now(self: &Arc<Self>) -> Result<(), String> {
        let current = locked(&self.current)
            .clone()
            .ok_or_else(|| String::from("No active track to transition from"))?;

        let (next, prepared) = match self.take_queued_track(current.generation) {
            Some(queued) => {
                self.clear_fade("replaced").await;
                queued
            }
            None => match std::mem::take(&mut *locked(&self.fade_state)) {
                FadeState::Pending(pending) if pending.out_generation == current.generation => {
                    let prep = PreparedNext {
                        generation: current.generation,
                        refresh_at: None,
                        task: pending.task,
                        slot: pending.slot,
                    };
                    (pending.in_track, Some(prep))
                }
                other => {
                    *locked(&self.fade_state) = other;
                    return Err(String::from("No nextTrack prepared for transition"));
                }
            },
        };

        let opts = self.effective_crossfade_options();
        let duration_ms = opts
            .map_or(super::settings::default_manual_crossfade_duration_ms(), |o| {
                o.manual_duration_ms
            });
        let curve = opts.map_or(CrossfadeCurve::SCurve, |o| o.curve);
        self.run_manual_fade(current, next, prepared, duration_ms, curve).await
    }

    pub(super) fn poll_transition(self: &Arc<Self>, generation: u64, pos_ms: u64) {
        let Some(current) = locked(&self.current).clone().filter(|c| c.generation == generation)
        else {
            return;
        };
        current.last_pos_ms.store(pos_ms, Ordering::Release);

        if !matches!(*locked(&self.fade_state), FadeState::Idle)
            || locked(&self.next_track).is_none()
        {
            return;
        }

        let opts = self.effective_crossfade_options();
        let end_ms = *locked(&current.end_ms);
        let Some((trigger_ms, track_end_ms, is_crossfade)) =
            transition_window(&current.track, end_ms, opts)
        else {
            return;
        };

        if pos_ms < trigger_ms.saturating_sub(PREFETCH_LEAD_MS) {
            return;
        }

        if !is_crossfade || pos_ms < trigger_ms {
            self.prefetch_next(generation, false);
            return;
        }

        let Some(opts) = opts else {
            return;
        };
        let (next, slot) = {
            let mut fade_guard = locked(&self.fade_state);
            if !matches!(*fade_guard, FadeState::Idle) {
                return;
            }
            let Some((next, prepared)) = self.take_queued_track(generation) else {
                return;
            };
            let (slot, task) = match prepared {
                Some(prep) => (prep.slot, prep.task),
                None => open_in_background(Arc::clone(&self.runtime.sources), next.make_clone()),
            };
            *fade_guard = FadeState::Pending(PendingFade {
                out_generation: generation,
                in_track: next.make_clone(),
                slot: Arc::clone(&slot),
                task,
            });
            (next, slot)
        };

        let player = Arc::clone(self);
        tokio::spawn(async move {
            player.run_auto_fade(current, next, opts, track_end_ms, slot).await;
        });
    }

    async fn run_auto_fade(
        self: &Arc<Self>,
        current: ActiveTrack,
        next: Track,
        opts: CrossfadeOptions,
        track_end_ms: Option<u64>,
        slot: OpenSlot,
    ) {
        let mut slot_guard = slot.lock().await;
        let now_pos = current.last_pos_ms.load(Ordering::Acquire);
        let duration_ms = match track_end_ms {
            Some(end) => end.saturating_sub(now_pos).max(MIN_AUTO_FADE_MS).min(opts.duration_ms),
            None => opts.duration_ms,
        };
        let start_pos = next.initial_position().get();

        let opened = {
            let mut fade_guard = locked(&self.fade_state);
            let still_pending = matches!(
                *fade_guard,
                FadeState::Pending(ref p) if p.out_generation == current.generation
            );
            let still_current =
                locked(&self.current).as_ref().is_some_and(|c| c.generation == current.generation);
            if !still_pending || !still_current {
                // Leave the opened input in the slot if track end already claimed PendingFade.
                return;
            }
            let opened = slot_guard
                .take()
                .unwrap_or_else(|| Err(String::from("prepared input unavailable")));
            drop(slot_guard);

            match opened {
                Ok(input) => Ok(self.start_fade(
                    &mut fade_guard,
                    &current,
                    &next,
                    input,
                    duration_ms,
                    opts.curve,
                )),
                Err(err) => {
                    *fade_guard = FadeState::Idle;
                    Err(err)
                }
            }
        };

        match opened {
            Ok((in_generation, in_handle)) => {
                self.seek_incoming(in_handle, in_generation, start_pos).await;
            }
            Err(err) => {
                tracing::warn!(guild = %self.guild_id, %err, "auto crossfade failed to start");
                self.emit_track_exception(&next, &err).await;
                self.emit_track_end(&next, "loadFailed").await;
            }
        }
    }

    fn start_fade(
        self: &Arc<Self>,
        fade_guard: &mut FadeState,
        current: &ActiveTrack,
        next: &Track,
        input: Input,
        duration_ms: u64,
        curve: CrossfadeCurve,
    ) -> (u64, TrackHandle) {
        let start_pos = next.initial_position().get();
        let in_generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let in_end_reason = Arc::new(std::sync::Mutex::new(None));
        let in_end_emitted = Arc::new(AtomicBool::new(false));
        let in_end_ms = Arc::new(std::sync::Mutex::new(None));
        let paused = self.paused.load(Ordering::Acquire);

        let mut sb_track = self.build_sb_track(TrackInit {
            track: next,
            input,
            volume: 0.0,
            paused: paused || start_pos > 0,
            generation: in_generation,
            end_reason: Arc::clone(&in_end_reason),
            end_emitted: Arc::clone(&in_end_emitted),
            end_ms: Arc::clone(&in_end_ms),
        });
        sb_track.events.add_event(
            EventData::new(
                Event::Track(TrackEvent::CrossfadeStart),
                CrossfadeStartHandler { player: Arc::downgrade(self), generation: in_generation },
            ),
            Duration::ZERO,
        );
        let spec = CrossfadeSpec {
            out_uuid: current.handle.uuid(),
            duration: Duration::from_millis(duration_ms),
            curve,
            master_volume: self.master_volume_gain(),
        };
        let in_handle = self.with_driver(|driver| driver.crossfade(sb_track, spec));
        if paused {
            self.tape.push_pause_handle(in_handle.clone());
        }
        *fade_guard = FadeState::Active(ActiveFade {
            out_generation: current.generation,
            in_generation,
            in_track: next.make_clone(),
            in_handle: in_handle.clone(),
            in_end_reason,
            in_end_emitted,
            in_end_ms,
            announced: false,
        });
        (in_generation, in_handle)
    }

    pub(super) async fn announce_fade_start(&self, in_generation: u64) {
        let _events = self.fade_events.lock().await;
        let (current, next) = {
            let mut guard = locked(&self.fade_state);
            let FadeState::Active(fade) = &mut *guard else {
                return;
            };
            if fade.in_generation != in_generation || fade.announced {
                return;
            }
            let Some(current) = locked(&self.current)
                .clone()
                .filter(|track| track.generation == fade.out_generation)
            else {
                return;
            };
            fade.announced = true;
            (current, fade.in_track.make_clone())
        };
        if !current.end_emitted.swap(true, Ordering::AcqRel) {
            self.emit_track_end(&current.track, "crossfade").await;
        }
        self.emit_track_start(&next, next.initial_position().get()).await;
    }

    async fn seek_incoming(&self, in_handle: TrackHandle, in_generation: u64, start_pos: u64) {
        if start_pos > 0 {
            let _ = in_handle.seek_async(Duration::from_millis(start_pos)).await;
            if !self.paused.load(Ordering::Acquire) {
                let still_live = matches!(
                    &*locked(&self.fade_state),
                    FadeState::Active(f) if f.in_generation == in_generation
                ) || locked(&self.current)
                    .as_ref()
                    .is_some_and(|c| c.generation == in_generation);
                if still_live {
                    let _ = in_handle.play();
                }
            }
        }
    }

    fn is_track_live(&self, track_generation: u64) -> bool {
        locked(&self.current).as_ref().is_some_and(|active| {
            active.generation == track_generation
                && locked(&active.end_reason).is_none()
                && !active.end_emitted.load(Ordering::Acquire)
        })
    }

    async fn run_manual_fade(
        self: &Arc<Self>,
        current: ActiveTrack,
        next: Track,
        prepared: Option<PreparedNext>,
        duration_ms: u64,
        curve: CrossfadeCurve,
    ) -> Result<(), String> {
        if duration_ms == 0 {
            if let Some(prep) = prepared {
                prep.task.abort();
            }
            let expected_generation = {
                let _events = self.fade_events.lock().await;
                if !self.is_track_live(current.generation) {
                    return Ok(());
                }
                self.clear_fade_locked("replaced").await;
                self.generation.load(Ordering::Acquire)
            };
            let input = self.runtime.sources.open_input(&next).await?;
            let events = self.fade_events.lock().await;
            if self.generation.load(Ordering::Acquire) != expected_generation
                || !self.is_track_live(current.generation)
            {
                return Ok(());
            }
            *locked(&current.end_reason) = Some("gapless");
            if !current.end_emitted.swap(true, Ordering::AcqRel) {
                self.emit_track_end(&current.track, "gapless").await;
            }
            let pause = self.paused.load(Ordering::Acquire);
            return self
                .start_with_input_locked(
                    &events,
                    next,
                    input,
                    None,
                    None,
                    pause,
                    Some(expected_generation),
                )
                .await;
        }

        let input = match prepared {
            Some(prep) => {
                let _task = prep.task;
                take_open_input(&prep.slot).await?
            }
            None => {
                let raw = self.runtime.sources.open_input(&next).await?;
                raw.make_playable_async(get_codec_registry(), get_probe())
                    .await
                    .map_err(|err| format!("failed to prepare track: {err}"))?
            }
        };

        self.begin_fade(&current, next, input, duration_ms, curve).await
    }

    async fn begin_fade(
        self: &Arc<Self>,
        current: &ActiveTrack,
        next: Track,
        input: Input,
        duration_ms: u64,
        curve: CrossfadeCurve,
    ) -> Result<(), String> {
        let start_pos = next.initial_position().get();
        let (in_generation, in_handle) = {
            let mut fade_guard = locked(&self.fade_state);
            let still_current =
                locked(&self.current).as_ref().is_some_and(|c| c.generation == current.generation);
            if !still_current {
                return Err(String::from("outgoing track ended before crossfade began"));
            }
            self.start_fade(&mut fade_guard, current, &next, input, duration_ms, curve)
        };

        self.seek_incoming(in_handle, in_generation, start_pos).await;
        Ok(())
    }

    pub(super) async fn handle_track_end(
        self: &Arc<Self>,
        generation: u64,
        track: &Track,
        end_emitted: &AtomicBool,
        raw_reason: &'static str,
    ) {
        enum EndKind {
            OutgoingActive(ActiveFade),
            OutgoingPending(PendingFade),
            IncomingActive(ActiveFade),
            None,
        }

        let events = self.fade_events.lock().await;
        let expected_generation = self.generation.load(Ordering::Acquire);
        let kind = {
            let mut guard = locked(&self.fade_state);
            match std::mem::take(&mut *guard) {
                FadeState::Active(fade) if fade.out_generation == generation => {
                    EndKind::OutgoingActive(fade)
                }
                FadeState::Pending(pending) if pending.out_generation == generation => {
                    EndKind::OutgoingPending(pending)
                }
                FadeState::Active(fade) if fade.in_generation == generation => {
                    EndKind::IncomingActive(fade)
                }
                other => {
                    *guard = other;
                    EndKind::None
                }
            }
        };

        match kind {
            EndKind::OutgoingActive(fade) => {
                let announced = fade.announced;
                let promoted = fade.into_active_track();
                let promoted_track = promoted.track.make_clone();
                let promoted_handle = promoted.handle.clone();
                *locked(&self.current) = Some(promoted);
                let _ = promoted_handle.set_volume(self.master_volume_gain());
                if !announced {
                    if !end_emitted.swap(true, Ordering::AcqRel) {
                        self.emit_track_end(track, "crossfade").await;
                    }
                    self.emit_track_start(&promoted_track, promoted_track.initial_position().get())
                        .await;
                }
                return;
            }
            EndKind::OutgoingPending(pending) => {
                let was_current = self.clear_generation(generation);
                if was_current && raw_reason == "finished" {
                    if !end_emitted.swap(true, Ordering::AcqRel) {
                        self.emit_track_end(track, "gapless").await;
                    }
                    let _task = pending.task;
                    drop(events);
                    let opened = take_open_input(&pending.slot).await;
                    self.promote_opened(expected_generation, pending.in_track, opened).await;
                    return;
                }
                pending.task.abort();
                if !end_emitted.swap(true, Ordering::AcqRel) {
                    self.emit_track_end(track, raw_reason).await;
                }
                return;
            }
            EndKind::IncomingActive(fade) => {
                if let Some(cur) = locked(&self.current).as_ref() {
                    let _ = cur.handle.set_volume(self.master_volume_gain());
                }
                if !end_emitted.swap(true, Ordering::AcqRel) && fade.announced {
                    self.emit_track_end(track, raw_reason).await;
                }
                return;
            }
            EndKind::None => {}
        }

        let was_current = self.clear_generation(generation);
        let gapless_next = if was_current && raw_reason == "finished" {
            self.effective_crossfade_options()
                .is_some_and(|o| o.gapless)
                .then(|| self.take_queued_track(generation))
                .flatten()
        } else {
            None
        };

        if let Some((next, prepared)) = gapless_next {
            if !end_emitted.swap(true, Ordering::AcqRel) {
                self.emit_track_end(track, "gapless").await;
            }
            drop(events);
            let opened = match prepared {
                Some(prep) => {
                    let _task = prep.task;
                    take_open_input(&prep.slot).await
                }
                None => self.runtime.sources.open_input(&next).await,
            };
            self.promote_opened(expected_generation, next, opened).await;
            return;
        }
        if let Some(prep) = self.take_prepared(generation) {
            prep.task.abort();
        }

        if !end_emitted.swap(true, Ordering::AcqRel) {
            self.emit_track_end(track, raw_reason).await;
        }
    }

    async fn promote_opened(
        self: &Arc<Self>,
        expected_generation: u64,
        next: Track,
        opened: Result<Input, String>,
    ) {
        match opened {
            Ok(input) => {
                let pause = self.paused.load(Ordering::Acquire);
                let _ = self
                    .start_with_input(next, input, None, None, pause, Some(expected_generation))
                    .await;
            }
            Err(err) => {
                let _events = self.fade_events.lock().await;
                if self.generation.load(Ordering::Acquire) == expected_generation {
                    tracing::warn!(guild = %self.guild_id, %err, "successor failed to open");
                    self.emit_track_exception(&next, &err).await;
                    self.emit_track_end(&next, "loadFailed").await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
