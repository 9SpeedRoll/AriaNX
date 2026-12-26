//! Opt-in Switch capture feedback for Rubylight. Wire semantics and the
//! full-rate safety margin follow RamazanKara's Nightjar phase-lock v1:
//! https://github.com/RamazanKara/nightjar/blob/b1b805a4c5b227ba491f9f3f30caeb6909938c45/protocol/core/src/phase_lock.rs
//! This observer cannot hold, discard or schedule a picture.
use artemis_video::pacing::Pacing;

const PERIOD: i64 = 16_666_667;
const WINDOW: i64 = 500_000_000;
const START_WINDOWS: u8 = 6;
const CAPACITY: usize = 40;
// Selection is a proxy after acquisition and a decoder poll. Leave room
// for that work and scheduling jitter before treating a picture as on time.
const READY_MARGIN: i64 = 2_000_000;

#[derive(Debug, PartialEq, Clone, Copy)]
pub(crate) enum Message {
    Report {
        samples: u16,
        lead_ns: i32,
        spread_ns: u32,
    },
    Release,
}

#[derive(Clone, Copy)]
pub(crate) struct Sample {
    pub decoded_ns: i64,
    pub selected_ns: i64,
    pub acquire_us: u64,
    pub rtp: u32,
}

pub(crate) struct Feedback {
    previous: Option<Sample>,
    start: i64,
    start_rtp: u32,
    ready: [i64; CAPACITY],
    anchors: [i64; CAPACITY],
    frames: usize,
    waits: usize,
    wait_sum: i64,
    slow_windows: u8,
    missed_windows: u8,
    active: bool,
}

impl Feedback {
    pub(crate) fn new() -> Self {
        Self {
            previous: None,
            start: 0,
            start_rtp: 0,
            ready: [0; CAPACITY],
            anchors: [0; CAPACITY],
            frames: 0,
            waits: 0,
            wait_sum: 0,
            slow_windows: 0,
            missed_windows: 0,
            active: false,
        }
    }

    pub(crate) fn eligible(pacing: Pacing, fps: i32) -> bool {
        fps == 60 && matches!(pacing, Pacing::Extreme | Pacing::LowLatency)
    }

    pub(crate) fn reset(&mut self) -> Option<Message> {
        self.previous = None;
        self.slow_windows = 0;
        self.missed_windows = 0;
        self.frames = 0;
        self.waits = 0;
        std::mem::take(&mut self.active).then_some(Message::Release)
    }

    pub(crate) fn observe(&mut self, s: Sample) -> Option<Message> {
        // Differences only. The RTP clock is independent of the player clock.
        if s.decoded_ns > s.selected_ns || s.selected_ns - s.decoded_ns > 3 * PERIOD {
            return self.reset();
        }
        let previous = self.previous.replace(s);
        let Some(prev) = previous else {
            self.begin(s);
            return None;
        };
        let ticks = s.rtp.wrapping_sub(prev.rtp);
        if !(1..=6000).contains(&ticks)
            || !(1..=4 * PERIOD).contains(&(s.selected_ns - prev.selected_ns))
            || s.decoded_ns <= prev.decoded_ns
            || self.frames == CAPACITY
        {
            return self.reset();
        }
        self.ready[self.frames] = s.decoded_ns.rem_euclid(PERIOD);
        self.wait_sum += s.selected_ns - s.decoded_ns;
        self.frames += 1;
        // Selection follows a blocking image acquisition and a bounded
        // decoder poll. A free image gives no refresh reference. Include
        // those frames in the readiness distribution to avoid sampling
        // only early decodes. Never interpret Present return as scanout.
        if (750..=18_000).contains(&s.acquire_us) {
            self.anchors[self.waits] = s.selected_ns.rem_euclid(PERIOD);
            self.waits += 1;
        }
        let elapsed = s.selected_ns - self.start;
        if elapsed < WINDOW {
            return None;
        }
        let report = self.report(elapsed, s.rtp.wrapping_sub(self.start_rtp));
        // Do not disturb an already well aligned stream. Six consecutive
        // high-wait windows qualify. Once steering, keep measuring even
        // as the timing improves so the host can track clock drift.
        if !self.active {
            if report.is_some() && self.wait_sum >= self.frames as i64 * 10_000_000 {
                self.slow_windows += 1;
            } else {
                self.slow_windows = 0;
            }
        }
        self.begin(s);
        if report.is_none() {
            // Capture motion can briefly scatter the phase distribution.
            // Suppress those windows without cancelling a correction in flight.
            // Hard discontinuities above still release immediately.
            if self.active && self.missed_windows < 2 {
                self.missed_windows += 1;
                return None;
            }
            self.slow_windows = 0;
            return std::mem::take(&mut self.active).then_some(Message::Release);
        }
        self.missed_windows = 0;
        if self.slow_windows < START_WINDOWS {
            return None;
        }
        self.active = true;
        report
    }

    fn begin(&mut self, s: Sample) {
        self.start = s.selected_ns;
        self.start_rtp = s.rtp;
        self.wait_sum = 0;
        self.frames = 0;
        self.waits = 0;
    }

    fn report(&mut self, elapsed: i64, ticks: u32) -> Option<Message> {
        let nominal = self.frames as i64 * PERIOD;
        // Reject sparse, bursty or mixed-rate intervals even when their
        // individual RTP deltas appear plausible.
        if (nominal - elapsed).abs() > elapsed / 10
            || (i64::from(ticks) * 1_000_000_000 / 90_000 - elapsed).abs() > 2 * PERIOD
            || self.waits < 8
        {
            return None;
        }
        let anchors = &mut self.anchors[..self.waits];
        unwrap_cluster(anchors);
        let reference = anchors[self.waits / 2];
        if anchors
            .iter()
            .filter(|&&t| (t - reference).abs() <= 500_000)
            .count()
            * 4
            < self.waits * 3
        {
            return None;
        }
        let slack = &mut self.ready[..self.frames];
        for t in slack.iter_mut() {
            *t = (reference - *t).rem_euclid(PERIOD);
        }
        unwrap_cluster(slack);
        let low = slack[(self.frames - 1) / 10];
        let spread = slack[(self.frames - 1) * 9 / 10] - low;
        if spread > if self.active { PERIOD / 2 } else { 4_000_000 } {
            return None;
        }
        // Nightjar's 1:1 margin protects the late edge of the group.
        let room = (PERIOD / 2 - spread - 1_500_000).max(0);
        let lead = low - READY_MARGIN - (spread / 4).min(room);
        let signed = (lead + PERIOD / 2).rem_euclid(PERIOD) - PERIOD / 2;
        Some(Message::Report {
            samples: self.frames as u16,
            lead_ns: signed as i32,
            spread_ns: spread as u32,
        })
    }
}

// Cut the circle at the largest unoccupied arc before computing percentiles.
fn unwrap_cluster(values: &mut [i64]) {
    values.sort_unstable();
    let mut gap = PERIOD + values[0] - values[values.len() - 1];
    let mut split = 0;
    for (i, pair) in values.windows(2).enumerate() {
        if pair[1] - pair[0] > gap {
            gap = pair[1] - pair[0];
            split = i + 1;
        }
    }
    for v in &mut values[..split] {
        *v += PERIOD;
    }
    values.rotate_left(split);
}

#[cfg(all(target_os = "horizon", feature = "switch-media"))]
mod switch {
    use super::*;

    unsafe extern "C" {
        fn ArtemisPhaseSupported() -> bool;
        fn ArtemisPhasePublish(samples: u16, period_ns: u32, lead_ns: i32, spread_ns: u32);
    }

    pub(crate) fn supported() -> bool {
        // SAFETY: the session capability is read atomically.
        unsafe { ArtemisPhaseSupported() }
    }

    pub(crate) fn publish(message: Message) {
        // SAFETY: the video owner is the only producer. Native code copies
        // these scalars into a mailbox for the existing control worker.
        unsafe {
            match message {
                Message::Report {
                    samples,
                    lead_ns,
                    spread_ns,
                } => ArtemisPhasePublish(samples, PERIOD as u32, lead_ns, spread_ns),
                Message::Release => ArtemisPhasePublish(0, 0, 0, 0),
            }
        }
    }
}

#[cfg(all(target_os = "horizon", feature = "switch-media"))]
pub(crate) use switch::{publish, supported};

#[cfg(test)]
mod tests;
