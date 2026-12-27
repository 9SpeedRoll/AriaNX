// Exercise the real HUD invalidation and crop decisions without a GPU.
fn copy_dashboard(src: &[u8], dst: &mut [u8], w: usize) {
    let scale = |v: usize| v * w / 1280;
    for y in scale(34)..scale(686) {
        let row = (y * w + scale(570)) * 4..(y * w + scale(1244)) * 4;
        dst[row.clone()].copy_from_slice(&src[row]);
    }
}

// Mirrors dashboard.h. A stray translucent pixel or decoration in a gutter
// would make skipping the covered video or dimming the gutters incorrect.
pub(crate) fn check_dashboard_canvas(frame: &Frame) {
    let (w, _) = frame.mode().dimensions();
    let scale = |v: usize| v * w / 1280;
    for (y, row) in frame.rgba().chunks_exact(w * 4).enumerate() {
        for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
            if (scale(34)..scale(686)).contains(&y)
                && ((scale(36)..scale(546)).contains(&x) || (scale(570)..scale(1244)).contains(&x))
            {
                assert_eq!(p[3], 255, "translucent panel at {x}, {y}");
            } else {
                assert_eq!(*p, [0, 0, 0, 160], "unexpected extra content at {x}, {y}");
            }
        }
    }
}

#[test]
fn opaque_dashboard_preserves_gutters_and_invalidates_each_cached_surface() {
    use artemis_display::Theme::*;
    let overlay = menu();
    let mut hud = Hud::default();
    let mut layer = crate::layer::Layer::default();
    let mut revision = 0;
    let mut tick = 0;
    for mode in [Mode::Handheld, Mode::Docked] {
        let (w, h) = mode.dimensions();
        let mut textures = [vec![0; w * h * 4], vec![0; w * h * 4]];
        let mut keys = [0; 2];
        for theme in [AriaDark, AriaLight, SwitchDark, BorealisGrey, Pink] {
            for (i, selected) in [23, 23, 23, 23, 1, 1].into_iter().enumerate() {
                tick += 250;
                hud.observe(tick, &Metrics::default());
                assert!(hud.update(mode, &overlay, 0));
                let mut page = dashboard_page(i, selected);
                page.theme = theme;
                page.tabs = vec![
                    "Quick".into(),
                    "Options".into(),
                    "Display".into(),
                    "Performance".into(),
                ];
                page.tab = 3;
                layer.update(mode, Some(page));
                let (frame, key) = hud.draw_upload(&mut layer);
                let frame = frame.unwrap();
                assert_ne!(key, 0);
                if i == 0 || selected == 1 {
                    assert_ne!(key, revision);
                } else {
                    assert_eq!(key, revision);
                }
                revision = key;
                if i == 0 {
                    check_dashboard_canvas(frame);
                }
                let slot = i % 2;
                if keys[slot] == key {
                    copy_dashboard(frame.rgba(), &mut textures[slot], w);
                    assert!(textures[slot] == frame.rgba());
                } else {
                    textures[slot].copy_from_slice(frame.rgba());
                    keys[slot] = key;
                }
            }
        }
    }
}

#[test]
#[ignore = "populated dashboard CPU paint and memory copy, run alone in release mode"]
fn dashboard_transfer_cost() {
    use artemis_playback::telemetry::Transport;
    use std::{
        hint::black_box,
        time::{Duration, Instant},
    };
    for mode in [Mode::Handheld, Mode::Docked] {
        let overlay = menu();
        let full = std::env::var_os("ARTEMIS_HUD_FULL_COPY").is_some();
        let mut keys = [0; 2];
        let mut hud = Hud::default();
        let mut layer = crate::layer::Layer::default();
        let mut metrics = Metrics::default();
        metrics.snapshot.pipeline.first_present = Some(Duration::ZERO);
        let (w, h) = mode.dimensions();
        // Two reusable host buffers model the bytes moved. Neither models
        // graphics memory, a surface retirement, nor the native GPU blit.
        let mut surfaces = [vec![0u8; w * h * 4], vec![0u8; w * h * 4]];
        let mut readings = Vec::with_capacity(240);
        for i in 1..=272_u64 {
            let first = (i - 1) * 15;
            let t = Duration::from_micros;
            for n in first + 1..=first + 15 {
                let at = t(n * 1_000_000 / 60);
                let submitted = at - t(4000 + n * 73 % 3800);
                hud.fresh(
                    at,
                    Some(Transport {
                        submitted,
                        receive_us: 5000,
                        enqueue_us: 5600,
                        host_latency_tenths_ms: 32,
                        ..Default::default()
                    }),
                    Some(4),
                    [1200, 10, 50],
                    [submitted + t(150), submitted + t(3400), at - t(360)],
                );
            }
            metrics.sampled_at = Duration::from_millis(i * 250);
            metrics.presented = first + 15;
            metrics.received = first + 15;
            metrics.decoded = first + 15;
            hud.observe(i * 250, &metrics);
            hud.loss.observe(i * 250, [450, 380, 385, 4, 1, 460, 10]);
            let page = dashboard_page(i as usize, 23);
            if i > 1 {
                assert_eq!(
                    hud.dashboard_refresh(
                        &overlay,
                        &layer,
                        Some(&page),
                        Duration::from_millis(16),
                        true,
                        false
                    ),
                    DashboardRefresh::AfterPresent
                );
            }
            let start = Instant::now();
            layer.update(mode, Some(page));
            assert!(hud.update_video(mode, &overlay, 0, true));
            let (frame, key) = hud.draw_upload(&mut layer);
            let src = frame.unwrap().rgba();
            let drawn = Instant::now();
            let slot = i as usize % 2;
            let out = &mut surfaces[slot];
            if !full && key != 0 && keys[slot] == key {
                copy_dashboard(black_box(src), out, w);
            } else {
                out.copy_from_slice(black_box(src));
                keys[slot] = key;
                assert!(i <= 2 || full);
            }
            black_box(out);
            let done = Instant::now();
            if i > 32 {
                readings.push(((drawn - start).as_nanos(), (done - drawn).as_nanos()));
            }
        }
        for (paint, copy) in readings {
            println!("dashboard_ns {w} {paint} {copy}");
        }
    }
}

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
