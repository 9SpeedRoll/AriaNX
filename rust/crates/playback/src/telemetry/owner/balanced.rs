//! Switch Balanced at 60/60. A single stall can rebase the owner one
//! refresh late forever. Only spend the spare after a sustained change
//! from fresh pictures to consistently old ones on a regular clock.
use super::Duration;

// Match the decoded queue's horizon for recurring interruptions.
const HISTORY: Duration = Duration::from_secs(5);
const SAMPLES: u8 = 30;

#[derive(Default)]
pub(super) struct Recovery {
    last: Option<Duration>,
    history_start: Duration,
    fresh: u8,
    // Last pre-stall draw and earliest time to start checking the backlog.
    pending: Option<(Duration, Duration)>,
    delayed: u8,
    remaining: Duration,
}

impl Recovery {
    pub(super) fn advance(
        &mut self,
        now: Duration,
        age: Option<Duration>,
        period: Duration,
    ) -> Duration {
        let Some(last) = self.last.replace(now) else {
            self.history_start = now;
            return Duration::ZERO;
        };
        let gap = now.saturating_sub(last);
        if gap >= Duration::from_millis(40) {
            // Without a full history, wait for a quiet interval instead.
            // A second stall cancels that check. No extra timer or wakeup.
            let check = if last.saturating_sub(self.history_start) >= HISTORY {
                now
            } else {
                now + HISTORY
            };
            self.pending = (self.fresh >= SAMPLES && gap < Duration::from_millis(250))
                .then_some((last, check));
            self.history_start = now;
            self.fresh = 0;
            self.delayed = 0;
            self.remaining = Duration::ZERO;
            return Duration::ZERO;
        }
        let regular = (Duration::from_millis(15)..=Duration::from_millis(18)).contains(&gap);
        self.fresh = if regular && age.is_some_and(|a| a <= Duration::from_millis(7)) {
            self.fresh.saturating_add(1)
        } else {
            0
        };
        if let Some((before, check)) = self.pending {
            if now < check {
                return Duration::ZERO;
            }
            if now - check > Duration::from_secs(1) {
                self.pending = None;
                return Duration::ZERO;
            }
            let Some(age) = age.filter(|&a| {
                regular && (Duration::from_millis(12)..=Duration::from_millis(21)).contains(&a)
            }) else {
                self.delayed = 0;
                return Duration::ZERO;
            };
            self.delayed += 1;
            if self.delayed == SAMPLES {
                self.pending = None;
                // Find the pre-stall tick nearest the selected decode.
                // Advancing by the instantaneous age instead would follow
                // jitter and can land one refresh too early or too late.
                let elapsed = now.saturating_sub(before);
                let decoded = elapsed.saturating_sub(age);
                let ticks = ((decoded + period / 2).as_nanos() / period.as_nanos()) as u32;
                self.remaining = elapsed.saturating_sub(period * ticks);
            }
        }
        if age.is_none() || gap > Duration::from_millis(18) {
            self.remaining = Duration::ZERO;
        }
        let step = self.remaining.min(Duration::from_millis(4));
        self.remaining -= step;
        step
    }
}
