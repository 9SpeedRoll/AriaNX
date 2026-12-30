//! Late pictures in the live graphs, each with its cause above it.
use super::*;
use crate::hitches::{self, Mark};
use artemis_benchmark::{Cause, LinkSample, Origin};

/// Ping readings from before a long freeze still matter when it ends.
const SAMPLES: usize = 160;

#[derive(Clone, Copy)]
pub(super) struct Event {
    pub us: u64,
    pub cause: Cause,
    origin: Origin,
    settled: bool,
}

impl Event {
    #[cfg(test)]
    pub fn settled(us: u64, cause: Cause) -> Self {
        Self {
            us,
            cause,
            origin: Origin::Unknown,
            settled: true,
        }
    }

    fn settle(&mut self, samples: &VecDeque<LinkSample>) {
        if !self.settled {
            self.cause = self.origin.cause(samples.iter());
            let now = samples.back().map_or(0, |s| s.at_us);
            self.settled = self.origin.settled(now);
        }
    }
}

pub(super) struct Causes {
    samples: VecDeque<LinkSample>,
    pub marks: Vec<Mark>,
}

impl Default for Causes {
    fn default() -> Self {
        Self {
            samples: VecDeque::with_capacity(SAMPLES),
            marks: Vec::with_capacity(fresh::WINDOW),
        }
    }
}

impl Causes {
    pub fn event(&self, us: u64, origin: Option<Origin>) -> Event {
        let origin = origin.unwrap_or_default();
        let mut event = Event {
            us,
            cause: Cause::Unknown,
            origin,
            settled: false,
        };
        event.settle(&self.samples);
        event
    }
}

impl Hud {
    /// Call after `observe` with the packet counts of the same tick. Counts
    /// and ping from after a gap can still name its cause.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn link(&mut self, now_ms: u64, batch: [u32; 7]) -> LinkSample {
        self.loss.observe(now_ms, batch);
        let [_, _, _, repaired, missing, _, lost] = batch.map(i64::from);
        let ping = self.sample.network.and_then(|n| n.round_trip);
        let at_us = self.sample.sampled_at.as_micros() as i64;
        let samples = &mut self.causes.samples;
        let sample = LinkSample {
            at_us,
            span_us: samples
                .back()
                .map_or(SAMPLE_INTERVAL_MS as i64 * 1000, |s| {
                    at_us.saturating_sub(s.at_us).max(0)
                }),
            repaired,
            missing,
            lost,
            ping_ms: ping.map_or(-1, |r| i64::from(r.ms)),
            ping_variance_ms: ping.map_or(-1, |r| i64::from(r.variance_ms)),
        };
        if samples.len() == SAMPLES {
            samples.pop_front();
        }
        samples.push_back(sample);
        for event in self.fresh.events().chain(self.recent_seconds.events()) {
            event.settle(samples);
        }
        sample
    }
}

/// Draw one row of labels with pointers. Reorders the marks.
pub(super) fn annotate(
    f: &mut Frame,
    l: &mut Labels,
    [left, right, lane, size]: [usize; 4],
    marks: &mut [Mark],
    text: impl Fn(&Mark) -> String,
) {
    for label in hitches::arrange(marks, [left, right], text, |t| l.width(f, t, size)) {
        let ink = hitches::color(label.mark.cause);
        let bounds = [label.x, lane, label.width + 2, size * 5 / 4];
        l.draw_line(f, bounds, &label.text, size, ink, false);
        if label.points {
            for part in hitches::pointer(&label.mark, lane + size + 3) {
                f.fill_rect(part, ink);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::hitches::scene::Scene;
    use artemis_benchmark::Shown;
    use artemis_playback::telemetry::{NetworkReadings, RoundTrip, Transport};
    use std::time::Duration;

    /// Feed a scene as the Switch does: a call per fresh picture and one per
    /// telemetry tick. Ends on the last tick.
    pub(crate) fn play(hud: &mut Hud, m: &mut Metrics, scene: &Scene) {
        let us = |v: i64| Duration::from_micros(v as u64);
        let mut shown = scene.shown.iter().peekable();
        let mut previous: Option<Shown> = None;
        m.snapshot.pipeline.first_present = Some(Duration::ZERO);
        hud.target_fps = 60;
        for link in &scene.links {
            while let Some(&[number, ready_us, decoded, selected, at_us]) =
                shown.next_if(|f| f[4] <= link.at_us)
            {
                let next = Shown {
                    number,
                    ready_us,
                    at_us,
                };
                let unit = scene
                    .received
                    .iter()
                    .find(|r| r.1.number == number)
                    .unwrap()
                    .1;
                let late = previous
                    .replace(next)
                    .filter(|p| at_us - p.at_us > 25_000)
                    .map(|p| {
                        // The receiver knows repairs only from the next tick.
                        let arrivals = scene.received.iter().map(|r| artemis_benchmark::Arrived {
                            repaired: false,
                            ..r.1
                        });
                        Origin::find(16_666, p, next, arrivals)
                    });
                m.received += 1;
                m.decoded += 1;
                m.presented += 1;
                m.bytes += 24_700;
                hud.shown(
                    us(at_us),
                    Some(Transport {
                        number: number as i32,
                        submitted: us(ready_us),
                        receive_us: 1000,
                        enqueue_us: 1700,
                        host_latency_tenths_ms: (unit.host_us / 100) as u16,
                        ..Default::default()
                    }),
                    Some(link.ping_ms as u32),
                    [300, 150, 70],
                    [us(ready_us + 150), us(decoded), us(selected)],
                    late,
                );
                m.last_presented = Some(artemis_playback::telemetry::FrameStamp {
                    number: None,
                    elapsed: us(at_us),
                });
            }
            m.sampled_at = us(link.at_us);
            m.network = Some(NetworkReadings {
                round_trip: Some(RoundTrip {
                    ms: link.ping_ms as u32,
                    variance_ms: link.ping_variance_ms as u32,
                }),
                ..Default::default()
            });
            let now = (link.at_us / 1000) as u64;
            hud.observe(now, m);
            let batch = [
                300,
                265,
                265,
                link.repaired as u32,
                link.missing as u32,
                318,
                link.lost as u32,
            ];
            assert_eq!(hud.link(now, batch).row()[2..], link.row()[2..]);
        }
    }

    pub(crate) fn causes(hud: &Hud) -> Vec<Cause> {
        hud.fresh.causes().flatten().collect()
    }

    #[test]
    fn live_hitches_get_the_cause_their_evidence_supports() {
        use crate::hitches::scene::scene;
        for cause in Cause::ALL {
            let mut hud = Hud::default();
            let mut m = Metrics::default();
            play(&mut hud, &mut m, &scene(10, &[(6000, cause)]));
            assert_eq!(causes(&hud), [cause]);
            let late: Vec<_> = hud
                .recent_seconds
                .events()
                .map(|e| (e.cause, e.settled))
                .collect();
            assert_eq!(late, [(cause, true)]);
        }
    }

    #[test]
    fn a_cause_waits_for_the_packet_count_and_never_changes_later() {
        use crate::hitches::scene::scene;
        let mut scene = scene(10, &[(6000, Cause::Loss)]);
        let all = std::mem::take(&mut scene.links);
        let split = all.iter().position(|l| l.missing > 0).unwrap();
        let mut hud = Hud::default();
        let mut m = Metrics::default();
        // Everything up to the lost packets, whose count is still to come.
        for link in &all[..split] {
            hud.sample.sampled_at = Duration::from_micros(link.at_us as u64);
            hud.link(link.at_us as u64 / 1000, [0; 7]);
        }
        scene.links = vec![all[split]];
        play(&mut hud, &mut m, &scene);
        assert_eq!(causes(&hud), [Cause::Loss]);
        for tick in 1..=SAMPLES as i64 + 1 {
            hud.sample.sampled_at =
                Duration::from_micros((all[split].at_us + tick * 250_000) as u64);
            hud.link(0, [0; 7]);
        }
        assert_eq!(hud.causes.samples.len(), SAMPLES);
        assert_eq!(causes(&hud), [Cause::Loss]);
    }
}
