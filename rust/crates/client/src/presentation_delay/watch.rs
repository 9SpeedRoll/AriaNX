//! Like Nightjar's display_watch (RamazanKara, issue 7), check whether
//! relief lasts across the cooldown. Here the clocks measure GPU work,
//! not Android callbacks or scanout. No polling or extra timestamp queries.
use super::Sample;

#[derive(Clone, Copy, serde::Serialize)]
pub(super) struct Watch {
    start_us: u64,
    before_wait_us: u64,
    before_age_us: u64,
    after_wait_us: Option<u64>,
    after_age_us: Option<u64>,
    gain_at_us: Option<u64>,
    rebound_at_us: Option<u64>,
    worse_at_us: Option<u64>,
    pub(super) result: &'static str,
    #[serde(skip)]
    marks: [Sample; 5],
    #[serde(skip)]
    count: usize,
    #[serde(skip)]
    gain: Option<Sample>,
    #[serde(skip)]
    last_us: u64,
}

impl Watch {
    pub(super) fn new(at: u64, wait: u64, age: u64) -> Self {
        Self {
            start_us: at,
            before_wait_us: wait,
            before_age_us: age,
            after_wait_us: None,
            after_age_us: None,
            gain_at_us: None,
            rebound_at_us: None,
            worse_at_us: None,
            result: "watching",
            marks: [Sample::default(); 5],
            count: 0,
            gain: None,
            last_us: at,
        }
    }

    pub(super) fn observe(&mut self, s: Sample, half: u64) {
        if self.result != "watching" || s.at <= self.last_us {
            return;
        }
        // Always judge the last five marks. A new window after a gap
        // must earn its own median, even when the gap ends at recheck.
        if s.at - self.last_us > 250_000 {
            self.count = 0;
            self.after_wait_us = None;
            self.after_age_us = None;
        }
        self.last_us = s.at;
        self.marks.rotate_left(1);
        self.marks[4] = s;
        self.count = (self.count + 1).min(self.marks.len());
        if self.count < self.marks.len() {
            return;
        }
        let mut waits = self.marks.map(|m| m.wait);
        let mut ages = self.marks.map(|m| m.age);
        waits.sort_unstable();
        ages.sort_unstable();
        let (wait, age) = (waits[2], ages[2]);
        self.after_wait_us = Some(wait);
        self.after_age_us = Some(age);
        let elapsed = s.at - self.start_us;
        if wait >= self.before_wait_us + half || age >= self.before_age_us.saturating_add(half) {
            self.worse_at_us.get_or_insert(elapsed);
        }
        if let Some(first) = self.gain {
            if wait >= first.wait + half || age >= first.age.saturating_add(half) {
                self.rebound_at_us.get_or_insert(elapsed);
            }
        } else if self.before_wait_us.saturating_sub(wait) >= half
            && self.before_age_us.saturating_sub(age) >= half
        {
            self.gain = Some(Sample {
                wait,
                age,
                at: s.at,
            });
            self.gain_at_us = Some(elapsed);
        }
    }

    // The fast path requires an uninterrupted half-second of severe delay.
    pub(super) fn severe_window(&self, now: u64, high: u64) -> Option<(u64, u64)> {
        (self.count == 5
            && now.wrapping_sub(self.last_us) <= 150_000
            && now.wrapping_sub(self.marks[0].at) <= 700_000
            && self.last_us.wrapping_sub(self.marks[0].at) >= 400_000
            && self.marks.iter().all(|m| m.wait >= high))
        .then_some((self.after_wait_us?, self.after_age_us?))
    }

    // No previous benefit is required for a severe plateau. A transfer
    // to a CPU fence, a rebound or even modest worsening disqualifies it.
    pub(super) fn plateau(&self, high: u64, tolerance: u64) -> bool {
        self.result == "unchanged"
            && self.after_wait_us.is_some_and(|wait| {
                wait >= high && wait <= self.before_wait_us.saturating_add(tolerance)
            })
            && self
                .after_age_us
                .is_some_and(|age| age <= self.before_age_us.saturating_add(tolerance))
    }

    pub(super) fn finish(&mut self, now: u64, half: u64) -> &'static str {
        if self.result == "watching" {
            self.result = if self.worse_at_us.is_some() {
                "worse"
            } else if self.rebound_at_us.is_some() {
                "rebounded"
            } else if self.after_age_us.is_none() || now.wrapping_sub(self.last_us) > 250_000 {
                "insufficient_data"
            } else if self
                .before_wait_us
                .saturating_sub(self.after_wait_us.unwrap())
                >= half
                && self
                    .before_age_us
                    .saturating_sub(self.after_age_us.unwrap())
                    >= half
            {
                "improved"
            } else {
                "unchanged"
            };
        }
        self.result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_and_duplicate_samples_cannot_certify_relief() {
        let mut watch = Watch::new(0, 32_000, 47_000);
        let mark = |at| Sample {
            at,
            wait: 16_000,
            age: 31_000,
        };
        for n in 1..=5 {
            watch.observe(mark(n * 100_000), 8_333);
        }
        for _ in 0..6 {
            watch.observe(mark(9_900_000), 8_333);
        }
        assert_eq!(watch.finish(10_000_000, 8_333), "insufficient_data");
    }
}
