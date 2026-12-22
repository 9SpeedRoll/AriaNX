//! Trial for persistent queue delay after a gap. Never advance a presentation deadline.
use super::*;

/// Per-generation state, discarded on queue replacement.
#[derive(Default)]
pub struct StallRecovery {
    last: Option<Duration>,
    baseline_us: u64,
    samples: u32,
    check_at: Option<Duration>,
    pub checked: bool,
    pub corrected: bool,
}

impl StallRecovery {
    pub(super) fn correct<T>(
        &mut self,
        now: Duration,
        q: &VecDeque<Queued<T>>,
        due: usize,
    ) -> bool {
        self.corrected = false;
        self.checked = false;
        if let Some(gap) = self.last.replace(now).map(|last| now.saturating_sub(last)) {
            if gap >= Duration::from_millis(50) {
                // A new stall cancels an old timeout. Do not infer a stable
                // rhythm from a sparse source, a pause, or the first frames.
                self.check_at = (self.samples >= 30 && gap < Duration::from_millis(500))
                    .then(|| now + Duration::from_millis(250));
                self.samples = 0;
                return false;
            }
        }
        if let Some(at) = self.check_at {
            if now < at {
                return false;
            }
            // Consume the timeout on this draw even if there is no successor.
            // No retries, no separate wakeup, and no decoder or clock reset.
            self.check_at = None;
            self.checked = true;
            if q.len() != 2 || due != 1 {
                return false;
            }
            let (first, next) = (&q[0], &q[1]);
            let age = now.saturating_sub(first.timing.decode_done).as_micros() as u64;
            let replacement = now.saturating_sub(next.timing.decode_done);
            self.corrected = first.measured
                && next.measured
                && age >= 20_000
                && age >= self.baseline_us + 8_000
                && next.timing.decode_done > first.timing.decode_done
                && next.timing.network_complete <= next.timing.decode_done
                && !next.timing.network_complete.is_zero()
                && (Duration::from_millis(4)..=Duration::from_millis(15)).contains(&replacement);
            return self.corrected;
        }
        let candidate = &q[due - 1];
        if !candidate.measured || candidate.timing.decode_done > now {
            return false;
        }
        let age = (now - candidate.timing.decode_done).as_micros() as u64;
        let n = self.samples.min(29) as u64;
        self.baseline_us = (self.baseline_us * n + age) / (n + 1);
        self.samples = (n + 1) as u32;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn replay(pacing: Pacing, stall: bool, baseline: u64, delay: u64, count: u64) -> u64 {
        let mut q = FrameQueue::new(3, 60, pacing);
        let mut r = StallRecovery::default();
        let mut now = Duration::from_secs(1);
        let mut id = 0;
        let mut corrections = 0;
        let mut checks = Vec::new();
        for i in 0..40 + count {
            now += Duration::from_micros(if i == 40 && stall { 120000 } else { 16667 });
            let age = if i < 40 { baseline } else { delay };
            while q.depth() < if i < 40 { 1 } else { 2 } {
                let done = now - Duration::from_micros(age - 16667 * q.depth() as u64);
                q.push(
                    id,
                    done,
                    Some(FrameTiming {
                        decode_done: done,
                        network_complete: done - Duration::from_millis(2),
                    }),
                );
                id += 1;
            }
            assert!(q.draw_recovering(now, None, &mut r).is_some());
            if r.checked {
                checks.push(i);
            }
            corrections += r.corrected as u64;
        }
        assert_eq!(
            q.stats().selected + q.stats().skipped + q.depth() as u64,
            id
        );
        if stall && pacing == Pacing::Balanced && count > 15 {
            assert_eq!(checks, [55]);
        } else {
            assert!(checks.is_empty());
        }
        corrections
    }

    #[test]
    fn one_timeout_at_250ms_even_when_the_only_check_fails() {
        assert_eq!(replay(Pacing::Balanced, true, 15000, 27000, 40), 1);
        assert_eq!(replay(Pacing::Balanced, true, 15000, 27000, 15), 0);
        assert_eq!(replay(Pacing::Balanced, true, 15000, 27000, 16), 1);
        assert_eq!(replay(Pacing::Balanced, false, 15000, 27000, 40), 0);
        assert_eq!(replay(Pacing::Balanced, true, 25000, 27000, 40), 0);
        assert_eq!(replay(Pacing::Balanced, true, 10000, 20100, 40), 0);
        assert_eq!(replay(Pacing::LowLatency, true, 10000, 21000, 40), 0);
    }
}
