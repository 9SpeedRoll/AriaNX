//! Telemetry for the in-process route. The worker owns all hot counters.
//! The only cross-thread handoff is a bounded snapshot once per second.
use std::{sync::OnceLock, time::Instant};
use tsnx_core::netstack::Netstack;

pub(crate) const SOCKET_BYTES: usize = 512 * 1024;
pub(crate) const SHARED_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const DRAIN: usize = 256;

// Worker-local timing. No reads of the clock when diagnostic logging is off.
#[derive(Clone, Copy, Default, Debug)]
pub struct Stage {
    pub calls: u64,
    pub total_us: u64,
    pub max_us: u64,
}
impl Stage {
    pub(crate) fn finish(&mut self, start: Option<u64>) {
        if let Some(start) = start {
            let elapsed = clock_us().saturating_sub(start);
            self.calls += 1;
            self.total_us += elapsed;
            self.max_us = self.max_us.max(elapsed);
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Stages {
    pub control: Stage,
    /// Dispatch, connection setup and stream service for the same slowest turn.
    pub slow_control_us: [u64; 3],
    pub idle_skipped: u64,
    pub recv: Stage,
    pub ingest: Stage,
    pub relay: Stage,
    pub flush: Stage,
    pub wait: Stage,
}

impl Stages {
    pub(crate) fn record_control(&mut self, start: u64, dispatch: u64, connect: u64, end: u64) {
        let elapsed = end - start;
        self.control.calls += 1;
        self.control.total_us += elapsed;
        if elapsed > self.control.max_us {
            self.control.max_us = elapsed;
            self.slow_control_us = [dispatch - start, connect - dispatch, end - connect];
        }
    }
}

pub(crate) fn clock_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}
pub(crate) fn configure(net: &mut Netstack) {
    net.set_budget(SHARED_BYTES);
    net.configure_udp(SOCKET_BYTES, clock_us);
}

/// Counts and peaks since route activation. Packet age covers virtual UDP
/// enqueue through successful loopback send, not transit or video decoding.
#[derive(Clone, Copy, Default, Debug)]
pub struct UdpReport {
    pub stages: Stages,
    pub interval: u64,
    pub socket_bytes: Option<u32>,
    pub direct_enabled: bool,
    pub peak_socket: usize,
    pub peak_shared: usize,
    pub socket_evictions: u64,
    pub budget_evictions: u64,
    pub rejected: u64,
    pub forwarded: u64,
    pub forward_errors: u64,
    pub send_batches: u64,
    pub send_batched: u64,
    pub send_fallback: u64,
    pub send_disabled: bool,
    pub video_queued: u64,
    pub video_evicted: u64,
    pub video_peak: usize,
    pub upstream_errors: u64,
    pub unexpected_source: u64,
    pub full_drains: u64,
    pub tunnel_send_errors: u64,
    pub tunnel_recv_errors: u64,
    pub worker_cores: u32,
    pub outer_packets: u64,
    pub batch_calls: u64,
    pub batched_packets: u64,
    pub batch_disabled: bool,
    pub outer_full: u64,
    pub age: Option<Age>,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Age {
    pub samples: u64,
    pub mean_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

// 125 us buckets. Overflow reports the actual interval maximum as a
// conservative bound. Constant work per packet, no sampling or sorting.
struct Ages {
    bins: Box<[u32]>,
    samples: u64,
    sum: u64,
    max: u64,
}

impl Default for Ages {
    fn default() -> Self {
        Self {
            bins: vec![0; 1024].into_boxed_slice(),
            samples: 0,
            sum: 0,
            max: 0,
        }
    }
}
impl Ages {
    fn push(&mut self, age: u64) {
        let index = (age / 125).min(1023) as usize;
        self.bins[index] += 1;
        self.samples += 1;
        self.sum += age;
        self.max = self.max.max(age);
    }
    fn take(&mut self) -> Option<Age> {
        if self.samples == 0 {
            return None;
        }
        let rank = (self.samples * 99).div_ceil(100);
        let mut count = 0;
        let mut p99 = self.max;
        for (i, &n) in self.bins.iter().enumerate() {
            count += u64::from(n);
            if count >= rank {
                if i < 1023 {
                    p99 = p99.min((i as u64 + 1) * 125 - 1);
                }
                break;
            }
        }
        let age = Age {
            samples: self.samples,
            mean_us: self.sum / self.samples,
            p99_us: p99,
            max_us: self.max,
        };
        self.bins.fill(0);
        self.samples = 0;
        self.sum = 0;
        self.max = 0;
        Some(age)
    }
}
#[derive(Default)]
pub(crate) struct Stats {
    pub counters: UdpReport,
    ages: Ages,
}
impl Stats {
    pub fn sent(&mut self, queued: u64) {
        self.counters.forwarded += 1;
        self.ages.push(clock_us().saturating_sub(queued));
    }
    pub fn snapshot(&mut self, net: &mut Netstack) -> UdpReport {
        let p = net.take_udp_pressure();
        let r = &mut self.counters;
        r.interval += 1;
        r.peak_socket = r.peak_socket.max(p.peak_socket);
        r.peak_shared = r.peak_shared.max(p.peak_shared);
        r.socket_evictions += p.socket_evicted;
        r.budget_evictions += p.budget_evicted;
        r.rejected += p.rejected;
        r.upstream_errors += p.tx_full;
        r.age = self.ages.take();
        *r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interval_age_is_bounded_and_idle_does_not_reuse_a_measurement() {
        let mut a = Ages::default();
        assert!(a.take().is_none());
        for _ in 0..99 {
            a.push(300);
        }
        a.push(200000);
        let r = a.take().unwrap();
        assert_eq!(r.samples, 100);
        assert_eq!(r.mean_us, 2297);
        assert_eq!(r.p99_us, 374);
        assert_eq!(r.max_us, 200000);
        assert!(a.take().is_none());
        a.push(201000);
        assert_eq!(a.take().unwrap().p99_us, 201000);
    }
}
