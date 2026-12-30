//! The live Performance tab shares the menu's opaque, cached surface.
//! Only a telemetry tick or an existing UI invalidation repaints it.
use super::*;
use crate::hitches::{self, Mark};
use graph::{GAPS_Y, GPU_H, GPU_Y, HEIGHT, LEFT, PIPE_Y, WELL};

pub(super) struct Reading {
    pub(super) ready: bool,
    signal: Option<artemis_benchmark::WifiSignal>,
}

// Wide enough for every verdict title, clear of the longest stream label.
pub(super) const STATUS: usize = 942;
pub(super) fn title_size(title: &str) -> usize {
    if title.len() > 26 {
        16
    } else {
        18
    }
}

/// Legend below the stack of each frame.
const STACK: [(&str, usize, usize); 4] = [
    ("Queue + decode", 4, 716),
    ("Wait", 5, 862),
    ("Render + present", 6, 922),
    ("No split", usize::MAX, 1072),
];
/// Legend columns under the path bar. The names differ in length.
const LEGEND: [usize; 9] = [0, 58, 131, 206, 275, 349, 407, 477, 570];

fn time(us: f64) -> String {
    if us >= 999_995. {
        format!("{:.2} s", us / 1e6)
    } else {
        format!("{:.2} ms", us / 1000.)
    }
}

impl Hud {
    pub(super) fn record_reading(&mut self, elapsed: u64) {
        let m = &self.sample;
        let ready = elapsed > 0 && m.snapshot.pipeline.first_present.is_some();
        let signal = m.device.filter(|_| !self.usb_route).and_then(|d| d.wifi());
        if self.history.len() == POINTS {
            self.history.pop_front();
        }
        self.history.push_back(Reading { ready, signal });
    }

    pub(super) fn live_panel(&mut self, f: &mut Frame) {
        self.header(f);
        self.intervals(f);
        f.fill_rect([596, 273, 620, 1], RULE);
        self.pipeline_section(f);
        self.stream_section(f);
    }

    fn header(&mut self, f: &mut Frame) {
        let verdict = self.verdict();
        let accent = if verdict.ok { GREEN } else { PINK };
        let l = &mut self.labels;
        let size = title_size(verdict.title);
        let left = STATUS.max(1216 - l.width(f, verdict.title, size));
        f.fill_rect([left - 16, 57, 10, 10], accent);
        let status = [left, 51, 1216 - left, 24];
        l.draw_line(f, status, verdict.title, size, accent, false);
        // Preserve a separate full route line for the tunnel path and RTT.
        let route = if self.usb_route {
            Some("Aria Link | Direct USB")
        } else {
            self.route.as_deref()
        };
        let detail = if let Some(route) = route {
            l.draw_line(
                f,
                [596, 52, 360, 21],
                &self.stream_label,
                if self.stream_label.len() > 42 { 13 } else { 15 },
                WHITE,
                false,
            );
            route
        } else {
            l.draw_line(
                f,
                [596, 47, 360, 31],
                "Stream Performance",
                25,
                WHITE,
                false,
            );
            &self.stream_label
        };
        #[cfg(feature = "switch-display-sweep")]
        let buffer = self.triple_buffer.map(|triple| {
            if triple {
                "Triple buffer"
            } else {
                "Double buffer"
            }
        });
        #[cfg(not(feature = "switch-display-sweep"))]
        let buffer: Option<&str> = None;
        let width = if let Some(mode) = buffer {
            l.draw_line(f, [1096, 78, 120, 22], mode, 16, MUTED, true);
            492
        } else {
            620
        };
        l.draw_line(
            f,
            [596, 78, width, 22],
            detail,
            if detail.len() > 64 {
                12
            } else if detail.len() > 54 {
                14
            } else {
                16
            },
            MUTED,
            false,
        );
    }

    fn intervals(&mut self, f: &mut Frame) {
        let limit = fresh::hitch_limit(self.target_fps);
        let stats = self.fresh.gap_stats(self.target_fps);
        let s = stats.as_ref();
        let max = s.map(|s| s.max).unwrap_or(0);
        let latest = self.fresh.gaps().last().flatten();
        let l = &mut self.labels;
        l.draw_line(f, [596, 104, 300, 23], "Frametimes (ms)", 18, WHITE, false);
        if s.is_none() {
            l.draw_line(f, [900, 105, 316, 21], "Collecting frames", 17, WHITE, true);
        }
        let threshold = format!("{}", limit as f64 / 1000.);
        let over = format!("Over {threshold} ms");
        let dash = || "–".to_owned();
        for (i, (title, value, alert)) in [
            (
                "Latest",
                latest.map_or_else(dash, |v| time(v as f64)),
                latest > Some(limit),
            ),
            (
                "Maximum",
                s.map_or_else(dash, |s| time(s.max as f64)),
                max > limit,
            ),
            (
                "p99",
                s.map_or_else(dash, |s| time(s.p99)),
                s.is_some_and(|s| s.p99 > limit as f64),
            ),
            (
                over.as_str(),
                s.map_or_else(dash, |s| format!("{}/{}", s.hitches, s.count)),
                max > limit,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 596 + i * 159;
            l.draw_line(f, [x, 126, 150, 18], title, 16, MUTED, false);
            let ink = if alert { PINK } else { WHITE };
            l.draw_line(f, [x, 143, 154, 26], &value, 20, ink, false);
        }

        // Preserve the shape of normal frames even after a multi-second stall.
        let top = if max <= 50_000 && limit <= 30_000 {
            50_000
        } else {
            100_000.max(2 * limit)
        };
        graph::intervals(f, &self.fresh, limit, top);
        let tick = |us| graph::gap_y(us, top).saturating_sub(7).max(GAPS_Y - 2);
        l.draw(
            f,
            [576, tick(top), 34],
            &(top / 1000).to_string(),
            14,
            MUTED,
            true,
        );
        l.draw(f, [576, tick(limit), 34], &threshold, 14, MUTED, true);
        l.draw(f, [576, tick(0), 34], "0", 14, MUTED, true);
        if let Some(s) = s {
            let start = LEFT + fresh::WINDOW - self.fresh.gaps().len();
            let marks = &mut self.causes.marks;
            marks.clear();
            let late = self.fresh.gaps().zip(self.fresh.causes()).enumerate();
            marks.extend(late.filter_map(|(i, (gap, cause))| {
                let us = gap?;
                Some(Mark {
                    x: start + i,
                    tip: graph::gap_y(us, top) - 1,
                    us,
                    cause: cause?,
                })
            }));
            let row = [LEFT, LEFT + fresh::WINDOW, 171, 16];
            events::annotate(f, l, row, marks, |m| hitches::timed(m.cause, m.us));
            let span = format!("Span {:.2} s", s.span as f64 / 1e6);
            l.draw_line(f, [LEFT, 249, 150, 18], &span, 14, MUTED, false);
            l.draw_line(f, [1066, 249, 150, 18], "Latest", 14, MUTED, true);
        }
    }

    fn pipeline_section(&mut self, f: &mut Frame) {
        let delay = self.delay();
        let slow = self.display_slow();
        let total = delay
            .total
            .map_or_else(|| "–".into(), |ms| format!("{ms:.1} ms"));
        let wait = self
            .fresh
            .latest_wait()
            .map_or_else(|| "–".into(), |v| format!("{:.1} ms", v as f64 / 1000.));
        let age = self.fresh.latest_pipeline();
        let l = &mut self.labels;
        let queue = self.sample.snapshot.queue;
        for (x, width, title, value, swatch) in [
            (596, 190, "Pipeline age", age.as_str(), None),
            (789, 200, "Delay", total.as_str(), None),
            (
                988,
                228,
                "Wait, decode to selection",
                wait.as_str(),
                Some(Self::STAGES[5].1),
            ),
        ] {
            let mut left = x;
            if let Some(color) = swatch {
                f.fill_rect([x, 286, 10, 10], color);
                left += 16;
            }
            l.draw_line(
                f,
                [left, 281, width - (left - x), 19],
                title,
                16,
                MUTED,
                false,
            );
            let ink = if slow && x == 789 { PINK } else { WHITE };
            l.draw_line(f, [x, 299, 180, 26], value, 20, ink, false);
        }
        let [age, tail] = self.fresh.lines();
        l.draw_line(
            f,
            [596, 325, 420, 20],
            &age,
            if age.len() > 48 { 13 } else { 15 },
            MUTED,
            false,
        );
        let depth = if self.flow.stage != Stage::Live && self.sample.last_presented.is_none() {
            "Waiting for video".to_owned()
        } else if self.flow.stage == Stage::Live {
            format!(
                "Ready frames {} / {}",
                queue.depth, self.sample.snapshot.queue_target
            )
        } else {
            format!(
                "{:.1} s ago / {} IDR",
                self.flow.age.as_secs_f64(),
                self.flow.requests
            )
        };
        l.draw_line(f, [1016, 325, 200, 20], &depth, 15, MUTED, true);

        // The plot has its own legend directly below it. The stack is per
        // frame and ends at the present return.
        l.draw_line(f, [596, 415, 118, 18], "Each frame (ms)", 14, WHITE, false);
        let shown = if self.fresh.has_unsplit() { 4 } else { 3 };
        for (name, stage, x) in &STACK[..shown] {
            let color = Self::STAGES.get(*stage).map_or(graph::STEADY, |s| s.1);
            f.fill_rect([*x, 420, 8, 8], color);
            l.draw_line(f, [x + 11, 415, 130, 18], name, 14, MUTED, false);
        }
        // Same frames and the same x positions as the interval plot above.
        let ceiling = self.fresh.pipeline_ceiling();
        graph::pipeline(f, &self.fresh, ceiling);
        let axis = if ceiling >= 1000 {
            format!("{}s", ceiling as f64 / 1000.)
        } else {
            ceiling.to_string()
        };
        l.draw(f, [574, PIPE_Y - 2, 36], &axis, 14, MUTED, true);
        l.draw(f, [580, PIPE_Y + HEIGHT - 9, 30], "0", 14, MUTED, true);

        // Again the same frames. The renderer samples at most 10 a second, so
        // only about one in six has a reading at 60 FPS.
        f.fill_rect([596, 444, 8, 8], Self::STAGES[8].1);
        let title = "GPU wait (ms), up to 10 samples a second";
        l.draw_line(f, [607, 439, 330, 18], title, 14, WHITE, false);
        let range = self.fresh.gpu_summary();
        l.draw_line(f, [940, 439, 276, 18], &range, 14, MUTED, true);
        let ceiling = self.fresh.gpu_ceiling();
        let refresh = self.gpu_period_us;
        graph::gpu_waits(f, &self.fresh, ceiling * 1000, refresh);
        let axis = if ceiling >= 1000 {
            format!("{}s", ceiling as f64 / 1000.)
        } else {
            ceiling.to_string()
        };
        l.draw(f, [574, GPU_Y - 4, 36], &axis, 14, MUTED, true);
        if ceiling <= 50 && refresh > 0 {
            // One display refresh, next to its dashed line.
            let y = graph::gpu_y(refresh, ceiling * 1000) - 7;
            let label = format!("{:.1}", refresh as f64 / 1000.);
            l.draw(f, [574, y, 36], &label, 13, MUTED, true);
        }
        l.draw(f, [580, GPU_Y + GPU_H - 9, 30], "0", 14, MUTED, true);

        // The bar below names its own parts. What follows Render is one
        // recent GPU sample, so say that next to the averages. It replaces
        // Present, because the two overlap.
        let gpu = delay.stages[9].is_some();
        let legend = match (delay.partial, delay.display.is_some()) {
            (false, true) => "Averages, then recent GPU sample",
            (false, false) => "Averages",
            (true, true) => "Partial averages, then GPU sample",
            (true, false) => "Partial averages",
        };
        l.draw_line(f, [596, 511, 280, 19], legend, 14, WHITE, false);
        l.draw_line(f, [886, 511, 330, 20], &tail, 15, MUTED, true);
        let total = delay.stages.iter().flatten().sum::<f64>();
        if total == 0. {
            f.fill_rect([596, 535, 620, 8], RULE);
        }
        let (mut edge, mut sum) = (596, 0.);
        let end = if gpu { 8..10 } else { 7..8 };
        for (column, i) in (0..7).chain(end).enumerate() {
            let ((name, color), cost) = (Self::STAGES[i], delay.stages[i]);
            if let Some(cost) = cost.filter(|&v| v > 0.) {
                sum += cost;
                let end = 596 + (620. * sum / total).round() as usize;
                f.fill_rect([edge, 535, end - edge, 8], color);
                edge = end;
            }
            let x = 596 + LEGEND[column];
            f.fill_rect([x, 554, 8, 8], if cost.is_some() { color } else { RULE });
            l.draw_line(f, [x + 11, 549, 80, 18], name, 14, MUTED, false);
            let value = cost.map_or_else(|| "–".into(), |v| format!("{v:.1}"));
            let ink = if column == 7 && slow { PINK } else { WHITE };
            l.draw_line(f, [x + 11, 565, 60, 21], &value, 17, ink, false);
        }
    }

    fn stream_section(&mut self, f: &mut Frame) {
        f.fill_rect([596, 591, 620, 1], RULE);
        let m = &self.sample;
        let s = &m.snapshot;
        let ready = self.history.back().is_some_and(|r| r.ready);
        let value = |v: f64| {
            if ready {
                format!("{v:.1}")
            } else {
                "–".into()
            }
        };
        // Lost for good, as in the simple view. The line at the bottom keeps
        // the rate before repair.
        let video = self.loss.video();
        let loss = if self.loss.available() {
            let lost = video.map_or_else(
                || "–".into(),
                |[missing, _, sent]| loss::percent((missing, sent)),
            );
            ("Lost video 5s", lost)
        } else {
            let loss = self
                .flow
                .loss
                .map_or_else(|| "–".into(), |v| format!("{v:.2}%"));
            ("Frame loss", loss)
        };
        let missing = video.is_some_and(|[missing, _, _]| missing > 0);
        let ink = if missing { PINK } else { WHITE };
        let l = &mut self.labels;
        // Numbers only. The frametime plot already shows every rate dip.
        let fps = |v| format!("{} FPS", value(v));
        let mbps = format!("{} Mbps", value(s.decode.video_mbps));
        for (x, y, title, number, color) in [
            (596, 600, "Shown", fps(s.render.rendered_fps), WHITE),
            (748, 600, "Bitrate", mbps, WHITE),
            (904, 600, loss.0, loss.1, ink),
            (1070, 600, "Ping", rtt_label(transport_rtt(m)), WHITE),
            (596, 623, "Received", fps(s.decode.received_fps), WHITE),
            (748, 623, "Decoded", fps(s.decode.decoded_fps), WHITE),
        ] {
            l.draw_line(f, [x, y, 146, 20], title, 15, MUTED, false);
            let left = x + l.width(f, title, 15) + 5;
            l.draw_line(f, [left, y, 110, 20], &number, 15, color, false);
        }
        let link = m.device.map_or(Link::Unknown, |dev| dev.link);
        if !self.usb_route && matches!(link, Link::Wifi(_)) {
            let signal = m.device.and_then(|d| d.wifi_rssi_dbm);
            let value = signal.map_or_else(|| link.label(), |dbm| format!("{dbm} dBm"));
            l.draw_line(f, [1070, 623, 65, 20], "Wi-Fi", 15, MUTED, false);
            l.draw_line(f, [1135, 623, 81, 20], &value, 15, WHITE, true);
            let bounds = [1070, 648, 146, 30];
            f.fill_rect(bounds, WELL);
            graph::strip(
                f,
                bounds,
                1.,
                Self::STAGES[2].1,
                // Keep one scale across the strip. Missing RSSI leaves a gap.
                self.history.iter().map(|p| {
                    let wifi = p.signal?;
                    if signal.is_some() {
                        Some(((f32::from(wifi.rssi_dbm?) + 90.) / 60.).clamp(0., 1.))
                    } else {
                        Some(Link::Wifi(wifi.bars).signal())
                    }
                }),
            );
        } else {
            let kind = if self.usb_route {
                "Direct USB"
            } else if link == Link::Ethernet {
                "Ethernet"
            } else {
                "–"
            };
            l.draw_line(f, [1070, 623, 146, 20], "Connection", 15, MUTED, false);
            l.draw_line(f, [1070, 647, 146, 25], kind, 20, WHITE, false);
        }
        if self.loss.available() {
            l.draw_line(
                f,
                [596, 645, 470, 18],
                &self.loss.summary(),
                14,
                MUTED,
                false,
            );
        }
        if let Some(line) = &self.cpu_line {
            l.draw_line(f, [596, 663, 470, 18], line, 14, WHITE, false);
        }
    }
}
