#[cfg(test)]
#[path = "../../tests/filters_normalization.rs"]
mod tests;

use kairo_core::filters::NormalizationConfig;

use crate::CHANNELS;

pub struct Normalization {
    max_amplitude: f32,
    peak: f32,
    adaptive: bool,
}

impl Normalization {
    #[must_use]
    pub fn new(config: NormalizationConfig) -> Self {
        Self {
            max_amplitude: config.max_amplitude.clamp(0.0, 1.0),
            peak: 0.0,
            adaptive: config.adaptive,
        }
    }

    pub fn process(&mut self, samples: &mut [f32]) {
        if !self.adaptive {
            self.peak = 0.0;
        }
        for frame in samples.as_chunks_mut::<CHANNELS>().0 {
            for sample in frame.iter_mut() {
                if !sample.is_finite() {
                    *sample =
                        if sample.is_nan() { 0.0 } else { self.max_amplitude.copysign(*sample) };
                }
            }
            self.peak = self.peak.max(frame[0].abs()).max(frame[1].abs());
        }
        if self.peak > self.max_amplitude {
            let gain = self.max_amplitude / self.peak;
            for frame in samples.as_chunks_mut::<CHANNELS>().0 {
                frame[0] *= gain;
                frame[1] *= gain;
            }
        }
    }

    pub fn reset(&mut self) {
        self.peak = 0.0;
    }
}
