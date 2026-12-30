//! Optional Windows simulation. Use RamazanKara/nightjar at b1b805a4c5b227ba491f9f3f30caeb6909938c45
//! and RamazanKara/Rubylight at 767ecaf275fc0f086dcdc0880fb9216601de2a4e under dist/phase-wire/.
#![allow(dead_code)]
extern crate self as artemis_video;
extern crate self as rubylight_protocol;
pub mod pacing {
    pub enum Pacing {
        Extreme,
        LowLatency,
    }
}
#[path = "../rust/crates/client/src/phase.rs"]
mod phase;
#[path = "../dist/phase-wire/nightjar/protocol/core/src/phase_lock.rs"]
mod phase_lock;
#[path = "../dist/phase-wire/rubylight/rust/core/media-policy/src/phase_sync.rs"]
mod phase_sync;
use phase::{Feedback, Message, Sample};
use phase_lock::Report;
use phase_sync::PhaseSync;
use std::time::{Duration, Instant};

const P: i64 = 16_666_667;

fn stats(mut v: Vec<i64>) -> String {
    v.sort_unstable();
    let quantile = |p: f64| {
        let index = (v.len() - 1) as f64 * p;
        let lo = v[index.floor() as usize] as f64;
        let hi = v[index.ceil() as usize] as f64;
        (lo + (hi - lo) * index.fract()) / 1e6
    };
    format!(
        "{:.3}/{:.3}/{:.3}",
        quantile(0.5),
        v.iter().sum::<i64>() as f64 / v.len() as f64 / 1e6,
        quantile(0.99)
    )
}

#[derive(Default)]
struct Trial {
    // Picture ID, selection time and age. Matching averages can hide a skip.
    frames: Vec<(usize, i64, i64)>,
    reports: usize,
    releases: usize,
    accepted: usize,
    aside: usize,
    applied: usize,
    changed: usize,
}

// One opportunity per 60 Hz refresh. Replay measured arrival variation,
// letting only future picture times change in response to host feedback.
fn run(input: &[(i64, i64)], enable: bool, fps: u32, stall: bool, grid: bool) -> Trial {
    let mut host = PhaseSync::default();
    let mut observer = Feedback::new();
    let start = Instant::now();
    let period = Duration::from_nanos(P as u64);
    let source = Some(Duration::from_secs_f64(1. / fps as f64));
    let mut pending: Option<(usize, [u8; 16])> = None;
    let mut shift = 0_i64;
    let mut ready = Vec::new();
    let mut trial = Trial::default();
    let mut previous_done = 0;
    for i in 0..input.len() {
        let now = start + period * i as u32;
        if pending.is_some_and(|(due, _)| i >= due) {
            let (_, bytes) = pending.take().unwrap();
            trial.accepted += usize::from(host.on_payload(now, &bytes).is_some());
        }
        if grid {
            host.set_grid_source(source, source, period);
        } else {
            host.set_source(source, source, period);
        }
        let interval = host.interval(now, period);
        trial.aside += usize::from(host.standing_aside());
        if let Some(interval) = interval {
            trial.applied += 1;
            trial.changed += usize::from(interval != period);
            shift += interval.as_nanos() as i64 - P;
        }
        // Simulate an 80 ms freeze once every four seconds. Frames held
        // behind the freeze are released in order, without decoder reordering.
        let (slack, decode) = input[i];
        let slot = (i as i64 + 10) * P;
        let delay = if stall && i % 240 < 5 && i >= 240 {
            (80_000_000 - (i % 240) as i64 * P).max(0)
        } else {
            0
        };
        let done = (slot - slack + shift + delay).max(previous_done + 1);
        previous_done = done;
        ready.push((i, done, decode));
        // Leave two generated pictures in flight so earlier host captures
        // can also make this refresh.
        if i < 2 {
            continue;
        }
        let tick = slot - 2 * P;
        let count = ready.partition_point(|&(_, d, _)| d <= tick);
        if count == 0 {
            continue;
        }
        let (id, done, decode) = ready[count - 1];
        ready.drain(..count);
        trial.frames.push((id, tick, tick - done + decode));
        if !enable {
            continue;
        }
        let sample = Sample {
            decoded_ns: done,
            selected_ns: tick,
            rtp: (id as u32).wrapping_mul(1500),
            acquire_us: ((tick - done - 600_000).max(0) / 1000) as u64,
        };
        if let Some(message) = observer.observe(sample) {
            let bytes = match message {
                Message::Report {
                    samples,
                    lead_ns,
                    spread_ns,
                } => {
                    trial.reports += 1;
                    Report {
                        frames: samples,
                        period_ns: P as u32,
                        lead_ns,
                        spread_ns,
                    }
                    .encode()
                }
                Message::Release => {
                    trial.releases += 1;
                    Report::RELEASE.encode()
                }
            };
            // Next 100 ms control wake, with at least one frame of transit.
            pending = Some((i + 6 - i % 6, bytes));
        }
    }
    trial
}

impl Trial {
    fn print(&self, case: &str) {
        let gap: Vec<_> = self.frames.windows(2).map(|w| w[1].1 - w[0].1).collect();
        let skips: usize = self.frames.windows(2).map(|w| w[1].0 - w[0].0 - 1).sum();
        let hitches = gap.iter().filter(|&&g| g > 25_000_000).count();
        let max_gap = *gap.iter().max().unwrap() as f64 / 1e6;
        println!(
            "{case} {} {} {hitches} {} {} {} {} {} {} {max_gap:.3} {skips}",
            stats(self.frames.iter().map(|f| f.2).collect()),
            stats(gap),
            self.reports,
            self.releases,
            self.accepted,
            self.aside,
            self.applied,
            self.changed,
        );
    }
}

// Both the stream and the display stay at 60. Only the host source rate
// changes for the positive control. No private traces or real-time sleeps.
fn check_60() {
    assert!(Feedback::eligible(pacing::Pacing::Extreme, 60));
    for grid in [false, true] {
        println!(
            "Host pacing — {}",
            if grid { "fixed grid" } else { "arrival" }
        );
        let input = [(11_500_000, 3_400_000); 1800];
        for stall in [false, true] {
            let off = run(&input, false, 60, stall, grid);
            let on = run(&input, true, 60, stall, grid);
            let case = if stall { "stalls" } else { "steady" };
            off.print(&format!("60 {case} off"));
            on.print(&format!("60 {case} on"));
            assert_eq!(off.reports, 0);
            assert_eq!(on.reports, if stall { 14 } else { 54 });
            assert_eq!(on.accepted, on.reports);
            assert!(on.aside > 0, "host never stood aside");
            assert_eq!(on.releases, if stall { 7 } else { 0 });
            assert_eq!(on.applied, 0, "host steered a matched source");
            assert!(
                off.frames == on.frames,
                "60 to 60 changed a picture or timestamp"
            );
        }
        let fast = run(&input, true, 144, false, grid);
        fast.print("144 steady on");
        assert!(
            fast.accepted > 0 && fast.changed > 0,
            "positive control failed"
        );
        assert_eq!(fast.aside, 0);
        let aligned = run(&[(5_500_000, 3_400_000); 1800], true, 60, false, grid);
        aligned.print("60 aligned on");
        assert_eq!(aligned.reports, 0, "well-aligned client should stay quiet");
    }
    println!("PASS: 60 to 60 reported without steering. 144 to 60 adjusted capture.");
}

fn main() {
    assert_eq!(phase_sync::REPORT_MESSAGE_TYPE, 0x5530);
    println!("age and gap in ms (median/mean/p99), aside/applied/changed in host ticks");
    println!(
        "source_fps case feedback age_ms gap_ms hitches reports releases accepted aside applied changed max_gap_ms skips"
    );
    if std::env::args().nth(1).as_deref() == Some("--check-60") {
        return check_60();
    }
    let input: Vec<_> = std::io::stdin()
        .lines()
        .map(|l| {
            let s = l.unwrap();
            let (a, b) = s.trim().split_once(' ').unwrap();
            (a.parse::<i64>().unwrap(), b.parse::<i64>().unwrap())
        })
        .collect();
    assert!(input.len() >= 300);
    for (fps, stall) in [
        (120, false),
        (144, false),
        (60, false),
        (60, true),
        (120, true),
        (144, true),
    ] {
        for enabled in [false, true] {
            let case = if stall { "stalls" } else { "steady" };
            let feedback = if enabled { "on" } else { "off" };
            run(&input, enabled, fps, stall, false).print(&format!("{fps} {case} {feedback}"));
        }
    }
}
