//! The results panel beside the stream menu: scrolling, limits and repaints.
use super::*;
use crate::{
    benchmarks::{chart::Area, tests as saved},
    hud::Hud,
    layer::Layer,
};
use display::Mode;

fn open(home: &std::path::Path) -> Rig {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    let mut r = Rig::new(s);
    r.menu.configure("App", home, (1280, 720));
    r.open();
    r.menu.model.select_tab(Page::Performance);
    r.benchmark();
    r.activate(Action::Results);
    r.wait_job();
    assert!(r.menu.model.results.is_some());
    r
}

fn hold(r: &mut Rig, right: [f32; 2], frames: usize) {
    for _ in 0..frames {
        r.now += 10;
        r.pad.0.set(Pad {
            right,
            ..Default::default()
        });
        let capture = r.input.sample(r.now);
        r.menu.frame(
            &mut r.input,
            capture,
            &r.sink,
            r.now,
            Size::default(),
            Size::new(1280, 720),
        );
    }
}

#[test]
fn results_scroll_within_bounds_without_moving_the_menu() {
    let home = saved::Folder::new("results-scroll");
    saved::pacing(&home.0, 200_000);
    let mut r = open(&home.0);
    let max = Area::PANEL.max_scroll(r.menu.model.active_result().unwrap());
    let focus = r.menu.model.focused();
    let at = |r: &Rig| r.menu.model.result_scroll;

    hold(&mut r, [0., 1.], 1);
    assert_eq!(at(&r), 75);
    hold(&mut r, [0., 0.], 2);
    assert_eq!(at(&r), 75);
    // A sideways push is not a scroll.
    hold(&mut r, [1., 0.7], 60);
    assert_eq!(at(&r), 75);
    hold(&mut r, [0., 1.], 900);
    assert_eq!(at(&r), max);
    hold(&mut r, [0., -1.], 900);
    assert_eq!(at(&r), 0);
    r.press(Rt);
    assert_eq!(at(&r), 375);
    for _ in 0..20 {
        r.press(Rt);
    }
    assert_eq!(at(&r), max);
    r.press(Lt);
    assert!(at(&r) < max);
    for _ in 0..20 {
        r.press(Lt);
    }
    assert_eq!(at(&r), 0);
    assert_eq!(r.menu.model.focused(), focus);

    // Swipes stop at both ends too, and coast to a rest.
    let swipe = |r: &mut Rig, id, x, from: u32, to: u32| {
        for i in 0..=10u32 {
            let y = (from * (10 - i) + to * i) / 10;
            r.contact(&[(id, x, y)]);
        }
        r.contact(&[]);
    };
    swipe(&mut r, 1, 900, 600, 300);
    assert!(at(&r) > 100);
    for _ in 0..200 {
        r.contact(&[]);
    }
    let rest = at(&r);
    r.contact(&[]);
    assert_eq!(at(&r), rest);
    for id in 2..30 {
        swipe(&mut r, id, 900, 620, 130);
    }
    for _ in 0..200 {
        r.contact(&[]);
    }
    assert_eq!(at(&r), max);
    assert_eq!(r.menu.model.focused(), focus);

    // A finger stays with the side it touched first.
    swipe(&mut r, 40, 300, 300, 600);
    assert_eq!(at(&r), max);
    r.contact(&[(50, 900, 300)]);
    for y in (300..=600).step_by(30) {
        r.contact(&[(50, 200, y)]);
    }
    assert!(at(&r) < max);
    r.contact(&[(50, 200, 600), (51, 300, 200)]);
    r.contact(&[(51, 300, 200)]);
    r.contact(&[]);
    assert_eq!(r.menu.model.focused(), focus);
    assert!(r.menu.model.results.is_some());

    // Another page starts at its own top.
    r.activate(Action::ModeDetails(1));
    r.frame([]);
    assert_eq!(at(&r), 0);
    r.press(Rt);
    assert_eq!(at(&r), 375);
    r.press(B);
    r.frame([]);
    assert_eq!(at(&r), 0);
}

#[test]
fn leaving_the_page_drops_results_still_loading() {
    let home = saved::Folder::new("results-late");
    saved::benchmark(&home.0, 100);
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    let mut r = Rig::new(s);
    r.menu.configure("App", &home.0, (1280, 720));
    r.open();
    r.benchmark();
    // Back goes to Performance, which also shows results beside its rows.
    r.activate(Action::BenchmarkHistory);
    r.menu.model.back();
    assert!(r.menu.model.page().dashboard());
    r.wait_job();
    assert!(r.menu.model.results.is_none());
    r.benchmark();
    r.activate(Action::BenchmarkHistory);
    r.wait_job();
    assert!(r.menu.model.results.is_some());
}

#[test]
fn scrolling_results_repaints_only_their_panel() {
    let home = saved::Folder::new("results-paint");
    saved::pacing(&home.0, 200_000);
    let mut r = open(&home.0);
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut hud = Hud::default();
        let mut layer = Layer::default();
        let mut before: Option<[u64; 2]> = None;
        for step in 0..4 {
            assert!(layer.update(mode, r.menu.page()) || step > 0);
            assert!(hud.update_video(mode, r.menu.overlay(), 0, true));
            let (frame, revision) = hud.draw_upload(&mut layer);
            let warm = frame.unwrap().rgba().to_vec();
            let revision = revision.unwrap();
            if let Some(before) = before {
                assert_eq!(revision[0], before[0], "menu painted again");
                assert_ne!(revision[1], before[1]);
            }
            before = Some(revision);
            // Nothing from the previous position may remain.
            let mut cold = (Hud::default(), Layer::default());
            cold.1.update(mode, r.menu.page());
            cold.0.update_video(mode, r.menu.overlay(), 0, true);
            assert!(warm == cold.0.draw_upload(&mut cold.1).0.unwrap().rgba());
            // Telemetry behind the results must not repaint them.
            hud.observe(step * 250, &Default::default());
            assert!(!hud.update_video(mode, r.menu.overlay(), 0, true));
            r.press(Rt);
        }
        for _ in 0..20 {
            r.press(Lt);
        }
    }
}

#[test]
fn result_panel_previews() {
    let Some(out) = std::env::var_os("ARIA_TEST_PREVIEWS").map(std::path::PathBuf::from) else {
        return;
    };
    let home = saved::Folder::new("results-previews");
    let dir = home.0.join("benchmarks");
    std::fs::create_dir(&dir).unwrap();
    if let Some(files) = std::env::var_os("ARIA_BENCHMARK_FILES") {
        for file in std::fs::read_dir(files).unwrap() {
            let path = file.unwrap().path();
            std::fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
        }
    } else {
        saved::benchmark(&home.0, 1_700_000_000);
        saved::pacing(&home.0, 1_700_000_500_000);
        saved::hitches(&home.0, 1_700_000_900, true);
    }
    let mut r = open(&home.0);
    for name in ["compare", "mode", "single"] {
        match name {
            "mode" => r.activate(Action::ModeDetails(1)),
            "single" => {
                r.press(B);
                r.press(B);
                r.activate(Action::BenchmarkHistory);
                r.wait_job();
            }
            _ => {}
        }
        for part in 0..5 {
            r.frame([]);
            for mode in [Mode::Handheld, Mode::Docked] {
                let mut hud = Hud::default();
                let mut layer = Layer::default();
                layer.update(mode, r.menu.page());
                hud.update_video(mode, r.menu.overlay(), 0, true);
                let name = format!("stream-{name}-{part}-{}.png", mode.dimensions().1);
                let file = std::fs::File::create(out.join(name)).unwrap();
                hud.draw_layer(&mut layer)
                    .unwrap()
                    .write_png(std::io::BufWriter::new(file))
                    .unwrap();
            }
            r.press(Rt);
        }
    }
}

#[test]
fn current_results_use_the_recorded_packet_counts_and_ping() {
    use crate::hitches::scene::scene;
    use bench::Cause::*;
    let home = saved::Folder::new("current-causes");
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.stream.fps = 60;
    let mut r = Rig::new(settings);
    r.menu.configure("Desktop", &home.0, (1280, 720));
    r.open();
    r.benchmark();
    r.activate(Action::StartBenchmark);
    r.menu.trace_pump();
    let start = r.now;
    let mut s = StreamSnapshot::default();
    s.pipeline.first_present = Some(Duration::ZERO);
    for tick in 0..32 {
        r.menu
            .observe(start + tick * 250, &s, &RuntimeMetadata::default());
    }
    let events = [
        (2500, Processing),
        (3500, Network),
        (4500, Loss),
        (5500, Waiting),
    ];
    let run = scene(8, &events);
    for row in &run.shown {
        let [n, a, d, s, p] = *row;
        let none = Default::default();
        r.menu
            .capture_present([n, a, d, s, p, 0, 0, 0, 0], None, true, None, None, &none);
    }
    let trace = r.menu.capture.active.as_mut().unwrap();
    for (first, a) in &run.received {
        let mut row = [0; network::COLUMNS.len()];
        let start = [
            a.number,
            i64::from(a.rtp),
            a.host_us,
            *first,
            a.ready_us,
            a.ready_us,
        ];
        row[..6].copy_from_slice(&start.map(|v| v as u64));
        trace.network.rows.push(row);
    }
    let room = trace.link.capacity();
    for (i, link) in run.links.iter().enumerate() {
        let wifi = (i < 2).then_some(bench::WifiSignal {
            bars: 2,
            rssi_dbm: (i == 0).then_some(-63),
        });
        r.menu.capture_link(*link, wifi);
    }
    r.now = start + 8000;
    r.activate(Action::StopBenchmark);
    r.wait_job();
    let (trace, report) = r.menu.capture.frozen.as_ref().unwrap();
    assert_eq!(trace.link, run.links);
    let mut bytes = br#"{"test":true"#.to_vec();
    trace.write_run(&mut bytes, report).unwrap();
    bytes.push(b'}');
    let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        data["wifi_samples"],
        serde_json::json!([[run.links[0].at_us, 2, -63], [run.links[1].at_us, 2, null]])
    );
    assert_eq!(trace.link.capacity(), room, "no growth while recording");
    r.activate(Action::ViewBenchmark);
    r.wait_job();
    let causes = |r: &Rig| {
        let page = r.menu.overlay().active_result().unwrap();
        page.analysis.as_ref().unwrap().causes
    };
    assert_eq!(causes(&r), [1, 1, 1, 0, 1, 0]);
    // The saved file says the same.
    r.press(B);
    r.activate(Action::BenchmarkHistory);
    r.wait_job();
    assert_eq!(causes(&r), [1, 1, 1, 0, 1, 0]);
}
