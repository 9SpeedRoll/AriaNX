//! Vary only the queue age used to bring the next deadline forward.
use super::*;
pub(super) fn compare(
    scene: &str,
    input: &[Picture],
    costs: &[(Duration, Duration)],
    balanced: bool,
) {
    let (label, free, clock, targets) = if balanced {
        (
            "B",
            Mode::BalancedOverlap,
            Mode::DisplayBalancedOverlap,
            [20, 18, 16, 14, 12],
        )
    } else {
        (
            "L",
            Mode::PacedOverlap,
            Mode::DisplayPacedOverlap,
            [5, 4, 3, 2, 1],
        )
    };
    for (mode, phases) in [(free, 1), (clock, 4)] {
        for phase in 0..phases {
            for target in targets {
                let r = trial(
                    input,
                    0,
                    mode,
                    us(phase * 4167),
                    costs,
                    Wait::Independent,
                    Recovery::LowerBy(us((targets[0] - target) * 1000)),
                );
                println!("threshold {scene} {label} {phases} {phase} {target} {:.3} {:.3} {:.3} {:.3} {:.3} {} {} {}",r.fps,r.delay.mean,r.delay.p99,r.gaps.mean,r.gaps.p99,r.long,r.short,r.q.skipped);
            }
        }
    }
}

#[test]
#[ignore = "parameter sweep for latency and pacing"]
fn sweep_thresholds() {
    for scene in [
        Scene::Clean60,
        Scene::Jitter60,
        Scene::Stalls,
        Scene::Spotty,
    ] {
        for seed in SEEDS {
            let input = pictures(seed, scene);
            let costs = input
                .iter()
                .map(|p| (p.acquire, us(284)))
                .collect::<Vec<_>>();
            for balanced in [false, true] {
                compare(&std::format!("{scene:?}/{seed}"), &input, &costs, balanced);
            }
        }
    }
}
