//! Seeded 60 FPS streams under adverse conditions, in the capture text format.
//!
//! The healthy and overrun shapes follow console captures from one host at 12.5
//! and 30 Mbps. The rest are stress cases that have not been measured on a
//! console, so compare presets within them rather than reading their numbers
//! as predictions.
use std::{fmt::Write, string::String, vec::Vec};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Condition {
    /// A link without loss: uneven by some milliseconds, now and then by more.
    Healthy,
    /// Offered more than it carries: delay builds, then pictures are lost.
    Overrun,
    /// Weak signal: short losses and retransmission pauses without a queue.
    WeakSignal,
    /// Radio power saving or aggregation hands pictures over in clumps.
    Clumped,
    /// A long route whose delay wanders by tens of milliseconds, as on mobile.
    Wandering,
    /// The host itself misses captures while the link is fine.
    HostHitches,
    /// The console's decoder is sometimes slow while the link is fine.
    SlowDecode,
}

impl Condition {
    #[cfg(all(feature = "ffmpeg", not(target_os = "horizon")))]
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Healthy => "GenHealthy",
            Self::Overrun => "GenOverrun",
            Self::WeakSignal => "GenWeakSignal",
            Self::Clumped => "GenClumped",
            Self::Wandering => "GenWandering",
            Self::HostHitches => "GenHostHitches",
            Self::SlowDecode => "GenSlowDecode",
        }
    }

    pub(super) const ALL: [Self; 7] = [
        Self::Healthy,
        Self::Overrun,
        Self::WeakSignal,
        Self::Clumped,
        Self::Wandering,
        Self::HostHitches,
        Self::SlowDecode,
    ];
}

/// xorshift64, so every run of a seed is the same stream.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit.max(1)
    }
    fn between(&mut self, low: u64, high: u64) -> u64 {
        low + self.below(high - low)
    }
    fn chance(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }
}

const PERIOD_US: u64 = 16_667;

/// One recorded window of `seconds`: a count, then a line per delivered picture
/// of "submitted_us decoded_us rtp number".
pub(super) fn stream(condition: Condition, seed: u64, seconds: u64) -> String {
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut rows = Vec::new();
    let (mut arrived, mut decoded) = (0u64, 0u64);
    // Pictures left in the current episode, and its size.
    let (mut episode, mut length, mut size) = (0u64, 0u64, 0u64);
    let mut next = random.between(240, 600);
    let mut route = 20_000u64;
    let mut slot = 0u64;
    for number in 0..seconds * 60 {
        slot += 1;
        if condition == Condition::HostHitches && random.chance(90) {
            slot += random.between(1, 6);
        }
        let sent = slot * PERIOD_US;
        let mut delay = 4_000 + random.below(14_000);
        if random.chance(10) {
            delay += random.below(25_000);
        }
        if random.chance(150) {
            delay += random.between(30_000, 60_000);
        }
        let mut decode = 2_000 + random.below(1_200);
        let mut lost = false;
        if condition == Condition::Overrun {
            // The link stays part full between drops.
            delay += random.between(10_000, 60_000);
        }
        if episode == 0 && number >= next {
            (length, size) = match condition {
                // A queue fills, stays full for a second or two, then drops.
                Condition::Overrun => (random.between(90, 150), random.between(25, 60)),
                Condition::WeakSignal => (random.between(3, 8), random.between(1, 5)),
                _ => (0, 0),
            };
            episode = length + size;
            next = number
                + episode
                + match condition {
                    Condition::Overrun => random.between(600, 1_200),
                    _ => random.between(60, 240),
                };
        }
        if episode > 0 {
            let done = length + size - episode;
            match condition {
                Condition::Overrun if done < length => delay += 420_000 * (done + 1).min(40) / 40,
                Condition::WeakSignal if done < length => {
                    delay += random.between(20_000, 70_000);
                }
                _ => lost = true,
            }
            episode -= 1;
        }
        match condition {
            Condition::Clumped => {
                // Delivered at the next multiple of 50 ms.
                let due = sent + delay;
                delay += due.next_multiple_of(50_000) - due;
            }
            Condition::Wandering => {
                route = (route + random.below(6_001)).saturating_sub(3_000);
                route = route.clamp(5_000, 90_000);
                delay += route + random.below(8_000);
            }
            Condition::SlowDecode if random.chance(40) => {
                decode += random.between(8_000, 30_000);
            }
            _ => {}
        }
        if lost {
            continue;
        }
        // A link delivers in order.
        arrived = (5_000 + sent + delay).max(arrived + 200);
        decoded = arrived.max(decoded) + decode;
        rows.push((arrived, decoded, slot as u32 * 1500, number));
    }
    let mut out = String::new();
    let _ = writeln!(out, "{}", rows.len());
    for (submitted, decoded, rtp, number) in rows {
        let _ = writeln!(out, "{submitted} {decoded} {rtp} {number}");
    }
    out
}

#[cfg(all(feature = "ffmpeg", not(target_os = "horizon")))]
/// Stalls in drawing, on top of any stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Render {
    /// The costs a console shows when nothing is wrong.
    Normal,
    /// The display holds its buffer for most of a refresh now and then.
    LateBuffer,
    /// The whole draw stops for 40 to 100 ms every few seconds.
    Hitch,
    /// A second of slow drawing at a time, as with a busy GPU.
    BusyGpu,
}

#[cfg(all(feature = "ffmpeg", not(target_os = "horizon")))]
impl Render {
    pub(super) const ALL: [Self; 4] = [Self::Normal, Self::LateBuffer, Self::Hitch, Self::BusyGpu];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Normal => "RenderNormal",
            Self::LateBuffer => "RenderLateBuffer",
            Self::Hitch => "RenderHitch",
            Self::BusyGpu => "RenderBusyGpu",
        }
    }

    /// (buffer wait, time to submit) in microseconds, one per drawn picture.
    pub(super) fn costs(self, seed: u64, pictures: usize) -> Vec<(u64, u64)> {
        let mut random = Random(seed.wrapping_mul(0x2545_f491_4f6c_dd1d) | 1);
        let mut busy = 0;
        (0..pictures)
            .map(|_| {
                let mut wait = 140 + random.below(60);
                let mut submit = 200 + random.below(120);
                match self {
                    Self::Normal => {}
                    Self::LateBuffer => {
                        if random.chance(12) {
                            wait += random.between(6_000, 14_000);
                        }
                    }
                    Self::Hitch => {
                        if random.chance(240) {
                            submit += random.between(40_000, 100_000);
                        }
                    }
                    Self::BusyGpu => {
                        if busy == 0 && random.chance(300) {
                            busy = 60;
                        }
                        if busy > 0 {
                            busy -= 1;
                            submit += random.between(8_000, 18_000);
                        }
                    }
                }
                (wait, submit)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Median and 95th percentile delay in ms over the quickest delivery of
    /// each window, and the share of pictures lost.
    fn shape(text: &str) -> (f64, f64, f64) {
        let mut v = text.split_whitespace().map(|s| s.parse::<i64>().unwrap());
        let (mut late, mut lost, mut sent) = (Vec::new(), 0, 0);
        while let Some(n) = v.next() {
            let rows: Vec<[i64; 4]> = (0..n)
                .map(|_| std::array::from_fn(|_| v.next().unwrap()))
                .collect();
            let offset = |r: &[i64; 4]| r[0] - (r[2] - rows[0][2]) * 100 / 9;
            let base = rows.iter().map(&offset).min().unwrap();
            late.extend(rows.iter().map(|r| offset(r) - base));
            let numbers = rows[rows.len() - 1][3] - rows[0][3] + 1;
            sent += numbers;
            lost += numbers - n;
        }
        late.sort_unstable();
        let at = |p: usize| late[(late.len() - 1) * p / 100] as f64 / 1000.;
        (at(50), at(95), lost as f64 / sent as f64)
    }

    fn generated(condition: Condition) -> (f64, f64, f64) {
        shape(
            &(1..=5)
                .map(|s| stream(condition, s, 60))
                .collect::<String>(),
        )
    }

    #[test]
    fn healthy_and_overrun_resemble_the_console_captures() {
        for (name, real, made) in [
            (
                "healthy",
                shape(include_str!("owner/switch_profile/clean12.capture")),
                generated(Condition::Healthy),
            ),
            (
                "overrun",
                shape(include_str!("owner/switch_profile/overrun30.capture")),
                generated(Condition::Overrun),
            ),
        ] {
            std::println!("SHAPE {name} real {real:?} generated {made:?}");
            assert!(
                made.0 > real.0 / 3. && made.0 < real.0 * 2.,
                "{name} median"
            );
            assert!(made.1 > real.1 / 2. && made.1 < real.1 * 2., "{name} p95");
            assert!(
                made.2 <= real.2 * 1.5 && made.2 >= real.2 / 2.,
                "{name} loss"
            );
        }
    }

    #[test]
    fn a_seed_always_makes_the_same_stream() {
        for condition in Condition::ALL {
            assert_eq!(stream(condition, 3, 5), stream(condition, 3, 5));
            assert_ne!(stream(condition, 3, 5), stream(condition, 4, 5));
        }
    }
}
