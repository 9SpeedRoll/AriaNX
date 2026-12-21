use artemis_video::{pacing::FrameTiming, stats::*};
use std::time::Duration;
fn ms(t: u64) -> Duration {
    Duration::from_millis(t)
}

fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-6, "{a} != {b}");
}

#[test]
fn loss_uses_deltas_and_health_thresholds_are_inclusive() {
    let previous = DecodeStats {
        total_received_frames: 100,
        network_dropped_frames: 10,
        ..Default::default()
    };
    let current = DecodeStats {
        total_received_frames: 1099,
        network_dropped_frames: 11,
        current: DecodeAverages {
            receive_ms: 8.,
            decoding_ms: 12.,
            decoder_delay_ms: 0.,
        },
        ..Default::default()
    };
    near(previous.loss_percent_since(&DecodeStats::default()), 0.);
    near(previous.loss_percent_since(&current), 0.);
    near(current.loss_percent_since(&previous), 0.1);
    assert!(current.lite_healthy(0.1, 55.));
    assert!(!current.lite_healthy(0.11, 60.));
    assert!(!current.lite_healthy(0., 54.));
}

#[test]
fn decode_windows_include_loss_and_retain_previous_timing_averages() {
    let mut d = DecoderStats::new(60);
    d.received(ms(0), 1, 100_000, 4);
    assert!(d.decoded(ms(10), 0, 500).is_none());
    d.received(ms(249), 3, 150_000, 6);
    assert_eq!(d.missing_frames(), 1);
    let first = d.decoded(ms(250), 1, 1250).unwrap();
    assert_eq!(d.missing_frames(), 1);
    assert_eq!(first.network_dropped_frames, 1);
    near(first.host_fps, 12.);
    near(first.received_fps, 8.);
    near(first.decoded_fps, 4.);
    near(first.video_mbps, 8.);
    near(first.current.receive_ms, 5.);
    near(first.current.decoding_ms, 1.25);
    near(first.current.decoder_delay_ms, 16.);
    near(first.session.decoding_ms, 0.);
    d.received(ms(300), 4, 125_000, 1);
    assert!(d.decoded(ms(499), 0, 200).is_none());
    let second = d.decoded(ms(500), 2, 5000).unwrap();
    assert_eq!(second.total_received_frames, 3);
    assert_eq!(second.network_dropped_frames, 1);
    near(second.host_fps, 4.);
    near(second.video_mbps, 4.);
    near(second.current.decoding_ms, 2.5);
    near(second.current.decoder_delay_ms, 0.);
    near(second.session.decoding_ms, 1.25);
    near(second.session.decoder_delay_ms, 16.);
}

#[test]
fn performance_cache_and_aligned_diagnostics_have_distinct_burst_denominators() {
    let mut decoder = DecoderStats::new(60);
    let mut window = |start: u64, numbers: &[u32]| {
        for &n in numbers {
            decoder.received(ms(start), n, 1200, 1);
        }
        decoder
            .decoded(ms(start + 250), numbers.len() as u32, 2500)
            .unwrap()
    };
    let first = window(0, &[1, 3, 4, 5]);
    let second = window(250, &[7, 8, 9, 10, 11, 12, 13, 14, 15]);
    let third = window(500, &[17]);
    near(third.loss_percent_since(&first), 200. / 12.);
    let [a, b, c] = [first, second, third].map(|d| d.performance_counters());
    assert_eq!([a.received, b.received, c.received], [0, 4, 13]);
    assert_eq!([a.dropped, b.dropped, c.dropped], [1, 2, 3]);
    near(b.loss_percent_since(a), 20.);
    near(c.loss_percent_since(b), 10.);
    near(c.loss_percent_since(a), 200. / 15.);
}

#[test]
fn loss_deltas_use_received_and_dropped_counts_from_the_same_window() {
    let mut d = DecoderStats::new(60);
    d.received(ms(0), 1, 100, 0);
    let first = d.decoded(ms(250), 1, 500).unwrap();
    for number in 3..=11 {
        d.received(ms(300), number, 100, 0);
    }
    let second = d.decoded(ms(500), 9, 4500).unwrap();
    near(second.loss_percent_since(&first), 10.);
    assert_eq!(first.total_received_frames, 1);
    assert_eq!(second.total_received_frames, 10);
    d.received(ms(600), 13, 100, 0);
    let third = d.decoded(ms(750), 1, 500).unwrap();
    near(third.loss_percent_since(&second), 50.);
    near(third.loss_percent_since(&first), 100. / 6.);
}

#[test]
fn sequence_wrap_duplicates_and_out_of_order_frames_do_not_inflate_loss() {
    let mut d = DecoderStats::new(0);
    for number in [u32::MAX - 1, 0, 0, u32::MAX, 1] {
        d.received(ms(0), number, 100, 0);
    }
    let result = d.decoded(ms(250), 1, 120).unwrap();
    assert_eq!(result.network_dropped_frames, 1);
    near(result.current.decoder_delay_ms, 0.);
}

#[test]
fn direct_window_uses_integer_millisecond_timestamps() {
    let mut r = RendererStats::default();
    let first = Duration::from_micros(900);
    assert!(r
        .rendered(first, ms(1), true, PassTimes::default())
        .is_none());
    let result = r
        .rendered(ms(199), ms(200), true, PassTimes::default())
        .unwrap();
    near(result.rendered_fps, 5.);
    near(result.render.mean_ms, 1.);
}

#[test]
fn renderer_counts_intervals_and_only_averages_measured_passes() {
    let mut r = RendererStats::default();
    let passes = PassTimes {
        post_process_us: Some(1200),
        gpu_us: Some(0),
        ..Default::default()
    };
    assert!(r.rendered(ms(0), ms(1), false, passes).is_none());
    assert!(r
        .rendered(ms(198), ms(200), false, PassTimes::default())
        .is_none());
    let s = r
        .rendered(
            ms(247),
            ms(250),
            false,
            PassTimes {
                gpu_us: Some(800),
                ..Default::default()
            },
        )
        .unwrap();
    near(s.rendered_fps, 8.);
    near(s.render.mean_ms, 2.);
    near(s.post_process.mean_ms, 1.2);
    near(s.gpu.mean_ms, 0.4);
    assert_eq!(
        (
            s.render.frames,
            s.post_process.frames,
            s.gpu.frames,
            s.dither.frames
        ),
        (3, 1, 2, 0)
    );
    let next = r
        .rendered(ms(499), ms(500), false, PassTimes::default())
        .unwrap();
    near(next.rendered_fps, 4.);
    assert_eq!(next.gpu.frames, 0);
    let mut direct = RendererStats::default();
    assert!(direct
        .rendered(ms(0), ms(2), true, PassTimes::default())
        .is_none());
    let s = direct
        .rendered(ms(198), ms(200), true, PassTimes::default())
        .unwrap();
    near(s.rendered_fps, 5.);
    assert!(direct
        .rendered(ms(600), ms(602), true, PassTimes::default())
        .is_none());
}

#[test]
fn continuous_filtered_windows_count_the_interval_from_the_previous_draw() {
    let mut r = RendererStats::default();
    let mut windows = Vec::new();
    for frame in 0..=45 {
        let time = Duration::from_nanos(frame * 1_000_000_000 / 60);
        if let Some(stats) = r.rendered(time, time, false, PassTimes::default()) {
            windows.push(stats);
        }
    }
    assert_eq!(windows.len(), 3);
    assert_eq!(windows[0].render.frames, 16);
    assert_eq!(windows[1].render.frames, 15);
    for stats in windows {
        near(stats.rendered_fps, 60.);
    }
}

#[test]
fn repeated_draws_only_sample_render_cost_and_draw_cadence() {
    let mut p = Pipeline::new(ms(10));
    let frame = FrameTiming {
        network_complete: ms(15),
        decode_done: ms(18),
    };
    p.received(ms(15), 125_000, Some((ms(5), ms(8))));
    p.decoded(frame);
    p.selected(ms(22), frame);
    p.presented(ms(25), 2., f64::NAN);
    p.presented(ms(40), 4., 1.);
    let s = p.snapshot();
    assert_eq!(s.first_packet, Some(ms(5)));
    assert_eq!(s.first_decode, Some(ms(8)));
    assert_eq!(s.first_present, Some(ms(15)));
    near(s.queue_wait.mean, 4.);
    near(s.decode.mean, 3.);
    near(s.client_pipeline.mean, 10.);
    near(s.present_interval_ms, 15.);
    near(s.render.mean, 2.4);
    near(s.present_cost.unwrap().render_p95_ms, 2.7);
    let c = p.take_cadence();
    assert_eq!((c.fresh, c.repeats, c.frames, c.outputs), (1, 1, 1, 1));
    near(c.age_max_ms, 10.);
    p.received(ms(265), 125_000, Some((ms(10), ms(33))));
    p.presented(ms(300), 1., -1.);
    let next = p.take_cadence();
    assert_eq!(
        (next.received.short, next.assembled.long, next.draws.long),
        (1, 1, 1)
    );
    assert_eq!((next.fresh, next.repeats), (0, 1));
    near(next.assembly_max_ms, 23.);
    near(p.snapshot().video_mbps, 8.);
    near(p.snapshot().render.p95, 2.615);
    near(p.snapshot().present_interval_ms, 15.);
}
