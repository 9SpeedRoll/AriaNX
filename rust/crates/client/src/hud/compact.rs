//! Counter deltas over four telemetry ticks. No per-picture timing calls.
use super::*;
use artemis_benchmark::CadenceCounters;
use artemis_video::pacing::Pacing;

#[derive(Default, Clone, Copy)]
struct Tick {
    ms: u64,
    received: u64,
    decoded: u64,
    shown: u64,
    skipped: u64,
    overflow: u64,
    cadence: CadenceCounters,
}

#[derive(Default)]
pub(super) struct Window {
    ticks: [Tick; 4],
    count: usize,
    pub(super) fps: Option<[f64; 3]>,
    delta: CadenceCounters,
    paced: u64,
    high_since: Option<u64>,
    excessive: bool,
    overflow: u64,
}

impl Window {
    pub(super) fn observe(&mut self, ms: u64, m: &Metrics) {
        let q = m.snapshot.queue;
        let t = Tick {
            ms,
            received: m.received,
            decoded: m.decoded,
            shown: m.presented,
            skipped: q.skipped,
            overflow: q.overflow,
            cadence: m.snapshot.cadence_counters(),
        };
        let prior = self.ticks[0];
        if self.count == 0
            || prior.cadence.pacing != t.cadence.pacing
            || ms <= prior.ms
            || ms - prior.ms > 2000
            || t.shown < prior.shown
        {
            *self = Self::default();
        } else {
            let rate = |n: u64| n as f64 * 1000. / (ms - prior.ms) as f64;
            self.fps = Some([
                rate(t.received.saturating_sub(prior.received)),
                rate(t.decoded.saturating_sub(prior.decoded)),
                rate(t.shown - prior.shown),
            ]);
            self.delta = t.cadence.delta(prior.cadence);
            self.paced = t
                .skipped
                .saturating_sub(prior.skipped)
                .saturating_sub(self.delta.handoff_skips);
            self.overflow = t.overflow.saturating_sub(prior.overflow);
            // Freshness policies intentionally discard some frames. Require a
            // full window above 10% and another second of sustained pressure.
            let decoded = t.decoded.saturating_sub(prior.decoded);
            if ms - prior.ms >= 1000 && self.paced >= 3 && self.paced.saturating_mul(10) > decoded {
                self.excessive = ms - *self.high_since.get_or_insert(ms) >= 1000;
            } else {
                self.high_since = None;
                self.excessive = false;
            }
        }
        if self.count == 4 {
            self.ticks.rotate_left(1);
        } else {
            self.count += 1;
        }
        self.ticks[self.count - 1] = t;
    }
}

impl Hud {
    pub(super) fn pressure(&self) -> Option<&'static str> {
        let p = self.sample.snapshot.pipeline;
        let budget = 1000. / self.target_fps.max(1) as f64;
        let w = &self.recent;
        // Balanced and Smooth hold pictures on purpose. In replays at 30 and
        // 60 FPS their normal waits overlap the waits of a real backlog, so no
        // limit tells them apart. Use the active queue's mode, not the setting.
        let holds = matches!(
            self.sample.snapshot.queue.pacing,
            Some(Pacing::Balanced | Pacing::Adaptive)
        );
        if !holds
            && p.queue_wait.mean >= budget
            && p.queue_wait.mean >= p.client_pipeline.mean * 0.5
        {
            Some("Queue delay")
        } else if p.decode.mean >= budget {
            Some("Slow decode")
        } else if p.render.mean >= budget {
            Some("Slow draw")
        } else if w.overflow > 0 {
            Some("Queue full")
        } else if w.delta.handoff_skips > 0 {
            Some("Handoff skips")
        } else if w.paced > 0 && w.delta.skip_timing.first > w.paced / 2 {
            Some("Late first packet")
        } else if w.paced > 0 && w.delta.skip_timing.assembly > w.paced / 2 {
            Some("Late assembly")
        } else if w.excessive {
            Some("Pacing skips")
        } else {
            None
        }
    }

    pub(super) fn status(&self) -> (&'static str, Color) {
        if self.flow.stage != Stage::Live {
            return (self.stage_label(self.flow.stage), PINK);
        }
        let network = self.network_status();
        if network.1 == PINK {
            return network;
        }
        // Match the Performance verdict without formatting its advice on every draw.
        if let Some(s) = self.gpu_wait_warning().or_else(|| self.pressure()) {
            return (s, PINK);
        }
        network
    }

    pub(super) fn compact_lines(&self) -> Vec<String> {
        let s = self.sample.snapshot;
        let p = s.pipeline;
        let w = &self.recent;
        let c = w.delta;
        let rates = w.fps.map_or_else(
            || "Sampling".into(),
            |[rx, dec, out]| format!("In {rx:.1}   Decode {dec:.1}   Out {out:.1} FPS"),
        );
        let mode = if s.queue.pacing.is_none() {
            "Starting"
        } else {
            s.cadence_counters().mode_label()
        };
        let status = self.status().0;
        let headline = if self.flow.stage == Stage::Live {
            format!(
                "{mode}   {status}   Pipeline {:.1} ms",
                p.client_pipeline.mean
            )
        } else {
            format!("{mode}   {status}   {} ms", self.flow.age.as_millis())
        };
        let waits = c
            .recovered_runs
            .saturating_sub(c.received_by_first + c.unknown_arrival);
        let decoding = c.received_by_first.saturating_sub(c.decoded_by_first);
        let a = c.skip_timing;
        let [acquire, fence] = self.fresh.gpu_peaks(self.target_fps as usize);
        let mut lines = Vec::with_capacity(9 + usize::from(self.display_queue.is_some()));
        lines.extend([
            headline,
            rates,
            format!(
                "Decode {:.1}   Queue {:.1}   Draw {:.1} ms   Q {}/{}",
                p.decode.mean, p.queue_wait.mean, p.render.mean, s.queue.depth, s.queue_target
            ),
            format!(
                "Skips   pacing {}   handoff {}   full {}",
                w.paced, c.handoff_skips, w.overflow
            ),
            format!(
                "Late first {}   late assembly {}   OK {}   ? {}",
                a.first, a.assembly, a.on_time, a.unknown
            ),
            format!(
                "Waits   arrival {waits}   decode {decoding}   ready {}   ? {}",
                c.decoded_by_first, c.unknown_arrival
            ),
            format!(
                "Peak acq/fence {:.1}/{:.1} ms  {} {}",
                acquire as f64 / 1000.,
                fence as f64 / 1000.,
                self.loss.title(),
                self.loss.value()
            ),
            format!(
                "{}RTT {}   Host proc avg {}",
                if self.usb_route { "USB   " } else { "" },
                rtt_label(transport_rtt(&self.sample)),
                host_avg_label(host_avg_tenths(&self.sample)),
            ),
        ]);
        if let Some([behind, total, omitted]) = self.display_queue {
            lines.push(format!(
                "Display behind {behind}/{total}   Omitted {omitted}"
            ));
        }
        lines.push(self.stream_label.clone());
        lines
    }
}

pub(super) fn debug(
    f: &mut Frame,
    labels: &mut Labels,
    lines: &[String],
    previous: &[String],
    corner: i32,
    accent: Color,
) {
    const WIDTH: usize = 416;
    const ROW: usize = 19;
    let x = if corner % 2 == 1 { 1262 - WIDTH } else { 18 };
    let top = if corner >= 2 {
        700usize.saturating_sub(ROW * lines.len())
    } else {
        24
    };
    for (i, line) in lines.iter().enumerate() {
        if previous.get(i) == Some(line) {
            continue;
        }
        let y = top + i * ROW;
        f.fill_rect([x, y, WIDTH, ROW], [18, 18, 28, 220]);
        let color = match i {
            0 => accent,
            1 => WHITE,
            _ => [213, 213, 228, 255],
        };
        labels.draw(f, [x + 8, y + 1, WIDTH - 16], line, 17, color, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_queue_counts_are_optional_and_separate_from_pacing_skips() {
        let mut hud = Hud::default();
        let ordinary = hud.compact_lines();
        hud.display_queue = Some([121, 342, 1]);
        let mut enabled = hud.compact_lines();
        assert_eq!(
            enabled.remove(enabled.len() - 2),
            "Display behind 121/342   Omitted 1"
        );
        assert_eq!(enabled, ordinary);
    }

    #[test]
    fn expected_skips_stay_visible_in_debug_without_a_warning() {
        let mut h = Hud {
            target_fps: 60,
            ..Default::default()
        };
        let mut m = Metrics::default();
        m.snapshot.queue.pacing = Some(Pacing::LowLatency);
        h.observe(0, &m);
        for i in 1..=24 {
            m.decoded += 15;
            m.received += 15;
            let skips = if i <= 12 { 1 } else { 3 };
            m.presented += 15 - skips;
            m.snapshot.queue.skipped += skips;
            h.observe(i * 250, &m);
            if i <= 13 {
                assert_eq!(h.pressure(), None);
            }
            if i == 12 {
                assert!(h.compact_lines()[3].contains("pacing 4 "));
            }
        }
        assert_eq!(h.pressure(), Some("Pacing skips"));
        h.jitter_since = Some(0);
        assert_eq!(h.status().0, "Check stream: jitter");
        m.snapshot.queue.pacing = Some(Pacing::Balanced);
        h.observe(6250, &m);
        assert_eq!(h.pressure(), None);
    }

    #[test]
    fn recent_skips_expire_and_mode_changes_reset_the_window() {
        let mut h = Hud::default();
        let mut m = Metrics::default();
        h.target_fps = 60;
        m.snapshot.queue.pacing = Some(Pacing::LowLatency);
        h.observe(0, &m);
        for i in 1..=5 {
            m.received = i * 15;
            m.decoded = i * 15;
            m.presented = i * 15 - 1;
            m.snapshot.queue.skipped = 1;
            m.snapshot.queue.skip_timing.first = 1;
            h.observe(250 * i, &m);
            if i <= 4 {
                assert_eq!(h.pressure(), Some("Late first packet"));
            }
        }
        assert_eq!(h.pressure(), None);
        assert_eq!(h.recent.fps, Some([60.; 3]));
        m.snapshot.queue.pacing = Some(Pacing::Adaptive);
        m.snapshot.pipeline.queue_wait.mean = 60.;
        m.snapshot.pipeline.client_pipeline.mean = 70.;
        h.observe(1500, &m);
        assert_eq!(h.recent.fps, None);
        assert_eq!(h.pressure(), None);
        assert!(h.compact_lines()[0].starts_with("Smooth"));
    }

    /// Two samples a second apart in one mode, with `change` made to the second.
    fn after(fps: i32, mode: Option<Pacing>, change: impl Fn(&mut Metrics)) -> Hud {
        let mut h = Hud {
            target_fps: fps,
            ..Default::default()
        };
        let mut m = Metrics::default();
        m.snapshot.queue.pacing = mode;
        m.snapshot.pipeline.first_present = Some(std::time::Duration::ZERO);
        h.observe(0, &m);
        m.received = fps as u64;
        m.decoded = fps as u64;
        m.presented = fps as u64;
        change(&mut m);
        h.observe(1000, &m);
        h
    }

    fn wait(m: &mut Metrics, ms: f64) {
        m.snapshot.pipeline.queue_wait.mean = ms;
        m.snapshot.pipeline.client_pipeline.mean = ms + 4.;
    }

    #[test]
    fn only_modes_that_never_hold_pictures_warn_about_queue_wait() {
        const TITLE: &str = "Frames queued too long";
        for fps in [30, 60] {
            let frame = 1000. / f64::from(fps);
            for mode in [None, Some(Pacing::Extreme), Some(Pacing::LowLatency)] {
                let h = after(fps, mode, |m| wait(m, frame * 0.99));
                assert_eq!(h.pressure(), None, "{fps} {mode:?}");
                let h = after(fps, mode, |m| wait(m, frame));
                assert_eq!(h.pressure(), Some("Queue delay"), "{fps} {mode:?}");
                assert_eq!(h.verdict().title, TITLE);
            }
            // The highest smoothed waits in the replays, in frame periods.
            for (mode, frames) in [(Pacing::Balanced, 2.44), (Pacing::Adaptive, 6.76)] {
                let h = after(fps, Some(mode), |m| wait(m, frame * frames));
                assert_eq!(h.pressure(), None, "{fps} {mode:?}");
                assert_eq!(h.verdict().title, "Running smoothly");
            }
        }
    }

    #[test]
    fn long_waits_do_not_hide_other_problems_in_balanced_and_smooth() {
        type Change = fn(&mut Metrics);
        let problems: [(&str, Change); 7] = [
            ("Slow decode", |m| m.snapshot.pipeline.decode.mean = 40.),
            ("Slow draw", |m| m.snapshot.pipeline.render.mean = 40.),
            ("Queue full", |m| m.snapshot.queue.overflow = 1),
            ("Handoff skips", |m| {
                m.snapshot.queue.skipped = 1;
                m.snapshot.queue.handoff_skips = 1;
            }),
            ("Late first packet", |m| {
                m.snapshot.queue.skipped = 1;
                m.snapshot.queue.skip_timing.first = 1;
            }),
            ("Late assembly", |m| {
                m.snapshot.queue.skipped = 1;
                m.snapshot.queue.skip_timing.assembly = 1;
            }),
            ("Pacing skips", |_| ()),
        ];
        for fps in [30, 60] {
            for mode in [Pacing::Balanced, Pacing::Adaptive] {
                for (name, change) in problems {
                    let mut h = after(fps, Some(mode), |m| {
                        wait(m, 120.);
                        change(m);
                    });
                    if name == "Pacing skips" {
                        let mut m = h.sample;
                        for i in 1..=8 {
                            m.decoded += fps as u64 / 4;
                            m.presented += fps as u64 / 4 - 2;
                            m.snapshot.queue.skipped += 2;
                            h.observe(1000 + i * 250, &m);
                        }
                    }
                    assert_eq!(h.pressure(), Some(name), "{fps} {mode:?}");
                    assert!(!h.verdict().ok);
                }
            }
        }
    }

    #[test]
    fn queue_wait_warning_follows_the_active_mode_after_a_switch() {
        let mut m = Metrics::default();
        let mut h = Hud {
            target_fps: 60,
            ..Default::default()
        };
        wait(&mut m, 40.);
        for (i, (mode, expected)) in [
            (Pacing::Adaptive, None),
            (Pacing::LowLatency, Some("Queue delay")),
            (Pacing::Balanced, None),
            (Pacing::Extreme, Some("Queue delay")),
        ]
        .into_iter()
        .enumerate()
        {
            m.snapshot.queue.pacing = Some(mode);
            h.observe(i as u64 * 250, &m);
            assert_eq!(h.pressure(), expected, "{mode:?}");
        }
    }
}
