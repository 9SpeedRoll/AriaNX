//! Fixed-refresh experiments: the current owner timer against selection tied to
//! the panel's refresh, one picture per refresh with a spare, and a 30 fps
//! rhythm taken from stream times. A model, not the device: a two-image FIFO
//! swapchain, one flip per refresh, and acquisition blocked until the queued
//! image flips. Run with:
//! cargo test --release -p artemis-playback --features ffmpeg --lib
//! vsync_study -- --ignored --nocapture --test-threads=1
use super::*;
use std::vec::Vec;

mod combos;
mod fast;
mod floor;
mod hitches;
mod queue_wait;
mod rates;

/// Submission to the latest point that still makes a flip.
const LATCH: u64 = 1000;
const RENDER: u64 = 284;
const PHASES: u64 = 16;

#[derive(Clone, Copy)]
struct Pic {
    received: u64,
    decoded: u64,
    rtp: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Policy {
    /// The shipped owner and queue.
    Timer(Pacing),
    /// The shipped timer running at the panel's period.
    Matched(Pacing),
    /// The shipped timer ticking this long before each refresh.
    Anchored(Pacing, u64),
    /// Take the newest picture this long before each refresh.
    Locked(u64),
    /// A refresh per picture. The spare is returned after 300 ms.
    Slots,
    /// Keep the spare while late pictures recur.
    SlotsNeeded,
    /// Space pictures by their stream times, waiting one refresh at most.
    Rhythm,
    /// Rhythm, returning the waited refresh once 32 pictures had it to spare.
    RhythmReturns,
}

struct Screen {
    phase: f64,
    period: f64,
}

impl Screen {
    /// Score the same complete refresh slots in every policy and the bound.
    fn window(&self, input: &[Pic]) -> impl Iterator<Item = u64> + '_ {
        let start = input[0].received + 2_000_000;
        let end = input.last().unwrap().received;
        (0..)
            .map(|k| self.at(k))
            .take_while(move |&t| t <= end)
            .filter(move |&t| t >= start)
    }

    fn at(&self, k: u64) -> u64 {
        (self.phase + k as f64 * self.period).round() as u64
    }
    /// First refresh at or after `t`.
    fn after(&self, t: u64) -> u64 {
        ((t as f64 - self.phase) / self.period).ceil().max(0.) as u64
    }
}

/// Picture index and the refresh that first shows it.
type Shown = Vec<(usize, u64)>;

// Credit queues may accept an existing decoder wake only after an empty
// tick. Deliberate cadence holds still wait for the regular clock.
fn timer_wake(owner: &Owner, q: &FrameQueue<usize>, next: Option<Duration>) -> Duration {
    if owner.pacing.policy().uses_credit() && !owner.empty_slot {
        owner.next
    } else if q.newest().is_some() {
        owner.picture_due()
    } else {
        next.map_or(owner.next, |n| n.min(owner.next))
    }
}

fn timer_due(owner: &mut Owner, q: &FrameQueue<usize>, now: Duration) -> bool {
    let queued = q.newest().is_some();
    if owner.pacing.policy().uses_credit() {
        owner.smooth_due(now, queued, q.can_reuse_empty_tick(now))
    } else {
        owner.draw_due(now, Platform::Switch, queued)
    }
}

fn timer(
    input: &[Pic],
    screen: &Screen,
    pacing: Pacing,
    matched: bool,
    lead: Option<u64>,
) -> Shown {
    let (_tx, rx) = crate::switch_channel(3).unwrap();
    let mut owner = Owner::new(&rx);
    owner.pacing = pacing;
    if matched {
        owner.period = Duration::from_secs_f64(screen.period / 1e6);
    }
    let credit = pacing.policy().uses_credit();
    let mut q = FrameQueue::new(3, 60, pacing)
        .with_adaptive_reserve(credit)
        .with_steady_low_latency(true)
        .with_empty_reserve(true);
    let (mut cursor, mut free) = (0, 0u64);
    let mut shown = Shown::new();
    let end = input.last().unwrap().decoded + 1_000_000;
    let mut now = Duration::ZERO;
    while cursor < input.len() || q.newest().is_some() {
        let next = input.get(cursor).map(|p| us(p.decoded));
        let wake = timer_wake(&owner, &q, next);
        now = wake.max(us(free)).max(now + us(u64::from(wake <= now)));
        if now > us(end) {
            break;
        }
        while cursor < input.len() && us(input[cursor].decoded) <= now {
            let p = input[cursor];
            let timing = FrameTiming {
                network_complete: us(p.received),
                decode_done: us(p.decoded),
            };
            q.push_stamped(
                cursor,
                us(p.decoded),
                Some(timing),
                Arrival::Unknown,
                Some(p.rtp),
            );
            cursor += 1;
        }
        let regular = !owner.empty_slot;
        // Keep the next tick on the refresh grid.
        let anchor = |owner: &mut Owner| {
            if let Some(lead) = lead {
                let after = now.as_micros() as u64 + lead + screen.period as u64 / 2;
                owner.next = us(screen.at(screen.after(after)) - lead);
            }
        };
        if !timer_due(&mut owner, &q, now) {
            continue;
        }
        anchor(&mut owner);
        let Some((id, t)) = q.draw(now, None) else {
            continue;
        };
        if regular && !credit {
            owner.finish_selection(now, Some(now - t.decode_done), true);
            anchor(&mut owner);
        }
        let k = screen.after(now.as_micros() as u64 + RENDER + LATCH);
        let k = shown.last().map_or(k, |&(_, last)| k.max(last + 1));
        shown.push((id, k));
        free = screen.at(k);
    }
    shown
}

fn locked(input: &[Pic], screen: &Screen, lead: u64) -> Shown {
    let mut shown = Shown::new();
    let mut cursor = 0;
    let mut k = screen.after(input[0].decoded);
    while cursor < input.len() {
        let flip = screen.at(k);
        let decide = flip.saturating_sub(lead);
        let cutoff = flip - LATCH - RENDER;
        let ready = |from: usize, t: u64| from + input[from..].partition_point(|p| p.decoded <= t);
        let mut upto = ready(cursor, decide);
        // Nothing at the decision: still take one that can make this flip.
        if upto == cursor && input[cursor].decoded <= cutoff {
            upto = cursor + 1;
        }
        if upto > cursor {
            shown.push((upto - 1, k));
            cursor = upto;
        }
        k += 1;
    }
    shown
}

fn planned(input: &[Pic], screen: &Screen, policy: Policy) -> Shown {
    let mut shown = Shown::new();
    // When the latest planned picture is handed to the swapchain.
    let mut released = 0;
    let mut unused_since = None;
    let mut uses = [None::<u64>; 2];
    let half = (screen.period / 2.) as u64;
    let mut tight = 0u32;
    for (id, p) in input.iter().enumerate() {
        let earliest = screen.after(p.decoded + LATCH + RENDER);
        let Some(&(prev, last)) = shown.last() else {
            shown.push((id, earliest));
            released = p.decoded.max(screen.at(earliest) - half);
            continue;
        };
        let mut slot = earliest.max(last + 1);
        // Only a picture still waiting for release can be replaced.
        let waiting = p.decoded < released;
        let mut replace = false;
        if matches!(policy, Policy::Rhythm | Policy::RhythmReturns) {
            let ticks = input[id].rtp.wrapping_sub(input[prev].rtp);
            let want = last + (f64::from(ticks) * 100. / 9. / screen.period).round() as u64;
            slot = want.clamp(earliest, earliest + 1).max(last + 1);
            tight = if want <= earliest {
                32
            } else {
                tight.saturating_sub(1)
            };
            if policy == Policy::RhythmReturns && tight == 0 {
                slot = earliest.max(last + 1);
            }
            if slot > earliest + 1 && waiting {
                replace = true;
            }
        } else if slot >= earliest + 2 {
            replace = waiting;
        } else if slot == earliest {
            // A late picture used, or lacked, the spare.
            if slot > last + 1 && slot - last <= 6 {
                if uses[1].is_none_or(|t| p.decoded - t >= 300_000) {
                    uses = [uses[1], Some(p.decoded)];
                }
            }
            unused_since = None;
        } else {
            let ahead = screen.at(slot - 1).saturating_sub(LATCH + p.decoded);
            let recurring = matches!(uses, [Some(a), Some(b)]
                if b - a < 3_000_000 && p.decoded - b < 3_000_000);
            let needed = policy == Policy::SlotsNeeded && recurring && ahead < 1500;
            let since = *unused_since.get_or_insert(p.decoded);
            if needed {
                unused_since = Some(p.decoded);
            } else if p.decoded - since >= 300_000 && waiting {
                replace = true;
                unused_since = None;
            }
        }
        if replace {
            shown.pop();
            slot = last;
        }
        shown.push((id, slot));
        released = p.decoded.max(screen.at(slot) - half);
    }
    shown
}

fn show(input: &[Pic], screen: &Screen, policy: Policy) -> Shown {
    match policy {
        Policy::Timer(pacing) => timer(input, screen, pacing, false, None),
        Policy::Matched(pacing) => timer(input, screen, pacing, true, None),
        Policy::Anchored(pacing, lead) => timer(input, screen, pacing, true, Some(lead)),
        Policy::Locked(lead) => locked(input, screen, lead),
        _ => planned(input, screen, policy),
    }
}

#[derive(Default)]
struct Sums {
    delay: Vec<f64>,
    gap: Vec<f64>,
    stall_delay: Vec<f64>,
    stall_gap: Vec<f64>,
    uneven: u64,
    dropped: u64,
    pictures: u64,
    seconds: f64,
}

/// `every` is the source interval in refreshes. `stalls` marks pictures within
/// a second of an injected stall, reported on their own.
fn score(s: &mut Sums, input: &[Pic], screen: &Screen, shown: &Shown, stalls: bool) {
    let start = input[0].received + 2_000_000;
    let mut prev: Option<(usize, u64)> = None;
    for &(id, k) in shown {
        let p = input[id];
        if p.received < start {
            prev = Some((id, k));
            continue;
        }
        let stalled = stalls && (p.received % 4_000_000) < 1_000_000;
        let visible = screen.at(k);
        let delay = (visible - p.received) as f64 / 1000.;
        if stalled {
            s.stall_delay.push(delay)
        } else {
            s.delay.push(delay)
        }
        if let Some((was, at)) = prev {
            let gap = (visible - screen.at(at)) as f64 / 1000.;
            if stalled {
                s.stall_gap.push(gap);
            } else {
                s.gap.push(gap);
                let ticks = input[id].rtp.wrapping_sub(input[was].rtp);
                let want = (f64::from(ticks) * 100. / 9. / screen.period).round() as u64;
                s.uneven += u64::from(k - at != want.max(1));
            }
            s.dropped += (id - was - 1) as u64;
            s.pictures += (id - was) as u64;
            s.seconds += gap / 1000.;
        }
        prev = Some((id, k));
    }
}

fn run(name: &str, sources: &[Vec<Pic>], hz: f64, policy: Policy, stalls: bool) {
    let period = 1e6 / hz;
    let mut s = Sums::default();
    for input in sources {
        for phase in 0..PHASES {
            let screen = Screen {
                phase: phase as f64 * period / PHASES as f64,
                period,
            };
            let shown = show(input, &screen, policy);
            assert!(shown.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
            assert!(shown
                .iter()
                .all(|&(id, k)| screen.at(k) >= input[id].decoded + LATCH));
            score(&mut s, input, &screen, &shown, stalls);
        }
    }
    let d = Distribution::summarize(s.delay);
    let g = Distribution::summarize(s.gap);
    let mut tail = std::string::String::new();
    if !s.stall_delay.is_empty() {
        let d = Distribution::summarize(s.stall_delay);
        let g = Distribution::summarize(s.stall_gap);
        tail = std::format!(
            " | stall {:.2}/{:.2} gap {:.2}/{:.2}",
            d.mean,
            d.p99,
            g.mean,
            g.p99
        );
    }
    println!(
        "{name}|{hz}|{policy:?}|delay {:.2}/{:.2}|gap {:.2}/{:.2}|uneven/min {:.1}|dropped/min {:.1}{tail}",
        d.mean,
        d.p99,
        g.mean,
        g.p99,
        s.uneven as f64 * 60. / s.seconds,
        s.dropped as f64 * 60. / s.seconds,
    );
}

#[derive(Clone, Copy, Debug)]
enum Net {
    Clean,
    Jitter,
    /// The delay mixture used by the older replay: 6% +18 ms, 14% +6.5 ms.
    Spiky,
    /// An 80 ms stall every four seconds over mild jitter.
    Stalls,
}

fn source(fps: f64, seconds: u64, net: Net, mut seed: u32) -> Vec<Pic> {
    let mut random = |limit: u64| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (u64::from(seed) * limit) >> 32
    };
    let (mut complete, mut decoded) = (0, 0);
    (0..(fps * seconds as f64) as u64)
        .map(|i| {
            let sent = 5000 + (i as f64 * 1e6 / fps) as u64;
            let late = match net {
                Net::Clean => random(500),
                Net::Jitter => random(3000),
                Net::Spiky => {
                    random(2500)
                        + match random(100) {
                            0..=5 => 18000,
                            6..=19 => 6500,
                            _ => 0,
                        }
                }
                Net::Stalls => random(2500),
            };
            let mut arrive = sent + late;
            if matches!(net, Net::Stalls) && arrive % 4_000_000 < 80_000 && arrive > 1_000_000 {
                arrive = arrive / 4_000_000 * 4_000_000 + 80_000;
            }
            complete = complete.max(arrive);
            decoded = complete.max(decoded) + 1986 + random(1121);
            Pic {
                received: complete,
                decoded,
                rtp: ((sent * 9 + 50) / 100) as u32,
            }
        })
        .collect()
}

/// Console captures: submitted, decoded, stream time and frame number.
fn capture(text: &str) -> Vec<Vec<Pic>> {
    let mut v = text.split_whitespace().map(|s| s.parse::<u64>().unwrap());
    let mut runs = Vec::new();
    while let Some(n) = v.next() {
        let mut first = None;
        runs.push(
            (0..n)
                .map(|_| {
                    let (received, decoded) = (v.next().unwrap(), v.next().unwrap());
                    let start = *first.get_or_insert(received - 5000);
                    let rtp = v.next().unwrap() as u32;
                    v.next();
                    Pic {
                        received: received - start,
                        decoded: decoded - start,
                        rtp,
                    }
                })
                .collect(),
        );
    }
    runs
}

fn seeds(fps: f64, net: Net) -> Vec<Vec<Pic>> {
    SEEDS.map(|seed| source(fps, 60, net, seed)).into()
}

const RATES: [f64; 3] = [59.94, 60.0, 60.05];

#[test]
#[ignore = "prints a comparison table"]
fn vsync_study_60() {
    use Policy::*;
    let inputs = [
        ("clean", seeds(60., Net::Clean), false),
        ("jitter", seeds(60., Net::Jitter), false),
        ("spiky", seeds(60., Net::Spiky), false),
        ("stalls", seeds(60., Net::Stalls), true),
        ("clean12", capture(include_str!("clean12.capture")), false),
        (
            "overrun30",
            capture(include_str!("overrun30.capture")),
            false,
        ),
    ];
    for (name, input, stalls) in &inputs {
        for hz in RATES {
            for policy in [
                Timer(Pacing::LowLatency),
                Timer(Pacing::Balanced),
                Timer(Pacing::Adaptive),
                Matched(Pacing::LowLatency),
                Matched(Pacing::Balanced),
                Anchored(Pacing::LowLatency, 2000),
                Anchored(Pacing::LowLatency, 4000),
                Anchored(Pacing::Balanced, 4000),
                Locked(4000),
                Slots,
                SlotsNeeded,
            ] {
                run(name, input, hz, policy, *stalls);
            }
        }
    }
}

#[test]
#[ignore = "prints a comparison table"]
fn vsync_study_30() {
    use Policy::*;
    for (name, net) in [
        ("clean30", Net::Clean),
        ("jitter30", Net::Jitter),
        ("spiky30", Net::Spiky),
    ] {
        let input = seeds(30., net);
        for hz in RATES {
            for policy in [
                Timer(Pacing::LowLatency),
                Timer(Pacing::Balanced),
                Timer(Pacing::Adaptive),
                Locked(2000),
                Slots,
                Rhythm,
                RhythmReturns,
            ] {
                run(name, &input, hz, policy, false);
            }
        }
    }
}
