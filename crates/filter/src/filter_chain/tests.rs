use super::*;
use crate::filters::{TimescaleConfig, VibratoConfig};

#[test]
fn timescale_emits_its_buffered_tail_once_at_eof() {
    let config = TimescaleConfig { speed: 0.8, ..Default::default() };
    let mut chain =
        KairoFilterChain::new(Filters { timescale: Some(config), ..Default::default() }).unwrap();
    let mut stretch = Timescale::new(config).unwrap();
    let frame = [0.25; FRAME_SAMPLES * CHANNELS];
    let mut output = Vec::new();
    for _ in 0..5 {
        stretch.process(&frame, |_| {}).unwrap();
        chain.process(&frame, &mut output, CHANNELS);
        while chain.has_pending() {
            chain.drain_pending(&mut output, FRAME_SAMPLES, CHANNELS);
        }
    }
    let mut tail = Vec::new();
    stretch.drain(|chunk| tail.extend_from_slice(chunk)).unwrap();
    assert!(tail.iter().any(|sample| *sample != 0.0));

    chain.finish();
    let mut drained = Vec::new();
    while chain.has_pending() {
        chain.drain_pending(&mut output, FRAME_SAMPLES, CHANNELS);
        drained.extend_from_slice(&output);
    }
    assert_eq!(drained.len(), tail.len());
    assert_eq!(drained, tail);
    chain.finish();
    assert!(!chain.has_pending());
}

#[test]
fn vibrato_reset_discards_pre_seek_samples() {
    let mut chain = KairoFilterChain::new(Filters {
        vibrato: Some(VibratoConfig::default()),
        ..Default::default()
    })
    .unwrap();
    let mut output = Vec::new();
    chain.process(&[0.25; FRAME_SAMPLES * CHANNELS], &mut output, CHANNELS);
    chain.reset();
    chain.process(&[0.0; FRAME_SAMPLES * CHANNELS], &mut output, CHANNELS);
    assert_eq!(output.len(), FRAME_SAMPLES * CHANNELS);
    assert!(output.iter().all(|sample| *sample == 0.0));
}

#[test]
fn short_timescale_input_does_not_bleed_into_the_next_track() {
    let mut stretch = Timescale::new(TimescaleConfig { speed: 0.8, ..Default::default() }).unwrap();
    let silence = [0.0; FRAME_SAMPLES * CHANNELS];
    stretch.process(&[0.25; FRAME_SAMPLES * CHANNELS], |_| {}).unwrap();
    stretch.drain(|_| {}).unwrap();
    let mut next = Vec::new();
    for _ in 0..2 {
        stretch.process(&silence, |chunk| next.extend_from_slice(chunk)).unwrap();
    }
    assert!(!next.is_empty());
    assert!(next.iter().all(|sample| *sample == 0.0));
}
