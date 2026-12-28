use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::broadcast;

const CHANNEL_CAPACITY: usize = 32;
const SAMPLE_RATE: u32 = 48_000;
const FRAME_DURATION_MS: u32 = 20;

#[derive(Clone)]
pub(crate) struct AudioFrame {
    pub(crate) guild_id: u64,
    pub(crate) samples: Arc<[i16]>,
}

/// Mixed 48 kHz stereo PCM, published only while at least one plugin is subscribed.
pub(crate) struct AudioBus {
    tx: broadcast::Sender<AudioFrame>,
    subscribers: AtomicUsize,
}

impl AudioBus {
    pub(crate) fn new() -> Self {
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self { tx, subscribers: AtomicUsize::new(0) }
    }

    pub(crate) fn publish(&self, guild_id: u64, pcm: &[f32], channels: u16) {
        if self.subscribers.load(Ordering::Acquire) == 0 || !matches!(channels, 1 | 2) {
            return;
        }
        let mut samples = Vec::with_capacity(if channels == 1 { pcm.len() * 2 } else { pcm.len() });
        for &sample in pcm {
            let sample = f32_to_i16(sample);
            samples.push(sample);
            if channels == 1 {
                samples.push(sample);
            }
        }
        let _ = self.tx.send(AudioFrame { guild_id, samples: Arc::from(samples) });
    }

    pub(crate) fn subscribe(self: &Arc<Self>) -> AudioSubscription {
        self.subscribers.fetch_add(1, Ordering::AcqRel);
        AudioSubscription { rx: self.tx.subscribe(), bus: Arc::clone(self) }
    }

    pub(crate) const fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    pub(crate) const fn frame_duration_ms(&self) -> u32 {
        FRAME_DURATION_MS
    }
}

pub(crate) struct AudioSubscription {
    pub(crate) rx: broadcast::Receiver<AudioFrame>,
    bus: Arc<AudioBus>,
}

impl Drop for AudioSubscription {
    fn drop(&mut self) {
        self.bus.subscribers.fetch_sub(1, Ordering::AcqRel);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_and_only_publishes_while_subscribed() {
        let bus = Arc::new(AudioBus::new());
        let mut subscription = bus.subscribe();
        bus.publish(7, &[0.5, -0.5], 2);
        let frame = subscription.rx.try_recv().expect("frame");
        assert_eq!(frame.guild_id, 7);
        assert_eq!(&*frame.samples, &[16_384, -16_384]);
        drop(subscription);
        bus.publish(7, &[0.5, -0.5], 2);
        assert_eq!(bus.subscribers.load(Ordering::Acquire), 0);
    }
}
