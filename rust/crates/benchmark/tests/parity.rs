use artemis_benchmark::*;
use std::time::Duration;

fn sample(ms: u64, fps: f32, received: u64, dropped: u64) -> Sample {
    Sample {
        timestamp_ms: ms,
        host_fps: 60.,
        received_fps: 60.,
        decoded_fps: 60.,
        rendered_fps: fps,
        receive_ms: 1.,
        decode_ms: 3.,
        decoder_delay_ms: 0.5,
        render_ms: 0.8,
        counters: Counters {
            received_frames: received,
            network_dropped_frames: dropped,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn percentiles_interpolate_clamp_and_ignore_nonfinite_values() {
    let v = vec![3., 2., 5., 1., 4.];
    assert_eq!(percentile(v.clone(), 0.5), 3.);
    assert_eq!(percentile(v.clone(), 0.95), 4.8);
    assert_eq!(percentile(v.clone(), -1.), 1.);
    assert_eq!(percentile(v, 2.), 5.);
    assert_eq!(percentile(vec![], 0.5), 0.);
    let d = Distribution::summarize([f64::INFINITY, f64::NAN, 5., 7.]);
    assert_eq!((d.mean, d.median, d.min, d.max), (6., 6., 5., 7.));
}

#[test]
fn time_and_counter_deltas_saturate_independently() {
    let mut a = Accumulator::default();
    assert_eq!(a.summarize(), Summary::default());
    let first = sample(1000, 60., 1000, 5);
    let last = sample(3000, 60., 1120, 6);
    a.add(first);
    a.add(last);
    let s = a.summarize();
    assert_eq!(
        (
            s.counters.received_frames,
            s.counters.network_dropped_frames
        ),
        (120, 1)
    );
    assert_eq!(s.network_drop_percent, 100. / 121.);
    assert_eq!(s.duration_seconds, 2.);
    a.reset();
    a.add(last);
    a.add(first);
    let reset = a.summarize();
    assert_eq!(reset.counters, Counters::default());
    assert_eq!(
        (reset.duration_seconds, reset.network_drop_percent),
        (0., 0.)
    );
}

#[test]
fn stability_caps_loss_queue_and_latency_penalties() {
    let pair = |last| {
        let mut a = Accumulator::new(60);
        a.add(sample(0, 60., 1000, 0));
        a.add(last);
        a.summarize()
    };
    let mut last = sample(2000, 59.99, 1120, 0);
    assert_eq!(pair(last).stability_score, 100.);
    assert_eq!(pair(sample(2000, f32::NAN, 1120, 0)).rendered_fps.mean, 60.);
    assert_eq!(pair(sample(2000, 60., 1120, 3)).stability_score, 55.);
    last.counters.queue_underflows = 4;
    last.counters.queue_overflow_drops = 2;
    last.counters.queue_resyncs = 1;
    assert_eq!(pair(last).stability_score, 94.75);
    last.client_pipeline_ms = 100.;
    last.counters.queue_skipped_frames = 100;
    assert_eq!(pair(last).stability_score, 65.);
    last.rendered_fps = 0.;
    last.counters.network_dropped_frames = 5;
    assert_eq!(pair(last).stability_score, 0.);
}

#[test]
fn sampling_excludes_warmup_and_honors_stop_reset_and_save_policy() {
    let mut b = Benchmark::default();
    let mut s = StreamSnapshot::default();
    assert!(!b.tick(0, Some(&s)));
    assert!(b.start(60));
    assert!(!b.start(30));
    assert!(!b.tick(0, None));
    assert!(!b.tick(250, Some(&s)));
    s.pipeline.first_present = Some(Duration::from_millis(450));
    s.pipeline.video_mbps = 7.;
    s.pipeline.queue_wait.mean = 2.;
    s.pipeline.client_pipeline.mean = 8.;
    assert!(!b.tick(499, Some(&s)));
    assert!(b.tick(500, Some(&s)));
    assert!(!b.tick(749, Some(&s)));
    s.decode.video_mbps = 9.;
    s.decoder_pipeline_ms = 10.;
    s.decoder_queue_wait_ms = 4.;
    s.queue.empty = 3;
    s.queue.overflow = 2;
    s.queue.skipped = 1;
    assert!(b.tick(750, Some(&s)));
    assert!(!b.can_save() && !b.can_reset());
    let summary = b.stop();
    assert_eq!(summary.sample_count, 2);
    assert_eq!(summary.actual_video_mbps.mean, 8.);
    assert_eq!(summary.queue_wait_ms.mean, 3.);
    assert_eq!(summary.client_processing_ms.mean, 9.);
    assert_eq!(summary.counters.queue_skipped_frames, 3);
    assert_eq!(summary.counters.queue_underflows, 3);
    assert_eq!(summary.startup.first_present_ms, Some(450.));
    assert!(b.can_save() && b.can_reset());
    assert!(!b.tick(1000, Some(&s)));
    assert_eq!(b.snapshot(), summary);
    b.start(30);
    assert_eq!(b.sample_count(), 0);
    b.reset();
    assert!(!b.running() && !b.can_save() && !b.can_reset());
}

#[test]
fn performance_lite_matches_cpp_strings_and_thresholds() {
    let mut s = StreamSnapshot::default();
    s.decode.video_mbps = 2.8;
    s.decode.current.receive_ms = 0.8;
    s.decode.current.decoding_ms = 2.6;
    s.render.render.mean_ms = 0.7;
    s.render.gpu.mean_ms = 1.5;
    s.render.rendered_fps = 59.98;
    s.queue.jitter_ms = 1.3;
    s.queue_target = 1;
    let settings = DisplaySettings {
        bitrate_kbps: 4900,
        full_range: true,
        ..Default::default()
    };
    let status = s.lite_status(settings, 0.02);
    assert_eq!(status.network, "2.8 / 4.9 Mbps");
    assert_eq!(status.receive, "0.80 ms");
    assert_eq!(status.decode, "2.60 ms");
    assert_eq!(status.render, "0.70 ms");
    assert_eq!(status.gpu, "1.50 ms");
    assert_eq!(status.packet_loss, "0.02%");
    assert_eq!(status.fps, "59.98 FPS");
    assert_eq!(status.frame_queue, "0 / 1 · jitter 1.3 ms");
    assert_eq!(status.presentation, "Fill · Full");
    assert!(status.healthy);
    assert!(!s.lite_status(settings, 1.5).healthy);
    s.decode.current.receive_ms = 12.;
    assert!(!s.lite_status(settings, 0.).healthy);
    assert_eq!(normalize_wifi_signal(-1), 0.);
    assert_eq!(normalize_wifi_signal(1), 1. / 3.);
    assert_eq!(normalize_wifi_signal(10), 1.);
    assert_eq!(normalize_fps(60., 60), 0.8);
    assert_eq!(normalize_fps(90., 60), 1.);
}

#[test]
fn performance_refresh_tracks_deltas_and_falls_back_to_configured_bitrate() {
    let mut p = PerformanceLite::default();
    let mut s = StreamSnapshot::default();
    let settings = DisplaySettings {
        bitrate_kbps: 15000,
        ..Default::default()
    };
    s.decode.total_received_frames = 500;
    s.decode.network_dropped_frames = 4;
    let first = p.refresh(&s, settings);
    assert_eq!(first.network, "15.0 / 15.0 Mbps");
    assert_eq!(first.packet_loss, "0.00%");
    assert_eq!(first.frame_queue, "0 / 0");
    s.decode.total_received_frames += 99;
    s.decode.network_dropped_frames += 1;
    assert_eq!(p.refresh(&s, settings).packet_loss, "1.00%");
}
