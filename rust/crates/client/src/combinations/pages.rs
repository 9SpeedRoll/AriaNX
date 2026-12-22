use super::{Case, MEASURE, WARMUP};
use artemis_display::{Page, Row};

pub(super) fn value(label: &str, detail: impl ToString) -> Row {
    Row {
        detail: detail.to_string(),
        ..Row::new(label)
    }
}

pub(super) fn info(label: &str, detail: impl ToString) -> Row {
    Row {
        disabled: true,
        ..value(label, detail)
    }
}

pub(super) fn setup(app: &str, nx: bool, fps: i32, remember: bool) -> Page {
    let count = Case::count(nx);
    let seconds = u64::from(count) * (WARMUP + MEASURE).as_secs();
    Page::rows(
        "Combination Test",
        [
            value("Start test", format!("{count} runs")),
            value("Application", app),
            value("Save as test default", if remember { "Yes" } else { "No" }),
            info(
                "Test time",
                format!("{} min {} s + cleanup", seconds / 60, seconds % 60),
            ),
            info(
                "Each run",
                format!(
                    "{} s incl. setup, up to {} s sample",
                    (WARMUP + MEASURE).as_secs(),
                    MEASURE.as_secs()
                ),
            ),
            info("Test playback", format!("{fps} FPS, Smooth, 3 frames")),
            info(
                "Adaptive socket buffer",
                if nx {
                    "Test both modes"
                } else {
                    "Off (no NX peer)"
                },
            ),
        ],
    )
}

pub(super) fn progress(i: u8, nx: bool, attempt: u32, app: &str) -> Page {
    let case = Case::at(i, nx);
    let t = case.tuning();
    let on = |v| if v { "On" } else { "Off" };
    let mut page = Page::rows(
        format!("Combination Test  /  Run {} of {}", i + 1, Case::count(nx)),
        [
            info(
                if attempt > 1 {
                    "Retrying"
                } else {
                    "Connecting"
                },
                app,
            ),
            info("Jitter smoothing", on(t.jitter_buffer)),
            info("Spike protection", on(t.spike_buffer)),
            info("Gradual buffer release", on(t.gradual_release)),
            info("Preallocate frame queue", on(t.preallocate_frames)),
        ],
    );
    if nx {
        page.rows
            .push(info("Adaptive socket buffer", on(case.socket())));
    }
    page.footer = "B  Stop".into();
    page
}

#[test]
fn test_pages() {
    let setup = setup("Desktop", true, 60, false);
    assert_eq!(setup.rows.iter().take_while(|r| !r.disabled).count(), 3);
    assert_eq!(setup.rows[0].detail, "32 runs");
    assert_eq!(progress(0, false, 1, "Desktop").rows.len(), 5);
    let progress = progress(1, true, 2, "Desktop");
    assert_eq!(progress.rows[5].detail, "On");
    assert!(progress.rows.iter().all(|r| r.disabled));
    if let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") {
        use artemis_display::{Frame, Mode, Renderer};
        use std::io::Write;
        let mut renderer = Renderer::default();
        for (name, mut page) in [("setup", setup), ("progress", progress)] {
            for (theme, mode) in [
                ("default", Mode::Handheld),
                ("dark", Mode::Docked),
                ("grey", Mode::Handheld),
            ] {
                page.switch_dark = theme == "dark";
                page.borealis_grey = theme == "grey";
                let mut f = Frame::new(mode);
                renderer.draw(&mut f, &page);
                let (w, h) = mode.dimensions();
                let path = std::path::Path::new(&dir).join(format!("{name}-{theme}.ppm"));
                let mut out = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
                writeln!(out, "P6\n{w} {h}\n255").unwrap();
                for pixel in f.rgba().chunks_exact(4) {
                    out.write_all(&pixel[..3]).unwrap();
                }
            }
        }
    }
}
