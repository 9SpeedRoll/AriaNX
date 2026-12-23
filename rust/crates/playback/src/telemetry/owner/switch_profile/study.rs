//! Compare Smooth with the other presets on recorded and simulated arrivals.
//! Run with: cargo test --release -p artemis-playback --features ffmpeg --lib
//! smooth_study -- --ignored --nocapture --test-threads=1
//! STUDY_PAUSE (us) and STUDY_SEED vary the simulated stalls. STUDY_INFER
//! reads source gaps from arrival times in place of one interval per picture.
//! STUDY_CAPTURE replays a console capture converted by
//! scripts/pacing-capture.py, using its recorded stream times.
use super::*;
use crate::telemetry::scenarios::{stream, Condition, Render};
use std::cell::RefCell;
use std::format;
use std::string::String;

std::thread_local!(static SHOWN: RefCell<Vec<(usize, Duration)>> = RefCell::default());
pub(super) fn shown(id: usize, at: Duration) {
    SHOWN.with(|s| s.borrow_mut().push((id, at)))
}

struct Run {
    input: Vec<Picture>,
    costs: Vec<(Duration, Duration)>,
    /// Source slot of each picture in stream intervals.
    slots: Vec<u64>,
    /// Recorded stream times, else one slot per 1500 ticks.
    rtp: Vec<u32>,
    /// Pictures within a second of an injected stall.
    stall: fn(usize) -> bool,
}

#[derive(Default)]
struct Total {
    delay: Vec<f64>,
    gap: Vec<f64>,
    steady_delay: Vec<f64>,
    steady_gap: Vec<f64>,
    stall_delay: Vec<f64>,
    stall_gap: Vec<f64>,
    screen: Vec<f64>,
    long: f64,
    skip: f64,
    uneven: f64,
    lost: f64,
    runs: f64,
    /// How far each gap ran past the gap between the two stream times.
    over: Vec<f64>,
}

fn pct(v: &[f64]) -> (f64, f64) {
    if v.is_empty() {
        return (0., 0.);
    }
    let d = Distribution::summarize(v.to_vec());
    (d.mean, d.p99)
}

/// `rate` is the stream rate, `refresh` the screen rate.
fn score(t: &mut Total, run: &Run, shown: &[(usize, Duration)], skipped: u64, refresh: u32) {
    let period = 1_000_000_000u128 / refresh as u128;
    for (n, &(id, at)) in shown.iter().enumerate() {
        let delay =
            (at.saturating_sub(run.input[id].timing.network_complete)).as_secs_f64() * 1000.;
        t.delay.push(delay);
        let stalled = (run.stall)(id);
        if stalled {
            &mut t.stall_delay
        } else {
            &mut t.steady_delay
        }
        .push(delay);
        if n > 0 {
            let gap = (at - shown[n - 1].1).as_secs_f64() * 1000.;
            t.gap.push(gap);
            if stalled {
                &mut t.stall_gap
            } else {
                &mut t.steady_gap
            }
            .push(gap);
            t.long += f64::from(gap > 25.);
            let source = (run.slots[id] - run.slots[shown[n - 1].0]) as f64 * 1000. / 60.;
            t.over.push((gap - source).max(0.));
        }
    }
    t.skip += skipped as f64;
    t.runs += 1.;
    // One picture per refresh, in order, over eight refresh phases.
    for phase in 0..8u128 {
        let phase = phase * period / 8;
        let mut last: Option<(usize, u128)> = None;
        for &(id, at) in shown {
            let ready = (at.as_nanos() + phase).div_ceil(period);
            let mut tick = ready;
            if let Some((prev, was)) = last {
                tick = tick.max(was + 1);
                if tick > ready + 1 {
                    t.lost += 1. / 8.;
                    continue;
                }
                let want = (run.slots[id] - run.slots[prev]) as f64 * refresh as f64 / 60.;
                t.uneven += f64::from(((tick - was) as f64 - want).abs() >= 0.75) / 8.;
            }
            let visible = Duration::from_nanos((tick * period - phase) as u64);
            t.screen.push(
                visible
                    .saturating_sub(run.input[id].timing.network_complete)
                    .as_secs_f64()
                    * 1000.,
            );
            last = Some((id, tick));
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Switch(Mode, u64, Recovery),
    /// Desktop Credit queue drawn once per refresh.
    Credit(u32, bool),
    /// Desktop playout clock.
    Clock(u32, Pacing),
}

fn desktop_credit(
    run: &Run,
    refresh: u32,
    reserve: bool,
    phase: Duration,
) -> (Vec<(usize, Duration)>, u64) {
    let mut q = FrameQueue::new(3, 60, Pacing::Adaptive).with_adaptive_reserve(reserve);
    let period = Duration::from_nanos(1_000_000_000 / u64::from(refresh));
    let mut now = phase;
    let mut cursor = 0;
    let mut shown = Vec::new();
    while cursor < run.input.len() || q.depth() > 0 {
        now += period;
        while cursor < run.input.len() && run.input[cursor].timing.decode_done <= now {
            let p = &run.input[cursor];
            q.push(cursor, p.timing.decode_done, Some(p.timing));
            cursor += 1;
        }
        if let Some((id, _)) = q.draw(now, None) {
            shown.push((id, now));
        }
    }
    let s = q.stats();
    (shown, s.skipped + s.overflow)
}

fn desktop_clock(run: &Run, mode: Pacing) -> (Vec<(usize, Duration)>, u64) {
    let mut q = FrameQueue::new(3, 60, mode).with_playout(true);
    let mut cursor = 0;
    let mut shown = Vec::new();
    loop {
        let due = q.playout_due();
        let ready = run.input.get(cursor).map(|p| p.timing.decode_done);
        match (due, ready) {
            (Some(due), ready) if ready.is_none_or(|r| due < r) => {
                let now = due.max(
                    shown
                        .last()
                        .map_or(Duration::ZERO, |s: &(usize, Duration)| s.1),
                );
                if let Some((id, _)) = q.draw(now, None) {
                    shown.push((id, now));
                }
            }
            (_, Some(_)) => {
                let p = &run.input[cursor];
                q.push_stamped(
                    cursor,
                    p.timing.decode_done,
                    Some(p.timing),
                    p.arrival,
                    Some(
                        run.rtp
                            .get(cursor)
                            .copied()
                            .unwrap_or(run.slots[cursor] as u32 * 1500),
                    ),
                );
                cursor += 1;
            }
            _ => break,
        }
    }
    let s = q.stats();
    (shown, s.skipped + s.overflow)
}

fn measure(kind: Kind, runs: &[Run]) -> Total {
    let mut t = Total::default();
    for run in runs {
        match kind {
            Kind::Switch(mode, lead, reserve) => {
                SHOWN.with(|s| s.borrow_mut().clear());
                let r = trial(
                    &run.input,
                    lead,
                    mode,
                    Duration::ZERO,
                    &run.costs,
                    Wait::Independent,
                    reserve,
                );
                let shown = SHOWN.with(|s| std::mem::take(&mut *s.borrow_mut()));
                score(&mut t, run, &shown, r.q.skipped + r.q.overflow, 60);
            }
            Kind::Credit(refresh, reserve) => {
                // Four phases, each counted as a quarter run.
                let before = (t.long, t.skip, t.uneven, t.lost, t.runs);
                for phase in 0..4 {
                    let step = Duration::from_nanos(phase * 1_000_000_000 / u64::from(refresh) / 4);
                    let (shown, skipped) = desktop_credit(run, refresh, reserve, step);
                    score(&mut t, run, &shown, skipped, refresh);
                }
                t.long = before.0 + (t.long - before.0) / 4.;
                t.skip = before.1 + (t.skip - before.1) / 4.;
                t.uneven = before.2 + (t.uneven - before.2) / 4.;
                t.lost = before.3 + (t.lost - before.3) / 4.;
                t.runs = before.4 + 1.;
            }
            Kind::Clock(refresh, mode) => {
                let (shown, skipped) = desktop_clock(run, mode);
                score(&mut t, run, &shown, skipped, refresh);
            }
        }
    }
    t
}

fn pictures_from(pairs: Vec<(Duration, Duration)>) -> Vec<Picture> {
    pairs
        .into_iter()
        .map(|(network_complete, decode_done)| Picture {
            timing: FrameTiming {
                network_complete,
                decode_done,
            },
            arrival: Arrival::Unknown,
            acquire: Duration::ZERO,
        })
        .collect()
}

fn recording(input: Vec<Picture>, costs: Vec<(Duration, Duration)>) -> Run {
    // Without recorded stream times, assume one interval per picture, or
    // with STUDY_INFER read gaps from arrival times.
    let infer = std::env::var_os("STUDY_INFER").is_some();
    let mut slot = 0;
    let slots = (0..input.len())
        .map(|i| {
            if i > 0 {
                let gap = (input[i].timing.network_complete - input[i - 1].timing.network_complete)
                    .as_micros();
                slot += if infer {
                    ((gap + 4000) / 16667).max(1) as u64
                } else {
                    1
                };
            }
            slot
        })
        .collect();
    Run {
        input,
        costs,
        slots,
        rtp: Vec::new(),
        stall: |_| false,
    }
}

fn pair(line: &str) -> (Duration, Duration) {
    let (a, b) = line.split_once(' ').unwrap();
    (us(a.parse().unwrap()), us(b.parse().unwrap()))
}

fn overlay(trace: &str) -> Vec<Run> {
    let mut lines = trace.lines();
    let mut runs = Vec::new();
    while let Some(header) = lines.next() {
        let h = header.split_whitespace().collect::<Vec<_>>();
        let mut at = us(5000);
        let input = (0..h[1].parse().unwrap())
            .map(|_| {
                let (interval, decode) = pair(lines.next().unwrap());
                at += interval;
                (at, at + decode)
            })
            .collect();
        let costs = (0..h[2].parse().unwrap())
            .map(|_| pair(lines.next().unwrap()))
            .collect();
        runs.push(recording(pictures_from(input), costs));
    }
    runs
}

fn plain(trace: &str) -> Run {
    let mut v = trace.split_whitespace().map(|s| s.parse::<u64>().unwrap());
    let n = v.next().unwrap();
    let input = (0..n)
        .map(|_| (us(v.next().unwrap()), us(v.next().unwrap())))
        .collect();
    recording(pictures_from(input), Vec::new())
}

fn synthetic(scene: Scene) -> Vec<Run> {
    SEEDS
        .map(|seed| {
            let seed = seed
                + std::env::var("STUDY_SEED")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
            let input = pictures(seed, scene);
            let slots = (0..input.len())
                .map(|i| match scene {
                    Scene::Clean60 | Scene::Jitter60 => i,
                    _ => i + 3 * ((i + 62) / 125),
                } as u64)
                .collect();
            let costs = input.iter().map(|p| (p.acquire, us(284))).collect();
            let stall: fn(usize) -> bool = match scene {
                Scene::Stalls => |i| (120..180).contains(&(i % 240)),
                Scene::Spotty => |i| i >= 120,
                _ => |_| false,
            };
            Run {
                input,
                costs,
                slots,
                rtp: Vec::new(),
                stall,
            }
        })
        .into()
}

/// Runs written by scripts/pacing-capture.py, paced by their stream times.
fn captured(text: &str) -> Vec<Run> {
    let mut v = text.split_whitespace().map(|s| s.parse::<u64>().unwrap());
    let mut runs = Vec::new();
    while let Some(n) = v.next() {
        let mut pairs = Vec::new();
        let mut slots = Vec::new();
        let mut stamps = Vec::new();
        let mut last = None;
        let mut ticks = 0u64;
        let mut first = None;
        for _ in 0..n {
            // Start each run at 5 ms, since the replay counts from zero.
            let (submitted, decoded) = (v.next().unwrap(), v.next().unwrap());
            let start = *first.get_or_insert(submitted - 5000);
            pairs.push((us(submitted - start), us(decoded - start)));
            let rtp = v.next().unwrap() as u32;
            stamps.push(rtp);
            v.next(); // frame number, read by the link warning's replay
            ticks += u64::from(rtp.wrapping_sub(last.replace(rtp).unwrap_or(rtp)));
            // Sources are 60 fps: 1500 ticks to a slot.
            slots.push((ticks + 750) / 1500);
        }
        runs.push(Run {
            input: pictures_from(pairs),
            costs: Vec::new(),
            slots,
            rtp: stamps,
            stall: |_| false,
        });
    }
    runs
}

fn inputs() -> Vec<(&'static str, Vec<Run>)> {
    if let Some(path) = std::env::var_os("STUDY_CAPTURE") {
        let text = std::fs::read_to_string(path).unwrap();
        return std::vec![("Capture", captured(&text))];
    }
    let mut real = overlay(include_str!("genshin.trace"));
    real.extend(overlay(include_str!("zzz.trace")));
    real.extend(
        [
            include_str!("balanced11.trace"),
            include_str!("balanced12.trace"),
            include_str!("balanced13.trace"),
        ]
        .map(plain),
    );
    let mut all = std::vec![
        ("Real11", real),
        // Console captures with stream times: a link offered too much at
        // 30 Mbps, and the same host without loss at 12.5 Mbps.
        ("Overrun30", captured(include_str!("overrun30.capture"))),
        ("Clean12", captured(include_str!("clean12.capture"))),
    ];
    for (name, scene) in [
        ("Clean60", Scene::Clean60),
        ("Jitter60", Scene::Jitter60),
        ("Test2", Scene::Test2),
        ("Stalls", Scene::Stalls),
        ("Spotty", Scene::Spotty),
    ] {
        all.push((name, synthetic(scene)));
    }
    for condition in Condition::ALL {
        let text: std::string::String = (1..=5).map(|seed| stream(condition, seed, 60)).collect();
        all.push((condition.name(), captured(&text)));
    }
    // The same healthy streams, with drawing made slow in different ways.
    for render in Render::ALL {
        let runs = (1..=5)
            .map(|seed| {
                let mut run = captured(&stream(Condition::Healthy, seed, 60)).remove(0);
                run.costs = render
                    .costs(seed, run.input.len())
                    .into_iter()
                    .map(|(wait, submit)| (us(wait), us(submit)))
                    .collect();
                run
            })
            .collect();
        all.push((render.name(), runs));
    }
    all
}

fn row(group: &str, name: &str, t: &Total) {
    let (d, d99) = pct(&t.delay);
    let (_, g99) = pct(&t.gap);
    let (s, s99) = pct(&t.screen);
    let n = t.runs;
    let mut split = String::new();
    if !t.stall_gap.is_empty() {
        let (a, b) = pct(&t.steady_delay);
        let (_, c) = pct(&t.steady_gap);
        let (x, y) = pct(&t.stall_delay);
        let (_, z) = pct(&t.stall_gap);
        split = format!("steady {a:.1}/{b:.1} gap {c:.1} stall {x:.1}/{y:.1} gap {z:.1}");
    }
    println!(
        "OVER|{group}|{name}|p99 {:.1}|over17 {:.0}|over50 {:.0}|over100 {:.0}",
        pct(&t.over).1,
        t.over.iter().filter(|&&v| v > 17.).count() as f64 / n,
        t.over.iter().filter(|&&v| v > 50.).count() as f64 / n,
        t.over.iter().filter(|&&v| v > 100.).count() as f64 / n,
    );
    println!(
        "ROW|{group}|{name}|{d:.1}/{d99:.1}|{g99:.1}|{:.1}|{:.1}|{s:.1}/{s99:.1}|{:.1}|{:.1}|{split}",
        t.long / n,
        t.skip / n,
        t.uneven / n,
        t.lost / n
    );
}

#[test]
#[ignore = "prints a comparison table"]
fn smooth_study_switch() {
    use Kind::Switch;
    let auto = Recovery::Current;
    for (group, runs) in inputs() {
        for (name, kind) in [
            ("Extreme", Switch(Mode::DecodeOverlap, 0, auto)),
            ("LowLatency", Switch(Mode::PacedOverlap, 2000, auto)),
            ("Balanced", Switch(Mode::BalancedOverlap, 5000, auto)),
            (
                "SmoothFixed",
                Switch(Mode::AdaptiveOverlap, 0, Recovery::Observe),
            ),
            ("SmoothAuto", Switch(Mode::AdaptiveOverlap, 0, auto)),
        ] {
            row(group, name, &measure(kind, &runs));
        }
    }
}

#[test]
#[ignore = "prints a comparison table"]
fn smooth_study_desktop() {
    use Kind::{Clock, Credit};
    for (group, runs) in inputs() {
        for refresh in [60, 144] {
            let group = format!("{group}@{refresh}");
            row(
                &group,
                "SmoothFixed",
                &measure(Credit(refresh, false), &runs),
            );
            row(&group, "SmoothAuto", &measure(Credit(refresh, true), &runs));
            if refresh == 144 {
                row(
                    &group,
                    "ClockBalanced",
                    &measure(Clock(refresh, Pacing::Balanced), &runs),
                );
                row(
                    &group,
                    "ClockSmooth",
                    &measure(Clock(refresh, Pacing::Adaptive), &runs),
                );
            }
        }
    }
}

/// The bounds for letting Smooth adjust its reserve on Switch.
#[test]
fn adjusting_smooth_is_quick_when_steady_and_no_worse_when_spotty() {
    let smooth = |reserve| Kind::Switch(Mode::AdaptiveOverlap, 0, reserve);
    let clean = synthetic(Scene::Clean60);
    let steady = measure(smooth(Recovery::Current), &clean);
    assert!(pct(&steady.delay).0 < 12., "{:?}", pct(&steady.delay));

    let spotty = synthetic(Scene::Spotty);
    let fixed = measure(smooth(Recovery::Observe), &spotty);
    let adjusting = measure(smooth(Recovery::Current), &spotty);
    assert!(
        adjusting.skip <= fixed.skip * 1.05,
        "{} {}",
        adjusting.skip,
        fixed.skip
    );
    assert!(pct(&adjusting.gap).1 <= pct(&fixed.gap).1 * 1.1);
    assert!(pct(&adjusting.delay).0 <= pct(&fixed.delay).0);
}
