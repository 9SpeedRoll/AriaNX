//! Optimistic bounds for a fixed set of refreshes. The oracle can see the
//! future, keep every warmup picture and drop any picture. It cannot reorder
//! pictures, invent a frame, or show one before decode plus display cost.
use super::*;

const BUDGET_US: u64 = 60_000;

/// Fill every refresh backwards. Using the latest eligible picture leaves all
/// earlier pictures available. By induction every chosen index is at least as
/// high as in any other full assignment. With ordered receive times this
/// minimizes each slot's delay, hence also its mean, p99 and maximum.
fn uninterrupted(input: &[Pic], ticks: &[u64], cost: u64) -> Option<Distribution> {
    let mut unused = input.iter().rev();
    let mut delays = Vec::with_capacity(ticks.len());
    for &t in ticks.iter().rev() {
        let p = unused.find(|p| p.decoded + cost <= t)?;
        delays.push((t - p.received) as f64 / 1000.);
    }
    Some(Distribution::summarize(delays))
}

#[test]
#[ignore = "prints the minimum delay at Extreme's exact fresh refreshes"]
fn switch_hitch_extreme_floor() {
    for (name, text) in [
        ("clean12", include_str!("../clean12.capture")),
        ("overrun30", include_str!("../overrun30.capture")),
    ] {
        let (mut observed, mut best) = (Vec::new(), Vec::new());
        let mut changed = 0usize;
        for input in capture(text) {
            assert!(input
                .windows(2)
                .all(|w| w[0].received <= w[1].received && w[0].decoded <= w[1].decoded));
            let window = input[0].received + 2_000_000..=input.last().unwrap().received;
            for hz in RATES {
                let period = 1e6 / hz;
                for phase in 0..8 {
                    let screen = Screen {
                        phase: phase as f64 * period / 8.,
                        period,
                    };
                    let shown = combos::replay(&input, &screen, Pacing::Extreme, 60, 0, true);
                    assert!(shown.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
                    // Same backwards assignment as uninterrupted, restricted
                    // to fresh flips. Every repeat and hitch stays in place.
                    let mut unused = input.iter().enumerate().rev();
                    for &(id, k) in shown.iter().rev() {
                        let t = screen.at(k);
                        if !window.contains(&t) {
                            continue;
                        }
                        assert!(input[id].decoded + RENDER + LATCH <= t);
                        let (newest, p) = unused
                            .find(|(_, p)| p.decoded + RENDER + LATCH <= t)
                            .expect("Extreme itself supplies a feasible assignment");
                        assert!(newest >= id && p.received >= input[id].received);
                        changed += usize::from(newest != id);
                        observed.push((t - input[id].received) as f64 / 1000.);
                        best.push((t - p.received) as f64 / 1000.);
                    }
                }
            }
        }
        let slots = observed.len();
        assert!(slots > 0);
        let actual = Distribution::summarize(observed);
        let floor = Distribution::summarize(best);
        assert!(floor.mean <= actual.mean && floor.p99 <= actual.p99);
        println!(
            "{name} Extreme same fresh flips mean/p99={:.3}/{:.3}ms \
             floor={:.3}/{:.3}ms changed={changed}/{slots}",
            actual.mean, actual.p99, floor.mean, floor.p99
        );
    }
}

/// Bounds on repeated refreshes, not distinct hitch events. A single long
/// freeze can force many repeats. The p99 budget applies per run and phase.
fn missed_bounds(input: &[Pic], ticks: &[u64], cost: u64, budget: u64) -> (usize, usize) {
    // A feasible schedule with no over-budget pictures bounds the search size.
    let (mut next, mut misses) = (0, 0);
    for &t in ticks {
        while next < input.len() && input[next].received + budget < t {
            next += 1;
        }
        if next < input.len() && input[next].decoded + cost <= t {
            next += 1;
        } else {
            misses += 1;
        }
    }

    // After covering a suffix with at most m misses and b over-budget
    // pictures, keep the largest still usable prefix length (-1 if impossible).
    // A longer prefix dominates a shorter one for all earlier slots.
    let width = ticks.len().saturating_sub(1).div_ceil(100) + 1;
    let mut dp = std::vec![input.len() as isize; (misses + 1) * width];
    for &t in ticks.iter().rev() {
        let ready = input.partition_point(|p| p.decoded + cost <= t) as isize;
        let expired = input.partition_point(|p| p.received + budget < t) as isize;
        // Descend so both alternatives read the previous suffix.
        for m in (0..=misses).rev() {
            for b in (0..width).rev() {
                let i = m * width + b;
                let repeat = if m == 0 { -1 } else { dp[i - width] };
                let newest = ready.min(dp[i]);
                // If even the newest is too old, spend one tail allowance.
                let take = if newest > expired {
                    newest - 1
                } else if b > 0 {
                    ready.min(dp[i - 1]) - 1
                } else {
                    -1
                };
                dp[i] = repeat.max(take);
            }
        }
    }

    // Interpolated p99 sits between two ranks. With n fresh pictures,
    // floor((n-1)/100) above budget is safe, ceil is the most possible.
    let bound = |relaxed: bool| {
        (0..=misses)
            .find(|&m| {
                let last = (ticks.len() - m).saturating_sub(1);
                let b = if relaxed {
                    last.div_ceil(100)
                } else {
                    last / 100
                };
                dp[m * width + b] >= 0
            })
            .unwrap()
    };
    (bound(true), bound(false))
}

#[test]
fn switch_floor_matches_exhaustive_assignments() {
    // Enumerate every ordered matching, including empty, sparse and bursty
    // schedules. Check both ranks independently of the dynamic program.
    let ticks = [40_000, 60_000, 80_000, 100_000, 120_000];
    let input = [
        (1, 2_000),
        (10_000, 30_000),
        (10_000, 40_000),
        (70_000, 100_000),
    ]
    .map(|(received, decoded)| Pic {
        received,
        decoded,
        rtp: 0,
    });
    for cost in [0, RENDER + LATCH] {
        for n in 0..=input.len() {
            let mut best = (ticks.len(), ticks.len());
            for ids in 0..(1usize << n) {
                for slots in 0..(1usize << ticks.len()) {
                    if ids.count_ones() != slots.count_ones() {
                        continue;
                    }
                    let selected = (0..n).filter(|&i| ids & (1usize << i) != 0);
                    let used = (0..ticks.len()).filter(|&i| slots & (1usize << i) != 0);
                    let mut late = 0;
                    let valid = selected.zip(used).all(|(i, k)| {
                        late += usize::from(input[i].received + BUDGET_US < ticks[k]);
                        input[i].decoded + cost <= ticks[k]
                    });
                    let count = ids.count_ones() as usize;
                    let last = count.saturating_sub(1);
                    if valid && late <= last.div_ceil(100) {
                        best.0 = best.0.min(ticks.len() - count);
                    }
                    if valid && late <= last / 100 {
                        best.1 = best.1.min(ticks.len() - count);
                    }
                }
            }
            assert_eq!(missed_bounds(&input[..n], &ticks, cost, BUDGET_US), best);
        }
    }
    assert!(uninterrupted(&input, &ticks, 0).is_none());
    let d = uninterrupted(&input, &ticks[..2], 0).unwrap();
    assert_eq!((d.mean, d.max), (40., 50.));
}

// Give the oracle each scheduler's own p99 allowance for this input and
// phase, rounded up to the next microsecond. Pool counts only afterwards.
fn matched(input: &[Pic], screen: &Screen, ticks: &[u64], mode: Pacing) -> [usize; 3] {
    let shown = combos::replay(input, screen, mode, 60, 0, true);
    let window = ticks[0]..=*ticks.last().unwrap();
    let ages: Vec<_> = shown
        .iter()
        .filter_map(|&(i, k)| {
            let t = screen.at(k);
            window
                .contains(&t)
                .then_some((t - input[i].received) as f64)
        })
        .collect();
    let actual = ticks.len() - ages.len();
    let budget = Distribution::summarize(ages).p99.ceil() as u64;
    let (lo, hi) = missed_bounds(input, ticks, RENDER + LATCH, budget);
    assert!(lo <= actual && lo <= hi);
    [actual, lo, hi.min(actual)]
}

#[test]
#[ignore = "prints Switch capture bounds across refresh rates and phases"]
fn switch_hitch_floor() {
    for (name, text) in [
        ("clean12", include_str!("../clean12.capture")),
        ("overrun30", include_str!("../overrun30.capture")),
    ] {
        let runs = capture(text);
        for cost in [RENDER + LATCH, 0] {
            let (mut trials, mut impossible, mut minutes) = (0, 0, 0.);
            let (mut low, mut high) = (0, 0);
            let modes = [Pacing::LowLatency, Pacing::Balanced, Pacing::Adaptive];
            let mut totals = [[0usize; 3]; 3];
            let mut best = [f64::INFINITY; 3];
            for input in &runs {
                assert!(input
                    .windows(2)
                    .all(|w| w[0].received <= w[1].received && w[0].decoded <= w[1].decoded));
                for hz in RATES {
                    let period = 1e6 / hz;
                    for phase in 0..8 {
                        let screen = Screen {
                            phase: phase as f64 * period / 8.,
                            period,
                        };
                        // Fixed endpoints prevent hiding a stall by starting
                        // late, stopping early or including extra drain time.
                        let ticks: Vec<_> = screen.window(input).collect();
                        trials += 1;
                        minutes += ticks.len() as f64 / hz / 60.;
                        if let Some(d) = uninterrupted(input, &ticks, cost) {
                            for (min, v) in best.iter_mut().zip([d.mean, d.p99, d.max]) {
                                *min = min.min(v);
                            }
                        } else {
                            impossible += 1;
                        }
                        if cost == RENDER + LATCH {
                            for (sum, mode) in totals.iter_mut().zip(modes) {
                                for (s, n) in
                                    sum.iter_mut().zip(matched(input, &screen, &ticks, mode))
                                {
                                    *s += n;
                                }
                            }
                        }
                        let (a, b) = missed_bounds(input, &ticks, cost, BUDGET_US);
                        assert!(0 < a && a <= b);
                        low += a;
                        high += b;
                    }
                }
            }
            let [mean, p99, peak] = best;
            println!(
                "{name} cost={cost}us zero-repeat impossible={impossible}/{trials} \
                 best mean/p99/peak={mean:.2}/{p99:.2}/{peak:.2}ms \
                 p99<=60ms repeats={low}..{high} per_min={:.3}..{:.3}",
                low as f64 / minutes,
                high as f64 / minutes
            );
            if cost == RENDER + LATCH {
                for (mode, sums) in modes.into_iter().zip(totals) {
                    let [actual, lo, hi] = sums.map(|n| n as f64 / minutes);
                    println!("{name} {mode:?} matched p99 repeats/min={actual:.3} floor={lo:.3}..{hi:.3}");
                }
            }
        }
    }
}
