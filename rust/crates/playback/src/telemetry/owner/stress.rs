//! Host-only replay with the real Switch draw gate and a separate producer.
use super::*;
use crate::{switch_channel, Options};
use artemis_stream::{AV1, AV1_MAIN10, H264, HEVC, HEVC_MAIN10};
use std::{env, format, fs, path::Path, println, thread};

mod recovery;

fn packets(dir: &Path, size: &str, codec: &str) -> Vec<Vec<u8>> {
    let ext = if codec.starts_with("av1") {
        "ivf"
    } else if codec == "h264" {
        "h264"
    } else {
        "hevc"
    };
    let file = format!("{size}-{codec}.{ext}");
    let raw = fs::read(dir.join(&file)).unwrap();
    let mut pos = 0;
    let mut frames = Vec::new();
    if ext == "ivf" {
        pos = 32;
        while pos < raw.len() {
            let len = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
            pos += 12;
            frames.push(raw[pos..pos + len].to_vec());
            pos += len;
        }
    } else {
        for line in fs::read_to_string(dir.join(format!("{file}.sizes")))
            .unwrap()
            .lines()
        {
            let len: usize = line.trim().parse().unwrap();
            frames.push(raw[pos..pos + len].to_vec());
            pos += len;
        }
    }
    assert_eq!(pos, raw.len());
    assert_eq!(frames.len(), 12);
    frames
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Poll,
    Wake,
    Adaptive,
    Variable,
}

fn replay(
    dir: &Path,
    size: (i32, i32),
    codec: &'static str,
    format: u32,
    fps: i32,
    mode: Mode,
    extra: usize,
) {
    let (width, height) = size;
    let size = format!("{width}x{height}");
    let frames = packets(dir, &size, codec);
    let (tx, rx) = switch_channel(3).unwrap();
    let mut p = Player::threaded(
        rx,
        Options {
            threads: 1,
            low_delay: true,
            ..Options::default()
        },
    )
    .unwrap();
    p.set_adaptive_reserve(mode == Mode::Variable);
    p.set_pacing(
        if matches!(mode, Mode::Poll | Mode::Wake) {
            Pacing::LowLatency
        } else {
            Pacing::Adaptive
        },
        60,
    );
    assert!(tx.configure(format, width, height, fps));
    tx.begin();
    let fps = fps as usize;
    let mut arrivals = Vec::new();
    // Steady motion with a repeatable 0-3 ms offset, a three-picture
    // burst, two isolated updates and a final half-second of motion.
    let steady = fps * (extra + 1);
    for i in 0..steady + fps / 2 {
        let tick = if (steady..steady + 3).contains(&i) {
            steady + 2
        } else {
            i
        };
        arrivals.push((tick * 1_000_000 / fps + tick * 971 % 3001) as u64);
    }
    let isolated = arrivals.len() + 1;
    let offset = extra as u64 * 1_000_000;
    arrivals.extend([offset + 1_700_000, offset + 1_950_000]);
    arrivals.extend((0..fps / 2).map(|i| offset + 2_150_000 + (i * 1_000_000 / fps) as u64));
    let stall_at = Duration::from_micros(offset + 1_100_000);
    let count = arrivals.len();
    let start = Instant::now();
    let producer = thread::spawn(move || {
        for (i, us) in arrivals.into_iter().enumerate() {
            thread::sleep(Duration::from_micros(us).saturating_sub(start.elapsed()));
            // Use unique PTS even when network delivery is simultaneous.
            assert!(
                tx.enqueue(
                    i as i32 + 1,
                    i % 12 == 0,
                    (i * 1_000_000 / fps + 1) as u64,
                    core::iter::once(frames[i % 12].as_slice())
                ),
                "{width}x{height} {codec} {fps} {mode:?}: rejected input {}",
                i + 1
            );
        }
        tx
    });
    let mut last = 0;
    let mut selected = 0;
    let mut tail = 0;
    let mut wait = Vec::new();
    let mut pipeline = Vec::new();
    let mut intervals = Vec::new();
    let mut previous = None;
    let mut max_skip_run = 0;
    let mut before_stall = None;
    let mut forced_gap = 0;
    let mut hid = Duration::ZERO;
    let mut hid_max = Duration::ZERO;
    let mut steady_hid = Duration::ZERO;
    let mut stall = false;
    let mut prepared = 0;
    let mut deferrals = 0;
    let mut max_age = Duration::ZERO;
    let mut replaced = 0;
    while start.elapsed() < Duration::from_secs(5 + extra as u64) && last != count {
        let now = start.elapsed();
        let sampled = now >= hid;
        if sampled {
            hid_max = hid_max.max(now.saturating_sub(hid) + Duration::from_millis(4));
            if now >= Duration::from_millis(250) && now < Duration::from_secs(1 + extra as u64) {
                steady_hid = steady_hid.max(now.saturating_sub(hid) + Duration::from_millis(4));
            }
            hid = now + Duration::from_millis(4);
        }
        let mut deferred = false;
        let mut candidate = None;
        let mut prepare = |frame: &Frame| {
            if !sampled && hid.saturating_sub(start.elapsed()) <= Duration::from_micros(750) {
                deferred = true;
                deferrals += 1;
                return false;
            }
            candidate = frame.pts();
            prepared += 1;
            true
        };
        let next = if mode == Mode::Wake {
            p.schedule(
                Platform::Switch,
                Some(&mut |frame| {
                    if !prepare(frame) {
                        return false;
                    }
                    let heavy = !stall && start.elapsed() >= stall_at;
                    stall |= heavy;
                    thread::sleep(Duration::from_millis(if heavy { 38 } else { 1 }));
                    true
                }),
            )
        } else {
            p.schedule(Platform::Switch, None)
        }
        .unwrap();
        if let Some(frame) = next {
            if candidate.is_none() {
                let heavy = !stall && start.elapsed() >= stall_at;
                stall |= heavy;
                thread::sleep(Duration::from_millis(if heavy { 38 } else { 1 }));
            }
            let id = frame.decoded.transport.unwrap().number as usize;
            assert!(id > last && id <= count && p.can_redraw(&frame));
            if candidate.is_some() && candidate != frame.frame.pts() {
                replaced += 1;
            }
            selected += 1;
            let timing = frame.decoded.timing;
            let age = frame.selected - timing.decode_done;
            max_age = max_age.max(age);
            if (isolated..isolated + 2).contains(&id) {
                tail += 1;
            }
            let shown = p.owner.epoch.elapsed();
            if !stall {
                before_stall = Some(shown);
            } else if let Some(prior) = before_stall.take() {
                forced_gap = shown.saturating_sub(prior).as_micros();
            }
            if id > fps / 4 && id <= steady {
                if let Some(prev) = previous.replace(shown) {
                    intervals.push(shown.saturating_sub(prev).as_micros());
                    max_skip_run = max_skip_run.max(id - last - 1);
                }
                wait.push(age.as_micros());
                pipeline.push((shown - timing.network_complete).as_micros());
            }
            last = id;
            p.presented(frame, false, PassTimes::default(), None);
        } else if deferred {
            thread::sleep(hid.saturating_sub(start.elapsed()));
        } else if mode == Mode::Wake {
            p.wait_on_platform(hid.saturating_sub(start.elapsed()), Platform::Switch);
        } else {
            thread::sleep(Duration::from_millis(2));
        }
    }
    let tx = producer.join().unwrap();
    let m = p.metrics();
    let q = m.snapshot.queue;
    wait.sort_unstable();
    pipeline.sort_unstable();
    let steady_skips = steady - fps / 4 - pipeline.len();
    assert!(!intervals.is_empty(), "not enough steady frames displayed");
    intervals.sort_unstable();
    let slowest = &intervals[intervals.len() - intervals.len().div_ceil(100)..];
    let low = 1e6 * slowest.len() as f64 / slowest.iter().sum::<u128>() as f64;
    let mean = |samples: &[u128]| samples.iter().sum::<u128>() as f64 / samples.len() as f64;
    println!(
        "means {size} {codec} {fps} {mode:?} pipeline={:.1} interval={:.1} forcedGap={forced_gap}",
        mean(&pipeline),
        mean(&intervals)
    );
    let long = intervals
        .iter()
        .filter(|&&us| us > 1_500_000 / fps as u128)
        .count();
    println!("cadence {size} {codec} {fps} {mode:?} samples={} low1={low:.2} pipe99={} pipeMax={} gap99={} gapMax={} long={long} maxSkipRun={max_skip_run}",
        pipeline.len(), pipeline[pipeline.len()*99/100], pipeline.last().unwrap(),
        intervals[intervals.len()*99/100], intervals.last().unwrap());
    let coarse = p.worker.as_ref().unwrap().coarse_timer();
    println!("replay {size} {codec} {fps} {mode:?} input={count} decoded={} shown={selected} skipped={} isolated={tail} wait50={} pipe50={} pipe95={} maxAge={} hidMax={} prepared={prepared} deferred={deferrals} replaced={replaced} steadySkips={steady_skips} steadyHid={} coarse={coarse}",
        m.decoded, q.skipped, wait[wait.len()/2], pipeline[pipeline.len()/2], pipeline[pipeline.len()*95/100],
        max_age.as_micros(), hid_max.as_micros(), steady_hid.as_micros());
    assert_eq!(m.accepted, count as u64);
    assert_eq!(m.decoded, m.accepted);
    assert_eq!(
        (m.decode_errors, m.discarded_packets, m.pending_packets),
        (0, 0, 0)
    );
    assert_eq!((last, q.depth, tail), (count, 0, 2));
    assert_eq!(m.presented + q.dropped(), m.decoded);
    assert!(stall);
    assert_eq!(prepared > 0, mode == Mode::Wake && matches!(fps, 30 | 60));
    tx.halt();
    p.shutdown_with_pump(|| {});
}

#[test]
#[ignore = "requires generated video fixtures in ARTEMIS_STRESS_DIR"]
fn switch_pipeline_ab() {
    let dir = env::var_os("ARTEMIS_STRESS_DIR").unwrap();
    for round in 0..6 {
        let mut modes = [Mode::Poll, Mode::Wake];
        if round % 2 == 1 {
            modes.reverse();
        }
        for mode in modes {
            replay(Path::new(&dir), (1280, 720), "hevc", HEVC, 60, mode, 0);
        }
    }
}

#[test]
#[ignore = "requires generated video fixtures in ARTEMIS_STRESS_DIR"]
fn switch_pipeline_matrix() {
    let dir = env::var_os("ARTEMIS_STRESS_DIR").unwrap();
    let dir = Path::new(&dir);
    for (width, height) in [(1280, 720), (1920, 1080)] {
        for (codec, format) in [
            ("hevc", HEVC),
            ("h264", H264),
            ("av1", AV1),
            ("hevc10", HEVC_MAIN10),
            ("av110", AV1_MAIN10),
        ] {
            for fps in [60, 30] {
                for mode in [Mode::Poll, Mode::Wake, Mode::Adaptive, Mode::Variable] {
                    if mode != Mode::Wake && !(width == 1280 && codec == "hevc") {
                        continue;
                    }
                    replay(dir, (width, height), codec, format, fps, mode, 0);
                }
            }
        }
    }
}

#[test]
#[ignore = "requires generated video fixtures in ARTEMIS_STRESS_DIR"]
fn switch_pipeline_lows() {
    let dir = env::var_os("ARTEMIS_STRESS_DIR").unwrap();
    for (size, mode) in [
        ((1280, 720), Mode::Poll),
        ((1280, 720), Mode::Wake),
        ((1920, 1080), Mode::Wake),
        ((1920, 1080), Mode::Poll),
    ] {
        replay(Path::new(&dir), size, "hevc", HEVC, 60, mode, 19);
    }
}
