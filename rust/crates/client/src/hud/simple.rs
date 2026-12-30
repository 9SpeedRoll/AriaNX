//! The default Performance panel: what is wrong, what to try, and three
//! readings. Every number reuses a measurement the detailed panel has.
use super::*;
use graph::WELL;

/// 30 seconds of telemetry ticks.
const TICKS: usize = 120;
/// Pictures normally start drawing well within one 60 Hz refresh.
const SLOW_DISPLAY_US: u32 = 25_000;

#[derive(Default)]
pub(super) struct Recent {
    ticks: VecDeque<(f32, bool)>,
    hitches: VecDeque<u16>,
    pending: u16,
}

impl Recent {
    pub(super) fn hitch(&mut self) {
        self.pending = self.pending.saturating_add(1);
    }

    pub(super) fn tick(&mut self, shown: f64, target: i32) {
        if self.ticks.len() == TICKS {
            self.ticks.pop_front();
            self.hitches.pop_front();
        }
        let hitches = std::mem::take(&mut self.pending);
        let level = (shown / f64::from(target.max(1))).clamp(0., 1.);
        self.ticks.push_back((level as f32, hitches > 0));
        self.hitches.push_back(hitches);
    }

    fn total(&self) -> u32 {
        self.hitches.iter().copied().map(u32::from).sum()
    }
}

/// Milliseconds. The parts add up to the total.
#[derive(Default)]
pub(super) struct Delay {
    pub total: Option<f64>,
    /// Half the round trip counts towards the total. Ping shows all of it.
    ping: Option<u32>,
    video: Option<f64>,
    display: Option<f64>,
    /// The PC did not report its share.
    partial: bool,
}

pub(super) struct Verdict {
    title: &'static str,
    advice: String,
    pub ok: bool,
}

impl Hud {
    /// The wait begins at the GPU submission, just before the present call.
    /// Count whichever of the two is longer instead of adding both.
    pub(super) fn delay(&self) -> Delay {
        let (parts, complete) = self.fresh.breakdown();
        let [host, half_rtt, packets, queue, decode, wait, render, present] = parts;
        let Some(client) = [queue, decode, wait, render]
            .into_iter()
            .try_fold(0., |sum, part| Some(sum + part?))
        else {
            return Delay::default();
        };
        let video = client + host.unwrap_or(0.) + packets.unwrap_or(0.);
        let display = self.display_wait_us.map(|us| f64::from(us) / 1000.);
        let end = display.unwrap_or(0.).max(present.unwrap_or(0.));
        Delay {
            total: Some(video + half_rtt.unwrap_or(0.) + end),
            ping: transport_rtt(&self.sample),
            video: Some(video),
            display,
            partial: !complete,
        }
    }

    pub(super) fn display_slow(&self) -> bool {
        self.display_wait_us.is_some_and(|us| us >= SLOW_DISPLAY_US)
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
            return bad("Video has stopped", "Waiting for new pictures from your PC");
        }
        if self.sample.snapshot.pipeline.first_present.is_none() {
            return good("Waiting for video", "The stream is starting".into());
        }
        // A gap in the packets does not say which side lost them: the PC may
        // be on Wi-Fi too. Only blame this end if its own signal is weak.
        let network = if self.weak_wifi() {
            "Weak Wi-Fi signal here. Move closer to your router"
        } else {
            "Check the connection at both ends, or lower the bitrate"
        };
        if self.loss.high() {
            return bad("Video is getting lost", network);
        }
        if self.network_status().1 == PINK {
            return bad("The network is unsteady", network);
        }
        if self.display_slow() {
            return bad(
                "Display delay is high",
                "Pictures are waiting to reach the screen",
            );
        }
        match self.pressure() {
            Some("Slow decode") => {
                return bad(
                    "Decoding is falling behind",
                    "Try a lower resolution or bitrate",
                )
            }
            Some("Slow draw") => {
                return bad(
                    "Drawing is falling behind",
                    "Try turning off upscaling and sharpening",
                )
            }
            Some("Late first packet" | "Late assembly") => {
                return bad("Video is arriving late", network)
            }
            Some(_) => return bad("Playback is uneven", "Try another frame pacing mode"),
            None => (),
        }
        let sent = self.sample.snapshot.decode.received_fps;
        if self.recent.fps.is_some() && sent < f64::from(self.target_fps) * 0.9 {
            return good(
                "Your PC is sending fewer frames",
                format!("{sent:.0} of {} FPS arrived", self.target_fps),
            );
        }
        match self.recent_seconds.total() {
            0 => good(
                "Running smoothly",
                "No problems in the last 30 seconds".into(),
            ),
            _ => good(
                "Running well now",
                "There were hitches in the last 30 seconds".into(),
            ),
        }
    }

    pub(super) fn simple_panel(&mut self, f: &mut Frame) {
        // Without delay recovery the dashboard's own GPU reading still works.
        if let (None, Some(us)) = (self.display_wait_us, self.gpu_wait_us.take()) {
            self.display_wait_us = Some(us);
        }
        let verdict = self.verdict();
        let delay = self.delay();
        let ready = self.history.back().is_some_and(|r| r.rates.is_some());
        let dash = || "–".to_owned();
        let tone = if verdict.ok { GREEN } else { PINK };
        f.fill_rect([596, 74, 12, 12], tone);
        let shown = self.sample.snapshot.render.rendered_fps;
        let target = self.target_fps;
        let smooth = if ready { format!("{shown:.0}") } else { dash() };
        let mut breakdown = Vec::with_capacity(3);
        if let Some(ms) = delay.ping {
            breakdown.push(format!("Ping {ms} ms"));
        }
        if let Some(ms) = delay.video {
            let name = if delay.partial { "Playback" } else { "Video" };
            breakdown.push(format!("{name} {ms:.0} ms"));
        }
        if let Some(ms) = delay.display {
            breakdown.push(format!("Display {ms:.0} ms"));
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
            l.draw_line(f, [x, 250, w, 24], &note, 16, MUTED, false);
        }

        f.fill_rect([596, 296, 620, 1], RULE);
        l.draw_line(f, [596, 314, 300, 28], "Last 30 seconds", 20, WHITE, false);
        let (hitches, ink) = match self.recent_seconds.total() {
            0 => ("No hitches".into(), GREEN),
            1 => ("1 hitch".into(), PINK),
            n => (format!("{n} hitches"), PINK),
        };
        l.draw_line(f, [900, 314, 316, 28], &hitches, 20, ink, true);
        f.fill_rect([596, 350, 620, 120], WELL);
        let empty = TICKS - self.recent_seconds.ticks.len();
        for (i, &(level, hitch)) in self.recent_seconds.ticks.iter().enumerate() {
            let (left, right) = ((empty + i) * 620 / TICKS, (empty + i + 1) * 620 / TICKS);
            let height = (level * 104.).round() as usize;
            let ink = if hitch { PINK } else { [92, 88, 116, 255] };
            f.fill_rect([596 + left, 470 - height, right - left, height], ink);
        }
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
            "Aria Link USB"
        } else {
            match link {
                Link::Wifi(0 | 1) => "Wi-Fi, weak signal",
                Link::Wifi(2) => "Wi-Fi, fair signal",
                Link::Wifi(_) => "Wi-Fi, strong signal",
                Link::Ethernet => "Ethernet",
                Link::Unknown => "–",
            }
        }
        .to_owned();
        if self
            .route
            .as_deref()
            .is_some_and(|r| r.starts_with("Built-in TS") || r.starts_with("Tailscale"))
        {
            connection.push_str(" · Tailscale");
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
            l.draw_line(f, [596, y, 220, 30], name, 21, MUTED, false);
            l.draw_line(f, [816, y, 400, 30], &value, 21, WHITE, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use artemis_playback::telemetry::{DeviceReadings, NetworkReadings, RoundTrip, Transport};
    use std::time::Duration;

    /// 60 pictures with a 4 ms ping, 3 ms on the PC and 8 ms in the client.
    fn playing(host_tenths: u16) -> Hud {
        let mut hud = Hud {
            target_fps: 60,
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

    #[test]
    fn delay_parts_add_up_and_never_count_the_present_call_twice() {
        // 3 host + 2 half ping + 1 packets + 7 client before the present call.
        let mut hud = playing(30);
        for (wait_us, total) in [
            (None, 14.),
            (Some(400), 14.),
            (Some(1000), 14.),
            (Some(32_000), 45.),
        ] {
            hud.display_wait_us = wait_us;
            let delay = hud.delay();
            assert!((delay.total.unwrap() - total).abs() < 0.01, "{wait_us:?}");
            assert!((delay.video.unwrap() - 11.).abs() < 0.01);
            assert_eq!(delay.ping, Some(4));
            assert_eq!(delay.display, wait_us.map(|us| f64::from(us) / 1000.));
            assert!(!delay.partial);
        }
        // Say so when the PC leaves out its share.
        assert!(playing(0).delay().partial);
        assert!(Hud::default().delay().total.is_none());
    }

    #[test]
    fn verdict_blames_this_end_only_for_a_weak_signal() {
        let mut hud = playing(30);
        assert_eq!(hud.verdict().title, "Running smoothly");
        hud.display_wait_us = Some(24_999);
        assert!(hud.verdict().ok);
        hud.display_wait_us = Some(25_000);
        assert_eq!(hud.verdict().title, "Display delay is high");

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
            assert_eq!(verdict.title, "Video is getting lost");
            assert!(!verdict.ok);
            assert_eq!(verdict.advice.contains("signal here"), here);
        }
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
        assert_eq!(hud.verdict().title, "Running well now");
        for _ in 0..TICKS - 1 {
            hud.recent_seconds.tick(60., 60);
        }
        assert_eq!(hud.recent_seconds.total(), 2);
        hud.recent_seconds.tick(60., 60);
        assert_eq!(hud.recent_seconds.total(), 0);
        assert_eq!(hud.recent_seconds.ticks.len(), TICKS);
    }
}
