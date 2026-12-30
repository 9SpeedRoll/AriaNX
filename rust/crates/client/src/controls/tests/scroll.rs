//! Scrolling the Performance menu must leave the readings beside it alone.
//! Drives the real menu, HUD and overlay canvas in the order of Video::pump.
use super::*;
use crate::{
    hud::{DashboardRefresh, Hud},
    layer::{upload, Layer},
};
use artemis_playback::telemetry::{Metrics, Transport as Unit};
use display::Mode;

const FRAME_US: u64 = 16_667;
const STEP_US: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scroll {
    Idle,
    Held,
    Touch,
}

#[derive(Default, Debug)]
struct Counts {
    ticks: usize,
    menu_paints: usize,
    panel_paints: usize,
    uploads: usize,
    before: usize,
    after: usize,
    retained: usize,
}

struct Replay {
    rig: Rig,
    hud: Hud,
    layer: Layer,
    mode: Mode,
    metrics: Metrics,
    last_frame: u64,
    last_draw: u64,
    keys: [Option<[u64; 2]>; 2],
    painted: [u64; 2],
    // The surfaces read by the last two submissions, and the next one.
    pins: [usize; 2],
    shown: usize,
    // Copies of both surfaces and the last painted panel, to compare pixels.
    pixels: Option<([Vec<u8>; 2], Vec<u8>)>,
    counts: Counts,
    gaps: Vec<u64>,
    ages: Vec<u64>,
    /// Longest upload. Zero counts work without moving the clock.
    full_us: u64,
}

impl Replay {
    fn new(mode: Mode, page: Page, detailed: bool, theme: artemis_settings::Theme) -> Self {
        let mut s = Settings::default();
        s.global.show_performance_tab = true;
        s.global.show_developer_options = true;
        s.global.theme = theme;
        s.detailed_stats = detailed;
        s.stream.fps = 60;
        let mut rig = Rig::new(s);
        rig.menu.model.caps.benchmark_export = true;
        rig.open();
        rig.menu.model.select_tab(page);
        let mut metrics = Metrics::default();
        metrics.snapshot.pipeline.first_present = Some(Duration::ZERO);
        Self {
            rig,
            hud: Hud::default(),
            layer: Layer::default(),
            mode,
            metrics,
            last_frame: 0,
            last_draw: 0,
            keys: [None; 2],
            painted: [0; 2],
            pins: [0, 1],
            shown: 0,
            pixels: None,
            counts: Counts::default(),
            gaps: vec![],
            ages: vec![],
            full_us: 0,
        }
    }

    fn draw(&mut self) -> usize {
        let (frame, next) = self.hud.draw_upload(&mut self.layer);
        let src = frame.unwrap().rgba();
        let width = self.mode.dimensions().0;
        if let Some(next) = next {
            self.counts.menu_paints += usize::from(next[0] != self.painted[0]);
            self.counts.panel_paints += usize::from(next[1] != self.painted[1]);
        } else {
            self.counts.menu_paints += 1;
        }
        // Preparation retired the older submission. Take an idle surface.
        let slot = 1 - self.pins[1];
        let copied = upload(
            src,
            self.pixels.as_mut().map(|(out, _)| &mut out[slot]),
            &mut self.keys[slot],
            next,
            width,
        );
        if let Some((surfaces, panel)) = &mut self.pixels {
            assert!(surfaces[slot] == src, "surface differs from the canvas");
            let mut cold = Layer::default();
            cold.update(self.mode, self.rig.menu.page());
            let mut expected = cold.draw().unwrap().rgba().to_vec();
            let repaint = next.unwrap()[1] != self.painted[1];
            for (y, row) in src.chunks_exact(width * 4).enumerate() {
                let live = y * width * 4 + 570 * width / 1280 * 4..(y + 1) * width * 4;
                if repaint {
                    panel[live.clone()].copy_from_slice(&row[570 * width / 1280 * 4..]);
                }
                expected[live.clone()].copy_from_slice(&panel[live]);
            }
            assert!(expected == src, "menu or readings differ");
        }
        if let Some(next) = next {
            self.painted = next;
        }
        self.shown = slot;
        self.counts.uploads += 1;
        copied
    }

    fn cost(&self, pixels: usize) -> u64 {
        let (w, h) = self.mode.dimensions();
        self.full_us * pixels as u64 / (w * h) as u64
    }

    /// One Video::pump. Returns the time it kept the owner thread busy.
    fn pump(&mut self, now: u64, fresh: Option<u64>) -> u64 {
        use DashboardRefresh::*;
        let page = self.rig.menu.page();
        let overlay = self.rig.menu.overlay();
        let since = [self.last_frame, self.last_draw].map(|t| Duration::from_micros(now - t));
        let refresh = if self.last_frame == 0 {
            Immediate
        } else {
            self.hud.dashboard_refresh(
                overlay,
                &self.layer,
                page.as_ref(),
                since,
                fresh.is_some(),
                false,
            )
        };
        if refresh == WaitForVideo {
            return 0;
        }
        let menu = refresh != AfterPresent && self.layer.update(self.mode, page);
        let hud = refresh == Immediate
            && self
                .hud
                .update_video(self.mode, overlay, 0, fresh.is_some());
        if fresh.is_none() && !menu && !hud {
            return 0;
        }
        let mut spent = 260;
        if menu || hud {
            let pixels = self.draw();
            self.counts.before += pixels;
            spent += self.cost(pixels);
        }
        self.pins = [self.pins[1], self.shown];
        self.last_draw = now + spent;
        let Some(arrival) = fresh else {
            self.counts.retained += 1;
            return spent;
        };
        let at = now + spent;
        self.gaps.push(at - self.last_frame);
        self.ages.push(at - arrival);
        self.last_frame = at;
        let t = Duration::from_micros;
        self.hud.fresh(
            t(at),
            Some(Unit {
                submitted: t(arrival),
                receive_us: 5000,
                enqueue_us: 5600,
                host_latency_tenths_ms: 32,
                ..Default::default()
            }),
            Some(4),
            [100, 10, 50],
            [t(arrival), t(arrival), t(now)],
        );
        self.metrics.presented += 1;
        if refresh != Immediate {
            if refresh == AfterPresent {
                self.layer.update(self.mode, self.rig.menu.page());
            }
            self.hud
                .update_video(self.mode, self.rig.menu.overlay(), 0, true);
            // No change is pending if the menu moved between two samples.
            let pixels = self.draw();
            self.counts.after += pixels;
            spent += self.cost(pixels);
        }
        spent
    }

    fn input(&mut self, scroll: Scroll, ms: u64) {
        // Rig::frame steps its clock by 10 ms before sampling.
        self.rig.now = ms + 1000 - 10;
        match scroll {
            Scroll::Idle => drop(self.rig.frame([])),
            Scroll::Held => {
                let key = if (ms / 2000).is_multiple_of(2) {
                    Down
                } else {
                    Up
                };
                self.rig.frame([key]);
            }
            Scroll::Touch => {
                // One 400 ms swipe each second, reversing every three.
                let t = (ms % 1000) as u32;
                let y = if (ms / 3000).is_multiple_of(2) {
                    600 - t.min(400)
                } else {
                    200 + t.min(400)
                };
                if t < 400 {
                    self.rig.contact(&[(1 + ms as u32 / 1000, 300, y)]);
                } else {
                    self.rig.contact(&[]);
                }
            }
        }
    }

    /// Arrival times of decoded pictures in microseconds.
    fn run(&mut self, scroll: Scroll, arrivals: &[u64]) {
        let (mut now, mut next, mut sample) = (1_000_000, 0, 1000);
        let mut previous = 0;
        self.last_frame = 0;
        self.last_draw = 0;
        while next < arrivals.len() {
            let ms = now / 1000;
            if ms != previous {
                self.input(scroll, ms);
                previous = ms;
            }
            if ms >= sample {
                sample = ms + 250;
                self.counts.ticks += 1;
                self.metrics.sampled_at = Duration::from_millis(ms);
                self.metrics.received = next as u64;
                self.metrics.decoded = next as u64;
                self.metrics.snapshot.decode.host_fps = 58. + (ms % 7) as f64 / 3.;
                self.hud.observe(ms, &self.metrics);
                self.hud.loss.observe(ms, [450, 380, 385, 4, 1, 460, 10]);
                self.rig
                    .menu
                    .observe_dashboard(ms, &self.metrics.snapshot, &Default::default());
            }
            // The newest ready picture wins, as in Low latency.
            let ready = arrivals[next..].partition_point(|&t| t <= now);
            let fresh = (ready > 0).then(|| arrivals[next + ready - 1]);
            next += ready;
            let spent = self.pump(now, fresh);
            now = if spent == 0 {
                (now + STEP_US).min(arrivals.get(next).map_or(u64::MAX, |&t| t.max(now + 1)))
            } else {
                now + spent
            };
        }
    }
}

fn steady(seconds: u64) -> Vec<u64> {
    (1..seconds * 60)
        .map(|i| 1_000_000 + i * FRAME_US)
        .collect()
}

/// A 183 ms delivery stall ending in a burst, then 20 FPS for a second.
fn uneven() -> Vec<u64> {
    let mut out = steady(4);
    for t in &mut out {
        if (2_000_000..2_183_000).contains(t) {
            *t = 2_183_000 + (*t - 2_000_000) / 100;
        }
    }
    out.retain(|t| {
        !(3_000_000..4_000_000).contains(t) || ((t - 1_000_000) / FRAME_US).is_multiple_of(3)
    });
    out
}

/// Decode completion times of the Low latency arm in a Compare 4 export.
fn recorded(path: std::ffi::OsString) -> Vec<u64> {
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let columns = data["presented_columns"].as_array().unwrap();
    let decoded = columns.iter().position(|c| c == "decoded_us").unwrap();
    let runs = data["runs"].as_array().unwrap();
    let run = runs
        .iter()
        .find(|r| {
            r["preset"]
                .as_str()
                .unwrap()
                .eq_ignore_ascii_case("low latency")
        })
        .unwrap();
    let times: Vec<u64> = run["presented"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[decoded].as_u64().unwrap())
        .collect();
    times.iter().map(|t| 1_000_000 + t - times[0]).collect()
}

#[test]
fn scrolling_repaints_only_the_menu_and_keeps_readings_at_4_hz() {
    use Scroll::*;
    for (detailed, scroll) in [(true, Held), (true, Touch), (false, Held)] {
        let theme = artemis_settings::Theme::AriaDark;
        let mut idle = Replay::new(Mode::Handheld, Page::Performance, detailed, theme);
        idle.run(Idle, &steady(6));
        let mut moved = Replay::new(Mode::Handheld, Page::Performance, detailed, theme);
        moved.run(scroll, &steady(6));
        let (a, b) = (&idle.counts, &moved.counts);
        assert_eq!(a.ticks, b.ticks);
        // The first paint also shows the first sample.
        assert_eq!(a.panel_paints, a.ticks, "{a:?}");
        assert_eq!(b.panel_paints, b.ticks, "{scroll:?} {b:?}");
        assert!(b.menu_paints >= a.menu_paints + 15, "{a:?} {b:?}");
        if scroll == Touch {
            assert!(b.retained <= a.retained + 12, "{a:?} {b:?}");
        }
        // Every fresh picture is still measured.
        assert_eq!(moved.gaps.len(), idle.gaps.len());
        assert_eq!(moved.metrics.presented, idle.metrics.presented);
    }
}

#[test]
fn scrolled_panels_match_a_cold_repaint_on_both_surfaces() {
    use artemis_settings::Theme::*;
    use Scroll::*;
    for (mode, scroll, theme, detailed) in [
        (Mode::Handheld, Held, AriaDark, true),
        (Mode::Handheld, Touch, AriaLight, true),
        (Mode::Handheld, Held, BorealisGrey, true),
        (Mode::Handheld, Held, Pink, false),
        (Mode::Docked, Touch, SwitchDark, true),
    ] {
        let mut r = Replay::new(mode, Page::Performance, detailed, theme);
        let (w, h) = mode.dimensions();
        r.pixels = Some(([vec![0; w * h * 4], vec![0; w * h * 4]], vec![0; w * h * 4]));
        r.run(scroll, &uneven()[..90]);
        assert!(r.counts.menu_paints > 5, "{:?}", r.counts);
    }
}

#[test]
fn a_stall_still_refreshes_readings_while_scrolling() {
    for scroll in [Scroll::Idle, Scroll::Held, Scroll::Touch] {
        let theme = artemis_settings::Theme::AriaDark;
        let mut r = Replay::new(Mode::Handheld, Page::Performance, true, theme);
        // One picture, then nothing for two seconds.
        r.run(scroll, &[1_000_000, 1_016_667, 3_000_000]);
        assert_eq!(r.counts.panel_paints, r.counts.ticks, "{scroll:?}");
        assert!(r.counts.ticks >= 8);
    }
}

#[test]
fn switching_the_detail_view_repaints_both_panels_in_one_picture() {
    let theme = artemis_settings::Theme::AriaDark;
    let mut r = Replay::new(Mode::Handheld, Page::Performance, false, theme);
    r.run(Scroll::Idle, &steady(1));
    let now = r.last_frame + 5000;
    let before = (r.counts.menu_paints, r.counts.panel_paints);
    r.rig.activate(Action::StatsDetail);
    r.pump(now, None);
    let after = (r.counts.menu_paints, r.counts.panel_paints);
    assert_eq!(after, (before.0 + 1, before.1 + 1));
}

#[test]
#[ignore = "scroll replay with a 10.1 ms upload from the measured hardware medians"]
fn scroll_replay_report() {
    println!("view      input     ticks  readings  menu  held-picture  Mpx before/after  >25ms/frames  gap mean/p99/max  age mean/p99/max");
    for (name, page, detailed) in [
        ("Detailed", Page::Performance, true),
        ("Simple", Page::Performance, false),
        ("Quick", Page::Quick, false),
    ] {
        let recorded = std::env::var_os("ARTEMIS_HUD_CAPTURE").map(recorded);
        let feeds = [
            ("steady", Some(steady(31))),
            ("uneven", Some(uneven())),
            ("recorded", recorded),
        ];
        for (feed, arrivals) in feeds.into_iter().filter_map(|(n, f)| Some((n, f?))) {
            for scroll in [Scroll::Idle, Scroll::Held, Scroll::Touch] {
                let theme = artemis_settings::Theme::AriaDark;
                let mut r = Replay::new(Mode::Handheld, page, detailed, theme);
                r.full_us = 10_140;
                r.run(scroll, &arrivals);
                r.gaps.remove(0);
                let hitches = r.gaps.iter().filter(|&&g| g > 25_000).count();
                let stats = |v: &[u64]| {
                    let d = bench::Distribution::summarize(v.iter().map(|&n| n as f64 / 1000.));
                    format!("{:.2}/{:.2}/{:.2}", d.mean, d.p99, d.max)
                };
                let c = &r.counts;
                println!(
                    "{name:8} {feed} {scroll:?}  {}  {}  {}  {}  {:.1}/{:.1}  {hitches}/{}  {}  {}",
                    c.ticks,
                    c.panel_paints,
                    c.menu_paints,
                    c.retained,
                    c.before as f64 / 1e6,
                    c.after as f64 / 1e6,
                    r.gaps.len(),
                    stats(&r.gaps),
                    stats(&r.ages),
                );
            }
        }
    }
}

#[test]
#[ignore = "Windows CPU cost of one scroll step, run alone in release mode"]
fn scroll_step_cost() {
    for mode in [Mode::Handheld, Mode::Docked] {
        for scroll in [Scroll::Held, Scroll::Touch] {
            let theme = artemis_settings::Theme::AriaDark;
            let mut r = Replay::new(mode, Page::Performance, true, theme);
            r.run(Scroll::Idle, &steady(11));
            let (w, h) = mode.dimensions();
            let mut surfaces = [vec![0u8; w * h * 4], vec![0u8; w * h * 4]];
            let mut costs = vec![];
            for i in 0..3000u64 {
                r.input(scroll, 12_000 + i * 16);
                let page = r.rig.menu.page();
                if r.layer.readings_only(page.as_ref()) {
                    continue;
                }
                let start = std::time::Instant::now();
                r.layer.update(mode, page);
                let (frame, next) = r.hud.draw_upload(&mut r.layer);
                let slot = costs.len() % 2;
                upload(
                    frame.unwrap().rgba(),
                    Some(&mut surfaces[slot]),
                    &mut r.keys[slot],
                    next,
                    w,
                );
                costs.push(start.elapsed().as_secs_f64() * 1000.);
            }
            let n = costs.len();
            costs.sort_by(f64::total_cmp);
            let median = costs[n / 2];
            let d = bench::Distribution::summarize(costs);
            println!(
                "step {mode:?} {scroll:?} n={n} median/mean/p99/max ms {median:.3}/{:.3}/{:.3}/{:.3}",
                d.mean, d.p99, d.max
            );
        }
    }
}
