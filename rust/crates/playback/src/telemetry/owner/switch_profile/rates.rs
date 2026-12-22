//! Replay the observed shape of delivery jitter at 24/60, 30/60, 60/60 and 144/144 FPS/Hz.
//! No GPU backpressure or OS wake latency. Outputs are submissions, not scanout.
use super::*;

fn anchors(trace: &str) -> Vec<Vec<u64>> {
    let mut lines = trace.lines();
    let mut runs = Vec::new();
    while let Some(header) = lines.next() {
        let mut fields = header.split_whitespace().skip(1);
        let mut t = 0;
        runs.push(
            lines
                .by_ref()
                .take(fields.next().unwrap().parse().unwrap())
                .map(|line| {
                    t += line.split_once(' ').unwrap().0.parse::<u64>().unwrap();
                    t
                })
                .collect(),
        );
        let count = fields.next().unwrap().parse::<usize>().unwrap();
        assert_eq!(lines.by_ref().take(count).count(), count);
    }
    runs
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Load {
    Clean,
    Trace,
    Loss,
    Stall,
}

fn workload(samples: &[u64], hz: u32, load: Load) -> Vec<FrameTiming> {
    let mut ready = 0;
    let mut blocked_until = 0;
    let mut frames = Vec::new();
    for i in 0..((samples.len() - 1) * hz as usize / 60) {
        let src = i as u64 * 1_000_000 / hz as u64;
        let bin = i * 60 / hz as usize;
        // Hold the measured arrival offset until the next 60 Hz anchor.
        // Clamp at the next arrival to preserve ordering through catch-up bursts.
        let mut arrival = (samples[bin] + src - bin as u64 * 1_000_000 / 60).min(samples[bin + 1]);
        if load == Load::Clean {
            arrival = src;
        }
        if load == Load::Loss && i % (hz as usize * 5) == hz as usize * 2 {
            continue;
        }
        if load == Load::Stall && src % 5_000_000 < 50_000 && src >= 5_000_000 {
            blocked_until = samples[bin / 300 * 300] + 50_000;
        }
        arrival = arrival.max(blocked_until) + 5000;
        ready = ready.max(arrival) + 1000;
        frames.push(FrameTiming {
            network_complete: us(arrival),
            decode_done: us(ready),
        });
    }
    assert!(frames
        .windows(2)
        .all(|w| w[0].network_complete <= w[1].network_complete));
    frames
}

fn trial(
    input: &[FrameTiming],
    hz: u32,
    refresh: u32,
    mode: Pacing,
    scaled: bool,
    phase: u32,
) -> [f64; 8] {
    // Stretch the entire virtual clock for the 60 Hz reference. This tests
    // proportional budgets plus missed-slot recovery without changing production.
    let scaled = scaled && hz <= refresh && matches!(mode, Pacing::LowLatency | Pacing::Balanced);
    let rate = if scaled { 60 } else { hz };
    let scale = hz as f64 / rate as f64;
    let (_tx, rx) = crate::switch_channel(3).unwrap();
    let mut owner = Owner::new(&rx);
    owner.pacing = mode;
    owner.period = Duration::from_secs_f64(1. / if scaled { 60. } else { refresh as f64 });
    let mut config = Config::new(artemis_decoder::Format::H264, 1280, 720);
    config.fps = rate;
    config.queue_depth = 3;
    owner.begin(1, config);
    owner.interactive = true;
    owner.next = Duration::from_secs_f64(scale * phase as f64 / (4. * refresh as f64));
    let mut q = FrameQueue::new(3, rate, mode).with_adaptive_reserve(true);
    let mut now = Duration::ZERO;
    let mut cursor = 0;
    let mut latency = Vec::new();
    let mut shown = Vec::new();
    for _ in 0..input.len() * 16 {
        if cursor == input.len() && q.newest().is_none() {
            break;
        }
        let done = |i: usize| input[i].decode_done.mul_f64(scale);
        let deadline = if q.newest().is_some() {
            owner.picture_due()
        } else {
            owner.next
        };
        let wake = if cursor < input.len() {
            deadline.min(done(cursor))
        } else {
            deadline
        };
        now = now.max(wake);
        while cursor < input.len() && done(cursor) <= now {
            let t = FrameTiming {
                network_complete: input[cursor].network_complete.mul_f64(scale),
                decode_done: done(cursor),
            };
            q.push(cursor, now, Some(t));
            cursor += 1;
        }
        let regular = !owner.empty_slot;
        let queued = mode != Pacing::Adaptive && q.newest().is_some();
        if !owner.draw_due(
            now,
            if hz < 60 && refresh == 60 {
                Platform::Switch
            } else {
                Platform::Other
            },
            queued,
        ) {
            continue;
        }
        if let Some((_, t)) = q.draw(now, None) {
            let bounded = rate == 60
                && (scaled || refresh == 60)
                && matches!(mode, Pacing::LowLatency | Pacing::Balanced);
            owner.finish_selection(
                now,
                (bounded && regular).then(|| now - t.decode_done),
                bounded,
            );
            now += us(300).mul_f64(scale);
            latency.push((now - t.network_complete).as_secs_f64() * 1000. / scale);
            shown.push(now);
        }
    }
    let stats = q.stats();
    assert_eq!(
        stats.selected + stats.skipped + stats.overflow,
        input.len() as u64
    );
    let p = Distribution::summarize(latency);
    let gaps = shown
        .windows(2)
        .map(|w| (w[1] - w[0]).as_secs_f64() * 1000. / scale)
        .collect::<Vec<_>>();
    let long = gaps
        .iter()
        .filter(|&&g| g > 1500. / hz.min(refresh) as f64)
        .count();
    // Project submission times onto four display phases. At 24 on 60 Hz
    // only 2/3 holds are valid, at 30 on 60 Hz only 2. This is not scanout.

    let mut bad = 0;
    for offset in 0..4 {
        let slot = |t: Duration| {
            (t.as_secs_f64() * refresh as f64 / scale + offset as f64 / 4.).floor() as u64
        };
        for w in shown.windows(2) {
            let hold = slot(w[1]) - slot(w[0]);
            if hold < (refresh / hz).max(1) as u64 || hold > refresh.div_ceil(hz) as u64 {
                bad += 1;
            }
        }
    }
    let g = Distribution::summarize(gaps);
    [
        1000. / g.mean,
        p.mean,
        p.p99,
        g.mean,
        g.p99,
        100. * long as f64 / (shown.len() - 1) as f64,
        25. * bad as f64 / (shown.len() - 1) as f64,
        (stats.skipped + stats.overflow) as f64,
    ]
}

#[test]
fn switch_profile_replay_rates() {
    let mut runs = anchors(include_str!("genshin.trace"));
    runs.extend(anchors(include_str!("zzz.trace")));
    assert_eq!(runs.len(), 8);
    for load in [Load::Trace, Load::Clean, Load::Loss, Load::Stall] {
        for (hz, refresh) in [
            (24, 60),
            (24, 120),
            (30, 60),
            (30, 120),
            (60, 60),
            (60, 90),
            (60, 120),
            (60, 144),
            (90, 120),
            (120, 144),
            (144, 144),
            (144, 60),
            (120, 60),
        ] {
            for scaled in [false, true] {
                if scaled && hz > refresh {
                    continue;
                }
                if matches!(load, Load::Loss | Load::Stall)
                    && !matches!((hz, refresh), (24, 60) | (30, 60) | (60, 144) | (144, 144))
                {
                    continue;
                }
                let mut totals = [[0.; 8]; 4];
                let modes = [
                    Pacing::Extreme,
                    Pacing::LowLatency,
                    Pacing::Balanced,
                    Pacing::Adaptive,
                ];
                for run in &runs {
                    let input = workload(run, hz, load);
                    for phase in 0..4 {
                        for (i, mode) in modes.into_iter().enumerate() {
                            let result = trial(&input, hz, refresh, mode, scaled, phase);
                            if load == Load::Clean && hz <= refresh && mode != Pacing::Adaptive {
                                assert!(
                                    (result[0] - hz as f64).abs() < 0.2,
                                    "{mode:?} {hz} {result:?}"
                                );
                            }
                            for (total, v) in totals[i].iter_mut().zip(result) {
                                *total += v / (runs.len() * 4) as f64;
                            }
                        }
                    }
                }
                for (mode, r) in modes.into_iter().zip(totals) {
                    println!("rate {load:?} {hz}/{refresh} scaled={scaled} {mode:?} fps={:.2} pipe={:.2}/{:.2} gap={:.2}/{:.2} long={:.2}% off={:.2}% skips={:.1}",r[0],r[1],r[2],r[3],r[4],r[5],r[6],r[7]);
                }
            }
        }
    }
}
