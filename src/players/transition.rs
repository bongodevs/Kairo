use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use kairo_core::track::Track;
use kairo_filter::{CrossfadeCurve, CrossfadeOptions};
use songbird::driver::CrossfadeSpec;
use songbird::input::Input;
use songbird::tracks::TrackHandle;

use super::GuildPlayer;
use crate::utils::locked;

pub(super) struct ActiveTrack {
    pub(super) generation: u64,
    pub(super) track: Track,
    pub(super) handle: TrackHandle,
    pub(super) end_reason: Arc<std::sync::Mutex<Option<&'static str>>>,
    pub(super) end_emitted: Arc<AtomicBool>,
    pub(super) end_ms: Arc<std::sync::Mutex<Option<u64>>>,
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

pub(super) struct ActiveFade {
    pub(super) out_generation: u64,
    pub(super) in_generation: u64,
    pub(super) in_track: Track,
    pub(super) in_handle: TrackHandle,
    pub(super) in_end_reason: Arc<std::sync::Mutex<Option<&'static str>>>,
    pub(super) in_end_emitted: Arc<AtomicBool>,
    pub(super) in_end_ms: Arc<std::sync::Mutex<Option<u64>>>,
}

impl ActiveFade {
    fn into_active_track(self) -> ActiveTrack {
        ActiveTrack {
            generation: self.in_generation,
            track: self.in_track,
            handle: self.in_handle,
            end_reason: self.in_end_reason,
            end_emitted: self.in_end_emitted,
            end_ms: self.in_end_ms,
        }
    }
}

/// Computes the track position in ms when an automatic crossfade should begin, if any.
pub(super) fn auto_fade_start_ms(
    track: &Track,
    end_ms: Option<u64>,
    options: Option<CrossfadeOptions>,
) -> Option<u64> {
    let opts = options.filter(|o| o.duration_ms > 0)?;
    let info = track.info().filter(|i| !i.is_stream)?;
    let track_end = match (info.length.map(|m| m.get()), end_ms) {
        (Some(len), Some(end)) => len.min(end),
        (Some(len), None) => len,
        (None, Some(end)) => end,
        (None, None) => return None,
    };
    let remaining = track_end.checked_sub(track.initial_position().get())?;
    (remaining > opts.duration_ms).then(|| track_end.saturating_sub(opts.duration_ms))
}

impl GuildPlayer {
    pub(super) fn cancel_active_fade(&self) {
        if let Some(fade) = locked(&self.active_fade).take() {
            *locked(&fade.in_end_reason) = Some("replaced");
            fade.in_end_emitted.store(true, Ordering::Release);
            let _ = fade.in_handle.stop();
        }
        self.fade_starting.store(false, Ordering::Release);
    }

    pub(crate) async fn transition_now(self: &Arc<Self>) -> Result<(), String> {
        let current = locked(&self.current)
            .clone()
            .ok_or_else(|| String::from("No active track to transition from"))?;
        let next = locked(&self.next_track)
            .take()
            .ok_or_else(|| String::from("No nextTrack prepared for transition"))?;
        let opts = self.effective_crossfade_options();
        let duration_ms = opts
            .map_or(super::settings::default_manual_crossfade_duration_ms(), |o| {
                o.manual_duration_ms
            });
        let curve = opts.map_or(CrossfadeCurve::SCurve, |o| o.curve);
        self.begin_transition(current, next, duration_ms, curve, true).await
    }

    pub(super) fn arm_crossfade_if_due(self: &Arc<Self>, generation: u64, pos_ms: u64) {
        if self.fade_starting.load(Ordering::Acquire) || locked(&self.active_fade).is_some() {
            return;
        }
        let Some(current) = locked(&self.current).clone().filter(|c| c.generation == generation)
        else {
            return;
        };
        let opts = self.effective_crossfade_options();
        let end_ms = *locked(&current.end_ms);
        let Some(start_ms) = auto_fade_start_ms(&current.track, end_ms, opts) else {
            return;
        };
        if pos_ms < start_ms {
            return;
        }
        let Some(opts) = opts else {
            return;
        };
        if self
            .fade_starting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let Some(next) = locked(&self.next_track).take() else {
            self.fade_starting.store(false, Ordering::Release);
            return;
        };

        let player = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(err) =
                player.begin_transition(current, next, opts.duration_ms, opts.curve, false).await
            {
                tracing::warn!(guild = %player.guild_id, %err, "auto crossfade failed to start");
                player.fade_starting.store(false, Ordering::Release);
            }
        });
    }

    async fn begin_transition(
        self: &Arc<Self>,
        current: ActiveTrack,
        next: Track,
        duration_ms: u64,
        curve: CrossfadeCurve,
        strict: bool,
    ) -> Result<(), String> {
        if duration_ms == 0 {
            self.cancel_active_fade();
            *locked(&current.end_reason) = Some("gapless");
            if !current.end_emitted.swap(true, Ordering::AcqRel) {
                self.emit_track_end(&current.track, "gapless").await;
            }
            return self.play_promoted(next).await;
        }

        let input = match self.runtime.sources.open_input(&next).await {
            Ok(input) => input,
            Err(err) => {
                if !strict {
                    self.emit_track_exception(&next, &err).await;
                    self.emit_track_end(&next, "loadFailed").await;
                }
                return Err(err);
            }
        };

        let in_generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let in_end_reason = Arc::new(std::sync::Mutex::new(None));
        let in_end_emitted = Arc::new(AtomicBool::new(false));
        let in_end_ms = Arc::new(std::sync::Mutex::new(None));
        let paused = self.paused.load(Ordering::Acquire);

        let sb_track = self.build_sb_track(TrackInit {
            track: &next,
            input,
            volume: 0.0,
            paused,
            generation: in_generation,
            end_reason: Arc::clone(&in_end_reason),
            end_emitted: Arc::clone(&in_end_emitted),
            end_ms: Arc::clone(&in_end_ms),
        });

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

        let start_pos = next.initial_position().get();
        if start_pos > 0 {
            let _ = in_handle.seek_async(Duration::from_millis(start_pos)).await;
        }

        *locked(&self.active_fade) = Some(ActiveFade {
            out_generation: current.generation,
            in_generation,
            in_track: next,
            in_handle,
            in_end_reason,
            in_end_emitted,
            in_end_ms,
        });
        Ok(())
    }

    pub(super) async fn handle_track_end(
        self: &Arc<Self>,
        generation: u64,
        track: &Track,
        end_emitted: &AtomicBool,
        raw_reason: &'static str,
    ) {
        let outgoing_fade = {
            let mut guard = locked(&self.active_fade);
            guard
                .as_ref()
                .is_some_and(|f| f.out_generation == generation)
                .then(|| guard.take())
                .flatten()
        };
        if let Some(fade) = outgoing_fade {
            let promoted = fade.into_active_track();
            let promoted_track = promoted.track.make_clone();
            let promoted_handle = promoted.handle.clone();
            *locked(&self.current) = Some(promoted);
            self.fade_starting.store(false, Ordering::Release);
            let _ = promoted_handle.set_volume(self.master_volume_gain());
            if !end_emitted.swap(true, Ordering::AcqRel) {
                self.emit_track_end(track, "crossfade").await;
            }
            self.emit_track_start(&promoted_track, promoted_track.initial_position().get()).await;
            return;
        }

        let incoming_fade = {
            let mut guard = locked(&self.active_fade);
            guard
                .as_ref()
                .is_some_and(|f| f.in_generation == generation)
                .then(|| guard.take())
                .flatten()
        };
        if incoming_fade.is_some() {
            self.fade_starting.store(false, Ordering::Release);
            if let Some(cur) = locked(&self.current).as_ref() {
                let _ = cur.handle.set_volume(self.master_volume_gain());
            }
            if !end_emitted.swap(true, Ordering::AcqRel) {
                self.emit_track_end(track, raw_reason).await;
            }
            return;
        }

        let was_current = self.clear_generation(generation);
        let gapless_next = if was_current && raw_reason == "finished" {
            self.effective_crossfade_options()
                .is_some_and(|o| o.gapless)
                .then(|| locked(&self.next_track).take())
                .flatten()
        } else {
            None
        };

        if let Some(next) = gapless_next {
            if !end_emitted.swap(true, Ordering::AcqRel) {
                self.emit_track_end(track, "gapless").await;
            }
            if let Err(err) = self.play_promoted(next.make_clone()).await {
                tracing::warn!(guild = %self.guild_id, %err, "gapless successor failed to open");
                self.emit_track_exception(&next, &err).await;
                self.emit_track_end(&next, "loadFailed").await;
            }
            return;
        }

        if !end_emitted.swap(true, Ordering::AcqRel) {
            self.emit_track_end(track, raw_reason).await;
        }
    }

    pub(super) async fn play_promoted(self: &Arc<Self>, track: Track) -> Result<(), String> {
        let pos_ms = track.initial_position().get();
        let pause = self.paused.load(Ordering::Acquire);
        self.start_track_internal(track, Some(pos_ms), None, pause, false).await
    }
}
