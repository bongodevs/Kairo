use std::sync::Arc;

use base64::Engine;
use songbird::driver::AudioFilter;

use super::PluginManager;

#[derive(Debug, Clone)]
pub(crate) struct PluginFilterInstance {
    pub(crate) plugin: String,
    pub(crate) handle: String,
}

pub(crate) struct PluginFilterChain {
    manager: Arc<PluginManager>,
    instances: Vec<PluginFilterInstance>,
}

impl PluginFilterChain {
    pub(crate) fn new(manager: Arc<PluginManager>, instances: Vec<PluginFilterInstance>) -> Self {
        Self { manager, instances }
    }
}

impl Drop for PluginFilterChain {
    fn drop(&mut self) {
        for instance in &self.instances {
            self.manager.destroy_filter_instance(instance);
        }
    }
}

fn f32_to_i16(sample: f32) -> i16 {
    if sample.is_nan() {
        return 0;
    }
    let scaled = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round();
    #[allow(clippy::cast_possible_truncation)]
    {
        scaled as i16
    }
}

fn i16_to_f32(sample: i16) -> f32 {
    f32::from(sample) / 32_768.0
}

fn encode_pcm(samples: &[f32]) -> String {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        bytes.extend_from_slice(&f32_to_i16(sample).to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn decode_pcm(encoded: &str) -> Option<Vec<f32>> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded.as_bytes()).ok()?;
    if bytes.len() % 2 != 0 {
        return None;
    }
    Some(
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| i16_to_f32(i16::from_le_bytes(*chunk)))
            .collect(),
    )
}

impl AudioFilter for PluginFilterChain {
    fn process(&mut self, input: &[f32], output: &mut Vec<f32>, channels: usize) -> usize {
        output.clear();
        if self.instances.is_empty() || input.is_empty() || channels == 0 {
            output.extend_from_slice(input);
            return input.len() / channels;
        }
        let mut pcm = encode_pcm(input);
        for instance in &self.instances {
            match self.manager.process_filter(instance, &pcm, channels as u16, 48_000) {
                Ok(next) if !next.is_empty() => pcm = next,
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        plugin = %instance.plugin,
                        %err,
                        "plugin filter failed; passing audio through"
                    );
                }
            }
        }
        match decode_pcm(&pcm) {
            Some(samples) => {
                output.extend_from_slice(&samples);
                output.len() / channels
            }
            None => {
                output.extend_from_slice(input);
                input.len() / channels
            }
        }
    }

    fn reset(&mut self) {}

    fn is_idle(&self) -> bool {
        self.instances.is_empty()
    }
}
