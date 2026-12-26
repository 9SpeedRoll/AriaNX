//! One opt-in Switch selection. The caller owns backlog detection and rearming.
use super::*;
use crate::player::worker::Successor;

#[derive(Clone, Copy)]
pub(super) struct Request {
    pub(super) generation: u64,
    last: i32,
    handoff: Duration,
    tolerance_us: u128,
    budget: Duration,
    minimum: Duration,
    deadline_us: Option<u64>,
}

impl Request {
    pub(super) fn long_hold(self) -> bool {
        self.budget > Duration::from_millis(4)
    }

    fn deadline(self, decision: Duration, actual: Duration) -> Option<Duration> {
        let mut end = decision + self.budget;
        if let Some(limit) = self.deadline_us {
            end = end.min(Duration::from_micros(limit));
        }
        // Leave the one-shot available when preparation used up the slot.
        if (self.long_hold() || self.deadline_us.is_some())
            && end.saturating_sub(actual) < Duration::from_millis(1)
        {
            return None;
        }
        Some(end)
    }

    fn stable(self, from: Duration, to: Duration) -> bool {
        to.saturating_sub(from).as_micros().abs_diff(16_667) <= self.tolerance_us
    }

    fn matches(self, queue: &Queue, frame: &(Frame, Decoded), step: i32) -> bool {
        self.generation == queue.generation
            && frame.1.transport.is_some_and(|t| {
                t.number == self.last + step
                    && (step != 1 || self.stable(self.handoff, t.submitted))
            })
    }

    fn pair(self, queue: &Queue) -> bool {
        queue.frames.pair().is_some_and(|(old, new)| {
            self.matches(queue, old, 1)
                && self.matches(queue, new, 2)
                && self.stable(old.1.timing.network_complete, new.1.timing.network_complete)
                && old.0.width() == new.0.width()
                && old.0.height() == new.0.height()
        })
    }
}

impl Owner {
    pub(super) fn abort_recovery(&mut self) {
        if let Some(event) = self.recovery_event.as_mut() {
            event[5] = 4;
        }
    }
}

impl Player {
    /// Arm only the next scheduled pump. The previous picture must also be
    /// supplied during the pump, while HID is running on its own thread.
    /// Zero budget restricts recovery to a pair that is already published.
    /// Above 4 ms the caller explicitly allows waiting before decode starts.
    pub fn arm_recovery(&mut self, previous: &ScheduledFrame, budget_us: u32, min_decode_us: u32) {
        self.owner.recovery = previous
            .decoded
            .transport
            .filter(|t| t.number >= 0 && t.number.checked_add(2).is_some())
            .map(|t| Request {
                generation: previous.generation,
                last: t.number,
                handoff: t.submitted,
                tolerance_us: 5_000,
                budget: Duration::from_micros(budget_us.min(12_000).into()),
                minimum: Duration::from_micros(min_decode_us.into()),
                deadline_us: None,
            });
    }

    /// The caller supplies an absolute limit in the player epoch from
    /// retired GPU samples, after guarding delivery history and the HID loan.
    pub fn arm_recovery_until(
        &mut self,
        previous: &ScheduledFrame,
        budget_us: u32,
        min_decode_us: u32,
        deadline_us: u64,
    ) {
        self.arm_recovery(previous, budget_us, min_decode_us);
        if let Some(request) = &mut self.owner.recovery {
            request.deadline_us = Some(deadline_us);
        }
    }

    /// Take the last pump's [old ID, decision µs, decode elapsed µs (-1 if
    /// ready, -2 if no active decode), wait µs, selected ID, status].
    /// Status 1 = ready, 2 = after waiting, 3 = timeout, 4 = aborted,
    /// 5 = stock already chose newer.
    pub fn take_recovery(&mut self) -> Option<[i64; 6]> {
        self.owner.recovery = None;
        self.owner.recovery_event.take()
    }

    // The slot is due and prepared. Leave the old picture in the queue
    // until a real output, including a matching PTS, has reached the owner.
    pub(super) fn try_recovery(
        &mut self,
        request: Request,
        previous: Option<&ScheduledFrame>,
        now: &mut Duration,
    ) -> Result<bool, Error> {
        let (Some(q), Some(worker), Some(previous)) = (&self.owner.queue, &self.worker, previous)
        else {
            return Ok(false);
        };
        if self.owner.pacing != Pacing::LowLatency
            || !self.owner.pacing.policy().bounded(
                q.source_fps,
                self.owner.period,
                q.frames.target_depth(),
            )
            || previous.generation != request.generation
            || previous
                .decoded
                .transport
                .is_none_or(|t| t.number != request.last)
        {
            return Ok(false);
        }
        let long = request.long_hold();
        let size = (previous.frame.width(), previous.frame.height());
        if long
            && (previous.recovery_spent.get()
                || q.frames
                    .newest()
                    .is_none_or(|(frame, _)| (frame.width(), frame.height()) != size))
        {
            return Ok(false);
        }
        let decision = *now;
        let actual = if long || request.deadline_us.is_some() {
            self.owner.epoch.elapsed()
        } else {
            decision
        };
        let Some(end) = request.deadline(decision, actual) else {
            return Ok(false);
        };
        let mut event = [
            i64::from(request.last + 1),
            now.as_micros() as i64,
            -1,
            0,
            -1,
            1,
        ];
        if request.pair(q) {
            if long {
                previous.recovery_spent.set(true);
            }
            self.owner.recovery_event = Some(event);
            return Ok(true);
        }
        let Some(old) = q.frames.newest() else {
            return Ok(false);
        };
        if request.budget.is_zero() || q.frames.depth() != 1 || !request.matches(q, old, 1) {
            return Ok(false);
        }
        let expected = request.last + 2;
        let handoff = old.1.timing.network_complete;
        event[2] = {
            let Ok(state) = self.receiver.state.0.try_lock() else {
                return Ok(false);
            };
            if state.generation != request.generation
                || (long && state.telemetry.pending.iter().any(|t| t.number != expected))
                || state
                    .telemetry
                    .pending
                    .iter()
                    .rev()
                    .find(|t| t.number == expected)
                    .is_some_and(|t| !request.stable(handoff, t.submitted))
            {
                return Ok(false);
            }
            match state.telemetry.decoding {
                Some((id, start)) if id == expected => {
                    let Some(elapsed) = now.checked_sub(start) else {
                        return Ok(false);
                    };
                    if !long && elapsed < request.minimum {
                        return Ok(false);
                    }
                    elapsed.as_micros() as i64
                }
                None if long => -2,
                _ => return Ok(false),
            }
        };
        let deadline = self.owner.epoch + end;
        // A reset or publication error must still close the one-shot gate.
        event[5] = 4;
        self.owner.recovery_event = Some(event);
        let result = if long {
            previous.recovery_spent.set(true);
            let batch = worker.hold_for_successor(deadline, |batch| {
                batch.generation == request.generation
                    && batch.single_size == Some(size)
                    && batch.result.as_ref().is_ok_and(|(_, frames, timings)| {
                        frames.len() == 1
                            && timings.len() == 1
                            && timings[0].transport.is_some_and(|t| {
                                t.number == expected && request.stable(handoff, t.submitted)
                            })
                    })
            });
            match batch {
                Ok(batch) => {
                    // This exact publication passed the deadline and timing
                    // checks. A later burst must not displace the fallback.
                    self.accept_ready(Some(core::iter::once(Some(batch))))?;
                    Successor::Published
                }
                Err(reason) => reason,
            }
        } else {
            worker.wait_for_successor(deadline)
        };
        // Never drain late publications after a timeout. They remain available
        // to the following ordinary draw and this one still owns the fallback.
        event[5] = match result {
            Successor::Timeout => 3,
            Successor::Unavailable => 4,
            Successor::Published => {
                if !long {
                    self.drain_ready()?;
                }
                if self.owner.queue.as_ref().is_some_and(|q| request.pair(q)) {
                    2
                } else {
                    4
                }
            }
        };
        *now = self.owner.epoch.elapsed();
        event[3] = now.saturating_sub(decision).as_micros() as i64;
        if self
            .owner
            .queue
            .as_ref()
            .is_none_or(|q| q.generation != request.generation)
        {
            event[5] = 4;
        }
        self.owner.recovery_event = Some(event);
        Ok(event[5] == 2)
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;

    // This H.264 fixture outputs 100, 200, 300 in that order, even though
    // packet 300 is sent before 200 and is only emitted by a later decode.
    fn fixture(test: impl FnOnce(&mut Player, ScheduledFrame, &dyn Fn())) {
        let bytes = include_bytes!("../../../../decoder/tests/data/test.h264");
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
        let published = || ready.recv_timeout(Duration::from_secs(3)).unwrap();
        player.set_pacing(Pacing::LowLatency, 60);
        assert!(tx.configure(artemis_stream::H264, 32, 24, 60));
        tx.begin();
        assert!(tx.enqueue(1, true, 100, [&bytes[..486]].into_iter()));
        assert!(tx.enqueue(3, false, 300, [&bytes[486..575]].into_iter()));
        published();
        let previous = player.schedule(Platform::Switch, None).unwrap().unwrap();
        assert!(tx.enqueue(2, false, 200, [&bytes[575..]].into_iter()));
        published();
        player.owner.next = Duration::ZERO;
        test(&mut player, previous, &|| {
            assert!(tx.enqueue(4, true, 400, [&bytes[..486]].into_iter()));
            published();
        });
    }

    // This B-frame fixture enqueues compressed packets 1, 3, 2 without
    // waiting for real delivery. Test the delivery guard independently.
    fn arm_fixture(p: &mut Player, previous: &ScheduledFrame, budget: u32, minimum: u32) {
        p.arm_recovery(previous, budget, minimum);
        p.owner.recovery.as_mut().unwrap().tolerance_us = u128::MAX;
    }

    #[test]
    fn burst_rejected_and_reset_preserves_aborted_attempt() {
        fixture(|p, last, publish| {
            p.arm_recovery(&last, 4000, 250);
            let req = p.owner.recovery.unwrap();
            assert!(req.stable(Duration::ZERO, Duration::from_micros(11_667)));
            assert!(req.stable(Duration::ZERO, Duration::from_micros(21_667)));
            for us in [0, 1_000, 11_666, 21_668, 32_000] {
                assert!(!req.stable(Duration::ZERO, Duration::from_micros(us)));
            }
            p.drain_ready().unwrap();
            publish();
            p.drain_ready().unwrap();
            assert!(!req.pair(p.owner.queue.as_ref().unwrap()));
            p.owner.recovery_event = Some([2, 100, 500, 200, -1, 2]);
            p.owner.clear();
            assert_eq!(p.take_recovery(), Some([2, 100, 500, 200, -1, 4]));
            assert!(p.owner.recovery.is_none());
            assert!(p.take_recovery().is_none());
        });
    }

    #[test]
    fn exact_pair_arriving_during_prepare_uses_one_slot() {
        fixture(|p, last, publish| {
            arm_fixture(p, &last, 0, 0);
            let fresh = p
                .schedule_gameplay(
                    Platform::Switch,
                    Some(&mut |_| {
                        publish();
                        true
                    }),
                    Some(&last),
                )
                .unwrap()
                .unwrap();
            let [old, decision, elapsed, wait, selected, status] = p.take_recovery().unwrap();
            assert_eq!((old, elapsed, wait, selected), (2, -1, 0, 3));
            assert_eq!(decision, fresh.selected.as_micros() as i64);
            // A stalled Windows runner can exceed the ordinary 24 ms age cap.
            assert!(matches!(status, 1 | 5));
            assert_eq!(fresh.frame.pts(), Some(300));
            assert_eq!(p.owner.totals().selected, 2);
            assert_eq!(p.owner.totals().skipped, 1);
            assert!(p.take_recovery().is_none());
        });
    }

    #[test]
    fn timeout_keeps_the_old_picture_then_the_successor() {
        fixture(|p, last, publish| {
            p.receiver.state.lock().telemetry.decoding = Some((3, Duration::ZERO));
            arm_fixture(p, &last, 250, 0);
            let fresh = p
                .schedule_gameplay(Platform::Switch, Some(&mut |_| true), Some(&last))
                .unwrap()
                .unwrap();
            let [old, decision, elapsed, wait, selected, status] = p.take_recovery().unwrap();
            assert_eq!((old, selected, status), (2, 2, 3));
            assert_eq!(decision, elapsed);
            assert!(wait >= 250);
            assert_eq!(fresh.frame.pts(), Some(200));
            assert_eq!(p.owner.totals().skipped, 0);
            publish();
            p.owner.next = Duration::ZERO;
            let newer = p.schedule(Platform::Switch, None).unwrap().unwrap();
            assert_eq!(newer.frame.pts(), Some(300));
            assert!(p.take_recovery().is_none());
        });
    }

    #[test]
    fn wrong_id_new_decode_or_denied_prepare_cannot_trigger() {
        for (id, minimum, prepare) in [(4, 0, true), (3, u32::MAX, true), (3, 0, false)] {
            fixture(|p, last, _| {
                p.receiver.state.lock().telemetry.decoding = Some((id, Duration::ZERO));
                arm_fixture(p, &last, 500, minimum);
                let result = p
                    .schedule_gameplay(Platform::Switch, Some(&mut |_| prepare), Some(&last))
                    .unwrap();
                assert_eq!(result.is_some(), prepare);
                assert!(p.owner.recovery.is_none());
                assert!(p.take_recovery().is_none());
                p.request_idr();
                assert!(p.receiver.state.lock().telemetry.decoding.is_none());
                assert!(!p.can_redraw(&last));
            });
        }
    }

    #[test]
    fn publication_between_snapshot_and_wait_is_not_lost() {
        fixture(|p, last, publish| {
            p.drain_ready().unwrap();
            publish();
            // Model the publication racing the check. The worker's start
            // notification alone could not identify this successor.
            p.receiver.state.lock().telemetry.decoding = Some((3, Duration::ZERO));
            arm_fixture(p, &last, 4_000, 0);
            let request = p.owner.recovery.take().unwrap();
            let mut now = p.owner.epoch.elapsed();
            assert!(p.try_recovery(request, Some(&last), &mut now).unwrap());
            assert_eq!(p.take_recovery().unwrap()[5], 2);
            assert_eq!(p.owner.queue.as_ref().unwrap().frames.depth(), 2);
        });
    }

    #[test]
    fn calibrated_deadline_cannot_extend_a_hold_or_consume_a_late_slot() {
        fixture(|p, last, _| {
            let us = Duration::from_micros;
            p.arm_recovery_until(&last, 15_000, 250, 25_000);
            let request = p.owner.recovery.unwrap();
            assert_eq!(request.deadline(us(10_000), us(10_100)), Some(us(22_000)));
            assert_eq!(request.deadline(us(20_000), us(24_000)), Some(us(25_000)));
            assert_eq!(request.deadline(us(20_000), us(24_001)), None);
            assert_eq!(request.deadline(us(26_000), us(26_000)), None);
            p.arm_recovery_until(&last, 12_000, 250, 0);
            p.owner.recovery.as_mut().unwrap().tolerance_us = u128::MAX;
            let old = p
                .schedule_gameplay(Platform::Switch, Some(&mut |_| true), Some(&last))
                .unwrap()
                .unwrap();
            assert_eq!(old.frame.pts(), Some(200));
            assert!(p.take_recovery().is_none());
            assert!(!last.recovery_spent.get());
        });
    }

    #[test]
    fn long_hold_timeout_without_decode_keeps_the_old_id_and_spends_once() {
        fixture(|p, last, publish| {
            // No active decode. No fallback can be lost when the next
            // picture has not arrived by the absolute deadline.
            assert!(p.receiver.state.lock().telemetry.decoding.is_none());
            arm_fixture(p, &last, 12_000, 250);
            let old = p
                .schedule_gameplay(Platform::Switch, Some(&mut |_| true), Some(&last))
                .unwrap()
                .unwrap();
            let [id, _, elapsed, wait, selected, status] = p.take_recovery().unwrap();
            assert_eq!((id, elapsed, selected, status), (2, -2, 2, 3));
            assert!(wait >= 12_000);
            assert_eq!(old.frame.pts(), Some(200));
            assert_eq!(p.owner.totals().skipped, 0);
            assert!(last.recovery_spent.get());
            assert!(p.take_recovery().is_none());
            publish();
            p.owner.next = Duration::ZERO;
            let fresh = p.schedule(Platform::Switch, None).unwrap().unwrap();
            assert_eq!(fresh.frame.pts(), Some(300));
        });
    }

    #[test]
    fn long_hold_ready_pair_has_one_skip_and_obeys_low_minimum_gap() {
        fixture(|p, last, publish| {
            arm_fixture(p, &last, 12_000, 250);
            let fresh = p
                .schedule_gameplay(
                    Platform::Switch,
                    Some(&mut |_| {
                        publish();
                        true
                    }),
                    Some(&last),
                )
                .unwrap()
                .unwrap();
            let [id, _, elapsed, wait, selected, status] = p.take_recovery().unwrap();
            assert_eq!((id, elapsed, wait, selected), (2, -1, 0, 3));
            assert!(matches!(status, 1 | 5));
            assert!(last.recovery_spent.get());
            assert_eq!(p.owner.totals().skipped, 1);
            if status == 1 {
                assert_eq!(p.owner.next, fresh.selected + p.owner.period * 3 / 4);
            }
            assert!(!p.owner.draw_due(fresh.selected, Platform::Switch, true));
        });
    }

    #[test]
    fn long_hold_claims_only_a_valid_publication_and_never_retries() {
        for unstable in [false, true] {
            fixture(|p, last, publish| {
                p.drain_ready().unwrap();
                if unstable {
                    // Keep the emitted PTS but introduce a content ID gap.
                    p.receiver
                        .state
                        .lock()
                        .telemetry
                        .pending
                        .iter_mut()
                        .find(|t| t.presentation_us == 300)
                        .unwrap()
                        .number = 5;
                }
                // Stage the publication that would wake the owner. Remove
                // packet 4's unrelated, retained reference from this B-frame
                // fixture's metadata to model an idle, low-delay decoder.
                publish();
                p.receiver.state.lock().telemetry.pending.clear();
                arm_fixture(p, &last, 12_000, 250);
                let req = p.owner.recovery.take().unwrap();
                let mut now = p.owner.epoch.elapsed();
                let success = p.try_recovery(req, Some(&last), &mut now).unwrap();
                let row = p.take_recovery().unwrap();
                assert_eq!(row[2], -2);
                assert_eq!(row[5], if unstable { 4 } else { 2 });
                assert_eq!(success, !unstable);
                assert!(last.recovery_spent.get());
                assert!(!p.try_recovery(req, Some(&last), &mut now).unwrap());
                assert!(p.take_recovery().is_none());
                assert_eq!(
                    p.owner.queue.as_ref().unwrap().frames.depth(),
                    if unstable { 1 } else { 2 }
                );
                if unstable {
                    p.drain_ready().unwrap();
                    assert_eq!(p.owner.queue.as_ref().unwrap().frames.depth(), 2);
                }
            });
        }
    }
}
