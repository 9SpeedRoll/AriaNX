//! Experimental presentation clock. This adjusts the existing owner deadline,
//! never waits on VI and never allocates a second decoded queue.
use super::Duration;

#[derive(Default)]
pub(super) struct DisplayClock {
    pub(super) due: Option<Duration>,
    pub(super) selected: u64,
    pub(super) late: u64,
    pub(super) losses: u64,
}

impl DisplayClock {
    // 392 us preparation + 1 ms draw + 1.25 ms latch budget + wake guard.
    const LEAD: Duration = Duration::from_micros(3200);
    const GUARD: Duration = Duration::from_micros(550);

    pub(super) fn update(&mut self, now: Duration, period: Duration, age: Option<Duration>) {
        let Some(age) = age.filter(|a| period > Self::LEAD && *a < period + period / 4) else {
            if self.due.take().is_some() && age.is_some() {
                self.losses += 1;
            }
            return;
        };
        let mut prediction = now + period - Self::LEAD;
        if prediction < now + age {
            prediction += period;
        }
        prediction -= age;
        // Preserve a just-expired slot until draw_due consumes it. Polling
        // after the wake must not postpone selection by an entire refresh.
        if let Some(due) = self.due {
            if due <= now || due.abs_diff(prediction) > period / 4 {
                return;
            }
        }
        self.due = Some(prediction);
    }

    pub(super) fn take(&mut self, now: Duration, period: Duration, queued: bool) -> bool {
        let Some(due) = self.due else { return false };
        if now < due {
            return false;
        }
        self.due = Some(if now - due >= period {
            now + period
        } else {
            due + period
        });
        if queued {
            self.selected += 1;
            self.late += u64::from(now - due > Self::GUARD);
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
    fn display_clock_scheduled_late_poll_consumes_only_one_tick() {
        let mut c = DisplayClock::default();
        let p = us(16667);
        c.update(us(0), p, Some(us(0)));
        assert_eq!(c.due, Some(us(13467)));
        assert!(!c.take(us(13466), p, true));
        c.update(us(13700), p, Some(us(13700)));
        assert!(c.take(us(13700), p, true));
        assert!(!c.take(us(13701), p, true));
        c.update(us(16700), p, Some(us(23)));
        assert_eq!(c.due, Some(us(30144)));
        assert!(c.take(us(80000), p, true));
        assert!(!c.take(us(80001), p, true));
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
