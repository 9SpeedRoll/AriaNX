//! Experimental presentation clock. This adjusts the existing owner deadline,
//! never waits on VI and never allocates a second decoded queue.
use super::Duration;

#[derive(Default)]
pub(super) struct DisplayClock {
    pub(super) due: Option<Duration>,
    pub(super) selected: u64,
    pub(super) late: u64,
    pub(super) losses: u64,
    pub(super) phase_us: Option<u64>,
    anchor_age: Duration,
    sampled: Duration,
    last: Option<Duration>,
    vacant: bool,
    misses: u8,
    cooldown: Duration,
    gpu: [u64; 20],
    cursor: usize,
    pub(super) filtered: bool,
    pub(super) lead: Duration,
}

impl DisplayClock {
    // 392 us preparation + 1 ms draw + 1.25 ms latch budget + wake guard.
    const LEAD: Duration = Duration::from_micros(3200);
    const GUARD: Duration = Duration::from_micros(550);

    pub(super) fn reset_phase(&mut self) {
        self.due = None;
        self.last = None;
        self.vacant = false;
        self.misses = 0;
        self.phase_us = None;
        self.cooldown = Duration::ZERO;
    }

    pub(super) fn observe(&mut self, gpu_us: Option<u64>) {
        if let Some(t) = gpu_us.filter(|t| *t > 0) {
            self.gpu[self.cursor] = t;
            self.cursor = (self.cursor + 1) % self.gpu.len();
            let mut times = self.gpu;
            times.sort_unstable();
            // p95 of the last 20 valid GPU reports. Set the lead on fresh
            // retirements only, without allocating or sorting on idle polls.
            self.lead = Duration::from_micros(times[18].min(5800) + 2200);
        }
    }

    pub(super) fn update(&mut self, now: Duration, period: Duration, age: Option<Duration>) {
        let floor = if self.filtered {
            Duration::from_micros(5500)
        } else {
            Self::LEAD
        };
        // This lead reserves GPU time before swapchain presentation. The
        // in-place probe's 48% hold limit applies only to a displayed image.
        let lead = self.lead.max(floor).min(period / 2);
        let Some(age) = age
            .filter(|a| now >= self.cooldown && !period.is_zero() && *a < period * 2 + period / 4)
        else {
            if self.due.take().is_some() && age.is_some() {
                self.losses += 1;
            }
            self.last = None;
            self.vacant = false;
            self.misses = 0;
            self.phase_us = None;
            return;
        };
        self.sampled = now;
        self.anchor_age = age;
        // The event is timestamped on wake. Project past a missed pulse
        // without deriving a new phase from a late poll.
        let age = Duration::from_nanos((age.as_nanos() % period.as_nanos()) as u64);
        let mut predicted = now + period - lead;
        if age > period - lead {
            predicted += period;
        }
        predicted -= age;
        if self.due.is_some_and(|at| at <= now) && predicted > now {
            predicted = predicted.saturating_sub(period);
        }
        if let Some(last) = self.last {
            let earliest = last + period * 3 / 4;
            while predicted < earliest {
                predicted += period;
            }
        }
        self.due = Some(predicted);
    }

    // Balanced at lower rates keeps its stream-time floor. A deliberately
    // skipped refresh must not count as a late wake against the old slot.
    pub(super) fn slot(&self, period: Duration, playout: Option<Duration>) -> Option<Duration> {
        let due = self.due?;
        let Some(at) = playout.filter(|at| *at > due) else {
            return Some(due);
        };
        let remainder = (at - due).as_nanos() % period.as_nanos();
        Some(if remainder == 0 {
            at
        } else {
            at + (period - Duration::from_nanos(remainder as u64))
        })
    }

    // A decode that arrives after an empty deadline can collide with
    // the next submission. Leave it queued for that slot. Never defer
    // filtered streams (which carry a padded 5.5 ms floor), sparse
    // updates, the first picture after a gap, or late CPU wakes.
    pub(super) fn defer_late_picture(
        &mut self,
        now: Duration,
        period: Duration,
        decoded: Duration,
    ) -> bool {
        let Some(at) = self.due else { return false };
        // Unfiltered `self.lead` tracks measured GPU p95 + 2.2 ms, pulling `at`
        // earlier when GPU work rises while leaving ~GUARD of wake slack. Only
        // `self.filtered` adds artificial lead padding.
        // The decoder can wake an empty owner after the deadline
        // without any intervening poll. A picture ready before the
        // deadline instead indicates a late CPU wake.
        if !self.filtered
            && decoded > at
            && decoded <= now
            && now > at + Self::GUARD
            && now < at + period
            && self.last.is_some_and(|last| now < last + period * 3 / 2)
        {
            self.due = Some(at + period);
            self.vacant = false;
            self.misses = 0;
            return true;
        }
        false
    }

    pub(super) fn take(
        &mut self,
        now: Duration,
        period: Duration,
        queued: bool,
        ready_at: Option<Duration>,
    ) -> bool {
        let Some(due) = self.due else { return false };
        if now < due {
            return false;
        }
        if !queued {
            self.vacant = true;
            return false;
        }
        let delay = now - due;
        let late = delay > Self::GUARD;
        // On Switch, wait_on_platform sleeps on decoder output when the queue
        // is empty rather than waking at `due`, so `self.vacant` can still be
        // false when a frame finishes decoding slightly past `due` (for
        // example during PC-to-Switch 60 Hz drift). Only count a wake miss
        // when the earliest queued picture was already available past GUARD.
        let wake_late = now.saturating_sub(ready_at.map_or(due, |t| t.max(due))) > Self::GUARD;
        self.misses = if late && wake_late && !self.vacant {
            self.misses + 1
        } else {
            0
        };
        self.vacant = false;
        self.last = Some(now);
        self.selected += 1;
        self.late += u64::from(late);
        self.phase_us =
            Some((self.anchor_age + now.saturating_sub(self.sampled)).as_micros() as u64);
        let elapsed = Duration::from_nanos((delay.as_nanos() % period.as_nanos()) as u64);
        let mut next = now + period - elapsed;
        if next - now < period * 3 / 4 {
            next += period;
        }
        self.due = Some(next);
        if self.misses >= 3 {
            self.cooldown = now + Duration::from_millis(250);
            self.misses = 0;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn us(v: u64) -> Duration {
        Duration::from_micros(v)
    }

    #[test]
    fn defer_late_decode_even_without_an_empty_poll() {
        let period = us(16667);
        let mut c = DisplayClock::default();
        c.update(us(0), period, Some(us(0)));
        assert!(c.take(c.due.unwrap(), period, true, None));
        let at = c.due.unwrap();
        assert!(!c.defer_late_picture(at + us(551), period, at));
        assert!(!c.defer_late_picture(at + us(550), period, at + us(550)));
        c.filtered = true;
        assert!(!c.defer_late_picture(at + us(551), period, at + us(551)));
        c.filtered = false;
        // Higher measured GPU time on an unfiltered stream pulls `at` earlier
        // rather than adding free slack, so late decodes must still defer.
        c.lead = us(3268);
        assert!(c.defer_late_picture(at + us(551), period, at + us(551)));
        assert_eq!(c.due, Some(at + period));
        assert_eq!(c.selected, 1);
        assert!(c.take(at + period, period, true, None));
        assert_eq!(c.late, 0);
        let at = c.due.unwrap();
        assert!(!c.take(at, period, false, None));
        assert!(!c.defer_late_picture(at + period / 2, period, at + us(551)));
    }

    #[test]
    fn display_clock_playout_skips_whole_slots_without_false_misses() {
        for fps in [24, 30, 40, 50] {
            let mut c = DisplayClock::default();
            let p = us(16667);
            c.update(us(0), p, Some(us(0)));
            let origin = c.due.unwrap();
            for i in 0..240 {
                let floor = origin + us(i * 1_000_000 / fps);
                c.due = c.slot(p, Some(floor));
                let slot = c.due.unwrap();
                assert!(slot >= floor && slot - floor < p);
                assert_eq!((slot - origin).as_nanos() % p.as_nanos(), 0);
                assert!(!c.take(slot - us(1), p, true, None));
                assert!(c.take(slot, p, true, None));
            }
            assert_eq!(c.late, 0);
            assert!(c.cooldown.is_zero());
        }
    }

    #[test]
    fn display_clock_scheduled_late_poll_consumes_only_one_tick() {
        let mut c = DisplayClock::default();
        let p = us(16667);
        c.update(us(0), p, Some(us(0)));
        assert_eq!(c.due, Some(us(13467)));
        assert!(!c.take(us(13466), p, true, None));
        c.update(us(13700), p, Some(us(13700)));
        assert!(c.take(us(13700), p, true, None));
        assert!(!c.take(us(13701), p, true, None));
        c.update(us(16700), p, Some(us(23)));
        assert_eq!(c.due, Some(us(30144)));
        assert!(c.take(us(80000), p, true, None));
        assert!(!c.take(us(80001), p, true, None));
        assert_eq!((c.selected, c.late), (2, 1));
    }

    #[test]
    fn display_clock_stale_and_toggle_restore_stock() {
        let mut c = DisplayClock::default();
        let p = us(16667);
        c.update(us(0), p, Some(us(16000)));
        assert_eq!(c.due, Some(us(14134)));
        c.update(us(7000), p, Some(Duration::MAX));
        assert_eq!(c.due, None);
        assert_eq!(c.losses, 1);
        c.update(us(10000), p, Some(us(100)));
        c.update(us(11000), p, None);
        assert_eq!(c.due, None);
        assert_eq!(c.losses, 1);
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    fn us(n: u64) -> Duration {
        Duration::from_micros(n)
    }
    #[test]
    fn display_clock_stalls_rejoin_grid_without_a_burst() {
        let period = us(16667);
        for delay in (0..60000).step_by(137) {
            let mut c = DisplayClock::default();
            c.update(us(0), period, Some(us(0)));
            let now = us(13467 + delay);
            assert!(c.take(now, period, true, None));
            c.update(now, period, Some(us((13467 + delay) % 16667)));
            let due = c.due.unwrap();
            assert!(due >= now + period * 3 / 4);
            assert_eq!((due.as_micros() + 3200) % 16667, 0);
        }
    }
    #[test]
    fn display_clock_empty_recovery_and_missed_guard() {
        let mut c = DisplayClock::default();
        let p = us(16667);
        c.update(us(0), p, Some(us(0)));
        assert!(!c.take(us(13467), p, false, None));
        c.update(us(13567), p, Some(us(13567)));
        assert!(c.take(us(13567), p, true, None));
        for _ in 0..3 {
            let now = c.due.unwrap() + us(700);
            assert!(c.take(now, p, true, Some(c.due.unwrap() - us(1000))));
            c.update(now, p, Some(us(14167)));
        }
        assert_eq!(c.due, None);
        assert_eq!(c.losses, 1);
        c.filtered = true;
        c.update(us(500000), p, Some(us(0)));
        assert_eq!(c.due, Some(us(511167)));
        for _ in 0..20 {
            c.observe(Some(4500));
        }
        c.update(us(500000), p, Some(us(0)));
        assert_eq!(c.due, Some(us(509967)));
    }

    #[test]
    fn display_clock_late_decode_arrival_without_empty_poll_does_not_cooldown() {
        let mut c = DisplayClock::default();
        let p = us(16667);
        c.update(us(0), p, Some(us(0)));
        // Simulate Switch wait_on_platform sleeping on decoder output when the
        // queue is empty: no empty poll runs at due, and six consecutive frames
        // finish decoding 700 us past due with prompt 40 us render wakes.
        for i in 0..6 {
            let due = c.due.unwrap();
            let decoded = due + us(700 + i * 50);
            let now = decoded + us(40);
            c.update(now, p, Some(us(now.as_micros() as u64 % 16667)));
            assert!(c.take(now, p, true, Some(decoded)));
            assert!(c.cooldown.is_zero(), "false cooldown on frame {i}");
        }
        assert_eq!(c.losses, 0);
        assert!(c.due.is_some());

        // A genuinely late render wake after a late decode still counts toward
        // cooldown protection.
        for _ in 0..3 {
            let due = c.due.unwrap();
            let decoded = due + us(200);
            let now = decoded + us(700);
            c.update(now, p, Some(us(now.as_micros() as u64 % 16667)));
            assert!(c.take(now, p, true, Some(decoded)));
        }
        let next = c.due.unwrap();
        c.update(next, p, Some(us(next.as_micros() as u64 % 16667)));
        assert_eq!(c.due, None);
        assert_eq!(c.losses, 1);
    }
}
