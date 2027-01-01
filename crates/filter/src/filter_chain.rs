use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use songbird::driver::AudioFilter;
use songbird::tracks::TrackHandle;

use crate::effects::{TapeEffect, TapeOptions};
use crate::filters::{
    ChannelMix, CutoffLowPass, Distortion, Echo, Equalizer, FilterError, FilterVolume, Filters,
    HighPass, Karaoke, LowPass, Normalization, Rotation, Timescale, Tremolo, Vibrato,
};
use crate::{CHANNELS, FRAME_SAMPLES};

struct TapeState {
    effect: Option<TapeEffect>,
    pause_handles: Vec<TrackHandle>,
}

/// Shared controller bridging async player pause/resume commands with the audio-thread [`TapeEffect`].
pub struct TapeController {
    enabled: AtomicBool,
    needs_processing: AtomicBool,
    state: Mutex<TapeState>,
}

impl Default for TapeController {
    fn default() -> Self {
        Self::new()
    }
}

impl TapeController {
    #[must_use]
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            needs_processing: AtomicBool::new(false),
            state: Mutex::new(TapeState { effect: None, pause_handles: Vec::new() }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, TapeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_options(&self, options: Option<TapeOptions>) {
        let mut guard = self.lock_state();
        match options {
            Some(opts) => {
                match &mut guard.effect {
                    Some(effect) => effect.set_options(opts),
                    None => guard.effect = Some(TapeEffect::new(opts)),
                }
                self.enabled.store(true, Ordering::Release);
                let active = guard
                    .effect
                    .as_ref()
                    .is_some_and(|e| !e.is_inactive() || e.buffered_frames() > 0);
                self.needs_processing.store(active, Ordering::Release);
            }
            None => {
                guard.effect = None;
                guard.pause_handles.clear();
                self.enabled.store(false, Ordering::Release);
                self.needs_processing.store(false, Ordering::Release);
            }
        }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Snaps the tape state immediately to full-speed playing (clearing any buffered tail).
    pub fn snap_playing(&self) {
        let mut guard = self.lock_state();
        guard.pause_handles.clear();
        if let Some(effect) = &mut guard.effect {
            effect.snap_playing();
        }
        self.needs_processing.store(false, Ordering::Release);
    }

    /// Snaps the tape state immediately to stopped silence (e.g. when starting paused).
    pub fn snap_paused(&self) {
        let mut guard = self.lock_state();
        guard.pause_handles.clear();
        if let Some(effect) = &mut guard.effect {
            effect.snap_paused();
            self.needs_processing.store(true, Ordering::Release);
        }
    }

    /// Clears buffered pre-seek samples while preserving current play/pause target.
    pub fn reset(&self) {
        let mut guard = self.lock_state();
        if let Some(effect) = &mut guard.effect {
            effect.reset();
            self.needs_processing
                .store(!effect.is_inactive() || effect.buffered_frames() > 0, Ordering::Release);
        } else {
            guard.pause_handles.clear();
            self.needs_processing.store(false, Ordering::Release);
        }
    }

    /// Starts a smooth tape pause ramp, pausing active `handles` once the ramp reaches silence.
    pub fn begin_pause(&self, handles: impl IntoIterator<Item = TrackHandle>) {
        let mut guard = self.lock_state();
        if let Some(effect) = &mut guard.effect {
            effect.begin_pause();
            guard.pause_handles.clear();
            guard.pause_handles.extend(handles);
            self.needs_processing.store(true, Ordering::Release);
        } else {
            for handle in handles {
                let _ = handle.pause();
            }
        }
    }

    /// Registers an additional handle to pause once the active tape slow-down finishes.
    pub fn push_pause_handle(&self, handle: TrackHandle) {
        let mut guard = self.lock_state();
        if guard.effect.as_ref().is_some_and(|e| !e.is_silent()) {
            guard.pause_handles.push(handle);
        } else {
            let _ = handle.pause();
        }
    }

    /// Starts a smooth tape spin-up ramp from the current phase toward full speed.
    pub fn begin_resume(&self) {
        let mut guard = self.lock_state();
        guard.pause_handles.clear();
        if let Some(effect) = &mut guard.effect {
            effect.begin_resume();
            self.needs_processing
                .store(!effect.is_inactive() || effect.buffered_frames() > 0, Ordering::Release);
        }
    }

    fn is_idle(&self) -> bool {
        !self.needs_processing.load(Ordering::Acquire)
    }

    fn has_pending(&self) -> bool {
        if !self.needs_processing.load(Ordering::Acquire) {
            return false;
        }
        let guard = self.lock_state();
        guard
            .effect
            .as_ref()
            .is_some_and(|e| !e.is_silent() && e.buffered_frames() >= FRAME_SAMPLES)
    }

    fn process_stereo(&self, input_stereo: &[f32], output_stereo: &mut Vec<f32>) -> bool {
        let mut guard = self.lock_state();
        let Some(effect) = &mut guard.effect else {
            self.needs_processing.store(false, Ordering::Release);
            output_stereo.clear();
            output_stereo.extend_from_slice(input_stereo);
            return false;
        };

        if effect.is_inactive() && effect.buffered_frames() == 0 {
            self.needs_processing.store(false, Ordering::Release);
            output_stereo.clear();
            output_stereo.extend_from_slice(input_stereo);
            return false;
        }

        if !input_stereo.is_empty() {
            effect.push_input(input_stereo, 0);
        }

        let emitted = effect.try_emit_into(output_stereo).is_some();
        if !emitted {
            output_stereo.clear();
        }
        let silent = effect.is_silent();
        let active = !effect.is_inactive() || effect.buffered_frames() > 0;
        if silent {
            for handle in guard.pause_handles.drain(..) {
                let _ = handle.pause();
            }
        }
        self.needs_processing.store(active, Ordering::Release);
        true
    }
}

/// Pure-Rust DSP chain implementing [`AudioFilter`] for Songbird's mixer.
pub struct KairoFilterChain {
    high_pass: Option<HighPass>,
    cutoff_low_pass: Option<CutoffLowPass>,
    normalization: Option<Normalization>,
    echo: Option<Echo>,
    low_pass: Option<LowPass>,
    channel_mix: Option<ChannelMix>,
    rotation: Option<Rotation>,
    distortion: Option<Distortion>,
    vibrato: Option<Vibrato>,
    tremolo: Option<Tremolo>,
    timescale: Option<Timescale>,
    karaoke: Option<Karaoke>,
    equalizer: Equalizer,
    volume: Option<FilterVolume>,
    tape: Option<Arc<TapeController>>,
    stereo_scratch: Vec<f32>,
    tape_scratch: Vec<f32>,
    pending: VecDeque<f32>,
}

impl KairoFilterChain {
    pub fn new(config: Filters) -> Result<Self, FilterError> {
        Self::with_tape(config, None)
    }

    pub fn with_tape(
        config: Filters,
        tape: Option<Arc<TapeController>>,
    ) -> Result<Self, FilterError> {
        config.validate()?;
        Ok(Self {
            high_pass: config.high_pass.filter(|c| c.is_enabled()).map(HighPass::new),
            cutoff_low_pass: config
                .cutoff_low_pass
                .filter(|c| c.is_enabled())
                .map(CutoffLowPass::new),
            normalization: config.normalization.filter(|c| c.is_enabled()).map(Normalization::new),
            echo: config.echo.filter(|c| c.is_enabled()).map(Echo::new).transpose()?,
            low_pass: config.low_pass.filter(|c| c.is_enabled()).map(LowPass::new),
            channel_mix: config.channel_mix.filter(|c| c.is_enabled()).map(ChannelMix::new),
            rotation: config.rotation.filter(|c| c.is_enabled()).map(Rotation::new),
            distortion: config.distortion.filter(|c| c.is_enabled()).map(Distortion::new),
            vibrato: config.vibrato.filter(|c| c.is_enabled()).map(Vibrato::new).transpose()?,
            tremolo: config.tremolo.filter(|c| c.is_enabled()).map(Tremolo::new).transpose()?,
            timescale: config
                .timescale
                .filter(|c| c.is_enabled())
                .map(Timescale::new)
                .transpose()?,
            karaoke: config.karaoke.filter(|c| c.is_enabled()).map(Karaoke::new),
            equalizer: Equalizer::new(config.equalizer),
            volume: ((config.volume - 1.0).abs() > f32::EPSILON)
                .then(|| FilterVolume::new(config.volume))
                .transpose()?,
            tape,
            stereo_scratch: Vec::with_capacity(FRAME_SAMPLES * CHANNELS * 2),
            tape_scratch: Vec::with_capacity(FRAME_SAMPLES * CHANNELS * 2),
            pending: VecDeque::with_capacity(FRAME_SAMPLES * CHANNELS * 4),
        })
    }

    fn run_pre_timescale(&mut self, samples: &mut [f32]) {
        if let Some(f) = self.high_pass.as_mut() {
            f.process(samples);
        }
        if let Some(f) = self.cutoff_low_pass.as_mut() {
            f.process(samples);
        }
        if let Some(f) = self.normalization.as_mut() {
            f.process(samples);
        }
        if let Some(f) = self.echo.as_mut() {
            f.process(samples);
        }
        if let Some(f) = self.low_pass.as_mut() {
            f.process(samples);
        }
        if let Some(f) = self.channel_mix.as_ref() {
            f.process(samples);
        }
        if let Some(f) = self.rotation.as_mut() {
            f.process(samples);
        }
        if let Some(f) = self.distortion.as_ref() {
            f.process(samples);
        }
        if let Some(f) = self.vibrato.as_mut() {
            f.process(samples);
        }
        if let Some(f) = self.tremolo.as_mut() {
            f.process(samples);
        }
    }

    fn run_post_timescale(&mut self, samples: &mut [f32]) {
        if let Some(f) = self.karaoke.as_mut() {
            f.process(samples);
        }
        self.equalizer.process(samples);
        if let Some(f) = self.volume.as_ref() {
            f.process(samples);
        }
    }

    fn finish_stereo(&mut self, stereo: &[f32], output: &mut Vec<f32>, channels: usize) -> usize {
        if let Some(tape) = &self.tape
            && !tape.is_idle()
        {
            let mut tape_out = std::mem::take(&mut self.tape_scratch);
            tape.process_stereo(stereo, &mut tape_out);
            let frames = emit_stereo(&tape_out, output, channels);
            self.tape_scratch = tape_out;
            return frames;
        }
        emit_stereo(stereo, output, channels)
    }

    fn drain_to_output(
        &mut self,
        output: &mut Vec<f32>,
        max_frames: usize,
        channels: usize,
    ) -> usize {
        let take_frames = (self.pending.len() / CHANNELS).min(max_frames);
        let take_samples = take_frames * CHANNELS;
        let mut block = std::mem::take(&mut self.stereo_scratch);
        block.clear();
        if take_samples > 0 {
            block.extend(self.pending.drain(..take_samples));
            self.run_post_timescale(&mut block);
        }
        let frames = if take_samples > 0 || self.tape.as_ref().is_some_and(|t| t.has_pending()) {
            self.finish_stereo(&block, output, channels)
        } else {
            0
        };
        self.stereo_scratch = block;
        frames
    }
}

fn emit_stereo(stereo: &[f32], output: &mut Vec<f32>, channels: usize) -> usize {
    if channels == CHANNELS {
        output.extend_from_slice(stereo);
    } else {
        for pair in stereo.as_chunks::<CHANNELS>().0 {
            output.push(0.5 * (pair[0] + pair[1]));
        }
    }
    stereo.len() / CHANNELS
}

impl AudioFilter for KairoFilterChain {
    fn process(&mut self, input: &[f32], output: &mut Vec<f32>, channels: usize) -> usize {
        output.clear();
        if self.is_idle() || input.is_empty() || channels == 0 {
            output.extend_from_slice(input);
            return input.len().checked_div(channels).unwrap_or(0);
        }

        let tape_active = self.tape.as_ref().is_some_and(|t| !t.is_idle());

        // Fast in-place path when stereo audio needs no timescale or tape buffering.
        if channels == CHANNELS && self.timescale.is_none() && !tape_active {
            output.extend_from_slice(input);
            self.run_pre_timescale(output);
            self.run_post_timescale(output);
            return output.len() / CHANNELS;
        }

        let mut stereo = std::mem::take(&mut self.stereo_scratch);
        stereo.clear();
        if channels == CHANNELS {
            stereo.extend_from_slice(input);
        } else {
            for &mono in input {
                stereo.push(mono);
                stereo.push(mono);
            }
        }

        self.run_pre_timescale(&mut stereo);

        if let Some(mut timescale) = self.timescale.take() {
            let mut pending = std::mem::take(&mut self.pending);
            let _ = timescale.process(&stereo, |chunk| {
                pending.extend(chunk.iter().copied());
            });
            self.timescale = Some(timescale);
            self.pending = pending;
            self.stereo_scratch = stereo;
            return self.drain_to_output(output, FRAME_SAMPLES, channels);
        }

        self.run_post_timescale(&mut stereo);
        let frames = self.finish_stereo(&stereo, output, channels);
        self.stereo_scratch = stereo;
        frames
    }

    fn has_pending(&self) -> bool {
        !self.pending.is_empty() || self.tape.as_ref().is_some_and(|t| t.has_pending())
    }

    fn drain_pending(
        &mut self,
        output: &mut Vec<f32>,
        max_frames: usize,
        channels: usize,
    ) -> usize {
        output.clear();
        self.drain_to_output(output, max_frames, channels)
    }

    fn finish(&mut self) {
        if let Some(timescale) = &mut self.timescale {
            let pending = &mut self.pending;
            let _ = timescale.drain(|chunk| pending.extend(chunk.iter().copied()));
        }
    }

    fn reset(&mut self) {
        self.pending.clear();
        if let Some(f) = self.vibrato.as_mut() {
            f.reset();
        }
        if let Some(f) = self.high_pass.as_mut() {
            f.reset();
        }
        if let Some(f) = self.cutoff_low_pass.as_mut() {
            f.reset();
        }
        if let Some(f) = self.normalization.as_mut() {
            f.reset();
        }
        if let Some(f) = self.echo.as_mut() {
            f.reset();
        }
        if let Some(f) = self.low_pass.as_mut() {
            f.reset();
        }
        if let Some(f) = self.timescale.as_mut() {
            f.reset();
        }
        if let Some(f) = self.karaoke.as_mut() {
            f.reset();
        }
        self.equalizer.reset();
        if let Some(tape) = &self.tape {
            tape.reset();
        }
    }

    fn is_idle(&self) -> bool {
        self.high_pass.is_none()
            && self.cutoff_low_pass.is_none()
            && self.normalization.is_none()
            && self.echo.is_none()
            && self.low_pass.is_none()
            && self.channel_mix.is_none()
            && self.rotation.is_none()
            && self.distortion.is_none()
            && self.vibrato.is_none()
            && self.tremolo.is_none()
            && self.timescale.is_none()
            && self.karaoke.is_none()
            && !self.equalizer.is_enabled()
            && self.volume.is_none()
            && self.tape.as_ref().is_none_or(|t| t.is_idle())
    }
}

#[cfg(test)]
mod tests;
