//! Bound the work on receiver and decoder threads. Swap the preallocated
//! samples out once per diagnostics interval and sort only on the reader.
use super::Transport;
use alloc::vec::Vec;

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
    pub(super) fn arrival(&mut self, prev: Option<Transport>, next: &Transport) {
        let Some(p) = prev else { return };
        let ticks = next.rtp_timestamp.wrapping_sub(p.rtp_timestamp);
        if next.number != p.number.wrapping_add(1)
            || !(1..=90000).contains(&ticks)
            || p.enqueue_us == 0
            || next.enqueue_us < p.enqueue_us
        {
            return;
        }
        // Both timestamps are differences. Sender and client clocks need no offset sync.
        let expected = (u64::from(ticks) * 100 + 4) / 9;
        self.jitter
            .push((next.enqueue_us - p.enqueue_us).abs_diff(expected));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
