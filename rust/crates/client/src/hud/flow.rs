use artemis_playback::telemetry::Metrics;
use std::time::Duration;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Stage {
    #[default]
    Live,
    Receive,
    Decode,
    Present,
}

impl Stage {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Live => "Video resumed",
            Self::Receive => "No new input frames",
            Self::Decode => "No decoder output",
            Self::Present => "No fresh display",
        }
    }
}

#[derive(Default)]
pub(super) struct Flow {
    pub stage: Stage,
    pub age: Duration,
    pub loss: Option<f64>,
    pub requests: u8,
    last_request: Option<u64>,
    silent_ms: u64,
}

impl Flow {
    // Only the HUD copy is adjusted. Use matching counter deltas instead of
    // mixing windows that close only on successful decode or presentation.
    pub fn sample(&mut self, previous: &Metrics, m: &mut Metrics, elapsed_ms: u64) {
        let elapsed = m.sampled_at.saturating_sub(previous.sampled_at);
        let seconds = if elapsed.is_zero() && elapsed_ms == 0 {
            f64::INFINITY
        } else if elapsed.is_zero() {
            elapsed_ms.max(1) as f64 / 1000.
        } else {
            elapsed.as_secs_f64()
        };
        let received = m.received.saturating_sub(previous.received);
        let lost = m.missing_frames.saturating_sub(previous.missing_frames);
        self.loss = if received > 0 && m.missing_frames >= previous.missing_frames {
            Some(100. * lost as f64 / (lost as f64 + received as f64))
        } else {
            None
        };
        let d = &mut m.snapshot.decode;
        d.network_dropped_frames = m.missing_frames;
        d.host_fps = (received as f64 + lost as f64) / seconds;
        d.received_fps = received as f64 / seconds;
        d.decoded_fps = m.decoded.saturating_sub(previous.decoded) as f64 / seconds;
        d.video_mbps = m.bytes.saturating_sub(previous.bytes) as f64 * 8e-6 / seconds;
        m.snapshot.render.rendered_fps =
            m.presented.saturating_sub(previous.presented) as f64 / seconds;

        let age = |stamp| m.sampled_at.saturating_sub(stamp);
        self.age = m.last_presented.map_or(Duration::ZERO, |s| age(s.elapsed));
        const GAP: Duration = Duration::from_millis(500);
        // Count elapsed telemetry time even before the first presentation.
        // Keep recovery tied to actual presentation age, not this HUD signal.
        self.silent_ms = if m.last_presented.is_some() || m.received != previous.received {
            0
        } else {
            self.silent_ms.saturating_add(elapsed_ms)
        };
        self.stage = if Duration::from_millis(self.silent_ms) >= GAP {
            Stage::Receive
        } else if self.age < GAP {
            Stage::Live
        } else if m.last_received.is_none_or(|r| age(r.submitted) >= GAP) {
            Stage::Receive
        } else if m.last_decoded.is_none_or(|s| age(s.elapsed) >= GAP) {
            Stage::Decode
        } else {
            Stage::Present
        };
        if m.presented != previous.presented {
            self.requests = 0;
        }
    }

    // A quiet desktop is possible. Bound keyframe traffic even if the host
    // sends just one picture in response to each request.
    pub fn recover(
        &mut self,
        now_ms: u64,
        since_display: Duration,
        send: impl FnOnce() -> bool,
    ) -> bool {
        let Some(&threshold) = [1500, 4500, 9000].get(self.requests as usize) else {
            return false;
        };
        if !matches!(self.stage, Stage::Receive | Stage::Decode)
            || self.age.min(since_display) < Duration::from_millis(threshold)
            || since_display >= Duration::from_secs(15)
            || self
                .last_request
                .is_some_and(|t| now_ms.saturating_sub(t) < 3000)
            || !send()
        {
            return false;
        }
        self.last_request = Some(now_ms);
        self.requests += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_playback::telemetry::{FrameStamp, Transport};

    fn frame(at: u64, count: u64) -> Metrics {
        let elapsed = Duration::from_millis(at);
        let stamp = Some(FrameStamp {
            elapsed,
            number: Some(count as i32),
        });
        Metrics {
            sampled_at: elapsed,
            received: count,
            decoded: count,
            presented: count,
            bytes: count * 1000,
            last_received: Some(Transport {
                submitted: elapsed,
                ..Default::default()
            }),
            last_presented: stamp,
            last_decoded: stamp,
            ..Default::default()
        }
    }

    #[test]
    fn silence_replaces_cached_rates_and_defers_loss_until_the_next_sequence() {
        let mut flow = Flow::default();
        let mut last = frame(42_821, 2224);
        last.missing_frames = 311;
        let mut m = last;
        m.snapshot.decode.received_fps = 59.9;
        m.snapshot.render.rendered_fps = 52.4;
        m.sampled_at += Duration::from_millis(14635);
        flow.sample(&last, &mut m, 14635);
        assert_eq!(flow.loss, None);
        assert_eq!(flow.stage, Stage::Receive);
        assert_eq!(flow.age.as_millis(), 14635);
        assert_eq!(m.snapshot.decode.received_fps, 0.);
        assert_eq!(m.snapshot.decode.decoded_fps, 0.);
        assert_eq!(m.snapshot.decode.video_mbps, 0.);
        assert_eq!(m.snapshot.render.rendered_fps, 0.);
        let mut resumed = frame(57_706, 2239);
        resumed.missing_frames = 316;
        flow.sample(&m, &mut resumed, 250);
        assert_eq!(flow.stage, Stage::Live);
        assert_eq!(flow.loss, Some(25.));
        assert_eq!(resumed.snapshot.render.rendered_fps, 60.);
    }

    #[test]
    fn requests_are_bounded_through_gaps_and_stop_on_new_pictures() {
        for gap in [443, 1214, 3686, 8212, 14635, 16000] {
            let mut flow = Flow::default();
            let mut m = frame(1000, 60);
            let mut sent = vec![];
            for t in (250..gap).step_by(250) {
                let old = m;
                let age = Duration::from_millis(t);
                m.sampled_at = Duration::from_millis(1000 + t);
                flow.sample(&old, &mut m, 250);
                flow.recover(t, age, || {
                    sent.push(t);
                    true
                });
            }
            assert_eq!(
                sent,
                [1500, 4500, 9000]
                    .into_iter()
                    .filter(|x| *x < gap)
                    .collect::<Vec<_>>()
            );
            let mut resumed = frame(1000 + gap, 61);
            flow.sample(&m, &mut resumed, 250);
            assert_eq!(flow.requests, 0);
            assert!(!flow.recover(gap, Duration::ZERO, || panic!()));
        }
    }

    #[test]
    fn distinguish_decoder_and_display_stalls_and_retry_full_queue() {
        let mut flow = Flow::default();
        let prev = frame(1000, 60);
        let mut m = frame(3000, 180);
        m.presented = prev.presented;
        m.last_presented = prev.last_presented;
        flow.sample(&prev, &mut m, 2000);
        let age = Duration::from_secs(2);
        assert_eq!(flow.stage, Stage::Present);
        assert!(!flow.recover(3000, age, || panic!()));
        m.last_decoded = prev.last_decoded;
        m.decoded = prev.decoded;
        flow.sample(&prev, &mut m, 2000);
        assert_eq!(flow.stage, Stage::Decode);
        assert!(!flow.recover(3000, age, || false));
        assert_eq!(flow.requests, 0);
        assert!(flow.recover(3250, age, || true));
        assert!(!flow.recover(3500, age, || panic!()));
    }
}
