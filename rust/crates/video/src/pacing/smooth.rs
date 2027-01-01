//! Smooth selection. A scheduled hold leaves the picture queued. An
//! empty draw is reported to the owner and resets the credit estimator.
use super::*;

impl<T> FrameQueue<T> {
    pub(super) fn smooth_due(&mut self, now: Duration, aligned: bool) -> Option<usize> {
        let depth = self.queue.len();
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
            return Some(self.resync_due(now, backlog));
        }

        let target = self.credit_target();
        let mut due = self.adaptive.due(depth, target);
        if due == 0
            && depth > 0
            && self
                .reserve
                .as_ref()
                .is_some_and(|r| r.use_ready_picture(self.target, self.adaptive.arrivals.fps))
        {
            self.adaptive.credit = 0.0;
            due = 1;
        }
        if aligned {
            due = self.aligned_credit(now, due);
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
            return Some(1);
        }
        if due == 0 {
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
        }
        if depth != 0 {
            self.adaptive.last_paced_pick = Some(now);
        }
        Some(due.min(depth))
    }

    fn resync_due(&mut self, now: Duration, backlog: bool) -> usize {
        let depth = self.queue.len();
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
    }

    fn credit_target(&self) -> usize {
        let depth = self.queue.len();
        if self
            .reserve
            .as_ref()
            .is_some_and(|r| r.half_rate(self.adaptive.arrivals.fps))
        {
            // At half rate one picture covers two refreshes.
            // A two-picture target would take the credit loop
            // out of its 30/60 lock on each empty hold.
            self.target.min(1)
        } else if self.reserve.is_some()
            && self.fps == 60
            && depth > 0
            && self.adaptive.arrivals.fps >= FAST_SOURCE_FPS
        {
            // At full rate, don't repeat an image just to
            // refill a reserve drained by jitter.
            self.target.min(depth)
        } else {
            self.target
        }
    }

    fn aligned_credit(&mut self, now: Duration, due: usize) -> usize {
        let Some(front) = self.queue.front().filter(|f| f.measured) else {
            return due;
        };
        let Some(r) = self
            .reserve
            .as_ref()
            .filter(|r| r.switch_reserve() && !r.recurring)
        else {
            return due;
        };
        let depth = self.queue.len();
        let age = now.saturating_sub(front.timing.decode_done);
        // Keep half-rate and slower confirmed cadences on one phase when
        // decode jitter straddles the latch. Near-full rates draw now.
        let fps = self.adaptive.arrivals.fps;
        let slower = fps > 30.0 && fps <= SLOW_SOURCE_FPS && r.expected_singles == Some(0);
        if due > 0
            && depth == 1
            && (r.half_rate(fps)
                || (slower
                    && self
                        .adaptive
                        .last_paced_pick
                        .is_some_and(|at| now.saturating_sub(at) < r.period * 3 / 2)))
            && age < Duration::from_millis(3)
        {
            self.adaptive.credit = 1.0 - fps / 60.0 + 1e-6;
            return 0;
        }
        if due == 0 && depth >= 2 && age >= r.period * 2 && r.changing_rate() {
            // Spend a hold before stale credit builds a
            // backlog. Keep the normal pick order.
            self.adaptive.credit = 0.0;
            return 1;
        }
        due
    }

    // Only a real selection can release surplus pictures. A recurring
    // stall keeps its cushion even after the reserve target shrinks.
    pub(super) fn release_surplus(
        &mut self,
        now: Duration,
        mut due: usize,
        retained: bool,
    ) -> usize {
        let depth = self.queue.len();
        let Some(reserve) = &mut self.reserve else {
            return due;
        };
        // Credit can leave a permanent extra frame after a burst even
        // when the reserve target stayed the same. Retire at most one
        // stale picture on a real draw, never on a scheduled hold.
        // A broken timestamp can zero the estimate for 250 ms after
        // saving a pair. The successor still ages during that interval.
        let behind = self.fps == 60
            && due == 1
            && depth > self.target + 1
            && (self.adaptive.arrivals.fps >= FAST_SOURCE_FPS
                || (retained
                    && reserve.source_step.is_none()
                    && reserve
                        .latest_step()
                        .is_none_or(|step| (750..Reserve::FULL_RATE_EDGE).contains(&step))))
            && self.queue.front().is_some_and(|frame| {
                now.saturating_sub(frame.timing.decode_done)
                    >= reserve.period * (self.target as u32 + 1)
            });
        // After recurring stalls leave one more picture from the recovery burst.
        if reserve.since_late >= LATE_HOLD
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
            && reserve.switch_reserve()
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
        due
    }
}
