#![allow(unsafe_code)]

// SAFETY: Custom counting global allocator to verify zero heap allocations on filter hot paths.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct CountingAllocator;

static TRACKING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACKING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: CountingAllocator = CountingAllocator;

use kairo_filter::filters::{
    ChannelMixConfig, DistortionConfig, EchoConfig, EqualizerConfig, Filters, KaraokeConfig,
    LowPassConfig, NormalizationConfig, PassConfig, RotationConfig, TremoloConfig, VibratoConfig,
};
use kairo_filter::{CHANNELS, FRAME_SAMPLES, KairoFilterChain};
use songbird::driver::AudioFilter;

fn run_hot_path_alloc_check(iterations: usize) {
    let equalizer = EqualizerConfig::from_bands((0..15).map(|band| (band, 0.2)));
    let filters = Filters {
        volume: 0.8,
        equalizer,
        karaoke: Some(KaraokeConfig::default()),
        timescale: None, // Timescale buffers stretched output inside a wsola ring.
        tremolo: Some(TremoloConfig { frequency: 2.0, depth: 0.5 }),
        vibrato: Some(VibratoConfig { frequency: 2.0, depth: 0.5 }),
        distortion: Some(DistortionConfig { scale: 0.9, ..DistortionConfig::default() }),
        rotation: Some(RotationConfig { rotation_hz: 0.2 }),
        channel_mix: Some(ChannelMixConfig {
            left_to_left: 0.8,
            left_to_right: 0.2,
            right_to_left: 0.2,
            right_to_right: 0.8,
        }),
        low_pass: Some(LowPassConfig { smoothing: 15.0 }),
        high_pass: Some(PassConfig { cutoff_hz: 80, boost: 1.0 }),
        cutoff_low_pass: Some(PassConfig { cutoff_hz: 12_000, boost: 1.0 }),
        normalization: Some(NormalizationConfig { max_amplitude: 0.9, adaptive: true }),
        echo: Some(EchoConfig { length_seconds: 0.05, decay: 0.3 }),
    };

    let mut chain = KairoFilterChain::new(filters).expect("filters must be valid");
    let pcm = vec![0.25_f32; FRAME_SAMPLES * CHANNELS];
    let mut out = Vec::with_capacity(pcm.len());

    // Warm up delay lines and internal scratch buffers.
    for _ in 0..100 {
        let frames = chain.process(&pcm, &mut out, CHANNELS);
        assert_eq!(frames, FRAME_SAMPLES);
    }

    ALLOCATIONS.store(0, Ordering::SeqCst);
    TRACKING.store(true, Ordering::SeqCst);

    for _ in 0..iterations {
        let frames = chain.process(&pcm, &mut out, CHANNELS);
        assert_eq!(frames, FRAME_SAMPLES);
    }

    TRACKING.store(false, Ordering::SeqCst);
    let count = ALLOCATIONS.load(Ordering::SeqCst);
    assert_eq!(
        count, 0,
        "Filter hot path must perform 0 allocations over {iterations} frames, got {count}"
    );
}

#[test]
fn test_player_hot_path_with_full_filter_chain_zero_allocations() {
    let iterations = if cfg!(debug_assertions) { 2_000 } else { 100_000 };
    run_hot_path_alloc_check(iterations);
}

#[test]
#[ignore = "full 100,000 frames allocation test: cargo test --test hot_path_alloc -- --ignored"]
fn test_player_hot_path_with_full_filter_chain_100k_frames_zero_allocations() {
    run_hot_path_alloc_check(100_000);
}
