use super::*;
use crate::{hud::Hud, layer::Layer};
use artemis_playback::telemetry::{
    DeviceReadings, FrameStamp, Metrics, NetworkReadings, RoundTrip, Transport,
};
use display::{Frame, Mode};

// A synthetic video frame in the palette of the preview library's sunset covers.
// No captured gameplay, saved hosts or actual benchmark samples go into the gallery.
fn twilight() -> Frame {
    let mut frame = Frame::new(Mode::Handheld);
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
    for name in ["badge", "dashboard"] {
        if name == "dashboard" {
            r.open();
            r.menu.model.select_tab(Page::Performance);
            r.menu.set_video_codec(Some("H.264"));
            r.menu
                .observe_dashboard(8000, &m.snapshot, &m.device.unwrap().runtime());
        }
        layer.update(Mode::Handheld, r.menu.page());
        assert!(hud.update(Mode::Handheld, r.menu.overlay(), 0));
        let mut video = twilight();
        video.blend_layer(hud.draw_layer(&mut layer).unwrap());
        let path = std::path::Path::new(&dir).join(format!("{name}-720.png"));
        video
            .write_png(std::io::BufWriter::new(
                std::fs::File::create(path).unwrap(),
            ))
            .unwrap();
    }
}
