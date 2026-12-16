use super::*;

#[test]
fn cutoff_low_pass_first_impulse_matches_the_biquad_coefficient() {
    let config = PassConfig { cutoff_hz: 1_000, boost: 1.0 };
    let omega = std::f64::consts::TAU * 1_000.0 / f64::from(crate::SAMPLE_RATE);
    let alpha = omega.sin() / (2.0 * 0.707);
    let scale = 1.0 + alpha;
    let mut low = CutoffLowPass::new(config);
    let mut samples = [1.0, 0.0];
    low.process(&mut samples);
    let b0 = (1.0 - omega.cos()) * 0.5 / scale;
    assert!((f64::from(samples[0]) - b0).abs() < 0.000_001);
    assert_eq!(samples[1], 0.0);
}

#[test]
fn cutoff_above_nyquist_is_rejected_and_biquad_does_not_blow_up() {
    let config = PassConfig { cutoff_hz: 30_000, boost: 1.0 };
    let filters = kairo_core::filters::Filters {
        cutoff_low_pass: Some(config),
        ..kairo_core::filters::Filters::default()
    };
    let mut low = CutoffLowPass::new(config);
    let mut samples = vec![0.0_f32; 4_096];
    samples[0] = 1.0;
    samples[1] = 1.0;
    low.process(&mut samples);
    assert!(
        filters.validate().is_err() || samples.iter().all(|s| s.is_finite()),
        "cutoff_hz >= 24_000 passed validation and blew up biquad output to {:?}",
        samples.last().copied()
    );
    assert!(
        filters.validate().is_err(),
        "cutoff_hz >= 24_000 must fail validation; output last={:?}",
        samples.last().copied()
    );
}
