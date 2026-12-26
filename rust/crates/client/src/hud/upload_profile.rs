// Exercise the real HUD invalidation and crop decisions without a GPU.
fn dashboard_page(reading: usize, selection: usize) -> artemis_display::Page {
    let mut page =
        artemis_display::Page::rows("Performance", (0..24).map(|n| format!("Reading {n}")));
    page.layout = artemis_display::Layout::Overlay;
    page.rows[0].disabled = true;
    page.rows[0].detail = format!("{reading} ms");
    page.selected = selection;
    page
}

#[test]
fn live_dashboard_matches_full_redraw_on_scroll_resize_and_panel_changes() {
    let overlay = menu();
    let mut hud = Hud::default();
    let mut layer = crate::layer::Layer::default();
    let mut reference = crate::layer::Layer::default();
    let mut t = 0;
    for mode in [Mode::Handheld, Mode::Docked] {
        for (step, selected) in [23, 23, 23, 23, 1, 1, 2, 23].into_iter().enumerate() {
            hud.cpu_line = (step == 2).then(|| "CPU: 1020 MHz".into());
            let mut metrics = Metrics::default();
            metrics.snapshot.render.rendered_fps = (60 - step) as f64;
            hud.observe(t, &metrics);
            t += 250;
            assert!(hud.update(mode, &overlay, 0));
            let page = dashboard_page(step, selected);
            assert_eq!(page.visible_rows().contains(&0), selected < 3);
            layer.update(mode, Some(page));
            reference.update(mode, Some(dashboard_page(step, selected)));
            let result = hud.draw_layer(&mut layer).unwrap().rgba().to_vec();
            let expected = hud.draw(reference.draw()).unwrap().rgba();
            assert!(result == expected, "dashboard mismatch at step {step}");
        }
        layer.reset();
        assert!(hud.draw_layer(&mut layer).is_none());
    }
}

#[test]
#[ignore = "Windows CPU dashboard paint, run alone in release mode"]
fn dashboard_paint_cost() {
    use std::time::Instant;
    let overlay = menu();
    let mut hud = Hud::default();
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut full = crate::layer::Layer::default();
        let mut cached = crate::layer::Layer::default();
        let mut samples = [vec![], vec![]];
        for i in 0..264 {
            hud.observe(i as u64 * 250, &Metrics::default());
            hud.update(mode, &overlay, 0);
            for j in [i % 2, 1 - i % 2] {
                let page = dashboard_page(i, 23);
                let start = Instant::now();
                let f = if j == 0 {
                    full.update(mode, Some(page));
                    hud.draw(full.draw())
                } else {
                    cached.update(mode, Some(page));
                    hud.draw_layer(&mut cached)
                };
                std::hint::black_box(f.unwrap().rgba());
                if i >= 24 {
                    samples[j].push(start.elapsed().as_secs_f64() * 1000.);
                }
            }
        }
        for (name, group) in ["full", "cached"].into_iter().zip(samples) {
            let d = artemis_benchmark::Distribution::summarize(group);
            println!("{mode:?} {name} mean/p99 ms {:.4}/{:.4}", d.mean, d.p99);
        }
    }
}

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
