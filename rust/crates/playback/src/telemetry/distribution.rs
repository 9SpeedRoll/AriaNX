//! Bound the work on receiver and decoder threads. Swap the preallocated
//! samples out once per diagnostics interval and sort only on the reader.
use super::Transport;
use alloc::vec::Vec;
use artemis_video::pacing::Arrival;

#[derive(Debug)]
pub struct Samples(Vec<u64>);
impl Default for Samples {
    fn default() -> Self {
        Self(Vec::with_capacity(192))
    }
}
impl Samples {
    pub fn push(&mut self, us: u64) {
        if self.0.len() < 192 {
            self.0.push(us);
        }
    }
    pub fn summarize(&mut self) -> Option<[f64; 3]> {
        let n = self.0.len();
        if n == 0 {
            return None;
        }
        self.0.sort_unstable();
        let ms = |p: usize| self.0[(n * p).div_ceil(100) - 1] as f64 / 1000.;
        let stats = [
            self.0.iter().map(|v| *v as f64).sum::<f64>() / n as f64 / 1000.,
            ms(95),
            ms(99),
        ];
        self.0.clear();
        Some(stats)
    }
}

#[derive(Default)]
pub struct Timings {
    pub jitter: Samples,
    pub decode: Samples,
    pub queue: Samples,
}
impl Timings {
    pub(super) fn arrival(&mut self, prev: Option<Transport>, next: &Transport) -> Arrival {
        let Some(p) = prev else {
            return Arrival::Unknown;
        };
        let ticks = next.rtp_timestamp.wrapping_sub(p.rtp_timestamp);
        if next.number != p.number.wrapping_add(1)
            || !(1..=90000).contains(&ticks)
            || p.enqueue_us == 0
            || next.enqueue_us < p.enqueue_us
        {
            return Arrival::Unknown;
        }
        // Both timestamps are differences. Sender and client clocks need no offset sync.
        let expected = (u64::from(ticks) * 100 + 4) / 9;
        self.jitter
            .push((next.enqueue_us - p.enqueue_us).abs_diff(expected));
        // FEC, receive-thread scheduling and Wi-Fi can all affect these gaps.
        // A sender pause or missing clock isn't evidence of late delivery.
        if ticks >= 9000
            || p.receive_us == 0
            || p.receive_us > p.enqueue_us
            || next.receive_us < p.receive_us
            || next.receive_us > next.enqueue_us
        {
            return Arrival::Unknown;
        }
        let limit = u64::from(ticks) * 100 / 9 + 5000;
        if next.enqueue_us - p.enqueue_us <= limit {
            Arrival::OnTime
        } else if next.receive_us - p.receive_us > limit {
            Arrival::FirstPacketLate
        } else {
            Arrival::AssemblyLate
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arrival_separates_first_packet_and_assembly_delay() {
        let mut t = Timings::default();
        let p = Transport {
            number: 10,
            rtp_timestamp: 90_000,
            receive_us: 1000,
            enqueue_us: 2000,
            ..Default::default()
        };
        let mut next = Transport {
            number: 11,
            rtp_timestamp: 91_500,
            receive_us: 18_000,
            enqueue_us: 19_000,
            ..Default::default()
        };
        assert_eq!(t.arrival(Some(p), &next), Arrival::OnTime);
        next.enqueue_us = 25_000;
        assert_eq!(t.arrival(Some(p), &next), Arrival::AssemblyLate);
        next.receive_us = 24_000;
        assert_eq!(t.arrival(Some(p), &next), Arrival::FirstPacketLate);
        next.number += 1;
        assert_eq!(t.arrival(Some(p), &next), Arrival::Unknown);
    }
    #[test]
    fn jitter_handles_rtp_wrap_bursts_missing_frames_and_silence() {
        let mut t = Timings::default();
        let mut p = Transport {
            number: 1,
            rtp_timestamp: u32::MAX - 100,
            enqueue_us: 10,
            ..Default::default()
        };
        for (index, delta) in [(2, 16667), (3, 28667), (4, 4667), (7, 1500000)] {
            let next = Transport {
                number: index,
                rtp_timestamp: p.rtp_timestamp.wrapping_add(1500),
                enqueue_us: p.enqueue_us + delta,
                ..p
            };
            t.arrival(Some(p), &next);
            p = next;
        }
        assert_eq!(t.jitter.summarize(), Some([8., 12., 12.]));
        assert_eq!(t.jitter.summarize(), None);
        for i in 1..=100 {
            t.queue.push(i * 1000);
        }
        assert_eq!(t.queue.summarize(), Some([50.5, 95., 99.]));
    }
}
