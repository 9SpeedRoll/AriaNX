use super::{
    Benchmark, DisplaySettings, Duration, FrameTiming, Instant, LiteStatus, Log, Metrics, Pacing,
    PassTimes, Transport,
};
use crate::{Player, Receiver};
use alloc::vec::Vec;
use artemis_benchmark::PerformanceLite;
use artemis_decoder::{
    ffmpeg::{Error, Frame},
    Config,
};
use artemis_video::pacing::{FrameQueue, QueueStats};

/// DecoderStats estimates backlog from all received units. Locally rejected
/// units can never produce a frame. Measure actual outstanding units instead
/// so a single recovery cannot permanently increase the reported delay.
#[derive(Default)]
pub(super) struct Delay {
    interval_ms: u64,
    pending_ms: u64,
    outputs: u64,
    prior_ms: u64,
    prior_outputs: u64,
}

impl Delay {
    pub(super) fn new(fps: u32) -> Self {
        Self {
            interval_ms: 1000 / u64::from(fps.max(1)),
            ..Self::default()
        }
    }

    fn record(
        &mut self,
        pending: usize,
        outputs: usize,
        window: Option<&mut artemis_video::stats::DecodeStats>,
    ) {
        if outputs == 0 {
            return;
        }
        self.pending_ms += pending as u64 * self.interval_ms;
        self.outputs += outputs as u64;
        if let Some(window) = window {
            window.current.decoder_delay_ms = self.pending_ms as f64 / self.outputs as f64;
            window.session.decoder_delay_ms =
                self.prior_ms as f64 / self.prior_outputs.max(1) as f64;
            self.prior_ms += core::mem::take(&mut self.pending_ms);
            self.prior_outputs += core::mem::take(&mut self.outputs);
        }
    }
}

#[derive(Debug, Copy, Clone)]
pub struct Decoded {
    pub transport: Option<Transport>,
    pub timing: FrameTiming,
}

pub struct ScheduledFrame {
    pub frame: Frame,
    pub decoded: Decoded,
    pub selected: Duration,
    generation: u64,
}

struct Queue {
    generation: u64,
    frames: FrameQueue<(Frame, Decoded)>,
}

pub(crate) struct Owner {
    epoch: Instant,
    pub(crate) batch: Vec<Decoded>,
    queue: Option<Queue>,
    retired: QueueStats,
    pacing: Pacing,
    period: Duration,
    next: Duration,
    last_log: Duration,
    lite: PerformanceLite,
}

impl Owner {
    pub(crate) fn new(receiver: &Receiver) -> Self {
        Self {
            epoch: receiver.state.lock().telemetry.epoch,
            batch: Vec::with_capacity(4),
            queue: None,
            retired: QueueStats::default(),
            pacing: Pacing::default(),
            period: Duration::from_secs_f64(1.0 / 60.0),
            next: Duration::ZERO,
            last_log: Duration::ZERO,
            lite: PerformanceLite::default(),
        }
    }

    fn totals(&self) -> QueueStats {
        let old = self.retired;
        let Some(queue) = &self.queue else {
            return old;
        };
        let mut q = queue.frames.stats();
        q.overflow += old.overflow;
        q.skipped += old.skipped;
        q.empty += old.empty;
        q.selected += old.selected;
        q.early += old.early;
        q.resyncs += old.resyncs;
        q.scheduled_holds += old.scheduled_holds;
        q.max_push_burst = q.max_push_burst.max(old.max_push_burst);
        let r = &mut q.recoveries;
        r.within_2_ms += old.recoveries.within_2_ms;
        r.within_5_ms += old.recoveries.within_5_ms;
        r.later += old.recoveries.later;
        r.assembled += old.recoveries.assembled;
        r.decoded += old.recoveries.decoded;
        r.longest_ms = r.longest_ms.max(old.recoveries.longest_ms);
        q
    }

    pub(crate) fn clear(&mut self) {
        self.batch.clear();
        self.retired = self.totals();
        self.retired.depth = 0;
        self.queue = None;
        self.next = Duration::ZERO;
    }

    pub(crate) fn begin(&mut self, generation: u64, config: Config) -> Duration {
        if self
            .queue
            .as_ref()
            .is_none_or(|q| q.generation != generation)
        {
            self.clear();
            self.queue = Some(Queue {
                generation,
                frames: FrameQueue::new(config.queue_depth.into(), config.fps, self.pacing),
            });
        }
        self.batch.clear();
        self.epoch.elapsed()
    }

    pub(crate) fn begin_drain(&mut self) -> Duration {
        self.clear();
        self.epoch.elapsed()
    }

    pub(crate) fn decoded(
        &mut self,
        receiver: &Receiver,
        generation: u64,
        start: Duration,
        frames: &[Frame],
    ) {
        let now = self.epoch.elapsed();
        self.batch.clear();
        self.batch.reserve(frames.len());
        let mut state = receiver.state.lock();
        if state.generation != generation {
            return;
        }
        let t = &mut state.telemetry;
        let us = now.saturating_sub(start).as_micros() as u64;
        let mut window = t.decoder.decoded(now, frames.len() as u32, us);
        t.metrics.decoded += frames.len() as u64;
        for frame in frames {
            let transport = frame
                .pts()
                .and_then(|pts| u64::try_from(pts).ok())
                .and_then(|pts| {
                    t.pending
                        .iter()
                        .position(|unit| unit.presentation_us == pts)
                })
                .and_then(|index| t.pending.remove(index));
            let timing = FrameTiming {
                network_complete: transport.map_or(start, |unit| unit.submitted),
                decode_done: now,
            };
            t.pipeline.decoded(timing);
            self.batch.push(Decoded { transport, timing });
        }
        t.delay
            .record(t.pending.len(), frames.len(), window.as_mut());
        if let Some(window) = window {
            t.metrics.record_window(window);
        }
    }

    // Ignore excess owner polls. A long stall advances to one real draw,
    // without replaying missed refreshes as a burst of empty draws.
    fn due(&mut self, now: Duration) -> bool {
        if now < self.next {
            return false;
        }
        self.next = if self.next.is_zero() || now - self.next >= self.period {
            now + self.period
        } else {
            self.next + self.period
        };
        true
    }
}

impl Metrics {
    fn record_window(&mut self, window: artemis_video::stats::DecodeStats) {
        self.frame_loss_percent = window.loss_percent_since(&self.snapshot.decode);
        self.snapshot.decode = window;
    }
}

impl Player {
    /// Metadata aligned with the most recent pump output, in display order.
    pub fn decoded_batch(&self) -> &[Decoded] {
        &self.owner.batch
    }

    /// Call before pumping. Changing modes retires buffered pictures.
    pub fn set_pacing(&mut self, pacing: Pacing, refresh_hz: u32) {
        self.owner.clear();
        self.owner.pacing = pacing;
        self.owner.period = Duration::from_secs_f64(1.0 / refresh_hz.clamp(1, 1000) as f64);
    }

    /// Drain at most the backlog present at entry. Select at most one fresh
    /// picture per refresh. None keeps the previous display contents.
    pub fn pump_scheduled(&mut self) -> Result<Option<ScheduledFrame>, Error> {
        let backlog = self.receiver.state.lock().pending.len();
        for _ in 0..backlog.max(1) {
            let Some(frames) = self.pump_frames()? else {
                break;
            };
            let Some(queue) = &mut self.owner.queue else {
                continue;
            };
            for (frame, decoded) in frames.into_iter().zip(self.owner.batch.iter().copied()) {
                queue.frames.push(
                    (frame, decoded),
                    decoded.timing.decode_done,
                    Some(decoded.timing),
                );
            }
        }
        let now = self.owner.epoch.elapsed();
        if !self.is_live() {
            self.owner.clear();
            return Ok(None);
        }
        if !self.owner.due(now) {
            return Ok(None);
        }
        let cost = self
            .receiver
            .state
            .lock()
            .telemetry
            .pipeline
            .snapshot()
            .present_cost;
        let Some(queue) = &mut self.owner.queue else {
            return Ok(None);
        };
        let Some(((frame, decoded), _)) = queue.frames.draw(now, cost) else {
            return Ok(None);
        };
        if !self.receiver.is_current(queue.generation) {
            return Ok(None);
        }
        Ok(Some(ScheduledFrame {
            frame,
            decoded,
            selected: now,
            generation: queue.generation,
        }))
    }

    /// Commit only successful presentations. GPU submit and pass timings are
    /// optional microsecond measurements. Device failures never count as draws.
    pub fn presented(
        &mut self,
        frame: ScheduledFrame,
        direct: bool,
        passes: PassTimes,
        gpu_submit_us: Option<u64>,
    ) {
        self.record_presentation(&frame, direct, passes, gpu_submit_us);
    }

    /// A retained picture can be redrawn during network stalls, but must
    /// never cross a decoder reset or stream reconfiguration.
    pub fn can_redraw(&self, frame: &ScheduledFrame) -> bool {
        self.receiver.is_current(frame.generation) && self.is_live()
    }

    /// Call only for the initial presentation. Changing a menu over the
    /// same picture must not count as new video or change pacing. Returns
    /// false if the picture was invalidated before the draw completed.
    pub fn record_presentation(
        &mut self,
        frame: &ScheduledFrame,
        direct: bool,
        passes: PassTimes,
        gpu_submit_us: Option<u64>,
    ) -> bool {
        let now = self.owner.epoch.elapsed();
        let mut state = self.receiver.state.lock();
        if state.generation != frame.generation {
            return false;
        }
        let t = &mut state.telemetry;
        let render_ms = now.saturating_sub(frame.selected).as_secs_f64() * 1000.0;
        t.pipeline.selected(frame.selected, frame.decoded.timing);
        t.pipeline.presented(
            now,
            render_ms,
            gpu_submit_us.map_or(f64::NAN, |us| us as f64 / 1000.0),
        );
        if let Some(window) = t.renderer.rendered(frame.selected, now, direct, passes) {
            t.metrics.snapshot.render = window;
        }
        t.metrics.presented += 1;
        true
    }

    pub fn metrics(&self) -> Metrics {
        let mut metrics = self.receiver.metrics();
        metrics.snapshot.queue = self.owner.totals();
        if let Some(q) = &self.owner.queue {
            metrics.snapshot.queue_target = q.frames.target_depth();
        }
        metrics
    }

    pub fn refresh_lite(&mut self, settings: DisplaySettings) -> LiteStatus {
        let metrics = self.metrics();
        let mut status = self.owner.lite.refresh(&metrics.snapshot, settings);
        metrics.annotate(&mut status);
        status
    }

    /// Feed the overlay-owned benchmark on every loop, even with the menu
    /// closed. Benchmark::tick gates samples to its 250 ms interval.
    pub fn tick_benchmark(&self, benchmark: &mut Benchmark) -> bool {
        if !benchmark.running() || !self.is_live() {
            return false;
        }
        let metrics = self.metrics();
        benchmark.tick(
            self.owner.epoch.elapsed().as_millis() as u64,
            Some(&metrics.snapshot),
        )
    }

    /// At most one cadence log per interval. Formatting runs outside callbacks.
    pub fn take_log(&mut self, interval: Duration) -> Option<Log> {
        let elapsed = self.owner.epoch.elapsed();
        if elapsed.saturating_sub(self.owner.last_log) < interval {
            return None;
        }
        self.owner.last_log = elapsed;
        let metrics = self.metrics();
        let cadence = self.receiver.state.lock().telemetry.pipeline.take_cadence();
        Some(Log {
            elapsed,
            metrics,
            cadence,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_loss_uses_window_deltas_and_ignores_local_queue_discards() {
        use artemis_video::stats::DecodeStats;
        let mut metrics = Metrics {
            discarded_packets: 10,
            ..Metrics::default()
        };
        let mut window = DecodeStats {
            total_received_frames: 44,
            network_dropped_frames: 12,
            ..DecodeStats::default()
        };
        metrics.record_window(window);
        assert_eq!(metrics.frame_loss_percent, 0.0);
        window.total_received_frames += 19;
        window.network_dropped_frames += 1;
        metrics.record_window(window);
        assert_eq!(metrics.frame_loss_percent, 5.0);
        metrics.record_window(window);
        assert_eq!(metrics.frame_loss_percent, 0.0);
    }

    #[test]
    fn polling_never_backfills_missed_refreshes() {
        let (_tx, receiver) = crate::channel(2).unwrap();
        let mut owner = Owner::new(&receiver);
        owner.period = Duration::from_millis(16);
        let millis = Duration::from_millis;
        assert!(owner.due(millis(0)));
        assert!(!owner.due(millis(2)));
        assert!(!owner.due(millis(15)));
        assert!(owner.due(millis(17)));
        assert!(owner.due(millis(32)));
        assert!(owner.due(millis(1000)));
        assert!(!owner.due(millis(1001)));
        assert!(owner.due(millis(1016)));
    }
}
