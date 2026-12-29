//! Virtual-time Switch replay. Test 2 supplied aggregate counts, not a frame trace.
mod captures;
mod nudge;
mod parity;
mod rates;
mod resume;
mod selection;
mod study;
mod thresholds;
mod tunnel;
mod vsync;
use nudge::Recovery;

use super::super::distribution::Timings;
use super::*;
use artemis_benchmark::Distribution;
use artemis_video::pacing::Arrival;
use std::println;

const COUNT: usize = 1877;
const SEEDS: [u32; 8] = [42, 74, 248, 61, 93, 973, 1435, 2987];

fn us(n: u64) -> Duration {
    Duration::from_micros(n)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Scene {
    Clean60,
    Jitter60,
    Test2,
    Stalls,
    Spotty,
    Recovery(usize),
    Sparse,
}

struct Picture {
    timing: FrameTiming,
    arrival: Arrival,
    acquire: Duration,
}

fn pictures(mut seed: u32, scene: Scene) -> Vec<Picture> {
    let mut random = |limit: u64| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed as u64 * limit) >> 32
    };
    let mut previous = None;
    let mut timings = Timings::default();
    let mut catch_up = Default::default();
    let mut decoded = Duration::ZERO;
    let mut complete = 0;
    (0..COUNT)
        .map(|i| {
            // Approximate 58.59 Hz using a 60 Hz clock with 3 sparse slots
            // every 125 pictures. Neither their locations nor the delay mixture
            // below were recorded by the device.
            let slots = match scene {
                Scene::Clean60 | Scene::Jitter60 | Scene::Recovery(_) => i,
                Scene::Sparse => i + 30 * (i / 60),
                _ => i + 3 * ((i + 62) / 125),
            };
            let src = 5000 + (slots * 1_000_000 / 60) as u64;
            // End each burst at slot 120 for paired post-stall comparisons.
            let slot = i % 600;
            let burst = matches!(scene, Scene::Recovery(n)
                if slot <= 120 && (120 - slot) % 24 == 0 && (120 - slot) / 24 < n);
            let pause = if burst
                || (scene == Scene::Stalls && i % 240 == 120)
                || (scene == Scene::Spotty && i >= 120 && (i - 120) % 24 == 0)
            {
                80000
            } else {
                0
            };
            let first = src + random(1500);
            let roll = random(100);
            let delay = match roll {
                _ if scene == Scene::Clean60 => 0,
                0..=5 => 18000,
                6..=19 => 6500,
                _ => 0,
            };
            complete = complete.max(first + random(1000) + pause + delay);
            let first = first + if roll == 0 && delay > 0 { 6000 } else { 0 };
            let unit = Transport {
                number: i as i32,
                rtp_timestamp: ((src * 9 + 50) / 100) as u32,
                receive_us: first,
                enqueue_us: complete,
                ..Transport::default()
            };
            let arrival = timings.arrival(&mut catch_up, previous, &unit);
            previous = Some(unit);
            let network_complete = us(complete);
            // Serialized 2.546 ms mean decode. Acquisition peaks at the
            // photographed 14.5 ms. Its frequency is a model assumption.
            decoded = decoded.max(network_complete) + us(1986 + random(1121));
            let acquire = us(if scene != Scene::Clean60 && random(100) < 7 {
                8000 + random(6501)
            } else {
                random(400)
            });
            Picture {
                timing: FrameTiming {
                    network_complete,
                    decode_done: decoded,
                },
                arrival,
                acquire,
            }
        })
        .collect()
}

struct Report {
    observed: Vec<(usize, f64, f64)>,
    q: QueueStats,
    delay: Distribution,
    gaps: Distribution,
    fps: f64,
    dips: f64,
    short: usize,
    long: usize,
    early_calls: usize,
    checks: usize,
    trims: usize,
}

fn replay(input: &[Picture], lead_us: u64, mode: Mode, phase: Duration) -> Report {
    simulate(input, lead_us, mode, phase, &[])
}

fn simulate(
    input: &[Picture],
    lead_us: u64,
    mode: Mode,
    phase: Duration,
    costs: &[(Duration, Duration)],
) -> Report {
    experiment(input, lead_us, mode, phase, costs, Wait::Independent)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Wait {
    Independent,
    FixedRelease,
    Contended,
    OneMiss { fixed: bool, ordinal: usize },
    BusyHint,
}

fn experiment(
    input: &[Picture],
    lead_us: u64,
    mode: Mode,
    phase: Duration,
    costs: &[(Duration, Duration)],
    wait: Wait,
) -> Report {
    trial(input, lead_us, mode, phase, costs, wait, Recovery::Current)
}

fn trial(
    input: &[Picture],
    lead_us: u64,
    mode: Mode,
    phase: Duration,
    costs: &[(Duration, Duration)],
    wait: Wait,
    policy: Recovery,
) -> Report {
    let mut nudge = nudge::Nudge::default();
    let mut observed = Vec::new();
    let mut recovery = artemis_video::pacing::StallRecovery::default();
    let mut checks = 0;
    let mut trims = 0;
    let (_tx, rx) = crate::switch_channel(3).unwrap();
    let mut owner = Owner::new(&rx);
    owner.pacing = Pacing::LowLatency;
    let balanced = matches!(
        mode,
        Mode::Bounded | Mode::DisplayBounded | Mode::BalancedOverlap | Mode::DisplayBalancedOverlap
    );
    if balanced {
        owner.pacing = Pacing::Balanced;
    }
    let adaptive = matches!(mode, Mode::Adaptive | Mode::AdaptiveOverlap);
    if adaptive {
        owner.pacing = Pacing::Adaptive;
    }
    let mut early_calls = 0;
    let mut reserved = false;
    let overlap_decode = matches!(
        mode,
        Mode::DecodeOverlap
            | Mode::DisplayDecodeOverlap
            | Mode::BalancedOverlap
            | Mode::DisplayBalancedOverlap
            | Mode::PacedOverlap
            | Mode::DisplayPacedOverlap
    );
    if matches!(
        mode,
        Mode::Fresh | Mode::DisplayFresh | Mode::DecodeOverlap | Mode::DisplayDecodeOverlap
    ) {
        owner.pacing = Pacing::Extreme;
    }
    // The default Switch build uses a fixed Smooth reserve.
    let mut frames = FrameQueue::new(3, 60, owner.pacing)
        .with_adaptive_reserve(adaptive && policy != Recovery::Observe)
        .with_empty_reserve(true);
    let mut cursor = 0;
    let mut available = Duration::ZERO;
    let mut last = None;
    let mut latency = Vec::new();
    let mut gaps = Vec::new();

    let mut samples = std::collections::VecDeque::new();
    let mut next_sample = None;
    let mut windows = 0;
    let mut below = 0;
    let mut last_id = None;
    for _ in 0..input.len() * 8 {
        if cursor == input.len() && frames.newest().is_none() {
            break;
        }
        // Baseline begins preparation at picture_due. An experimental lead
        // overlaps acquisition only when a picture is already available.
        // Device service times belong to draw attempts, not source IDs.
        // Cycle only if a different policy submits more than the recording.
        let service = if costs.is_empty() {
            None
        } else {
            Some(costs[latency.len() % costs.len()])
        };
        let acquire = |id: usize| service.map_or(input[id].acquire, |s| s.0);
        let gate = owner.picture_due();
        let early = gate.saturating_sub(us(lead_us));
        let wake = if frames.newest().is_some() {
            early
        } else {
            owner.next.min(input[cursor].timing.decode_done)
        };
        let mut start = available.max(wake);
        let can_hint = last.is_some()
            && frames.newest().is_none()
            && (available <= input[cursor].timing.network_complete
                || (wait == Wait::BusyHint && available < input[cursor].timing.decode_done));
        // A start hint can only help an empty queue with retained geometry.
        if (mode == Mode::AdaptiveOverlap || overlap_decode) && !reserved && can_hint {
            let p = &input[cursor];
            if p.timing.network_complete <= start {
                start = start.max(available.max(p.timing.network_complete) + acquire(cursor));
                reserved = true;
            }
        }
        let mut drain = |q: &mut FrameQueue<usize>, now| {
            while cursor < input.len() && input[cursor].timing.decode_done <= now {
                let p = &input[cursor];
                q.push_with_arrival(cursor, p.timing.decode_done, Some(p.timing), p.arrival);
                cursor += 1;
            }
        };
        drain(&mut frames, start);
        let regular = !owner.empty_slot;
        let mut now = start;
        if !adaptive && start >= early {
            if let Some(&id) = frames.newest() {
                // An early reservation survives a return to the paced wait.
                if !reserved {
                    if start < gate {
                        // Fixed releases absorb the entire head start. The
                        // periodic stress checks submission indices, whereas
                        // OneMiss targets exactly one eligible acquisition.
                        if matches!(
                            wait,
                            Wait::FixedRelease
                                | Wait::Contended
                                | Wait::OneMiss { fixed: true, .. }
                        ) {
                            now = gate;
                        }
                        if (wait == Wait::Contended && latency.len() % 32 == 0)
                            || matches!(wait,Wait::OneMiss {ordinal,..} if ordinal==early_calls)
                        {
                            now += owner.period;
                        }
                        early_calls += 1;
                    }
                    now += acquire(id);
                }
                now = now.max(gate);
                // Sensitivity check with one buffer release per 60 Hz tick.
                if matches!(
                    mode,
                    Mode::Display
                        | Mode::DisplayBounded
                        | Mode::DisplayFresh
                        | Mode::DisplayBalancedOverlap
                        | Mode::DisplayPacedOverlap
                        | Mode::DisplayDecodeOverlap
                ) {
                    if let Some(time) = last {
                        let since: Duration = time + phase;
                        let next = owner.period
                            * ((since.as_nanos() / owner.period.as_nanos()) as u32 + 1)
                            - phase;
                        now = now.max(next);
                    }
                }
                drain(&mut frames, now);
            }
        }
        available = now;
        if !owner.draw_due(now, Platform::Switch, frames.newest().is_some()) {
            continue;
        }
        let choice = if policy == Recovery::Skip && balanced {
            let selected = frames.draw_recovering(now, None, &mut recovery);
            if selected.is_some() {
                checks += recovery.checked as usize;
                trims += recovery.corrected as usize;
            }
            selected
        } else {
            frames.draw(now, None)
        };
        if let Some((id, t)) = choice {
            assert!(now >= gate && now >= t.decode_done);
            assert!(last_id.is_none_or(|v| v < id));
            last_id = Some(id);
            let mut age =
                (!adaptive && regular).then(|| start.max(gate).saturating_sub(t.decode_done));
            if let Recovery::LowerBy(offset) = policy {
                // Only the difference between age and threshold enters recover_phase.
                // Shift that input so the normal selection and minimum interval still apply.
                assert!(offset <= owner.pacing.policy().phase_threshold(true));
                age = age.map(|a| a + offset);
            }
            let bounded = matches!(owner.pacing, Pacing::LowLatency | Pacing::Balanced);
            if let Recovery::Gradual {
                step,
                measured,
                supplement,
            } = policy
            {
                assert!(balanced && bounded);
                let action = nudge.advance(now, age, step, measured);
                let deadline = owner.next;
                owner.finish_selection(
                    now,
                    if !supplement && action.is_some() {
                        None
                    } else {
                        age
                    },
                    bounded,
                );
                // Compare a replacement with a supplement. Never stack two advances.
                if let Some(delta) = action {
                    owner.next = owner
                        .next
                        .min(deadline.saturating_sub(delta))
                        .max(now + owner.period * 3 / 4);
                }
            } else {
                owner.finish_selection(now, age, bounded);
            }
            // Test-only counterfactual. A late regular selection can otherwise
            // leave the next occupied slot only a few milliseconds away.
            if mode == Mode::Guard {
                owner.next = owner.next.max(now + owner.period - owner.period / 2);
            }
            // Test 2 mean CPU render time. Report submission, not scanout.
            available = now + service.map_or(us(284), |s| s.1);
            if adaptive && !reserved {
                available += acquire(id);
            }
            reserved = false;
            latency.push((available - t.network_complete).as_secs_f64() * 1000.);
            study::shown(id, available);
            if let Some(prev) = last {
                let dt: Duration = available - prev;
                gaps.push(dt.as_secs_f64() * 1000.);
                if policy == Recovery::Observe {
                    observed.push((id, *latency.last().unwrap(), *gaps.last().unwrap()));
                }
            }
            // Approximate the live HUD with exact 250 ms ticks. A sample
            // excludes the left edge and includes the right edge.
            let tick = next_sample.get_or_insert(available + us(1_000_000));
            samples.push_back(available);
            while *tick <= available {
                while samples.front().is_some_and(|&t| t + us(1_000_000) <= *tick) {
                    samples.pop_front();
                }
                let count = samples.len() - usize::from(available > *tick);
                below += usize::from(count < 59);
                windows += 1;
                *tick += us(250_000);
            }
            last = Some(available);
        }
    }
    let q = frames.stats();
    assert_eq!(q.selected + q.skipped + q.overflow, input.len() as u64);
    let short = gaps.iter().filter(|&&g| g < 1000. / 120.).count();
    let long = gaps.iter().filter(|&&g| g > 25.).count();
    let gaps = Distribution::summarize(gaps);

    assert!(gaps.min > 0.);
    Report {
        observed,
        dips: 100. * below as f64 / windows.max(1) as f64,
        short,
        long,
        early_calls,
        checks,
        trims,
        q,
        delay: Distribution::summarize(latency),
        gaps,
        fps: 1000. / gaps.mean,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Current,
    Overlap,
    Guard,
    NoWait,
    Bounded,
    BalancedOverlap,
    DisplayBalancedOverlap,
    Adaptive,
    AdaptiveOverlap,
    Display,
    DisplayBounded,
    Fresh,
    DisplayFresh,
    DecodeOverlap,
    DisplayDecodeOverlap,
    PacedOverlap,
    DisplayPacedOverlap,
}

// Mean of per-run summaries. Keep the extreme gaps across all seeds.
fn measure(scene: Scene, lead_us: u64, mode: Mode) {
    let mut summary = [0.; 14];
    let mut worst = 0f64;
    let mut shortest = f64::INFINITY;
    for seed in SEEDS {
        let mut input = pictures(seed, scene);
        if mode == Mode::NoWait {
            for p in &mut input {
                p.acquire = Duration::ZERO;
            }
        }
        let late = input
            .iter()
            .filter(|p| matches!(p.arrival, Arrival::FirstPacketLate | Arrival::AssemblyLate))
            .count();
        let r = replay(&input, lead_us, mode, us((seed as u64 * 7919) % 16667));
        // Adaptive retains a reserve that can overflow on injected bursts.
        // Require the shared preparation path to stay within the old count.
        if scene == Scene::Stalls && matches!(mode, Mode::Adaptive | Mode::AdaptiveOverlap) {
            if mode == Mode::AdaptiveOverlap {
                let base = replay(
                    &input,
                    lead_us,
                    Mode::Adaptive,
                    us((seed as u64 * 7919) % 16667),
                );
                println!(
                    "stall overflow seed={seed} before={} after={}",
                    base.q.overflow, r.q.overflow
                );
                assert!(r.q.overflow <= base.q.overflow);
            }
        } else {
            assert_eq!(r.q.overflow, 0);
        }
        if mode == Mode::Fresh {
            assert!(r.delay.mean < 5.);
            if scene == Scene::Clean60 {
                assert!(r.delay.p99 < 4.);
            }
        }
        if matches!(
            mode,
            Mode::Bounded
                | Mode::DisplayBounded
                | Mode::BalancedOverlap
                | Mode::DisplayBalancedOverlap
        ) {
            assert!(r.gaps.min >= 12.499);
            if matches!(scene, Scene::Test2 | Scene::Jitter60) {
                let display = matches!(mode, Mode::DisplayBounded | Mode::DisplayBalancedOverlap);
                let (mean_limit, tail_limit) = if display { (32., 45.) } else { (25., 45.) };
                assert!(
                    r.delay.mean < mean_limit && r.delay.p99 < tail_limit,
                    "{scene:?} {mode:?} {seed} {:?}",
                    r.delay
                );
                assert!(r.fps > if scene == Scene::Jitter60 { 57. } else { 56. });
            }
        }
        // The former Balanced budget now belongs to Low Latency.
        if matches!(
            mode,
            Mode::Current | Mode::PacedOverlap | Mode::Display | Mode::DisplayPacedOverlap
        ) {
            assert!(r.gaps.min >= 12.499);
            if matches!(scene, Scene::Test2 | Scene::Jitter60) {
                assert!(r.delay.mean < 17. && r.delay.p99 < 27.);
                assert!(r.fps > if scene == Scene::Jitter60 { 57. } else { 56. });
            }
        }
        if mode == Mode::Guard {
            assert_eq!(r.short, 0);
        }
        let q = r.q;
        let a = q.recoveries;
        let runs = a.within_2_ms + a.within_5_ms + a.later;
        let ls = q.skip_timing.first + q.skip_timing.assembly;
        assert_eq!(
            q.skipped + q.overflow,
            ls + q.skip_timing.on_time + q.skip_timing.unknown
        );
        if scene == Scene::Clean60 {
            assert_eq!(q.skipped, 0);
            assert!(r.gaps.max < 21.);
        }
        if scene == Scene::Sparse {
            assert!(r.gaps.max > 450.);
        }
        if scene == Scene::Stalls {
            assert!(r.gaps.max > 65.);
        }
        worst = worst.max(r.gaps.max);
        shortest = shortest.min(r.gaps.min);
        for (avg, v) in summary.iter_mut().zip([
            r.fps,
            q.skipped as f64,
            late as f64,
            ls as f64,
            q.empty as f64,
            runs as f64,
            a.quick_runs as f64,
            a.received_by_first as f64,
            r.delay.mean,
            r.delay.p99,
            r.gaps.mean,
            r.gaps.p99,
            r.short as f64,
            r.long as f64,
        ]) {
            *avg += v / SEEDS.len() as f64;
        }
    }
    let [fps, skips, late, late_skips, empty, runs, quick, received, mean, p99, gap, gap99, short, long] =
        summary;
    if scene == Scene::Test2 && mode == Mode::Current {
        // Verify the stimulus, not a permanent lower bound on skipped frames.
        assert!((280.0..340.0).contains(&late));
        assert!(fps > 52. && mean < 17. && p99 < 27. && gap99 < 48.);
    }
    println!(
        "{scene:?} {mode:?} lead={lead_us}us fps={fps:.2} skips={skips:.1} \
        delay={mean:.2}/{p99:.2} gap={gap:.2}/{gap99:.2} min={shortest:.2} worst={worst:.2} \
        short={short:.1} long={long:.1} late={late:.1} late_skips={late_skips:.1} empty={empty:.1} runs={runs:.1} \
        quick={quick:.1} received={received:.1}"
    );
}

#[test]
fn switch_profile_replay() {
    let lead = std::env::var("ARTEMIS_REPLAY_LEAD_US")
        .ok()
        .filter(|s| !s.is_empty())
        .map_or(5000, |s| s.parse::<u64>().expect("numeric lead"));
    assert!(lead <= 8000);
    for scene in [
        Scene::Clean60,
        Scene::Jitter60,
        Scene::Test2,
        Scene::Stalls,
        Scene::Sparse,
    ] {
        measure(scene, 0, Mode::Current);
        measure(scene, 0, Mode::PacedOverlap);
        measure(scene, 0, Mode::Bounded);
        measure(scene, 0, Mode::BalancedOverlap);
        measure(scene, 0, Mode::Adaptive);
        measure(scene, 0, Mode::AdaptiveOverlap);
        measure(scene, 0, Mode::Fresh);
        measure(scene, 0, Mode::DecodeOverlap);
        if scene != Scene::Clean60 {
            measure(scene, 0, Mode::Display);
            measure(scene, 0, Mode::DisplayPacedOverlap);
            measure(scene, 0, Mode::DisplayBounded);
            measure(scene, 0, Mode::DisplayBalancedOverlap);
            measure(scene, 0, Mode::DisplayFresh);
            measure(scene, 0, Mode::DisplayDecodeOverlap);
        }
        if lead > 0 {
            measure(scene, lead, Mode::Overlap);
            measure(scene, lead, Mode::Guard);
        }
        if scene == Scene::Test2 {
            measure(scene, 0, Mode::NoWait);
        }
    }
}

// Count fresh refreshes separately from submissions. Interval zero leaves
// compositor policy unspecified, so bracket it with FIFO and latest-ready.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DisplayPolicy {
    Double,
    TripleFifo,
    TripleLatest,
}

fn extreme_display(
    input: &[Picture],
    phase: Duration,
    policy: DisplayPolicy,
    gpu: Duration,
) -> [f64; 8] {
    use std::collections::VecDeque;
    let (_tx, rx) = crate::switch_channel(3).unwrap();
    let mut owner = Owner::new(&rx);
    owner.pacing = Pacing::Extreme;
    let mut frames = FrameQueue::new(3, 60, owner.pacing);
    let mut pending = VecDeque::<(usize, Duration)>::new();
    let mut visible = Vec::<(usize, Duration)>::new();
    let mut tick = phase;
    let mut available = Duration::ZERO;
    let mut gpu_free = Duration::ZERO;
    let mut cursor = 0;
    let mut submitted = 0;
    let mut replaced = 0;
    let mut submit_delay = Vec::new();
    let capacity = if policy == DisplayPolicy::Double {
        1
    } else {
        2
    };
    while cursor < input.len() || !pending.is_empty() {
        // The current scanout occupies one buffer. A free target can be
        // reserved during decode. Display waits are modeled by ticks here,
        // so don't add the random acquisition stalls a second time.
        let at = if cursor == input.len() || pending.len() == capacity {
            tick
        } else {
            let t = input[cursor].timing;
            let start = if submitted > 0 && available <= t.network_complete {
                t.network_complete
            } else {
                available.max(t.decode_done)
            };
            (start + us(200)).max(t.decode_done)
        };
        if tick <= at {
            let mut next = None;
            while pending.front().is_some_and(|p| p.1 <= tick) {
                if next.is_some() {
                    replaced += 1;
                }
                next = pending.pop_front();
                if policy != DisplayPolicy::TripleLatest {
                    break;
                }
            }
            if let Some((id, _)) = next {
                visible.push((id, tick));
            }
            if pending.len() == capacity || at == tick {
                available = available.max(tick);
            }
            tick += owner.period;
            continue;
        }
        while cursor < input.len() && input[cursor].timing.decode_done <= at {
            let p = &input[cursor];
            frames.push_with_arrival(cursor, p.timing.decode_done, Some(p.timing), p.arrival);
            cursor += 1;
        }
        assert!(owner.draw_due(at, Platform::Switch, true));
        let (id, t) = frames.draw(at, None).unwrap();
        owner.finish_selection(at, None, false);
        available = at + us(284);
        gpu_free = gpu_free.max(available) + gpu;
        pending.push_back((id, gpu_free));
        submitted += 1;
        submit_delay.push((available - t.network_complete).as_secs_f64() * 1000.);
    }
    let q = frames.stats();
    assert_eq!(q.selected + q.skipped + q.overflow, input.len() as u64);
    assert_eq!(visible.len() + replaced, submitted);
    assert!(visible
        .windows(2)
        .all(|p| p[0].0 < p[1].0 && p[1].1 - p[0].1 >= owner.period));
    let gaps = Distribution::summarize(
        visible
            .windows(2)
            .map(|p| (p[1].1 - p[0].1).as_secs_f64() * 1000.)
            .collect::<Vec<_>>(),
    );
    let age = Distribution::summarize(
        visible
            .iter()
            .map(|&(id, when)| (when - input[id].timing.network_complete).as_secs_f64() * 1000.)
            .collect::<Vec<_>>(),
    );
    let pipe = Distribution::summarize(submit_delay);
    [
        1000. / gaps.mean,
        age.mean,
        age.p99,
        gaps.mean,
        gaps.p99,
        pipe.mean,
        pipe.p99,
        replaced as f64,
    ]
}

#[test]
fn switch_profile_replay_extreme_display() {
    for scene in [
        Scene::Clean60,
        Scene::Jitter60,
        Scene::Test2,
        Scene::Stalls,
        Scene::Sparse,
    ] {
        for gpu in [500, 2500] {
            for policy in [
                DisplayPolicy::Double,
                DisplayPolicy::TripleFifo,
                DisplayPolicy::TripleLatest,
            ] {
                let mut mean = [0.; 8];
                for seed in SEEDS {
                    let input = pictures(seed, scene);
                    for phase in 0..8 {
                        let result =
                            extreme_display(&input, us(phase * 16667 / 8), policy, us(gpu));
                        for (v, x) in mean.iter_mut().zip(result) {
                            *v += x / (8 * SEEDS.len()) as f64;
                        }
                    }
                }
                println!("scan {scene:?} gpu={gpu} {policy:?} fps={:.2} age={:.2}/{:.2} gap={:.2}/{:.2} submit={:.2}/{:.2} replaced={:.1}", mean[0],mean[1],mean[2],mean[3],mean[4],mean[5],mean[6],mean[7]);
            }
        }
    }
}
