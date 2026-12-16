#![forbid(unsafe_code)]

pub mod effects;
pub mod filter_chain;
pub mod filters;

pub use effects::{CrossfadeCurve, CrossfadeOptions, TapeCurve, TapeEffect, TapeOptions};
pub use filter_chain::{KairoFilterChain, TapeController};
pub use filters::FilterError;

/// Discord's decoded and encoded sample rate.
pub const SAMPLE_RATE: u32 = 48_000;
/// Discord voice is always stereo at the player boundary.
pub const CHANNELS: usize = 2;
/// One 20 ms Opus frame at 48 kHz, per channel.
pub const FRAME_SAMPLES: usize = 960;

#[cfg(test)]
#[path = "../tests/support_rss.rs"]
mod test_rss;
