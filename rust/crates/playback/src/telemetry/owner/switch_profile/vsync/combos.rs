//! Every Frame buffering switch combination against stream rates and network
//! shapes, on the vsync study's Switch timer and 60 Hz FIFO model. Run with:
//! cargo test --release -p artemis-playback --features ffmpeg --lib
//! frame_buffering_matrix -- --ignored --nocapture
use super::*;
use artemis_video::pacing::FrameTuning;
use std::{format, println};

/// Bits: jitter, spike, gradual, preallocate.
fn tuning(bits: u8) -> FrameTuning {
    FrameTuning {
        jitter_buffer: bits & 1 != 0,
        spike_buffer: bits & 2 != 0,
        gradual_release: bits & 4 != 0,
        preallocate_frames: bits & 8 != 0,
    }
}

fn play(input: &[Pic], screen: &Screen, pacing: Pacing, fps: u32, bits: u8) -> Shown {
    replay(input, screen, pacing, fps, bits, true)
}

pub(super) fn replay(
    input: &[Pic],
    screen: &Screen,
    pacing: Pacing,
    fps: u32,
    bits: u8,
    stamped: bool,
) -> Shown {
    replay_with_limit(input, screen, pacing, fps, bits, stamped, usize::MAX)
}

pub(super) fn replay_with_limit(
    input: &[Pic],
    screen: &Screen,
    pacing: Pacing,
    fps: u32,
    bits: u8,
    stamped: bool,
    limit: usize,
) -> Shown {
    run_schedule(
        input,
        screen,
        pacing,
        fps,
        bits,
        limit,
        &Schedule::Timer { stamped },
    )
}

pub(super) enum Schedule {
    // Historical tuning experiments deliberately bypass the playout clock.
    Timer {
        stamped: bool,
    },
    Configured {
        platform: Platform,
        hz: u32,
        previous: bool,
    },
}

impl Schedule {
    pub(super) fn run(&self, input: &[Pic], screen: &Screen, pacing: Pacing, fps: u32) -> Shown {
        let limit = pacing.policy().handoff_limit(crate::player::worker::SLOTS);
        run_schedule(input, screen, pacing, fps, 0, limit, self)
    }
}

fn run_schedule(
    input: &[Pic],
    screen: &Screen,
    pacing: Pacing,
    fps: u32,
    bits: u8,
    limit: usize,
    schedule: &Schedule,
) -> Shown {
    let (_tx, rx) = crate::switch_channel(3).unwrap();
    let mut owner = Owner::new(&rx);
    owner.pacing = pacing;
    let credit = pacing.policy().uses_credit();
    let t = tuning(bits);
    owner.tuning = t;
    owner.adaptive_reserve = true;
    let (platform, mut q, stamped) = match *schedule {
        Schedule::Timer { stamped } => (
            Platform::Switch,
            FrameQueue::new(3, fps, pacing)
                .with_tuning(t)
                .with_adaptive_reserve(true)
                .with_steady_low_latency(true)
                .with_empty_reserve(true),
            stamped,
        ),
        Schedule::Configured {
            platform,
            hz,
            previous,
        } => {
            owner.period = Duration::from_secs_f64(1. / f64::from(hz));
            owner.interactive = platform != Platform::Switch;
            // Populate desktop wake eligibility. The replay queue below
            // holds picture indices in place of decoder surfaces.
            let mut config = Config::new(artemis_decoder::Format::Hevc, 1280, 720);
            config.fps = fps;
            config.queue_depth = 3;
            owner.begin(1, config);
            let q = if previous {
                // 42a1e980 used RTP only for stream-clock playout.
                FrameQueue::new(3, fps, pacing)
                    .with_tuning(t)
                    .with_adaptive_reserve(true)
                    .with_empty_reserve(platform == Platform::Switch)
                    .with_playout(owner.uses_playout(platform, fps))
            } else {
                owner.frame_queue(platform, 3, fps)
            };
            let stamped = !previous || q.has_playout();
            (platform, q, stamped)
        }
    };
    let (mut cursor, mut free) = (0, 0u64);
    let mut shown = Shown::new();
    let end = input.last().unwrap().decoded + 1_000_000;
    let mut now = Duration::ZERO;
    while cursor < input.len() || q.newest().is_some() {
        let next = input.get(cursor).map(|p| us(p.decoded));
        let wake = if q.has_playout() {
            q.playout_due().or(next).unwrap()
        } else {
            timer_wake(&owner, &q, next)
        };
        now = wake.max(us(free)).max(now + us(u64::from(wake <= now)));
        if now > us(end) {
            break;
        }
        // Worker::ready retires the oldest outstanding batch on overflow.
        // The trace has no batch boundaries. Model one picture per batch
        // and a single drain per wake as a sensitivity test.
        let mut end = cursor;
        while end < input.len() && us(input[end].decoded) <= now {
            end += 1;
        }
        cursor = cursor.max(end.saturating_sub(limit));
        while cursor < end {
            let p = input[cursor];
            if t.tracks_arrivals() {
                q.observe_transport(Some((cursor as i32, p.rtp, p.received)));
            }
            let timing = FrameTiming {
                network_complete: us(p.received),
                decode_done: us(p.decoded),
            };
            q.push_stamped(
                cursor,
                us(p.decoded),
                Some(timing),
                Arrival::Unknown,
                stamped.then_some(p.rtp),
            );
            cursor += 1;
        }
        let regular = !owner.empty_slot;
        let due = if q.has_playout() {
            q.playout_due().is_some_and(|deadline| deadline <= now)
        } else if credit && matches!(schedule, Schedule::Configured { previous: true, .. }) {
            owner.due(now)
        } else if platform == Platform::Switch {
            timer_due(&mut owner, &q, now)
        } else {
            owner.draw_due(now, platform, q.newest().is_some())
        };
        if !due {
            continue;
        }
        let Some((id, t)) = q.draw(now, None) else {
            continue;
        };
        queue_wait::selected(now, t);
        if !credit && !q.has_playout() {
            let age = (regular && fps == 60).then_some(now - t.decode_done);
            let bounded = pacing.policy().bounded(fps, owner.period, q.target_depth());
            owner.finish_selection(now, age, bounded);
        }
        let k = screen.after(now.as_micros() as u64 + RENDER + LATCH);
        let k = shown.last().map_or(k, |&(_, last)| k.max(last + 1));
        shown.push((id, k));
        free = screen.at(k);
    }
    queue_wait::finished(q.stats());
    shown
}

pub(super) const NETS: [&str; 9] = [
    "clean", "mild", "moderate", "heavy", "spiky", "rare50", "stalls", "burst", "drift",
];

/// `content` is how often the game makes a picture. Stream times follow it.
pub(super) fn made(content: f64, net: &str, seed: u32) -> Vec<Pic> {
    generated(content, net, seed, 30)
}

pub(super) fn generated(content: f64, net: &str, mut seed: u32, seconds: u32) -> Vec<Pic> {
    let mut random = |limit: u64| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (u64::from(seed) * limit) >> 32
    };
    let (mut complete, mut decoded) = (0u64, 0u64);
    (0..(content * f64::from(seconds)) as u64)
        .map(|i| {
            let sent = 5000 + (i as f64 * 1e6 / content) as u64;
            let net = match net.strip_prefix("mixed-") {
                Some(_) if sent / 10_000_000 % 2 == 0 => "mild",
                Some(second) => second,
                None => net,
            };
            let mut arrive = sent
                + match net {
                    "clean" => random(500),
                    "mild" => random(3000),
                    "moderate" => random(9000),
                    "heavy" => random(22000),
                    "spiky" => {
                        random(2500)
                            + match random(100) {
                                0..=5 => 18000,
                                6..=19 => 6500,
                                _ => 0,
                            }
                    }
                    "rare50" => random(1500) + if i % 97 == 41 { 50_000 } else { 0 },
                    "stalls" => random(2500),
                    // Held by the radio and released every 40 ms.
                    "burst" => (40_000 - sent % 40_000) % 40_000 + random(1000),
                    // Delay swings 0 to 30 ms over 6 s.
                    "drift" => {
                        let x = (sent % 6_000_000) as f64 / 3e6;
                        ((1. - (x - 1.).abs()) * 30_000.) as u64 + random(1500)
                    }
                    _ => unreachable!(),
                };
            if net == "stalls" && arrive % 4_000_000 < 80_000 && arrive > 1_000_000 {
                arrive = arrive / 4_000_000 * 4_000_000 + 80_000;
            }
            complete = complete.max(arrive);
            decoded = complete.max(decoded) + 1986 + random(1121);
            Pic {
                received: complete,
                decoded,
                rtp: ((sent * 9 + 50) / 100) as u32,
            }
        })
        .collect()
}

/// Delay mean/p99, interval p99, long gaps and drops a minute, stall delay p99.
fn measure(
    sources: &[Vec<Pic>],
    pacing: Pacing,
    fps: u32,
    content: f64,
    bits: u8,
) -> ([f64; 6], Vec<Shown>) {
    let mut s = Sums::default();
    let mut all = Vec::new();
    let stalls = sources.len() > 0 && content < 0.;
    for input in sources {
        for hz in [59.94, 60.05] {
            for phase in 0..8 {
                let period = 1e6 / hz;
                let screen = Screen {
                    phase: phase as f64 * period / 8.,
                    period,
                };
                let shown = play(input, &screen, pacing, fps, bits);
                score(&mut s, input, &screen, &shown, stalls);
                all.push(shown);
            }
        }
    }
    // Longer than the source cadence ever needs on a 60 Hz panel.
    let long = ((60. / content.abs().min(60.)).ceil() + 0.5) * 1000. / 60.;
    let longs = s.gap.iter().filter(|&&g| g > long).count() as f64;
    let minutes = s.seconds / 60.;
    let dropped = s.dropped as f64 / minutes;
    let d = Distribution::summarize(s.delay);
    let g = Distribution::summarize(s.gap);
    let stall = if s.stall_delay.is_empty() {
        0.
    } else {
        Distribution::summarize(s.stall_delay).p99 as f64
    };
    (
        [
            d.mean as f64,
            d.p99 as f64,
            g.p99 as f64,
            longs / minutes,
            dropped,
            stall,
        ],
        all,
    )
}

fn table(label: &str, net: &str, sources: &[Vec<Pic>], fps: u32, content: f64) {
    // A negative rate asks score() to report stall windows on their own.
    let signed = if net == "stalls" { -content } else { content };
    let row = |name: &str, m: [f64; 6], same: bool| {
        println!(
            "ROW,{label},{net},{fps},{content},{name},{:.2},{:.2},{:.2},{:.1},{:.1},{:.2},{}",
            m[0],
            m[1],
            m[2],
            m[3],
            m[4],
            m[5],
            u8::from(same)
        );
    };
    let (m, off) = measure(sources, Pacing::Adaptive, fps, signed, 0);
    row("off", m, true);
    for bits in 1..8u8 {
        let name = ["off", "J", "S", "JS", "G", "JG", "SG", "JSG"][bits as usize];
        let (m, shown) = measure(sources, Pacing::Adaptive, fps, signed, bits);
        row(name, m, shown == off);
        // Preallocation must never change a choice of picture.
        let (_, with) = measure(sources, Pacing::Adaptive, fps, signed, bits | 8);
        assert_eq!(shown, with, "preallocate {label} {net} {fps} {name}");
    }
    let (_, with) = measure(sources, Pacing::Adaptive, fps, signed, 8);
    assert_eq!(off, with, "preallocate {label} {net} {fps}");
    for pacing in [Pacing::LowLatency, Pacing::Balanced, Pacing::Extreme] {
        let (m, plain) = measure(sources, pacing, fps, signed, 0);
        row(&format!("{pacing:?}"), m, false);
        let (_, all) = measure(sources, pacing, fps, signed, 15);
        assert_eq!(
            plain, all,
            "switches changed {pacing:?} {label} {net} {fps}"
        );
    }
}

#[test]
#[ignore = "prints a comparison table"]
fn frame_buffering_matrix() {
    for net in NETS {
        let sources = |content: f64| -> Vec<Vec<Pic>> {
            SEEDS
                .into_iter()
                .take(3)
                .map(|seed| made(content, net, seed))
                .collect()
        };
        // The stream runs at the rate.
        for fps in [24, 30, 40, 45, 50, 55, 60, 90, 120, 144] {
            table("stream", net, &sources(f64::from(fps)), fps, f64::from(fps));
        }
        // A 60 fps stream of a game running slower.
        for content in [24., 30., 40., 45., 50., 55.] {
            table("content", net, &sources(content), 60, content);
        }
    }
    for (name, text) in [
        ("clean12", include_str!("../clean12.capture")),
        ("overrun30", include_str!("../overrun30.capture")),
    ] {
        table("capture", name, &capture(text), 60, 60.);
    }
}

/// The stream-time clock on the Switch panel model.
pub(super) fn clocked(input: &[Pic], screen: &Screen, fps: u32, pacing: Pacing) -> Shown {
    let queue = FrameQueue::new(3, fps, pacing);
    let mut q = if pacing == Pacing::LowLatency {
        queue.with_legacy_low_latency_clock()
    } else {
        queue.with_playout(true)
    };
    let (mut cursor, mut free, mut now) = (0, 0u64, Duration::ZERO);
    let mut shown = Shown::new();
    while cursor < input.len() || q.newest().is_some() {
        let ready = input.get(cursor).map(|p| us(p.decoded));
        let due = q.playout_due().map(|d| d.max(us(free)).max(now));
        match (ready, due) {
            (Some(r), d) if d.is_none_or(|d| r <= d) => {
                let p = input[cursor];
                now = now.max(r);
                let timing = FrameTiming {
                    network_complete: us(p.received),
                    decode_done: r,
                };
                q.push_stamped(cursor, r, Some(timing), Default::default(), Some(p.rtp));
                cursor += 1;
            }
            (_, Some(d)) => {
                now = d;
                if let Some((id, _)) = q.draw(now, None) {
                    let k = screen.after(now.as_micros() as u64 + RENDER + LATCH);
                    let k = shown.last().map_or(k, |&(_, last)| k.max(last + 1));
                    shown.push((id, k));
                    free = screen.at(k);
                }
            }
            _ => break,
        }
    }
    shown
}

#[test]
#[ignore = "prints a comparison table"]
fn thirty_on_sixty() {
    let names = [
        "LowLatency",
        "Balanced",
        "Smooth",
        "Clock",
        "Rhythm",
        "RhythmReturns",
    ];
    let mut total = [[0f64; 4]; 6];
    for net in NETS {
        let sources: Vec<_> = SEEDS
            .into_iter()
            .take(3)
            .map(|s| made(30., net, s))
            .collect();
        for (n, name) in names.iter().enumerate() {
            let mut s = Sums::default();
            for input in &sources {
                for hz in [59.94, 60.05] {
                    for phase in 0..8 {
                        let period = 1e6 / hz;
                        let screen = Screen {
                            phase: phase as f64 * period / 8.,
                            period,
                        };
                        let shown = match n {
                            0 => play(input, &screen, Pacing::LowLatency, 30, 0),
                            1 => play(input, &screen, Pacing::Balanced, 30, 0),
                            2 => play(input, &screen, Pacing::Adaptive, 30, 0),
                            3 => clocked(input, &screen, 30, Pacing::Balanced),
                            4 => planned(input, &screen, Policy::Rhythm),
                            _ => planned(input, &screen, Policy::RhythmReturns),
                        };
                        score(&mut s, input, &screen, &shown, net == "stalls");
                    }
                }
            }
            let minutes = s.seconds / 60.;
            let long = s.gap.iter().filter(|&&g| g > 41.7).count() as f64 / minutes;
            let uneven = s.uneven as f64 / minutes;
            let d = Distribution::summarize(s.delay);
            let m = [d.mean as f64, d.p99 as f64, long, uneven];
            println!(
                "NET,{net},{name},{:.1},{:.1},{:.1},{:.1}",
                m[0], m[1], m[2], m[3]
            );
            for i in 0..4 {
                total[n][i] += m[i] / NETS.len() as f64;
            }
        }
    }
    for (name, m) in names.iter().zip(total) {
        println!("ALL,{name},{:.1},{:.1},{:.1},{:.1}", m[0], m[1], m[2], m[3]);
    }
}

/// Each frame rate below the panel's, with and without the clock.
#[test]
#[ignore = "prints a comparison table"]
fn clock_by_rate() {
    for fps in [24u32, 30, 40, 45, 50] {
        for pacing in [Pacing::LowLatency, Pacing::Balanced] {
            for clock in [false, true] {
                let mut total = [0f64; 4];
                for net in NETS {
                    let mut s = Sums::default();
                    for seed in SEEDS.into_iter().take(3) {
                        let input = &made(f64::from(fps), net, seed);
                        for hz in [59.94, 60.05] {
                            for phase in 0..8 {
                                let period = 1e6 / hz;
                                let screen = Screen {
                                    phase: phase as f64 * period / 8.,
                                    period,
                                };
                                let shown = if clock {
                                    clocked(input, &screen, fps, pacing)
                                } else {
                                    play(input, &screen, pacing, fps, 0)
                                };
                                score(&mut s, input, &screen, &shown, net == "stalls");
                            }
                        }
                    }
                    let minutes = s.seconds / 60.;
                    let limit = ((60. / f64::from(fps)).ceil() + 0.5) * 1000. / 60.;
                    let long = s.gap.iter().filter(|&&g| g > limit).count() as f64 / minutes;
                    let dropped = s.dropped as f64 / minutes;
                    let d = Distribution::summarize(s.delay);
                    let m = [d.mean as f64, d.p99 as f64, long, dropped];
                    for i in 0..4 {
                        total[i] += m[i] / NETS.len() as f64;
                    }
                }
                println!(
                    "RATE,{fps},{pacing:?},{clock},{:.1},{:.1},{:.1},{:.1}",
                    total[0], total[1], total[2], total[3]
                );
            }
        }
    }
}

/// A 60 fps stream of a game that has dropped, with the clock forced on.
#[test]
#[ignore = "prints a comparison table"]
fn clock_during_drops() {
    for content in [30u32, 40, 45, 50, 55, 60] {
        for pacing in [Pacing::LowLatency, Pacing::Balanced] {
            for clock in [false, true] {
                let mut total = [0f64; 4];
                for net in NETS {
                    let mut s = Sums::default();
                    for seed in SEEDS.into_iter().take(3) {
                        let input = &made(f64::from(content), net, seed);
                        for hz in [59.94, 60.05] {
                            for phase in 0..8 {
                                let period = 1e6 / hz;
                                let screen = Screen {
                                    phase: phase as f64 * period / 8.,
                                    period,
                                };
                                let shown = if clock {
                                    clocked(input, &screen, 60, pacing)
                                } else {
                                    play(input, &screen, pacing, 60, 0)
                                };
                                score(&mut s, input, &screen, &shown, net == "stalls");
                            }
                        }
                    }
                    let minutes = s.seconds / 60.;
                    let limit = ((60. / f64::from(content)).ceil() + 0.5) * 1000. / 60.;
                    let long = s.gap.iter().filter(|&&g| g > limit).count() as f64 / minutes;
                    let dropped = s.dropped as f64 / minutes;
                    let d = Distribution::summarize(s.delay);
                    let m = [d.mean as f64, d.p99 as f64, long, dropped];
                    for i in 0..4 {
                        total[i] += m[i] / NETS.len() as f64;
                    }
                }
                println!(
                    "DROP,{content},{pacing:?},{clock},{:.1},{:.1},{:.1},{:.1}",
                    total[0], total[1], total[2], total[3]
                );
            }
        }
    }
}
