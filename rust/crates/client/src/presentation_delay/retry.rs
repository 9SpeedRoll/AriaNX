//! Stream-local rate limit for GPU-wait skips. The source clock is the
//! owner's monotonic clock, shared by renderer generations.
//!
//! The escalating backoff and the limit of six skips in ten minutes
//! follow Nightjar's display_watch (RamazanKara, issue 7):
//! https://github.com/RamazanKara/nightjar/blob/b1b805a4c5b227ba491f9f3f30caeb6909938c45/protocol/policy/src/video_queue/display_watch.rs#L68-L75
const WINDOW: u64 = 600_000_000;
const BACKOFF: [u64; 3] = [10_000_000, 30_000_000, 60_000_000];

#[derive(Default)]
pub(super) struct Retry {
    spent: [Option<u64>; 6],
    step: usize,
    healthy: Option<(u64, u64)>,
}

impl Retry {
    fn available_at(&self, gap_us: u64) -> u64 {
        let budget = self.spent[0].map_or(0, |t| t.saturating_add(WINDOW));
        let gap = self.spent[5].map_or(0, |t| t.saturating_add(gap_us));
        budget.max(gap)
    }

    pub(super) fn spend(&mut self, now: u64) -> bool {
        self.try_spend(now, BACKOFF[0])
    }

    // Only a verified follow-up omission can use the shorter gap.
    pub(super) fn spend_followup(&mut self, now: u64) -> bool {
        self.try_spend(now, super::RETRY_GAPS_US[0])
    }

    fn try_spend(&mut self, now: u64, gap: u64) -> bool {
        if now < self.available_at(gap) {
            return false;
        }
        self.spent.rotate_left(1);
        self.spent[5] = Some(now);
        self.clear_healthy();
        true
    }

    pub(super) fn after(&mut self, now: u64, reason: &str) -> u64 {
        let delay = match reason {
            "rate_limited" => 0,
            "improved" | "no_sustained_delay" => {
                self.step = 0;
                BACKOFF[0]
            }
            _ => {
                let delay = BACKOFF[self.step];
                self.step = (self.step + 1).min(BACKOFF.len() - 1);
                delay
            }
        };
        now.saturating_add(delay).max(self.available_at(BACKOFF[0]))
    }

    pub(super) fn clear_healthy(&mut self) {
        self.healthy = None;
    }

    // Sustained low waits reset escalation for the next episode. Never
    // shorten a running cooldown or refund a skip on an apparent recovery.
    pub(super) fn observe(&mut self, now: u64, low: bool) {
        if !low || self.step == 0 {
            self.clear_healthy();
            return;
        }
        let start = match self.healthy {
            Some((start, last)) if now.wrapping_sub(last) <= 250_000 => start,
            _ => now,
        };
        self.healthy = Some((start, now));
        if now.saturating_sub(start) >= 5_000_000 {
            self.step = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_escalate_and_only_sustained_relief_resets_escalation() {
        let mut r = Retry::default();
        for seconds in [10, 30, 60, 60] {
            assert_eq!(r.after(0, "rebounded"), seconds * 1_000_000);
        }
        for i in 0..50 {
            r.observe(i * 100_000, true);
        }
        r.observe(6_000_000, true);
        assert_eq!(r.after(0, "worse"), 60_000_000);
        for i in 61..=110 {
            r.observe(i * 100_000, true);
        }
        assert_eq!(r.after(0, "worse"), 10_000_000);
    }

    #[test]
    fn rolling_budget_frees_one_slot_at_a_time() {
        let mut r = Retry::default();
        for i in 0..6 {
            assert!(r.spend(i * 20_000_000));
        }
        assert_eq!(r.after(110_000_000, "improved"), WINDOW);
        assert!(!r.spend(WINDOW - 1));
        assert!(r.spend(WINDOW));
        assert!(!r.spend(WINDOW + 10_000_000));
        assert!(r.spend(WINDOW + 20_000_000));
    }
}
