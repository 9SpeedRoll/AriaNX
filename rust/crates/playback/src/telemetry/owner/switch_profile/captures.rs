//! Measured decoder input and independent display service samples, in microseconds.
use super::*;
use std::format;

fn pair(line: &str) -> (Duration, Duration) {
    let (a, b) = line.split_once(' ').unwrap();
    (us(a.parse().unwrap()), us(b.parse().unwrap()))
}

fn compare(scene: &str, trace: &str) {
    let mut lines = trace.lines();
    let modes = [
        ("Extreme", Mode::DecodeOverlap),
        ("LowLatency", Mode::PacedOverlap),
        ("Balanced", Mode::BalancedOverlap),
        ("Smooth", Mode::AdaptiveOverlap),
    ];
    for (name, _) in modes {
        let header = lines.next().unwrap().split_whitespace().collect::<Vec<_>>();
        assert_eq!(header.len(), 10);
        assert_eq!(header[0], name);
        let count = header[1].parse::<usize>().unwrap();
        let draws = header[2].parse::<usize>().unwrap();
        let mut submitted = us(5000);
        let mut input = Vec::with_capacity(count);
        for _ in 0..count {
            let (interval, decode) = pair(lines.next().unwrap());
            submitted += interval;
            let timing = FrameTiming {
                network_complete: submitted,
                decode_done: submitted + decode,
            };
            input.push(Picture {
                timing,
                // No per-picture RTP timestamps in Test 9. Do not infer packet loss.
                arrival: Arrival::Unknown,
                acquire: Duration::ZERO,
            });
        }
        assert!(input.len() > 1 && draws > 1);
        assert!(input
            .windows(2)
            .all(|w| w[0].timing.decode_done <= w[1].timing.decode_done));
        let costs = (0..draws)
            .map(|_| pair(lines.next().unwrap()))
            .collect::<Vec<_>>();
        if name == "Balanced" && std::env::var_os("ARTEMIS_REPLAY_NUDGE").is_some() {
            nudge::compare(scene, &input, &costs);
        }
        if matches!(name, "LowLatency" | "Balanced") {
            if std::env::var_os("ARTEMIS_REPLAY_THRESHOLDS").is_some() {
                thresholds::compare(scene, &input, &costs, name == "Balanced");
            }
            compare_trial(
                &format!("{scene}/{name}"),
                &input,
                &costs,
                name == "Balanced",
            );
        }
        let ingress = Distribution::summarize(input.windows(2).map(|w| {
            (w[1].timing.network_complete - w[0].timing.network_complete).as_secs_f64() * 1000.
        }));
        println!(
            "{scene}/{name} submitted intervals mean/p99/max={:.2}/{:.2}/{:.2}ms",
            ingress.mean, ingress.p99, ingress.max
        );
        println!(
            "  device fps={} skips={} long={} pipeline={}/{} gap={}/{}",
            header[5], header[3], header[4], header[6], header[7], header[8], header[9]
        );
        for (_, mode) in modes[..3].iter().copied() {
            sensitivity(&format!("{scene}/{name}"), &input, mode, &costs);
        }
        if name == "Balanced" && scene != "custom" {
            for (mode, lead) in [(Mode::PacedOverlap, 2000), (Mode::BalancedOverlap, 5000)] {
                one_miss(scene, &input, mode, lead, &costs);
            }
        }
        // Test 9 Balanced is now Low Latency. A custom recording may come
        // from another revision, so avoid claiming a policy match for it.
        for (policy, mode) in modes {
            if name == policy && name != "LowLatency" && name != "Balanced" {
                let before = match mode {
                    Mode::PacedOverlap => Mode::Current,
                    Mode::BalancedOverlap => Mode::Bounded,
                    Mode::AdaptiveOverlap => Mode::Adaptive,
                    Mode::DecodeOverlap => Mode::Fresh,
                    _ => unreachable!(),
                };
                print_report(
                    "no-overlap",
                    policy,
                    simulate(&input, 0, before, Duration::ZERO, &costs),
                );
            }
            if matches!(mode, Mode::PacedOverlap | Mode::BalancedOverlap) {
                // Keep the same display service series and selection deadline.
                // This optimistic bound cannot predict a change in GPU contention.
                for (label, lead) in [("lead2", 2000), ("lead5", 5000)] {
                    print_report(
                        label,
                        policy,
                        simulate(&input, lead, mode, Duration::ZERO, &costs),
                    );
                }
            }
            let tag = match (name, policy) {
                _ if scene == "custom" => "replay",
                ("Balanced", "LowLatency") | ("Extreme", "Extreme") | ("Smooth", "Smooth") => {
                    "match"
                }
                _ => "what-if",
            };
            print_report(
                tag,
                policy,
                simulate(&input, 0, mode, Duration::ZERO, &costs),
            );
        }
    }
    assert!(lines.next().is_none());
}

fn print_report(tag: &str, policy: &str, r: Report) {
    println!(
        "  {tag} {policy} fps={:.2} skips={} overflow={} short={} long={} pipeline={:.2}/{:.2} gap={:.2}/{:.2} below59={:.1}%",
        r.fps, r.q.skipped, r.q.overflow, r.short, r.long,
        r.delay.mean, r.delay.p99, r.gaps.mean, r.gaps.p99, r.dips
    );
}

#[test]
fn switch_profile_replay_captures() {
    if let Some(path) = std::env::var_os("ARTEMIS_REPLAY_TRACE") {
        compare("custom", &std::fs::read_to_string(path).unwrap());
    } else {
        compare("Genshin", include_str!("genshin.trace"));
        compare("ZZZ", include_str!("zzz.trace"));
    }
}

fn sensitivity(scene: &str, input: &[Picture], mode: Mode, costs: &[(Duration, Duration)]) {
    let lead = match mode {
        Mode::PacedOverlap => 2000,
        Mode::BalancedOverlap => 5000,
        _ => 0,
    };
    let cases: &[(u64, Wait)] = if lead == 0 {
        &[(0, Wait::Independent), (0, Wait::BusyHint)]
    } else {
        &[
            (0, Wait::Independent),
            (lead, Wait::Independent),
            (lead, Wait::FixedRelease),
            (lead, Wait::Contended),
        ]
    };
    for &(us, wait) in cases {
        let r = experiment(input, us, mode, Duration::ZERO, costs, wait);
        print_report(scene, &format!("{mode:?}/{us}/{wait:?}"), r);
    }
}

#[test]
fn switch_profile_replay_controls() {
    for scene in [
        Scene::Clean60,
        Scene::Jitter60,
        Scene::Sparse,
        Scene::Stalls,
    ] {
        for seed in SEEDS {
            let input = pictures(seed, scene);
            // Keep acquisition costs paired by submission even when an
            // early start observes a different newest source picture.
            let costs = input
                .iter()
                .map(|p| (p.acquire, us(284)))
                .collect::<Vec<_>>();
            for balanced in [false, true] {
                compare_trial(&format!("{scene:?}/{seed}"), &input, &costs, balanced);
            }
            for mode in [
                Mode::DecodeOverlap,
                Mode::PacedOverlap,
                Mode::BalancedOverlap,
            ] {
                sensitivity(&format!("{scene:?}/{seed}"), &input, mode, &costs);
            }
        }
    }
}

// Sample evenly across eligible early calls in the same 30-second recording.
// Each trial follows the undisturbed run exactly until its single extra wait.
fn one_miss(scene: &str, input: &[Picture], mode: Mode, lead: u64, costs: &[(Duration, Duration)]) {
    for fixed in [false, true] {
        let run = |wait| experiment(input, lead, mode, Duration::ZERO, costs, wait);
        let clean = run(if fixed {
            Wait::FixedRelease
        } else {
            Wait::Independent
        });
        let trials = 32.min(clean.early_calls);
        assert!(trials > 0);
        let mut mean = [0.; 6];
        let mut worst = 0;
        for i in 0..trials {
            let ordinal = (2 * i + 1) * clean.early_calls / (2 * trials);
            let r = run(Wait::OneMiss { fixed, ordinal });
            assert!(r.early_calls > ordinal);
            worst = worst.max(r.long);
            for (sum, value) in mean.iter_mut().zip([
                r.delay.mean,
                r.delay.p99,
                r.gaps.mean,
                r.gaps.p99,
                r.long as f64,
                (r.q.skipped + r.q.overflow) as f64,
            ]) {
                *sum += value / trials as f64;
            }
        }
        let [pipe, p99, gap, tail, long, skips] = mean;
        println!("one-miss {scene} {mode:?} fixed={fixed} trials={trials} eligible={} pipeline={pipe:.2}/{p99:.2} gap={gap:.2}/{tail:.2} long={long:.2} worst_long={worst} skips={skips:.2}",clean.early_calls);
    }
}

// Factorial replay: hold arrivals and service samples fixed across each pair.
// The clocked display model sweeps four independent initial refresh phases.
fn compare_trial(scene: &str, input: &[Picture], costs: &[(Duration, Duration)], balanced: bool) {
    let (name, mode, clocked, pacing) = if balanced {
        (
            "B",
            Mode::BalancedOverlap,
            Mode::DisplayBalancedOverlap,
            Pacing::Balanced,
        )
    } else {
        (
            "L",
            Mode::PacedOverlap,
            Mode::DisplayPacedOverlap,
            Pacing::LowLatency,
        )
    };
    let lead = pacing.policy().preparation_lead().as_micros() as u64;
    for (model, wait, kind, phases) in [
        ("independent", Wait::Independent, mode, 1),
        ("fixed", Wait::FixedRelease, mode, 1),
        ("contended", Wait::Contended, mode, 1),
        ("clocked", Wait::Independent, clocked, 4),
    ] {
        for phase in 0..phases {
            for early in [false, true] {
                for recover in [false, true] {
                    if !balanced && recover {
                        continue;
                    }
                    let r = trial(
                        input,
                        if early { lead } else { 0 },
                        kind,
                        us(phase * 4167),
                        costs,
                        wait,
                        if recover {
                            Recovery::Skip
                        } else {
                            Recovery::Current
                        },
                    );
                    assert!(r.trims <= r.checks);
                    if !recover || !balanced {
                        assert_eq!(r.checks, 0);
                    }
                    println!("factor {scene} {name} {model} {phase} {} {} {:.4} {:.4} {:.4} {:.4} {:.4} {} {} {} {} {}",
                        early as u8,recover as u8,r.fps,r.delay.mean,r.delay.p99,r.gaps.mean,r.gaps.p99,r.long,r.q.skipped,r.checks,r.trims,r.early_calls);
                }
            }
        }
    }
}
