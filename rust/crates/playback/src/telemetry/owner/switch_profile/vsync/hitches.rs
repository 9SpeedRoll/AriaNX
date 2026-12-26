//! Paired Switch replays. For Smooth, omitting the stamp passed to push_stamped
//! gives the old credit calculation, with the same arrival and display times.
use super::*;
use crate::telemetry::scenarios::{stream, Condition};

mod latency;
mod pipeline;

#[test]
fn switch_smooth_preserves_slower_games_in_a_sixty_fps_stream() {
    let screen = Screen {
        period: 1e6 / 60.,
        phase: 1000.,
    };
    for fps in [24, 30, 40, 45, 50, 55, 58] {
        for net in ["clean", "rare50", "burst", "stalls"] {
            let input = combos::made(f64::from(fps), net, SEEDS[0]);
            let run = |stamped| combos::replay(&input, &screen, Pacing::Adaptive, 60, 0, stamped);
            assert_eq!(run(false), run(true), "{fps} fps {net}");
        }
    }
}

#[test]
fn irregular_slower_sources_keep_their_holds() {
    for pattern in [&[1u32, 2][..], &[1, 1, 2, 1, 2, 2, 1, 1, 3]] {
        let mut ticks = 0u32;
        let mut input = combos::made(60., "clean", SEEDS[0]);
        for (i, p) in input.iter_mut().enumerate() {
            ticks += pattern[i % pattern.len()] * 1500;
            p.rtp = ticks;
            p.received = 5000 + u64::from(ticks) * 100 / 9;
            p.decoded = p.received + 2500;
        }
        for hz in RATES {
            let screen = Screen {
                period: 1e6 / hz,
                phase: 1000.,
            };
            let run = |stamped| combos::replay(&input, &screen, Pacing::Adaptive, 60, 0, stamped);
            assert_eq!(run(false), run(true), "{pattern:?} at {hz}");
        }
    }
}

#[derive(Default)]
struct Sample {
    delay: Vec<f64>,
    gap: Vec<f64>,
    visible_age: Vec<f64>,
    slots: usize,
    seconds: f64,
    skipped: usize,
}

impl Sample {
    fn print(self, name: &str, variant: &str, part: &str, fps: u32) {
        if self.delay.is_empty() {
            return;
        }
        let per_min = 60. / self.seconds;
        // A normal 30 fps picture lasts two refreshes.
        let limit = 1000. / f64::from(fps) + 1000. / 120.;
        let long = self.gap.iter().filter(|&&g| g > limit).count();
        let repeats = self.slots - self.delay.len();
        let d = Distribution::summarize(self.delay);
        let g = Distribution::summarize(self.gap);
        if !self.visible_age.is_empty() {
            let n = self.visible_age.len();
            let age = Distribution::summarize(self.visible_age);
            println!(
                "VISIBLE,{name},{variant},{part},{n},{:.3},{:.3}",
                age.mean, age.p99
            );
        }
        println!(
            "PAIR,{name},{variant},{part},{:.2},{:.2},{:.2},{:.2},{:.2},{:.1},{:.1},{:.1}",
            d.mean,
            d.p99,
            g.mean,
            g.p99,
            g.max,
            long as f64 * per_min,
            repeats as f64 * per_min,
            self.skipped as f64 * per_min
        );
    }
}

#[test]
fn low_latency_improves_age_without_reaching_extreme_gap_counts() {
    // All four recorded sessions run through each policy. On these links
    // the earlier steady-only gate never opened, so use unstamped as the
    // baseline. Do not use that equivalence on a steady drift control.
    for input in capture(include_str!("../clean12.capture")) {
        let run = |mode: Pacing, stamped| {
            let mut ages = Vec::new();
            let mut long = 0;
            for hz in RATES {
                let period = 1e6 / hz;
                for phase in 0..8 {
                    let screen = Screen {
                        period,
                        phase: f64::from(phase) * period / 8.,
                    };
                    let limit = mode.policy().handoff_limit(crate::player::worker::SLOTS);
                    let shown =
                        combos::replay_with_limit(&input, &screen, mode, 60, 0, stamped, limit);
                    for pair in shown.windows(2) {
                        let (id, k) = pair[1];
                        let t = screen.at(k);
                        if (input[0].received + 2_000_000..=input.last().unwrap().received)
                            .contains(&t)
                        {
                            ages.push((t - input[id].received) as f64);
                            long += usize::from(k - pair[0].1 > 1);
                        }
                    }
                }
            }
            (Distribution::summarize(ages), long)
        };
        let (before, _) = run(Pacing::LowLatency, false);
        let (after, gaps) = run(Pacing::LowLatency, true);
        let (_, extreme) = run(Pacing::Extreme, true);
        assert!(after.mean < before.mean && after.p99 < before.p99);
        assert!(gaps < extreme);
    }
}

fn compare(name: &str, sources: &[Vec<Pic>], stalls: bool) {
    compare_at(name, sources, stalls, &RATES, 60);
}

fn compare_at(name: &str, sources: &[Vec<Pic>], stalls: bool, rates: &[f64], fps: u32) {
    use latency::Trial::*;
    enum Schedule {
        Timer(Pacing),
        Clock(Pacing),
        Unstamped(Pacing),
        Worker(Pacing, bool),
        Selection(latency::Trial),
    }
    use Schedule::*;
    for (variant, schedule) in [
        ("Extreme", Timer(Pacing::Extreme)),
        ("LLBefore", Unstamped(Pacing::LowLatency)),
        ("LowLatency", Timer(Pacing::LowLatency)),
        ("LowLatencyClock", Clock(Pacing::LowLatency)),
        ("Balanced", Timer(Pacing::Balanced)),
        ("BalancedClock", Clock(Pacing::Balanced)),
        ("SmoothBefore", Unstamped(Pacing::Adaptive)),
        ("SmoothAfter", Timer(Pacing::Adaptive)),
        ("LLNewest", Selection(Newest)),
        ("LLTriple", Selection(Triple)),
        ("LLTighter", Selection(Tighter)),
        ("LLEarly", Selection(Early)),
        ("LLTemporary", Selection(Temporary)),
        ("WorkerExtreme", Worker(Pacing::Extreme, true)),
        ("WorkerLLBefore", Worker(Pacing::LowLatency, false)),
        ("WorkerLLAfter", Worker(Pacing::LowLatency, true)),
        ("WorkerBalanced", Worker(Pacing::Balanced, true)),
        ("WorkerSmoothBefore", Worker(Pacing::Adaptive, false)),
        ("WorkerSmoothAfter", Worker(Pacing::Adaptive, true)),
    ] {
        if matches!(schedule, Worker(_, _))
            && (fps != 60
                || !matches!(
                    name,
                    "clean12"
                        | "trace"
                        | "overrun30"
                        | "clean"
                        | "stalls"
                        | "burst"
                        | "rare50"
                        | "long-clean"
                ))
        {
            continue;
        }
        if fps != 60
            && matches!(
                schedule,
                Timer(Pacing::Adaptive) | Unstamped(_) | Selection(_)
            )
        {
            continue;
        }
        let mut samples = [Sample::default(), Sample::default()];
        for input in sources {
            let start = input[0].received + 2_000_000;
            let end = input.last().unwrap().received;
            let part = |t: u64| usize::from(stalls && t >= 4_000_000 && t % 4_000_000 < 1_000_000);
            for &hz in rates {
                let period = 1e6 / hz;
                for phase in 0..8 {
                    let screen = Screen {
                        phase: phase as f64 * period / 8.,
                        period,
                    };
                    let shown = match schedule {
                        Worker(pacing, stamped) => {
                            let limit = pacing.policy().handoff_limit(crate::player::worker::SLOTS);
                            combos::replay_with_limit(
                                input, &screen, pacing, fps, 0, stamped, limit,
                            )
                        }
                        Clock(pacing) => combos::clocked(input, &screen, fps, pacing),
                        Selection(trial) => trial.play(input, &screen),
                        Timer(pacing) => combos::replay(input, &screen, pacing, fps, 0, true),
                        Unstamped(pacing) => {
                            let frames = combos::replay(input, &screen, pacing, fps, 0, false);
                            if pacing == Pacing::LowLatency {
                                assert_eq!(
                                    frames,
                                    Current.play(input, &screen),
                                    "{name} {hz} {phase}"
                                );
                            }
                            frames
                        }
                    };
                    // Count all opportunities, including repeated pictures at
                    // window edges. Attribute an interval to the flip ending it.
                    let mut visible = 0;
                    for t in screen.window(input) {
                        let s = &mut samples[part(t)];
                        s.slots += 1;
                        s.seconds += 1. / hz;
                        // Faster first flips can cost more repeats. Also score
                        // the age of the picture on screen at every refresh.
                        if matches!(schedule, Worker(_, true)) {
                            while visible < shown.len() && screen.at(shown[visible].1) <= t {
                                visible += 1;
                            }
                            if visible > 0 {
                                let id = shown[visible - 1].0;
                                s.visible_age.push((t - input[id].received) as f64 / 1000.);
                            }
                        }
                    }
                    for pair in shown.windows(2) {
                        let (prev, at) = pair[0];
                        let (id, k) = pair[1];
                        let t = screen.at(k);
                        assert!(id > prev && k > at && t >= input[id].decoded + RENDER + LATCH);
                        if (start..=end).contains(&t) {
                            let s = &mut samples[part(t)];
                            s.delay.push((t - input[id].received) as f64 / 1000.);
                            s.gap.push((t - screen.at(at)) as f64 / 1000.);
                            s.skipped += id - prev - 1;
                        }
                    }
                }
            }
        }
        let [ordinary, recovery] = samples;
        ordinary.print(name, variant, if stalls { "between" } else { "all" }, fps);
        recovery.print(name, variant, "recovery", fps);
    }
}

#[test]
#[ignore = "paired full-length Switch replays"]
fn switch_hitch_replay() {
    println!("PAIR,input,policy,window,delay_mean,delay_p99,gap_mean,gap_p99,gap_max,long_min,repeated_min,skipped_min");
    if let Some(path) = std::env::var_os("ARTEMIS_REPLAY_TRACE").filter(|p| !p.is_empty()) {
        let text = std::fs::read_to_string(path).expect("read 60 fps capture");
        if let Some(rows) = text.strip_prefix("PIPELINE") {
            return pipeline::compare(rows);
        }
        let runs = capture(&text);
        assert!(!runs.is_empty());
        compare("trace", &runs, false);
        return;
    }
    for (label, text) in [
        ("clean12", include_str!("../clean12.capture")),
        ("overrun30", include_str!("../overrun30.capture")),
    ] {
        let runs = capture(text);
        compare(label, &runs, false);
        // Pooling can hide regressions on an individual recording.
        assert_eq!(runs.len(), 4);
        for (preset, run) in ["extreme", "low", "balanced", "smooth"]
            .into_iter()
            .zip(&runs)
        {
            compare(
                &std::format!("{label}-{preset}"),
                std::slice::from_ref(run),
                false,
            );
        }
    }
    for net in combos::NETS {
        let sources = SEEDS.map(|s| combos::made(60., net, s));
        compare(net, &sources, net == "stalls");
        let slower = SEEDS.map(|s| combos::made(30., net, s));
        compare_at(
            &std::format!("30-{net}"),
            &slower,
            net == "stalls",
            &RATES,
            30,
        );
        if matches!(net, "clean" | "mild" | "spiky") {
            for hz in RATES {
                compare_at(&std::format!("{net}-{hz}"), &sources, false, &[hz], 60);
            }
        }
    }
    for condition in Condition::ALL {
        let text: std::string::String = (1..=5).map(|seed| stream(condition, seed, 60)).collect();
        compare(condition.name(), &capture(&text), false);
    }
    // Multiple complete cycles of clock drift, including sudden link changes.
    for net in [
        "clean",
        "mild",
        "mixed-moderate",
        "mixed-heavy",
        "mixed-spiky",
    ] {
        let source = combos::generated(60., net, 42, 240);
        compare(&std::format!("long-{net}"), &[source], false);
    }
    // Check sensitivity to the original eight seeds, especially tail delay.
    for net in ["clean", "mild", "moderate", "spiky"] {
        let extra: Vec<_> = (10001..=10032)
            .map(|seed| combos::made(60., net, seed))
            .collect();
        compare(&std::format!("{net}-extra"), &extra, false);
    }
}
