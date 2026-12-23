//! Tell loss caused by an overfull link from other loss.
//!
//! A link offered more than it can carry queues pictures before it drops them,
//! so they arrive later and later against their stream times. In console
//! captures every loss burst followed 185 ms or more of added delay, while
//! runs without loss stayed under 140 ms. Loss without that delay is left
//! alone, since a lower bitrate is not known to help it.
use std::collections::VecDeque;

/// Added delay just before a loss that marks it as queueing.
const QUEUED_US: i64 = 150_000;
/// How far back to look for that delay.
const BEFORE_US: u64 = 1_000_000;
/// The quickest delivery in this long is taken as the undelayed one.
const BASELINE_US: u64 = 60_000_000;
/// Losses closer together than this are one burst.
const BURST_US: u64 = 2_000_000;
/// This many queued bursts within the baseline period raise a warning.
const BURSTS: usize = 2;

#[derive(Default)]
pub(super) struct Congestion {
    last: Option<(i32, u32)>,
    ticks: u64,
    /// Smallest arrival minus stream time in each second.
    baseline: VecDeque<(u64, i64)>,
    recent: VecDeque<(u64, i64)>,
    bursts: VecDeque<u64>,
    warnings: u32,
}

impl Congestion {
    /// Feed each assembled picture in order. The count rises on every queued
    /// burst once there have been enough of them.
    pub(super) fn observe(&mut self, number: i32, rtp: u32, arrived_us: u64) -> u32 {
        let Some((last, stamp)) = self.last.replace((number, rtp)) else {
            self.add(arrived_us);
            return self.warnings;
        };
        let step = rtp.wrapping_sub(stamp);
        // A new numbering or a jump of over 30 s is a different stream clock.
        if number <= last || step > 30 * 90_000 {
            self.ticks = 0;
            self.baseline.clear();
            self.recent.clear();
        } else {
            self.ticks += u64::from(step);
            if number > last.saturating_add(1) {
                self.lost(arrived_us);
            }
        }
        self.add(arrived_us);
        self.warnings
    }

    fn add(&mut self, now: u64) {
        let offset = now as i64 - (self.ticks * 100 / 9) as i64;
        match self.baseline.back_mut() {
            Some((at, min)) if now.saturating_sub(*at) < 1_000_000 => *min = offset.min(*min),
            _ => self.baseline.push_back((now, offset)),
        }
        while self
            .baseline
            .front()
            .is_some_and(|(at, _)| now.saturating_sub(*at) > BASELINE_US)
        {
            self.baseline.pop_front();
        }
        self.recent.push_back((now, offset));
        while self
            .recent
            .front()
            .is_some_and(|(at, _)| now.saturating_sub(*at) > BEFORE_US)
        {
            self.recent.pop_front();
        }
    }

    fn lost(&mut self, now: u64) {
        let Some(base) = self.baseline.iter().map(|&(_, min)| min).min() else {
            return;
        };
        // The pictures before the gap, measured from the last one that came.
        let queued = self
            .recent
            .iter()
            .any(|&(_, offset)| offset - base >= QUEUED_US);
        if !queued
            || self
                .bursts
                .back()
                .is_some_and(|&at| now.saturating_sub(at) < BURST_US)
        {
            return;
        }
        self.bursts.push_back(now);
        while self
            .bursts
            .front()
            .is_some_and(|&at| now.saturating_sub(at) > BASELINE_US)
        {
            self.bursts.pop_front();
        }
        if self.bursts.len() >= BURSTS {
            self.warnings += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 60 fps for `seconds`. `delay_ms` and `drop` are asked by picture number.
    fn run(seconds: i32, delay_ms: impl Fn(i32) -> u64, drop: impl Fn(i32) -> bool) -> u32 {
        let mut congestion = Congestion::default();
        let mut warnings = 0;
        for n in (0..seconds * 60).filter(|&n| !drop(n)) {
            let sent = n as u64 * 16_667;
            let arrived = 1_000_000 + sent + delay_ms(n) * 1000;
            warnings = congestion.observe(n, n as u32 * 1500, arrived);
        }
        warnings
    }

    // Delay builds for half a second, then 30 pictures are lost, every 10 s.
    fn queue(n: i32) -> u64 {
        match n % 600 {
            270..300 => (n % 600 - 270) as u64 * 10,
            _ => 5,
        }
    }
    fn burst(n: i32) -> bool {
        (300..330).contains(&(n % 600))
    }

    #[test]
    fn warns_only_when_delay_built_up_before_repeated_loss() {
        assert!(run(30, queue, burst) > 0);
        assert_eq!(run(8, queue, burst), 0, "one burst is not enough");
        assert_eq!(run(30, |_| 5, burst), 0, "loss without queueing");
        assert_eq!(run(30, queue, |_| false), 0, "queueing without loss");
    }

    #[test]
    fn survives_timestamp_wrap_and_a_new_numbering() {
        let mut congestion = Congestion::default();
        for n in 0..300 {
            let rtp = (u32::MAX - 100_000).wrapping_add(n as u32 * 1500);
            assert_eq!(congestion.observe(n, rtp, 1_000_000 + n as u64 * 16_667), 0);
        }
        assert_eq!(congestion.observe(1, 0, 10_000_000), 0);
        assert_eq!(congestion.observe(2, 1500, 10_016_667), 0);
    }

    /// Each recorded window of a console capture, as (arrival, rtp, number).
    fn capture(text: &str) -> std::vec::Vec<std::vec::Vec<(u64, u32, i32)>> {
        let mut v = text.split_whitespace().map(|s| s.parse::<u64>().unwrap());
        let mut windows = std::vec::Vec::new();
        while let Some(n) = v.next() {
            let mut field = || v.next().unwrap();
            windows.push(
                (0..n)
                    .map(|_| {
                        let (arrived, _decoded) = (field(), field());
                        (arrived, field() as u32, field() as i32)
                    })
                    .collect(),
            );
        }
        windows
    }

    /// Warnings over every window, leaving out the pictures `drop` names.
    fn replay(text: &str, drop: impl Fn(i32) -> bool) -> u32 {
        capture(text)
            .iter()
            .map(|window| {
                let mut congestion = Congestion::default();
                window
                    .iter()
                    .filter(|&&(_, _, number)| !drop(number))
                    .fold(0, |_, &(arrived, rtp, number)| {
                        congestion.observe(number, rtp, arrived)
                    })
            })
            .sum()
    }

    #[test]
    fn only_the_generated_overrun_warns() {
        use super::super::scenarios::{stream, Condition};
        for condition in Condition::ALL {
            for seed in 1..=5 {
                let warnings = replay(&stream(condition, seed, 60), |_| false);
                assert_eq!(
                    warnings > 0,
                    condition == Condition::Overrun,
                    "{condition:?} seed {seed}: {warnings}"
                );
            }
        }
    }

    #[test]
    fn console_captures_warn_on_overrun_but_not_on_a_healthy_link() {
        let overrun = include_str!("owner/switch_profile/overrun30.capture");
        let clean = include_str!("owner/switch_profile/clean12.capture");
        assert!(replay(overrun, |_| false) > 0);
        assert_eq!(replay(clean, |_| false), 0);
        // Even with loss forced onto it every five seconds.
        assert_eq!(replay(clean, |n| n % 300 < 10), 0);
    }
}
