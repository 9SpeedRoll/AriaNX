//! Timing-only input from scripts/replay-tsnx-scheduler.py --owner-trace.
//! Compare the same frame IDs on the same virtual clock. A decoded frame
//! cannot overtake the preceding frame even if a whole burst arrives at once.
use super::*;

fn pictures_for(times: &[[u64; 2]], side: usize, cost: Duration) -> Vec<Picture> {
    let mut done = Duration::ZERO;
    times
        .iter()
        .map(|stamp| {
            let network_complete = us(5000 + stamp[side]);
            done = done.max(network_complete) + cost;
            Picture {
                timing: FrameTiming {
                    network_complete,
                    decode_done: done,
                },
                arrival: Arrival::Unknown,
                acquire: Duration::ZERO,
            }
        })
        .collect()
}

#[test]
#[ignore = "set ARIA_OWNER_TRACE from replay-tsnx-scheduler.py --owner-trace"]
fn tunnel_owner_replay() {
    let text = std::fs::read_to_string(std::env::var_os("ARIA_OWNER_TRACE").unwrap()).unwrap();
    let mut lines = text.lines();
    while let Some(header) = lines.next() {
        let mut h = header.split_whitespace();
        let case = h.next().unwrap();
        let count: usize = h.next().unwrap().parse().unwrap();
        let decode = us(h.next().unwrap().parse().unwrap());
        let present = us(h.next().unwrap().parse().unwrap());
        let times: Vec<[u64; 2]> = lines
            .by_ref()
            .take(count)
            .map(|row| {
                let (a, b) = row.split_once(' ').unwrap();
                [a.parse().unwrap(), b.parse().unwrap()]
            })
            .collect();
        assert_eq!(times.len(), count);
        assert!(times.iter().all(|t| t[1] <= t[0]));
        assert!(times
            .windows(2)
            .all(|w| w[1][0] >= w[0][0] && w[1][1] >= w[0][1]));
        let before = pictures_for(&times, 0, decode);
        let after = pictures_for(&times, 1, decode);
        for phase in 0..=8 {
            let mode = if phase == 0 {
                Mode::PacedOverlap
            } else {
                Mode::DisplayPacedOverlap
            };
            let run = |input: &[Picture]| {
                trial(
                    input,
                    2000,
                    mode,
                    us(phase * 16667 / 9),
                    &[(Duration::ZERO, present)],
                    Wait::Independent,
                    Recovery::Observe,
                )
            };
            let old = run(&before);
            let new = run(&after);
            // Submission lead compares only frames that both policies selected.
            let mut lead = Vec::new();
            let mut it = old.observed.iter().peekable();
            for &(id, delay, _) in &new.observed {
                while it.peek().is_some_and(|v| v.0 < id) {
                    it.next();
                }
                if let Some(&&(same, baseline, _)) = it.peek() {
                    if id == same {
                        lead.push(baseline - delay + (times[id][0] - times[id][1]) as f64 / 1000.);
                    }
                }
            }
            assert!(!lead.is_empty());
            let gain = lead.iter().sum::<f64>() / lead.len() as f64;
            println!(
                "owner {case} {phase} {:.3} {:.3} {:.3} {:.3} {} {} {} {} {:.3} {}",
                old.gaps.mean,
                new.gaps.mean,
                old.gaps.p99,
                new.gaps.p99,
                old.long,
                new.long,
                old.q.skipped,
                new.q.skipped,
                gain,
                lead.len()
            );
        }
    }
}
