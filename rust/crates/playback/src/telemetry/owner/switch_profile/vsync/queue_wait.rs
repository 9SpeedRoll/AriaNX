//! What the performance view's queue wait reads while each mode paces normally.
//! Replays drive the shipped owner and queue, then feed every selection to the
//! same smoothed statistic the view samples four times a second. Queue wait is
//! decode completion to selection, so it leaves out the wait for the screen.
//! Run with:
//! cargo test --release -p artemis-playback --features ffmpeg --lib
//! queue_wait_study -- --ignored --nocapture --test-threads=1
use super::*;
use artemis_video::stats::Pipeline;
use combos::Schedule;
use core::cell::RefCell;

#[derive(Default)]
struct Log {
    picks: Vec<(Duration, FrameTiming)>,
    skipped: u64,
    overflow: u64,
}

std::thread_local! {
    static LOG: RefCell<Log> = RefCell::default();
}

pub(super) fn selected(now: Duration, timing: FrameTiming) {
    LOG.with_borrow_mut(|log| log.picks.push((now, timing)));
}

pub(super) fn finished(stats: QueueStats) {
    LOG.with_borrow_mut(|log| (log.skipped, log.overflow) = (stats.skipped, stats.overflow));
}

/// Smoothed waits in stream frame periods at each 250 ms sample.
struct Readings {
    waits: Vec<f64>,
    skipped: u64,
    overflow: u64,
}

fn readings(input: &[Pic], fps: u32, mode: Pacing, flips: f64) -> Readings {
    let mut out = Readings {
        waits: Vec::new(),
        skipped: 0,
        overflow: 0,
    };
    let schedule = Schedule::Configured {
        platform: Platform::Switch,
        hz: 60,
        previous: false,
    };
    for phase in 0..8 {
        let period = 1e6 / flips;
        let screen = Screen {
            phase: f64::from(phase) * period / 8.,
            period,
        };
        LOG.take();
        schedule.run(input, &screen, mode, fps);
        let log = LOG.take();
        out.skipped += log.skipped;
        out.overflow += log.overflow;
        let mut stats = Pipeline::new(Duration::ZERO);
        let mut tick = us(2_000_000);
        for (now, timing) in log.picks {
            while tick < now {
                let wait = stats.snapshot().queue_wait.mean;
                out.waits.push(wait * f64::from(fps) / 1000.);
                tick += us(250_000);
            }
            stats.selected(now, timing);
        }
    }
    out
}

/// Half of a 60 FPS recording. No 30 FPS Wi-Fi recording exists.
fn halved(input: &[Pic]) -> Vec<Pic> {
    input.iter().copied().step_by(2).collect()
}

#[test]
#[ignore = "prints a comparison table"]
fn queue_wait_study() {
    let normal = capture(include_str!("../clean12.capture"));
    let stress = capture(include_str!("../overrun30.capture"));
    println!("scene|fps|flips|mode|wait in frame periods p50/p95/p99/max|share over 1/2/3/4/5|skips|full");
    for fps in [30, 60] {
        let mut scenes: Vec<(&str, f64, Vec<Vec<Pic>>)> = Vec::new();
        for (name, runs) in [("wifi12.5", &normal), ("stress30", &stress)] {
            let runs = runs.iter();
            scenes.push((
                name,
                59.94,
                if fps == 30 {
                    runs.map(|r| halved(r)).collect()
                } else {
                    runs.cloned().collect()
                },
            ));
        }
        for net in combos::NETS {
            let runs = [42, 74, 248].map(|seed| combos::made(f64::from(fps), net, seed));
            scenes.push((net, 59.94, runs.into()));
        }
        // Presentation too slow for the stream: a real backlog.
        for share in [0.95, 0.75, 0.5] {
            let runs = [42, 74, 248].map(|seed| combos::made(f64::from(fps), "mild", seed));
            scenes.push(("slow screen", f64::from(fps) * share, runs.into()));
        }
        for (name, flips, runs) in scenes {
            for mode in [
                Pacing::Extreme,
                Pacing::LowLatency,
                Pacing::Balanced,
                Pacing::Adaptive,
            ] {
                let mut waits = Vec::new();
                let (mut skipped, mut overflow) = (0, 0);
                for run in &runs {
                    let r = readings(run, fps, mode, flips);
                    waits.extend(r.waits);
                    skipped += r.skipped;
                    overflow += r.overflow;
                }
                waits.sort_by(f64::total_cmp);
                let at = |p: f64| waits[((waits.len() - 1) as f64 * p) as usize];
                let over = |limit: f64| {
                    100. * waits.iter().filter(|&&w| w >= limit).count() as f64 / waits.len() as f64
                };
                println!(
                    "{name}|{fps}|{flips}|{mode:?}|{:.2}/{:.2}/{:.2}/{:.2}|{:.1}/{:.1}/{:.1}/{:.1}/{:.1}|{skipped}|{overflow}",
                    at(0.5), at(0.95), at(0.99), at(1.),
                    over(1.), over(2.), over(3.), over(4.), over(5.),
                );
            }
        }
    }
}
