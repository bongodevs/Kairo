use std::collections::VecDeque;

pub use songbird::driver::FadeCurve as CrossfadeCurve;

use crate::{CHANNELS, FRAME_SAMPLES};

const FRAME_MS: u64 = 20;
const MAX_DURATION_MS: u64 = 60_000;
const MAX_BUFFERED_FRAMES: usize = 48_000 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrossfadeOptions {
    pub duration_ms: u64,
    pub manual_duration_ms: u64,
    pub curve: CrossfadeCurve,
    pub gapless: bool,
}

impl CrossfadeOptions {
    #[must_use]
    pub fn is_gapless(self) -> bool {
        self.duration_ms == 0 && self.gapless
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TapeCurve {
    Linear,
    Exponential,
    #[default]
    SCurve,
    Quad,
}

impl TapeCurve {
    #[must_use]
    pub fn ease(self, progress: f64) -> f64 {
        let progress = progress.clamp(0.0, 1.0);
        match self {
            Self::Linear => progress,
            Self::Exponential => {
                if progress <= 0.0 {
                    0.0
                } else {
                    2f64.powf(10.0 * (progress - 1.0))
                }
            }
            Self::SCurve => (1.0 - (std::f64::consts::PI * progress).cos()) / 2.0,
            Self::Quad => progress * progress,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TapeOptions {
    pub duration_ms: u64,
    pub curve: TapeCurve,
}

pub struct TapeEffect {
    options: TapeOptions,
    phase_pos: f64,
    target: f64,
    step: f64,
    in_l: VecDeque<f32>,
    in_r: VecDeque<f32>,
    cursor: f64,
    out_l: Vec<f32>,
    out_r: Vec<f32>,
    last_timecode: u64,
}

impl TapeEffect {
    #[must_use]
    pub fn new(options: TapeOptions) -> Self {
        let options = clamp_options(options);
        Self {
            options,
            phase_pos: 1.0,
            target: 1.0,
            step: Self::step_for(options.duration_ms),
            in_l: VecDeque::with_capacity(FRAME_SAMPLES * 4),
            in_r: VecDeque::with_capacity(FRAME_SAMPLES * 4),
            cursor: 0.0,
            out_l: Vec::with_capacity(FRAME_SAMPLES),
            out_r: Vec::with_capacity(FRAME_SAMPLES),
            last_timecode: 0,
        }
    }

    pub fn reset(&mut self) {
        self.phase_pos = if self.target >= 1.0 { 1.0 } else { 0.0 };
        self.in_l.clear();
        self.in_r.clear();
        self.cursor = 0.0;
        self.out_l.clear();
        self.out_r.clear();
    }

    pub fn set_options(&mut self, options: TapeOptions) {
        let options = clamp_options(options);
        self.step = Self::step_for(options.duration_ms);
        self.options = options;
    }

    pub fn snap_paused(&mut self) {
        self.target = 0.0;
        self.reset();
    }

    pub fn snap_playing(&mut self) {
        self.target = 1.0;
        self.reset();
    }

    pub fn begin_pause(&mut self) {
        self.target = 0.0;
    }

    pub fn begin_resume(&mut self) {
        self.target = 1.0;
    }

    #[must_use]
    pub fn is_inactive(&self) -> bool {
        self.target >= 1.0 && self.phase_pos >= 1.0 && self.out_l.is_empty()
    }

    #[must_use]
    pub fn is_silent(&self) -> bool {
        self.target <= 0.0 && self.phase_pos <= 0.0
    }

    #[must_use]
    pub fn is_transitioning(&self) -> bool {
        !self.is_inactive() && !self.is_silent()
    }

    #[must_use]
    pub fn buffered_frames(&self) -> usize {
        self.in_l.len()
    }

    pub fn push_input(&mut self, pcm: &[f32], timecode: u64) {
        let frames = pcm.len() / CHANNELS;
        let overflow = (self.in_l.len() + frames).saturating_sub(MAX_BUFFERED_FRAMES);
        if overflow > 0 {
            let drop_frames = overflow.min(self.in_l.len());
            self.in_l.drain(..drop_frames);
            self.in_r.drain(..drop_frames);
            self.cursor = (self.cursor - drop_frames as f64).max(0.0);
        }
        self.in_l.reserve(frames);
        self.in_r.reserve(frames);
        for frame in pcm.as_chunks::<CHANNELS>().0 {
            self.in_l.push_back(frame[0]);
            self.in_r.push_back(frame[1]);
        }
        self.last_timecode = timecode;
    }

    pub fn try_emit_into(&mut self, out: &mut Vec<f32>) -> Option<u64> {
        if self.is_silent() {
            return None;
        }
        let rate = self.rate();
        while self.out_l.len() < FRAME_SAMPLES {
            let index = self.cursor.floor() as usize;
            let fraction = self.cursor - index as f64;
            let needed = if fraction > 0.0 { index + 1 } else { index };
            if needed >= self.in_l.len() {
                return None;
            }
            let (left, right) = if fraction > 0.0 {
                let fraction = fraction as f32;
                (
                    self.in_l[index] + (self.in_l[index + 1] - self.in_l[index]) * fraction,
                    self.in_r[index] + (self.in_r[index + 1] - self.in_r[index]) * fraction,
                )
            } else {
                (self.in_l[index], self.in_r[index])
            };
            self.out_l.push(left);
            self.out_r.push(right);
            self.cursor += rate;
        }

        let consumed = self.cursor.floor() as usize;
        if consumed > 0 {
            let consumed = consumed.min(self.in_l.len());
            self.in_l.drain(..consumed);
            self.in_r.drain(..consumed);
            self.cursor -= consumed as f64;
        }

        out.clear();
        out.reserve(FRAME_SAMPLES * CHANNELS);
        for (left, right) in self.out_l.iter().zip(&self.out_r) {
            out.push(*left);
            out.push(*right);
        }
        self.out_l.clear();
        self.out_r.clear();
        let timecode = self.last_timecode;

        let remaining = self.target - self.phase_pos;
        if remaining.abs() <= self.step + 1e-9 {
            self.phase_pos = self.target;
        } else {
            self.phase_pos += self.step.copysign(remaining);
        }
        Some(timecode)
    }

    fn rate(&self) -> f64 {
        self.options.curve.ease(self.phase_pos)
    }

    fn step_for(duration_ms: u64) -> f64 {
        let frames = duration_ms.div_ceil(FRAME_MS).max(1);
        1.0 / frames as f64
    }
}

fn clamp_options(options: TapeOptions) -> TapeOptions {
    TapeOptions { duration_ms: options.duration_ms.min(MAX_DURATION_MS), curve: options.curve }
}

#[cfg(test)]
#[path = "../tests/effects_crossfade.rs"]
mod crossfade_tests;
#[cfg(test)]
#[path = "../tests/effects_tape.rs"]
mod tape_tests;
