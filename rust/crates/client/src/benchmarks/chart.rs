//! Draw a results page as one scrolling sheet. The in-stream panel and the
//! library share it, so both describe a measurement in the same words.
//! Heights depend only on the page and the width, never on font metrics.
use crate::hitches::{self, Mark};
use artemis_benchmark::{Analysis, Cause, Distribution, BINS, SLICES};
use artemis_display::{Frame, Labels};
use artemis_overlay::{ResultFacts, ResultKind, ResultPage};

type Color = [u8; 4];

#[derive(Clone, Copy)]
pub(crate) struct Ink {
    pub surface: Color,
    well: Color,
    pub text: Color,
    pub muted: Color,
    pub rule: Color,
    /// Decode, wait and hand-off. Checked for color-blind separation and
    /// contrast on every surface below. The last one also marks the total.
    stages: [Color; 3],
    alert: Color,
    /// Hitches, in the colors of the live graphs or darker ones to match.
    cause: fn(Cause) -> Color,
    /// Text inside the last stage's color.
    on_series: Color,
}

impl Ink {
    #[cfg(any(test, feature = "stream-hud"))]
    pub const PANEL: Self = Self {
        surface: [30, 29, 43, 255],
        well: [20, 19, 32, 255],
        text: [250, 249, 255, 255],
        muted: [189, 186, 205, 255],
        rule: [69, 67, 86, 255],
        ..Self::DARK
    };
    const DARK: Self = Self {
        surface: [0; 4],
        well: [22, 22, 26, 255],
        text: [0; 4],
        muted: [0; 4],
        rule: [0; 4],
        stages: [[25, 158, 112, 255], [217, 89, 38, 255], [57, 135, 229, 255]],
        alert: [235, 98, 99, 255],
        cause: hitches::color,
        on_series: [12, 12, 20, 255],
    };
    #[cfg(any(test, target_os = "horizon"))]
    const LIGHT: Self = Self {
        well: [255, 255, 255, 255],
        stages: [[15, 138, 95, 255], [196, 80, 31, 255], [42, 120, 214, 255]],
        alert: [200, 40, 48, 255],
        cause: hitches::dark_color,
        on_series: [255; 4],
        ..Self::DARK
    };
    #[cfg(any(test, target_os = "horizon"))]
    pub fn new(theme: artemis_display::Theme) -> Self {
        use artemis_display::Theme;
        let [surface, text, muted, rule] = artemis_display::theme_colors(theme);
        Self {
            surface,
            text,
            muted,
            rule,
            ..if matches!(theme, Theme::AriaDark | Theme::SwitchDark) {
                Self::DARK
            } else {
                Self::LIGHT
            }
        }
    }
}

/// Where the sheet appears, in 1280 x 720 coordinates.
#[derive(Clone, Copy)]
pub(crate) struct Area {
    pub x: usize,
    pub width: usize,
    pub top: usize,
    pub bottom: usize,
    /// Start with when and what was recorded, if no fixed header shows it.
    pub intro: bool,
}

impl Area {
    /// Beside the tabs of a page outside the stream.
    #[cfg(any(test, target_os = "horizon"))]
    pub const PAGE: Self = Self {
        x: 440,
        width: 770,
        top: 104,
        bottom: 636,
        intro: true,
    };
    /// Beside the in-stream menu.
    #[cfg(any(test, feature = "stream-hud"))]
    pub const PANEL: Self = Self {
        x: 596,
        width: 620,
        top: 148,
        bottom: 648,
        intro: false,
    };

    pub fn max_scroll(self, page: &ResultPage) -> usize {
        let mut sheet = Sheet::new(None, Ink::DARK, self, 0);
        sheet.page(page);
        (sheet.y as usize).saturating_sub(self.bottom - self.top)
    }

    pub fn draw(
        self,
        frame: &mut Frame,
        labels: &mut Labels,
        ink: Ink,
        page: &ResultPage,
        scroll: usize,
    ) {
        let max = self.max_scroll(page);
        let scroll = scroll.min(max);
        frame.set_clip(Some([self.top, self.bottom]));
        let mut sheet = Sheet::new(Some((frame, labels)), ink, self, scroll);
        sheet.page(page);
        frame.set_clip(None);
        // Pages outside the stream already draw their own.
        if max > 0 && !self.intro {
            let view = self.bottom - self.top;
            let bar = (view * view / (view + max)).max(32);
            let x = self.x + self.width + 10;
            frame.fill_rect([x, self.top, 4, view], ink.rule);
            let y = self.top + (view - bar) * scroll / max;
            frame.fill_rect([x, y, 4, bar], ink.muted);
        }
    }
}

struct Sheet<'a> {
    out: Option<(&'a mut Frame, &'a mut Labels)>,
    ink: Ink,
    area: Area,
    shift: i32,
    /// Next free line, from the top of the sheet.
    y: i32,
    w: i32,
}

/// Round up to a scale with a readable middle value.
fn ceiling(value: f64) -> f64 {
    [
        2., 4., 6., 10., 20., 30., 40., 60., 80., 100., 150., 200., 300., 500., 1000., 2000., 5000.,
    ]
    .into_iter()
    .find(|top| value <= *top)
    .unwrap_or(10_000.)
}

fn plain(value: f64) -> String {
    if value.fract() == 0. {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

fn time(ms: f64) -> String {
    if ms >= 1000. {
        format!("{:.1} s", ms / 1000.)
    } else {
        format!("{ms:.1} ms")
    }
}

fn mix(a: Color, b: Color, share: f32) -> Color {
    std::array::from_fn(|i| (a[i] as f32 * share + b[i] as f32 * (1. - share)).round() as u8)
}

/// The desktop client shares the in-stream panel.
const DEVICE: &str = if cfg!(any(test, target_os = "horizon")) {
    "This Switch"
} else {
    "This device"
};
const TITLE: &str = if cfg!(any(test, target_os = "horizon")) {
    "Time on this Switch"
} else {
    "Time on this device"
};
const GUTTER: i32 = 62;
const STAGES: [&str; 3] = ["Decode", "Wait", "Hand to display"];

impl<'a> Sheet<'a> {
    fn new(
        out: Option<(&'a mut Frame, &'a mut Labels)>,
        ink: Ink,
        area: Area,
        scroll: usize,
    ) -> Self {
        Self {
            out,
            ink,
            shift: area.top as i32 - scroll as i32,
            area,
            y: 10,
            w: area.width as i32,
        }
    }

    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Color) {
        let Some((frame, _)) = &mut self.out else {
            return;
        };
        let left = x.clamp(0, self.w);
        let right = (x + w).clamp(0, self.w);
        let top = (y + self.shift).max(self.area.top as i32);
        let end = (y + h + self.shift).min(self.area.bottom as i32);
        if left < right && top < end {
            frame.fill_rect(
                [
                    self.area.x + left as usize,
                    top as usize,
                    (right - left) as usize,
                    (end - top) as usize,
                ],
                color,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, x: i32, y: i32, w: i32, size: i32, color: Color, right: bool, text: &str) {
        let Some((frame, labels)) = &mut self.out else {
            return;
        };
        let height = size + size / 3;
        let top = y + self.shift;
        if top + height <= self.area.top as i32 || top >= self.area.bottom as i32 {
            return;
        }
        let x = x.max(0);
        let w = w.min(self.w - x);
        if w > 0 {
            labels.draw_line(
                frame,
                [
                    self.area.x + x as usize,
                    top as usize,
                    w as usize,
                    height as usize,
                ],
                text,
                size as usize,
                color,
                right,
            );
        }
    }

    /// Break by character count, so the height never needs a loaded font.
    fn paragraph(&mut self, text: &str, color: Color) {
        const SIZE: i32 = 17;
        let limit = (self.w * 100 / (SIZE * 54)) as usize;
        let mut line = String::new();
        for word in text.split_whitespace() {
            if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > limit {
                self.text(0, self.y, self.w, SIZE, color, false, &line);
                self.y += 24;
                line.clear();
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        self.text(0, self.y, self.w, SIZE, color, false, &line);
        self.y += 24;
    }

    fn heading(&mut self, text: &str) {
        self.y += 18;
        self.rect(0, self.y, self.w, 1, self.ink.rule);
        self.y += 14;
        self.text(0, self.y, self.w, 21, self.ink.text, false, text);
        self.y += 32;
    }

    fn page(&mut self, page: &ResultPage) {
        if self.area.intro {
            self.text(0, self.y, self.w, 18, self.ink.text, false, &page.heading);
            self.y += 27;
            self.text(0, self.y, self.w, 17, self.ink.muted, false, &page.context);
            self.y += 40;
        }
        if page.kind == ResultKind::Comparison {
            self.comparison(page);
        } else {
            self.single(page);
        }
        self.y += 16;
    }

    /// The path of a picture, with only the recorded part filled in.
    fn scope(&mut self, value: Option<&str>) {
        let names = ["Controller", "PC", "Network", DEVICE, "Screen"];
        let share = [18, 15, 18, 31, 18];
        let mut before = 0;
        for (i, (name, part)) in names.into_iter().zip(share).enumerate() {
            let x = self.w * before / 100;
            before += part;
            let w = self.w * before / 100 - x - if i < 4 { 3 } else { 0 };
            let measured = i == 3;
            let (fill, ink) = if measured {
                (self.ink.stages[2], self.ink.on_series)
            } else {
                (self.ink.rule, self.ink.text)
            };
            self.rect(x, self.y, w, 30, fill);
            if !measured {
                self.rect(x + 1, self.y + 1, w - 2, 28, self.ink.surface);
            }
            self.text(x + 9, self.y + 6, w - 12, 16, ink, false, name);
            let label = if measured {
                value.unwrap_or("measured")
            } else {
                "not timed"
            };
            let ink = if measured {
                self.ink.text
            } else {
                self.ink.muted
            };
            self.text(x + 9, self.y + 35, w - 12, 15, ink, false, label);
        }
        self.y += 64;
    }

    fn single(&mut self, page: &ResultPage) {
        let ink = self.ink;
        let a = page.analysis.as_ref().filter(|a| a.frames > 0);
        let f = &page.facts;
        self.text(0, self.y, self.w, 21, ink.text, false, TITLE);
        self.y += 30;
        let median = a.map_or(f.pipeline_ms, |a| Some(a.latency.median));
        let hero = median.map_or_else(|| "–".into(), time);
        self.text(0, self.y, 210, 42, ink.text, false, &hero);
        let (first, second) = match a {
            Some(a) => (
                format!("Median of {} pictures", a.frames),
                format!(
                    "99th percentile {}. Worst {}.",
                    time(a.latency.p99),
                    time(a.latency.max)
                ),
            ),
            None => (
                "Average of readings every 250 ms".into(),
                "No timed pictures in this file".into(),
            ),
        };
        self.text(216, self.y + 4, self.w - 216, 17, ink.text, false, &first);
        self.text(
            216,
            self.y + 28,
            self.w - 216,
            17,
            ink.muted,
            false,
            &second,
        );
        self.y += 64;
        if let Some(note) = page.analysis.as_ref().and_then(|a| coverage(f, a)) {
            self.paragraph(&note, ink.text);
            self.y += 8;
        }
        self.scope(Some(&hero));
        self.paragraph(
            "This is not total input lag. It starts when a picture's data is ready to decode and ends when the finished picture is handed to the display.",
            ink.text,
        );
        self.paragraph(
            "Your controller, the PC, the network and the screen all add delay on top.",
            ink.text,
        );
        let mut also = Vec::new();
        if let Some(ms) = f.host_ms {
            also.push(format!("the PC reported {ms:.1} ms per picture"));
        }
        if let Some(ms) = f.assembly_ms {
            also.push(format!("its packets arrived over {ms:.1} ms"));
        }
        if !also.is_empty() {
            self.paragraph(
                &format!(
                    "Recorded separately and not included: on average {}.",
                    also.join(" and ")
                ),
                ink.muted,
            );
        }

        if let Some(a) = a {
            self.heading("Over the run");
            self.span(f, a);
            self.latency_plot(a);
            self.heading("How often each time came up");
            self.histogram(a);
            self.heading("Where the time goes");
            self.stages(a);
        }
        if let Some(a) = &page.analysis {
            self.heading("Smoothness: time between new pictures");
            self.span(f, a);
            self.gap_plot(a, 110, None);
            self.paragraph(&hitch_note(a), ink.text);
            for cause in Cause::ALL {
                if a.causes[cause as usize] > 0 {
                    self.paragraph(explain(cause), ink.muted);
                }
            }
            self.paragraph(
                "Pictures that arrive late count here too, but not in the time above.",
                ink.muted,
            );
        } else {
            self.paragraph(
                f.missing.unwrap_or(
                    "Charts need picture-by-picture timing, which this file does not have.",
                ),
                ink.text,
            );
        }

        self.heading("Pictures per second");
        self.rates(page);
        self.heading("Sampled readings");
        self.table(
            ["Stage (ms)", "Avg", "Median", "p95", "p99", "Max"],
            page.columns.iter().map(|row| row.each_ref().map(|s| &**s)),
        );
        self.paragraph(
            "Taken about every 250 ms, so short spikes and freezes can be missing here.",
            ink.muted,
        );
        self.heading("Run details");
        self.notes(page);
        self.spacing(page);
        if let Some(route) = &f.route {
            self.paragraph(&format!("Route: {route}"), ink.text);
        }
        if f.menu_frames > 0 {
            self.paragraph(
                &format!(
                    "The stream menu was open for {} pictures, which can add work.",
                    f.menu_frames
                ),
                ink.muted,
            );
        }
    }

    /// Repeat a chart's reach beside it when it is not the whole run.
    fn span(&mut self, f: &ResultFacts, a: &Analysis) {
        if let (Some(_), Some(all)) = (coverage(f, a), f.elapsed) {
            let note = format!("Covers {:.1} of {all:.1} seconds.", a.seconds);
            self.paragraph(&note, self.ink.muted);
        }
    }

    fn spacing(&mut self, page: &ResultPage) {
        if let Some(state) = page.facts.spacing {
            self.paragraph(&format!("Frame interval smoothing: {state}"), self.ink.text);
        }
    }

    fn notes(&mut self, page: &ResultPage) {
        for note in page.notes.iter().filter(|n| !n.is_empty()) {
            // Wide gaps separate values on a page without line breaks.
            self.paragraph(&note.replace("   ", " · "), self.ink.text);
        }
    }

    /// Well, three grid lines and their labels. Returns the plot's left edge,
    /// width and top.
    fn axes(&mut self, height: i32, top: f64, unit: &str) -> (i32, i32, i32) {
        let ink = self.ink;
        let (x, w, y) = (GUTTER, self.w - GUTTER, self.y);
        self.rect(x, y, w, height, ink.well);
        for (part, value) in [(0, top), (1, top / 2.), (2, 0.)] {
            let at = y + height * part / 2;
            if part == 1 {
                self.rect(x, at, w, 1, ink.rule);
            }
            let label = if part == 0 {
                format!("{} {unit}", plain(value))
            } else {
                plain(value)
            };
            let label_y = (at - 9).clamp(y - 2, y + height - 16);
            self.text(0, label_y, x - 6, 14, ink.muted, true, &label);
        }
        self.y += height;
        (x, w, y)
    }

    fn seconds(&mut self, a: &Analysis) {
        let half = |v: f64| {
            if a.seconds < 10. {
                format!("{v:.1} s")
            } else {
                format!("{v:.0} s")
            }
        };
        let (x, w, y) = (GUTTER, self.w - GUTTER, self.y + 5);
        self.text(x, y, 60, 14, self.ink.muted, false, "0 s");
        self.text(
            x + w / 2 - 40,
            y,
            60,
            14,
            self.ink.muted,
            true,
            &half(a.seconds / 2.),
        );
        self.text(
            x + w - 80,
            y,
            80,
            14,
            self.ink.muted,
            true,
            &half(a.seconds),
        );
        self.y += 28;
    }

    fn latency_plot(&mut self, a: &Analysis) {
        const H: i32 = 130;
        let top = ceiling((a.latency.p99 * 1.3).max(a.latency.median * 1.5));
        let (x, w, y) = self.axes(H, top, "ms");
        let series = self.ink.stages[2];
        let band = mix(series, self.ink.well, 0.42);
        let level = |ms: f64| y + H - (ms.min(top) / top * H as f64).round() as i32;
        for (i, s) in a.slices.iter().enumerate().filter(|(_, s)| s.worst_ms > 0.) {
            let left = x + w * i as i32 / SLICES as i32;
            let width = x + w * (i as i32 + 1) / SLICES as i32 - left;
            let (high, mid) = (level(s.worst_ms), level(s.median_ms));
            self.rect(left, high, width - 1, mid - high, band);
            self.rect(left, (mid - 1).min(y + H - 3), width, 3, series);
            if s.worst_ms > top {
                self.rect(left, y, width - 1, 4, self.ink.alert);
            }
        }
        self.seconds(a);
        let lx = GUTTER;
        self.rect(lx, self.y + 9, 16, 3, series);
        self.text(lx + 22, self.y, 90, 16, self.ink.text, false, "Typical");
        self.rect(lx + 112, self.y + 4, 16, 12, band);
        self.text(
            lx + 134,
            self.y,
            130,
            16,
            self.ink.text,
            false,
            "Up to the worst",
        );
        if a.latency.max > top {
            self.rect(lx + 282, self.y + 8, 16, 4, self.ink.alert);
            let note = format!("Off the scale, up to {}", time(a.latency.max));
            self.text(lx + 304, self.y, 270, 16, self.ink.text, false, &note);
        }
        self.y += 26;
    }

    fn histogram(&mut self, a: &Analysis) {
        const H: i32 = 96;
        let peak = a.bins.iter().copied().max().unwrap_or(0).max(1) as f64;
        let total = a.frames.max(1) as f64;
        let share = peak / total * 100.;
        // One line, because close markers would make separate captions collide.
        let note = format!(
            "Lines: median {}, 99th percentile (p99) {}",
            time(a.latency.median),
            time(a.latency.p99)
        );
        self.text(
            GUTTER,
            self.y,
            self.w - GUTTER,
            15,
            self.ink.text,
            false,
            &note,
        );
        self.y += 28;
        let (x, w, y) = self.axes(H, (share.max(2.) / 2.).ceil() * 2., "%");
        let top = (share.max(2.) / 2.).ceil() * 2.;
        for (i, &count) in a.bins.iter().enumerate().filter(|(_, n)| **n > 0) {
            let left = x + w * i as i32 / BINS as i32;
            let width = x + w * (i as i32 + 1) / BINS as i32 - left;
            let h = (count as f64 / total * 100. / top * H as f64).round() as i32;
            self.rect(
                left + 1,
                y + H - h.max(2),
                width - 2,
                h.max(2),
                self.ink.stages[2],
            );
        }
        let range = a.bin_ms * BINS as f64;
        let at = |ms: f64| x + (ms.min(range) / range * w as f64) as i32;
        for ms in [a.latency.median, a.latency.p99] {
            self.rect(at(ms), y - 4, 2, H + 4, self.ink.text);
        }
        let y = self.y + 5;
        for (part, right) in [(0, false), (1, true), (2, true)] {
            let label = format!("{} ms", plain(range * f64::from(part) / 2.));
            let end = x + w * part / 2;
            let left = if right { end - 90 } else { end };
            self.text(left, y, 90, 14, self.ink.muted, right, &label);
        }
        self.y += 28;
        if a.beyond > 0 {
            let note = format!(
                "{} slower pictures are past the right edge, up to {}.",
                a.beyond,
                time(a.latency.max)
            );
            self.paragraph(&note, self.ink.text);
        }
    }

    fn stages(&mut self, a: &Analysis) {
        let total: f64 = a.stages.iter().map(|d| d.mean).sum();
        let mut before = 0.;
        for (d, color) in a.stages.iter().zip(self.ink.stages) {
            let x = (before / total.max(1e-9) * self.w as f64) as i32;
            before += d.mean;
            let end = (before / total.max(1e-9) * self.w as f64) as i32;
            self.rect(x, self.y, (end - x - 2).max(1), 26, color);
        }
        self.y += 38;
        let text =
            |d: &Distribution| [d.mean, d.median, d.p95, d.p99, d.max].map(|v| format!("{v:.1}"));
        let rows: Vec<_> = STAGES
            .into_iter()
            .chain(["Together"])
            .zip(a.stages.iter().chain([&a.latency]))
            .map(|(name, d)| (name, text(d)))
            .collect();
        let start = self.y + 28;
        for (i, color) in self.ink.stages.into_iter().enumerate() {
            self.rect(0, start + 30 * i as i32 + 4, 12, 12, color);
        }
        self.table(
            ["ms", "Avg", "Median", "p95", "p99", "Max"],
            rows.iter().map(|(name, v)| {
                let [a, b, c, d, e] = v.each_ref().map(|s| &**s);
                [*name, a, b, c, d, e]
            }),
        );
        self.paragraph(
            "Wait covers the pacing queue and the turn for a free screen slot. More of it steadies motion but adds delay.",
            self.ink.muted,
        );
    }

    fn table<'b>(&mut self, header: [&str; 6], rows: impl Iterator<Item = [&'b str; 6]>) {
        let ink = self.ink;
        let first = self.w * 30 / 100;
        let step = (self.w - first) / 5;
        let row = |sheet: &mut Self, cells: [&str; 6], color, indent| {
            for (i, cell) in cells.into_iter().enumerate() {
                let (x, w) = match i {
                    0 => (indent, first - indent),
                    _ => (first + step * (i as i32 - 1), step - 4),
                };
                sheet.text(x, sheet.y, w, 17, color, i != 0, cell);
            }
        };
        row(self, header, ink.muted, 20);
        self.y += 28;
        for cells in rows {
            row(self, cells, ink.text, 20);
            self.y += 30;
        }
    }

    /// `scale` fixes the vertical scale to compare several runs.
    fn gap_plot(&mut self, a: &Analysis, height: i32, scale: Option<f64>) {
        const LANE: i32 = 26;
        let limit = a.hitches.limit_ms;
        let top = scale.unwrap_or_else(|| gap_scale(a));
        if a.hitches.count > 0 {
            self.y += LANE;
        }
        let (x, w, y) = self.axes(height, top, "ms");
        let level = |ms: f64| y + height - (ms.min(top) / top * height as f64).round() as i32;
        let steady = mix(self.ink.muted, self.ink.well, 0.6);
        for (i, s) in a.slices.iter().enumerate().filter(|(_, s)| s.gap_ms > 0.) {
            let left = x + w * i as i32 / SLICES as i32;
            let width = x + w * (i as i32 + 1) / SLICES as i32 - left;
            let high = level(s.gap_ms);
            let color = s.cause.map_or(steady, self.ink.cause);
            self.rect(left, high, width - 1, y + height - high, color);
            if s.gap_ms > top {
                self.rect(left, y + 6, width - 1, 3, self.ink.well);
            }
        }
        let target = level(a.target_ms);
        for dash in (0..w).step_by(10) {
            self.rect(x + dash, target, 5, 1, self.ink.text);
        }
        self.annotate(a, [x, w, y - LANE], level);
        self.seconds(a);
        if scale.is_none() {
            self.legend(|cause| a.causes[cause as usize]);
            let hitch = format!("Hitches are over {} ms", plain(limit));
            self.text(GUTTER, self.y, 198, 16, self.ink.text, false, &hitch);
            self.rect(GUTTER + 206, self.y + 9, 5, 1, self.ink.text);
            self.rect(GUTTER + 216, self.y + 9, 5, 1, self.ink.text);
            let target = format!("Target {:.1} ms", a.target_ms);
            self.text(GUTTER + 228, self.y, 150, 16, self.ink.text, false, &target);
            if a.gaps.max > top {
                let broken = "Cut bars go higher";
                self.text(GUTTER + 390, self.y, 180, 16, self.ink.muted, false, broken);
            }
            self.y += 28;
        }
    }

    /// Name the longest hitches above the plot, at the middle of each one.
    fn annotate(&mut self, a: &Analysis, [x, w, lane]: [i32; 3], level: impl Fn(f64) -> i32) {
        const SIZE: i32 = 15;
        let Some((frame, labels)) = &mut self.out else {
            return;
        };
        let span = (a.seconds * 1000.).max(1.);
        let mut marks: Vec<_> = a
            .longest
            .iter()
            .map(|h| {
                let middle = (h.start_ms + h.gap_ms / 2.) / span;
                Mark {
                    x: (x + (middle * f64::from(w)) as i32).clamp(x, x + w - 1) as usize,
                    // From the lane, so scrolling cannot make it negative.
                    tip: (level(h.gap_ms) - lane - 1) as usize,
                    us: (h.gap_ms * 1000.) as u64,
                    cause: h.cause,
                }
            })
            .collect();
        let placed = hitches::arrange(
            &mut marks,
            [x as usize, (x + w) as usize],
            |m| hitches::timed(m.cause, m.us),
            |text| labels.width(frame, text, SIZE as usize),
        );
        for label in placed {
            let ink = (self.ink.cause)(label.mark.cause);
            let [x, w] = [label.x, label.width].map(|v| v as i32);
            self.text(x, lane, w + 2, SIZE, ink, false, &label.text);
            // The legend below already explains every color.
            if !label.points {
                continue;
            }
            for part in hitches::pointer(&label.mark, SIZE as usize + 4) {
                let [x, y, w, h] = part.map(|v| v as i32);
                self.rect(x, lane + y, w, h, ink);
            }
        }
    }

    /// The color of every cause with a hitch, and how many it has.
    fn legend(&mut self, count: impl Fn(Cause) -> u64) {
        const COLUMNS: i32 = 3;
        let step = (self.w - GUTTER) / COLUMNS;
        let present = || Cause::ALL.into_iter().filter(|c| count(*c) > 0);
        for (i, cause) in present().enumerate() {
            let x = GUTTER + step * (i as i32 % COLUMNS);
            let y = self.y + 24 * (i as i32 / COLUMNS);
            self.rect(x, y + 4, 12, 12, (self.ink.cause)(cause));
            let text = format!("{}  {}", cause.name(), count(cause));
            self.text(x + 18, y, step - 22, 16, self.ink.text, false, &text);
        }
        self.y += 24 * ((present().count() as i32 + COLUMNS - 1) / COLUMNS);
    }

    fn rates(&mut self, page: &ResultPage) {
        let ink = self.ink;
        let f = &page.facts;
        let target = f.target_fps.max(1.);
        let bar = self.w - 270;
        // Sampled rates skip freezes, so prefer counted pictures.
        let counted = super::results::counted_fps(f, page.analysis.as_ref());
        let rates = match counted {
            Some(shown) => vec![("Received", f.received_fps), ("Shown", Some(shown))],
            None => ["Received", "Decoded", "Shown"]
                .into_iter()
                .zip(f.rates)
                .collect(),
        };
        let top = rates
            .iter()
            .filter_map(|(_, rate)| *rate)
            .fold(target, f64::max);
        let start = self.y;
        for (name, rate) in rates {
            self.text(0, self.y, 110, 17, ink.text, false, name);
            self.rect(120, self.y + 4, bar, 14, ink.well);
            if let Some(rate) = rate {
                let w = (rate / top * bar as f64).round() as i32;
                self.rect(120, self.y + 4, w, 14, ink.stages[2]);
            }
            let label = rate.map_or_else(|| "–".into(), |v| format!("{v:.1} FPS"));
            self.text(self.w - 140, self.y, 140, 17, ink.text, true, &label);
            self.y += 28;
        }
        let x = 120 + (target / top * bar as f64) as i32 - 2;
        self.rect(x, start, 2, self.y - start - 6, ink.text);
        let note = format!(
            "Line marks the {target:.0} FPS target. {}",
            if f.shown_fps.is_some() {
                "Counted over the whole run, freezes included."
            } else if counted.is_some() {
                "Shown is counted from the first to the last recorded picture only."
            } else {
                "Averages of readings every 250 ms, which can miss freezes."
            }
        );
        self.paragraph(&note, ink.muted);
    }

    fn comparison(&mut self, page: &ResultPage) {
        let ink = self.ink;
        self.text(0, self.y, self.w, 21, ink.text, false, TITLE);
        self.y += 32;
        self.scope(None);
        self.paragraph(
            "This is not total input lag. Your controller, the PC, the network and the screen all add delay on top.",
            ink.text,
        );
        self.y += 8;
        let runs: Vec<_> = page
            .columns
            .iter()
            .zip(&page.details)
            .map(|(c, d)| (c, d.analysis.as_ref().filter(|a| a.frames > 0)))
            .collect();
        let top = ceiling(
            runs.iter()
                .filter_map(|(_, a)| a.map(|a| a.latency.p99))
                .fold(1., f64::max),
        );
        let plot = self.w - 300;
        if runs.iter().any(|(_, a)| a.is_some()) {
            self.text(136, self.y, plot, 16, ink.muted, false, "Median → p99");
            self.y += 26;
        }
        for (column, a) in &runs {
            self.text(0, self.y, 130, 18, ink.text, false, &column[0]);
            self.rect(136, self.y + 3, plot, 18, ink.well);
            let label = if let Some(a) = a {
                // The scale has a highest step, so a time can lie beyond it.
                let at = |ms: f64| 136 + (ms.min(top) / top * (plot - 8) as f64).round() as i32;
                let (l, r) = (at(a.latency.median), at(a.latency.p99));
                let band = mix(ink.stages[2], ink.well, 0.42);
                self.rect(l, self.y + 9, r - l, 6, band);
                self.rect(l, self.y + 5, 8, 14, ink.stages[2]);
                self.rect(r, self.y + 5, 3, 14, ink.stages[2]);
                format!("{:.1} → {}", a.latency.median, time(a.latency.p99))
            } else {
                format!("Average {} ms", column[2])
            };
            self.text(self.w - 158, self.y + 1, 158, 17, ink.text, true, &label);
            self.y += 34;
        }
        self.text(136, self.y, 60, 14, ink.muted, false, "0 ms");
        let end = format!("{} ms", plain(top));
        self.text(136 + plot - 90, self.y, 90, 14, ink.muted, true, &end);
        self.y += 26;
        self.paragraph(
            "The block is the median and the thin mark is the 99th percentile (p99), near the slowest pictures. Further left is better.",
            ink.muted,
        );

        if runs.iter().any(|(_, a)| a.is_some()) {
            self.heading("Smoothness: time between new pictures");
            // A shared scale, or a rough mode would look as calm as a steady one.
            let scale = page
                .details
                .iter()
                .filter_map(|d| d.analysis.as_ref())
                .map(gap_scale)
                .fold(0., f64::max);
            for (column, detail) in page.columns.iter().zip(&page.details) {
                let Some(a) = &detail.analysis else { continue };
                self.text(0, self.y, 180, 18, ink.text, false, &column[0]);
                let h = &a.hitches;
                let note = match h.count {
                    0 => "No hitches".into(),
                    1 => format!("1 hitch, {}", time(h.worst_ms)),
                    n => format!("{n} hitches, worst {}", time(h.worst_ms)),
                };
                self.text(180, self.y, self.w - 180, 17, ink.text, true, &note);
                self.y += 28;
                self.span(&detail.facts, a);
                self.gap_plot(a, 56, Some(scale));
            }
            let total = |cause: Cause| {
                let runs = page.details.iter().filter_map(|d| d.analysis.as_ref());
                runs.map(|a| a.causes[cause as usize]).sum::<u64>()
            };
            self.legend(total);
            self.paragraph(
                "Colored bars are hitches, counted over all modes. The dashed line is the target.",
                ink.muted,
            );
            for cause in Cause::ALL.into_iter().filter(|c| total(*c) > 0) {
                self.paragraph(explain(cause), ink.muted);
            }
        }

        self.heading("Side by side");
        self.table(
            ["Preset", "FPS", "Avg ms", "Gap p99", "Hitches", "Lost"],
            page.columns.iter().map(|row| row.each_ref().map(|s| &**s)),
        );
        self.notes(page);
        self.spacing(page);
        self.paragraph(
            "Modes ran one after another, so the scene and network can differ. Lost counts pictures dropped by the network.",
            ink.muted,
        );
    }
}

fn gap_scale(a: &Analysis) -> f64 {
    ceiling((a.gaps.p99 * 1.2).max(a.hitches.limit_ms * 1.6))
}

/// Why the charts do not cover the whole run, if they do not.
pub(super) fn coverage(f: &ResultFacts, a: &Analysis) -> Option<String> {
    if f.uncharted > 0 {
        return Some(format!(
            "The recording filled up after {:.0} seconds. The last {} pictures are not in these times or charts.",
            a.seconds, f.uncharted
        ));
    }
    let silent = f.elapsed? - a.seconds;
    (silent > 0.5).then(|| {
        format!(
            "No new pictures for {} at the start or end of this run. These times and charts leave that out.",
            time(silent * 1000.)
        )
    })
}

/// What a cause does and does not say.
fn explain(cause: Cause) -> &'static str {
    match cause {
        Cause::Processing => {
            if cfg!(any(test, target_os = "horizon")) {
                "Processing delay: a picture had reached this Switch but was shown late."
            } else {
                "Processing delay: a picture had reached this device but was shown late."
            }
        }
        Cause::Waiting => "Waiting for video: no new picture arrived. A still loading screen does this too, so it does not point to a fault in the PC or network.",
        Cause::Network => "Network delay: a picture arrived later than it was sent while the ping rose or packets needed repair.",
        Cause::Host => "Host delay: the PC reported taking longer to prepare that picture.",
        Cause::Loss => "Network loss: packets were lost for good, and a picture with them.",
        Cause::Unknown => "Unknown: this recording does not have enough data to tell. Older recordings often do not.",
    }
}

fn hitch_note(a: &Analysis) -> String {
    let h = &a.hitches;
    if h.count == 0 {
        return format!("No hitches in {:.0} seconds.", a.seconds);
    }
    let mut note = format!(
        "{} {} in {:.0} seconds. Worst {}, {} late in total.",
        h.count,
        if h.count == 1 { "hitch" } else { "hitches" },
        a.seconds,
        time(h.worst_ms),
        time(h.late_ms)
    );
    if h.over_100_ms > 0 {
        note.push_str(&format!(" {} lasted over 100 ms.", h.over_100_ms));
    }
    note
}
