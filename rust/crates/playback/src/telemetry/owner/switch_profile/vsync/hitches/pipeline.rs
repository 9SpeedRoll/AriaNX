//! Replay the same first packets across changes to delivery and decoding.
//! Generate the input with scripts/switch-pipeline.mjs --replay.
use super::*;

struct Run {
    first: Vec<u64>,
    original: Vec<Pic>,
}

fn read(text: &str) -> Vec<Run> {
    let mut values = text.split_whitespace().map(|s| s.parse::<u64>().unwrap());
    let mut runs = Vec::new();
    while let Some(n) = values.next() {
        assert!(n >= 2, "need at least two pictures per recording");
        let mut first = Vec::new();
        let mut original = Vec::new();
        let mut origin = None;
        for _ in 0..n {
            let start = values.next().unwrap();
            let base = *origin.get_or_insert_with(|| start.saturating_sub(5000));
            let received = values.next().unwrap();
            let decoded = values.next().unwrap();
            assert!(base <= start && start <= received && received <= decoded);
            first.push(start - base);
            original.push(Pic {
                received: received - base,
                decoded: decoded - base,
                rtp: values.next().unwrap().try_into().unwrap(),
            });
        }
        assert!(
            original
                .last()
                .unwrap()
                .received
                .saturating_sub(original[0].received)
                > 2_000_000,
            "recording does not extend past warmup"
        );
        assert!(original
            .windows(2)
            .all(|p| p[0].received <= p[1].received && p[0].decoded <= p[1].decoded));
        runs.push(Run { first, original });
    }
    assert!(!runs.is_empty());
    runs
}

impl Run {
    // Preserve the observed service time after any overlap with the prior
    // decode. A faster delivery can queue behind that same serial decoder.
    fn adjust(&self, span_percent: u64, save_us: u64) -> Vec<Pic> {
        let (mut prior, mut received, mut decoded) = (0, 0, 0);
        self.original
            .iter()
            .zip(&self.first)
            .map(|(p, &start)| {
                let service = p.decoded - p.received.max(prior);
                prior = p.decoded;
                received = received.max(start + (p.received - start) * span_percent / 100);
                decoded = received.max(decoded) + service.saturating_sub(save_us);
                if span_percent == 100 && save_us == 0 {
                    assert_eq!((received, decoded), (p.received, p.decoded));
                }
                Pic {
                    received,
                    decoded,
                    rtp: p.rtp,
                }
            })
            .collect()
    }
}

#[test]
fn preserve_overlaps_and_serialize_accelerated_delivery() {
    // The second handoff is 1 ms before decode completes. Its remaining
    // service time is 2 ms. Halving the receive span moves it earlier still.
    let runs = read("3 10000 11000 14000 10 10500 13000 16000 1510 3020000 3021000 3023000 3010");
    let times = |percent, save| {
        runs[0]
            .adjust(percent, save)
            .into_iter()
            .take(2)
            .map(|p| (p.received, p.decoded))
            .collect::<Vec<_>>()
    };
    assert_eq!(times(100, 0), [(6000, 9000), (8000, 11000)]);
    assert_eq!(times(50, 0), [(5500, 8500), (6750, 10500)]);
    assert_eq!(times(100, 500), [(6000, 8500), (8000, 10000)]);
    assert_eq!(times(0, u64::MAX), [(5000, 5000), (5500, 5500)]);
}

pub(super) fn compare(text: &str) {
    let runs = read(text);
    println!(
        "Pipeline delay starts at estimated first packet. Hold the original scoring window fixed."
    );
    for (label, span, save) in [
        ("observed", 100, 0),
        ("decode-500us", 100, 500),
        ("instant-decode", 100, u64::MAX),
        ("half-receive", 50, 0),
        ("instant-receive", 0, 0),
    ] {
        for mode in [
            Pacing::Extreme,
            Pacing::LowLatency,
            Pacing::Balanced,
            Pacing::Adaptive,
        ] {
            let mut s = Sample::default();
            let limit = mode.policy().handoff_limit(crate::player::worker::SLOTS);
            for run in &runs {
                let input = run.adjust(span, save);
                for hz in RATES {
                    let period = 1e6 / hz;
                    for phase in 0..8 {
                        let screen = Screen {
                            period,
                            phase: f64::from(phase) * period / 8.,
                        };
                        let first = run.original[0].received + 2_000_000;
                        let last = run.original.last().unwrap().received;
                        let slots = screen.window(&run.original).count();
                        s.slots += slots;
                        s.seconds += slots as f64 / hz;
                        let shown =
                            combos::replay_with_limit(&input, &screen, mode, 60, 0, true, limit);
                        for pair in shown.windows(2) {
                            let (prev, at) = pair[0];
                            let (id, k) = pair[1];
                            let t = screen.at(k);
                            assert!(id > prev && k > at && t >= input[id].decoded + RENDER + LATCH);
                            if (first..=last).contains(&t) {
                                s.delay.push((t - run.first[id]) as f64 / 1000.);
                                s.gap.push((t - screen.at(at)) as f64 / 1000.);
                                s.skipped += id - prev - 1;
                            }
                        }
                    }
                }
            }
            s.print(label, &std::format!("{mode:?}"), "all", 60);
        }
    }
}
