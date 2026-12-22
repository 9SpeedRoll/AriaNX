//! Matched jitter and service costs. Group by source slot relative to the last
//! injected delay, not wall time, so a dropped frame cannot shift the windows.
use super::*;

#[test]
fn resume_after_stall_bursts() {
    for mode in [
        Mode::DecodeOverlap,
        Mode::PacedOverlap,
        Mode::BalancedOverlap,
        Mode::AdaptiveOverlap,
    ] {
        let mut baseline = None;
        for stalls in [0, 1, 5] {
            let mut windows: [Vec<(f64, f64)>; 5] = Default::default();
            for seed in SEEDS {
                let input = pictures(seed, Scene::Recovery(stalls));
                let costs = input
                    .iter()
                    .map(|p| (p.acquire, us(284)))
                    .collect::<Vec<_>>();
                let r = trial(
                    &input,
                    0,
                    mode,
                    Duration::ZERO,
                    &costs,
                    Wait::Independent,
                    Recovery::Observe,
                );
                // Use three complete cycles. The last 60 source frames of
                // each cycle precede even the first stall in the next burst.
                for (id, delay, gap) in r.observed {
                    if id >= 3 * 600 {
                        break;
                    }
                    let window = match id % 600 {
                        120..=149 => 0,
                        150..=179 => 1,
                        180..=239 => 2,
                        240..=359 => 3,
                        360..=539 => 4,
                        _ => continue,
                    };
                    windows[window].push((delay, gap));
                }
            }
            for (index, w) in windows.iter().enumerate() {
                assert!(!w.is_empty());
                let d = Distribution::summarize(w.iter().map(|x| x.0));
                let g = Distribution::summarize(w.iter().map(|x| x.1));
                if index == 4 {
                    // Catch persistent latency drift after a burst, allowing
                    // normal seed-to-seed variation in the late window.
                    let (delay, gap) = *baseline.get_or_insert((d.mean, g.p99));
                    assert!(
                        d.mean <= delay + 4.0 && g.p99 <= gap + 2.0,
                        "{mode:?} {stalls}"
                    );
                }
                let long = w.iter().filter(|x| x.1 > 25.).count();
                println!(
                    "resume {mode:?} {stalls} {index} {:.2}/{:.2} {:.2}/{:.2} {long}/{}",
                    d.mean,
                    d.p99,
                    g.mean,
                    g.p99,
                    w.len()
                );
            }
        }
    }
}
