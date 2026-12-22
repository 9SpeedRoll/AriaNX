//! Isolate frame choice from GPU predictions. Replay the original selection
//! opportunities, including those missed after choosing a newer frame.
//! Traces contain a count, submit/decode pairs, then index/select/present triples.
use super::*;

#[test]
fn switch_profile_replay_selection() {
    for (version, trace) in [
        (11, include_str!("balanced11.trace")),
        (12, include_str!("balanced12.trace")),
        (13, include_str!("balanced13.trace")),
    ] {
        let mut values = trace.split_whitespace().map(|s| s.parse::<u64>().unwrap());
        let n = values.next().unwrap();
        let pictures = (0..n)
            .map(|_| FrameTiming {
                network_complete: us(values.next().unwrap()),
                decode_done: us(values.next().unwrap()),
            })
            .collect::<Vec<_>>();
        assert!(pictures
            .windows(2)
            .all(|w| w[0].decode_done <= w[1].decode_done));
        let slots = values.collect::<Vec<_>>();
        assert_eq!(slots.len() % 3, 0);
        for recover in [false, true] {
            let mut q = FrameQueue::new(3, 60, Pacing::Balanced);
            let mut state = artemis_video::pacing::StallRecovery::default();
            let mut cursor = 0;
            let mut latency = Vec::new();
            let mut gaps = Vec::new();
            let mut last = None;
            let mut matches = 0;
            let mut checks = 0;
            let mut trims = 0;
            for row in slots.chunks_exact(3) {
                let now = us(row[1]);
                while cursor < pictures.len() && pictures[cursor].decode_done <= now {
                    let timing = pictures[cursor];
                    q.push(cursor, timing.decode_done, Some(timing));
                    cursor += 1;
                }
                let pick = if recover {
                    q.draw_recovering(now, None, &mut state)
                } else {
                    q.draw(now, None)
                };
                if let Some((id, t)) = pick {
                    matches += usize::from(id == row[0] as usize);
                    checks += usize::from(state.checked);
                    trims += usize::from(state.corrected);
                    latency.push((us(row[2]) - t.network_complete).as_secs_f64() * 1000.);
                    if let Some(prev) = last {
                        gaps.push((row[2] - prev) as f64 / 1000.);
                    }
                    last = Some(row[2]);
                }
            }
            let count = latency.len();
            let long = gaps.iter().filter(|&&g| g > 25.).count();
            let l = Distribution::summarize(latency);
            let g = Distribution::summarize(gaps);
            let opportunities = slots.len() / 3;
            if !recover {
                assert_eq!(matches, opportunities, "Test {version} baseline");
            } else if version == 13 {
                // Confirm the same four rejected recovery checks as the Switch.
                assert_eq!((matches, checks, trims), (opportunities, 4, 0));
            }
            assert_eq!(
                q.stats().selected + q.stats().skipped + q.stats().overflow + q.depth() as u64,
                cursor as u64
            );
            println!("selection {version} recover={recover} matches={matches}/{opportunities} shown={count} checks={checks} trims={trims} skipped={} long={long} pipeline={:.3}/{:.3} gap={:.3}/{:.3}",q.stats().skipped,l.mean,l.p99,g.mean,g.p99);
        }
    }
}
