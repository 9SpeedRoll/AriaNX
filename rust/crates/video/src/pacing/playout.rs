//! Playout clock for screens that refresh faster than the stream.
//!
//! Show each picture at its own RTP time plus a small margin, rather than when
//! the network happened to deliver it. The margin follows measured jitter, so
//! a steady network adds about one millisecond. Integer work only.
use std::time::Duration;

/// Longest deliberate wait. Later pictures are shown on arrival.
const CAP_US: i64 = 24_000;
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
}

impl Default for Playout {
    fn default() -> Self {
        Self {
            media: None,
            fastest: [UNSEEN; SLICES],
            slice: 0,
            late: [0; BINS],
            margin_us: 0,
        }
    }
}

impl Playout {
    /// When to show a picture with this 90 kHz timestamp, ready at `ready`.
    pub(super) fn due(&mut self, rtp: u32, ready: Duration) -> Duration {
        let ready_us = ready.as_micros() as i64;
        let ticks = match self.media {
            // Signed distance covers wrapping and a restarted host clock.
            Some((last, ticks)) => ticks + i64::from(rtp.wrapping_sub(last) as i32),
            None => 0,
        };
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
            self.margin_us = ((cover as i64 + 1) * 1000).min(CAP_US);
        }
        let due = media_us + base + self.margin_us;
        Duration::from_micros(due.max(ready_us) as u64)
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
        let mut clock = Playout::default();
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
    fn a_stall_or_restarted_clock_never_leaves_pictures_waiting() {
        let mut clock = Playout::default();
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
            assert!(clock.due(rtp, at(ready)) <= at(ready + CAP_US));
            rtp += 1500;
        }
        now += 60 * 16_667 + 200_000;
        rtp += 12 * 1500;
        for _ in 0..30 {
            let due = clock.due(rtp, at(now));
            assert!(due <= at(now + CAP_US));
            now += 16_667;
            rtp += 1500;
        }
        assert!(clock.margin_us <= 3_000, "{}", clock.margin_us);
        for jump in [5u32, u32::MAX / 3, u32::MAX / 2 + 9] {
            rtp = rtp.wrapping_add(jump);
            for _ in 0..200 {
                assert!(clock.due(rtp, at(now)) <= at(now + CAP_US));
                now += 16_667;
                rtp = rtp.wrapping_add(1500);
            }
        }
    }
}
