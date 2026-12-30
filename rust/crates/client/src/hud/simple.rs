//! The default Performance panel: what is wrong, what to try, and three
//! readings. Every number reuses a measurement the detailed panel has.
use super::*;
use crate::hitches::{self, Mark};
use events::Event;
use graph::WELL;

/// 30 seconds of telemetry ticks.
const TICKS: usize = 120;

#[derive(Default)]
pub(super) struct Recent {
    ticks: VecDeque<f32>,
    hitches: VecDeque<u16>,
    pending: u16,
    /// The longest hitch of each tick.
    late: VecDeque<Option<Event>>,
    worst: Option<Event>,
}

impl Recent {
    pub(super) fn hitch(&mut self, event: Event) {
        self.pending = self.pending.saturating_add(1);
        if self.worst.is_none_or(|w| event.us > w.us) {
            self.worst = Some(event);
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn events(&mut self) -> impl Iterator<Item = &mut Event> {
        self.late.iter_mut().flatten().chain(&mut self.worst)
    }

    pub(super) fn tick(&mut self, shown: f64, target: i32) {
        if self.ticks.len() == TICKS {
            self.ticks.pop_front();
            self.hitches.pop_front();
            self.late.pop_front();
        }
        let hitches = std::mem::take(&mut self.pending);
        let level = (shown / f64::from(target.max(1))).clamp(0., 1.);
        self.ticks.push_back(level as f32);
        self.hitches.push_back(hitches);
        self.late.push_back(self.worst.take());
    }

    /// The bar that shows this tick's hitch. A freeze is counted when it ends,
    /// so point into the dip before that, unless the dip has its own hitch.
    /// Two hitches never share a bar.
    fn bar(&self, tick: usize) -> usize {
        let dip =
            tick > 0 && self.ticks[tick - 1] < self.ticks[tick] && self.late[tick - 1].is_none();
        tick - usize::from(dip)
    }

    fn total(&self) -> u32 {
        self.hitches.iter().copied().map(u32::from).sum()
    }
}

/// Milliseconds. The stages add up to the total. Both views read this.
pub(super) struct Delay {
    /// None until every stage inside this client has a reading.
    pub total: Option<f64>,
    /// Same order as Hud::STAGES. The end is either Present or GPU wait and
    /// draw, whichever finished last.
    pub stages: [Option<f64>; 10],
    /// Everything but the ping and the end.
    video: f64,
    /// Everything after Render. Only while the GPU is sampled.
    pub display: Option<f64>,
    /// The PC or the network did not report its share.
    pub partial: bool,
}

/// Two or three digits in every part of the delay need smaller text.
fn note_size(note: &str) -> usize {
    match note.chars().count() {
        0..=38 => 16,
        41..=45 => 14,
        _ => 12,
    }
}

pub(super) struct Verdict {
    pub title: &'static str,
    advice: String,
    pub ok: bool,
}

impl Hud {
    /// Averages of recent frames up to the present call, then one sampled
    /// frame. Render already holds the submit call, where the GPU wait starts,
    /// so only count the GPU from the present call on. The two overlap, and a
    /// picture needs both, so the later one ends the delay. Input, the game
    /// and the time from there to the screen are not measured.
    pub(super) fn delay(&self) -> Delay {
        let (parts, complete) = self.fresh.breakdown();
        let [host, half_rtt, packets, queue, decode, wait, render, present] = parts;
        let ms = |us| Some(f64::from(us) / 1000.);
        let mut end = [present, None, None];
        let mut display = None;
        if let Some(gpu) = self.gpu_recent {
            let drawn = (gpu.wait_us + gpu.draw_us).saturating_sub(gpu.submit_us);
            display = ms(drawn.max(gpu.present_us));
            end = if gpu.present_us > drawn {
                [ms(gpu.present_us), None, None]
            } else {
                let draw = gpu.draw_us.min(drawn);
                [None, ms(drawn - draw), ms(draw)]
            };
        }
        let [present, gpu_wait, draw] = end;
        let stages = [
            host, half_rtt, packets, queue, decode, wait, render, present, gpu_wait, draw,
        ];
        let sum = |parts: &[Option<f64>]| parts.iter().flatten().sum::<f64>();
        let ready = [queue, decode, wait, render].iter().all(Option::is_some);
        Delay {
            total: ready.then(|| sum(&stages)),
            stages,
            video: sum(&[host, packets, queue, decode, wait, render]),
            display,
            partial: !complete,
        }
    }

    pub(super) fn gpu_wait_warning(&self) -> Option<&'static str> {
        let wait = u64::from(self.gpu_recent?.wait_us);
        let period = self.gpu_period_us;
        if period == 0 {
            return None;
        }
        if wait >= gpu_wait::high_us(period) {
            Some("High GPU wait")
        } else if wait >= gpu_wait::elevated_us(period) {
            Some("Elevated GPU wait")
        } else {
            None
        }
    }

    pub(super) fn display_slow(&self) -> bool {
        self.gpu_wait_warning().is_some()
    }

    fn weak_wifi(&self) -> bool {
        !self.usb_route
            && self
                .sample
                .device
                .is_some_and(|d| matches!(d.link, Link::Wifi(0 | 1)))
    }

    /// One plain sentence about now, worst problem first.
    pub(super) fn verdict(&self) -> Verdict {
        let bad = |title, advice: &str| Verdict {
            title,
            advice: advice.into(),
            ok: false,
        };
        let good = |title, advice: String| Verdict {
            title,
            advice,
            ok: true,
        };
        if self.flow.stage != Stage::Live {
            return bad("Video stopped", "Waiting for new frames");
        }
        if self.sample.snapshot.pipeline.first_present.is_none() {
            return good("Waiting for video", "Stream starting".into());
        }
        // A gap in the packets does not say which side lost them: the PC may
        // be on Wi-Fi too. Only blame this end if its own signal is weak.
        let network = if self.weak_wifi() {
            "Weak Wi-Fi signal here, move closer to the router"
        } else {
            "Check both connections or lower the bitrate"
        };
        let missing = self.loss.video().is_some_and(|[missing, _, _]| missing > 0);
        if self.loss.high() {
            // High counts packets before repair. Lost video is what is left.
            return if missing {
                bad("Losing video", network)
            } else {
                bad("Losing packets", network)
            };
        }
        if self.network_status().1 == PINK {
            return bad("Unsteady network", network);
        }
        if let Some(title) = self.gpu_wait_warning() {
            return bad(title, "Frames are waiting for the GPU to start drawing");
        }
        match self.pressure() {
            Some("Slow decode") => return bad("Slow decoding", "Lower the resolution or bitrate"),
            Some("Slow draw") => return bad("Slow drawing", "Turn off upscaling and sharpening"),
            Some("Late first packet" | "Late assembly") => {
                return bad("Video arriving late", network)
            }
            Some("Queue delay") => return bad("Frames queued too long", "Try another pacing mode"),
            Some("Queue full") => return bad("Frame queue full", "Try another pacing mode"),
            Some(_) => return bad("Skipping frames", "Try another pacing mode"),
            None => (),
        }
        let sent = self.sample.snapshot.decode.received_fps;
        if self.recent.fps.is_some() && sent < f64::from(self.target_fps) * 0.9 {
            return good(
                "Fewer frames arriving",
                format!(
                    "{sent:.0} of {} FPS, may be a still screen",
                    self.target_fps
                ),
            );
        }
        match self.recent_seconds.total() {
            _ if missing => good("Healthy", "Some video lost in the last 5 s".into()),
            0 => good("Running smoothly", "No problems in the last 30 s".into()),
            _ => good("Healthy", "Hitches in the last 30 s".into()),
        }
    }

    pub(super) fn simple_panel(&mut self, f: &mut Frame) {
        let verdict = self.verdict();
        let delay = self.delay();
        let ready = self.history.back().is_some_and(|r| r.ready);
        let dash = || "–".to_owned();
        let tone = if verdict.ok { GREEN } else { PINK };
        f.fill_rect([596, 74, 12, 12], tone);
        let shown = self.sample.snapshot.render.rendered_fps;
        let target = self.target_fps;
        let smooth = if ready { format!("{shown:.0}") } else { dash() };
        let mut breakdown = Vec::with_capacity(3);
        if delay.total.is_some() {
            if let Some(ms) = delay.stages[1] {
                breakdown.push(format!("Ping/2: {ms:.0} ms"));
            }
            let name = if delay.partial { "Playback" } else { "Video" };
            breakdown.push(format!("{name}: {:.0} ms", delay.video));
            if let Some(ms) = delay.display {
                breakdown.push(format!("Display: {ms:.0} ms"));
            } else if let Some(ms) = delay.stages[7] {
                breakdown.push(format!("Present: {ms:.0} ms"));
            }
        }
        let display_slow = self.display_slow();
        let lost = self.loss.video();
        let (percent, lost_note) = match lost {
            None => (dash(), ""),
            Some([0, 0, _]) => ("0%".into(), "None missing"),
            Some([0, _, _]) => ("0%".into(), "Repaired in time"),
            Some([missing, _, sent]) => {
                let v = 100. * missing as f64 / sent as f64;
                let text = if v < 0.1 {
                    "<0.1%".into()
                } else {
                    format!("{v:.1}%")
                };
                (text, "Can cause hitches")
            }
        };
        let l = &mut self.labels;
        l.draw_line(f, [622, 60, 594, 44], verdict.title, 32, WHITE, false);
        l.draw_line(f, [596, 108, 620, 28], &verdict.advice, 20, MUTED, false);
        f.fill_rect([596, 152, 620, 1], RULE);
        let slow = ready && shown < f64::from(target) * 0.9;
        for ([x, w], name, value, note, alert) in [
            (
                [596, 126],
                "FPS shown",
                smooth,
                format!("Target {target}"),
                slow && !verdict.ok,
            ),
            (
                [728, 336],
                "Delay",
                delay.total.map_or_else(dash, |ms| format!("{ms:.0} ms")),
                breakdown.join(" · "),
                display_slow,
            ),
            (
                [1070, 150],
                "Lost video",
                percent,
                lost_note.into(),
                lost.is_some_and(|[missing, _, _]| missing > 0),
            ),
        ] {
            l.draw_line(f, [x, 172, w, 26], name, 18, MUTED, false);
            let ink = if alert { PINK } else { WHITE };
            l.draw_line(f, [x, 200, w, 50], &value, 36, ink, false);
            l.draw_line(f, [x, 250, w, 24], &note, note_size(&note), MUTED, false);
        }

        f.fill_rect([596, 296, 620, 1], RULE);
        l.draw_line(f, [596, 314, 300, 28], "Last 30 seconds", 20, WHITE, false);
        let (hitches, ink) = match self.recent_seconds.total() {
            0 => ("No hitches".into(), GREEN),
            1 => ("1 hitch".into(), PINK),
            n => (format!("{n} hitches"), PINK),
        };
        l.draw_line(f, [900, 314, 316, 28], &hitches, 20, ink, true);
        f.fill_rect([596, 370, 620, 100], WELL);
        let empty = TICKS - self.recent_seconds.ticks.len();
        let ticks = &self.recent_seconds.ticks;
        let height = |i: usize| (ticks[i] * 92.).round() as usize;
        let edge = |i: usize| 596 + (empty + i) * 620 / TICKS;
        for i in 0..ticks.len() {
            let bar = [edge(i), 470 - height(i), edge(i + 1) - edge(i), height(i)];
            f.fill_rect(bar, [92, 88, 116, 255]);
        }
        let marks = &mut self.causes.marks;
        marks.clear();
        for (i, event) in self.recent_seconds.late.iter().enumerate() {
            let Some(event) = event else { continue };
            let i = self.recent_seconds.bar(i);
            // Two pixels stay visible at zero FPS.
            let height = height(i).max(2);
            let ink = hitches::color(event.cause);
            f.fill_rect([edge(i), 470 - height, edge(i + 1) - edge(i), height], ink);
            marks.push(Mark {
                x: (edge(i) + edge(i + 1)) / 2,
                tip: 469 - height,
                us: event.us,
                cause: event.cause,
            });
        }
        let row = [596, 1216, 346, 17];
        events::annotate(f, l, row, marks, |m| m.cause.name().into());
        l.draw_line(
            f,
            [596, 478, 300, 24],
            "Taller is smoother",
            17,
            MUTED,
            false,
        );
        l.draw_line(f, [900, 478, 316, 24], "Now", 17, MUTED, true);
        f.fill_rect([596, 514, 620, 1], RULE);
        let link = self.sample.device.map_or(Link::Unknown, |d| d.link);
        let mut connection = if self.usb_route {
            "Aria Link USB".to_owned()
        } else if let Some(dbm) = self.sample.device.and_then(|d| d.wifi()?.rssi_dbm) {
            format!("Wi-Fi, {dbm} dBm")
        } else {
            match link {
                Link::Wifi(0 | 1) => "Wi-Fi, weak signal",
                Link::Wifi(2) => "Wi-Fi, fair signal",
                Link::Wifi(_) => "Wi-Fi, strong signal",
                Link::Ethernet => "Ethernet",
                Link::Unknown => "–",
            }
            .to_owned()
        };
        if let Some(path) = self.tailscale {
            connection.push_str(match path {
                Tailscale::Direct => " · Tailscale direct",
                Tailscale::Derp => " · Tailscale DERP",
                Tailscale::PeerRelay => " · Tailscale peer relay",
                Tailscale::Connecting => " · Tailscale connecting",
                Tailscale::Unknown => " · Tailscale",
            });
        }
        let video = self
            .sample
            .snapshot
            .decoded_video
            .map_or_else(dash, |v| format!("{}p at {target} FPS", v.height));
        let bitrate = if ready {
            format!("{:.1} Mbps", self.sample.snapshot.decode.video_mbps)
        } else {
            dash()
        };
        for (i, (name, value)) in [
            ("Connection", connection),
            ("Video", video),
            ("Bitrate", bitrate),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 532 + i * 46;
            l.draw_line(f, [596, y, 130, 30], name, 21, MUTED, false);
            l.draw_line(f, [736, y, 480, 30], &value, 21, WHITE, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_benchmark::Cause;

    use artemis_playback::telemetry::{DeviceReadings, NetworkReadings, RoundTrip, Transport};
    use std::time::Duration;

    /// 60 pictures with a 4 ms ping, 3 ms on the PC and 8 ms in the client.
    fn playing(host_tenths: u16) -> Hud {
        let mut hud = Hud {
            target_fps: 60,
            gpu_period_us: gpu_wait::period_us(6000),
            ..Default::default()
        };
        let us = Duration::from_micros;
        for n in 1..=60 {
            let at = us(1_000_000 + n * 16_667);
            hud.fresh(
                at,
                Some(Transport {
                    submitted: at - us(8000),
                    receive_us: 1000,
                    enqueue_us: 2000,
                    host_latency_tenths_ms: host_tenths,
                    ..Default::default()
                }),
                Some(4),
                [0, 0, 1000],
                [at - us(7500), at - us(4500), at - us(1500)],
            );
        }
        hud.sample.snapshot.pipeline.first_present = Some(Duration::ZERO);
        hud.sample.network = Some(NetworkReadings {
            round_trip: Some(RoundTrip {
                ms: 4,
                variance_ms: 0,
            }),
            ..Default::default()
        });
        hud
    }

    /// 0.1 ms to submit, then a 0.9 ms present call.
    fn sampled(wait_us: u32, draw_us: u32) -> Option<GpuTime> {
        Some(GpuTime {
            wait_us,
            draw_us,
            submit_us: 100,
            present_us: 900,
        })
    }

    #[test]
    fn delay_parts_add_up_and_never_count_the_present_call_twice() {
        // 3 host + 2 half ping + 1 packets + 7 client, then the end.
        let mut hud = playing(30);
        let stall = |present_us| sampled(300, 1000).map(|gpu| GpuTime { present_us, ..gpu });
        for (gpu, end) in [
            // Without a sample the average present call ends the path.
            (None, [Some(1.), None, None]),
            // The first 0.1 ms of each wait is already part of Render.
            (sampled(400, 1200), [None, Some(0.3), Some(1.2)]),
            (sampled(32_000, 1000), [None, Some(31.9), Some(1.)]),
            (sampled(300, 21_000), [None, Some(0.2), Some(21.)]),
            // The GPU can start before the submit call returns.
            (sampled(40, 1200), [None, Some(0.), Some(1.14)]),
            // The GPU finishes inside the present call, or exactly with it.
            (sampled(200, 300), [Some(0.9), None, None]),
            (sampled(20, 50), [Some(0.9), None, None]),
            (stall(1200), [None, Some(0.2), Some(1.)]),
            (stall(1201), [Some(1.201), None, None]),
            (stall(40_000), [Some(40.), None, None]),
        ] {
            hud.gpu_recent = gpu;
            let delay = hud.delay();
            let near = |a: f64, b: f64| assert!((a - b).abs() < 0.01, "{gpu:?}: {a} {b}");
            for (stage, expected) in delay.stages[7..].iter().zip(end) {
                assert_eq!(stage.is_some(), expected.is_some(), "{gpu:?}");
                near(stage.unwrap_or(0.), expected.unwrap_or(0.));
            }
            let last = end.iter().flatten().sum::<f64>();
            near(delay.total.unwrap(), 13. + last);
            near(delay.stages.iter().flatten().sum(), 13. + last);
            // The three parts of the simple view add up to the same total.
            near(delay.video, 11.);
            near(delay.stages[1].unwrap(), 2.);
            near(delay.display.or(delay.stages[7]).unwrap(), last);
            assert_eq!(delay.display.is_some(), gpu.is_some());
            assert!(!delay.partial);
        }
        // Say so when the PC leaves out its share.
        assert!(playing(0).delay().partial);
        // A GPU sample alone is not a total.
        let mut empty = Hud::default();
        assert!(empty.delay().total.is_none());
        empty.gpu_recent = sampled(400, 1200);
        assert!(empty.delay().total.is_none());
    }

    #[test]
    fn every_verdict_title_fits_beside_the_heading_in_both_modes() {
        for mode in [Mode::Handheld, Mode::Docked] {
            for title in [
                "Video stopped",
                "Waiting for video",
                "Losing video",
                "Unsteady network",
                "Elevated GPU wait",
                "High GPU wait",
                "Slow decoding",
                "Slow drawing",
                "Video arriving late",
                "Losing packets",
                "Frames queued too long",
                "Frame queue full",
                "Skipping frames",
                "Fewer frames arriving",
                "Running smoothly",
                "Healthy",
            ] {
                let size = dashboard::title_size(title);
                assert!(fits(mode, 1216 - dashboard::STATUS, title, size), "{title}");
            }
            for advice in [
                "Weak Wi-Fi signal here, move closer to the router",
                "Check both connections or lower the bitrate",
                "Turn off upscaling and sharpening",
                "Frames are waiting for the GPU to start drawing",
                "118 of 120 FPS, may be a still screen",
            ] {
                assert!(fits(mode, 620, advice, 20), "{advice}");
            }
            for note in [
                "Ping/2: 2 ms · Video: 10 ms · Display: 2 ms",
                "Ping/2: 23 ms · Video: 25 ms · Display: 34 ms",
                "Ping/2: 123 ms · Playback: 125 ms · Display: 134 ms",
                "Playback: 125 ms · Display: 34 ms",
                "Can cause hitches",
            ] {
                let width = if note.contains(" ms") { 336 } else { 150 };
                assert!(fits(mode, width, note, note_size(note)), "{note}");
            }
            // The Detailed legend row, and both route lines beside the buffer
            // mode. Their sizes match the dashboard.
            for (width, text, size) in [
                (280, "Averages, then recent GPU sample", 14),
                (280, "Partial averages, then GPU sample", 14),
                (118, "Each frame (ms)", 14),
                (155, "Bitrate 123.4 Mbps", 15),
                (151, "Shown 120.0 FPS", 15),
                (165, "Lost video 5s 12.34%", 15),
                (146, "Ping 1234 ms", 15),
                (150, "Received 120.0 FPS", 15),
                (155, "Decoded 120.0 FPS", 15),
                (
                    470,
                    "CPU   Main 100%   Receive 100%   Decode 100%   Tunnel 100%",
                    14,
                ),
                (130, "Queue + decode", 14),
                (49, "Wait", 14),
                (130, "Render + present", 14),
                (130, "No split", 14),
                (330, "GPU wait (ms), up to 10 samples a second", 14),
                (276, "600 samples, 123.4 to 1000.0 ms", 14),
                (330, "Last p99 with Present 123.4 ms  (599/600)", 15),
                (492, "Built-in TS | Peer relay | Tunnel RTT 1234 ms", 16),
                (
                    492,
                    "Tailscale-nx (name match)  DERP #12  | Tunnel RTT 1234 ms",
                    14,
                ),
            ] {
                assert!(fits(mode, width, text, size), "{text}");
            }
            // The longest link beside the longest path in the simple view.
            let link = "Wi-Fi, strong signal · Tailscale peer relay";
            assert!(fits(mode, 480, link, 21));
        }
    }

    #[test]
    fn a_path_change_and_a_lost_gpu_sample_show_on_the_next_tick() {
        let mut settings = artemis_settings::Settings::default();
        settings.global.show_performance_tab = true;
        let host = artemis_host::parse_server_info(
            r#"<root status_code="200"><appversion>7.1.0</appversion><PairStatus>1</PairStatus><currentgame>1</currentgame><state>BUSY</state><ServerCodecModeSupport>1</ServerCodecModeSupport></root>"#,
        )
        .unwrap();
        let mut overlay = Overlay::new(
            &settings,
            settings.stream.clone(),
            &host,
            Default::default(),
        );
        overlay.show(Page::Quick);
        overlay.select_tab(Page::Performance);
        let mode = Mode::Handheld;
        let mut hud = playing(30);
        let mut frame = Frame::new(mode);
        let metrics = hud.sample;
        let mut shot = |hud: &mut Hud, tick: u64, path, gpu| {
            hud.gpu_latest = gpu;
            hud.observe(tick * 250, &metrics);
            hud.tailscale = path;
            assert!(hud.update(mode, &overlay, 0));
            hud.draw(Some(&mut frame)).unwrap();
            assert!(!hud.update(mode, &overlay, 0));
            // The delay reading and the connection row.
            [(200, 250), (532, 562)].map(|(top, bottom)| {
                (top..bottom)
                    .flat_map(|y| {
                        frame.rgba()[(y * 1280 + 728) * 4..(y * 1280 + 1064) * 4].to_vec()
                    })
                    .collect::<Vec<u8>>()
            })
        };
        let gpu = sampled(32_000, 1000);
        let derp = shot(&mut hud, 1, Some(Tailscale::Derp), gpu);
        assert!(hud.display_slow());
        let direct = shot(&mut hud, 2, Some(Tailscale::Direct), gpu);
        assert!(derp[0] == direct[0]);
        assert!(derp[1] != direct[1]);
        let missing = shot(&mut hud, 3, Some(Tailscale::Direct), None);
        assert!(!hud.display_slow());
        assert!(missing[0] != direct[0]);
        assert!(missing[1] == direct[1]);
    }

    /// A label that does not fit loses its last letters.
    fn fits(mode: Mode, width: usize, text: &str, size: usize) -> bool {
        let mut labels = Labels::default();
        let mut draw = |width| {
            let mut frame = Frame::new(mode);
            frame.rgba_mut().fill(0);
            labels.draw_line(&mut frame, [0, 0, width, 40], text, size, WHITE, false);
            frame.rgba().to_vec()
        };
        draw(width) == draw(1280)
    }

    #[test]
    fn gpu_wait_thresholds_follow_the_display_at_mixed_rates() {
        let mut hud = playing(60);
        hud.target_fps = 30;
        for (refresh, elevated, high) in [
            (6000, 8333, 25000),
            (5994, 8341, 25024),
            (12000, 4166, 12499),
        ] {
            hud.set_display_refresh(refresh);
            hud.gpu_recent = sampled(elevated - 1, 900);
            assert!(!hud.display_slow());
            for wait in [elevated, high - 1] {
                hud.gpu_recent = sampled(wait, 900);
                assert_eq!(hud.verdict().title, "Elevated GPU wait");
                assert_eq!(hud.status().0, hud.verdict().title);
            }
            hud.gpu_recent = sampled(high, 900);
            assert_eq!(hud.verdict().title, "High GPU wait");
            assert!(!hud.badge_reading().ok);
        }
    }

    #[test]
    fn gpu_wait_warning_tracks_the_display_even_after_a_hitch() {
        let mut hud = playing(60);
        hud.loss.observe(1000, [0, 0, 1000, 0, 1, 1000, 1]);
        assert_eq!(hud.verdict().title, "Healthy");
        for wait in [8_333, 11_500, 16_667, 24_999] {
            hud.gpu_recent = sampled(wait, 900);
            assert_eq!(hud.verdict().title, "Elevated GPU wait");
            assert_eq!(hud.status(), (hud.verdict().title, PINK));
            assert!(hud.compact_lines()[0].contains("Elevated GPU wait"));
            assert!(!hud.badge_reading().ok);
            assert!(hud.display_slow());
        }
        for wait in [25_000, 32_000] {
            hud.gpu_recent = sampled(wait, 900);
            assert_eq!(hud.verdict().title, "High GPU wait");
            assert_eq!(hud.status(), (hud.verdict().title, PINK));
            assert!(hud.compact_lines()[0].contains("High GPU wait"));
            assert!(!hud.badge_reading().ok);
        }
        for reading in [sampled(8_332, 900), sampled(340, 900), None] {
            hud.gpu_recent = reading;
            assert_eq!(hud.verdict().title, "Healthy");
            assert_eq!(hud.status(), ("Healthy", GREEN));
            assert!(hud.badge_reading().ok);
            assert!(!hud.display_slow());
        }
    }

    #[test]
    fn verdict_blames_this_end_only_for_a_weak_signal() {
        let mut hud = playing(30);
        assert_eq!(hud.verdict().title, "Running smoothly");
        hud.gpu_recent = sampled(24_999, 900);
        assert_eq!(hud.verdict().title, "Elevated GPU wait");
        hud.gpu_recent = sampled(25_000, 900);
        assert_eq!(hud.verdict().title, "High GPU wait");

        // Repaired packets are a network warning, not lost video.
        hud.loss.observe(750, [0, 0, 200, 20, 0, 200, 20]);
        assert_eq!(hud.loss.video(), Some([0, 20, 200]));
        assert_eq!(hud.verdict().title, "Losing packets");
        assert_eq!(hud.status(), ("Check stream: loss", PINK));
        assert!(!hud.verdict().ok);

        // Loss outranks the display. It never says which side is at fault.
        hud.loss.observe(1000, [0, 0, 200, 0, 20, 200, 20]);
        let link = |link| {
            Some(DeviceReadings {
                link,
                ..Default::default()
            })
        };
        for (device, usb, here) in [
            (None, false, false),
            (link(Link::Ethernet), false, false),
            (link(Link::Wifi(3)), false, false),
            (link(Link::Wifi(1)), false, true),
            (link(Link::Wifi(1)), true, false),
        ] {
            hud.sample.device = device;
            hud.usb_route = usb;
            let verdict = hud.verdict();
            assert_eq!(verdict.title, "Losing video");
            assert!(!verdict.ok);
            assert_eq!(verdict.advice.contains("signal here"), here);
        }
    }

    #[test]
    fn a_little_lost_video_is_not_called_problem_free() {
        let mut hud = playing(30);
        hud.loss.observe(1000, [0, 0, 1000, 0, 1, 1000, 1]);
        assert!(!hud.loss.high());
        let verdict = hud.verdict();
        assert_eq!((verdict.title, verdict.ok), ("Healthy", true));
        assert!(verdict.advice.contains("lost"));
    }

    #[test]
    fn hitches_in_neighbouring_ticks_keep_their_own_bars() {
        let mut r = Recent::default();
        let causes = [
            (60., None),
            (20., Some(Cause::Processing)),
            (30., Some(Cause::Waiting)),
            (45., Some(Cause::Network)),
            (10., None),
            (50., Some(Cause::Host)),
        ];
        for (fps, cause) in causes {
            if let Some(cause) = cause {
                r.hitch(Event::settled(90_000, cause));
            }
            r.tick(fps, 60);
        }
        let bars: Vec<_> = (0..causes.len())
            .filter(|&i| r.late[i].is_some())
            .map(|i| (r.bar(i), r.late[i].unwrap().cause))
            .collect();
        // Only the last one follows a dip without a hitch of its own.
        let expected = [
            (1, Cause::Processing),
            (2, Cause::Waiting),
            (3, Cause::Network),
            (4, Cause::Host),
        ];
        assert_eq!(bars, expected);
    }

    #[test]
    fn hitches_leave_with_the_last_thirty_seconds() {
        let mut hud = playing(30);
        hud.recent_seconds.tick(60., 60);
        assert_eq!(hud.recent_seconds.total(), 0);
        let last = Duration::from_micros(1_000_000 + 60 * 16_667);
        for ms in [100, 200] {
            hud.fresh(
                last + Duration::from_millis(ms),
                None,
                None,
                [0; 3],
                [Duration::ZERO; 3],
            );
        }
        hud.recent_seconds.tick(50., 60);
        assert_eq!(hud.recent_seconds.total(), 2);
        assert_eq!(hud.verdict().title, "Healthy");
        for _ in 0..TICKS - 1 {
            hud.recent_seconds.tick(60., 60);
        }
        assert_eq!(hud.recent_seconds.total(), 2);
        hud.recent_seconds.tick(60., 60);
        assert_eq!(hud.recent_seconds.total(), 0);
        assert_eq!(hud.recent_seconds.ticks.len(), TICKS);
    }
}
