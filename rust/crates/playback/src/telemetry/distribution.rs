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

// Receiver state, separate from the sample windows swapped out by the HUD.
// Keep time in ninths of a microsecond so an RTP tick is exactly 100 units.
#[derive(Default)]
pub(super) struct CatchUp {
    assembly: u64,
    first: u64,
    remaining: u8,
}

impl CatchUp {
    const LIMIT: u64 = 5_000 * 9;
    const MAX_FRAMES: u8 = 4;

    fn residual(delay: u64, expected: u64, gap: u64) -> u64 {
        let early = expected.saturating_sub(gap);
        if early > Self::LIMIT {
            delay.saturating_sub(early)
        } else {
            0
        }
    }
}

impl Timings {
    pub(super) fn arrival(
        &mut self,
        carry: &mut CatchUp,
        prev: Option<Transport>,
        next: &Transport,
    ) -> Arrival {
        // Invalid or discontinuous samples break the chain. Valid RTP wrap is continuous.
        let prior = core::mem::take(carry);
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
        let expected = u64::from(ticks) * 100;
        let assembly = (next.enqueue_us - p.enqueue_us).saturating_mul(9);
        let first = (next.receive_us - p.receive_us).saturating_mul(9);

        // A fresh late assembly starts a new burst. Never integrate small
        // positive jitter or attribute a later, normally spaced GPU skip to it.
        if assembly > expected + CatchUp::LIMIT {
            carry.assembly = assembly - expected;
            carry.remaining = CatchUp::MAX_FRAMES;
        } else if prior.remaining > 0 {
            carry.assembly = CatchUp::residual(prior.assembly, expected, assembly);
            carry.remaining = prior.remaining - 1;
        }
        if carry.assembly <= CatchUp::LIMIT {
            *carry = CatchUp::default();
            return Arrival::OnTime;
        }
        // First packets can still be arriving late as assembly catches up.
        // Otherwise only retain evidence from the same compressed burst.
        carry.first = if first > expected + CatchUp::LIMIT {
            first - expected
        } else if assembly < expected && prior.remaining > 0 {
            CatchUp::residual(prior.first, expected, first)
        } else {
            0
        };
        if carry.first > CatchUp::LIMIT {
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
        let mut carry = CatchUp::default();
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
        assert_eq!(t.arrival(&mut carry, Some(p), &next), Arrival::OnTime);
        next.enqueue_us = 25_000;
        assert_eq!(t.arrival(&mut carry, Some(p), &next), Arrival::AssemblyLate);
        next.receive_us = 24_000;
        assert_eq!(
            t.arrival(&mut carry, Some(p), &next),
            Arrival::FirstPacketLate
        );
        next.number += 1;
        assert_eq!(t.arrival(&mut carry, Some(p), &next), Arrival::Unknown);
    }
    #[test]
    fn jitter_handles_rtp_wrap_bursts_missing_frames_and_silence() {
        let mut t = Timings::default();
        let mut carry = CatchUp::default();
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
            t.arrival(&mut carry, Some(p), &next);
            p = next;
        }
        assert_eq!(t.jitter.summarize(), Some([8., 12., 12.]));
        assert_eq!(t.jitter.summarize(), None);
        for i in 1..=100 {
            t.queue.push(i * 1000);
        }
        assert_eq!(t.queue.summarize(), Some([50.5, 95., 99.]));
    }

    fn frame(number: i32, first: u64, ready: u64) -> Transport {
        Transport {
            number,
            rtp_timestamp: (number as u32).wrapping_mul(1500),
            receive_us: first,
            enqueue_us: ready,
            ..Default::default()
        }
    }

    #[test]
    fn skipped_catch_up_picture_keeps_its_own_delivery_evidence_across_windows() {
        use super::super::Telemetry;
        use artemis_video::pacing::{FrameQueue, Pacing, SkipTiming};
        use std::time::Duration;

        // Relative times from a 60 FPS capture, then two variants with
        // the same assembly gaps but different first-packet evidence.
        for (packet_times, first, assembly) in [
            ([21_862, 49_009, 56_595], 1, 0),
            ([41_757, 46_515, 52_626], 1, 0),
            ([17_667, 34_334, 51_001], 0, 1),
        ] {
            let mut t = Telemetry::new();
            let mut q = FrameQueue::new(2, 60, Pacing::LowLatency);
            let ms = Duration::from_millis;
            t.received(&mut frame(578, 1_000, 7_487));
            let rtp = 578 * 1500;
            let mut shown = frame(579, packet_times[0], 48_244);
            shown.rtp_timestamp = rtp + 1486;
            t.received(&mut shown);
            q.push_with_arrival(579, ms(49), None, shown.arrival);
            assert_eq!(q.draw(ms(50), None).unwrap().0, 579);

            // A diagnostics reader can take the samples between the two pictures.
            let _ = core::mem::take(&mut t.timings);
            let mut skipped = frame(580, packet_times[1], 53_002);
            skipped.rtp_timestamp = rtp + 3011;
            t.received(&mut skipped);
            q.push_with_arrival(580, ms(54), None, skipped.arrival);
            let mut fresh = frame(581, packet_times[2], 59_113);
            fresh.rtp_timestamp = rtp + 4485;
            t.received(&mut fresh);
            assert_eq!(fresh.arrival, Arrival::OnTime);
            q.push_with_arrival(581, ms(60), None, fresh.arrival);
            assert_eq!(q.draw(ms(68), None).unwrap().0, 581);
            assert_eq!(
                q.stats().skip_timing,
                SkipTiming {
                    first,
                    assembly,
                    ..Default::default()
                }
            );
        }
    }

    #[test]
    fn normal_spacing_jitter_and_resets_do_not_inherit_a_stall() {
        use super::super::Telemetry;
        for boundary in 0..6 {
            let mut t = Telemetry::new();
            t.received(&mut frame(1, 1_000, 2_000));
            t.received(&mut frame(2, 81_000, 82_000));
            let mut next = frame(3, 86_000, 87_000);
            match boundary {
                0 => t.discard(1),
                1 => t.configure(60),
                2 => t.stop(),
                3 => next.number += 1,
                4 => next.receive_us = 0,
                _ => next = frame(3, 97_667, 98_667),
            }
            t.received(&mut next);
            assert_eq!(
                next.arrival,
                if (2..=4).contains(&boundary) {
                    Arrival::Unknown
                } else {
                    Arrival::OnTime
                }
            );
            let mut after = frame(
                next.number + 1,
                next.enqueue_us + 4_000,
                next.enqueue_us + 5_000,
            );
            t.received(&mut after);
            assert!(!matches!(
                after.arrival,
                Arrival::FirstPacketLate | Arrival::AssemblyLate
            ));
        }
        let mut t = Telemetry::new();
        for i in 1..=30 {
            let time = i as u64 * 18_000;
            let mut unit = frame(i, time, time + 1_000);
            t.received(&mut unit);
            if i > 1 {
                assert_eq!(unit.arrival, Arrival::OnTime);
            }
        }
    }

    #[test]
    fn burst_expires_even_if_a_long_pause_has_not_been_repaid() {
        use super::super::Telemetry;
        let mut t = Telemetry::new();
        t.received(&mut frame(1, 1_000, 2_000));
        for i in 0..=5 {
            let time = 500_000 + i as u64 * 5_000;
            let mut unit = frame(i + 2, time, time + 1_000);
            t.received(&mut unit);
            assert_eq!(
                unit.arrival,
                if i <= 4 {
                    Arrival::FirstPacketLate
                } else {
                    Arrival::OnTime
                }
            );
        }
    }
}
