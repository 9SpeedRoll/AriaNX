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
    let index = (v.len() - 1) as f64 * 0.99;
    let lo = v[index.floor() as usize] as f64;
    let hi = v[index.ceil() as usize] as f64;
    format!(
        "{:.3}/{:.3}",
        v.iter().sum::<i64>() as f64 / v.len() as f64 / 1e6,
        (lo + (hi - lo) * index.fract()) / 1e6
    )
}

// One opportunity per 60 Hz refresh. Replay measured arrival variation,
// letting only future picture times change in response to host feedback.
fn run(input: &[(i64, i64)], enable: bool, fps: u32, stall: bool) {
    let mut host = PhaseSync::default();
    let mut observer = Feedback::new();
    let start = Instant::now();
    let period = Duration::from_nanos(P as u64);
    let source = Some(Duration::from_secs_f64(1. / fps as f64));
    let mut pending: Option<(usize, [u8; 16])> = None;
    let mut shift = 0_i64;
    let mut ready = Vec::new();
    let mut age = Vec::new();
    let mut gap = Vec::new();
    let mut last = None;
    let mut previous_done = 0;
    let mut reports = 0;
    let mut releases = 0;
    for i in 0..input.len() {
        let now = start + period * i as u32;
        if pending.is_some_and(|(due, _)| i >= due) {
            let (_, bytes) = pending.take().unwrap();
            host.on_payload(now, &bytes);
        }
        host.set_source(source, source, period);
        shift += host.interval(now, period).unwrap_or(period).as_nanos() as i64 - P;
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
        age.push(tick - done + decode);
        if let Some(prev) = last.replace(tick) {
            gap.push(tick - prev);
        }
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
                    reports += 1;
                    Report {
                        frames: samples,
                        period_ns: P as u32,
                        lead_ns,
                        spread_ns,
                    }
                    .encode()
                }
                Message::Release => {
                    releases += 1;
                    Report::RELEASE.encode()
                }
            };
            // Next 100 ms control wake, with at least one frame of transit.
            pending = Some((i + 6 - i % 6, bytes));
        }
    }
    let hitches = gap.iter().filter(|&&g| g > 25_000_000).count();
    println!(
        "{fps} {stall} {enable} {} {} {hitches} {reports} {releases}",
        stats(age),
        stats(gap)
    );
}

fn main() {
    assert_eq!(phase_sync::REPORT_MESSAGE_TYPE, 0x5530);
    let input: Vec<_> = std::io::stdin()
        .lines()
        .map(|l| {
            let s = l.unwrap();
            let (a, b) = s.trim().split_once(' ').unwrap();
            (a.parse::<i64>().unwrap(), b.parse::<i64>().unwrap())
        })
        .collect();
    assert!(input.len() >= 300);
    println!("source_fps stalls feedback age_ms gap_ms hitches reports releases");
    for (fps, stall) in [
        (120, false),
        (144, false),
        (60, false),
        (120, true),
        (144, true),
    ] {
        for enabled in [false, true] {
            run(&input, enabled, fps, stall);
        }
    }
}
