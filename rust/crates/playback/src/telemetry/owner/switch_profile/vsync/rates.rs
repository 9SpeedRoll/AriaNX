//! Compare selected picture IDs AND refresh slots. A normal 45/60 repeat
//! or a discarded 144/60 source picture is not a missed deadline.
use super::*;
use combos::Schedule;

const MODES: [Pacing; 4] = [
    Pacing::Extreme,
    Pacing::LowLatency,
    Pacing::Balanced,
    Pacing::Adaptive,
];

fn screens(hz: f64, phases: u32) -> impl Iterator<Item = Screen> {
    let period = 1e6 / hz;
    (0..phases).map(move |i| Screen {
        period,
        phase: period * f64::from(i) / f64::from(phases),
    })
}

// The game may slow down without renegotiating the stream. Some hosts
// sample on a 60 Hz grid instead of emitting evenly spaced timestamps.
fn segment(rate: u32, grid: bool, net: &str, seed: u32, seconds: u32) -> Vec<Pic> {
    if !grid {
        return combos::generated(f64::from(rate), net, seed, seconds);
    }
    combos::generated(60., net, seed, seconds)
        .into_iter()
        .enumerate()
        .filter(|(i, _)| i * rate as usize / 60 != (i + 1) * rate as usize / 60)
        .map(|(_, p)| p)
        .collect()
}

fn changing(rate: u32, grid: bool, net: &str, seed: u32) -> Vec<Pic> {
    let mut input: Vec<Pic> = Vec::new();
    for (i, fps) in [60, rate, 60].into_iter().enumerate() {
        let offset = i as u64 * 10_000_000;
        for mut p in segment(fps, grid && i == 1, net, seed + i as u32 * 97, 10) {
            p.received += offset;
            p.decoded += offset;
            p.rtp += i as u32 * 900_000;
            if let Some(prev) = input.last() {
                p.received = p.received.max(prev.received);
                p.decoded = p.decoded.max(prev.decoded + 2000);
            }
            input.push(p);
        }
    }
    input
}

#[test]
fn mixed_rates_keep_the_same_pictures_and_flips() {
    for (platform, pairs) in [
        (
            Platform::Switch,
            &[
                (24, 60),
                (30, 60),
                (40, 60),
                (45, 60),
                (48, 60),
                (50, 60),
                (55, 60),
                (59, 60),
                (72, 60),
                (90, 60),
                (120, 60),
                (144, 60),
            ][..],
        ),
        (
            Platform::Windows,
            &[
                (60, 60),
                (60, 75),
                (60, 90),
                (60, 120),
                (60, 144),
                (60, 165),
                (60, 240),
                (45, 144),
                (120, 144),
                (144, 144),
                (144, 60),
            ][..],
        ),
    ] {
        for &(fps, hz) in pairs {
            for net in ["clean", "mild", "burst", "stalls"] {
                let input = segment(fps, false, net, 42, 8);
                for screen in screens(f64::from(hz), 3) {
                    for mode in MODES {
                        let run = |previous| {
                            Schedule::Configured {
                                platform,
                                hz,
                                previous,
                            }
                            .run(&input, &screen, mode, fps)
                        };
                        let (old, new) = (run(true), run(false));
                        // 40 ms bursts can legitimately collapse several updates.
                        assert!(
                            new.len() > 8 * 15 && screen.at(new.last().unwrap().1) > 7_900_000,
                            "{platform:?} {fps}/{hz} {net} {mode:?} {} pictures",
                            new.len()
                        );
                        assert!(new.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
                        assert!(
                            old == new,
                            "{platform:?} {fps}/{hz} {net} {mode:?} phase {}",
                            screen.phase
                        );
                    }
                }
            }
        }
    }
}

// A 45 fps game in a 60 fps session can have uniform timestamps or
// three pictures in every four capture slots. Neither is full rate.
#[test]
fn slow_games_in_a_sixty_fps_session_keep_their_holds() {
    for (rate, grid) in [
        (24, false),
        (30, false),
        (40, false),
        (45, false),
        (48, false),
        (50, false),
        (55, false),
        (58, false),
        (24, true),
        (30, true),
        (40, true),
        (45, true),
        (48, true),
    ] {
        for net in ["mild", "burst", "stalls"] {
            let input = segment(rate, grid, net, 74, 8);
            for screen in screens(59.94, 3) {
                for mode in MODES {
                    let run = |previous| {
                        Schedule::Configured {
                            platform: Platform::Switch,
                            hz: 60,
                            previous,
                        }
                        .run(&input, &screen, mode, 60)
                    };
                    let mut expected = run(true);
                    // Only the stamped path can identify these fresh pairs.
                    // Keep each predecessor and move its successor into the
                    // following empty slot. All other IDs and flips must match.
                    let recovered: &[(usize, u64)] = match (mode, rate, grid, net) {
                        (Pacing::Adaptive, 58, false, "mild") => &[(158, 165), (244, 254)],
                        (Pacing::Adaptive, 58, false, "stalls") if screen.phase == 0. => {
                            &[(186, 194)]
                        }
                        _ => &[],
                    };
                    for &(id, k) in recovered {
                        let i = expected.partition_point(|&(n, _)| n < id);
                        assert_eq!(expected[i], (id + 1, k));
                        assert!(expected[i + 1].1 > k + 1);
                        expected[i].1 += 1;
                        expected.insert(i, (id, k));
                    }
                    assert_eq!(run(false), expected, "{rate} grid={grid} {net} {mode:?}");
                }
            }
        }
    }
}

#[test]
fn low_latency_keeps_mixed_cadence_on_switch() {
    // Slower games sampled on a 60 fps grid can have several consecutive
    // 60 fps stamps. Also exercise a faster display with a full-rate stream.
    for (rate, hz) in [(45, 60), (48, 60), (50, 60), (55, 60), (60, 144)] {
        for net in ["mild", "heavy", "burst", "stalls"] {
            let input = segment(rate, true, net, 74, 8);
            for screen in screens(if hz == 60 { 59.94 } else { 144. }, 3) {
                let run = |previous| {
                    Schedule::Configured {
                        platform: Platform::Switch,
                        hz,
                        previous,
                    }
                    .run(&input, &screen, Pacing::LowLatency, 60)
                };
                assert!(
                    run(true) == run(false),
                    "{rate} fps at {hz} Hz {net} phase {}",
                    screen.phase
                );
            }
        }
    }
}

#[derive(Default)]
struct Samples {
    delay: Vec<f64>,
    gap: Vec<f64>,
    long: usize,
    seconds: f64,
}

impl Samples {
    fn record(&mut self, screen: &Screen, input: &[Pic], pair: &[(usize, u64)], slots: u32) {
        let (id, k) = pair[1];
        let flip = screen.at(k);
        self.delay.push((flip - input[id].received) as f64 / 1000.);
        self.gap.push((flip - screen.at(pair[0].1)) as f64 / 1000.);
        self.long += usize::from(k - pair[0].1 > u64::from(slots));
    }

    fn stats(self) -> [f64; 5] {
        assert!(!self.delay.is_empty() && self.seconds > 0.);
        let d = Distribution::summarize(self.delay);
        let g = Distribution::summarize(self.gap);
        [
            d.mean,
            d.p99,
            g.mean,
            g.p99,
            self.long as f64 * 60. / self.seconds,
        ]
    }
}

// Score the first second after each change separately from settled play.
fn transitions(
    rate: u32,
    grid: bool,
    net: &str,
    previous: bool,
    seeds: &[u32],
) -> ([[f64; 5]; 4], usize) {
    let mut samples: [Samples; 4] = Default::default();
    let schedule = Schedule::Configured {
        platform: Platform::Switch,
        hz: 60,
        previous,
    };
    for &seed in seeds {
        let input = changing(rate, grid, net, seed);
        for screen in [59.94, 60., 60.05]
            .into_iter()
            .flat_map(|hz| screens(hz, 8))
        {
            let shown = schedule.run(&input, &screen, Pacing::Adaptive, 60);
            for (s, seconds) in samples.iter_mut().zip([1., 9., 1., 8.]) {
                s.seconds += seconds;
            }
            for pair in shown.windows(2) {
                let phase = match screen.at(pair[1].1) {
                    10_005_000..11_005_000 => 0,
                    11_005_000..20_005_000 => 1,
                    20_005_000..21_005_000 => 2,
                    21_005_000..29_005_000 => 3,
                    _ => continue,
                };
                let slots = if phase < 2 { 60u32.div_ceil(rate) } else { 1 };
                samples[phase].record(&screen, &input, pair, slots);
            }
        }
    }
    let long = samples.iter().map(|s| s.long).sum();
    (samples.map(Samples::stats), long)
}

#[test]
fn smooth_tracks_rate_changes_without_extending_the_full_rate_grace() {
    for (fps, grid, net) in [
        (24, false, "mild"),
        (30, false, "mild"),
        (45, false, "mild"),
        (45, true, "mild"),
        (50, true, "spiky"),
        (55, true, "spiky"),
    ] {
        let ([down, slow, up, _], _) = transitions(fps, grid, net, false, &SEEDS[..2]);
        let [mean, p99, _, gap99, long] = slow;
        // Allow the expected holds even on the 59.94 Hz panel.
        let limit = f64::from(60u32.div_ceil(fps)) * 16.69;
        assert!(gap99 <= limit && long < 3., "{fps} {grid} {slow:?}");
        // The first gap straddles the old cadence. Even at the change,
        // p99 must fit its normal slot count and the first second must
        // have fewer than three missed 60 Hz updates on average.
        let [_, _, _, return_gap, return_long] = up;
        assert!(
            return_gap <= limit && return_long < 180.,
            "{fps} {grid} {up:?}"
        );
        if fps == 30 {
            assert!(mean < 80. && p99 < 100., "{slow:?}");
        }
        let [_, down_p99, _, down_gap, _] = down;
        if fps == 45 {
            let budget = if grid { 51. } else { 34. };
            assert!(down_p99 < 95. && down_gap <= budget, "{down:?}");
        }
    }
}

#[test]
#[ignore = "prints paired mixed-rate latency and cadence, in ms and long gaps/min"]
fn switch_mixed_rate_report() {
    for grid in [false, true] {
        for rate in [24, 30, 40, 45, 48, 50, 55, 58] {
            for net in ["clean", "mild", "spiky", "rare50"] {
                let [old, new] = [true, false].map(|previous| {
                    let (windows, long) = transitions(rate, grid, net, previous, &SEEDS);
                    if !previous && grid && rate >= 50 && matches!(net, "clean" | "mild") {
                        // A quiet link must not pay for a recovery spare.
                        let [_, p99, _, _, _] = windows[1];
                        assert!(p99 < 25., "{rate} {net} {p99}");
                    }
                    if !previous && !grid && rate == 50 && net == "rare50" {
                        // A dropped worker batch used to restart the source
                        // estimator on every induced 50 ms delay.
                        let [_, p99, _, _, long_per_min] = windows[1];
                        assert!(p99 < 83. && long_per_min < 7., "{:?}", windows[1]);
                    }
                    for (i, row) in windows.into_iter().enumerate() {
                        println!("change {grid} {rate} {net} {previous} {i} {row:.2?}");
                    }
                    long
                });
                println!("long {grid} {rate} {net} {old} {new}");
                assert!(new <= old, "{grid} {rate} {net} {old} -> {new}");
            }
        }
    }
    for (platform, fps, hz) in [
        (Platform::Switch, 45, 60),
        (Platform::Switch, 144, 60),
        (Platform::Switch, 60, 144),
        (Platform::Windows, 60, 144),
    ] {
        for mode in MODES {
            for net in ["mild", "stalls"] {
                for previous in [true, false] {
                    let schedule = Schedule::Configured {
                        platform,
                        hz,
                        previous,
                    };
                    let mut samples: [Samples; 2] = Default::default();
                    for seed in SEEDS {
                        let input = segment(fps, false, net, seed, 16);
                        for screen in screens(f64::from(hz), 8) {
                            let shown = schedule.run(&input, &screen, mode, fps);
                            let stalls = net == "stalls";
                            samples[0].seconds += if stalls { 11. } else { 14. };
                            samples[1].seconds += 3.;
                            for pair in shown.windows(2) {
                                let flip = screen.at(pair[1].1);
                                if !(2_000_000..16_000_000).contains(&flip) {
                                    continue;
                                }
                                let recovery = stalls && flip % 4_000_000 < 1_000_000;
                                samples[usize::from(recovery)].record(
                                    &screen,
                                    &input,
                                    pair,
                                    hz.div_ceil(fps),
                                );
                            }
                        }
                    }
                    for (i, s) in samples
                        .into_iter()
                        .enumerate()
                        .filter(|(_, s)| !s.delay.is_empty())
                    {
                        println!(
                            "fixed {platform:?} {fps} {hz} {mode:?} {net} {previous} {i} {:.2?}",
                            s.stats()
                        );
                    }
                }
            }
        }
    }
}
