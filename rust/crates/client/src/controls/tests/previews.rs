use super::*;
use crate::{hud::Hud, layer::Layer};
use artemis_playback::telemetry::{
    DeviceReadings, FrameStamp, Metrics, NetworkReadings, RoundTrip, Transport,
};
use display::{Frame, Mode};

#[test]
fn recording_dashboard_defers_only_passive_ticks_and_keeps_uploads_separate() {
    use crate::hud::DashboardRefresh::*;
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut settings = Settings::default();
        settings.global.show_performance_tab = true;
        let mut r = Rig::new(settings);
        r.menu.model.caps.benchmark_export = true;
        r.open();
        r.benchmark();
        let mut hud = Hud::default();
        let mut layer = Layer::default();
        let mut sample = Metrics::default();
        sample.snapshot.pipeline.first_present = Some(Duration::ZERO);
        r.activate(Action::StartBenchmark);
        for tick in 0..=4 {
            let now = 250 * tick;
            sample.presented = 15 * tick;
            sample.snapshot.decode.host_fps = 60.0 - tick as f64 / 10.0;
            r.menu
                .observe_dashboard(now, &sample.snapshot, &Default::default());
            hud.observe(now, &sample);
            let page = r.menu.page().unwrap();
            let trace = r.menu.trace_pump();
            assert!(trace.is_some() && r.menu.passive_recording());
            let plan = |fresh, ms| {
                hud.dashboard_refresh(
                    r.menu.overlay(),
                    &layer,
                    Some(&page),
                    [Duration::from_millis(ms); 2],
                    fresh,
                    trace.is_some() && r.menu.drain_active(),
                )
            };
            if tick == 0 {
                assert_eq!(plan(true, 16), Immediate);
            } else {
                assert_eq!(plan(false, 16), WaitForVideo);
                assert_eq!(plan(true, 100), Immediate);
                assert_eq!(plan(true, 16), AfterPresent);
                let returned = (now * 1000) as i64;
                r.menu.capture_present(
                    [tick as i64, 0, 0, 0, returned, 0, 0, 0, 1],
                    None,
                    true,
                    None,
                    None,
                    &Default::default(),
                );
                r.menu.capture_dashboard_refresh(
                    returned,
                    Duration::from_micros(3300),
                    Duration::from_micros(700),
                );
            }
            layer.update(mode, Some(page));
            assert!(hud.update_video(mode, r.menu.overlay(), 0, true));
            // Visible telemetry can invalidate the left panel even though
            // timing allows deferral. Compare every pixel to a cold repaint.
            let mut cold = Layer::default();
            cold.update(mode, r.menu.page());
            let reference = hud.draw(cold.draw()).unwrap().rgba().to_vec();
            let (canvas, key) = hud.draw_upload(&mut layer);
            assert!(key.is_some());
            assert!(canvas.unwrap().rgba() == reference);
        }
        // A stale return must never charge the most recently stored row.
        r.menu
            .capture_dashboard_refresh(750_000, Duration::ZERO, Duration::ZERO);
        r.now = 1100;
        r.activate(Action::StopBenchmark);
        let (trace, report) = r.menu.capture.frozen.as_ref().unwrap();
        let mut bytes = br#"{"test":true"#.to_vec();
        trace.write_run(&mut bytes, report).unwrap();
        bytes.push(b'}');
        let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(data["dashboard_after_present_dropped_rows"], 1);
        assert_eq!(data["dashboard_after_present"].as_array().unwrap().len(), 4);
        for i in 0..4 {
            assert_eq!(
                data["dashboard_after_present"][i],
                serde_json::json!([i, 3300, 700])
            );
            assert_eq!(data["graphics"][i][1], -1);
            assert_eq!(data["presented"][i][4], (i + 1) * 250_000);
        }
    }
}

#[test]
fn extreme_picker_and_reconnect_previews() {
    let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
        return;
    };
    let mut renderer = display::Renderer::default();
    let mut picker = sweep::Launch::page();
    picker.selected = 4;
    let reconnect = sweep::Launch::ExtremeResume(sweep::ExtremeRun {
        low_latency: true,
        number: 2,
        total: 4,
        control: true,
        seconds: 720,
    })
    .countdown(Duration::ZERO)
    .unwrap();
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut frame = Frame::new(mode);
        for (name, page) in [("picker", &picker), ("reconnect", &reconnect)] {
            renderer.draw(&mut frame, page);
            let path = std::path::Path::new(&dir)
                .join(format!("extreme-{name}-{}.png", mode.dimensions().1));
            frame
                .write_png(std::io::BufWriter::new(
                    std::fs::File::create(path).unwrap(),
                ))
                .unwrap();
        }
    }
}

// A synthetic video frame in the palette of the preview library's sunset covers.
// No captured gameplay, saved hosts or actual benchmark samples go into the gallery.
fn twilight(mode: Mode) -> Frame {
    let mut frame = Frame::new(mode);
    let mix = |a: [u8; 3], b: [u8; 3], t: f32| {
        std::array::from_fn::<_, 3, _>(|i| {
            (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t.clamp(0., 1.)) as u8
        })
    };
    for j in 0..360 {
        let row = j as f32;
        let water = (row - 210.).max(0.);
        let y = row - 2. * water;
        let ripple = (row * 7.31).sin() * (water * 0.06 + 1.);
        for i in 0..640 {
            let x = i as f32;
            let dx = x - 364.;
            let mut c = if y < 120. {
                mix([26, 21, 67], [163, 99, 194], y / 120.)
            } else {
                mix([163, 99, 194], [255, 151, 120], (y - 120.) / 64.)
            };
            let d = dx.hypot(y - 142.);
            c = mix(c, [255, 182, 117], 1. - d / 135.);
            if d < 46. {
                c = [255, 237, 179];
            } else if y < 100. && (i * 577 + j * 113 + i * j * 17) % 1511 == 0 {
                c = [235, 211, 242];
            }
            for (k, color) in [[164, 92, 155], [98, 65, 137], [48, 39, 94], [24, 24, 63]]
                .into_iter()
                .enumerate()
            {
                let z = x + 81. * k as f32;
                let ridge = 181. + 17. * k as f32 - dx.abs() * 0.21
                    + 21. * (z * 0.028).sin()
                    + 8. * (z * 0.095).cos()
                    + 3. * (z * 0.29).sin()
                    + (z * 1.27).cos();
                if y >= ridge {
                    c = color;
                }
            }
            if water > 0. {
                c = mix(c, [40, 32, 84], 0.22 + water / 190.);
                if (dx + ripple * 3.).abs() < 44. - water * 0.24 + ripple * 2.
                    && (water * 3.64 + x * 0.043).cos() > -0.3 + water / 120.
                {
                    c = mix([255, 228, 159], [240, 110, 150], water / 120.);
                } else if (x * 0.12 + ripple * 81.).cos() > 0.94 {
                    c = mix(c, [210, 149, 239], 0.13);
                }
            }
            if row > 340. - (x - 340.).abs() * 0.31 + 5. * (x * 0.07).cos() {
                c = [14, 15, 44];
            }
            frame.fill_rect([2 * i, 2 * j, 2, 2], [c[0], c[1], c[2], 255]);
        }
    }
    for (x, height) in [
        (4usize, 278),
        (80, 342),
        (175, 216),
        (239, 135),
        (1112, 202),
        (1210, 324),
    ] {
        for y in 0..height {
            let w = 1 + (y + y % (height / 8) * 4) / 7;
            frame.fill_rect(
                [x.saturating_sub(w), 550 - height + y, 2 * w, 1],
                [14, 15, 44, 255],
            );
        }
    }
    frame
}

#[test]
fn switch_overlay_previews() {
    let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
        return;
    };
    let mut settings = Settings::default();
    settings.global.show_performance_tab = true;
    settings.show_fps = true;
    settings.fps_position = Some(2);
    settings.stream.fps = 60;
    settings.stream.bitrate_kbps = 12500;
    let mut r = Rig::new(settings);
    r.menu.model.caps.benchmark_export = true;
    let mut hud = Hud::default();
    hud.usb_route = true;
    let mut m = Metrics {
        network: Some(NetworkReadings {
            round_trip: Some(RoundTrip {
                ms: 2,
                variance_ms: 1,
            }),
            ..Default::default()
        }),
        device: Some(DeviceReadings {
            operation_mode: bench::OperationMode::Handheld,
            battery_percent: Some(84),
            cpu_clock_hz: 1_020_000_000,
            gpu_clock_hz: 460_800_000,
            memory_clock_hz: 1_331_200_000,
            ..Default::default()
        }),
        host_latency_ms: Some(3.2),
        ..Default::default()
    };
    m.snapshot.decoded_video = Some(bench::DecodedVideo {
        width: 1280,
        height: 720,
        codec: "H.264",
    });
    m.snapshot.pipeline.first_present = Some(Duration::ZERO);
    m.snapshot.pipeline.decode.mean = 2.4;
    m.snapshot.pipeline.queue_wait.mean = 1.3;
    m.snapshot.pipeline.render.mean = 0.5;
    m.snapshot.pipeline.client_pipeline.mean = 4.2;
    m.snapshot.render.gpu.frames = 40;
    m.snapshot.render.gpu.mean_ms = 1.01;
    m.snapshot.decode.current.decoding_ms = 2.4;
    m.snapshot.decode.host_fps = 60.;
    m.snapshot.decode.video_mbps = 11.8;
    m.snapshot.queue_target = 2;
    hud.observe(0, &m);
    for n in 1..=480 {
        let elapsed = Duration::from_micros(n * 1_000_000 / 60 + n * 89 % 821);
        // Synthetic examples of decode, selection and pre-decode queue spikes.
        let pulse = |center, peak| peak * 6u64.saturating_sub(n.abs_diff(center)) / 6;
        let queue = 130 + n * 173 % 200 + pulse(431, 4900);
        let decode = 2220 + n * 317 % 390 + pulse(294, 4300);
        let wait = 750 + n * 61 % 920 + pulse(365, 8900);
        let render = 350 + n * 29 % 125;
        let unit = Transport {
            submitted: elapsed - Duration::from_micros(queue + decode + wait + render + 50),
            receive_us: 1000,
            enqueue_us: 1400,
            host_latency_tenths_ms: 32,
            ..Default::default()
        };
        hud.fresh(
            elapsed,
            Some(unit),
            Some(2),
            [300, 150, 50],
            [
                unit.submitted + Duration::from_micros(queue),
                unit.submitted + Duration::from_micros(queue + decode),
                elapsed - Duration::from_micros(render + 50),
            ],
        );
        if n % 15 == 0 {
            m.sampled_at = elapsed;
            m.last_presented = Some(FrameStamp {
                number: None,
                elapsed,
            });
            m.received = n;
            m.decoded = n;
            m.presented = n;
            m.bytes = n * 24583;
            hud.observe(n * 1000 / 60, &m);
        }
    }
    let mut layer = Layer::default();
    for name in ["mini", "dashboard", "test-my-stream"] {
        if name == "test-my-stream" {
            r.benchmark();
        } else if name == "dashboard" {
            r.open();
            r.menu.model.select_tab(Page::Performance);
            r.menu.set_video_codec(Some("H.264"));
            r.menu
                .observe_dashboard(8000, &m.snapshot, &m.device.unwrap().runtime());
        }
        layer.update(Mode::Handheld, r.menu.page());
        // Opening Test my stream only changes the menu side.
        let changed = hud.update(Mode::Handheld, r.menu.overlay(), 0);
        assert_eq!(changed, name != "test-my-stream");
        let mut video = twilight(Mode::Handheld);
        video.blend_layer(hud.draw_layer(&mut layer).unwrap());
        let path = std::path::Path::new(&dir).join(format!("{name}-720.png"));
        video
            .write_png(std::io::BufWriter::new(
                std::fs::File::create(path).unwrap(),
            ))
            .unwrap();
    }
}

// Deterministic 60 Hz returns and telemetry through the real Performance tab.
#[test]
fn performance_dashboard_previews() {
    let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
        return;
    };
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut settings = Settings::default();
        settings.global.show_performance_tab = true;
        settings.global.theme = artemis_settings::Theme::BorealisGrey;
        settings.stream.fps = 60;
        settings
            .stream
            .set_pacing_preset(artemis_settings::PacingPreset::LowLatency);
        settings.stream.bitrate_kbps = 12500;
        let mut r = Rig::new(settings);
        r.menu.enable_spacing_fallback();
        r.menu.offer_display_clock(true);
        r.menu.offer_frame_recovery();
        r.menu.model.caps.benchmark_export = true;
        let mut hud = Hud::default();
        let docked = mode == Mode::Docked;
        let mut m = Metrics {
            network: Some(NetworkReadings {
                round_trip: Some(RoundTrip {
                    ms: 4,
                    variance_ms: 1,
                }),
                ..Default::default()
            }),
            device: Some(DeviceReadings {
                operation_mode: if docked {
                    bench::OperationMode::Docked
                } else {
                    bench::OperationMode::Handheld
                },
                battery_percent: Some(84),
                cpu_clock_hz: 1_020_000_000,
                gpu_clock_hz: if docked { 768_000_000 } else { 460_800_000 },
                memory_clock_hz: if docked { 1_600_000_000 } else { 1_331_200_000 },
                link: bench::Link::Wifi(3),
                wifi_rssi_dbm: Some(-63),
                ..Default::default()
            }),
            host_latency_ms: Some(3.2),
            ..Default::default()
        };
        m.snapshot.decoded_video = Some(bench::DecodedVideo {
            width: 1280,
            height: 720,
            codec: "HEVC (H.265)",
        });
        m.snapshot.pipeline.first_present = Some(Duration::ZERO);
        m.snapshot.queue_target = 1;
        hud.observe(0, &m);
        // As in a stream, know the target rate before the first picture.
        hud.update(mode, r.menu.overlay(), 0);

        // Work in 60 Hz refresh slots. A hitch spends extra slots without a
        // fresh picture. (frame, extra slots, extra decode, extra wait us)
        const LAST: u64 = 900;
        let events = [
            (396, 1, 0, 15_900),     // one late selection
            (671, 10, 0, 0),         // Wi-Fi delivery stall
            (688, 1, 0, 0),          // one missing picture right after it
            (818, 2, 21_400, 9_700), // slow decode, then a missed refresh
        ];
        // Aperiodic jitter, repeatable on every run.
        let mix =
            |n: u64| (n.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (n * 0x5bd1_e995)) >> 23 & 0xffff;
        let mut slot = 0;
        let (mut previous, mut gaps) = (Duration::ZERO, vec![]);
        let (mut lost, mut tick) = (0, 0);
        // Mark a submission every 100 ms, as the renderer does. The wait moves
        // between three levels, with one spike and one second of no readings.
        let mut marked: Option<(u64, u64)> = None;
        let mut delay = crate::presentation_delay::PresentationDelay::new(60, 6000);
        let mut marked_at = 0;
        for n in 1..=LAST {
            let event = events.iter().find(|e| e.0 == n);
            let extra = event.map_or(0, |e| e.1);
            for _ in 0..=extra {
                slot += 1;
                // Sample before the next picture, including inside the stall.
                if slot % 15 == 0 {
                    tick += 1;
                    let now = slot * 1000 / 60;
                    m.sampled_at = Duration::from_millis(now);
                    m.received = n - 1;
                    m.decoded = n - 1 - if (795..840).contains(&slot) { 3 } else { 0 };
                    m.device.as_mut().unwrap().link =
                        bench::Link::Wifi(if (660..720).contains(&slot) { 2 } else { 3 });
                    m.device.as_mut().unwrap().wifi_rssi_dbm =
                        Some(if (660..720).contains(&slot) { -78 } else { -63 });
                    m.presented = m.decoded;
                    m.missing_frames = lost;
                    m.bytes = (n - 1) * 24_700;
                    hud.observe(now, &m);
                    // Clear RTP: data, parity repairs, unrepaired, total, lost.
                    let bad = (675..720).contains(&slot);
                    hud.loss.observe(now, {
                        let stray = u32::from(tick % 6 == 0);
                        let b = u32::from(bad);
                        [0, 0, 265, stray + 4 * b, 2 * b, 318, stray + 8 * b]
                    });
                }
            }
            if n == 688 {
                lost += 1;
            }
            let at = Duration::from_micros(slot * 1_000_000 / 60 + mix(n) % 1450);
            gaps.push((at - previous).as_micros() as u64);
            previous = at;
            let us = Duration::from_micros;
            let queue = 110 + n * 173 % 120;
            let decode = 3080 + mix(n + 7000) % 760 + event.map_or(0, |e| e.2);
            let wait = 1500 + mix(n + 9000) % 1700 + event.map_or(0, |e| e.3);
            let render = 380 + n * 29 % 140;
            let submitted = at - us(queue + decode + wait + render + 70);
            hud.fresh(
                at,
                Some(Transport {
                    number: n as i32,
                    submitted,
                    receive_us: 1000,
                    enqueue_us: 1580 + (n * 41 % 170) as u32 as u64,
                    host_latency_tenths_ms: (30 + n % 5) as u16,
                    ..Default::default()
                }),
                Some(4),
                [300, 150, 70],
                [
                    submitted + us(queue),
                    submitted + us(queue + decode),
                    submitted + us(queue + decode + wait),
                ],
            );
            m.last_presented = Some(FrameStamp {
                number: None,
                elapsed: at,
            });
            // The GPU retires a frame two pictures later.
            if let Some((frame, submit)) = marked.filter(|m| m.0 + 2 <= n) {
                let wait = match frame {
                    560..=640 => None,
                    740..=746 => Some(47_000),
                    _ => Some([300, 32_000, 16_100, 300, 31_600][(frame / 45 % 5) as usize]),
                };
                if let Some(wait) = wait {
                    let jitter = mix(frame) % 300;
                    let row = crate::presentation_delay::tests::row(
                        frame as i32,
                        submit,
                        0,
                        wait + jitter,
                    );
                    // History collected entirely before opening Performance.
                    hud.gpu_row(Some(&mut delay), false, &row);
                }
                marked = None;
            }
            let now = at.as_micros() as u64;
            delay.submitted(n as i32, now, now + 1000, submitted.as_micros() as u64);
            if marked.is_none() && now >= marked_at + 100_000 {
                marked = Some((n, now));
                marked_at = now;
            }
        }
        // Independent of the HUD's own arithmetic, to compare with the image.
        let last = &gaps[gaps.len() - 600..];
        let mut sorted = last.to_vec();
        sorted.sort_unstable();
        println!(
            "fixture: latest {} p99 {} max {} over25 {} mean {} low1 {:.1}",
            last[599],
            bench::Distribution::summarize(last.iter().map(|&v| v as f64)).p99,
            sorted[599],
            last.iter().filter(|&&g| g > 25_000).count(),
            last.iter().sum::<u64>() / 600,
            6e6 / sorted[594..].iter().sum::<u64>() as f64,
        );
        let mut layer = Layer::default();
        r.open();
        r.menu.model.select_tab(Page::Performance);
        r.menu.set_video_codec(Some("HEVC"));
        r.menu
            .observe_dashboard(slot * 1000 / 60, &m.snapshot, &m.device.unwrap().runtime());
        for (i, name) in ["performance", "usb", "tunnel", "ethernet", "missing"]
            .into_iter()
            .enumerate()
        {
            hud.usb_route = name == "usb";
            hud.route = match name {
                "usb" => Some("Aria Link | Direct USB".into()),
                "tunnel" => Some("Built-in TS | Peer relay | Tunnel RTT 3 ms".into()),
                _ => None,
            };
            hud.tailscale = (name == "tunnel").then_some(crate::hud::Tailscale::PeerRelay);
            hud.cpu_line = (name == "tunnel")
                .then(|| "CPU   Main 100%   Receive 100%   Decode 100%   Tunnel 100%".into());
            #[cfg(feature = "switch-display-sweep")]
            {
                hud.triple_buffer = Some(docked);
            }
            if name == "missing" {
                // Early frames without stage times, some without any age, and
                // a renderer that has not reported a GPU sample.
                hud.diagnostic_boundary();
                for n in 0..240 {
                    let at = m.sampled_at + Duration::from_micros(n * 16_667);
                    let unit = Transport {
                        submitted: at - Duration::from_micros(6000 + mix(n) % 3000),
                        ..Default::default()
                    };
                    let known = !(100..130).contains(&n);
                    let mark = if n < 100 { Duration::ZERO } else { at };
                    hud.fresh(at, known.then_some(unit), None, [0; 3], [mark; 3]);
                }
            }
            if i != 0 {
                m.sampled_at += Duration::from_millis(250);
                m.device.as_mut().unwrap().wifi_rssi_dbm = None;
                m.device.as_mut().unwrap().link = if name == "ethernet" {
                    bench::Link::Ethernet
                } else {
                    bench::Link::Wifi(3)
                };
                m.received += 15;
                m.decoded += 15;
                m.presented += 15;
                m.bytes += 15 * 24700;
                m.last_presented = Some(FrameStamp {
                    number: None,
                    elapsed: m.sampled_at,
                });
                hud.observe(m.sampled_at.as_millis() as u64, &m);
            }
            // One route also shows a picture queue that is stuck.
            let slow = name == "tunnel";
            // The Ethernet route also shows the fallback without GPU samples.
            hud.gpu_recent =
                (!matches!(name, "ethernet" | "missing")).then_some(crate::hud::GpuTime {
                    wait_us: if slow { 32_000 } else { 400 },
                    draw_us: 1000,
                    submit_us: 30,
                    present_us: 70,
                });
            r.menu.set_recovery(
                Some(if slow { "Delay detected" } else { "Watching" }),
                Some(0),
                None,
            );
            for view in ["hud", "simple", "mini"] {
                match view {
                    "mini" => {
                        r.activate(Action::ShowFps);
                        r.press(B);
                    }
                    _ => r.activate(Action::StatsDetail),
                }
                layer.update(mode, r.menu.page());
                assert!(hud.update(mode, r.menu.overlay(), 0));
                let mut video = twilight(mode);
                video.blend_layer(hud.draw_layer(&mut layer).unwrap());
                let name = format!("{view}-{name}-{}.png", mode.dimensions().1);
                video
                    .write_png(std::io::BufWriter::new(
                        std::fs::File::create(std::path::Path::new(&dir).join(name)).unwrap(),
                    ))
                    .unwrap();
            }
            r.reopen(Page::Performance);
            r.activate(Action::ShowFps);
        }
    }
}

#[test]
fn menu_page_previews() {
    let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
        return;
    };
    let mut settings = Settings::default();
    settings.stream.pointer_mode = artemis_settings::PointerMode::Multitouch;
    let mut r = Rig::new(settings);
    r.open();
    let mut layer = Layer::default();
    for (name, tab, page) in [
        ("quick", Page::Quick, None),
        ("options", Page::Options, None),
        ("mouse", Page::Options, Some(Page::MouseOptions)),
        ("display", Page::Display, None),
        ("zoom", Page::Display, Some(Page::ZoomOptions)),
        ("shortcuts", Page::Quick, Some(Page::Shortcuts)),
    ] {
        r.menu.model.select_tab(tab);
        if let Some(page) = page {
            r.activate(Action::Open(page));
        }
        layer.update(Mode::Handheld, r.menu.page());
        let mut video = twilight(Mode::Handheld);
        video.blend_layer(layer.draw().unwrap());
        let path = std::path::Path::new(&dir).join(format!("menu-{name}-720.png"));
        video
            .write_png(std::io::BufWriter::new(
                std::fs::File::create(path).unwrap(),
            ))
            .unwrap();
        if page.is_some() {
            r.menu.model.back();
        }
    }
}

#[test]
fn pan_page_previews() {
    let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
        return;
    };
    for (locale, zoom) in [("en-US", 1.), ("en-US", 0.), ("de", 0.), ("ja", 0.)] {
        let mut settings = Settings::default();
        settings.global.app_locale = locale.into();
        let mut r = Rig::new(settings);
        r.open();
        r.menu.model.select_tab(Page::Display);
        r.activate(Action::Open(Page::ZoomOptions));
        r.menu.model.slide(Action::Zoom, zoom);
        for (name, vertical, button) in [("horizontal", false, 3), ("vertical", true, 1)] {
            r.activate(if vertical { Action::PanY } else { Action::PanX });
            r.menu
                .model
                .press_step(Action::PanSteps { vertical }, button);
            for mode in [Mode::Handheld, Mode::Docked] {
                let mut layer = Layer::default();
                layer.update(mode, r.menu.page());
                let mut video = twilight(mode);
                video.blend_layer(layer.draw().unwrap());
                let state = if zoom > 0. { "zoomed" } else { "1x" };
                let file = format!(
                    "stream-pan-{name}-{state}-{locale}-{}.png",
                    mode.dimensions().1
                );
                video
                    .write_png(std::io::BufWriter::new(
                        std::fs::File::create(std::path::Path::new(&dir).join(file)).unwrap(),
                    ))
                    .unwrap();
            }
            r.menu.model.back();
        }
    }
}

#[test]
fn recovery_count_previews() {
    let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
        return;
    };
    for (locale, _) in &artemis_locale::APP_LOCALES[1..] {
        let mut settings = Settings::default();
        settings.global.app_locale = (*locale).into();
        let mut r = Rig::new(settings);
        r.open();
        r.menu.model.select_tab(Page::Performance);
        for (name, status, omitted) in
            [("zero", "Watching", 0), ("retry", "Waiting to retry", 1234)]
        {
            // Every language needs the longest text. One is enough for zero.
            if omitted == 0 && *locale != "en-US" {
                continue;
            }
            r.menu
                .set_recovery(Some(status), Some(omitted), (omitted > 0).then_some(600));
            for mode in [Mode::Handheld, Mode::Docked] {
                let mut layer = Layer::default();
                layer.update(mode, r.menu.page());
                let mut video = twilight(mode);
                video.blend_layer(layer.draw().unwrap());
                let file = format!("recovery-{name}-{locale}-{}.png", mode.dimensions().1);
                video
                    .write_png(std::io::BufWriter::new(
                        std::fs::File::create(std::path::Path::new(&dir).join(file)).unwrap(),
                    ))
                    .unwrap();
            }
        }
    }
}

/// Both Performance views and both benchmark charts, with every cause.
#[test]
fn hitch_cause_previews() {
    use crate::hitches::scene::scene;
    use bench::Cause::*;
    let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
        return;
    };
    let dir = std::path::Path::new(&dir);
    // A late picture ten seconds ago, then a second on a loading screen.
    let usual = [(23_000, Processing), (29_800, Waiting)];
    let every = [
        (24_000, Processing),
        (25_500, Unknown),
        (27_000, Network),
        (28_400, Host),
        (29_600, Loss),
        (30_600, Waiting),
    ];
    let close = [
        (29_000, Processing),
        (29_150, Network),
        (29_500, Processing),
        (29_700, Waiting),
        (31_400, Host),
    ];
    for (name, hitches) in [("usual", &usual[..]), ("every", &every), ("close", &close)] {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut settings = Settings::default();
            settings.global.show_performance_tab = true;
            settings.global.theme = artemis_settings::Theme::BorealisGrey;
            settings.stream.fps = 60;
            settings.stream.bitrate_kbps = 12_500;
            let mut r = Rig::new(settings);
            let mut hud = Hud::default();
            let mut m = Metrics {
                device: Some(DeviceReadings {
                    battery_percent: Some(84),
                    link: bench::Link::Wifi(3),
                    wifi_rssi_dbm: Some(-63),
                    ..Default::default()
                }),
                host_latency_ms: Some(3.2),
                ..Default::default()
            };
            m.snapshot.decoded_video = Some(bench::DecodedVideo {
                width: 1280,
                height: 720,
                codec: "HEVC (H.265)",
            });
            m.snapshot.queue_target = 1;
            hud.observe(0, &m);
            hud.update(mode, r.menu.overlay(), 0);
            crate::hud::events::tests::play(&mut hud, &mut m, &scene(32, hitches));
            r.open();
            r.menu.model.select_tab(Page::Performance);
            let mut layer = Layer::default();
            for view in ["simple", "detailed"] {
                if view == "detailed" {
                    r.activate(Action::StatsDetail);
                }
                layer.update(mode, r.menu.page());
                assert!(hud.update(mode, r.menu.overlay(), 0));
                let mut video = twilight(mode);
                video.blend_layer(hud.draw_layer(&mut layer).unwrap());
                let file = format!("hitch-{name}-{view}-{}.png", mode.dimensions().1);
                let file = std::fs::File::create(dir.join(file)).unwrap();
                video.write_png(std::io::BufWriter::new(file)).unwrap();
            }
        }
    }
}

#[test]
fn vsync_menu_previews() {
    let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
        return;
    };
    for (preset, performance) in [("", true), ("Travel", true), ("Travel", false)] {
        for on in [true, false] {
            let mut settings = Settings::default();
            settings.global.show_performance_tab = performance;
            let mut profile = settings.stream.clone();
            profile.id = preset.to_lowercase();
            profile.name = preset.into();
            let mut r = Rig::with_profile(settings, profile);
            r.menu.offer_frame_recovery();
            r.menu.offer_display_clock(on);
            r.menu.clock_status((true, 37, 2, 1));
            r.menu
                .set_recovery(Some("Waiting to retry"), Some(4), Some(9));
            r.open();
            r.menu.model.select_tab(if performance {
                Page::Performance
            } else {
                Page::Options
            });
            // Restore the original value and preview the repeatable skip action when enabled.
            r.activate(Action::DisplayClock);
            r.activate(Action::DisplayClock);
            #[cfg(feature = "switch-renderer-restart")]
            r.focus(Action::SkipNextFrame);
            for mode in [Mode::Handheld, Mode::Docked] {
                let mut layer = Layer::default();
                layer.update(mode, r.menu.page());
                let mut video = twilight(mode);
                video.blend_layer(layer.draw().unwrap());
                let file = format!(
                    "vsync-stream-{}-{}-{}-{}.png",
                    if performance {
                        "performance"
                    } else {
                        "options"
                    },
                    if preset.is_empty() { "plain" } else { "preset" },
                    if on { "on" } else { "off" },
                    mode.dimensions().1
                );
                let file = std::fs::File::create(std::path::Path::new(&dir).join(file)).unwrap();
                video.write_png(std::io::BufWriter::new(file)).unwrap();
            }
        }
    }
}
