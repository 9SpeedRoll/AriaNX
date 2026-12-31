//! Stream measurements share the channel's monotonic clock. Transport times
//! belong to Moonlight's clock and are only subtracted from each other.

use alloc::collections::VecDeque;
use artemis_benchmark::Arrived;
pub use artemis_benchmark::{Benchmark, DisplaySettings, LiteStatus, StreamSnapshot};
use artemis_stream::DecodeUnit;
use artemis_video::stats::{DecoderStats, Pipeline};
pub use artemis_video::{
    pacing::{FrameTiming, Pacing},
    stats::{Cadence, PassTimes},
};
use std::time::{Duration, Instant};

mod congestion;
mod diagnostics;
mod distribution;
#[cfg(test)]
mod scenarios;
pub use artemis_benchmark::{DeviceReadings, Link, RuntimeMetadata};
#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
pub use diagnostics::capture_device;
pub use diagnostics::{DeviceSampler, NetworkReadings, Probe, RoundTrip};
pub use distribution::{Samples, Timings};

/// Timing for one complete access unit. A zero host latency is unavailable.
#[derive(Debug, Default, Copy, Clone)]
pub struct Transport {
    pub arrival: artemis_video::pacing::Arrival,
    pub number: i32,
    pub bytes: u64,
    pub presentation_us: u64,
    pub receive_us: u64,
    pub enqueue_us: u64,
    pub host_latency_tenths_ms: u16,
    pub rtp_timestamp: u32,
    pub submitted: Duration,
}

impl From<&DecodeUnit<'_>> for Transport {
    fn from(unit: &DecodeUnit<'_>) -> Self {
        Self {
            arrival: Default::default(),
            number: unit.number,
            presentation_us: unit.presentation_us,
            receive_us: unit.receive_us,
            enqueue_us: unit.enqueue_us,
            host_latency_tenths_ms: unit.host_latency_tenths_ms,
            rtp_timestamp: unit.rtp_timestamp,
            bytes: unit
                .fragments
                .iter()
                .fold(0u64, |sum, f| sum.saturating_add(f.bytes.len() as u64)),
            submitted: Duration::ZERO,
        }
    }
}

/// A completed pipeline stage, timed from the same epoch as Log::elapsed.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct FrameStamp {
    /// Missing when FFmpeg's output PTS has no matching transport packet.
    pub number: Option<i32>,
    pub elapsed: Duration,
}

#[derive(Debug, Default, Copy, Clone)]
pub struct Metrics {
    /// Same monotonic epoch as the transport and frame stamps.
    pub sampled_at: Duration,
    /// Sequence gaps observed on input, even before a decode window closes.
    pub missing_frames: u64,
    pub snapshot: StreamSnapshot,
    pub last_received: Option<Transport>,
    pub last_decoded: Option<FrameStamp>,
    pub last_selected: Option<FrameStamp>,
    pub last_presented: Option<FrameStamp>,
    /// Longest interval ending in this log window between fresh presents
    /// in one stream, including IDR recovery. Zero until a pair completes.
    pub max_present_gap: Duration,
    pub received: u64,
    pub bytes: u64,
    pub accepted: u64,
    pub discarded_packets: u64,
    pub pending_packets: usize,
    pub need_idr: bool,
    pub generation: u64,
    pub decode_errors: u64,
    pub decoded: u64,
    pub presented: u64,
    pub host_latency_ms: Option<f64>,
    pub device: Option<DeviceReadings>,
    pub network: Option<NetworkReadings>,
    pub connection_poor: Option<bool>,
    /// Rises when repeated loss follows queueing delay on the link.
    pub queued_loss_warnings: u32,
    /// Missing frame numbers as a percentage of expected frames this window.
    pub frame_loss_percent: f64,
}

/// The newest received pictures, about half a second at 120 FPS. A late one is
/// explained by what arrived since the picture shown before it.
struct Received {
    ring: [Arrived; 64],
    next: usize,
    /// Times come from the transport clock, as in saved recordings.
    native: bool,
}

impl Default for Received {
    fn default() -> Self {
        let none = Arrived {
            number: -1,
            ..Default::default()
        };
        Self {
            ring: [none; 64],
            next: 0,
            native: false,
        }
    }
}

impl Received {
    fn push(&mut self, unit: &Transport) {
        // `submitted` also holds any delay on the way into this client, which
        // is not the network's. Never compare times from the two clocks.
        let native = unit.enqueue_us != 0;
        if native != self.native {
            *self = Self {
                native,
                ..Self::default()
            };
        }
        self.ring[self.next] = Arrived {
            number: i64::from(unit.number),
            ready_us: if native {
                unit.enqueue_us as i64
            } else {
                unit.submitted.as_micros() as i64
            },
            rtp: unit.rtp_timestamp,
            host_us: i64::from(unit.host_latency_tenths_ms) * 100,
            // Repairs are only counted between two telemetry samples.
            repaired: false,
        };
        self.next = (self.next + 1) % self.ring.len();
    }

    #[cfg(any(test, feature = "ffmpeg"))]
    fn iter(&self) -> impl Iterator<Item = Arrived> + '_ {
        let (newer, older) = self.ring.split_at(self.next);
        older.iter().chain(newer).copied()
    }
}

pub(super) struct Telemetry {
    epoch: Instant,
    received: Received,
    congestion: congestion::Congestion,
    delivery: artemis_video::delivery::Delivery,
    timings: Timings,
    catch_up: distribution::CatchUp,
    decoder: DecoderStats,
    pipeline: Pipeline,
    metrics: Metrics,
    host_samples: u64,
    #[cfg(feature = "ffmpeg")]
    last_probe: Option<Duration>,
    // Outstanding presentation timestamps include reorder delay and the
    // bounded input queue. Evict old metadata if a codec silently drops data.
    pending: VecDeque<Transport>,
    #[cfg(feature = "ffmpeg")]
    delay: owner::Delay,
    // The packet in the active codec call. An output can have a different PTS.
    #[cfg(feature = "ffmpeg")]
    pub(crate) decoding: Option<(i32, Duration)>,
    #[cfg(feature = "ffmpeg")]
    renderer: artemis_video::stats::RendererStats,
}

impl Telemetry {
    pub(super) fn new() -> Self {
        Self {
            epoch: Instant::now(),
            received: Default::default(),
            congestion: Default::default(),
            delivery: Default::default(),
            timings: Timings::default(),
            catch_up: Default::default(),
            decoder: DecoderStats::default(),
            pipeline: Pipeline::default(),
            metrics: Metrics::default(),
            host_samples: 0,
            #[cfg(feature = "ffmpeg")]
            last_probe: None,
            pending: VecDeque::with_capacity(64),
            #[cfg(feature = "ffmpeg")]
            delay: Default::default(),
            #[cfg(feature = "ffmpeg")]
            decoding: None,
            #[cfg(feature = "ffmpeg")]
            renderer: Default::default(),
        }
    }

    pub(super) fn configure(&mut self, fps: u32) {
        self.catch_up = Default::default();
        // One channel is one session. Keep startup offsets relative to channel
        // creation, including time spent negotiating the initial connection.
        self.received = Default::default();
        self.delivery.reset_window();
        self.decoder = DecoderStats::new(fps);
        self.metrics.network = None;
        self.metrics.connection_poor = None;
        self.metrics.queued_loss_warnings = 0;
        self.congestion = Default::default();
        self.metrics.snapshot.decode = Default::default();
        self.metrics.frame_loss_percent = 0.0;
        #[cfg(feature = "ffmpeg")]
        {
            self.delay = owner::Delay::new(fps);
            self.last_probe = None;
        }
    }

    pub(super) fn failed(&mut self) {
        self.metrics.decode_errors += 1;
    }

    pub(super) fn discard(&mut self, queued: usize) {
        self.catch_up = Default::default();
        #[cfg(feature = "ffmpeg")]
        {
            self.decoding = None;
        }
        self.metrics.discarded_packets += queued as u64;
        self.pending.clear();
    }

    pub(super) fn stop(&mut self) {
        self.catch_up = Default::default();
        // An IDR request changes decoder generation but the viewer still
        // sees one continuous stall. Break the interval chain only on stop
        // or reconfiguration. Completed gaps stay until the log is taken.
        self.received = Default::default();
        self.delivery.reset_window();
        self.metrics.last_received = None;
        self.metrics.last_decoded = None;
        self.metrics.snapshot.decoded_video = None;
        self.metrics.last_selected = None;
        self.metrics.last_presented = None;
    }

    pub(super) fn received(&mut self, unit: &mut Transport) {
        unit.submitted = self.epoch.elapsed();
        if unit.enqueue_us != 0 {
            self.metrics.queued_loss_warnings =
                self.congestion
                    .observe(unit.number, unit.rtp_timestamp, unit.enqueue_us);
        }
        let first = Duration::from_micros(unit.receive_us);
        let ready = Duration::from_micros(unit.enqueue_us);
        let transport = (unit.enqueue_us != 0 && ready >= first).then_some((first, ready));
        let assembly = ready
            .saturating_sub(first)
            .as_millis()
            .min(u32::MAX as u128) as u32;
        self.delivery
            .record(unit.number as u32, unit.rtp_timestamp, unit.enqueue_us);
        self.pipeline
            .received(unit.submitted, unit.bytes, transport);
        self.decoder
            .received(unit.submitted, unit.number as u32, unit.bytes, assembly);
        self.metrics.received += 1;
        self.metrics.bytes = self.metrics.bytes.saturating_add(unit.bytes);
        unit.arrival = self
            .timings
            .arrival(&mut self.catch_up, self.metrics.last_received, unit);
        self.metrics.last_received = Some(*unit);
        self.received.push(unit);
        if unit.host_latency_tenths_ms != 0 {
            self.host_samples += 1;
            let mean = self.metrics.host_latency_ms.get_or_insert(0.0);
            *mean +=
                (f64::from(unit.host_latency_tenths_ms) / 10.0 - *mean) / self.host_samples as f64;
        }
    }

    pub(super) fn accept(&mut self, unit: Transport) {
        self.metrics.accepted += 1;
        if self.pending.len() == 64 {
            self.pending.pop_front();
        }
        self.pending.push_back(unit);
    }
}

impl crate::State {
    fn metrics(&self) -> Metrics {
        let mut metrics = self.telemetry.metrics;
        metrics.sampled_at = self.telemetry.epoch.elapsed();
        metrics.missing_frames = self.telemetry.decoder.missing_frames();
        metrics.snapshot.pipeline = self.telemetry.pipeline.snapshot();
        let mut delivery = self.telemetry.delivery.stats();
        if metrics.last_received.is_none_or(|unit| {
            metrics.sampled_at.saturating_sub(unit.submitted) >= Duration::from_millis(100)
        }) {
            delivery.steady_fps = None;
        }
        metrics.snapshot.delivery = Some(delivery);
        metrics.pending_packets = self.pending.len();
        metrics.need_idr = self.need_idr;
        metrics.generation = self.generation;
        metrics
    }
}

impl crate::Receiver {
    /// A weak, nonblocking reader. Do not keep a stream alive or wait on
    /// the decoder while diagnosing an unresponsive presentation thread.
    pub fn progress_reader(&self) -> impl Fn() -> Option<Metrics> + Send + 'static {
        let state = alloc::sync::Arc::downgrade(&self.state);
        move || {
            let state = state.upgrade()?;
            let guard = state.0.try_lock().ok()?;
            Some(guard.metrics())
        }
    }

    pub fn metrics(&self) -> Metrics {
        self.state.lock().metrics()
    }
}

#[derive(Debug, Copy, Clone)]
pub struct Log {
    pub elapsed: Duration,
    pub metrics: Metrics,
    pub cadence: Cadence,
}

impl core::fmt::Display for Log {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let m = &self.metrics;
        let s = &m.snapshot;
        let c = &self.cadence;
        write!(f, "video t={:.3}s rx={} bytes={} decode={} present={} fps={:.1}/{:.1}/{:.1} mbps={:.2} lost={} rejected={} discarded={} errors={} queue={}/{} skipped={} overflow={} empty={} holds={} wait={:.2}ms pipeline={:.2}ms host=",
            self.elapsed.as_secs_f64(), m.received, m.bytes, m.decoded, m.presented,
            s.decode.received_fps, s.decode.decoded_fps, s.render.rendered_fps, s.pipeline.video_mbps,
            s.decode.network_dropped_frames, m.received.saturating_sub(m.accepted), m.discarded_packets, m.decode_errors,
            s.queue.depth, s.queue_target, s.queue.skipped, s.queue.overflow, s.queue.empty, s.queue.scheduled_holds,
            s.pipeline.queue_wait.mean, s.pipeline.client_pipeline.mean)?;
        match m.host_latency_ms {
            Some(ms) => write!(f, "{ms:.2}ms")?,
            None => f.write_str("n/a")?,
        }
        m.write_diagnostics(f)?;
        write!(
            f,
            " cadence={}/{}/{} max_gap={:.2}ms max_age={:.2}ms",
            c.frames, c.outputs, c.fresh, c.draws.max_ms, c.age_max_ms
        )
    }
}

#[cfg(feature = "ffmpeg")]
pub(crate) mod owner;
#[cfg(feature = "ffmpeg")]
pub use owner::{Decoded, ScheduledFrame};

#[cfg(test)]
mod received_tests {
    use super::*;
    use artemis_benchmark::{Cause, LinkSample, Origin, Shown};
    use std::vec::Vec;

    /// 60 FPS on time, except for picture 30. Returns the live cause and the
    /// one a recording of the same pictures gives.
    fn causes(handoff_us: u64, network_us: u64, native: bool) -> [Cause; 2] {
        let mut ring = Received::default();
        let mut saved = Vec::new();
        let mut shown = Vec::new();
        for i in 0..=30u64 {
            let late = |us| if i == 30 { us } else { 0 };
            // The transport clock starts earlier than this client's.
            let arrived = 1_000_000 + i * 16_667 + late(network_us);
            let submitted = arrived + 200 + late(handoff_us);
            let unit = Transport {
                number: 100 + i as i32,
                rtp_timestamp: (i * 1500) as u32,
                host_latency_tenths_ms: 30,
                enqueue_us: if native { arrived + 77_000_000 } else { 0 },
                submitted: Duration::from_micros(submitted),
                ..Default::default()
            };
            ring.push(&unit);
            saved.push(Arrived {
                number: i64::from(unit.number),
                ready_us: unit.enqueue_us as i64,
                rtp: unit.rtp_timestamp,
                host_us: 3000,
                repaired: false,
            });
            shown.push(Shown {
                number: i64::from(unit.number),
                ready_us: submitted as i64,
                at_us: submitted as i64 + 8000,
            });
        }
        let cause = |arrivals: Vec<Arrived>| {
            let none: [LinkSample; 0] = [];
            Origin::find(16_667, shown[29], shown[30], arrivals).cause(none.iter())
        };
        [cause(ring.iter().collect()), cause(saved)]
    }

    #[test]
    fn a_slow_handoff_is_processing_live_and_in_the_recording() {
        assert_eq!(causes(50_000, 0, true), [Cause::Processing; 2]);
        assert_eq!(causes(0, 50_000, true), [Cause::Waiting; 2]);
        // Without native times the submission is the best there is.
        assert_eq!(causes(0, 50_000, false)[0], Cause::Waiting);
    }

    #[test]
    fn a_clock_change_starts_the_history_again() {
        let mut ring = Received::default();
        for (number, enqueue_us) in [(1, 0), (2, 0), (3, 9_000_000)] {
            ring.push(&Transport {
                number,
                enqueue_us,
                ..Default::default()
            });
        }
        let kept: Vec<_> = ring.iter().filter(|a| a.number >= 0).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!((kept[0].number, kept[0].ready_us), (3, 9_000_000));
    }
}
