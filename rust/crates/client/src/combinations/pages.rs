use super::{Run, Scope, MEASURE, WARMUP};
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

pub(super) fn setup(app: &str, nx: bool, fps: i32, remember: bool, scope: Scope) -> Page {
    let count = scope.cases(nx).len() as u8;
    let seconds = u64::from(count) * (WARMUP + MEASURE).as_secs();
    Page::rows(
        "Combination Test",
        [
            value("Start test", format!("{count} runs")),
            value("Application", app),
            value("Frame pacing", scope.label()),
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
            info(
                "Test playback",
                format!(
                    "{fps} FPS, 3 frames, {}",
                    if nx {
                        "Mesh Network VPN"
                    } else {
                        "socket tuning off"
                    }
                ),
            ),
        ],
    )
}

pub(super) fn progress(i: u8, count: u8, run: &Run, app: &str) -> Page {
    let case = run.case;
    let t = case.tuning();
    let active = case.active(run.preset).tuning();
    let on = |v| if v { "On" } else { "Off" };
    let state = |requested: bool, enabled: bool| {
        if requested && !enabled {
            "On (inactive)"
        } else {
            on(requested)
        }
    };
    let attempt = run.attempt;
    let mut page = Page::rows(
        format!("Combination Test  /  Run {} of {}", i + 1, count),
        [
            info(
                if attempt > 1 {
                    "Retrying"
                } else {
                    "Connecting"
                },
                app,
            ),
            info("Frame pacing", run.preset.label()),
            info(
                "Jitter smoothing",
                state(t.jitter_buffer, active.jitter_buffer),
            ),
            info(
                "Spike protection",
                state(t.spike_buffer, active.spike_buffer),
            ),
            info(
                "Gradual buffer release",
                state(t.gradual_release, active.gradual_release),
            ),
            info("Preallocate frame queue", on(t.preallocate_frames)),
        ],
    );
    if run.nx {
        page.rows
            .push(info("Adaptive socket buffer", on(case.socket())));
    }
    page.footer = "B  Stop".into();
    page
}

#[test]
fn test_pages() {
    let setup = setup("Desktop", true, 60, false, Scope::Distinct);
    assert_eq!(setup.rows.iter().take_while(|r| !r.disabled).count(), 4);
    assert_eq!(setup.rows[0].detail, "40 runs");
    let mut p = artemis_settings::Profile::default();
    p.set_pacing_preset(artemis_settings::PacingPreset::Extreme);
    let run = Run::new(super::Case(31), true, &p);
    let progress = progress(84, 128, &run, "Desktop");
    assert_eq!(progress.rows[1].detail, "Extreme");
    assert_eq!(progress.rows[2].detail, "On (inactive)");
    assert_eq!(progress.rows[6].detail, "On");
    assert!(progress.rows.iter().all(|r| r.disabled));
    if let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") {
        use artemis_display::{Frame, Mode, Renderer};
        use artemis_settings::Theme;
        use std::io::Write;
        let mut renderer = Renderer::default();
        for (name, mut page) in [("setup", setup), ("progress", progress)] {
            for (name_suffix, theme, mode) in [
                ("default", Theme::AriaDark, Mode::Handheld),
                ("aria-light", Theme::AriaLight, Mode::Docked),
                ("pink", Theme::Pink, Mode::Handheld),
                ("grey", Theme::BorealisGrey, Mode::Handheld),
                ("dark", Theme::SwitchDark, Mode::Docked),
            ] {
                page.theme = theme;
                let mut f = Frame::new(mode);
                renderer.draw(&mut f, &page);
                let (w, h) = mode.dimensions();
                let path = std::path::Path::new(&dir).join(format!("{name}-{name_suffix}.ppm"));
                let mut out = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
                writeln!(out, "P6\n{w} {h}\n255").unwrap();
                for pixel in f.rgba().as_chunks::<4>().0.iter() {
                    out.write_all(&pixel[..3]).unwrap();
                }
            }
        }
    }
}
