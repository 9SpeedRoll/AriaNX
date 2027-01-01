use super::{
    Benchmark, DisplaySettings, Duration, FrameStamp, FrameTiming, Instant, LiteStatus, Log,
    Metrics, Pacing, PassTimes, Transport,
};
use crate::{Player, Receiver};
use alloc::vec::Vec;
use artemis_benchmark::{DecodeTrace, Origin, PerformanceLite, Shown};
use artemis_decoder::{
    ffmpeg::{Error, Frame},
    Config, Platform,
};
use artemis_video::pacing::{FrameQueue, FrameTuning, QueueStats};

mod balanced;
mod display_clock;
mod recovery;

const PERIOD_60: Duration = Duration::from_nanos(16_666_667);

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
    /// Start of the decode invocation that emitted this picture.
    pub worker_start: Duration,
}

impl Decoded {
    fn stamp(self, elapsed: Duration) -> FrameStamp {
        FrameStamp {
            number: self.transport.map(|unit| unit.number),
            elapsed,
        }
    }
}

pub struct ScheduledFrame {
    pub frame: Frame,
    pub decoded: Decoded,
    pub selected: Duration,
    recorded: core::cell::Cell<bool>,
    recovery_spent: core::cell::Cell<bool>,
    /// Decoder generation this picture belongs to. Copy it out before a
    /// long-lived borrow of the queue or retained frame would block a reset.
    pub generation: u64,
}

struct Queue {
    generation: u64,
    desktop_wake: bool,
    source_fps: u32,
    frames: FrameQueue<(Frame, Decoded)>,
}

pub(crate) struct Owner {
    epoch: Instant,
    trace: Option<DecodeTrace>,
    pub(crate) batch: Vec<Decoded>,
    queue: Option<Queue>,
    retired: QueueStats,
    pacing: Pacing,
    pub(crate) interactive: bool,
    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) event_wake: bool,
    tuning: FrameTuning,
    adaptive_reserve: bool,
    clock: display_clock::DisplayClock,
    period: Duration,
    next: Duration,
    empty_slot: bool,
    reuse_after: Duration,
    motion_spacing: bool,
    spacing_until: Option<Duration>,
    balanced: balanced::Recovery,
    prepared_due: Option<Duration>,
    recovery: Option<recovery::Request>,
    recovery_event: Option<[i64; 6]>,
    last_log: Duration,
    last_display: (Duration, Option<u32>),
    last_shown: Option<Shown>,
    late: Option<Origin>,
    lite: PerformanceLite,
}

impl Owner {
    pub(crate) fn new(receiver: &Receiver) -> Self {
        Self {
            epoch: receiver.state.lock().telemetry.epoch,
            trace: None,
            batch: Vec::with_capacity(4),
            queue: None,
            retired: QueueStats::default(),
            pacing: Pacing::default(),
            interactive: false,
            #[cfg(any(windows, target_os = "linux"))]
            event_wake: false,
            tuning: FrameTuning::default(),
            adaptive_reserve: false,
            clock: Default::default(),
            period: Duration::from_secs_f64(1.0 / 60.0),
            next: Duration::ZERO,
            empty_slot: false,
            reuse_after: Duration::ZERO,
            motion_spacing: false,
            spacing_until: None,
            balanced: balanced::Recovery::default(),
            prepared_due: None,
            recovery: None,
            recovery_event: None,
            last_log: Duration::ZERO,
            last_display: (Duration::ZERO, None),
            last_shown: None,
            late: None,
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
        q.skip_timing.merge(old.skip_timing);
        q.empty += old.empty;
        q.selected += old.selected;
        q.early += old.early;
        q.resyncs += old.resyncs;
        q.scheduled_holds += old.scheduled_holds;
        q.max_push_burst = q.max_push_burst.max(old.max_push_burst);
        let r = &mut q.recoveries;
        r.unknown_arrival += old.recoveries.unknown_arrival;
        r.quick_runs += old.recoveries.quick_runs;
        r.received_by_first += old.recoveries.received_by_first;
        r.decoded_by_first += old.recoveries.decoded_by_first;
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
        self.clock.reset_phase();
        self.retired = self.totals();
        self.retired.depth = 0;
        self.queue = None;
        self.prepared_due = None;
        self.recovery = None;
        // A reset during a wait still spends the arm's only attempt.
        self.abort_recovery();
        self.next = Duration::ZERO;
        self.empty_slot = false;
        self.reuse_after = Duration::ZERO;
        self.spacing_until = None;
        self.balanced = balanced::Recovery::default();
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
                // Long 1080p60 replays lost cadence despite better median
                // latency. Keep the original schedule above a 720p workload.
                desktop_wake: !self.pacing.policy().uses_credit()
                    && matches!(config.fps, 30 | 60)
                    && config.width.saturating_mul(config.height) <= 1280 * 720,
                source_fps: config.fps,
                frames: self.frame_queue(
                    Platform::current(),
                    config.queue_depth.into(),
                    config.fps,
                ),
            });
        }
        self.batch.clear();
        self.epoch.elapsed()
    }

    fn switch_60(&self, platform: Platform, fps: u32) -> bool {
        platform == Platform::Switch && fps == 60 && self.period == PERIOD_60
    }

    fn aligned_60(&self, platform: Platform) -> bool {
        platform == Platform::Switch && self.period == PERIOD_60 && self.clock.due.is_some()
    }

    fn frame_queue<T>(&self, platform: Platform, depth: usize, fps: u32) -> FrameQueue<T> {
        // These age and reserve rules were measured on the Switch 60/60
        // timer. Keep other display rates on their own cadence and clock.
        let switch_60 = self.switch_60(platform, fps);
        FrameQueue::new(depth, fps, self.pacing)
            .with_tuning(self.tuning)
            .with_adaptive_reserve(self.adaptive_reserve)
            .with_empty_reserve(switch_60)
            .with_steady_low_latency(switch_60)
            .with_playout(self.uses_playout(platform, fps))
    }

    /// Whether pictures follow their stream times. Pictures spaced wider than
    /// a refresh never share one. At equal rates they would, so those keep the
    /// older schedule.
    fn uses_playout(&self, platform: Platform, fps: u32) -> bool {
        let faster = fps > 0 && self.period * 11 * fps <= Duration::from_secs(10);
        faster
            && if platform == Platform::Switch {
                self.pacing == Pacing::Balanced
            } else {
                self.interactive && self.pacing != Pacing::LowLatency
            }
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
        // Read cached frame metadata under the existing generation guard.
        if let (Some(frame), Some(codec)) = (frames.last(), state.negotiated_codec()) {
            state.telemetry.metrics.snapshot.decoded_video =
                Some(artemis_benchmark::DecodedVideo {
                    width: frame.width() as u32,
                    height: frame.height() as u32,
                    codec,
                });
        }
        let t = &mut state.telemetry;
        t.decoding = None;
        let us = now.saturating_sub(start).as_micros() as u64;
        let mut window = t.decoder.decoded(now, frames.len() as u32, us);
        // One decode invocation can emit multiple pictures.
        if !frames.is_empty() {
            t.timings.decode.push(us);
        }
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
            let decoded = Decoded {
                transport,
                timing,
                worker_start: start,
            };
            t.metrics.last_decoded = Some(decoded.stamp(now));
            self.batch.push(decoded);
        }
        t.delay
            .record(t.pending.len(), frames.len(), window.as_mut());
        if let Some(window) = window {
            t.metrics.record_window(window);
        }
    }

    fn playout_due(&self) -> Option<Duration> {
        self.queue.as_ref()?.frames.playout_due()
    }

    /// Earliest time a queued picture may be selected.
    fn picture_due(&self) -> Duration {
        if let Some(due) = self.clock.slot(self.period, self.playout_due()) {
            return due;
        }
        if let Some(at) = self.spacing_until {
            return at;
        }
        if let Some(due) = self.playout_due() {
            due
        } else if !self.pacing.policy().software_wait() {
            Duration::ZERO
        } else if self.empty_slot {
            self.reuse_after
        } else {
            self.next
        }
    }

    // Keep the selected slot open in the existing queue. Arm once per
    // occupied tick, before display preparation, never on an empty poll.
    fn defer_burst(&mut self, now: Duration, platform: Platform, fps: u32, queued: bool) -> bool {
        if self.clock.due.is_some()
            || !self.motion_spacing
            || !self.switch_60(platform, fps)
            || self.pacing != Pacing::LowLatency
            || !queued
        {
            self.spacing_until = None;
            return false;
        }
        if let Some(deadline) = self.spacing_until {
            return now < deadline;
        }
        // A full period from the actual pick would accumulate each wake's
        // lateness. Allow 267 us of catch-up per refresh (16.4 ms spacing)
        // and charge a late poll against the original slot's budget.
        let due = self.picture_due();
        let until = self
            .reuse_after
            .saturating_sub(Duration::from_micros(267))
            .min(due + Duration::from_millis(3));
        if now < due || now >= until {
            return false;
        }
        self.spacing_until = Some(until);
        true
    }

    // Split only the existing occupied wait. After the early opportunity,
    // sleep to the original deadline even if input could not be lent.
    fn prepare_due(&self, platform: Platform) -> Duration {
        let due = self.picture_due();
        if !cfg!(feature = "switch-queued-prep")
            || self
                .queue
                .as_ref()
                .is_none_or(|q| !self.switch_60(platform, q.source_fps))
            || self.prepared_due == Some(due)
        {
            return due;
        }
        due.saturating_sub(self.pacing.policy().preparation_lead())
    }

    // An empty draw followed by a late picture moves the clock forward.
    // Without a gentle correction, one jitter spike can leave every later
    // frame waiting nearly a full refresh. Recover only on regular 60/60
    // draws with excess picture age. Never catch up by drawing twice.
    fn recover_phase(&mut self, now: Duration, queued_before_prepare: Duration, bounded: bool) {
        // Balanced tolerates a little over one refresh of queue age.
        // This only changes phase recovery after jitter, never startup delay.
        let threshold = self.pacing.policy().phase_threshold(bounded);
        if self.period != PERIOD_60
            || queued_before_prepare <= threshold
            || self.next.saturating_sub(now) < self.period * 3 / 4
        {
            return;
        }
        let step = if bounded {
            Duration::from_millis(4).min(queued_before_prepare - threshold)
        } else {
            Duration::from_micros(250)
        };
        self.next = self.next.saturating_sub(step);
    }

    #[cfg(test)]
    fn finish_selection(&mut self, now: Duration, age: Option<Duration>, bounded: bool) {
        self.finish_selection_on(Platform::Switch, now, age, bounded);
    }

    fn finish_selection_on(
        &mut self,
        platform: Platform,
        now: Duration,
        age: Option<Duration>,
        bounded: bool,
    ) {
        if self.clock.due.is_some() || !self.pacing.policy().software_wait() {
            return;
        }
        let step = if bounded && platform == Platform::Switch && self.pacing == Pacing::Balanced {
            self.balanced.advance(now, age, self.period)
        } else {
            Duration::ZERO
        };
        if !step.is_zero() {
            self.next = self.next.saturating_sub(step);
        } else if let Some(age) = age {
            self.recover_phase(now, age, bounded);
        }
        // A late acquire must not leave a second occupied tick a few ms away.
        if bounded {
            self.next = self.next.max(now + self.period * 3 / 4);
            if !step.is_zero() {
                // A decode just after the advanced tick may use it. The
                // old reuse deadline would undo the last phase correction.
                self.reuse_after = self.next;
            }
        }
    }

    fn draw_due(&mut self, now: Duration, platform: Platform, queued: bool) -> bool {
        let (decoded, ready_at) = self.queue.as_ref().map_or((None, None), |q| {
            (q.frames.deferrable_decode(), q.frames.oldest_ready())
        });
        self.draw_due_for(now, platform, queued, decoded, ready_at)
    }

    fn draw_due_for(
        &mut self,
        now: Duration,
        platform: Platform,
        queued: bool,
        decoded: Option<Duration>,
        ready_at: Option<Duration>,
    ) -> bool {
        if platform == Platform::Switch && self.clock.due.is_some() {
            if queued
                && self.period == PERIOD_60
                && decoded.is_some_and(|at| self.clock.defer_late_picture(now, self.period, at))
            {
                return false;
            }
            if self.queue.as_ref().is_some_and(|q| q.frames.has_playout()) {
                let Some(at) = self.playout_due() else {
                    return false;
                };
                self.clock.due = self.clock.slot(self.period, Some(at));
            }
            if !self.clock.take(now, self.period, queued, ready_at) {
                return false;
            }
            self.next = self.clock.due.unwrap();
            self.empty_slot = false;
            self.reuse_after = self.next;
            return true;
        }
        if self.spacing_until.is_some_and(|due| now < due) {
            return false;
        }
        self.spacing_until = None;
        if self.queue.as_ref().is_some_and(|q| q.frames.has_playout()) {
            // Stream time paces the pictures. Refresh slots would only move them.
            return self.playout_due().is_some_and(|due| now >= due);
        }
        // Only an explicit Extreme selection bypasses the software wait.
        // Idle polls still advance at the normal cadence.
        if !self.pacing.policy().software_wait() && queued {
            self.next = now + self.period;
            self.empty_slot = false;
            return true;
        }
        let desktop = self.queue.as_ref().is_some_and(|q| {
            // A notification can arrive just after an empty refresh. Recover
            // that slot at 60/60 without enabling early acquisition above 720p.
            #[cfg(any(windows, target_os = "linux"))]
            if self.event_wake {
                return q.desktop_wake || (q.source_fps == 60 && self.period == PERIOD_60);
            }
            self.interactive && q.desktop_wake
        });
        if platform == Platform::Switch && self.pacing.policy().uses_credit() {
            let eligible = self
                .queue
                .as_ref()
                .is_some_and(|q| q.frames.can_reuse_empty_tick(now));
            return self.smooth_due(now, queued, eligible);
        }
        if (!desktop && platform != Platform::Switch) || self.pacing.policy().uses_credit() {
            return self.due(now);
        }
        // AVFrameQueue::pop immediately selects the newest available picture.
        // The Switch owner polls faster than refresh and submits no video on an
        // empty draw. Keep counting misses at refresh rate, but let a newly
        // decoded picture use that vacant slot. Rebase on actual selection so
        // a late arrival cannot be followed by a second draw on the old tick.
        if self.empty_slot && queued {
            // The preceding selection could itself have been late, just
            // before the empty tick. Respect that actual presentation too.
            if now < self.picture_due() {
                return false;
            }
            self.next = now + self.period;
        } else if !self.due(now) {
            return false;
        }
        self.empty_slot = !queued;
        if queued {
            self.reuse_after = now + self.period;
        }
        true
    }

    // The decoder already wakes an empty Switch queue. Spend a vacant
    // Smooth tick once, without turning an intentional cadence hold into
    // an early draw or leaving the following tick just a few ms away.
    fn smooth_due(&mut self, now: Duration, queued: bool, eligible: bool) -> bool {
        if self.period != PERIOD_60 {
            return self.due(now);
        }
        if queued && !eligible {
            self.empty_slot = false;
        }
        if self.empty_slot && queued && now < self.next {
            if now < self.reuse_after {
                return false;
            }
            self.next = now + self.period;
        } else if !self.due(now) {
            return false;
        }
        self.empty_slot = !queued && eligible;
        if queued {
            self.reuse_after = now + self.period;
        }
        true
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
    fn record_present(&mut self, stamp: FrameStamp) {
        if let Some(previous) = self.last_presented.replace(stamp) {
            self.max_present_gap = self
                .max_present_gap
                .max(stamp.elapsed.saturating_sub(previous.elapsed));
        }
        self.presented += 1;
    }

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

    /// Configure the next queue without changing the saved profile depth.
    pub fn set_frame_tuning(&mut self, tuning: FrameTuning) {
        self.owner.tuning = tuning;
    }

    /// Sample the VI observer before pumping. None restores the normal timer.
    pub fn observe_display_gpu(&mut self, gpu_us: Option<u64>) {
        self.owner.clock.observe(gpu_us);
    }

    pub fn display_phase_us(&self) -> Option<u64> {
        self.owner.clock.phase_us
    }

    pub fn set_display_clock(
        &mut self,
        age: Option<Duration>,
        filtered: bool,
    ) -> (bool, u64, u64, u64) {
        let owner = &mut self.owner;
        owner.clock.filtered = filtered;
        owner.clock.update(owner.epoch.elapsed(), owner.period, age);
        let c = &owner.clock;
        if c.due.is_some() {
            owner.spacing_until = None;
        }
        (c.due.is_some(), c.selected, c.late, c.losses)
    }

    pub fn set_adaptive_reserve(&mut self, enabled: bool) {
        self.owner.adaptive_reserve = enabled;
    }

    /// Live Switch Low Latency experiment. Leave the decoder and queue intact.
    pub fn set_motion_spacing(&mut self, enabled: bool) {
        self.owner.motion_spacing = enabled;
        if !enabled {
            self.owner.spacing_until = None;
        }
    }

    /// Call before pumping. Changing modes retires buffered pictures.
    pub fn set_pacing(&mut self, pacing: Pacing, refresh_hz: u32) {
        self.owner.clear();
        self.owner.pacing = pacing;
        if let Some(worker) = &self.worker {
            let limit = pacing.policy().handoff_limit(crate::player::worker::SLOTS);
            worker.set_limit(limit, Platform::current() == Platform::Switch);
        }
        self.owner.period = Duration::from_secs_f64(1.0 / refresh_hz.clamp(1, 1000) as f64);
    }

    /// Drain at most the backlog present at entry. Select at most one fresh
    /// picture per refresh. None keeps the previous display contents.
    pub fn pump_scheduled(&mut self) -> Result<Option<ScheduledFrame>, Error> {
        self.schedule(Platform::current(), None)
    }

    /// Maximum time the desktop event loop may sleep after a scheduled pump.
    /// Keep the existing pacing clock, including recovery into a vacant draw.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn presentation_wait(&self, budget: Duration) -> Duration {
        if self.has_work() {
            return Duration::ZERO;
        }
        let Some(queue) = &self.owner.queue else {
            return budget;
        };
        let due = if queue.frames.newest().is_some() {
            self.owner.picture_due()
        } else if queue.frames.has_playout() {
            return budget;
        } else {
            self.owner.next
        };
        due.saturating_sub(self.owner.epoch.elapsed()).min(budget)
    }

    /// A decoded picture wakes an empty Switch queue in either pacing mode.
    /// A queued picture still waits for its slot, including Adaptive holds.
    pub fn wait_for_video(&self, budget: Duration) {
        self.wait_on_platform(budget, Platform::current());
    }

    fn wait_on_platform(&self, budget: Duration, platform: Platform) {
        if self.worker.is_none()
            || (platform != Platform::Switch
                && self.owner.queue.as_ref().is_some_and(|q| !q.desktop_wake))
        {
            std::thread::sleep(budget.min(Duration::from_millis(2)));
            return;
        }
        if budget.is_zero() {
            return;
        }
        let queued = self
            .owner
            .queue
            .as_ref()
            .is_some_and(|q| q.frames.newest().is_some());
        if queued {
            let now = self.owner.epoch.elapsed();
            let early = self.owner.prepare_due(platform);
            let wake = if now < early {
                early
            } else {
                self.owner.picture_due()
            };
            let remaining = wake.saturating_sub(now);
            if !remaining.is_zero() {
                std::thread::sleep(remaining.min(budget));
            }
        } else if let Some(worker) = &self.worker {
            // Leave a timer tick for the desktop input loop on Windows.
            #[cfg(windows)]
            let budget = if self.owner.interactive && budget >= Duration::from_millis(2) {
                budget - Duration::from_millis(1)
            } else {
                budget
            };
            worker.wait_for_output(budget);
        }
    }

    /// Run preparation only when a fresh Low Latency picture is eligible.
    /// Returning false leaves both the picture and refresh slot available.
    pub fn pump_prepared(
        &mut self,
        mut prepare: impl FnMut(&Frame) -> bool,
    ) -> Result<Option<ScheduledFrame>, Error> {
        self.schedule(Platform::current(), Some(&mut prepare))
    }

    /// Supply previous geometry only while gameplay input is serviced
    /// independently. The old picture can never become fresh output here.
    pub fn pump_gameplay(
        &mut self,
        previous: Option<&ScheduledFrame>,
        mut prepare: impl FnMut(&Frame) -> bool,
    ) -> Result<Option<ScheduledFrame>, Error> {
        self.schedule_gameplay(Platform::current(), Some(&mut prepare), previous)
    }

    /// The next slot with pending post-processing can also be retired on a path that normally
    /// acquires after selection. A true second callback argument permits only
    /// that retirement, never an early image reservation.
    pub fn pump_gameplay_with_post(
        &mut self,
        previous: Option<&ScheduledFrame>,
        pending_post: bool,
        mut prepare: impl FnMut(&Frame, bool) -> bool,
    ) -> Result<Option<ScheduledFrame>, Error> {
        self.schedule_with_post(
            Platform::current(),
            Some(&mut prepare),
            previous,
            pending_post,
        )
    }

    /// Include every accepted picture, including later pacing skips and
    /// recovery batches. Return the allocation even when scheduling fails.
    pub fn pump_traced(
        &mut self,
        previous: Option<&ScheduledFrame>,
        pending_post: bool,
        trace: Option<&mut DecodeTrace>,
        prepare: impl FnMut(&Frame, bool) -> bool,
    ) -> Result<Option<ScheduledFrame>, Error> {
        let Some(trace) = trace else {
            return self.pump_gameplay_with_post(previous, pending_post, prepare);
        };
        self.owner.trace = Some(core::mem::take(trace));
        let result = self.pump_gameplay_with_post(previous, pending_post, prepare);
        *trace = self.owner.trace.take().unwrap();
        result
    }

    fn drain_ready(&mut self) -> Result<Option<u64>, Error> {
        if self.decoder_failed() {
            return Err(Error::DecoderUnavailable);
        }
        let mut starting = None;
        let ready = self
            .worker
            .as_ref()
            .map(|worker| worker.poll(&mut starting))
            .transpose()?
            .map(IntoIterator::into_iter);
        self.accept_ready(ready)?;
        Ok(starting)
    }

    fn accept_ready(
        &mut self,
        mut ready: Option<impl Iterator<Item = Option<crate::player::worker::Batch>>>,
    ) -> Result<(), Error> {
        let limit = if ready.is_some() {
            crate::player::worker::SLOTS
        } else {
            self.receiver.state.lock().pending.len().max(1)
        };
        for _ in 0..limit {
            let frames = if let Some(batches) = &mut ready {
                let Some(batch) = batches.next().flatten() else {
                    break;
                };
                // Only successful pictures can become stale. The worker has
                // already checked the failing packet against the live generation.
                let (backend, frames, timings) =
                    batch.result.inspect_err(|_| self.worker_failed())?;
                if !self.receiver.is_current(batch.generation) {
                    continue;
                }
                self.displayed = Some((batch.generation, backend));
                self.owner.begin(batch.generation, batch.config);
                self.owner.batch = timings;
                frames.into_iter().map(|f| f.into_frame()).collect()
            } else {
                let Some(frames) = self.pump_frames()? else {
                    break;
                };
                frames
            };
            let Some(queue) = &mut self.owner.queue else {
                continue;
            };
            for (frame, decoded) in frames.into_iter().zip(self.owner.batch.iter().copied()) {
                if self.owner.tuning.tracks_arrivals() {
                    queue.frames.observe_transport(
                        decoded
                            .transport
                            .map(|t| (t.number, t.rtp_timestamp, t.enqueue_us)),
                    );
                }
                if let Some(trace) = &mut self.owner.trace {
                    let t = decoded.transport;
                    let mut row = [0; artemis_benchmark::DECODE_COLUMNS.len()];
                    row[..7].copy_from_slice(&[
                        t.map_or(-1, |u| i64::from(u.number)),
                        t.map_or(-1, |u| u.receive_us as i64),
                        t.map_or(-1, |u| u.enqueue_us as i64),
                        t.map_or(-1, |u| u.submitted.as_micros() as i64),
                        decoded.timing.decode_done.as_micros() as i64,
                        queue.frames.stats().depth as i64,
                        decoded.worker_start.as_micros() as i64,
                    ]);
                    row[7..].copy_from_slice(&frame.nvdec_sample().map(i64::from));
                    trace.push(row);
                }
                queue.frames.push_stamped(
                    (frame, decoded),
                    decoded.timing.decode_done,
                    Some(FrameTiming {
                        // A missing transport match uses decode start for
                        // pipeline timing, but isn't evidence of delivery.
                        network_complete: decoded.transport.map_or(Duration::ZERO, |t| t.submitted),
                        ..decoded.timing
                    }),
                    decoded.transport.map(|t| t.arrival).unwrap_or_default(),
                    decoded.transport.map(|t| t.rtp_timestamp),
                );
            }
        }
        Ok(())
    }

    fn schedule(
        &mut self,
        platform: Platform,
        prepare: Option<&mut dyn FnMut(&Frame) -> bool>,
    ) -> Result<Option<ScheduledFrame>, Error> {
        self.schedule_gameplay(platform, prepare, None)
    }

    fn schedule_gameplay(
        &mut self,
        platform: Platform,
        prepare: Option<&mut dyn FnMut(&Frame) -> bool>,
        previous: Option<&ScheduledFrame>,
    ) -> Result<Option<ScheduledFrame>, Error> {
        match prepare {
            Some(f) => {
                self.schedule_with_post(platform, Some(&mut |frame, _| f(frame)), previous, false)
            }
            None => self.schedule_with_post(platform, None, previous, false),
        }
    }

    fn schedule_with_post(
        &mut self,
        platform: Platform,
        prepare: Option<&mut dyn FnMut(&Frame, bool) -> bool>,
        previous: Option<&ScheduledFrame>,
        pending_post: bool,
    ) -> Result<Option<ScheduledFrame>, Error> {
        self.owner.recovery_event = None;
        let request = self.owner.recovery.take();
        let mut prepared = false;
        let starting = self.drain_ready()?;
        let mut now = self.owner.epoch.elapsed();
        if !self.is_live() {
            self.owner.clear();
            return Ok(None);
        }
        if self.owner.motion_spacing {
            let (fps, queued) = self
                .owner
                .queue
                .as_ref()
                .map_or((0, false), |q| (q.source_fps, q.frames.newest().is_some()));
            if self.owner.defer_burst(now, platform, fps, queued) {
                return Ok(None);
            }
        }
        let mut regular_start = None;
        let shared = pending_post
            && platform == Platform::Switch
            && previous.is_some_and(|p| {
                self.can_redraw(p)
                    && self
                        .owner
                        .queue
                        .as_ref()
                        .is_some_and(|q| q.generation == p.generation)
            });
        if let Some(prepare) = prepare.filter(|_| {
            self.worker.is_some()
                && self.owner.queue.as_ref().is_some_and(|q| {
                    if platform == Platform::Switch {
                        shared || matches!(q.source_fps, 30 | 60)
                    } else {
                        q.desktop_wake
                    }
                })
        }) {
            // A matching hint permits only preparation. draw_due below still
            // enforces the paced preset deadlines after the second poll.
            let candidate = self.owner.queue.as_ref().and_then(|q| {
                let mixed = !matches!(q.source_fps, 30 | 60);
                if let Some((frame, _)) = q.frames.newest() {
                    // Adaptive can intentionally hold this picture. Mixed
                    // rates keep their existing acquisition timing too.
                    if self.owner.pacing.policy().uses_credit() || mixed {
                        return (shared && now >= self.owner.picture_due())
                            .then_some((frame, true));
                    }
                    if now >= self.owner.picture_due() {
                        return Some((frame, false));
                    }
                    // The Switch client supplies a retained picture only
                    // while gameplay input runs independently of GPU waits.
                    return (now >= self.owner.prepare_due(platform)
                        && previous
                            .is_some_and(|p| p.generation == q.generation && self.can_redraw(p)))
                    .then_some((frame, false));
                }
                previous
                    .filter(|p| {
                        platform == Platform::Switch
                            && starting == Some(p.generation)
                            && q.generation == p.generation
                            && self.can_redraw(p)
                    })
                    .map(|p| (&p.frame, mixed))
            });
            if let Some((frame, fence_only)) = candidate {
                if !prepare(frame, fence_only) {
                    return Ok(None);
                }
                prepared = !fence_only
                    && request.is_some()
                    && previous.is_some_and(|p| {
                        p.frame.width() == frame.width() && p.frame.height() == frame.height()
                    });
                if cfg!(feature = "switch-queued-prep")
                    && now < self.owner.picture_due()
                    && self
                        .owner
                        .queue
                        .as_ref()
                        .is_some_and(|q| q.frames.newest().is_some())
                {
                    self.owner.prepared_due = Some(self.owner.picture_due());
                    // Do not charge an early acquisition to phase recovery.
                    regular_start = (!self.owner.empty_slot).then_some(self.owner.picture_due());
                } else {
                    regular_start = (!self.owner.pacing.policy().uses_credit()
                        && !self.owner.empty_slot)
                        .then_some(now);
                }
                // A display wait can span a decoder publication. Take one
                // more bounded snapshot without holding any lock across it.
                self.drain_ready()?;
                now = self.owner.epoch.elapsed();
                if !self.is_live() {
                    self.owner.clear();
                    return Ok(None);
                }
            }
        }
        let queued = self
            .owner
            .queue
            .as_ref()
            .is_some_and(|q| q.frames.newest().is_some());
        if !self.owner.draw_due(now, platform, queued) {
            return Ok(None);
        }
        let mut catch_up = false;
        if let Some(request) = request.filter(|_| prepared && platform == Platform::Switch) {
            catch_up = self.try_recovery(request, previous, &mut now)?;
            if !self.is_live() {
                self.owner.clear();
                return Ok(None);
            }
            if self
                .owner
                .queue
                .as_ref()
                .is_none_or(|q| q.generation != request.generation)
            {
                self.owner.abort_recovery();
                catch_up = false;
            }
        }
        let cost = self
            .receiver
            .state
            .lock()
            .telemetry
            .pipeline
            .snapshot()
            .present_cost;
        let aligned = self.owner.aligned_60(platform);
        let Some(queue) = &mut self.owner.queue else {
            return Ok(None);
        };
        let bounded = self.owner.pacing.policy().bounded(
            queue.source_fps,
            self.owner.period,
            queue.frames.target_depth(),
        );
        let selection = if catch_up {
            queue
                .frames
                .draw_low_pair(now, cost)
                .map(|(picture, timing, changed)| {
                    if !changed {
                        if let Some(event) =
                            self.owner.recovery_event.as_mut().filter(|r| r[2] == -1)
                        {
                            event[5] = 5;
                        }
                    }
                    (picture, timing)
                })
        } else if aligned {
            queue.frames.draw_aligned(now, cost)
        } else {
            queue.frames.draw(now, cost)
        };
        let Some(((frame, decoded), _)) = selection else {
            self.owner.abort_recovery();
            return Ok(None);
        };
        let generation = queue.generation;
        let age = regular_start
            .filter(|_| {
                queue.source_fps == 60 && (self.owner.interactive || platform == Platform::Switch)
            })
            .map(|start| {
                // Acquisition cost isn't a queue backlog. A picture that
                // arrived during the wait has no recoverable delay.
                start.saturating_sub(decoded.timing.decode_done)
            });
        self.owner.finish_selection_on(platform, now, age, bounded);
        if catch_up
            && request.is_some_and(|r| r.long_hold())
            && self
                .owner
                .recovery_event
                .is_some_and(|row| matches!(row[5], 1 | 2))
        {
            // Keep Low's minimum separation but let the next published
            // picture use a vacant tick after this single correction.
            self.owner.next = now + self.owner.period * 3 / 4;
            self.owner.reuse_after = self.owner.next;
            self.owner.prepared_due = None;
        }
        let mut state = self.receiver.state.lock();
        if state.generation != generation {
            self.owner.abort_recovery();
            return Ok(None);
        }
        if let Some(event) = &mut self.owner.recovery_event {
            event[4] = decoded.transport.map_or(-1, |unit| i64::from(unit.number));
            if matches!(event[5], 1 | 2 | 5) && event[4] != event[0] + 1 {
                event[5] = 4;
            }
        }
        state.telemetry.metrics.last_selected = Some(decoded.stamp(now));
        Ok(Some(ScheduledFrame {
            recorded: core::cell::Cell::new(false),
            recovery_spent: core::cell::Cell::new(false),
            frame,
            decoded,
            selected: now,
            generation,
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

    /// Same currency check as `can_redraw`, for a generation copied out
    /// before a blocking GPU wait. The presentation thread revalidates the
    /// picture it is submitting without holding a borrow across the wait.
    pub fn is_current_generation(&self, generation: u64) -> bool {
        self.receiver.is_current(generation) && self.is_live()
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
        self.record_presentation_at(frame, direct, passes, gpu_submit_us, Instant::now())
    }

    /// Record the instant Present returned, even when the next image was
    /// acquired before this commit. Recheck currency after any such wait.
    pub fn record_presentation_at(
        &mut self,
        frame: &ScheduledFrame,
        direct: bool,
        passes: PassTimes,
        gpu_submit_us: Option<u64>,
        returned: Instant,
    ) -> bool {
        let now = returned.saturating_duration_since(self.owner.epoch);
        let mut state = self.receiver.state.lock();
        if state.generation != frame.generation {
            return false;
        }
        if frame.recorded.replace(true) {
            return true;
        }
        let t = &mut state.telemetry;
        let render_ms = now.saturating_sub(frame.selected).as_secs_f64() * 1000.0;
        t.timings.queue.push(
            frame
                .selected
                .saturating_sub(frame.decoded.timing.decode_done)
                .as_micros() as u64,
        );
        t.pipeline.selected(frame.selected, frame.decoded.timing);
        t.pipeline.presented(
            now,
            render_ms,
            gpu_submit_us.map_or(f64::NAN, |us| us as f64 / 1000.0),
        );
        if let Some(window) = t.renderer.rendered(frame.selected, now, direct, passes) {
            t.metrics.snapshot.render = window;
        }
        t.metrics.record_present(frame.decoded.stamp(now));
        self.owner.last_display = (
            now,
            t.metrics.network.and_then(|n| n.round_trip).map(|r| r.ms),
        );
        let shown = Shown {
            number: frame
                .decoded
                .transport
                .map_or(-1, |unit| i64::from(unit.number)),
            ready_us: frame.decoded.timing.network_complete.as_micros() as i64,
            at_us: now.as_micros() as i64,
        };
        // The scan is short and only follows a late picture.
        let previous = self.owner.last_shown.replace(shown);
        let fps = self.owner.queue.as_ref().map_or(60, |q| q.source_fps);
        let period = 1_000_000 / i64::from(fps.clamp(1, 60));
        self.owner.late = previous
            .filter(|p| (shown.at_us - p.at_us) * 2 > period * 3)
            .map(|p| Origin::find(period, p, shown, t.received.iter()));
        true
    }

    /// Timestamp a manual intervention on the presentation clock.
    pub fn playback_time(&self) -> Duration {
        self.owner.epoch.elapsed()
    }

    /// Where the last fresh presentation was held up, if it was a hitch.
    pub fn last_late(&self) -> Option<Origin> {
        self.owner.late
    }

    /// Same monotonic timestamp and latest RTT at the last fresh presentation.
    pub fn last_display(&self) -> (Duration, Option<u32>) {
        self.owner.last_display
    }

    /// Supply an empty reusable window. No allocation or sorting under the lock.
    pub fn swap_timings(&self, window: &mut super::Timings) {
        core::mem::swap(&mut self.receiver.state.lock().telemetry.timings, window);
    }

    pub fn metrics(&self) -> Metrics {
        self.with_queue(self.receiver.metrics())
    }

    fn with_queue(&self, mut metrics: Metrics) -> Metrics {
        metrics.snapshot.queue = self.owner.totals();
        if let Some(worker) = &self.worker {
            let q = &mut metrics.snapshot.queue;
            let (count, timing) = worker.skipped();
            q.handoff_skips = count;
            q.skip_timing.merge(timing);
            q.skipped += q.handoff_skips;
        }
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
        // Snapshot counters and roll over the window under the same lock.
        // A concurrent decoder stamp must never be newer than Log::elapsed.
        let mut state = self.receiver.state.lock();
        let elapsed = self.owner.epoch.elapsed();
        self.owner.last_log = elapsed;
        let metrics = state.metrics();
        let cadence = state.telemetry.pipeline.take_cadence();
        state.telemetry.metrics.max_present_gap = Duration::ZERO;
        drop(state);
        Some(Log {
            elapsed,
            metrics: self.with_queue(metrics),
            cadence,
        })
    }
}

#[cfg(all(test, not(target_os = "horizon")))]
mod stress;

#[cfg(all(test, not(target_os = "horizon")))]
mod cadence_replay;

#[cfg(all(test, not(target_os = "horizon")))]
mod switch_profile;

#[cfg(test)]
mod tests {
    use super::*;

    // A worker wake can be a decode-start hint or a contended output lock.
    // Tests that need a picture must wait for publication, not just one wake.
    #[cfg(any(windows, target_os = "linux"))]
    fn await_picture(player: &mut Player) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            player.drain_ready().unwrap();
            if player.owner.totals().depth > 0 {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "decoder did not publish a picture");
            player.wait_on_platform(remaining, Platform::Switch);
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn traced_pump_returns_reordered_frame_ids_and_stops_at_the_pump_boundary() {
        let bytes = include_bytes!("../../../decoder/tests/data/test.h264");
        let (tx, rx) = crate::switch_channel(3).unwrap();
        let mut player = Player::new(
            rx,
            crate::Options {
                threads: 1,
                low_delay: false,
                ..Default::default()
            },
        );
        player.set_pacing(Pacing::Extreme, 60);
        assert!(tx.configure(artemis_stream::H264, 32, 24, 60));
        tx.begin();
        let send = |number, presentation_us, packet: &[u8]| {
            let unit = Transport {
                number,
                presentation_us,
                receive_us: 7000 + number as u64,
                enqueue_us: 8000 + number as u64,
                ..Default::default()
            };
            assert!(tx.enqueue_unit(
                number,
                number == 1,
                presentation_us,
                [packet].into_iter(),
                Some(unit)
            ));
        };
        let mut trace = DecodeTrace::new(1);
        send(1, 100, &bytes[..486]);
        send(2, 300, &bytes[486..575]);
        let first = player
            .pump_traced(None, false, Some(&mut trace), |_, _| true)
            .unwrap()
            .unwrap();
        assert_eq!(&trace.rows()[0][..3], &[1, 7001, 8001]);
        assert_eq!(
            trace.rows()[0][3],
            first.decoded.timing.network_complete.as_micros() as i64
        );
        assert_eq!(
            trace.rows()[0][4],
            first.decoded.timing.decode_done.as_micros() as i64
        );
        assert!(player.owner.trace.is_none());
        let mut second = DecodeTrace::new(1);
        send(3, 200, &bytes[575..]);
        player
            .pump_traced(None, false, Some(&mut second), |_, _| true)
            .unwrap();
        assert_eq!(&second.rows()[0][..3], &[3, 7003, 8003]);
        assert_eq!(trace.dropped, 0);
        assert!(player.owner.trace.is_none());
    }

    #[test]
    fn motion_spacing_never_extends_an_armed_deadline_or_holds_a_late_frame() {
        let (_tx, rx) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&rx);
        owner.pacing = Pacing::LowLatency;
        owner.period = PERIOD_60;
        let ms = Duration::from_millis;
        owner.next = ms(12);
        owner.reuse_after = ms(17);
        let switch = Platform::Switch;
        assert!(!owner.defer_burst(ms(12), switch, 60, true));
        owner.motion_spacing = true;
        assert!(!owner.defer_burst(ms(12), switch, 30, true));
        assert!(!owner.defer_burst(ms(12), switch, 60, false));
        // The first eligible poll is already two milliseconds late.
        assert!(owner.defer_burst(ms(14), switch, 60, true));
        assert!(owner.defer_burst(ms(14), switch, 60, true));
        assert_eq!(owner.picture_due(), ms(15));
        assert!(!owner.defer_burst(ms(15), switch, 60, true));
        assert!(owner.draw_due(ms(15), switch, true));
        assert!(!owner.defer_burst(ms(50), switch, 60, true));
        owner.clear();
        assert_eq!(owner.picture_due(), Duration::ZERO);
    }

    #[test]
    fn only_extreme_releases_a_picture_one_ms_after_selection() {
        let (_tx, rx) = crate::switch_channel(3).unwrap();
        for mode in [
            Pacing::Balanced,
            Pacing::LowLatency,
            Pacing::Adaptive,
            Pacing::Extreme,
        ] {
            let mut owner = Owner::new(&rx);
            owner.pacing = mode;
            assert!(owner.draw_due(Duration::ZERO, Platform::Switch, true));
            assert_eq!(
                owner.draw_due(Duration::from_millis(1), Platform::Switch, true),
                mode == Pacing::Extreme
            );
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn paced_modes_prepare_during_decode_but_wait_to_select() {
        for pacing in [Pacing::LowLatency, Pacing::Balanced, Pacing::Adaptive] {
            let bytes = include_bytes!("../../../decoder/tests/data/test.h264");
            let (tx, rx) = crate::switch_channel(3).unwrap();
            let mut player = Player::threaded(
                rx,
                crate::Options {
                    threads: 1,
                    low_delay: false,
                    ..Default::default()
                },
            )
            .unwrap();
            player.set_pacing(Pacing::LowLatency, 60);
            assert!(tx.configure(artemis_stream::H264, 32, 24, 60));
            tx.begin();
            assert!(tx.enqueue(1, true, 100, [&bytes[..486]].into_iter()));
            assert!(tx.enqueue(2, false, 300, [&bytes[486..575]].into_iter()));
            player.wait_on_platform(Duration::from_secs(2), Platform::Switch);
            let previous = player.schedule(Platform::Switch, None).unwrap().unwrap();
            // Seed the retained picture before exercising Adaptive's initial hold.
            player.owner.pacing = pacing;
            player.owner.queue.as_mut().unwrap().frames = FrameQueue::new(3, 60, pacing);
            // Hold a future slot open through a real FFmpeg publication.
            let deadline = Duration::from_secs(60);
            player.owner.next = deadline;
            player
                .worker
                .as_ref()
                .unwrap()
                .simulate_start(previous.generation);
            let mut prepared = false;
            let next = player
                .schedule_gameplay(
                    Platform::Switch,
                    Some(&mut |_| {
                        prepared = true;
                        true
                    }),
                    Some(&previous),
                )
                .unwrap();
            assert!(prepared && next.is_none());
            assert!(tx.enqueue(3, false, 200, [&bytes[575..]].into_iter()));
            player.wait_on_platform(Duration::from_secs(2), Platform::Switch);
            assert!(player.schedule(Platform::Switch, None).unwrap().is_none());
            assert_eq!(player.owner.next, deadline);
            assert_eq!(player.owner.totals().depth, 1);
            let lead = match pacing {
                Pacing::LowLatency => 2,
                Pacing::Balanced => 5,
                _ => 0,
            };
            let expected = if cfg!(feature = "switch-queued-prep") {
                lead
            } else {
                0
            };
            assert_eq!(
                player.owner.prepare_due(Platform::Switch),
                deadline - Duration::from_millis(expected)
            );
            assert_eq!(player.owner.picture_due(), deadline);
            player.owner.prepared_due = Some(deadline);
            assert_eq!(player.owner.prepare_due(Platform::Switch), deadline);
            player.owner.next = Duration::ZERO;
            let fresh = player
                .schedule(
                    Platform::Switch,
                    Some(&mut |_| {
                        assert_ne!(pacing, Pacing::Adaptive);
                        true
                    }),
                )
                .unwrap();
            if pacing == Pacing::Adaptive {
                assert!(fresh.is_none());
                assert_eq!(player.owner.totals().depth, 1);
            } else {
                assert_eq!(fresh.unwrap().frame.pts(), Some(200));
            }
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn switch_shared_wait_preserves_selection_policy_at_every_rate() {
        let bytes = include_bytes!("../../../decoder/tests/data/test.h264");
        for mode in [
            Pacing::Extreme,
            Pacing::LowLatency,
            Pacing::Balanced,
            Pacing::Adaptive,
        ] {
            for fps in [30, 45, 60, 144] {
                let (tx, rx) = crate::switch_channel(3).unwrap();
                let mut player = Player::threaded(
                    rx,
                    crate::Options {
                        threads: 1,
                        low_delay: false,
                        ..Default::default()
                    },
                )
                .unwrap();
                player.set_pacing(Pacing::Extreme, 60);
                assert!(tx.configure(artemis_stream::H264, 32, 24, fps as i32));
                tx.begin();
                assert!(tx.enqueue(1, true, 100, [&bytes[..486]].into_iter()));
                assert!(tx.enqueue(2, false, 300, [&bytes[486..575]].into_iter()));
                await_picture(&mut player);
                let previous = player.schedule(Platform::Switch, None).unwrap().unwrap();
                player.owner.pacing = mode;
                player.owner.queue.as_mut().unwrap().frames = FrameQueue::new(3, fps, mode);
                assert!(tx.enqueue(3, false, 200, [&bytes[575..]].into_iter()));
                await_picture(&mut player);
                player.owner.next = Duration::ZERO;
                if mode == Pacing::LowLatency && fps == 60 {
                    player.set_motion_spacing(true);
                    // Arm on a synthetic tick. A real worker wake may already
                    // be more than 3 ms beyond the zero slot on a busy host.
                    player.owner.reuse_after = Duration::from_millis(4);
                    assert!(player
                        .owner
                        .defer_burst(Duration::ZERO, Platform::Switch, 60, true));
                    assert!(player.owner.spacing_until.is_some());
                    assert_eq!(player.owner.totals().depth, 1);
                    player.set_motion_spacing(false);
                    assert_eq!(player.owner.picture_due(), Duration::ZERO);
                }
                let mut called = false;
                let frame = player
                    .schedule_with_post(
                        Platform::Switch,
                        Some(&mut |candidate, fence_only| {
                            assert_eq!(candidate.pts(), Some(200));
                            assert_eq!(
                                fence_only,
                                mode == Pacing::Adaptive || !matches!(fps, 30 | 60)
                            );
                            called = true;
                            true
                        }),
                        Some(&previous),
                        true,
                    )
                    .unwrap();
                assert!(called, "{mode:?} at {fps}");
                if mode == Pacing::Adaptive {
                    assert!(frame.is_none());
                    assert_eq!(player.owner.totals().depth, 1);
                } else {
                    assert_eq!(frame.unwrap().frame.pts(), Some(200));
                }
            }
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn extreme_rechecks_publications_during_switch_preparation() {
        let bytes = include_bytes!("../../../decoder/tests/data/test.h264");
        let (tx, rx) = crate::switch_channel(3).unwrap();
        let mut player = Player::threaded(
            rx,
            crate::Options {
                threads: 1,
                low_delay: false,
                ..Default::default()
            },
        )
        .unwrap();
        let (wake, ready) = std::sync::mpsc::channel();
        player.set_event_waker(move || {
            let _ = wake.send(());
        });
        player.set_pacing(Pacing::Extreme, 60);
        assert!(tx.configure(artemis_stream::H264, 32, 24, 60));
        tx.begin();
        let published = || ready.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(tx.enqueue(1, true, 100, [&bytes[..486]].into_iter()));
        assert!(tx.enqueue(2, false, 300, [&bytes[486..575]].into_iter()));
        published();
        let previous = player.schedule(Platform::Switch, None).unwrap().unwrap();
        assert!(tx.enqueue(3, false, 200, [&bytes[575..]].into_iter()));
        published();
        let selected = player
            .schedule_gameplay(
                Platform::Switch,
                Some(&mut |candidate| {
                    assert_eq!(candidate.pts(), Some(200));
                    // The decoder publishes the delayed reference while the
                    // owner is inside the simulated GPU wait. No timed sleep.
                    assert!(tx.enqueue(4, true, 400, [&bytes[..486]].into_iter()));
                    published();
                    assert_eq!(candidate.pts(), Some(200));
                    true
                }),
                Some(&previous),
            )
            .unwrap()
            .unwrap();
        assert_eq!(selected.frame.pts(), Some(300));
        assert_eq!(previous.frame.pts(), Some(100));
        assert_eq!(player.owner.totals().selected, 2);
        assert_eq!(player.owner.totals().skipped, 1);
        assert!(player.schedule(Platform::Switch, None).unwrap().is_none());
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn extreme_start_hint_prepares_once_without_representing_previous_picture() {
        let bytes = include_bytes!("../../../decoder/tests/data/test.h264");
        let (tx, rx) = crate::switch_channel(3).unwrap();
        let mut player = Player::threaded(
            rx,
            crate::Options {
                threads: 1,
                low_delay: false,
                ..Default::default()
            },
        )
        .unwrap();
        player.set_pacing(Pacing::Extreme, 60);
        assert!(tx.configure(artemis_stream::H264, 32, 24, 60));
        tx.begin();
        assert!(tx.enqueue(1, true, 100, [&bytes[..486]].into_iter()));
        assert!(tx.enqueue(2, false, 300, [&bytes[486..575]].into_iter()));
        player.wait_on_platform(Duration::from_secs(2), Platform::Switch);
        let previous = player.schedule(Platform::Switch, None).unwrap().unwrap();
        let mut calls = 0;
        for hint in [
            Some(previous.generation + 1),
            Some(previous.generation),
            None,
        ] {
            if let Some(generation) = hint {
                player.worker.as_ref().unwrap().simulate_start(generation);
            }
            let frame = player
                .schedule_gameplay(
                    Platform::Switch,
                    Some(&mut |_| {
                        calls += 1;
                        true
                    }),
                    Some(&previous),
                )
                .unwrap();
            assert!(frame.is_none());
        }
        assert_eq!(calls, 1);
        assert_eq!(player.owner.totals().selected, 1);
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn switch_publication_interrupts_an_empty_wait_in_both_modes() {
        let bytes = include_bytes!("../../../decoder/tests/data/test.h264");
        for mode in [Pacing::Adaptive, Pacing::LowLatency] {
            let (tx, rx) = crate::switch_channel(3).unwrap();
            let mut player = Player::threaded(
                rx,
                crate::Options {
                    threads: 1,
                    low_delay: false,
                    ..Default::default()
                },
            )
            .unwrap();
            player.set_pacing(mode, 60);
            assert!(tx.configure(artemis_stream::H264, 32, 24, 60));
            tx.begin();
            // Seed the wait policy independently of the tiny H.264 fixture.
            let mut config = Config::new(artemis_decoder::Format::Hevc, 1920, 1080);
            config.fps = 60;
            player.owner.begin(0, config);
            let producer = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                assert!(tx.enqueue(1, true, 100, [&bytes[..486]].into_iter()));
                assert!(tx.enqueue(2, false, 300, [&bytes[486..575]].into_iter()));
                tx
            });
            let start = Instant::now();
            player.wait_on_platform(Duration::from_secs(2), Platform::Switch);
            assert!(player.has_work(), "fell back to polling in {mode:?}");
            assert!(start.elapsed() < Duration::from_secs(1));
            let _tx = producer.join().unwrap();
            // Publication before the wait must also prevent a lost wake.
            player.wait_on_platform(Duration::from_secs(2), Platform::Switch);
            assert!(start.elapsed() < Duration::from_secs(1));
            assert_eq!(player.owner.totals().selected, 0);
        }
    }

    #[test]
    fn desktop_wake_policy_tracks_negotiated_resolution_and_cadence() {
        let (_tx, receiver) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&receiver);
        owner.pacing = Pacing::LowLatency;
        for (generation, (w, h, fps, expected)) in [
            (1280, 720, 60, true),
            (1920, 1080, 60, false),
            (1280, 720, 90, false),
            (720, 1280, 30, true),
        ]
        .into_iter()
        .enumerate()
        {
            let mut config = Config::new(artemis_decoder::Format::Hevc, w, h);
            config.fps = fps;
            owner.begin(generation as u64, config);
            assert_eq!(owner.queue.as_ref().unwrap().desktop_wake, expected);
            owner.interactive = true;
            assert!(owner.draw_due(Duration::ZERO, Platform::Other, false));
            assert_eq!(
                owner.draw_due(Duration::from_millis(1), Platform::Other, true),
                expected
            );
        }
    }

    #[test]
    fn playout_clock_needs_a_faster_screen() {
        let (_tx, receiver) = crate::switch_channel(3).unwrap();
        let mut config = Config::new(artemis_decoder::Format::Hevc, 1280, 720);
        for (interactive, pacing, hz, fps, expected) in [
            (true, Pacing::Balanced, 144, 60, true),
            (true, Pacing::Balanced, 60, 60, false),
            (true, Pacing::Balanced, 144, 120, true),
            (true, Pacing::Balanced, 144, 144, false),
            (true, Pacing::LowLatency, 144, 60, false),
            (true, Pacing::Adaptive, 144, 60, true),
            (true, Pacing::Adaptive, 60, 60, false),
            // The older desktop client never sets interactive.
            (false, Pacing::Balanced, 144, 60, false),
            (false, Pacing::Balanced, 60, 30, false),
        ] {
            let mut owner = Owner::new(&receiver);
            owner.interactive = interactive;
            owner.pacing = pacing;
            owner.period = Duration::from_secs_f64(1.0 / hz as f64);
            config.fps = fps;
            owner.begin(1, config);
            assert_eq!(owner.queue.as_ref().unwrap().frames.has_playout(), expected);
        }
        // Switch never sets interactive. Only Balanced uses the clock there.
        for (pacing, hz, fps, expected) in [
            (Pacing::LowLatency, 60, 30, false),
            (Pacing::Balanced, 60, 30, true),
            (Pacing::LowLatency, 60, 60, false),
            (Pacing::Balanced, 60, 60, false),
            (Pacing::Extreme, 60, 30, false),
            (Pacing::Adaptive, 60, 30, false),
        ] {
            let mut owner = Owner::new(&receiver);
            owner.pacing = pacing;
            owner.period = Duration::from_secs_f64(1.0 / hz as f64);
            assert_eq!(owner.uses_playout(Platform::Switch, fps), expected);
        }
    }

    #[test]
    fn excess_phase_recovers_gradually_without_bursting_or_retiming_fresh_frames() {
        let (_tx, receiver) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&receiver);
        owner.pacing = Pacing::LowLatency;
        let period = owner.period;
        let mut now = Duration::from_millis(12);
        for frame in 0..120 {
            let decoded = period * frame;
            assert!(owner.draw_due(now, Platform::Switch, true));
            owner.finish_selection(now, Some(now - decoded), false);
            let step = owner.next - now;
            assert!(step >= period - Duration::from_micros(250) && step <= period);
            now = owner.next;
        }
        assert_eq!(now - period * 120, Duration::from_millis(5));
        owner.next = now + Duration::from_millis(2);
        owner.finish_selection(now, Some(period), false);
        assert_eq!(owner.next, now + Duration::from_millis(2));
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn desktop_packet_wake_coalesces_and_recovers_an_empty_refresh() {
        use std::sync::mpsc;
        let (tx, rx) = crate::channel(4).unwrap();
        let mut player = Player::new(rx, Default::default());
        let (wake, events) = mpsc::channel();
        player.set_event_waker(move || wake.send(()).unwrap());
        player.set_pacing(Pacing::LowLatency, 60);
        let idle = Duration::from_millis(8);
        assert_eq!(player.presentation_wait(idle), idle);
        assert!(tx.configure(artemis_stream::HEVC_MAIN10, 1920, 1080, 60));
        tx.begin();
        for number in 1..=2 {
            assert!(tx.enqueue(number, true, 0, [&[1_u8][..]].into_iter()));
        }
        assert_eq!(events.try_iter().count(), 1);
        // Even after the event is consumed, an outstanding packet prevents sleep.
        assert_eq!(player.presentation_wait(idle), Duration::ZERO);
        let first = player.receiver.pop().unwrap();
        player.receiver.pop().unwrap();
        assert!(tx.enqueue(3, true, 0, [&[1_u8][..]].into_iter()));
        assert_eq!(events.try_iter().count(), 1);

        let owner = &mut player.owner;
        owner.begin(first.generation, first.config);
        assert!(!owner.queue.as_ref().unwrap().desktop_wake);
        let period = owner.period;
        assert!(owner.draw_due(Duration::ZERO, Platform::Other, true));
        assert!(owner.draw_due(period, Platform::Other, false));
        let late = period + Duration::from_millis(1);
        assert!(owner.draw_due(late, Platform::Other, true));
        assert!(!owner.draw_due(period * 2, Platform::Other, true));
    }

    #[test]
    fn queued_deadline_follows_missed_slots_and_reset() {
        let (_tx, receiver) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&receiver);
        owner.pacing = Pacing::LowLatency;
        let period = owner.period;
        assert!(owner.draw_due(Duration::ZERO, Platform::Switch, true));
        assert_eq!(owner.picture_due(), period);
        assert!(owner.draw_due(period, Platform::Switch, false));
        assert_eq!(owner.picture_due(), period);
        let late = period + Duration::from_millis(2);
        assert!(owner.draw_due(late, Platform::Switch, true));
        assert_eq!(owner.picture_due(), late + period);
        owner.clear();
        assert_eq!(owner.picture_due(), Duration::ZERO);
    }

    #[test]
    fn fresh_gap_spans_empty_windows_and_idr_recovery_but_never_a_new_setup() {
        let (tx, rx) = crate::switch_channel(2).unwrap();
        let mut player = Player::new(rx, Default::default());
        let ms = Duration::from_millis;
        let present = |player: &Player, t| {
            let stamp = FrameStamp {
                number: None,
                elapsed: ms(t),
            };
            player
                .receiver
                .state
                .lock()
                .telemetry
                .metrics
                .record_present(stamp);
        };
        assert!(tx.configure(1, 32, 24, 60));
        tx.begin();
        present(&player, 10);
        let first = player.take_log(Duration::ZERO).unwrap();
        assert_eq!(first.metrics.max_present_gap, Duration::ZERO);
        let empty = player.take_log(Duration::ZERO).unwrap();
        assert_eq!(empty.metrics.last_presented, first.metrics.last_presented);
        let generation = player.receiver.state.lock().generation;
        player.receiver.request_idr(generation);
        assert!(!player.receiver.is_current(generation));
        assert_eq!(
            player.metrics().last_presented,
            first.metrics.last_presented
        );
        present(&player, 2100);
        present(&player, 2117);
        assert!(player.take_log(Duration::from_secs(60)).is_none());
        let resumed = player.take_log(Duration::ZERO).unwrap();
        assert_eq!(resumed.metrics.max_present_gap, ms(2090));
        assert_eq!(player.metrics().max_present_gap, Duration::ZERO);
        present(&player, 2133);
        assert!(tx.configure(1, 32, 24, 60));
        tx.begin();
        assert_eq!(player.metrics().last_presented, None);
        present(&player, 8000);
        assert_eq!(
            player
                .take_log(Duration::ZERO)
                .unwrap()
                .metrics
                .max_present_gap,
            ms(16)
        );
    }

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
    fn switch_low_latency_reuses_a_missed_slot_once_then_spaces_presentations() {
        let (_tx, receiver) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&receiver);
        owner.pacing = Pacing::LowLatency;
        let period = owner.period;
        let mut frames = FrameQueue::new(3, 60, owner.pacing);
        let mut draw = |now, arriving: &[u32]| {
            for frame in arriving {
                frames.push(*frame, now, None);
            }
            if !owner.draw_due(now, Platform::Switch, frames.stats().depth != 0) {
                return None;
            }
            frames.draw(now, None).map(|(id, _)| id)
        };
        let ms = Duration::from_millis;
        assert_eq!(draw(Duration::ZERO, &[1]), Some(1));
        assert_eq!(draw(period, &[]), None);
        assert_eq!(draw(period + ms(1), &[]), None);
        // Same immediate selection as AVFrameQueue::pop on the first draw
        // after a miss. Do not keep the next frame waiting an extra 14.7 ms.
        let late = period + ms(2);
        assert_eq!(draw(late, &[2, 3]), Some(3));
        assert_eq!(draw(late, &[4]), None);
        assert_eq!(draw(period * 2, &[]), None);
        assert_eq!(draw(late + period, &[]), Some(4));
        // After a long stall, arrival just before a nominal tick cannot
        // produce a back-to-back pair or backfill the skipped refreshes.
        assert_eq!(draw(ms(1000), &[]), None);
        let resume = ms(1000) + period - ms(1);
        assert_eq!(draw(resume, &[5]), Some(5));
        assert_eq!(draw(resume + ms(1), &[6]), None);
        assert_eq!(draw(resume + period, &[]), Some(6));
        let stats = frames.stats();
        assert_eq!((stats.selected, stats.skipped, stats.empty), (5, 1, 2));
        assert_eq!(stats.recoveries.within_2_ms, 1);
    }

    #[test]
    fn empty_slot_recovery_does_not_retime_adaptive_or_queued_frames() {
        let ms = Duration::from_millis;
        for (platform, pacing, always_queued) in [
            (Platform::Switch, Pacing::Adaptive, false),
            (Platform::Switch, Pacing::LowLatency, true),
            (Platform::Other, Pacing::LowLatency, false),
        ] {
            let (_tx, receiver) = crate::channel(3).unwrap();
            let mut owner = Owner::new(&receiver);
            owner.pacing = pacing;
            let mut baseline = Owner::new(&receiver);
            // Exercise jitter, repeated early polls and a stall. The original
            // refresh clock remains the arbiter in all three cases.
            for t in [0, 2, 16, 17, 19, 31, 34, 38, 51, 1000, 1002, 1017] {
                let queued = always_queued || !matches!(t, 17 | 1000);
                assert_eq!(
                    owner.draw_due(ms(t), platform, queued),
                    baseline.due(ms(t)),
                    "{platform:?} {pacing:?} at {t}"
                );
                assert_eq!(owner.next, baseline.next);
            }
        }
    }

    #[test]
    fn smooth_reuses_only_a_vacant_refresh_and_rebases_the_next_draw() {
        let (_tx, rx) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&rx);
        owner.pacing = Pacing::Adaptive;
        let tick = owner.period;
        let late = tick + Duration::from_millis(3);
        assert!(owner.smooth_due(Duration::ZERO, true, true));
        assert!(owner.smooth_due(tick, false, true));
        assert!(owner.smooth_due(late, true, true));
        assert_eq!(owner.next, late + tick);
        assert!(!owner.smooth_due(tick * 2, true, true));
        // A nonempty tick can be an intentional credit hold.
        assert!(owner.smooth_due(late + tick, true, true));
        assert!(!owner.smooth_due(late + tick + Duration::from_millis(1), true, true));

        // Broken timestamps on the returning picture cancel early reuse.
        assert!(owner.smooth_due(late + tick * 2, false, true));
        assert!(!owner.smooth_due(late + tick * 2 + Duration::from_millis(1), true, false));
        assert_eq!(owner.picture_due(), late + tick * 3);
        owner.clear();
        assert!(!owner.empty_slot);
        assert_eq!(owner.reuse_after, Duration::ZERO);
    }

    #[test]
    fn smooth_never_reuses_a_tick_too_close_to_a_late_selection() {
        let (_tx, rx) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&rx);
        owner.pacing = Pacing::Adaptive;
        let tick = owner.period;
        let late = tick * 2 - Duration::from_millis(1);
        assert!(owner.smooth_due(Duration::ZERO, true, true));
        assert!(owner.smooth_due(late, true, true));
        assert!(owner.smooth_due(tick * 2, false, true));
        assert!(!owner.smooth_due(tick * 2 + Duration::from_millis(1), true, true));
        assert!(owner.smooth_due(late + tick, true, true));
    }

    #[test]
    fn switch_late_selection_before_an_empty_tick_cannot_cause_a_burst() {
        let (_tx, receiver) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&receiver);
        owner.pacing = Pacing::LowLatency;
        let late = 2 * owner.period - Duration::from_millis(1);
        assert!(owner.draw_due(Duration::ZERO, Platform::Switch, true));
        assert!(owner.draw_due(late, Platform::Switch, true));
        assert!(owner.draw_due(2 * owner.period, Platform::Switch, false));
        assert!(!owner.draw_due(late + Duration::from_millis(2), Platform::Switch, true));
        assert!(owner.draw_due(late + owner.period, Platform::Switch, true));
    }

    #[test]
    fn interactive_desktop_reuses_a_missed_refresh_without_drawing_a_burst() {
        let (_tx, receiver) = crate::channel(3).unwrap();
        let mut owner = Owner::new(&receiver);
        owner.interactive = true;
        owner.pacing = Pacing::LowLatency;
        let mut config = Config::new(artemis_decoder::Format::Hevc, 1280, 720);
        config.fps = 60;
        owner.begin(1, config);
        let mut baseline = Owner::new(&receiver);
        baseline.pacing = Pacing::LowLatency;
        let mut selected = [None, None];
        for ms in [0, 17, 19, 20, 34, 36, 37, 1200, 1201, 1202, 1218] {
            let now = Duration::from_millis(ms);
            let queued = !matches!(ms, 17 | 1200);
            for (i, clock) in [&mut baseline, &mut owner].into_iter().enumerate() {
                if clock.draw_due(now, Platform::Other, queued) && queued {
                    selected[i] = Some(ms);
                }
            }
            match ms {
                19 | 20 => assert_eq!(selected, [Some(0), Some(19)]),
                34 => assert_eq!(selected, [Some(34), Some(19)]),
                36 => assert_eq!(selected, [Some(34), Some(36)]),
                1202 => assert_eq!(selected[1], Some(1201)),
                _ => {}
            }
        }
    }

    #[test]
    fn switch_empty_slot_does_not_leak_across_a_decoder_reset() {
        let (_tx, receiver) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&receiver);
        owner.pacing = Pacing::LowLatency;
        assert!(owner.draw_due(Duration::ZERO, Platform::Switch, true));
        assert!(owner.draw_due(owner.period, Platform::Switch, false));
        owner.clear();
        assert!(!owner.empty_slot);
        assert_eq!(owner.reuse_after, Duration::ZERO);
        assert!(owner.draw_due(Duration::ZERO, Platform::Switch, true));
        assert!(!owner.draw_due(Duration::from_millis(1), Platform::Switch, true));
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
