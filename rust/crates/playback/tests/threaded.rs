//! Desktop integration checks for the scheduled FFmpeg worker. No video device required.
#![cfg(all(feature = "stream", feature = "ffmpeg", not(target_os = "horizon")))]

use artemis_decoder::Backend;
use artemis_playback::{
    channel,
    telemetry::{Pacing, PassTimes, ScheduledFrame},
    Options, Player, Renderer,
};
use artemis_stream::{VideoFormat, VideoRenderer, H264};
use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const REORDERED: &[u8] = include_bytes!("../../decoder/tests/data/test.h264");
const EXPECTED: &[u8] = include_bytes!("../../decoder/tests/data/expected.nv12");
const TIMEOUT: Duration = Duration::from_secs(5);

fn start(tx: &Renderer, width: i32, height: i32) {
    assert_eq!(
        tx.setup(VideoFormat {
            format: H264,
            width,
            height,
            fps: 60
        }),
        0
    );
    tx.start();
}

fn threaded() -> (Renderer, Player) {
    let (tx, rx) = channel(9).unwrap();
    let (started, ready) = mpsc::channel();
    let mut player = Player::threaded_with_setup(
        rx,
        Options {
            threads: 1,
            low_delay: false,
            ..Options::default()
        },
        move || started.send(thread::current().id()).unwrap(),
    )
    .unwrap();
    assert_ne!(ready.recv_timeout(TIMEOUT).unwrap(), thread::current().id());
    player.set_pacing(Pacing::LowLatency, 60);
    (tx, player)
}

fn packet(tx: &Renderer, number: i32, pts: u64, idr: bool, bytes: &[u8]) {
    assert!(tx.enqueue(number, idr, pts, [&bytes[..2], &bytes[2..]].into_iter()));
}

// Do not pump while waiting. This must progress independently of presentation.
fn wait_decoded(player: &Player, count: u64) {
    let deadline = Instant::now() + TIMEOUT;
    while player.metrics().decoded < count {
        assert!(
            Instant::now() < deadline,
            "worker did not decode {count} pictures"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn scheduled(player: &mut Player) -> ScheduledFrame {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(output) = player.pump_scheduled().unwrap() {
            assert!(player.can_redraw(&output));
            assert_eq!(player.backend(), Some(Backend::Software));
            let unit = output.decoded.transport.unwrap();
            assert_eq!(output.frame.pts(), Some(unit.presentation_us as i64));
            assert_eq!(unit.submitted, output.decoded.timing.network_complete);
            assert!(unit.submitted <= output.decoded.timing.decode_done);
            return output;
        }
        assert!(Instant::now() < deadline, "missing scheduled picture");
        thread::sleep(Duration::from_millis(1));
    }
}

fn next(player: &mut Player, number: i32, pts: i64) -> ScheduledFrame {
    let output = scheduled(player);
    assert_eq!(output.decoded.transport.unwrap().number, number);
    assert_eq!(output.frame.pts(), Some(pts));
    output
}

#[test]
fn prepared_draw_honors_input_deferral_without_consuming_a_refresh() {
    let (tx, mut player) = threaded();
    start(&tx, 32, 24);
    packet(&tx, 1, 100, true, &REORDERED[..486]);
    packet(&tx, 2, 300, false, &REORDERED[486..575]);
    let mut deferred = false;
    let deadline = Instant::now() + TIMEOUT;
    while !deferred {
        assert!(Instant::now() < deadline);
        player.wait_for_video(Duration::from_millis(4));
        let result = player
            .pump_prepared(|frame| {
                assert_eq!(frame.pts(), Some(100));
                deferred = true;
                false
            })
            .unwrap();
        assert!(result.is_none());
    }
    assert_eq!(player.metrics().snapshot.queue.selected, 0);
    let next = player.pump_prepared(|_| true).unwrap().unwrap();
    assert_eq!(next.frame.pts(), Some(100));
    let q = player.metrics().snapshot.queue;
    assert_eq!((q.selected, q.skipped), (1, 0));
}

#[test]
fn stopping_during_preparation_cannot_present_a_stale_picture() {
    let (tx, mut player) = threaded();
    start(&tx, 32, 24);
    packet(&tx, 1, 100, true, &REORDERED[..486]);
    packet(&tx, 2, 300, false, &REORDERED[486..575]);
    let mut stopped = false;
    let deadline = Instant::now() + TIMEOUT;
    while !stopped {
        assert!(Instant::now() < deadline);
        player.wait_for_video(Duration::from_millis(4));
        assert!(player
            .pump_prepared(|_| {
                tx.stop();
                stopped = true;
                true
            })
            .unwrap()
            .is_none());
    }
    assert!(!player.is_live());
    assert_eq!(player.metrics().snapshot.queue.depth, 0);
}

#[test]
fn interactive_worker_wakes_the_owner_and_retires_old_output() {
    let (tx, rx) = channel(9).unwrap();
    let mut player = Player::interactive(
        rx,
        Options {
            threads: 1,
            ..Default::default()
        },
    )
    .unwrap();
    player.set_pacing(Pacing::LowLatency, 60);
    start(&tx, 32, 24);
    for (n, data) in [&REORDERED[..486], &REORDERED[486..575], &REORDERED[575..]]
        .into_iter()
        .enumerate()
    {
        packet(&tx, n as i32 + 1, (n as u64 + 1) * 16667, n == 0, data);
    }
    let started = Instant::now();
    player.wait_for_video(TIMEOUT);
    assert!(started.elapsed() < TIMEOUT, "missed worker wake");
    let frame = scheduled(&mut player);
    tx.stop();
    assert!(!player.can_redraw(&frame));
    assert!(player.pump_scheduled().unwrap().is_none());
    player.shutdown_with_pump(|| {});
}

#[test]
fn threaded_adaptive_displays_sparse_desktop_updates_after_sixty_fps() {
    let (tx, rx) = artemis_playback::switch_channel(3).unwrap();
    let mut player = Player::threaded(
        rx,
        Options {
            threads: 1,
            low_delay: false,
            ..Options::default()
        },
    )
    .unwrap();
    player.set_pacing(Pacing::Adaptive, 60);
    start(&tx, 32, 24);
    let mut observed = Vec::new();
    let mut submitted = 0;
    let epoch = Instant::now();
    // A second of continuous video, then five isolated updates. B frames
    // reorder frame numbers, so match the decoder's actual output IDs.
    let mut expected = Vec::new();
    while epoch.elapsed() < Duration::from_millis(6750) {
        let now = epoch.elapsed();
        let at = if submitted < 60 {
            Duration::from_nanos(16_666_667 * submitted)
        } else {
            Duration::from_millis(2500 + (submitted - 60) * 1000)
        };
        if submitted < 65 && now >= at {
            let (offset, data) = match submitted % 3 {
                0 => (0, &REORDERED[..486]),
                1 => (2, &REORDERED[486..575]),
                _ => (1, &REORDERED[575..]),
            };
            packet(
                &tx,
                submitted as i32 + 1,
                (submitted / 3 * 3 + offset + 1) * 16667,
                offset == 0,
                data,
            );
            submitted += 1;
        }
        if let Some(f) = player.pump_scheduled().unwrap() {
            if f.decoded.timing.decode_done >= Duration::from_secs(2) {
                observed.push((
                    f.decoded.transport.unwrap().number,
                    f.selected.saturating_sub(f.decoded.timing.decode_done),
                ));
            }
            player.presented(f, false, PassTimes::default(), None);
        }
        if submitted >= 61 && expected.len() < (submitted - 60) as usize {
            let m = player.metrics();
            if m.decoded >= submitted - 1 {
                expected.push(m.last_decoded.unwrap().number.unwrap());
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(expected.len(), 5);
    assert_eq!(observed.iter().map(|e| e.0).collect::<Vec<_>>(), expected);
    assert!(
        observed.iter().all(|e| e.1 < Duration::from_millis(200)),
        "{observed:?}"
    );
    assert_eq!(player.metrics().snapshot.queue.depth, 0);
}

#[test]
fn threaded_decode_preserves_reordered_pixels_and_packet_metadata() {
    let (tx, mut player) = threaded();
    start(&tx, 32, 24);
    packet(&tx, 1, 100, true, &REORDERED[..486]);
    packet(&tx, 2, 300, false, &REORDERED[486..575]);
    wait_decoded(&player, 1);
    let waiting = player.take_log(Duration::ZERO).unwrap();
    assert_eq!(waiting.metrics.last_received.unwrap().number, 2);
    let decoded = waiting.metrics.last_decoded.unwrap();
    assert_eq!(decoded.number, Some(1));
    assert!(decoded.elapsed <= waiting.elapsed);
    assert_eq!(waiting.metrics.last_selected, None);
    let first = next(&mut player, 1, 100);
    packet(&tx, 3, 200, false, &REORDERED[575..]);
    let second = next(&mut player, 3, 200);
    assert!(player.record_presentation(&second, false, PassTimes::default(), None));
    let m = player.metrics();
    assert_eq!(m.presented, 1);
    assert_eq!(m.last_selected.unwrap().number, Some(3));
    assert_eq!(m.last_presented.unwrap().number, Some(3));
    tx.stop();
    drop(player);
    // The transferred AVFrame references outlive the decoder and its worker.
    for (picture, bytes) in [first, second].iter().zip(EXPECTED.as_chunks::<1152>().0) {
        let nv12 = picture.frame.to_nv12(false).unwrap();
        assert_eq!(nv12.luma(), &bytes[..768]);
        assert_eq!(nv12.chroma(), &bytes[768..]);
    }
}

#[test]
fn threaded_reconnect_skips_stale_pictures_and_recovery_is_terminal() {
    let (tx, mut player) = threaded();
    start(&tx, 32, 24);
    packet(&tx, 1, 100, true, &REORDERED[..486]);
    packet(&tx, 2, 300, false, &REORDERED[486..575]);
    let first = next(&mut player, 1, 100);
    packet(&tx, 3, 200, false, &REORDERED[575..]);
    wait_decoded(&player, 2);
    tx.stop();
    tx.cleanup();
    assert!(!player.can_redraw(&first));
    // Reuse the old PTS immediately, before the UI pumps stale output.
    start(&tx, 32, 24);
    packet(&tx, 10, 200, true, &REORDERED[..486]);
    packet(&tx, 11, 400, false, &REORDERED[486..575]);
    let live = next(&mut player, 10, 200);
    assert!(!player.record_presentation(&first, false, PassTimes::default(), None));
    assert_eq!(player.metrics().presented, 0);
    packet(&tx, 12, 300, false, &REORDERED[575..]);
    wait_decoded(&player, 4);
    player.recover();
    assert!(!player.is_live());
    assert!(!player.can_redraw(&live));
    assert!(player.pump_scheduled().is_err());
    packet(&tx, 14, 500, true, &REORDERED[..486]);
    packet(&tx, 15, 700, false, &REORDERED[486..575]);
    assert!(player.pump_scheduled().is_err());
    tx.stop();
    assert!(!player.is_live());
}

fn fill_output(tx: &Renderer, player: &Player) {
    // Three GOPs produce eight pictures and one delayed reference frame.
    // Presentation is deliberately stalled beyond the low-latency output slots.
    for n in [1, 4, 7] {
        let pts = n as u64 * 100;
        packet(tx, n, pts, true, &REORDERED[..486]);
        packet(tx, n + 1, pts + 200, false, &REORDERED[486..575]);
        packet(tx, n + 2, pts + 100, false, &REORDERED[575..]);
    }
    wait_decoded(player, 8);
    let metrics = player.metrics();
    assert_eq!(metrics.pending_packets, 0);
    assert_eq!(metrics.discarded_packets, 0);
    assert_eq!(metrics.presented, 0);
}

#[test]
fn adaptive_burst_retains_two_pictures_after_the_first_draw() {
    let (tx, mut player) = threaded();
    player.set_pacing(Pacing::Adaptive, 60);
    start(&tx, 32, 24);
    packet(&tx, 1, 100, true, &REORDERED[..486]);
    packet(&tx, 2, 300, false, &REORDERED[486..575]);
    packet(&tx, 3, 200, false, &REORDERED[575..]);
    packet(&tx, 4, 400, true, &REORDERED[..486]);
    packet(&tx, 5, 600, false, &REORDERED[486..575]);
    // The fourth decode guarantees that at least three pictures have been
    // published. Previously only two could reach the scheduler.
    wait_decoded(&player, 4);
    let _picture = scheduled(&mut player);
    let queue = player.metrics().snapshot.queue;
    assert_eq!(queue.max_push_burst, 3);
    assert_eq!(queue.depth, 2);
}

#[test]
fn threaded_low_latency_skips_stale_output_without_stalling_decode() {
    let (tx, mut player) = threaded();
    start(&tx, 32, 24);
    fill_output(&tx, &player);
    // The decoded count is updated before the batch is published. Thus the
    // latest ready frame on the first pump is either #7 or the B-picture #9.
    let mut current = scheduled(&mut player);
    if current.frame.pts() == Some(700) {
        assert_eq!(current.decoded.transport.unwrap().number, 7);
        current = scheduled(&mut player);
    }
    assert_eq!(current.frame.pts(), Some(800));
    assert_eq!(current.decoded.transport.unwrap().number, 9);
    assert!(player.metrics().snapshot.queue.skipped >= 1);
    assert!(player.record_presentation(&current, false, PassTimes::default(), None));
    assert_eq!(player.metrics().presented, 1);
}

#[test]
fn threaded_shutdown_joins_idle_and_full_workers_with_live_renderer() {
    for (full, pumped) in [(false, false), (false, true), (true, false), (true, true)] {
        // Bound even a deadlocked join. Keep the player on its owning thread.
        let (done, result) = mpsc::channel();
        let owner = thread::spawn(move || {
            let (tx, mut player) = threaded();
            start(&tx, 32, 24);
            assert!(player.pump_scheduled().unwrap().is_none());
            if full {
                fill_output(&tx, &player);
            }
            if pumped {
                let caller = thread::current().id();
                player.shutdown_with_pump(|| assert_eq!(thread::current().id(), caller));
            } else {
                drop(player);
            }
            // The callback has only a weak handle. No worker may retain the
            // receiver or keep accepting late packets after shutdown.
            assert!(!tx.configure(H264, 32, 24, 60));
            done.send(()).unwrap();
        });
        result
            .recv_timeout(TIMEOUT * 2)
            .expect("decoder owner failed to shut down");
        owner.join().unwrap();
    }
}

#[test]
fn worker_failure_survives_reset_before_first_poll() {
    let (tx, mut player) = threaded();
    start(&tx, 32, 24);
    packet(&tx, 1, 100, true, b"invalid");
    let deadline = Instant::now() + TIMEOUT;
    while player.metrics().decode_errors == 0 {
        assert!(Instant::now() < deadline, "worker did not report failure");
        thread::yield_now();
    }
    tx.stop();
    start(&tx, 32, 24);
    packet(&tx, 2, 200, true, &REORDERED[..486]);
    let deadline = Instant::now() + TIMEOUT;
    while let Ok(frame) = player.pump_scheduled() {
        assert!(frame.is_none() && Instant::now() < deadline);
        thread::yield_now();
    }
    assert!(player.pump_scheduled().is_err());
    assert!(!player.is_live());
}

/// Playback failed on Windows when the worker handed over a D3D11 picture.
/// Without a video device the decoder uses software and this still passes.
#[test]
fn hardware_pictures_reach_the_owner_in_system_memory() {
    const BLACK: &[u8] = include_bytes!("../../client/tests/native_loopback/black.h264");
    let (tx, rx) = channel(9).unwrap();
    let mut player = Player::interactive(
        rx,
        Options {
            hardware: true,
            ..Default::default()
        },
    )
    .unwrap();
    player.set_pacing(Pacing::LowLatency, 60);
    start(&tx, 1280, 720);
    let deadline = Instant::now() + TIMEOUT;
    let mut number = 0;
    let frame = loop {
        assert!(Instant::now() < deadline, "missing scheduled picture");
        number += 1;
        packet(&tx, number, number as u64 * 16667, true, BLACK);
        player.wait_for_video(Duration::from_millis(50));
        if let Some(output) = player.pump_scheduled().unwrap() {
            break output;
        }
    };
    println!("backend {:?}", player.backend());
    assert!(!frame.frame.hardware());
    assert!(frame.frame.to_nv12(false).is_ok());
    drop(frame);
    player.shutdown_with_pump(|| {});
}
