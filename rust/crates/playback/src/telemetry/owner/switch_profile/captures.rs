//! Measured decoder input and independent display service samples, in microseconds.
use super::*;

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
