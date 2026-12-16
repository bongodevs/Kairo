use std::collections::VecDeque;

use kairo_audio::CHANNELS;
use kairo_audio::filters::{
    ChannelMix, CutoffLowPass, Distortion, Echo, Equalizer, FilterError, FilterVolume, Filters,
    HighPass, Karaoke, LowPass, Normalization, Rotation, Timescale, Tremolo, Vibrato,
};
use songbird::driver::AudioFilter;

/// Pure-Rust DSP chain implementing [`AudioFilter`] for Songbird's mixer.
pub(crate) struct KairoFilterChain {
    config: Filters,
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
    stereo_scratch: Vec<f32>,
    pending: VecDeque<f32>,
}

impl KairoFilterChain {
    pub(crate) fn new(config: Filters) -> Result<Self, FilterError> {
        config.validate()?;
        let high_pass = config.high_pass.filter(|c| c.is_enabled()).map(HighPass::new);
        let cutoff_low_pass =
            config.cutoff_low_pass.filter(|c| c.is_enabled()).map(CutoffLowPass::new);
        let normalization = config.normalization.filter(|c| c.is_enabled()).map(Normalization::new);
        let echo = match config.echo.filter(|c| c.is_enabled()) {
            Some(c) => Some(Echo::new(c)?),
            None => None,
        };
        let low_pass = config.low_pass.filter(|c| c.is_enabled()).map(LowPass::new);
        let channel_mix = config.channel_mix.filter(|c| c.is_enabled()).map(ChannelMix::new);
        let rotation = config.rotation.filter(|c| c.is_enabled()).map(Rotation::new);
        let distortion = config.distortion.filter(|c| c.is_enabled()).map(Distortion::new);
        let vibrato = match config.vibrato.filter(|c| c.is_enabled()) {
            Some(c) => Some(Vibrato::new(c)?),
            None => None,
        };
        let tremolo = match config.tremolo.filter(|c| c.is_enabled()) {
            Some(c) => Some(Tremolo::new(c)?),
            None => None,
        };
        let timescale = match config.timescale.filter(|c| c.is_enabled()) {
            Some(c) => Some(Timescale::new(c)?),
            None => None,
        };
        let karaoke = config.karaoke.map(Karaoke::new);
        let equalizer = Equalizer::new(config.equalizer);
        let volume =
            if config.volume != 1.0 { Some(FilterVolume::new(config.volume)?) } else { None };

        Ok(Self {
            config,
            high_pass,
            cutoff_low_pass,
            normalization,
            echo,
            low_pass,
            channel_mix,
            rotation,
            distortion,
            vibrato,
            tremolo,
            timescale,
            karaoke,
            equalizer,
            volume,
            stereo_scratch: Vec::with_capacity(960 * CHANNELS * 2),
            pending: VecDeque::with_capacity(960 * CHANNELS * 4),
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

    fn emit_stereo(&mut self, stereo: &[f32], output: &mut Vec<f32>, channels: usize) -> usize {
        if channels == CHANNELS {
            output.extend_from_slice(stereo);
            return stereo.len() / CHANNELS;
        }
        for pair in stereo.as_chunks::<CHANNELS>().0 {
            output.push(0.5 * (pair[0] + pair[1]));
        }
        stereo.len() / CHANNELS
    }
}

impl AudioFilter for KairoFilterChain {
    fn process(&mut self, input: &[f32], output: &mut Vec<f32>, channels: usize) -> usize {
        output.clear();
        if self.is_idle() || input.is_empty() || channels == 0 {
            output.extend_from_slice(input);
            return input.len().checked_div(channels).unwrap_or(0);
        }

        self.stereo_scratch.clear();
        if channels == CHANNELS {
            self.stereo_scratch.extend_from_slice(input);
        } else {
            for &mono in input {
                self.stereo_scratch.push(mono);
                self.stereo_scratch.push(mono);
            }
        }

        let mut stereo = std::mem::take(&mut self.stereo_scratch);
        self.run_pre_timescale(&mut stereo);

        if let Some(mut timescale) = self.timescale.take() {
            let mut pending = std::mem::take(&mut self.pending);
            let _ = timescale.process(&stereo, |chunk| {
                pending.extend(chunk.iter().copied());
            });
            self.timescale = Some(timescale);
            self.stereo_scratch = stereo;

            let avail_frames = pending.len() / CHANNELS;
            let take_frames = avail_frames.min(960);
            let take_samples = take_frames * CHANNELS;
            self.stereo_scratch.clear();
            for _ in 0..take_samples {
                self.stereo_scratch.push(pending.pop_front().unwrap_or(0.0));
            }
            self.pending = pending;
            let mut block = std::mem::take(&mut self.stereo_scratch);
            self.run_post_timescale(&mut block);
            let frames = self.emit_stereo(&block, output, channels);
            self.stereo_scratch = block;
            return frames;
        }

        self.run_post_timescale(&mut stereo);
        let frames = self.emit_stereo(&stereo, output, channels);
        self.stereo_scratch = stereo;
        frames
    }

    fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    fn drain_pending(
        &mut self,
        output: &mut Vec<f32>,
        max_frames: usize,
        channels: usize,
    ) -> usize {
        output.clear();
        let take_frames = (self.pending.len() / CHANNELS).min(max_frames);
        let take_samples = take_frames * CHANNELS;
        if take_samples == 0 {
            return 0;
        }
        self.stereo_scratch.clear();
        for _ in 0..take_samples {
            self.stereo_scratch.push(self.pending.pop_front().unwrap_or(0.0));
        }
        let mut block = std::mem::take(&mut self.stereo_scratch);
        self.run_post_timescale(&mut block);
        let frames = self.emit_stereo(&block, output, channels);
        self.stereo_scratch = block;
        frames
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.equalizer.reset();
        if let Some(f) = self.timescale.as_mut() {
            f.reset();
        }
        if let Some(f) = self.low_pass.as_mut() {
            f.reset();
        }
        if let Some(f) = self.karaoke.as_mut() {
            f.reset();
        }
        if let Ok(rebuilt) = Self::new(self.config) {
            *self = rebuilt;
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
    }
}
