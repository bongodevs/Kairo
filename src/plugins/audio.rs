use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use crate::utils::locked;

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
    active_all: Mutex<HashSet<String>>,
    active_guilds: Mutex<HashMap<u64, HashSet<String>>>,
}

impl AudioBus {
    pub(crate) fn new() -> Self {
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self {
            tx,
            subscribers: AtomicUsize::new(0),
            active_all: Mutex::new(HashSet::new()),
            active_guilds: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn activate_guild(&self, plugin: &str, guild_id: u64) {
        locked(&self.active_guilds).entry(guild_id).or_default().insert(plugin.to_owned());
    }

    pub(crate) fn deactivate_guild(&self, plugin: &str, guild_id: u64) {
        let mut guilds = locked(&self.active_guilds);
        if let Some(plugins) = guilds.get_mut(&guild_id) {
            plugins.remove(plugin);
            if plugins.is_empty() {
                guilds.remove(&guild_id);
            }
        }
    }

    pub(crate) fn activate_all(&self, plugin: &str) {
        locked(&self.active_all).insert(plugin.to_owned());
    }

    pub(crate) fn deactivate_all(&self, plugin: &str) {
        self.deactivate_plugin(plugin);
    }

    pub(crate) fn deactivate_plugin(&self, plugin: &str) {
        locked(&self.active_all).remove(plugin);
        let mut guilds = locked(&self.active_guilds);
        guilds.retain(|_, plugins| {
            plugins.remove(plugin);
            !plugins.is_empty()
        });
    }

    pub(crate) fn is_guild_active(&self, guild_id: u64) -> bool {
        if !locked(&self.active_all).is_empty() {
            return true;
        }
        locked(&self.active_guilds).get(&guild_id).is_some_and(|plugins| !plugins.is_empty())
    }

    pub(crate) fn publish(&self, guild_id: u64, pcm: &[f32], channels: u16) {
        if self.subscribers.load(Ordering::Acquire) == 0
            || !matches!(channels, 1 | 2)
            || !self.is_guild_active(guild_id)
        {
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

pub(crate) struct GuildAudioTap {
    pub(crate) bus: Arc<AudioBus>,
    pub(crate) guild_id: u64,
}

impl songbird::driver::AudioTap for GuildAudioTap {
    fn on_frame(&self, samples: &[f32], channels: u16) {
        self.bus.publish(self.guild_id, samples, channels);
    }

    fn is_active(&self) -> bool {
        self.bus.is_guild_active(self.guild_id)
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
        bus.activate_guild("test", 7);
        let mut subscription = bus.subscribe();
        bus.publish(7, &[0.5, -0.5], 2);
        let frame = subscription.rx.try_recv().expect("frame");
        assert_eq!(frame.guild_id, 7);
        assert_eq!(&*frame.samples, &[16_384, -16_384]);
        drop(subscription);
        bus.publish(7, &[0.5, -0.5], 2);
        assert_eq!(bus.subscribers.load(Ordering::Acquire), 0);
    }

    #[test]
    fn ignores_unsubscribed_guilds() {
        let bus = Arc::new(AudioBus::new());
        let _subscription = bus.subscribe();
        bus.publish(7, &[0.5, -0.5], 2);
        assert!(bus.tx.subscribe().try_recv().is_err());
        assert!(!bus.is_guild_active(7));
        bus.activate_guild("test", 7);
        assert!(bus.is_guild_active(7));
        bus.deactivate_plugin("test");
        assert!(!bus.is_guild_active(7));
    }
}
