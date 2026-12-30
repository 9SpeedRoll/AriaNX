//! The live Performance tab shares the menu's opaque, cached surface.
//! Only a telemetry tick or an existing UI invalidation repaints it.
use super::*;
use graph::{GAPS_Y, LEFT, PIPE_Y, WELL};

pub(super) struct Reading {
    pub(super) rates: Option<[f32; 2]>,
    signal: Option<f32>,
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
        let d = m.snapshot.decode;
        let rates = (elapsed > 0 && m.snapshot.pipeline.first_present.is_some())
            .then_some([d.received_fps as f32, d.decoded_fps as f32]);
        let signal = m
            .device
            .map(|d| d.link)
            .filter(|link| !self.usb_route && matches!(link, Link::Wifi(_)))
            .map(Link::signal);
        if self.history.len() == POINTS {
            self.history.pop_front();
        }
        self.history.push_back(Reading { rates, signal });
    }

    pub(super) fn live_panel(&mut self, f: &mut Frame) {
        self.header(f);
        self.intervals(f);
        f.fill_rect([596, 281, 620, 1], RULE);
        self.pipeline_section(f);
        self.stream_section(f);
    }

    fn header(&mut self, f: &mut Frame) {
        let verdict = self.verdict();
        let accent = if verdict.ok { GREEN } else { PINK };
        let l = &mut self.labels;
        f.fill_rect([STATUS - 16, 57, 10, 10], accent);
        let status = [STATUS, 51, 1216 - STATUS, 24];
        l.draw_line(
            f,
            status,
            verdict.title,
            title_size(verdict.title),
            accent,
            false,
        );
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
        l.draw_line(f, [596, 108, 300, 23], "Frametimes (ms)", 18, WHITE, false);
        if s.is_none() {
            l.draw_line(f, [900, 109, 316, 21], "Collecting frames", 17, WHITE, true);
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
            l.draw_line(f, [x, 133, 150, 18], title, 16, MUTED, false);
            let ink = if alert { PINK } else { WHITE };
            l.draw_line(
                f,
                [x, 150, 154, 35],
                &value,
                if value.len() > 8 { 25 } else { 28 },
                ink,
                false,
            );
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
            if max > limit {
                let x = LEFT + fresh::WINDOW - self.fresh.gaps().len() + s.worst_index;
                let y = graph::gap_y(max, top).clamp(GAPS_Y + 3, GAPS_Y + 22);
                let right = x > 1100;
                let x = if right { x - 108 } else { x + 8 };
                // A second spike can run through the annotation. Keep its
                // data visible and rely on the Maximum field in that case.
                let start = LEFT + fresh::WINDOW - self.fresh.gaps().len();
                if !self.fresh.gaps().enumerate().any(|(i, g)| {
                    (x..x + 100).contains(&(start + i))
                        && g.is_some_and(|us| graph::gap_y(us, top) < y + 16)
                }) {
                    l.draw_line(f, [x, y, 100, 20], &time(max as f64), 16, WHITE, right);
                }
            }
            let span = format!("Span {:.2} s", s.span as f64 / 1e6);
            l.draw_line(f, [LEFT, 257, 150, 18], &span, 14, MUTED, false);
            l.draw_line(f, [1066, 257, 150, 18], "Latest", 14, MUTED, true);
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
                f.fill_rect([x, 294, 10, 10], color);
                left += 16;
            }
            l.draw_line(
                f,
                [left, 289, width - (left - x), 19],
                title,
                16,
                MUTED,
                false,
            );
            let ink = if slow && x == 789 { PINK } else { WHITE };
            l.draw_line(f, [x, 307, 180, 31], value, 25, ink, false);
        }
        let [age, tail] = self.fresh.lines();
        l.draw_line(
            f,
            [596, 340, 420, 20],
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
        l.draw_line(f, [1016, 340, 200, 20], &depth, 15, MUTED, true);

        // Same frames and the same x positions as the interval plot above.
        let ceiling = self.fresh.pipeline_ceiling();
        graph::pipeline(f, &self.fresh, ceiling, self.target_fps);
        let axis = if ceiling >= 1000 {
            format!("{}s", ceiling as f64 / 1000.)
        } else {
            ceiling.to_string()
        };
        l.draw(f, [574, PIPE_Y - 2, 36], &axis, 14, MUTED, true);
        l.draw(f, [580, PIPE_Y + 53, 30], "0", 14, MUTED, true);

        // The averages double as the legend for the plot above, which ends at
        // the present call. What follows Render is one recent sample, so say
        // that next to the averages.
        let gpu = delay.stages[9].is_some();
        let legend = match (delay.partial, delay.display.is_some()) {
            (false, true) => "Averages + GPU sample",
            (false, false) => "Average path",
            (true, true) => "Partial + GPU sample",
            (true, false) => "Available stages",
        };
        l.draw_line(f, [596, 434, 176, 21], legend, 14, MUTED, false);
        if gpu {
            // The plot still has Present, which the GPU stages replace below.
            f.fill_rect([776, 439, 8, 8], Self::STAGES[7].1);
            l.draw_line(f, [787, 434, 98, 21], "Present above", 13, MUTED, false);
        }
        l.draw_line(f, [886, 434, 330, 21], &tail, 15, MUTED, true);
        let total = delay.stages.iter().flatten().sum::<f64>();
        if total == 0. {
            f.fill_rect([596, 457, 620, 8], RULE);
        }
        let (mut edge, mut sum) = (596, 0.);
        let end = if gpu { 8..10 } else { 7..8 };
        for (column, i) in (0..7).chain(end).enumerate() {
            let ((name, color), cost) = (Self::STAGES[i], delay.stages[i]);
            if let Some(cost) = cost.filter(|&v| v > 0.) {
                sum += cost;
                let end = 596 + (620. * sum / total).round() as usize;
                f.fill_rect([edge, 457, end - edge, 8], color);
                edge = end;
            }
            let x = 596 + LEGEND[column];
            f.fill_rect([x, 477, 8, 8], if cost.is_some() { color } else { RULE });
            l.draw_line(f, [x + 11, 472, 80, 19], name, 14, MUTED, false);
            let value = cost.map_or_else(|| "–".into(), |v| format!("{v:.1}"));
            let ink = if column == 7 && slow { PINK } else { WHITE };
            l.draw_line(f, [x + 11, 491, 60, 21], &value, 17, ink, false);
        }
    }

    fn stream_section(&mut self, f: &mut Frame) {
        // Leave room for the developer sampler without displacing loss data.
        let offset = if self.cpu_line.is_some() { 12 } else { 0 };
        f.fill_rect([596, 521 - offset / 2, 620, 1], RULE);
        let m = &self.sample;
        let s = &m.snapshot;
        let ready = self.history.back().is_some_and(|r| r.rates.is_some());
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
        for (i, (title, number, color)) in [
            ("FPS shown", value(s.render.rendered_fps), WHITE),
            ("Bitrate (Mbps)", value(s.decode.video_mbps), WHITE),
            (loss.0, loss.1, ink),
            ("Stream ping", rtt_label(transport_rtt(m)), WHITE),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 596 + i * 159;
            l.draw_line(f, [x, 528 - offset / 2, 150, 18], title, 15, MUTED, false);
            l.draw_line(f, [x, 545 - offset / 2, 150, 24], &number, 21, color, false);
        }

        // Zero to just over the target, so a dip has a readable depth.
        let rates = [LEFT, 599 - offset, 434, 56];
        f.fill_rect(rates, WELL);
        for (level, text) in [
            (1., self.target_fps.to_string()),
            (0.5, String::new()),
            (0., "0".into()),
        ] {
            let y = graph::strip_y(rates, level) as usize;
            f.fill_rect([LEFT, y, 434, 1], RULE);
            l.draw(f, [580, y - 7, 30], &text, 14, MUTED, true);
        }
        for (rate, x, title, number, color) in [
            (0, 596, "Received", s.decode.received_fps, BLUE),
            (1, 776, "Decoded", s.decode.decoded_fps, GREEN),
        ] {
            f.fill_rect([x, 581 - offset, 8, 8], color);
            let text = format!("{title} {} FPS", value(number));
            l.draw_line(f, [x + 13, 575 - offset, 157, 21], &text, 15, WHITE, false);
            let fps = self.target_fps;
            let levels = self
                .history
                .iter()
                .map(|p| p.rates.map(|r| r[rate] / fps as f32));
            // Decoded normally sits on top of Received. Keep a blue rim.
            let radius = if rate == 0 { 2.7 } else { 1. };
            graph::strip(f, rates, radius, color, levels);
        }
        let link = m.device.map_or(Link::Unknown, |dev| dev.link);
        if !self.usb_route && matches!(link, Link::Wifi(_)) {
            l.draw_line(
                f,
                [1070, 575 - offset, 95, 21],
                "Wi-Fi signal",
                15,
                WHITE,
                false,
            );
            l.draw_line(
                f,
                [1166, 575 - offset, 50, 21],
                &link.label(),
                15,
                WHITE,
                true,
            );
            let bounds = [1070, 599 - offset, 146, 56];
            f.fill_rect(bounds, WELL);
            graph::strip(
                f,
                bounds,
                1.,
                Self::STAGES[2].1,
                self.history.iter().map(|p| p.signal),
            );
        } else {
            let kind = if self.usb_route {
                "Direct USB"
            } else if link == Link::Ethernet {
                "Ethernet"
            } else {
                "–"
            };
            l.draw_line(
                f,
                [1070, 575 - offset, 146, 21],
                "Connection",
                15,
                MUTED,
                false,
            );
            l.draw_line(f, [1070, 611 - offset, 146, 25], kind, 20, WHITE, false);
        }
        if self.loss.available() {
            l.draw_line(
                f,
                [596, 662 - offset, 620, 18],
                &self.loss.summary(),
                14,
                MUTED,
                false,
            );
        }
        if let Some(line) = &self.cpu_line {
            l.draw_line(f, [596, 666, 620, 17], line, 14, WHITE, false);
        }
    }
}
