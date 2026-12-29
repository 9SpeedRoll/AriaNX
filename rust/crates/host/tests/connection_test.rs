//! Connection test policy and display precision.
use artemis_host::connection_test::*;

#[test]
fn no_samples_and_all_failures_have_no_delay_or_jitter() {
    let mut samples = LatencyAccumulator::default();
    let empty = LatencySummary {
        sent: 0,
        succeeded: 0,
        failed: 0,
        avg_ms: None,
        jitter_ms: None,
        loss_percent: None,
    };
    assert_eq!(samples.clone().finish(), empty);
    for _ in 0..LATENCY_PROBES {
        samples.record_failure();
    }
    assert_eq!(
        samples.finish(),
        LatencySummary {
            sent: 10,
            failed: 10,
            loss_percent: Some(100.0),
            ..empty
        }
    );
}

#[test]
fn jitter_needs_adjacent_successes_and_uses_absolute_differences() {
    let mut samples = LatencyAccumulator::default();
    samples.record_success(2_500);
    let first = samples.clone().finish();
    assert_eq!(first.avg_ms, Some(2.5));
    assert_eq!(first.jitter_ms, None);
    assert_eq!(first.loss_percent, Some(0.0));
    samples.record_success(1_000);
    samples.record_success(4_000);
    let summary = samples.finish();
    assert_eq!(summary.avg_ms, Some(2.5));
    assert_eq!(summary.jitter_ms, Some(2.25));
}

#[test]
fn loss_breaks_the_jitter_sequence() {
    let mut samples = LatencyAccumulator::default();
    samples.record_success(10_000);
    samples.record_success(20_000);
    samples.record_failure();
    samples.record_success(40_000);
    samples.record_success(42_000);
    assert_eq!(
        samples.finish(),
        LatencySummary {
            sent: 5,
            succeeded: 4,
            failed: 1,
            avg_ms: Some(28.0),
            jitter_ms: Some(6.0),
            loss_percent: Some(20.0),
        }
    );
}

#[test]
fn speed_follows_capability_pairing_and_latency() {
    assert_eq!(speed_step(false, false, None), SpeedStep::Skip);
    assert_eq!(speed_step(false, true, Some(2.0)), SpeedStep::Skip);
    assert_eq!(speed_step(true, false, None), SpeedStep::NeedsPairing);
    assert_eq!(speed_step(true, true, None), SpeedStep::NoAnswer);
    assert_eq!(speed_step(true, true, Some(0.0)), SpeedStep::Measure);
}

#[test]
fn throughput_uses_actual_bytes_and_microseconds() {
    assert_eq!(compute_mbps(0, 100), None);
    assert_eq!(compute_mbps(100, 0), None);
    assert_eq!(compute_mbps(250_000, 100_000), Some(20.0));
    assert_eq!(compute_mbps(10, 4), Some(20.0));
    assert!(is_short_sample(65_535, 10_000));
    assert!(is_short_sample(65_536, 9_999));
    assert!(!is_short_sample(65_536, 10_000));
}

#[test]
fn suggestion_reserves_headroom_and_never_raises_the_configured_rate() {
    for (configured, speed, suggested, below_floor) in [
        (40_000, 38.5, 30_800, false),
        (40_000, 10.001, 8_000, false),
        (40_000, 2.5, 2_000, false),
        (40_000, 2.4, 2_000, false),
        (40_000, 2.0, 2_000, false),
        (40_000, 1.99, 2_000, true),
        (40_000, 1.0, 2_000, true),
        (1_000, 1.0, 1_000, true),
        (20_000, 100.0, 20_000, false),
        (20_000, f64::MAX, 20_000, false),
    ] {
        let recommendation = recommend_bitrate(configured, speed).unwrap();
        assert_eq!(
            recommendation,
            BitrateRecommendation {
                configured_kbps: configured,
                suggested_kbps: suggested,
                below_floor,
            }
        );
        assert_eq!(recommendation.is_lower(), suggested < configured);
    }
    assert_eq!(recommend_bitrate(0, 20.0), None);
    for speed in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(recommend_bitrate(20_000, speed), None);
    }
}

#[test]
fn display_rounds_half_up_and_chooses_precision_before_rounding() {
    for missing in [None, Some(f64::NAN), Some(f64::INFINITY)] {
        assert_eq!(format_ms(missing), None);
        assert_eq!(format_percent(missing), None);
    }
    for (ms, expected) in [
        (0.0, "0.0"),
        (2.25, "2.3"),
        (9.96, "10.0"),
        (10.0, "10"),
        (62.5, "63"),
    ] {
        assert_eq!(format_ms(Some(ms)).as_deref(), Some(expected));
    }
    assert_eq!(format_percent(Some(12.25)).as_deref(), Some("12.3"));
    assert_eq!(format_percent(Some(100.0)).as_deref(), Some("100.0"));
    assert_eq!(format_mbps(123.25), "123.3");
    assert_eq!(format_mbps(f64::NAN), UNAVAILABLE);
    assert_eq!(format_kbps_as_mbps(20_000), "20.0");
    assert_eq!(format_kbps_as_mbps(30_800), "30.8");
    assert_eq!(format_kbps_as_mbps(20_050), "20.1");
}
