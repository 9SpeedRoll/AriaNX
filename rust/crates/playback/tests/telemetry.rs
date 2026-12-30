#![cfg(feature = "stream")]
use artemis_playback::{channel, Renderer};
use artemis_stream::{DecodeResult, DecodeUnit, Fragment, VideoFormat, VideoRenderer, H264};

fn setup(tx: &Renderer) {
    assert_eq!(
        tx.setup(VideoFormat {
            format: H264,
            width: 32,
            height: 24,
            fps: 5
        }),
        0
    );
    tx.start();
}

fn submit(tx: &Renderer, number: i32, pts: u64, key: bool, latency: u16, bytes: &[u8]) -> bool {
    let receive_us = 50_000_000 + number as u64 * 10_000;
    matches!(
        tx.submit(DecodeUnit {
            number,
            idr: key,
            presentation_us: pts,
            host_latency_tenths_ms: latency,
            receive_us,
            enqueue_us: receive_us + 3000,
            rtp_timestamp: 900,
            hdr: false,
            color_space: 0,
            fragments: &[
                Fragment {
                    kind: 1,
                    bytes: &bytes[..1]
                },
                Fragment {
                    kind: 0,
                    bytes: &bytes[1..]
                }
            ],
        }),
        DecodeResult::Ok
    )
}

#[test]
fn stream_timestamps_reach_the_benchmark_even_when_arrivals_are_uneven() {
    let (tx, mut rx) = channel(1).unwrap();
    assert!(tx.configure(H264, 32, 24, 60));
    tx.start();
    let mut benchmark = artemis_benchmark::Benchmark::default();
    benchmark.start(60);
    for number in 0..=58 {
        let ticks = number * 90_000 / 58;
        let ready = 1_000_000 + u64::from(ticks) * 100 / 9 + if number == 12 { 8000 } else { 0 };
        assert!(matches!(
            tx.submit(DecodeUnit {
                number: number as i32,
                idr: number == 0,
                host_latency_tenths_ms: 0,
                receive_us: ready - 100,
                enqueue_us: ready,
                presentation_us: u64::from(ticks) * 100 / 9,
                rtp_timestamp: ticks,
                hdr: false,
                color_space: 0,
                fragments: &[Fragment {
                    kind: 1,
                    bytes: b"abc"
                }],
            }),
            DecodeResult::Ok
        ));
        rx.pop().unwrap();
        if number == 0 || number == 58 {
            let mut snapshot = rx.metrics().snapshot;
            snapshot.pipeline.first_present = Some(std::time::Duration::ZERO);
            assert!(benchmark.tick(ready / 1000, Some(&snapshot)));
        }
    }
    let c = benchmark.stop().cadence.unwrap();
    assert_eq!(c.rtp_fps(), Some(58.0));
    assert_eq!((c.assembly_intervals, c.assembly_delays), (58, 1));
}

#[test]
fn input_counters_distinguish_local_discard_from_network_loss() {
    let (tx, rx) = channel(1).unwrap();
    setup(&tx);
    assert!(rx.metrics().need_idr);
    assert!(submit(&tx, 1, 2, true, 15, b"ABC"));
    let active = rx.metrics();
    assert!(!active.need_idr);
    assert!(!submit(&tx, 2, 1, false, 0, b"DE"));
    let recovery = rx.metrics();
    assert!(recovery.need_idr);
    assert_ne!(recovery.generation, active.generation);
    assert!(!submit(&tx, 3, 3, false, 25, b"FGH"));
    assert!(submit(&tx, 4, 4, true, 20, b"IJKL"));
    let metrics = rx.metrics();
    assert_eq!(metrics.generation, recovery.generation);
    assert!(!metrics.need_idr);
    assert_eq!(
        (metrics.bytes, metrics.received, metrics.accepted),
        (12, 4, 2)
    );
    assert_eq!((metrics.discarded_packets, metrics.pending_packets), (1, 1));
    assert_eq!(metrics.host_latency_ms, Some(2.0));
    let unit = metrics.last_received.unwrap();
    assert_eq!(
        (unit.number, unit.bytes, unit.enqueue_us - unit.receive_us),
        (4, 4, 3000)
    );
    assert_eq!(unit.rtp_timestamp, 900);
    assert_eq!(metrics.snapshot.decode.network_dropped_frames, 0);
    assert!(metrics.snapshot.pipeline.first_packet.is_some());
}

#[cfg(feature = "ffmpeg")]
mod native {
    use super::*;
    use artemis_playback::{
        telemetry::{Benchmark, DisplaySettings, Pacing, PassTimes},
        Options, Player,
    };
    use std::time::Duration;
    const H264_DATA: &[u8] = include_bytes!("../../decoder/tests/data/test.h264");

    fn player() -> (Renderer, Player) {
        let (tx, rx) = channel(3).unwrap();
        setup(&tx);
        let player = Player::new(
            rx,
            Options {
                threads: 1,
                low_delay: false,
                ..Options::default()
            },
        );
        (tx, player)
    }

    fn burst(tx: &Renderer, base: i32) {
        assert!(submit(tx, base, 100, true, 15, &H264_DATA[..486]));
        assert!(submit(tx, base + 1, 300, false, 25, &H264_DATA[486..575]));
        assert!(submit(tx, base + 2, 200, false, 35, &H264_DATA[575..]));
    }

    #[test]
    fn switch_one_frame_profile_decodes_a_burst_without_buffering_an_extra_picture() {
        let (tx, rx) = artemis_playback::switch_channel(1).unwrap();
        setup(&tx);
        let mut player = Player::new(
            rx,
            Options {
                threads: 1,
                low_delay: false,
                ..Options::default()
            },
        );
        player.set_pacing(Pacing::LowLatency, 60);
        burst(&tx, 1);
        let next = player.pump_scheduled().unwrap().unwrap();
        assert_eq!(next.frame.pts(), Some(200));
        let metrics = player.metrics();
        assert_eq!(metrics.discarded_packets, 0);
        assert_eq!(metrics.snapshot.queue_target, 0);
        assert_eq!(metrics.snapshot.queue.skipped, 1);
        assert!(player.can_redraw(&next));
        tx.stop();
        assert!(!player.can_redraw(&next));
    }

    #[test]
    fn delayed_frames_match_their_own_packet_and_transport_clock() {
        let (tx, mut player) = player();
        burst(&tx, 1);
        let mut order = Vec::new();
        for _ in 0..3 {
            let frames = player.pump_frames().unwrap().unwrap();
            assert_eq!(frames.len(), player.decoded_batch().len());
            for (frame, decoded) in frames.iter().zip(player.decoded_batch()) {
                let unit = decoded.transport.unwrap();
                assert_eq!(Some(unit.presentation_us as i64), frame.pts());
                assert_eq!(unit.submitted, decoded.timing.network_complete);
                assert!(decoded.timing.decode_done >= unit.submitted);
                order.push((unit.number, unit.host_latency_tenths_ms));
            }
        }
        assert_eq!(order, [(1, 15), (3, 35)]);
        assert_eq!(player.finish().unwrap().len(), 1);
        assert_eq!(player.decoded_batch()[0].transport.unwrap().number, 2);
        let metrics = player.metrics();
        assert_eq!((metrics.decoded, metrics.presented), (3, 0));
        assert_eq!(metrics.last_received.unwrap().number, 3);
        assert_eq!(metrics.last_decoded.unwrap().number, Some(2));
        assert_eq!(metrics.last_selected, None);
        assert_eq!(metrics.last_presented, None);
        assert_eq!(metrics.bytes, H264_DATA.len() as u64);
        assert!(metrics.snapshot.sample(0).is_none());
    }

    #[test]
    fn extreme_selects_newest_and_commits_only_successful_current_draws() {
        let (tx, mut player) = player();
        player.set_pacing(Pacing::Extreme, 60);
        let mut benchmark = Benchmark::default();
        assert!(benchmark.start(5));
        assert!(!player.tick_benchmark(&mut benchmark));
        burst(&tx, 1);
        let frame = player.pump_scheduled().unwrap().unwrap();
        assert_eq!(frame.frame.pts(), Some(200));
        assert_eq!(frame.decoded.transport.unwrap().number, 3);
        let selected = player.metrics();
        assert_eq!(selected.presented, 0);
        assert_eq!(selected.last_presented, None);
        assert_eq!(selected.last_selected.unwrap().number, Some(3));
        assert_eq!(selected.last_selected.unwrap().elapsed, frame.selected);
        assert!(player.record_presentation(&frame, true, PassTimes::default(), Some(350)));
        let initial = player.metrics().last_presented;
        assert!(player.record_presentation(&frame, true, PassTimes::default(), None));
        assert_eq!(player.metrics().last_presented, initial);
        assert!(player.can_redraw(&frame));
        assert!(player.pump_scheduled().unwrap().is_none());
        assert!(player.can_redraw(&frame));
        let metrics = player.metrics();
        assert_eq!(metrics.presented, 1);
        assert_eq!(metrics.snapshot.queue.skipped, 1);
        assert_eq!(metrics.snapshot.pipeline.gpu_submit.mean, 0.35);
        assert!(player.tick_benchmark(&mut benchmark));
        assert_eq!(benchmark.sample_count(), 1);
        let log = player.take_log(Duration::ZERO).unwrap();
        assert_eq!(
            (log.cadence.frames, log.cadence.outputs, log.cadence.fresh),
            (3, 2, 1)
        );
        let m = log.metrics;
        let received = m.last_received.unwrap();
        let decoded = m.last_decoded.unwrap();
        let selected = m.last_selected.unwrap();
        let video = m.snapshot.decoded_video.unwrap();
        assert_eq!((video.width, video.height, video.codec), (32, 24, "H.264"));
        let presented = m.last_presented.unwrap();
        assert_eq!(decoded.number, Some(received.number));
        assert_eq!(selected.number, decoded.number);
        assert_eq!(presented.number, selected.number);
        assert_eq!(decoded.elapsed, frame.decoded.timing.decode_done);
        assert!(received.submitted <= decoded.elapsed && decoded.elapsed <= selected.elapsed);
        assert!(selected.elapsed <= presented.elapsed && presented.elapsed <= log.elapsed);
        assert_eq!(m.max_present_gap, Duration::ZERO);
        assert_eq!(log.cadence.assembly_max_ms, 3.0);
        assert!(log.to_string().contains("host=2.50ms"));
        assert!(player.take_log(Duration::from_secs(60)).is_none());
        assert_eq!(player.take_log(Duration::ZERO).unwrap().cadence.frames, 0);
        assert!(!player
            .refresh_lite(DisplaySettings::default())
            .fps
            .is_empty());

        tx.stop();
        assert!(!player.can_redraw(&frame));
        setup(&tx);
        burst(&tx, 4);
        let stale = player.pump_scheduled().unwrap().unwrap();
        assert!(!player.can_redraw(&frame));
        assert!(player.can_redraw(&stale));
        tx.stop();
        player.presented(stale, false, PassTimes::default(), None);
        let halted = player.metrics();
        assert_eq!(halted.presented, 1);
        assert_eq!(halted.last_decoded, None);
        assert_eq!(halted.snapshot.decoded_video, None);
        assert_eq!(halted.last_selected, None);
        assert_eq!(halted.last_presented, None);
        assert!(!player.tick_benchmark(&mut benchmark));
        assert!(player.pump_scheduled().unwrap().is_none());
    }

    #[test]
    fn early_dequeue_does_not_move_the_previous_present_timestamp() {
        let (tx, mut player) = player();
        player.set_pacing(Pacing::Extreme, 60);
        let mut samples = Vec::new();
        for id in [1, 4] {
            burst(&tx, id);
            let frame = player.pump_scheduled().unwrap().unwrap();
            let returned = std::time::Instant::now();
            assert!(player.record_presentation_at(
                &frame,
                true,
                PassTimes::default(),
                None,
                returned
            ));
            let displayed = player.last_display().0;
            assert_eq!(player.metrics().last_presented.unwrap().elapsed, displayed);
            samples.push((returned, displayed));
        }
        assert_eq!(samples[1].1 - samples[0].1, samples[1].0 - samples[0].0);
    }

    #[test]
    fn overflow_during_a_draw_cannot_commit_the_old_generation() {
        let (tx, mut player) = player();
        player.set_pacing(Pacing::LowLatency, 60);
        burst(&tx, 1);
        let frame = player.pump_scheduled().unwrap().unwrap();
        assert!(player.can_redraw(&frame));
        burst(&tx, 4);
        // A fourth incoming packet overflows the three-slot queue while the
        // UI still holds a frame for submission. The new IDR starts over.
        burst(&tx, 7);
        assert!(!player.record_presentation(&frame, true, PassTimes::default(), Some(350)));
        assert!(!player.can_redraw(&frame));
        assert_eq!(player.metrics().presented, 0);
        let fresh = player.pump_scheduled().unwrap().unwrap();
        assert!(player.record_presentation(&fresh, true, PassTimes::default(), None));
        assert_eq!(player.metrics().presented, 1);
    }

    #[test]
    fn ui_and_benchmark_windows_report_loss_and_pass_costs() {
        let (tx, mut player) = player();
        player.set_pacing(Pacing::LowLatency, 60);
        let mut benchmark = Benchmark::default();
        benchmark.start(5);
        burst(&tx, 1);
        let frame = player.pump_scheduled().unwrap().unwrap();
        let passes = PassTimes {
            gpu_us: Some(750),
            ..Default::default()
        };
        player.presented(frame, false, passes, None);
        assert!(player.tick_benchmark(&mut benchmark));
        std::thread::sleep(Duration::from_millis(260));
        // One missing frame number between bursts. The rejected delta is
        // still a received frame, not another gap in the network stream.
        player.request_idr();
        assert_eq!(player.metrics().decode_errors, 0);
        assert!(!submit(&tx, 5, 50, false, 10, b"delta"));
        burst(&tx, 6);
        let frame = player.pump_scheduled().unwrap().unwrap();
        player.presented(frame, false, passes, None);
        assert!(player.tick_benchmark(&mut benchmark));
        let metrics = player.metrics();
        assert!(metrics.max_present_gap >= Duration::from_millis(250));
        assert_eq!(metrics.last_presented.unwrap().number, Some(8));
        let snapshot = metrics.snapshot;
        assert_eq!(snapshot.decode.network_dropped_frames, 1);
        assert_eq!(snapshot.decode.total_received_frames, 7);
        assert_eq!(snapshot.decode.current.receive_ms, 3.0);
        assert!(snapshot.decode.decoded_fps > 0.0 && snapshot.render.rendered_fps > 0.0);
        assert_eq!(snapshot.render.gpu.mean_ms, 0.75);
        assert!(snapshot.decode.video_mbps > 0.0);
        let summary = benchmark.stop();
        assert_eq!(summary.sample_count, 2);
        assert_eq!(summary.counters.network_dropped_frames, 1);
        assert!(summary.startup.first_present_ms.is_some());
    }

    #[test]
    fn adaptive_failure_discards_retained_frame_and_stays_terminal() {
        let (tx, mut player) = player();
        burst(&tx, 1);
        let first = player.pump_scheduled().unwrap().unwrap();
        assert_eq!(first.frame.pts(), Some(100));
        assert_eq!(player.metrics().snapshot.queue.depth, 1);
        player.recover();
        assert_eq!(player.metrics().decode_errors, 1);
        assert!(player.pump_scheduled().is_err());
        assert!(!player.can_redraw(&first));
        assert_eq!(player.metrics().snapshot.queue.depth, 0);
        assert!(!submit(&tx, 4, 400, false, 30, b"delta"));
    }
}
