//! AVFrameQueue scheduling without a decoder or a wall clock.
//!
//! Push owned frames in decode order. On each draw, replace the displayed
//! frame only if draw returns Some. Skipped frames are dropped by the queue.

use std::collections::VecDeque;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pacing {
    #[default]
    Adaptive,
    LowLatency,
    Extreme,
    Balanced,
}

mod playout;
mod policy;
pub use policy::PacingPolicy;
use policy::Selection;

#[derive(Clone, Copy, Debug, Default)]
pub struct PresentCost {
    pub render_p95_ms: f64,
    pub gpu_submit_p95_ms: f64,
}

fn finite_ms(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// Diagnostic only. The newest decoded frame never waits for the gate.
pub fn present_gate_lead_ms(cost: Option<PresentCost>, jitter_ms: f64) -> f64 {
    let base = match cost {
        Some(c) if c.render_p95_ms.is_finite() || c.gpu_submit_p95_ms.is_finite() => {
            (finite_ms(c.render_p95_ms) + finite_ms(c.gpu_submit_p95_ms) + 1.0).clamp(1.5, 8.0)
        }
        _ => 3.0,
    };
    base + 1.5 * finite_ms(jitter_ms).min(8.0)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameTiming {
    /// Zero marks missing network telemetry and is excluded from miss attribution.
    pub network_complete: Duration,
    /// As in AVFrameQueue, zero makes push use its timestamp for both stages.
    pub decode_done: Duration,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Recoveries {
    /// No transport match for the recovering frame. Do not blame delivery.
    pub unknown_arrival: u64,
    /// From the FIRST empty draw to the next decoded picture. The existing
    /// recovery buckets below measure from the last draw in the run.
    pub quick_runs: u64,
    pub received_by_first: u64,
    pub decoded_by_first: u64,
    pub within_2_ms: u64,
    pub within_5_ms: u64,
    pub later: u64,
    pub assembled: u64,
    pub decoded: u64,
    pub longest_ms: f64,
}

/// Excess spacing relative to consecutive RTP timestamps, not one-way latency.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Arrival {
    #[default]
    Unknown,
    OnTime,
    FirstPacketLate,
    AssemblyLate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkipTiming {
    pub first: u64,
    pub assembly: u64,
    pub on_time: u64,
    pub unknown: u64,
}

impl SkipTiming {
    pub fn record(&mut self, arrival: Arrival) {
        match arrival {
            Arrival::FirstPacketLate => self.first += 1,
            Arrival::AssemblyLate => self.assembly += 1,
            Arrival::OnTime => self.on_time += 1,
            Arrival::Unknown => self.unknown += 1,
        }
    }
    pub fn merge(&mut self, other: Self) {
        self.first += other.first;
        self.assembly += other.assembly;
        self.on_time += other.on_time;
        self.unknown += other.unknown;
    }
    pub fn since(self, prev: Self) -> Self {
        Self {
            first: self.first.saturating_sub(prev.first),
            assembly: self.assembly.saturating_sub(prev.assembly),
            on_time: self.on_time.saturating_sub(prev.on_time),
            unknown: self.unknown.saturating_sub(prev.unknown),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct QueueStats {
    pub skip_timing: SkipTiming,
    pub pacing: Option<Pacing>,
    /// Subset of skipped retired before the presentation queue.
    pub handoff_skips: u64,
    pub depth: usize,
    pub selected: u64,
    pub early: u64,
    pub overflow: u64,
    pub skipped: u64,
    pub empty: u64,
    pub scheduled_holds: u64,
    pub max_push_burst: u64,
    pub resyncs: u64,
    pub source_fps: f64,
    pub jitter_ms: f64,
    pub recoveries: Recoveries,
}

impl QueueStats {
    pub fn dropped(self) -> u64 {
        self.overflow + self.skipped
    }
}

struct Queued<T> {
    measured: bool,
    arrival: Arrival,
    frame: T,
    timing: FrameTiming,
    deadline: Duration,
}

/// Match AVFrameQueue::capacityFor. This is a hard burst limit, independent
/// of the smaller playout target selected by the pacing policy.
pub fn burst_capacity(depth: usize) -> usize {
    depth.max(1).saturating_add(5)
}

// A static desktop can send just one new picture. Allow three 60 Hz
// refreshes of jitter before draining a tail, including at startup.
const IDLE_TAIL: Duration = Duration::from_millis(50);
const SOURCE_PAUSE: Duration = Duration::from_millis(100);
// An adjusting reserve keeps its spare pictures after one this late, since
// late pictures of that size tend to repeat.
const BADLY_LATE: Duration = Duration::from_millis(50);
const LATE_HOLD: Duration = Duration::from_secs(1);
const STALL_HISTORY: Duration = Duration::from_secs(5);

mod recovery;
pub use recovery::StallRecovery;

pub struct FrameQueue<T> {
    queue: VecDeque<Queued<T>>,
    limit: usize,
    target: usize,
    fps: u32,
    mode: Pacing,
    adaptive: Adaptive,
    reserve: Option<Reserve>,
    steady: Option<SteadyDelivery>,
    playout: Option<playout::Playout>,
    filter: ArrivalFilter,
    stats: QueueStats,
    burst: u64,
    misses: Option<(Duration, Duration)>,
}

impl<T> FrameQueue<T> {
    pub fn new(depth: usize, fps: u32, mode: Pacing) -> Self {
        let max_buffer = mode.policy().reserve_limit();
        Self {
            queue: VecDeque::new(),
            limit: burst_capacity(depth),
            target: depth.saturating_sub(1).min(max_buffer),
            fps,
            mode,
            adaptive: Adaptive::default(),
            reserve: None,
            steady: None,
            playout: None,
            filter: ArrivalFilter::default(),
            stats: QueueStats::default(),
            burst: 0,
            misses: None,
        }
    }

    /// Opt in only at queue creation. The saved depth remains the ceiling,
    /// and the compressed and decoded burst capacities stay unchanged.
    pub fn with_adaptive_reserve(mut self, enabled: bool) -> Self {
        if enabled
            && self.reserve.is_none()
            && self.mode.policy().uses_credit()
            && matches!(self.fps, 30 | 60)
            && self.target > 0
        {
            self.reserve = Some(Reserve::new(self.target, self.fps));
            // Start with one safety frame for full-rate motion when the
            // profile allows two. An idle source releases it immediately.
            self.target = usize::from(self.fps == 60 && self.target == 2);
        }
        self
    }

    /// Switch Smooth at 60 Hz can spend the last spare on full-rate motion.
    /// Call after enabling the adjusting reserve.
    pub fn with_empty_reserve(mut self, enabled: bool) -> Self {
        if let Some(reserve) = self.reserve.as_mut().filter(|_| enabled && self.fps == 60) {
            reserve.keeps_spare = false;
            self.target = 0;
        }
        self
    }

    /// On Switch 60/60, retire an older Low Latency picture on a steady
    /// link or when its successor has already waited. Never delay a draw.
    pub fn with_steady_low_latency(mut self, enabled: bool) -> Self {
        self.steady = (enabled
            && self.mode == Pacing::LowLatency
            && self.fps == 60
            && self.target == 1
            && self.playout.is_none())
        .then(SteadyDelivery::default);
        self
    }

    /// Show pictures at their stream time instead of on arrival. Only on a
    /// screen that refreshes faster than the stream, and never for Low Latency
    /// or Extreme.
    /// Smooth allows the longest wait, and the clock replaces its reserve.
    pub fn with_playout(mut self, enabled: bool) -> Self {
        let cap = match self.mode {
            Pacing::Balanced => Some(playout::BALANCED_CAP),
            Pacing::Adaptive => Some(playout::SMOOTH_CAP),
            Pacing::LowLatency | Pacing::Extreme => None,
        };
        self.playout = cap.filter(|_| enabled).map(playout::Playout::new);
        if self.playout.is_some() {
            self.reserve = None;
        }
        self
    }

    /// Reproduce alpha.16's retired 12 ms clock in the playback replay only.
    #[cfg(feature = "pacing-replay")]
    pub fn with_legacy_low_latency_clock(mut self) -> Self {
        assert_eq!(self.mode, Pacing::LowLatency);
        self.steady = None;
        self.playout = Some(playout::Playout::new(12_000));
        self
    }

    /// When the oldest queued picture should be shown. None without a playout
    /// clock or a picture.
    pub fn playout_due(&self) -> Option<Duration> {
        self.playout.as_ref()?;
        self.queue.front().map(|frame| frame.deadline)
    }

    pub fn has_playout(&self) -> bool {
        self.playout.is_some()
    }

    pub fn with_tuning(mut self, tuning: FrameTuning) -> Self {
        if tuning.preallocate_frames {
            self.queue.reserve_exact(self.limit.min(32) + 1);
        }
        if tuning.tracks_arrivals() {
            self = self.with_adaptive_reserve(true);
            if let Some(r) = &mut self.reserve {
                // Transport tuning starts empty and only reserves frames for measured jitter.
                self.target = 0;
                r.transport = Some(TransportTiming {
                    tuning,
                    ..Default::default()
                });
            }
        }
        self
    }

    /// Supply frame number, 90 kHz RTP timestamp and completion time in us before push.
    pub fn observe_transport(&mut self, sample: Option<(i32, u32, u64)>) {
        let Some(r) = &mut self.reserve else { return };
        let Some(s) = &mut r.transport else { return };
        let previous = std::mem::replace(&mut s.last, sample);
        let delta = previous
            .zip(sample)
            .and_then(|((n, t, a), (next, stamp, b))| {
                let ticks = stamp.wrapping_sub(t);
                let gap = Duration::from_micros(b.checked_sub(a)?);
                if next != n.wrapping_add(1)
                    || a == 0
                    || !(1..9000).contains(&ticks)
                    || gap >= SOURCE_PAUSE
                {
                    return None;
                }
                let expected = Duration::from_micros((u64::from(ticks) * 100 + 4) / 9);
                Some((gap, gap.abs_diff(expected)))
            });
        if let Some((gap, error)) = delta {
            let mut margin = Duration::ZERO;
            if s.tuning.jitter_buffer {
                s.jitter_us += (error.as_micros() as f64 - s.jitter_us) / 16.0;
                margin = Duration::from_micros((3.0 * s.jitter_us) as u64 + 500);
            }
            if s.tuning.spike_buffer {
                margin = margin.max(error);
            }
            // One late frame under a full period needs at most one spare.
            r.adjust(gap, margin / 2, &mut self.target);
        } else {
            s.jitter_us = 0.0;
            self.target = 0;
            r.trim = false;
            r.stable = Duration::ZERO;
        }
    }

    pub fn capacity(&self) -> usize {
        self.limit
    }
    pub fn target_depth(&self) -> usize {
        self.target
    }

    /// Inspect geometry before committing a low-latency selection.
    pub fn newest(&self) -> Option<&T> {
        self.queue.back().map(|entry| &entry.frame)
    }

    /// Both pictures must already belong to the owner before a catch-up.
    pub fn pair(&self) -> Option<(&T, &T)> {
        (self.queue.len() == 2).then(|| (&self.queue[0].frame, &self.queue[1].frame))
    }

    pub fn stats(&self) -> QueueStats {
        let source_fps = if !self.mode.policy().uses_credit() && self.filter.interval > 0.0 {
            1e9 / self.filter.interval
        } else {
            self.adaptive.arrivals.fps
        };
        QueueStats {
            pacing: Some(self.mode),
            depth: self.queue.len(),
            source_fps,
            jitter_ms: self
                .reserve
                .as_ref()
                .and_then(|r| r.transport.as_ref())
                .map_or(self.filter.jitter / 1e6, |s| s.jitter_us / 1000.0),
            ..self.stats
        }
    }

    pub fn push(&mut self, frame: T, now: Duration, timing: Option<FrameTiming>) {
        self.push_with_arrival(frame, now, timing, Arrival::Unknown)
    }

    pub fn push_with_arrival(
        &mut self,
        frame: T,
        now: Duration,
        timing: Option<FrameTiming>,
        arrival: Arrival,
    ) {
        self.push_stamped(frame, now, timing, arrival, None)
    }

    /// Supply the 90 kHz RTP timestamp for playout and Switch cadence checks.
    pub fn push_stamped(
        &mut self,
        frame: T,
        now: Duration,
        timing: Option<FrameTiming>,
        arrival: Arrival,
        rtp: Option<u32>,
    ) {
        let timing = timing.filter(|t| !t.decode_done.is_zero());
        let measured = timing.is_some();
        let timing = timing.unwrap_or(FrameTiming {
            network_complete: now,
            decode_done: now,
        });
        let deadline = match self.mode.policy().selection {
            Selection::Credit if self.playout.is_some() => {
                // Keep the arrival rate for diagnostics.
                self.adaptive.arrivals.record(now, self.fps);
                // Never hold a picture without a stream time.
                match (&mut self.playout, rtp) {
                    (Some(clock), Some(rtp)) => clock.due(rtp, now),
                    _ => now,
                }
            }
            Selection::Credit => {
                if let Some(reserve) = &mut self.reserve {
                    let mut rate_reset = false;
                    if !reserve.keeps_spare {
                        if let Some(fps) = reserve.record_stream_time(rtp) {
                            rate_reset = fps == 0.0;
                            // Preserve fractional draw credit across the switch.
                            self.adaptive.arrivals = Arrivals {
                                fps,
                                ..Default::default()
                            };
                        }
                    }
                    if reserve.transport.is_none()
                        && reserve.record(now, &mut self.target, rate_reset, self.queue.is_empty())
                    {
                        self.adaptive.arrivals = Arrivals::default();
                    }
                }
                self.adaptive.arrivals.record(now, self.fps);
                Duration::ZERO
            }
            Selection::Fresh { .. } => {
                if let Some(link) = &mut self.steady {
                    link.record(rtp.filter(|_| measured), timing);
                }
                let deadline = self.filter.record(now, self.fps);
                match (&mut self.playout, rtp) {
                    (Some(clock), Some(rtp)) => clock.due(rtp, now),
                    // Never hold a picture without a stream time.
                    (Some(_), None) => now,
                    (None, _) => deadline,
                }
            }
        };
        self.queue.push_back(Queued {
            measured,
            arrival,
            frame,
            timing,
            deadline,
        });
        self.burst += 1;
        self.stats.max_push_burst = self.stats.max_push_burst.max(self.burst);
        if let Some((first, last)) = self.misses.take() {
            // A decoded picture can wait for the owner to drain it. Attribute
            // the first check to decode completion, not the later queue push.
            let r = &mut self.stats.recoveries;
            r.unknown_arrival += u64::from(timing.network_complete.is_zero());
            r.quick_runs +=
                u64::from(timing.decode_done.saturating_sub(first) <= Duration::from_millis(5));
            r.received_by_first +=
                u64::from(!timing.network_complete.is_zero() && timing.network_complete <= first);
            r.decoded_by_first +=
                u64::from(!timing.decode_done.is_zero() && timing.decode_done <= first);
            // Preserve the original push-time buckets from the last check.
            let delay = now.saturating_sub(last);
            if delay <= Duration::from_millis(2) {
                r.within_2_ms += 1;
            } else if delay <= Duration::from_millis(5) {
                r.within_5_ms += 1;
            } else {
                r.later += 1;
            }
            r.assembled +=
                u64::from(!timing.network_complete.is_zero() && timing.network_complete <= last);
            r.decoded += u64::from(!timing.decode_done.is_zero() && timing.decode_done <= last);
            r.longest_ms = r
                .longest_ms
                .max(now.saturating_sub(first).as_secs_f64() * 1000.0);
        }

        if self.queue.len() > self.limit {
            let excess = self.queue.len() - (self.target + 1);
            for skipped in self.queue.drain(..excess) {
                self.stats.skip_timing.record(skipped.arrival);
            }
            self.stats.overflow += excess as u64;
            match self.mode.policy().selection {
                // Stream times stay valid after a burst.
                _ if self.playout.is_some() => {}
                Selection::Credit => self.adaptive.reset(),
                Selection::Fresh { .. } => {
                    let step = nominal_ns(self.fps) as u64;
                    self.filter.seed(now, step as f64);
                    for (i, frame) in self.queue.iter_mut().enumerate() {
                        frame.deadline = now.saturating_add(Duration::from_nanos(step * i as u64));
                        self.filter.deadline = frame.deadline;
                    }
                }
            }
        }
    }

    /// Returns a fresh frame and its timestamps. None means hold the previous
    /// frame or wait for startup. Pass the latest present cost if available.
    pub fn draw(&mut self, now: Duration, cost: Option<PresentCost>) -> Option<(T, FrameTiming)> {
        self.draw_inner(now, cost, None, None)
    }

    /// One diagnostic draw. The caller validates picture IDs and generation.
    /// Report whether this request actually changed Low Latency's selection.
    pub fn draw_low_pair(
        &mut self,
        now: Duration,
        cost: Option<PresentCost>,
    ) -> Option<(T, FrameTiming, bool)> {
        let mut changed = false;
        let (picture, timing) = self.draw_inner(now, cost, None, Some(&mut changed))?;
        Some((picture, timing, changed))
    }

    /// Trial only. Keep deadline and accounting identical to ordinary draws.
    pub fn draw_recovering(
        &mut self,
        now: Duration,
        cost: Option<PresentCost>,
        recovery: &mut StallRecovery,
    ) -> Option<(T, FrameTiming)> {
        self.draw_inner(now, cost, Some(recovery), None)
    }

    pub fn depth(&self) -> usize {
        self.queue.len()
    }

    /// Permit the decoder to reuse an empty Switch Smooth tick during a
    /// short interruption of full-rate motion. Recheck the incoming stamp
    /// before consuming it. Recurring stalls keep the recovery reserve.
    pub fn can_reuse_empty_tick(&self, now: Duration) -> bool {
        self.reserve.as_ref().is_some_and(|r| {
            if r.full_rate_left == 0 || r.recurring {
                return false;
            }
            if self.queue.is_empty() {
                // Two empty ticks plus half a tick of scheduler slack.
                return self
                    .adaptive
                    .last_paced_pick
                    .is_some_and(|pick| now.saturating_sub(pick) <= r.period * 5 / 2);
            }
            // During rate estimation draw_inner can intentionally hold a
            // lone spare. Do not rebase the owner's clock on that hold.
            self.target != 1
                || self.depth() > 1
                || self.adaptive.resync
                || self.adaptive.arrivals.fps > 0.0
        })
    }

    fn draw_inner(
        &mut self,
        now: Duration,
        cost: Option<PresentCost>,
        recovery: Option<&mut StallRecovery>,
        low_pair: Option<&mut bool>,
    ) -> Option<(T, FrameTiming)> {
        self.burst = 0;
        let depth = self.queue.len();
        let retained = std::mem::take(&mut self.adaptive.retained_pair);
        let due = match self.mode.policy().selection {
            _ if self.playout.is_some() && depth > 0 => {
                // After a stall several pictures are due. Show the newest.
                let due = self.queue.iter().rposition(|f| f.deadline <= now);
                let Some(due) = due else {
                    self.stats.scheduled_holds += 1;
                    return None;
                };
                due + 1
            }
            Selection::Fresh { .. } => {
                if self.stats.selected > 0 && depth <= self.target + 1 {
                    if let Some(front) = self.queue.front() {
                        let cap = if self.fps > 0 {
                            350.0 / self.fps as f64
                        } else {
                            8.0
                        };
                        let lead = present_gate_lead_ms(cost, self.filter.jitter / 1e6).min(cap);
                        let gate = Duration::from_nanos((lead * 1e6) as u64);
                        self.stats.early += u64::from(now < front.deadline.saturating_sub(gate));
                    }
                }
                // Only retain already decoded pictures. Never wait to fill a reserve.
                // The age limit applies at selection, before GPU submission.
                let (keep, limit_ms) = self.mode.policy().retention(self.fps, self.target, depth);
                if keep == 0
                    || self.steady.as_ref().is_some_and(|link| {
                        link.skip_older(self.queue[0].timing, self.queue[1].timing, now)
                    })
                {
                    depth
                } else {
                    let first = depth.saturating_sub(keep + 1);
                    (first..depth - 1)
                        .find(|&i| {
                            let t = self.queue[i].timing;
                            self.queue[i].measured
                                && !t.network_complete.is_zero()
                                && t.network_complete <= t.decode_done
                                && t.decode_done <= now
                                && now - t.network_complete <= Duration::from_millis(limit_ms)
                        })
                        .map_or(depth, |i| i + 1)
                }
            }
            Selection::Credit if self.playout.is_some() => 0,
            Selection::Credit => {
                self.adaptive.record_draw(now);
                // A learned cadence can include intentional 24/30 fps
                // holds. Let those run until the source is truly paused.
                let tail_age = if self.stats.selected == 0 {
                    IDLE_TAIL
                } else {
                    SOURCE_PAUSE
                };
                // A 10 fps source can refresh the back of the queue before
                // every timeout. Bound the oldest picture's wait instead.
                // The last paced draw below still protects regular cadence.
                let idle_tail = self
                    .queue
                    .front()
                    .is_some_and(|first| now.saturating_sub(first.timing.decode_done) >= tail_age);
                if self.stats.selected == 0 && depth <= self.target.min(1) && !idle_tail {
                    return None;
                }
                let backlog = depth >= self.limit;
                if depth > 0 && (self.stats.selected == 0 || self.adaptive.resync || backlog) {
                    if backlog {
                        self.adaptive.arrivals = Arrivals::default();
                    }
                    let recovering = self.adaptive.resync && self.stats.selected > 0 && !backlog;
                    self.adaptive.credit = 0.0;
                    self.adaptive.resync = false;
                    self.adaptive.last_paced_pick = Some(now);
                    self.stats.resyncs += 1;
                    // After an empty draw, two regular pictures may finish
                    // before the next tick. Show the first while still fresh.
                    // Leave the second for normal credit and stale checks.
                    if recovering
                        && depth == 2
                        && self.target == 0
                        && self.reserve.as_ref().is_some_and(|r| {
                            r.transport.is_none()
                                && (r.established_cadence() || r.source_step.is_some())
                                && now.saturating_sub(self.queue[0].timing.decode_done) < r.period
                        })
                    {
                        self.adaptive.retained_pair = true;
                        1
                    } else {
                        // Trim to target + 1, then select the oldest retained frame.
                        depth.saturating_sub(self.target).max(1)
                    }
                } else {
                    let target = if self.adaptive.arrivals.fps == 30.0
                        && self
                            .reserve
                            .as_ref()
                            .is_some_and(|r| r.expected_singles == Some(0))
                    {
                        // At half rate one picture covers two refreshes.
                        // A two-picture target would take the credit loop
                        // out of its 30/60 lock on each empty hold.
                        self.target.min(1)
                    } else if self.reserve.is_some()
                        && self.fps == 60
                        && depth > 0
                        && self.adaptive.arrivals.fps >= 54.0
                    {
                        // At full rate, don't repeat an image just to
                        // refill a reserve drained by jitter.
                        self.target.min(depth)
                    } else {
                        self.target
                    };
                    let mut due = self.adaptive.due(depth, target);
                    if due == 0
                        && depth > 0
                        && self.reserve.as_ref().is_some_and(|r| {
                            r.use_ready_picture(self.target, self.adaptive.arrivals.fps)
                        })
                    {
                        self.adaptive.credit = 0.0;
                        due = 1;
                    }
                    if due == 0
                        && idle_tail
                        && self
                            .adaptive
                            .last_paced_pick
                            .is_none_or(|pick| now.saturating_sub(pick) >= SOURCE_PAUSE)
                    {
                        // Drain one per refresh even if no more packets arrive.
                        // Preserve the ordinary backlog and resync policies.
                        self.adaptive.credit = 0.0;
                        1
                    } else if due == 0 {
                        // If we kept drawing through an idle source, the
                        // next isolated update should use the next refresh.
                        if depth == 0
                            && self.adaptive.arrivals.fps == 0.0
                            && self
                                .adaptive
                                .arrivals
                                .last
                                .is_some_and(|last| now.saturating_sub(last) >= SOURCE_PAUSE)
                        {
                            self.adaptive.reset();
                        }
                        self.stats.scheduled_holds += 1;
                        return None;
                    } else {
                        if depth != 0 {
                            self.adaptive.last_paced_pick = Some(now);
                        }
                        due.min(depth)
                    }
                }
            }
        };
        if due == 0 {
            if self.stats.selected > 0 {
                self.stats.empty += 1;
                self.misses.get_or_insert((now, now)).1 = now;
            }
            if self.mode.policy().uses_credit() && self.playout.is_none() {
                self.adaptive.reset();
            }
            return None;
        }
        // Release at most one excess picture when a stable interval has
        // earned a smaller reserve. Never postpone a sparse tail to refill.
        let mut due = due;
        if let Some(reserve) = &mut self.reserve {
            // Credit can leave a permanent extra frame after a burst even
            // when the reserve target stayed the same. Retire at most one
            // stale picture on a real draw, never on a scheduled hold.
            let behind = self.fps == 60
                && due == 1
                && depth > self.target + 1
                && (self.adaptive.arrivals.fps >= 54.0
                    // A stamp discontinuity after saving a pair can zero
                    // the estimate for 250 ms. The successor still ages.
                    || (retained && reserve.source_step.is_none()
                        && reserve.rtp[3].zip(reserve.rtp[4])
                            .is_none_or(|(a,b)| (750..1530).contains(&b.wrapping_sub(a)))))
                && self.queue.front().is_some_and(|frame| {
                    now.saturating_sub(frame.timing.decode_done)
                        >= reserve.period * (self.target as u32 + 1)
                });
            if reserve.since_late >= LATE_HOLD
                // After recurring stalls leave one more picture from the
                // recovery burst. Never wait for it or grow queue capacity.
                && (!reserve.recurring || depth > self.target + 2)
                && (std::mem::take(&mut reserve.trim) || behind)
                && depth > self.target + due
            {
                due += 1;
            }
            // A scheduled hold can leave the same surplus as a resync.
            self.adaptive.retained_pair |= due == 1
                && depth == 2
                && self.target == 0
                && !reserve.keeps_spare
                && reserve.transport.is_none()
                && !reserve.coarse_clock()
                && reserve.established_cadence();
            // Retire at most one additional stale picture. Keep the full
            // reserve and, after a five-refresh stall, one extra picture.
            if reserve.full_rate_left > 0
                && !reserve.recurring
                && self.target == 2
                && depth > self.target + due + usize::from(reserve.last_stall.is_some())
                && self.queue.get(due - 1).is_some_and(|frame| {
                    let at = frame.timing.network_complete;
                    frame.measured
                        && !at.is_zero()
                        && now.saturating_sub(at) >= Duration::from_millis(60)
                })
            {
                due += 1;
            }
        }
        if let Some(recovery) = recovery {
            if self.mode == Pacing::Balanced
                && self.fps == 60
                && self.target == 1
                && recovery.correct(now, &self.queue, due)
            {
                due += 1;
            }
        }
        if let Some(changed) = low_pair {
            if self.mode == Pacing::LowLatency
                && self.fps == 60
                && self.target == 1
                && self.playout.is_none()
                && depth == 2
                && due == 1
            {
                due = 2;
                *changed = true;
            }
        }
        self.stats.skipped += (due - 1) as u64;
        for skipped in self.queue.drain(..due - 1) {
            self.stats.skip_timing.record(skipped.arrival);
        }
        let selected = self.queue.pop_front()?;
        self.stats.selected += 1;
        Some((selected.frame, selected.timing))
    }
}

#[derive(Default, Clone, Copy)]
pub struct FrameTuning {
    pub jitter_buffer: bool,
    pub spike_buffer: bool,
    pub gradual_release: bool,
    pub preallocate_frames: bool,
}

impl FrameTuning {
    pub fn tracks_arrivals(self) -> bool {
        self.jitter_buffer || self.spike_buffer
    }
}

#[derive(Default)]
struct TransportTiming {
    tuning: FrameTuning,
    last: Option<(i32, u32, u64)>,
    jitter_us: f64,
}

/// Track host cadence separately from network jitter. Low Latency can
/// recognize a full-rate game even when packets arrive unevenly.
#[derive(Default)]
struct SteadyDelivery {
    last: Option<(u32, u64)>,
    full_rate: u8,
    intervals: u8,
    offset: i32,
    min: i32,
    max: i32,
}

impl SteadyDelivery {
    fn skip_older(&self, older: FrameTiming, newer: FrameTiming, now: Duration) -> bool {
        let old = now.saturating_sub(older.network_complete) > Duration::from_millis(18);
        if old && self.intervals >= 120 {
            return true;
        }
        // Keep a spare for coalesced deliveries. Four consecutive 60 fps
        // steps exclude the three-in-four cadence of a 45 fps game.
        if self.full_rate < 4
            || newer
                .network_complete
                .saturating_sub(older.network_complete)
                < Duration::from_millis(4)
        {
            return false;
        }
        // A decoded successor that already waited 5 ms would pay another
        // refresh if retained. Preserve the earlier 4 ms rule for older
        // pictures on a sustained full-rate stream.
        let waited = now.saturating_sub(newer.decode_done);
        waited >= Duration::from_millis(5)
            || (old && self.full_rate >= 12 && waited >= Duration::from_millis(4))
    }

    fn record(&mut self, rtp: Option<u32>, timing: FrameTiming) {
        let sample = rtp
            .filter(|_| {
                !timing.network_complete.is_zero() && timing.network_complete <= timing.decode_done
            })
            .map(|stamp| (stamp, timing.network_complete.as_micros() as u64));
        let mut full_rate = 0;
        if let Some(((prev, start), (stamp, end))) = self.last.zip(sample) {
            let step = stamp.wrapping_sub(prev);
            let elapsed = end.wrapping_sub(start);
            // Allow half a millisecond of host timestamp variation per
            // picture. Even 58 fps falls outside this band.
            if (1455..=1545).contains(&step) && elapsed < 100_000 {
                full_rate = self.full_rate.saturating_add(1);
            }
            if (1470..=1530).contains(&step) && elapsed < 100_000 {
                // Ninths of a microsecond keep the 90 kHz conversion exact.
                self.offset += elapsed as i32 * 9 - step as i32 * 100;
                self.min = self.min.min(self.offset);
                self.max = self.max.max(self.offset);
                if self.max - self.min <= 3000 * 9 {
                    self.last = sample;
                    self.full_rate = full_rate;
                    self.intervals = self.intervals.saturating_add(1);
                    return;
                }
            }
        }
        *self = Self {
            last: sample,
            full_rate,
            ..Self::default()
        };
    }
}

struct Reserve {
    transport: Option<TransportTiming>,
    // Five stamps give four intervals. One short step in a slower game
    // must not establish full-rate motion.
    rtp: [Option<u32>; 5],
    full_rate_left: u32,
    singles: u8,
    previous_singles: Option<u8>,
    recent_burst: u8,
    expected_singles: Option<u8>,
    last_stall: Option<Duration>,
    recurring: bool,
    ceiling: usize,
    period: Duration,
    last: Option<Duration>,
    stable: Duration,
    trim: bool,
    keeps_spare: bool,
    regular_decodes: u8,
    source_step: Option<u32>,
    since_late: Duration,
}

impl Reserve {
    fn use_ready_picture(&self, target: usize, fps: f64) -> bool {
        // With no Switch reserve, let an empty tick supply the repeat.
        // Holding a ready picture for credit can make it stale on the next
        // draw. Two 54 fps intervals span up to 3334 RTP ticks. Allow
        // another two ticks per endpoint only with independent evidence
        // from four regular decode intervals. A slower confirmed cadence
        // can also spend its ready picture until the next rate change.
        if !self.keeps_spare
            && target == 0
            && (fps >= 180_000.0 / 3334.0
                || self.source_step.is_some()
                || (fps >= 180_000.0 / 3338.0
                    && self.regular_decodes >= 4
                    && self.expected_singles.is_some()))
        {
            return true;
        }
        // Full-rate RTP can outlast a dip in the arrival estimate. During
        // estimation keep the one-picture cushion under mild jitter.
        self.full_rate_left > 0 && (target > 1 || fps > 0.0)
    }

    fn new(ceiling: usize, fps: u32) -> Self {
        Self {
            transport: None,
            rtp: [None; 5],
            full_rate_left: 0,
            singles: u8::MAX,
            previous_singles: None,
            recent_burst: 0,
            expected_singles: None,
            last_stall: None,
            recurring: false,
            ceiling,
            period: Duration::from_secs_f64(1.0 / f64::from(fps)),
            last: None,
            stable: Duration::ZERO,
            trim: false,
            keeps_spare: true,
            regular_decodes: 0,
            source_step: None,
            since_late: Duration::MAX,
        }
    }

    // Only the Switch's 60 fps adjusting reserve uses these timestamps.
    // A refresh is 1500 ticks at 90 kHz. Missing, repeated, or backwards
    // stamps and gaps of three refreshes or more restart the window.
    fn record_stream_time(&mut self, rtp: Option<u32>) -> Option<f64> {
        let step = self.rtp[4].zip(rtp).map(|(a, b)| b.wrapping_sub(a));
        // Steps below a quarter refresh cannot establish a new cadence.
        // Otherwise tiny deltas could keep renewing the full-rate grace.
        if matches!(step, Some(375..4500)) {
            self.rtp.rotate_left(1);
        } else {
            self.rtp.fill(None);
        }
        self.rtp[4] = rtp;
        // A missing picture or an uneven host timestamp can perturb the
        // filtered rate. Spend ready pictures for at most 200 ms of media
        // time (12 draws at 60 fps). Never use this grace for stall history.
        self.full_rate_left = match step {
            _ if self.full_rate() => 18_000,
            Some(ticks @ 1..4500) => self.full_rate_left.saturating_sub(ticks.max(1500)),
            _ => 0,
        };
        let was_slow = self.expected_singles.is_some();
        let rate = self.slower_rate(step, was_slow);
        if self.expected_singles.is_some() {
            self.full_rate_left = 0;
        }
        // A discontinuity during a slow run invalidates its forced rate.
        // Zero restores the ordinary startup estimator until new samples arrive.
        rate.or_else(|| was_slow.then_some(0.))
    }

    // The stream may stay at 60 while the game slows down. Either the host
    // sends evenly spaced pictures or it omits slots on a 60 Hz grid. Never
    // infer a change from decode jitter or a single missing picture.
    fn slower_rate(&mut self, step: Option<u32>, was_slow: bool) -> Option<f64> {
        let tracking = self.full_rate_left > 0 || was_slow;
        match step {
            // A true capture grid is tighter than the full-rate test.
            // Two ticks per slot allow 59.94–60.05 Hz and RTP rounding.
            Some(1498..=1502) => {
                self.singles = self.singles.saturating_add(1);
                if self.singles > self.expected_singles? {
                    // The next expected skip didn't happen. Resume now,
                    // without waiting for the arrival filter to catch up.
                    self.expected_singles = None;
                    return Some(60.);
                }
            }
            Some(2996..=3004) => {
                // Two double steps separated by n single steps cover n+2
                // refreshes and n+1 pictures. Stop at 58 fps (28 singles)
                // so occasional unrelated losses don't establish a cadence.
                let n = std::mem::replace(&mut self.singles, 0);
                // Four regular steps between two skips also satisfy
                // full_rate(). Require repeated spacing to override that
                // evidence. Two isolated losses can look like a slowdown.
                let repeats = self.previous_singles == Some(n);
                self.previous_singles = ((tracking || repeats) && n <= 28).then_some(n);
                let needs_reserve = self.recent_burst > 0 || self.expected_singles.is_some();
                self.expected_singles = self
                    .previous_singles
                    .filter(|_| n < 4 || (repeats && needs_reserve));
            }
            _ => {
                self.singles = u8::MAX;
                self.previous_singles = None;
                self.expected_singles = None;
                let [_, _, Some(a), Some(b), Some(c)] = self.rtp else {
                    return None;
                };
                // Both intervals survived the discontinuity check above.
                let (x, y) = (b.wrapping_sub(a), c.wrapping_sub(b));
                let shorter = x.min(y);
                if !tracking || shorter <= 1530 {
                    return None;
                }
                // Require 1% agreement. Once established, allow one lost
                // picture in either interval. A bounded decoder handoff
                // can otherwise erase the cadence just after a stall.
                let fps = if x.abs_diff(y) * 100 <= shorter {
                    180_000. / f64::from(x + y)
                } else if was_slow && x.max(y).abs_diff(2 * shorter) * 100 <= 2 * shorter {
                    90_000. / f64::from(shorter)
                } else {
                    return None;
                };
                self.expected_singles = Some(0);
                return Some(fps);
            }
        }
        let n = f64::from(self.expected_singles?);
        Some(60. * (n + 1.) / (n + 2.))
    }

    fn full_rate(&self) -> bool {
        // Host catch-up can briefly run at twice the stream rate. Keep the
        // slow edge at 2% so a 58 fps game still gets its scheduled holds.
        self.rtp[0]
            .zip(self.rtp[4])
            .is_some_and(|(first, last)| (4 * 750..=4 * 1530).contains(&last.wrapping_sub(first)))
    }

    // Returns true when the arrival estimate must restart independently
    // of the RTP estimator (coarse or missing stamps, or a new cadence).
    fn record(&mut self, now: Duration, target: &mut usize, rate_reset: bool, empty: bool) -> bool {
        let Some(previous) = self.last.replace(now) else {
            return false;
        };
        let gap = now.saturating_sub(previous);
        // Without precise RTP, require eight consecutive 54–58 fps
        // decode intervals. A full missing slot or stall never qualifies.
        let fallback = !self.keeps_spare
            && empty
            && self.regular_decodes >= 8
            && (self.rtp[3].is_none() || self.rtp[4].is_none() || self.coarse_clock())
            && (Duration::from_micros(20_834)..Duration::from_millis(31)).contains(&gap);
        self.regular_decodes =
            if (Duration::from_micros(17_000)..=Duration::from_micros(18_519)).contains(&gap) {
                self.regular_decodes.saturating_add(1)
            } else {
                0
            };
        // 50–58 fps on a regular capture grid can still spend ready
        // pictures safely on a quiet link. Only opt into the slower credit
        // schedule after two pictures arrived within half a refresh.
        if !self.keeps_spare {
            self.recent_burst = if gap >= SOURCE_PAUSE {
                0
            } else if gap < self.period / 2 {
                60
            } else {
                self.recent_burst.saturating_sub(1)
            };
        }
        // At 60 fps a five-refresh gap exhausts even a full normal
        // reserve. Keep burst credit only after it happens twice while
        // source time still advances normally. A real pause ends the run.
        if self.ceiling == 2
            && self.expected_singles.is_none()
            && self.full_rate()
            && gap < SOURCE_PAUSE
        {
            let recent = self
                .last_stall
                .is_some_and(|t| now.saturating_sub(t) < STALL_HISTORY);
            if gap >= self.period * 5 {
                self.last_stall = Some(now);
                self.recurring = recent;
            } else if !recent {
                self.last_stall = None;
                self.recurring = false;
            }
        } else {
            self.last_stall = None;
            self.recurring = false;
        }
        if gap >= SOURCE_PAUSE {
            // Isolated desktop updates should not prime a jitter buffer.
            self.stable = Duration::ZERO;
            self.trim = false;
            *target = 0;
            self.source_step = None;
            return false;
        }
        // The host can leave a partial slot between cadences. When the
        // old clock resets with no spare left, don't spend the next two
        // draws rebuilding a reserve for a gap already present at source.
        let step = self.rtp[3].zip(self.rtp[4]).map(|(a, b)| b.wrapping_sub(a));
        let established = self.source_step.is_some_and(|a| {
            self.rtp[..4].windows(2).all(|w| {
                w[0].zip(w[1])
                    .is_some_and(|(x, y)| y.wrapping_sub(x).abs_diff(a) <= 9)
            })
        });
        let continuing = self.source_step.is_some_and(|a| match step {
            Some(b) => {
                // Two intervals each have two endpoints with up to two
                // ticks of noise plus one tick of interval rounding.
                let tolerance = if self.coarse_clock() {
                    90
                } else if established {
                    9
                } else {
                    2
                };
                a.abs_diff(b) <= tolerance
                    && gap.abs_diff(Duration::from_nanos(u64::from(b) * 100_000 / 9))
                        < self.period / 2
            }
            None => {
                gap.abs_diff(Duration::from_nanos(u64::from(a) * 100_000 / 9))
                    < Duration::from_millis(1)
            }
        });
        // A second matching step means the source actually slowed down.
        // Keep the original interval as reference so gradual drift cannot
        // renew this exception forever. On exit, relearn the arrival rate
        // instead of holding faster pictures for the previous slow rate.
        let ended = self.source_step.is_some() && !continuing;
        // A further downshift can follow a stable slow run. Require three
        // matching prior intervals before changing the reference again.
        let slower = self.source_step.zip(step).is_some_and(|(a, b)| {
            ended
                && (1799..2996).contains(&b)
                && b > a
                && gap < self.period * 2
                && gap.abs_diff(Duration::from_nanos(u64::from(b) * 100_000 / 9)) < self.period / 2
                && established
        });
        let error =
            if continuing || slower || fallback || (empty && rate_reset && self.source_gap(gap)) {
                if !continuing {
                    self.source_step =
                        Some(step.unwrap_or_else(|| (gap.as_micros() * 9 / 100) as u32));
                }
                *target = 0;
                self.trim = false;
                Duration::ZERO
            } else {
                self.source_step = None;
                self.delivery_error(gap)
            };
        self.adjust(gap, error, target);
        fallback || (ended && !rate_reset && self.expected_singles.is_none())
    }

    fn coarse_clock(&self) -> bool {
        self.rtp.windows(2).all(|w| {
            w[0].zip(w[1])
                .is_some_and(|(a, b)| b.wrapping_sub(a) % 90 == 0)
        })
    }

    fn established_cadence(&self) -> bool {
        self.regular_step().is_some() && self.near_full_run()
    }

    // Two steps can be just a late pair after a full-rate run. Require
    // one more interval of history, allowing a tick of RTP rounding at
    // either edge when checking continuity across the next draw.
    fn near_full_run(&self) -> bool {
        self.rtp[1..].windows(2).all(|w| {
            w[0].zip(w[1])
                .is_some_and(|(a, b)| (1530..=1668).contains(&b.wrapping_sub(a)))
        })
    }

    fn regular_step(&self) -> Option<u32> {
        let [_, _, Some(a), Some(b), Some(c)] = self.rtp else {
            return None;
        };
        let (x, y) = (b.wrapping_sub(a), c.wrapping_sub(b));
        (x.min(y) > 1530 && x.max(y) <= 1667 && x.abs_diff(y) <= 1).then_some(y)
    }

    fn source_gap(&self, gap: Duration) -> bool {
        let [_, Some(a), Some(b), Some(c), Some(d)] = self.rtp else {
            return false;
        };
        let (x, y, z) = (b.wrapping_sub(a), c.wrapping_sub(b), d.wrapping_sub(c));
        // Allow one tick of rounding around 54 fps. Exclude full-rate
        // steps, a missing 60 Hz frame (3000 ticks), and delivery stalls.
        x.min(y) > 1530
            && x.max(y) <= 1668
            && x.abs_diff(y) <= 1
            && (1799..2996).contains(&z)
            && gap < self.period * 2
            && gap.abs_diff(Duration::from_nanos(u64::from(z) * 100_000 / 9)) < self.period / 2
    }

    fn delivery_error(&self, gap: Duration) -> Duration {
        let error = gap.abs_diff(self.period);
        // Only reconsider a late gap that would request one spare. Keep
        // burst, stall and full-rate recovery on the nominal clock.
        if self.keeps_spare
            || gap <= self.period
            || error < self.period / 4
            || error >= self.period / 2
        {
            return error;
        }
        // At 54 fps the host itself accounts for 1.85 ms of the 4.17 ms
        // threshold. Require two regular 90 kHz steps between the full-rate
        // window and the rounded 54 fps limit used by use_ready_picture.
        if let Some(y) = self.regular_step() {
            gap.saturating_sub(Duration::from_nanos(u64::from(y) * 100_000 / 9))
        } else {
            error
        }
    }

    fn adjust(&mut self, gap: Duration, error: Duration, target: &mut usize) {
        self.since_late = if error >= BADLY_LATE {
            Duration::ZERO
        } else {
            self.since_late.saturating_add(gap)
        };
        let desired = if error >= self.period / 2 {
            2
        } else if error >= self.period / 4
            || (self.keeps_spare
                && self.transport.is_none()
                && self.ceiling == 2
                && self.period == Duration::from_nanos(16_666_667))
        {
            1
        } else {
            0
        }
        .min(self.ceiling);
        if desired < *target
            && self
                .transport
                .as_ref()
                .is_some_and(|s| !s.tuning.gradual_release)
        {
            *target = desired;
            self.trim = true;
            return;
        }
        if desired >= *target || self.recurring {
            self.stable = Duration::ZERO;
            if desired > *target {
                *target = desired;
                self.trim = false;
            }
        } else {
            self.stable += gap;
            if self.stable >= Duration::from_secs(2) {
                *target -= 1;
                self.stable = Duration::ZERO;
                self.trim = true;
            }
        }
    }
}

#[test]
fn isolated_stall_expires_after_five_seconds_of_full_rate_delivery() {
    let mut r = Reserve::new(2, 60);
    let mut target = 2;
    for i in 0..5 {
        r.record_stream_time(Some(i * 1500));
    }
    r.record(Duration::ZERO, &mut target, false, false);
    let stalled = r.period * 5;
    r.record(stalled, &mut target, false, false);
    assert_eq!(r.last_stall, Some(stalled));
    for tick in 1..300 {
        r.record(stalled + r.period * tick, &mut target, false, false);
    }
    assert_eq!(r.last_stall, Some(stalled));
    r.record(stalled + STALL_HISTORY, &mut target, false, false);
    assert!(r.last_stall.is_none() && !r.recurring);
}

#[test]
fn smooth_vacancy_expires_and_does_not_override_an_estimation_hold() {
    let mut q = FrameQueue::new(3, 60, Pacing::Adaptive)
        .with_adaptive_reserve(true)
        .with_empty_reserve(true);
    let period = Duration::from_nanos(16_666_667);
    for i in 1..=5 {
        q.push_stamped(i, period * i, None, Arrival::Unknown, Some(i * 1500));
        assert!(q.draw(period * i, None).is_some());
    }
    assert!(q.can_reuse_empty_tick(period * 7));
    assert!(!q.can_reuse_empty_tick(period * 8));
    let now = period * 6 + Duration::from_millis(5);
    q.push_stamped(6, now, None, Arrival::Unknown, Some(9000));
    assert_eq!(q.target_depth(), 1);
    assert!(!q.can_reuse_empty_tick(now));
    assert!(q.draw(now, None).is_none());
}

#[test]
fn switch_smooth_distinguishes_slow_motion_from_a_single_lost_frame() {
    let mut r = Reserve::new(2, 60);
    let mut stamp = u32::MAX - 8500;
    let mut step = |r: &mut Reserve, ticks| {
        stamp = stamp.wrapping_add(ticks);
        r.record_stream_time(Some(stamp))
    };
    for _ in 0..5 {
        assert_eq!(step(&mut r, 1500), None);
    }
    assert_eq!(step(&mut r, 2000), None);
    assert!(r.full_rate_left > 0);
    assert_eq!(step(&mut r, 2000), Some(45.));
    assert_eq!(step(&mut r, 4000), Some(45.));
    assert_eq!(step(&mut r, 2000), Some(45.));
    assert_eq!(r.full_rate_left, 0);
    assert_eq!(step(&mut r, 1500), Some(60.));

    for singles in [0, 2, 4, 10, 28] {
        for _ in 0..32 {
            step(&mut r, 1500);
        }
        assert_eq!(step(&mut r, 3000), None);
        for _ in 0..singles {
            assert_eq!(step(&mut r, 1500), None);
        }
        if singles >= 4 {
            r.keeps_spare = false;
            let mut target = 0;
            let now = Duration::from_secs(singles as u64);
            r.record(now, &mut target, false, false);
            // Repeated widely spaced skips on a quiet link keep the
            // low-delay schedule until a delivery burst calls for cover.
            for _ in 0..2 {
                assert_eq!(step(&mut r, 3000), None);
                for _ in 0..singles {
                    step(&mut r, 1500);
                }
            }
            r.record(now + Duration::from_millis(4), &mut target, false, false);
        }
        let fps = 60. * f64::from(singles + 1) / f64::from(singles + 2);
        assert_eq!(step(&mut r, 3000), Some(fps));
        for _ in 0..singles {
            assert_eq!(step(&mut r, 1500), Some(fps));
            assert_eq!(r.full_rate_left, 0);
        }
        assert_eq!(step(&mut r, 1500), Some(60.));
    }
    step(&mut r, 3000);
    assert_eq!(step(&mut r, 3000), Some(30.));
    assert_eq!(r.record_stream_time(None), Some(0.));
    assert_eq!(step(&mut r, 3000), None);
    assert_eq!(step(&mut r, 3000), None);
}

#[test]
fn switch_grid_requires_regular_slots_even_when_refresh_is_fractional() {
    for (steps, expected) in [
        // A 59.94 Hz grid with one missed slot in four.
        ([3003, 1501, 1502, 3003], Some(45.)),
        // Irregular host delays from the 15 Mbps recording.
        ([3040, 1500, 1500, 3006], None),
    ] {
        let mut r = Reserve::new(2, 60);
        for i in 0..=4 {
            r.record_stream_time(Some(i * 1500));
        }
        let mut stamp = 6000;
        let mut rate = None;
        for delta in steps {
            stamp += delta;
            rate = r.record_stream_time(Some(stamp));
        }
        assert_eq!(rate, expected);
    }
}

#[test]
fn full_rate_grace_expires_on_a_slower_source_or_broken_timeline() {
    let primed = || {
        let mut reserve = Reserve::new(2, 60);
        for i in 0..=4u32 {
            reserve.record_stream_time(Some(1500u32.wrapping_sub((4 - i) * 1500)));
            assert_eq!(reserve.full_rate(), i == 4);
        }
        assert!(reserve.full_rate());
        reserve
    };
    let mut reserve = primed();
    for i in 1..=6 {
        reserve.record_stream_time(Some(1500 + i * 3000));
        assert!(!reserve.full_rate());
        assert_eq!(reserve.full_rate_left > 0, i == 1);
    }
    // Tiny, invalid steps must not preserve a stale rate indefinitely.
    let mut reserve = primed();
    for i in 1..=12 {
        reserve.record_stream_time(Some(1500 + i));
        assert_eq!(reserve.full_rate_left > 0, i < 12);
    }
    for next in [None, Some(1500), Some(0), Some(6000), Some(11_000)] {
        let mut reserve = primed();
        reserve.record_stream_time(next);
        assert_eq!(reserve.full_rate_left, 0);
    }
}

#[derive(Default)]
struct Arrivals {
    start: Duration,
    last: Option<Duration>,
    intervals: u64,
    fps: f64,
}

impl Arrivals {
    fn record(&mut self, now: Duration, fps: u32) {
        let last = self.last.replace(now);
        if last.is_none_or(|t| now.saturating_sub(t) > Duration::from_millis(500)) {
            self.start = now;
            self.intervals = 0;
            return;
        }
        self.intervals += 1;
        let elapsed = now.saturating_sub(self.start);
        if elapsed >= Duration::from_millis(250) {
            let max = if fps > 0 { fps as f64 } else { 240.0 };
            let sample = (self.intervals as f64 / elapsed.as_secs_f64()).clamp(1.0, max);
            self.fps = if self.fps == 0.0 {
                sample
            } else {
                self.fps * 0.65 + sample * 0.35
            };
            self.start = now;
            self.intervals = 0;
        }
    }
}

#[derive(Default)]
struct Adaptive {
    retained_pair: bool,
    arrivals: Arrivals,
    last_draw: Option<Duration>,
    last_paced_pick: Option<Duration>,
    draw_ns: u64,
    credit: f64,
    resync: bool,
}

impl Adaptive {
    fn reset(&mut self) {
        self.arrivals = Arrivals::default();
        self.resync = true;
        self.credit = 0.0;
    }

    fn record_draw(&mut self, now: Duration) {
        let Some(last) = self.last_draw.replace(now) else {
            return;
        };
        let delta = now.saturating_sub(last);
        if delta.is_zero() || delta > Duration::from_millis(250) {
            self.draw_ns = 0;
            self.credit = 0.0;
            self.resync = true;
        } else if self.draw_ns == 0 {
            self.draw_ns = delta.as_nanos() as u64;
        } else {
            self.draw_ns = (self.draw_ns * 15 + delta.as_nanos() as u64) / 16;
        }
    }

    fn due(&mut self, depth: usize, target: usize) -> usize {
        if self.arrivals.fps == 0.0 || self.draw_ns == 0 {
            return usize::from(depth > target);
        }
        let base = self.draw_ns as f64 / (1e9 / self.arrivals.fps).floor();
        let error = depth as f64 - (target + 1) as f64;
        // Lock 30/60 and 60/60 near equilibrium to avoid alternating short
        // and long refreshes. Allow catch-up when the backlog grows.
        if (base - 0.5).abs() <= 0.02 && (-2.0..=1.0).contains(&error) {
            self.credit += 0.5;
        } else if (base - 1.0).abs() <= 0.02 && error.abs() <= 1.0 {
            self.credit = 0.0;
            return 1;
        } else {
            self.credit += (base + (error * 0.01).clamp(-0.08, 0.08)).max(0.0);
        }
        let due = self.credit as usize;
        self.credit -= due as f64;
        due
    }
}

fn nominal_ns(fps: u32) -> f64 {
    1e9 / if fps == 0 { 60.0 } else { fps as f64 }
}

#[derive(Default)]
struct ArrivalFilter {
    last: Option<Duration>,
    deadline: Duration,
    interval: f64,
    velocity: f64,
    jitter: f64,
}

impl ArrivalFilter {
    fn seed(&mut self, now: Duration, interval: f64) {
        self.last = Some(now);
        self.interval = interval;
        self.velocity = 0.0;
        self.jitter = interval * 0.1;
        self.deadline = now.saturating_add(Duration::from_nanos(interval as u64));
    }

    fn record(&mut self, now: Duration, fps: u32) -> Duration {
        let nominal = nominal_ns(fps);
        let measured = self
            .last
            .map(|last| now.saturating_sub(last).as_nanos() as f64);
        let Some(delta) = measured.filter(|d| *d <= (4.0 * nominal).max(250e6)) else {
            self.seed(now, nominal);
            return self.deadline;
        };
        self.last = Some(now);
        let predicted = self.interval + self.velocity;
        let error = delta - predicted;
        let alpha = if error.abs() > predicted * 0.5 {
            0.25
        } else {
            0.125
        };
        let beta = alpha * alpha / (2.0 - alpha);
        let min = if fps > 0 {
            1e9 / (fps as f64 * 1.2)
        } else {
            0.0
        };
        self.interval = (predicted + alpha * error).clamp(min, 1e9);
        let limit = self.interval * 0.2;
        self.velocity = (self.velocity + beta * error).clamp(-limit, limit);
        self.jitter = self.jitter * 0.875 + error.abs() * 0.125;

        let step = Duration::from_nanos(if fps > 0 { nominal } else { self.interval } as u64);
        let next = self.deadline.saturating_add(step);
        let target = now.saturating_add(step);
        self.deadline = if next < now.saturating_sub(step) || next > target.saturating_add(step) {
            now
        } else if error.abs() < step.as_nanos() as f64 * 0.25 && next < target {
            next + (target - next) / 16
        } else {
            next
        };
        self.deadline
    }
}
