// Exercise the real HUD invalidation and crop decisions without a GPU.
#[test]
#[ignore = "set ARTEMIS_HUD_CAPTURE to a Compare 4 JSON file"]
fn compare_upload_profile() {
    use artemis_settings::PacingPreset;
    let path = std::env::var_os("ARTEMIS_HUD_CAPTURE").unwrap();
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let columns = data["presented_columns"].as_array().unwrap();
    let field = |name| columns.iter().position(|c| c == name).unwrap();
    let selected = field("selected_us");
    let menu_open = field("menu_open");
    let presented = field("presented_us");
    for (index, run) in data["runs"].as_array().unwrap().iter().enumerate() {
        let frames = run["presented"].as_array().unwrap();
        let start = frames[0][selected].as_u64().unwrap();
        for (label, banner, action) in [
            ("banner", true, None),
            ("fps", false, Some(Action::ShowFps)),
            ("both", true, Some(Action::ShowFps)),
            ("debug+banner", true, Some(Action::Debug)),
        ] {
            let mut overlay = menu();
            if let Some(action) = action {
                overlay.activate(action);
            }
            overlay.back();
            let mut hud = Hud::default();
            let mut metrics = Metrics::default();
            let mut next = 0;
            let mut uploads = 0;
            let mut full = 0;
            let mut bytes = 0u64;
            let mut surface = 0;
            let mut blended = 0u64;
            for frame in frames {
                assert_eq!(frame[menu_open], 0);
                let ms = (frame[selected].as_u64().unwrap() - start) / 1000;
                // Idealized 4 Hz sampling. Hold the last count during a stall.
                while next <= ms {
                    let at = start + next * 1000;
                    metrics.presented =
                        frames.partition_point(|r| r[presented].as_u64().unwrap() <= at) as u64;
                    hud.observe(next, &metrics);
                    next += 250;
                }
                if banner {
                    let seconds = 30u64.saturating_sub(ms / 1000);
                    overlay.comparison_status = ComparisonStatus::Running {
                        index: index + 1,
                        preset: PacingPreset::ALL[index],
                        warmup: false,
                        seconds,
                        remaining: seconds + (3 - index) as u64 * 35,
                    };
                }
                if hud.update_video(Mode::Handheld, &overlay, 0, true) {
                    let crop = hud.standalone_region();
                    let [_, _, w, h] = crop.unwrap_or([0, 0, 1280, 720]);
                    assert!(hud.draw(None).is_some());
                    uploads += 1;
                    full += usize::from(crop.is_none());
                    surface = u64::from(w) * u64::from(h);
                    bytes += surface * 4;
                }
                blended += surface;
            }
            println!(
                "{} {label} frames={} uploads={uploads} full={full} bytes={bytes} blended_pixels={blended}",
                run["preset"], frames.len()
            );
        }
    }
}
