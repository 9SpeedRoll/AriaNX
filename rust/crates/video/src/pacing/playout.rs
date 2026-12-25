//! Playout clock for screens that refresh faster than the stream.
//!
//! Show each picture at its own RTP time plus a small margin, rather than when
//! the network happened to deliver it. The margin follows measured jitter, so
//! a steady network adds about one millisecond. After a late picture the delay
//! eases back over many pictures, since snapping back is a second visible jolt.
//! Integer work only.
use std::time::Duration;

/// Low Latency evens out ordinary jitter but waits less than a refresh.
pub(super) const LOW_LATENCY_CAP: i64 = 12_000;
/// Longest deliberate wait. Later pictures are shown on arrival.
pub(super) const BALANCED_CAP: i64 = 18_000;
/// Smooth trades delay for steadier spacing after network stalls. The measured
/// margin stops at `BINS` ms; only the slow return after a late picture reaches this.
pub(super) const SMOOTH_CAP: i64 = 60_000;
/// Later than this is a stall, not jitter.
const STALL_US: i64 = 100_000;
/// Lateness that no allowed margin can hide. A stall must not leave the
/// margin raised after the network recovers.
const BINS: usize = 40;
const SLICE_US: i64 = 250_000;
const SLICES: usize = 8;
const UNSEEN: i64 = i64::MAX;

pub(super) struct Playout {
    media: Option<(u32, i64)>,
    /// Fastest delivery in each quarter second of the last two seconds.
    fastest: [i64; SLICES],
    slice: i64,
    /// Decaying counts of lateness in whole milliseconds.
    late: [u32; BINS],
    margin_us: i64,
    /// Delay of the last picture against its stream time.
    delay_us: i64,
    cap: i64,
}

impl Default for Playout {
    fn default() -> Self {
        Self {
            media: None,
            fastest: [UNSEEN; SLICES],
            slice: 0,
            late: [0; BINS],
            margin_us: 0,
            delay_us: 0,
            cap: BALANCED_CAP,
        }
    }
}

impl Playout {
    pub(super) fn new(cap: i64) -> Self {
        Self {
            cap,
            ..Default::default()
        }
    }

    /// When to show a picture with this 90 kHz timestamp, ready at `ready`.
    pub(super) fn due(&mut self, rtp: u32, ready: Duration) -> Duration {
        let ready_us = ready.as_micros() as i64;
        // Signed distance covers wrapping and a restarted host clock.
        let (last, ticks) = self.media.unwrap_or((rtp, 0));
        let step = i64::from(rtp.wrapping_sub(last) as i32);
        let ticks = ticks + step;
        self.media = Some((rtp, ticks));
        let media_us = ticks * 100 / 9;
        let offset = ready_us - media_us;

        let slice = ready_us / SLICE_US;
        for old in (self.slice + 1..=slice).rev().take(SLICES) {
            self.fastest[old as usize % SLICES] = UNSEEN;
        }
        self.slice = slice;
        let best = &mut self.fastest[slice as usize % SLICES];
        *best = offset.min(*best);
        let base = self.fastest.iter().copied().min().unwrap_or(offset);

        if let Some(bin) = usize::try_from((offset - base) / 1000)
            .ok()
            .filter(|&bin| bin < BINS)
        {
            for count in &mut self.late {
                *count -= *count >> 8;
            }
            self.late[bin] += 1 << 16;
            // Cover all but the slowest one in fifty.
            let mut spare = self.late.iter().sum::<u32>() / 50;
            let mut cover = BINS - 1;
            while cover > 0 && self.late[cover] <= spare {
                spare -= self.late[cover];
                cover -= 1;
            }
            self.margin_us = ((cover as i64 + 1) * 1000).min(self.cap);
        }
        let mut delay = offset.max(base + self.margin_us);
        // Play at most 1/64 faster than the stream while the delay shrinks.
        // After a stall, return to live at once.
        let eased = self
            .delay_us
            .saturating_sub(step.max(0) * 100 / 9 / 64)
            .min(offset + self.cap);
        if self.delay_us - base < STALL_US {
            delay = delay.max(eased);
        }
        self.delay_us = delay;
        Duration::from_micros((media_us + delay) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(us: i64) -> Duration {
        Duration::from_micros(us as u64)
    }

    #[test]
    fn steady_delivery_waits_about_a_millisecond_and_jitter_raises_the_margin() {
        let mut clock = Playout::new(BALANCED_CAP);
        let mut now = 1_000_000;
        let mut rtp = u32::MAX - 40_000; // Wrap while running.
        for _ in 0..300 {
            let due = clock.due(rtp, at(now));
            assert!(due >= at(now) && due <= at(now + 1_100), "{due:?} {now}");
            now += 16_667;
            rtp = rtp.wrapping_add(1500);
        }
        // Every tenth picture is 12 ms late. Spacing must become even again.
        let mut last = None;
        for i in 0..900 {
            let ready = now + if i % 10 == 0 { 12_000 } else { 0 };
            let due = clock.due(rtp, at(ready)).as_micros() as i64;
            if let Some(last) = last.replace(due).filter(|_| i > 200) {
                assert!((due - last - 16_667).abs() < 100, "{i}: {}", due - last);
            }
            now += 16_667;
            rtp = rtp.wrapping_add(1500);
        }
        assert!((12_000..=14_000).contains(&clock.margin_us));
    }

    #[test]
    fn a_rare_late_picture_eases_back_without_a_second_jolt() {
        let mut clock = Playout::new(BALANCED_CAP);
        let mut now = 1_000_000;
        let mut rtp = 0u32;
        let mut last = 0;
        for i in 0..400 {
            let ready = now + if i == 300 { 10_000 } else { 0 };
            let due = clock.due(rtp, at(ready)).as_micros() as i64;
            let gap = due - std::mem::replace(&mut last, due);
            if i == 300 {
                assert!((25_000..=26_700).contains(&gap), "{gap}");
            } else if i > 10 {
                assert!((16_390..=16_690).contains(&gap), "{i}: {gap}");
            }
            now += 16_667;
            rtp += 1500;
        }
        // Back to the steady delay within a second.
        assert!(last <= now - 16_667 + 1_100);
    }

    #[test]
    fn a_stall_or_restarted_clock_never_leaves_pictures_waiting() {
        let mut clock = Playout::new(BALANCED_CAP);
        let mut now = 5_000_000;
        let mut rtp = 0u32;
        for _ in 0..300 {
            clock.due(rtp, at(now));
            now += 16_667;
            rtp += 1500;
        }
        // One second is held back, then arrives in a burst.
        for i in 0..60 {
            let ready = now + 1_000_000 + i * 3_300;
            assert!(clock.due(rtp, at(ready)) <= at(ready + BALANCED_CAP));
            rtp += 1500;
        }
        now += 60 * 16_667 + 200_000;
        rtp += 12 * 1500;
        for _ in 0..30 {
            let due = clock.due(rtp, at(now));
            assert!(due <= at(now + BALANCED_CAP));
            now += 16_667;
            rtp += 1500;
        }
        assert!(clock.margin_us <= 3_000, "{}", clock.margin_us);
        for jump in [5u32, u32::MAX / 3, u32::MAX / 2 + 9] {
            rtp = rtp.wrapping_add(jump);
            for _ in 0..200 {
                assert!(clock.due(rtp, at(now)) <= at(now + BALANCED_CAP));
                now += 16_667;
                rtp = rtp.wrapping_add(1500);
            }
        }
    }
}
