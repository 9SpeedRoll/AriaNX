use super::{
    chart::Area,
    library::{self, Id, Kind, Label},
    page::{Browser, Request},
};
use artemis_benchmark::{Distribution, Profile, Report, RuntimeMetadata, Summary};
use artemis_display::{Action, Frame, Labels, Mode, Renderer};
use artemis_host_ui::keys::*;
use artemis_settings::PacingPreset;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

pub(crate) struct Folder(pub PathBuf);
impl Folder {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("artemis-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn report(stamp: u64) -> Report {
    let spread = |mean| Distribution {
        mean,
        median: mean,
        p95: mean + 1.,
        p99: mean + 2.,
        max: mean + 3.,
        ..Default::default()
    };
    let summary = Summary {
        sample_count: 80,
        duration_seconds: 20.,
        stability_score: 90.,
        rendered_fps: spread(59.),
        received_fps: spread(60.),
        decoded_fps: spread(60.),
        decode_ms: spread(2.),
        client_pipeline_ms: spread(6.),
        ..Default::default()
    };
    let mut r = Report::new(Profile::default(), RuntimeMetadata::default(), summary);
    r.captured_at = UNIX_EPOCH + Duration::from_secs(stamp);
    r.app = "Desktop, \"main\"".into();
    r
}

/// The tables of 20 seconds at 60 FPS with one freeze.
fn tables(delay_us: i64) -> String {
    let mut presented = Vec::new();
    let mut network = Vec::new();
    let mut at = 1_000_000;
    for i in 0..1200i64 {
        at += if i == 600 { 400_000 } else { 16_667 };
        let wait = delay_us + i * 37 % 900;
        presented.push([
            i,
            at - wait - 2500,
            at - wait - 500,
            at - 500,
            at,
            0,
            0,
            0,
            0,
        ]);
        network.push([i, 0, 2000, at, 0, at + 1500, 9]);
    }
    let columns = [
        "frame",
        "assembled_us",
        "decoded_us",
        "selected_us",
        "presented_us",
    ];
    let network_columns = [
        "frame",
        "rtp",
        "host_latency_us",
        "first_packet_us",
        "last",
        "assembled_us",
    ];
    format!(
        r#""route_sample":"Direct USB","presented_columns":{},"network_columns":{},"fresh":{{"menu_frames":3}},"presented_dropped_rows":0,"presented":{},"network_frames":{}"#,
        serde_json::json!(columns),
        serde_json::json!(network_columns),
        serde_json::json!(presented),
        serde_json::json!(network),
    )
}

pub(crate) fn benchmark(home: &Path, stamp: u64) {
    let r = report(stamp);
    r.save_in_with_json(home, |path| {
        let json = r.to_json();
        let json = json.trim_end().strip_suffix('}').unwrap();
        fs::write(path, format!("{json},{}}}", tables(3000)))
    })
    .unwrap();
}

pub(crate) fn pacing(home: &Path, stamp: u64) {
    let runs: Vec<_> = PacingPreset::ALL
        .iter()
        .enumerate()
        .map(|(i, preset)| {
            let run: serde_json::Value =
                serde_json::from_str(&format!("{{{}}}", tables(3000 + i as i64 * 9000))).unwrap();
            serde_json::json!({
                "preset": preset.label(),
                "fresh": {"fps": 59., "pipeline_ms_mean": 6. + i as f64, "gap_ms_p99": 20.,
                    "gaps_over_25ms": 1, "hitches": 1},
                "report": serde_json::from_str::<serde_json::Value>(&report(stamp / 1000).to_json()).unwrap(),
                "presented": run["presented"], "network_frames": run["network_frames"],
            })
        })
        .collect();
    let first: serde_json::Value = serde_json::from_str(&format!("{{{}}}", tables(0))).unwrap();
    let all = serde_json::json!({
        "version": "2.0.0", "route_sample": "Direct USB", "runs": runs,
        "presented_columns": first["presented_columns"],
        "network_columns": first["network_columns"],
    });
    let dir = home.join("benchmarks");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("pacing_{stamp}.json")), all.to_string()).unwrap();
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn wait(b: &mut Browser) {
    for _ in 0..1000 {
        if b.poll() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("file worker did not finish");
}

#[test]
fn only_saved_runs_are_listed_and_partial_files_say_so() {
    let home = Folder::new("library-list");
    assert!(library::list(&home.0.join("missing"))
        .unwrap()
        .runs
        .is_empty());
    benchmark(&home.0, 1_700_000_000);
    pacing(&home.0, 1_700_000_500_000);
    let dir = home.0.join("benchmarks");
    for name in [
        "search_5.json",
        "benchmark_05.json",
        "benchmark_+6.json",
        "benchmark_7.json.bak",
        "benchmark_x.json",
        "pacing_8.csv",
        "display_t3_9.state",
    ] {
        fs::write(dir.join(name), "{}").unwrap();
    }
    fs::create_dir(dir.join("benchmark_10.json")).unwrap();
    fs::create_dir(dir.join(".benchmark_11.tmp")).unwrap();
    fs::write(dir.join("benchmark_12.json"), "").unwrap();
    fs::copy(
        dir.join("benchmark_1700000000.csv"),
        dir.join("benchmark_1600000000.csv"),
    )
    .unwrap();

    let listing = library::list(&dir).unwrap();
    assert!(listing.index.is_ok());
    let found: Vec<_> = listing
        .runs
        .iter()
        .map(|r| (r.id.stem(), r.problem()))
        .collect();
    assert_eq!(
        found,
        [
            ("pacing_1700000500000".to_string(), None),
            ("benchmark_1700000000".into(), None),
            ("benchmark_1600000000".into(), Some("Summary only")),
            ("benchmark_12".into(), Some("Empty file")),
        ]
    );
    assert_eq!(listing.runs[1].app, "Desktop, \"main\"");
    assert_eq!(listing.runs[1].detail, "1280×720  ·  60 FPS  ·  20 s");
}

#[test]
fn a_run_opens_from_frames_or_its_summary_but_never_from_a_damaged_file() {
    let home = Folder::new("library-open");
    benchmark(&home.0, 100);
    pacing(&home.0, 200_000);
    let dir = home.0.join("benchmarks");
    let runs = library::list(&dir).unwrap().runs;
    let compare = library::open(&dir, &runs[0]).ok().unwrap();
    assert_eq!(compare.details.len(), 4);
    let medians: Vec<_> = compare
        .details
        .iter()
        .map(|d| d.analysis.as_ref().unwrap().latency.median)
        .collect();
    assert!(medians.is_sorted());

    let page = library::open(&dir, &runs[1]).ok().unwrap();
    let a = page.analysis.unwrap();
    assert_eq!((a.frames, a.hitches.count), (1200, 1));
    assert_eq!(page.facts.host_ms, Some(2.));
    assert_eq!(page.facts.assembly_ms, Some(1.5));
    assert_eq!(page.facts.menu_frames, 3);
    assert_eq!(page.facts.route.as_deref(), Some("Direct USB"));

    // An export without frame tables, as other clients write.
    let json = dir.join("benchmark_100.json");
    let whole = fs::read(&json).unwrap();
    fs::write(&json, report(100).to_json()).unwrap();
    let page = library::open(&dir, &runs[1]).ok().unwrap();
    assert!(page.analysis.is_none() && page.facts.missing.is_none());
    assert_eq!(page.facts.pipeline_ms, Some(6.));

    // Columns that mean something else must not be charted as latency.
    let text = String::from_utf8(whole.clone()).unwrap();
    fs::write(&json, text.replace("assembled_us", "elsewhere_us")).unwrap();
    let page = library::open(&dir, &runs[1]).ok().unwrap();
    assert!(page.analysis.is_none() && page.facts.assembly_ms.is_none());

    // Cut short: the summary still opens, and the page explains why.
    fs::write(&json, &whole[..whole.len() / 2]).unwrap();
    let page = library::open(&dir, &runs[1]).ok().unwrap();
    assert!(page.facts.missing.unwrap().contains("damaged"));
    assert_eq!(page.facts.rates[2], Some(59.));
    fs::write(dir.join("benchmark_100.csv"), "width,height\n1280").unwrap();
    assert!(library::open(&dir, &runs[1]).is_err());
    fs::write(dir.join("pacing_200000.json"), "{\"runs\":[]}").unwrap();
    assert!(library::open(&dir, &runs[0]).is_err());
}

#[test]
fn labels_never_touch_recordings_and_a_damaged_index_is_kept() {
    let home = Folder::new("library-labels");
    benchmark(&home.0, 100);
    let dir = home.0.join("benchmarks");
    let raw = |ext: &str| fs::read(dir.join(format!("benchmark_100.{ext}"))).unwrap();
    let before = (raw("json"), raw("csv"));
    let id = library::list(&dir).unwrap().runs[0].id;
    assert_eq!(library::name("  My\n\trun  "), "My run");
    assert_eq!(
        library::name(&"é".repeat(90)).chars().count(),
        library::NAME_CHARS
    );
    assert_eq!(
        library::tags("5 GHz, docked,, DOCKED , a,b,c,d,e"),
        ["5 GHz", "docked", "a", "b", "c", "d"]
    );
    let label = Label {
        name: "Kitchen".into(),
        tags: vec!["5 GHz".into()],
    };
    library::label(&dir, id, label.clone()).unwrap();
    let run = library::list(&dir).unwrap().runs.remove(0);
    assert_eq!(run.label, label);
    assert_eq!(
        library::open(&dir, &run)
            .ok()
            .unwrap()
            .facts
            .name
            .as_deref(),
        Some("Kitchen")
    );
    assert_eq!((raw("json"), raw("csv")), before);

    let index = dir.join("library.json");
    fs::write(&index, "{\"version\":1,\"runs\":").unwrap();
    let listing = library::list(&dir).unwrap();
    assert_eq!(listing.index.unwrap_err().kind(), ErrorKind::InvalidData);
    assert_eq!(listing.runs.len(), 1);
    library::label(&dir, id, label).unwrap();
    assert_eq!(
        fs::read(dir.join("library-damaged-1.json")).unwrap(),
        b"{\"version\":1,\"runs\":"
    );
    let newer = "{\"version\":2,\"runs\":{}}";
    fs::write(&index, newer).unwrap();
    assert_eq!(
        library::label(&dir, id, Label::default())
            .unwrap_err()
            .kind(),
        ErrorKind::Unsupported
    );
    assert_eq!(fs::read_to_string(&index).unwrap(), newer);
}

#[test]
fn deleting_removes_one_pair_and_nothing_else() {
    let home = Folder::new("library-delete");
    for stamp in [100, 1000, 1001] {
        benchmark(&home.0, stamp);
    }
    pacing(&home.0, 100);
    let dir = home.0.join("benchmarks");
    fs::write(dir.join("search_100.json"), "{}").unwrap();
    for stamp in [100, 1000] {
        let id = Id {
            kind: Kind::Benchmark,
            stamp,
        };
        let label = Label {
            name: stamp.to_string(),
            tags: vec![],
        };
        library::label(&dir, id, label).unwrap();
    }
    let id = Id {
        kind: Kind::Benchmark,
        stamp: 100,
    };
    library::delete(&dir, id).unwrap();
    assert_eq!(
        names(&dir),
        [
            "benchmark_1000.csv",
            "benchmark_1000.json",
            "benchmark_1001.csv",
            "benchmark_1001.json",
            "library.json",
            "pacing_100.json",
            "search_100.json"
        ]
    );
    let labels = library::Metadata::load(&dir).unwrap();
    assert_eq!(labels.name("benchmark_100"), None);
    assert_eq!(labels.name("benchmark_1000"), Some("1000"));
    // A folder in place of one file leaves its partner alone.
    fs::remove_file(dir.join("benchmark_1001.csv")).unwrap();
    fs::create_dir(dir.join("benchmark_1001.csv")).unwrap();
    assert!(library::delete(&dir, Id { stamp: 1001, ..id }).is_err());
    assert!(dir.join("benchmark_1001.json").exists());
}

#[test]
fn the_page_renames_filters_scrolls_and_confirms_before_deleting() {
    let home = Folder::new("library-page");
    benchmark(&home.0, 100);
    benchmark(&home.0, 300);
    pacing(&home.0, 200_000);
    let dir = home.0.join("benchmarks");
    let mut b = Browser::new(dir.clone());
    wait(&mut b);
    let key = |b: &mut Browser, k| b.input(Action::Buttons(k));
    assert_eq!(b.page().rows.len(), 3);
    assert_eq!(key(&mut b, R), Some(Request::Section { next: true }));
    assert_eq!(key(&mut b, L), Some(Request::Section { next: false }));

    // Tag the oldest run, then find it through its own filter.
    key(&mut b, DOWN);
    key(&mut b, DOWN);
    key(&mut b, A);
    b.input(Action::Focus(2));
    assert!(matches!(key(&mut b, A), Some(Request::Keyboard { .. })));
    b.text(Some("Docked".into()));
    b.input(Action::Focus(1));
    key(&mut b, A);
    b.text(None);
    assert_eq!(b.page().title, "Benchmark");
    key(&mut b, A);
    b.text(Some("Living room".into()));
    assert_eq!(b.page().title, "Living room");
    key(&mut b, B);
    key(&mut b, LEFT);
    let page = b.page();
    assert_eq!(page.tabs[page.tab], "Docked");
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].label, "Living room");

    // Nothing is deleted until the second, separate answer.
    key(&mut b, A);
    b.input(Action::Activate(3));
    assert!(b
        .page()
        .confirmation
        .unwrap()
        .message
        .contains("Living room"));
    for refuse in [Action::Back, Action::Buttons(B), Action::Buttons(PLUS)] {
        b.input(refuse);
        assert!(b.page().confirmation.is_none());
        assert!(dir.join("benchmark_100.json").exists());
        b.input(Action::Activate(3));
    }
    b.input(Action::Confirm);
    let page = b.page();
    assert_eq!((page.rows.len(), page.tabs.len()), (2, 3));
    assert!(page.footer.contains("Run deleted"));
    assert_eq!(
        names(&dir),
        [
            "benchmark_300.csv",
            "benchmark_300.json",
            "library.json",
            "pacing_200000.json"
        ]
    );

    // Both kinds open and stop at the last line of each tab.
    for (row, tabs) in [(0, 0), (1, 5)] {
        b.input(Action::Activate(row));
        b.input(Action::Activate(0));
        wait(&mut b);
        assert!(b.drawn_over());
        assert_eq!(b.page().tabs.len(), tabs);
        for _ in 0..tabs.max(1) {
            for _ in 0..80 {
                key(&mut b, DOWN);
            }
            let end = b.page().scrolled();
            assert!(end > 300);
            key(&mut b, ZR);
            assert_eq!(b.page().scrolled(), end);
            key(&mut b, UP);
            assert!(b.page().scrolled() < end);
            for _ in 0..30 {
                key(&mut b, ZL);
            }
            assert_eq!(b.page().scrolled(), 0);
            key(&mut b, R);
        }
        key(&mut b, B);
        key(&mut b, B);
    }
    // A damaged file explains itself and can still be deleted.
    fs::write(dir.join("pacing_200000.json"), "{").unwrap();
    b.input(Action::Activate(1));
    b.input(Action::Activate(0));
    wait(&mut b);
    assert!(!b.drawn_over());
    assert!(b.page().footer.contains("damaged"));
    assert_eq!(key(&mut b, B), None);
    assert_eq!(key(&mut b, B), Some(Request::Close));
}

#[test]
fn the_sheet_stays_inside_its_area_at_both_sizes() {
    let home = Folder::new("library-clip");
    benchmark(&home.0, 100);
    let dir = home.0.join("benchmarks");
    let run = library::list(&dir).unwrap().runs.remove(0);
    let page = library::open(&dir, &run).ok().unwrap();
    let area = Area::PANEL;
    let max = area.max_scroll(&page);
    assert!(max > 500);
    for mode in [Mode::Handheld, Mode::Docked] {
        let (w, h) = mode.dimensions();
        let mut labels = Labels::default();
        let mut last = Vec::new();
        for scroll in [0, 1, max / 2, max, max + 500] {
            let mut frame = Frame::new(mode);
            area.draw(
                &mut frame,
                &mut labels,
                super::chart::Ink::PANEL,
                &page,
                scroll,
            );
            let scale = |v: usize| v * h / 720;
            let blank = Frame::new(mode);
            let pixels = frame
                .rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .zip(blank.rgba().as_chunks::<4>().0);
            for (i, (px, blank)) in pixels.enumerate() {
                let (x, y) = (i % w, i / w);
                let inside = (scale(area.x)..scale(area.x + area.width + 16)).contains(&x)
                    && (scale(area.top)..scale(area.bottom)).contains(&y);
                assert!(inside || px == blank, "{x},{y} at {scroll}");
            }
            if scroll > max {
                assert!(last == frame.rgba(), "scrolled past the end");
            }
            last = frame.rgba().to_vec();
        }
    }
}

#[test]
fn a_late_reader_never_replaces_the_run_on_screen() {
    let home = Folder::new("library-late");
    benchmark(&home.0, 100);
    benchmark(&home.0, 200);
    let mut b = Browser::new(home.0.join("benchmarks"));
    wait(&mut b);
    b.input(Action::Activate(0));
    b.input(Action::Activate(0));
    b.input(Action::Back);
    b.input(Action::Activate(1));
    let page = b.page();
    let saved_as = |page: &artemis_display::Page| {
        let row = page.rows.iter().find(|r| r.label == "Saved as").unwrap();
        row.detail.clone()
    };
    assert_eq!(saved_as(&page), "benchmark_100");
    assert_eq!(page.rows[0].detail, "");
    wait(&mut b);
    assert!(!b.drawn_over());
    assert_eq!(saved_as(&b.page()), "benchmark_100");

    // Choosing another run while the first is still read opens that one.
    b.input(Action::Back);
    b.input(Action::Activate(0));
    b.input(Action::Activate(0));
    b.input(Action::Back);
    b.input(Action::Activate(1));
    b.input(Action::Activate(0));
    wait(&mut b);
    if !b.drawn_over() {
        wait(&mut b);
    }
    assert!(b.drawn_over());
    b.input(Action::Back);
    assert_eq!(saved_as(&b.page()), "benchmark_100");
}

/// Real pages for review. Copies the saved runs in ARIA_BENCHMARK_FILES first,
/// so the originals are only ever read.
#[test]
fn benchmark_library_previews() {
    let Some(out) = std::env::var_os("ARIA_TEST_PREVIEWS").map(PathBuf::from) else {
        return;
    };
    let home = Folder::new("library-previews");
    let dir = home.0.join("benchmarks");
    if let Some(files) = std::env::var_os("ARIA_BENCHMARK_FILES") {
        fs::create_dir(&dir).unwrap();
        for file in fs::read_dir(files).unwrap() {
            let path = file.unwrap().path();
            fs::copy(&path, dir.join(path.file_name().unwrap())).unwrap();
        }
    } else {
        benchmark(&home.0, 1_700_000_000);
        pacing(&home.0, 1_700_000_500_000);
    }
    let mut b = Browser::new(dir);
    wait(&mut b);
    let mut renderer = Renderer::default();
    let mut labels = Labels::default();
    let mut shot = |b: &Browser, name: &str| {
        for mode in [Mode::Handheld, Mode::Docked] {
            let page = b.page();
            let mut frame = Frame::new(mode);
            renderer.draw(&mut frame, &page);
            b.draw(&mut frame, &mut labels, &page);
            let name = format!("library-{name}-{}.png", mode.dimensions().1);
            let mut file = std::io::BufWriter::new(fs::File::create(out.join(name)).unwrap());
            frame.write_png(&mut file).unwrap();
            file.flush().unwrap();
        }
    };
    b.input(Action::Activate(0));
    b.input(Action::Activate(1));
    b.text(Some("Living room, after router move".into()));
    b.input(Action::Activate(2));
    b.text(Some("docked, 5 GHz".into()));
    b.input(Action::Back);
    shot(&b, "list");
    for row in 0..b.page().rows.len().min(3) {
        b.input(Action::Activate(row));
        if row == 0 {
            shot(&b, "run");
            b.input(Action::Activate(3));
            shot(&b, "delete");
            b.input(Action::Back);
        }
        b.input(Action::Activate(0));
        wait(&mut b);
        for theme in [
            artemis_display::Theme::AriaDark,
            artemis_display::Theme::Pink,
        ] {
            b.theme = theme;
            shot(&b, &format!("results-{row}-{theme:?}"));
        }
        b.theme = Default::default();
        for part in 1..5 {
            for _ in 0..6 {
                b.input(Action::Buttons(DOWN));
            }
            shot(&b, &format!("results-{row}-part{part}"));
        }
        if !b.page().tabs.is_empty() {
            b.input(Action::Buttons(R));
            shot(&b, &format!("results-{row}-mode"));
        }
        b.input(Action::Back);
        b.input(Action::Back);
    }
}
