//! Recovery from persistent queue delay. Never advance a presentation deadline.
use super::*;

// A locked display cannot advance the timer. Retire one spare inside
// the ordinary selection after 45 regular draws. A second interruption
// inside the history window keeps the cushion intact.
#[derive(Default)]
pub(super) struct Aligned {
    last: Option<Duration>,
    history: Duration,
    resume: Duration,
    samples: u8,
    min: Duration,
    max: Duration,
}

impl Aligned {
    pub(super) fn release<T>(
        &mut self,
        now: Duration,
        q: &VecDeque<Queued<T>>,
        due: usize,
    ) -> bool {
        let Some(last) = self.last.replace(now) else {
            self.history = now;
            self.resume = now + STALL_HISTORY;
            return false;
        };
        let gap = now.saturating_sub(last);
        if gap >= Duration::from_millis(40) {
            if last.saturating_sub(self.history) < STALL_HISTORY {
                self.resume = now + STALL_HISTORY;
            }
            self.history = now;
        }
        let first = &q[due - 1];
        if now < self.resume
            || !(Duration::from_millis(12)..=Duration::from_millis(21)).contains(&gap)
            || !first.measured
            || first.timing.decode_done > now
            || !q.get(due).is_some_and(|next| {
                next.measured
                    && next.timing.decode_done > first.timing.decode_done
                    && next.timing.decode_done <= now
                    && !next.timing.network_complete.is_zero()
                    && next.timing.network_complete <= next.timing.decode_done
            })
        {
            self.samples = 0;
            return false;
        }
        let age = now - first.timing.decode_done;
        self.min = self.min.min(age);
        self.max = self.max.max(age);
        if self.samples == 0 || self.max - self.min > Duration::from_micros(5500) {
            self.min = age;
            self.max = age;
            self.samples = 0;
        }
        self.samples += 1;
        if self.samples < 45 {
            return false;
        }
        self.samples = 0;
        true
    }
}
