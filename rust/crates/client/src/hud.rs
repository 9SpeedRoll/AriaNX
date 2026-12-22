//! In-stream HUD. Call observe at telemetry cadence, update on every
//! presentation, and draw only if the menu layer or HUD changed.
use artemis_benchmark::{normalize_fps, Summary, SAMPLE_INTERVAL_MS};
use artemis_display::{Frame, Labels, Mode};
use artemis_overlay::{Overlay, Page};
use artemis_playback::telemetry::{Link, Metrics, RuntimeMetadata};
use std::collections::VecDeque;

mod flow;
pub use flow::Stage;
mod fresh;
mod graph;
mod loss;

const POINTS: usize = 30;
type Color = [u8; 4];
const WHITE: Color = [250, 249, 255, 255];
const MUTED: Color = [189, 186, 205, 255];
const GREEN: Color = [105, 231, 184, 255];
const PINK: Color = [255, 167, 204, 255];
const BLUE: Color = [130, 200, 255, 255];
const RULE: Color = [69, 67, 86, 255];

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Hidden,
    Debug(i32),
    Performance,
}

#[derive(Default)]
pub struct Hud {
    flow: flow::Flow,
    pub(crate) loss: loss::Loss,
    fresh: fresh::History,
    log: crate::debug_view::DebugView,
    stats_visible: bool,
    mode: Mode,
    view: View,
    labels: Labels,
    transparent: Option<Frame>,
    debug_lines: Vec<String>,
    pub(crate) probe_lines: Vec<String>,
    pub(crate) route: Option<String>,
    pub(crate) udp_active: Option<bool>,
    previous: Vec<String>,
    anchor: Option<i32>,
    sample: Metrics,
    time: Option<u64>,
    dirty: bool,
    history: VecDeque<[f32; 3]>,
    target_fps: i32,
    jitter_since: Option<u64>,
    running: bool,
    summary: Summary,
    last_summary: Option<u64>,
}

impl Hud {
    /// Keep the last 30 refreshes, including while the menu is closed.
    pub fn observe(&mut self, now_ms: u64, metrics: &Metrics) {
        if self
            .time
            .is_some_and(|prev| now_ms.saturating_sub(prev) < SAMPLE_INTERVAL_MS)
        {
            return;
        }
        let mut next = *metrics;
        let elapsed = self
            .time
            .replace(now_ms)
            .map_or(0, |t| now_ms.saturating_sub(t));
        let previous = self.flow.stage;
        self.flow.sample(&self.sample, &mut next, elapsed);
        if previous != self.flow.stage {
            self.log
                .push(crate::debug_view::Event::VideoGap(self.flow.stage));
        }
        // RTT variation comes from the transport. Frame arrival intervals
        // also reflect an idle desktop or a variable-rate encoder.
        if next
            .network
            .and_then(|n| n.round_trip)
            .is_some_and(|r| r.variance_ms >= 20)
        {
            if elapsed > 1000 {
                self.jitter_since = None;
            }
            self.jitter_since.get_or_insert(now_ms);
        } else {
            self.jitter_since = None;
        }
        self.sample = next;
        let decode = next.snapshot.decode;
        if self.history.len() == POINTS {
            self.history.pop_front();
        }
        self.history.push_back([
            decode.received_fps as f32,
            decode.decoded_fps as f32,
            metrics.device.map_or(0.0, |d| d.link.signal()),
        ]);
        self.dirty = true;
    }

    /// Called on the existing telemetry tick, outside the presentation path.
    pub fn recover(
        &mut self,
        now_ms: u64,
        since_display: std::time::Duration,
        send: impl FnOnce() -> bool,
    ) -> Option<u8> {
        if !self.flow.recover(now_ms, since_display, send) {
            return None;
        }
        self.log
            .push(crate::debug_view::Event::Keyframe(self.flow.requests));
        Some(self.flow.requests)
    }

    /// Force an upload to a newly opened renderer without losing history.
    pub fn reset(&mut self) {
        self.dirty = true;
    }

    /// The performance dashboard is beside the menu. Debug text is only
    /// drawn over unobstructed video so it cannot obscure menu actions.
    pub fn update(&mut self, mode: Mode, overlay: &Overlay, corner: i32) -> bool {
        let live = overlay.live();
        let next = match overlay.page() {
            Page::Performance => View::Performance,
            Page::Closed if live.debug || live.logs => {
                View::Debug(if (0..4).contains(&corner) { corner } else { 0 })
            }
            _ => View::Hidden,
        };
        let benchmark = &overlay.benchmark;
        let log_changed = (self.dirty || self.log.enabled() != live.logs)
            && self.log.update(live.logs, &self.sample);
        let changed = next != self.view || mode != self.mode || self.stats_visible != live.debug;
        self.stats_visible = live.debug;
        if log_changed || changed {
            // Otherwise disabling just one panel can leave stale pixels in
            // the shared transparent frame. Both panels can move together.
            self.anchor = None;
        }
        let running = benchmark.running();
        let count = benchmark.sample_count();
        let now = self.time.unwrap_or(0);
        // Percentile calculation sorts the samples. Never repeat it at video FPS.
        let summarize = next == View::Performance
            && (running != self.running
                || (count != self.summary.sample_count
                    && (!running
                        || changed
                        || self
                            .last_summary
                            .is_none_or(|t| now.saturating_sub(t) >= 1000))));
        if summarize {
            self.summary = benchmark.snapshot();
            self.running = running;
            self.last_summary = Some(now);
        }
        self.target_fps = live.profile.fps.max(1);
        if matches!(next, View::Debug(_)) && (changed || self.dirty) {
            // FrameQueue::new retains five extra positions for bursts.
            let capacity = live.profile.frames_queue_size.clamp(1, 16) as usize + 5;
            if live.debug {
                self.debug_lines = debug_lines(&self.sample, capacity);
                self.debug_lines.extend(self.route.iter().cloned());
                if self.loss.available() {
                    self.debug_lines.push(format!(
                        "{} {} | {}",
                        self.loss.title(),
                        self.loss.value(),
                        self.loss.summary()
                    ));
                }
                self.debug_lines.extend(self.probe_lines.iter().cloned());
                let state = match self.flow.stage {
                    Stage::Live => "Fresh frame",
                    stage => self.stage_label(stage),
                };
                self.debug_lines.push(format!(
                    "{state} | Last shown {} ms ago | Keyframes queued this gap: {}",
                    self.flow.age.as_millis(),
                    self.flow.requests
                ));
                if self.fresh.has_samples() {
                    self.debug_lines.extend(self.fresh.lines());
                }
            } else {
                self.debug_lines.clear();
            }
        }
        self.view = next;
        self.mode = mode;
        let dirty = std::mem::take(&mut self.dirty);
        changed || summarize || ((dirty || log_changed) && next != View::Hidden)
    }

    /// Pass a freshly drawn mutable menu only on a dirty tick. The only
    /// standalone framebuffer is lazily allocated when Debug is enabled.
    pub fn draw<'a>(&'a mut self, menu: Option<&'a mut Frame>) -> Option<&'a Frame> {
        match self.view {
            View::Performance => {
                let frame = menu?;
                self.performance(frame);
                Some(frame)
            }
            View::Debug(corner) if menu.is_none() => {
                if self
                    .transparent
                    .as_ref()
                    .is_none_or(|f| f.mode() != self.mode)
                {
                    self.transparent = Some(Frame::new(self.mode));
                    self.anchor = None;
                }
                let frame = self.transparent.as_mut()?;
                if self.anchor != Some(corner) || self.debug_lines.len() != self.previous.len() {
                    frame.rgba_mut().fill(0);
                    self.previous.clear();
                    self.anchor = Some(corner);
                }
                debug(
                    frame,
                    &mut self.labels,
                    &self.debug_lines,
                    &self.previous,
                    corner,
                );
                self.previous.clone_from(&self.debug_lines);
                self.log.draw(frame, corner ^ 3);
                Some(frame)
            }
            _ => menu.map(|f| &*f),
        }
    }

    fn stage_label(&self, stage: Stage) -> &'static str {
        match (stage, self.udp_active) {
            (Stage::Receive, Some(false)) => "Video UDP silent",
            (Stage::Receive, Some(true)) => "UDP, no frame",
            _ => stage.label(),
        }
    }

    fn network_status(&self) -> (&'static str, Color) {
        if self.loss.high() {
            ("Check stream: loss", PINK)
        } else if self
            .jitter_since
            .zip(self.time)
            .is_some_and(|(start, now)| now.saturating_sub(start) >= 2000)
        {
            ("Check stream: jitter", PINK)
        } else if self.loss.sampled() || self.sample.network.and_then(|n| n.round_trip).is_some() {
            ("Healthy", GREEN)
        } else {
            ("Sampling", MUTED)
        }
    }

    fn performance(&mut self, f: &mut Frame) {
        // Keep the complete 510 px controller/touch panel on the left.
        f.fill_rect([570, 34, 674, 652], [12, 12, 20, 245]);
        f.fill_rect([572, 36, 670, 648], [30, 29, 43, 248]);
        let m = self.sample;
        let s = m.snapshot;
        let d = s.decode;
        let q = s.queue;
        let ready = s.pipeline.first_present.is_some();
        let (status, accent) = if !ready {
            ("Waiting for video", MUTED)
        } else if self.flow.stage != Stage::Live {
            (self.stage_label(self.flow.stage), PINK)
        } else {
            self.network_status()
        };
        let mut text = |x, y, width, size, color, right, label: &str| {
            self.labels
                .draw(f, [x, y, width], label, size, color, right);
        };
        text(596, 48, 390, 29, WHITE, false, "Stream Performance");
        if let Some(path) = self.route.as_deref() {
            text(596, 81, 620, 17, WHITE, false, path);
        }
        text(988, 61, 228, 21, accent, true, status);
        let value = |v: f64| {
            if ready {
                format!("{v:.1}")
            } else {
                "–".into()
            }
        };
        for (i, (title, number, color)) in [
            ("Rendered FPS", value(s.render.rendered_fps), WHITE),
            ("Bitrate (Mbps)", value(d.video_mbps), WHITE),
            (
                if self.loss.available() {
                    self.loss.title()
                } else {
                    "Frame gaps"
                },
                if self.loss.available() {
                    self.loss.value()
                } else {
                    self.flow
                        .loss
                        .map_or_else(|| "–".into(), |loss| format!("{loss:.2}%"))
                },
                accent,
            ),
            (
                "Stream RTT",
                m.network
                    .and_then(|n| n.round_trip)
                    .map_or_else(|| "–".into(), |r| format!("{} ms", r.ms)),
                WHITE,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 596 + i * 159;
            text(x, 106, 154, 18, MUTED, false, title);
            text(x, 129, 154, 27, color, false, &number);
        }
        let link = m.device.map_or(Link::Unknown, |dev| dev.link);
        let signal = link.label();
        for (i, (title, number, color)) in [
            ("Received", format!("{} FPS", value(d.received_fps)), BLUE),
            ("Decoded", format!("{} FPS", value(d.decoded_fps)), GREEN),
            (
                if link == Link::Ethernet {
                    "Connection"
                } else {
                    "Wi-Fi signal"
                },
                signal,
                PINK,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 179 + i * 58;
            self.labels
                .draw(f, [596, y + 13, 126], title, 19, WHITE, false);
            self.labels
                .draw(f, [1082, y + 13, 134], &number, 20, color, true);
            let levels = self.history.iter().map(|point| {
                if i == 2 {
                    point[i]
                } else {
                    normalize_fps(point[i], self.target_fps)
                }
            });
            graph::draw(f, y, color, levels);
        }
        if self.loss.available() {
            self.labels
                .draw(f, [596, 341, 620], &self.loss.summary(), 16, WHITE, false);
        }
        let mut row = |x, y, caption: &str, detail: String| {
            self.labels.draw(f, [x, y, 136], caption, 18, MUTED, false);
            self.labels
                .draw(f, [x + 131, y, 165], &detail, 18, WHITE, true);
        };
        row(
            596,
            363,
            "Queue",
            format!(
                "{} / {} · {:.1} ms",
                q.depth, s.queue_target, s.pipeline.queue_wait.mean
            ),
        );
        row(
            596,
            391,
            "Decode",
            format!("{:.2} ms", d.current.decoding_ms),
        );
        row(
            596,
            419,
            "Pipeline",
            format!("{:.2} ms", s.pipeline.client_pipeline.mean),
        );
        if self.flow.stage != Stage::Live {
            row(
                596,
                447,
                "Last frame",
                format!(
                    "{:.1}s ago / {} IDR",
                    self.flow.age.as_secs_f64(),
                    self.flow.requests
                ),
            );
        } else {
            row(
                596,
                447,
                "Host latency",
                m.host_latency_ms
                    .map_or_else(|| "–".into(), |ms| format!("{ms:.2} ms")),
            );
        }
        let device = m.device.unwrap_or_default();
        row(
            920,
            363,
            "Mode",
            match self.mode {
                Mode::Handheld => "Handheld",
                Mode::Docked => "Docked",
            }
            .into(),
        );
        row(920, 391, "Battery", device.battery_label());
        row(
            920,
            419,
            "CPU / GPU",
            format!(
                "{} / {}",
                RuntimeMetadata::clock_label(device.cpu_clock_hz).trim_end_matches(" MHz"),
                RuntimeMetadata::clock_label(device.gpu_clock_hz)
            ),
        );
        row(
            920,
            447,
            "Memory",
            RuntimeMetadata::clock_label(device.memory_clock_hz),
        );
        for (i, line) in self.fresh.lines().iter().enumerate() {
            self.labels
                .draw(f, [596, 475 + 21 * i, 620], line, 17, WHITE, false);
        }
        self.labels
            .draw(f, [596, 550, 128], "Fresh gaps", 18, MUTED, false);
        self.labels.draw(
            f,
            [1084, 550, 132],
            &format!("0–{:.0} ms", 3000.0 / self.target_fps as f32),
            17,
            MUTED,
            true,
        );
        graph::draw(f, 540, GREEN, self.fresh.levels(self.target_fps));
        f.fill_rect([596, 589, 620, 1], RULE);
        let b = &self.summary;
        let status = if self.running {
            "Recording"
        } else if b.sample_count > 0 {
            "Complete"
        } else {
            "Ready"
        };
        self.labels
            .draw(f, [596, 597, 180], "Benchmark", 19, WHITE, false);
        self.labels.draw(
            f,
            [1050, 597, 166],
            status,
            18,
            if self.running { GREEN } else { PINK },
            true,
        );
        if b.sample_count == 0 {
            let hint = if self.running {
                "Waiting for the first presented frame"
            } else {
                "Start a benchmark to measure stream stability."
            };
            self.labels.draw(f, [596, 626, 620], hint, 18, MUTED, false);
        } else {
            self.labels.draw(
                f,
                [740, 597, 94],
                &format!("{:.0} / 100", b.stability_score),
                17,
                PINK,
                false,
            );
            self.labels.draw(
                f,
                [837, 597, 208],
                &format!("{} samples · {:.1} s", b.sample_count, b.duration_seconds),
                17,
                WHITE,
                true,
            );
            let source = b
                .cadence
                .and_then(|c| c.rtp_fps())
                .map_or_else(String::new, |fps| format!("Source {fps:.2} FPS    "));
            let quick = b
                .cadence
                .filter(|c| c.recovered_runs != 0)
                .map_or_else(String::new, |c| {
                    format!("    Within 5 ms {}/{}", c.quick_runs, c.recovered_runs)
                });
            self.labels.draw(
                f,
                [596, 619, 620],
                &format!(
                    "{source}Median {:.1}    Decode p99 {:.2} ms    Gaps {:.2}%",
                    b.rendered_fps.median, b.decode_ms.p99, b.network_drop_percent
                ),
                17,
                WHITE,
                false,
            );
            self.labels.draw(
                f,
                [596, 641, 620],
                &format!(
                    "Empty checks {}{quick}    Skips {}    Resyncs {}",
                    b.counters.queue_underflows,
                    b.counters.queue_skipped_frames,
                    b.counters.queue_resyncs
                ),
                17,
                MUTED,
                false,
            );
        }
    }
}

fn debug_lines(m: &Metrics, capacity: usize) -> Vec<String> {
    let s = m.snapshot;
    let d = s.decode;
    let r = s.render;
    let q = s.queue;
    let mut lines = vec![
        format!("Estimated host PC frame rate: {:.2} FPS", d.host_fps),
        format!(
            "Incoming frame rate from network: {:.2} FPS",
            d.received_fps
        ),
        format!("Decoding frame rate: {:.2} FPS", d.decoded_fps),
        format!("Rendering frame rate: {:.2} FPS", r.rendered_fps),
        format!(
            "Missing frame numbers (session): {}",
            d.network_dropped_frames
        ),
        format!(
            "Average receive time: {:.2} | {:.2} ms",
            d.current.receive_ms, d.session.receive_ms
        ),
        format!(
            "Average decode time: {:.2} | {:.2} ms",
            d.current.decoding_ms, d.session.decoding_ms
        ),
        format!(
            "Average decoder delay: {:.2} | {:.2} ms",
            d.current.decoder_delay_ms, d.session.decoder_delay_ms
        ),
        format!("Average rendering time: {:.2} ms", r.render.mean_ms),
    ];
    if let Some(rate) = s.delivery.and_then(|d| d.steady_fps) {
        lines[0].push_str(&format!("    Source (RTP): {rate:.2} FPS"));
    }
    if r.gpu.frames > 0 {
        lines.push(format!("Average GPU render time: {:.2} ms", r.gpu.mean_ms));
    }
    if r.post_process.frames > 0 {
        lines.push(format!(
            "Average post-processing pass time: {:.2} ms (D {:.2} | U {:.2} | S {:.2})",
            r.post_process.mean_ms, r.dither.mean_ms, r.upscale.mean_ms, r.sharpen.mean_ms
        ));
    }
    lines.extend([
        format!(
            "Empty queue checks | skipped: {} | {}",
            q.empty,
            q.dropped()
        ),
        format!(
            "Queue overflow | paced skips: {} | {}",
            q.overflow, q.skipped
        ),
        format!(
            "Scheduled holds {} | Presented {}",
            q.scheduled_holds, m.presented
        ),
        format!(
            "Playout resyncs | queue input: {} | {:.2} FPS",
            q.resyncs, q.source_fps
        ),
        format!("Max pushes between draws: {}", q.max_push_burst),
        format!(
            "Frames queue depth | target | capacity: {} | {} | {}",
            q.depth, s.queue_target, capacity
        ),
    ]);
    lines
}

fn debug(f: &mut Frame, labels: &mut Labels, lines: &[String], previous: &[String], corner: i32) {
    let right = corner % 2 == 1;
    let top = if corner >= 2 {
        700usize.saturating_sub(22 * lines.len())
    } else {
        30
    };
    for (i, line) in lines.iter().enumerate() {
        if previous.get(i) == Some(line) {
            continue;
        }
        let y = top + i * 22;
        if !previous.is_empty() {
            f.fill_rect([18, y - 1, 1244, 22], [0; 4]);
        }
        for (x, dy) in [(19, 1), (21, 1), (20, 0), (20, 2)] {
            labels.draw(f, [x, y + dy - 1, 1240], line, 20, [0, 0, 0, 230], right);
        }
        labels.draw(f, [20, y, 1240], line, 20, [0, 255, 0, 255], right);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_overlay::{Action, Capabilities};
    use artemis_settings::Settings;

    fn menu() -> Overlay {
        let mut settings = Settings::default();
        settings.global.show_performance_tab = true;
        let host = artemis_host::parse_server_info(
            r#"<root status_code="200"><appversion>7.1.0</appversion><PairStatus>1</PairStatus><currentgame>1</currentgame><state>BUSY</state><ServerCodecModeSupport>1</ServerCodecModeSupport></root>"#,
        ).unwrap();
        let mut menu = Overlay::new(
            &settings,
            settings.stream.clone(),
            &host,
            Capabilities::default(),
        );
        menu.show(Page::Quick);
        menu.select_tab(Page::Performance);
        menu
    }

    #[test]
    #[ignore = "wall-clock 60 Hz HUD replay, run with --release --nocapture"]
    fn paced_dashboard() {
        use artemis_playback::telemetry::Transport;
        use std::time::{Duration, Instant};
        let overlay = menu();
        let mode = Mode::Handheld;
        let mut frame = Frame::new(mode);
        let mut hud = Hud::default();
        let mut metrics = Metrics::default();
        hud.observe(0, &metrics);
        assert!(hud.update(mode, &overlay, 0));
        hud.draw(Some(&mut frame)).unwrap();
        for enabled in [false, true] {
            let start = Instant::now();
            let mut previous = start;
            let mut costs = Vec::with_capacity(600);
            let mut gaps = Vec::with_capacity(600);
            let mut draws = 0;
            for i in 1..=600u64 {
                let due = start + Duration::from_nanos(i * 1_000_000_000 / 60);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                let t = Instant::now();
                if enabled {
                    metrics.presented = i;
                    if i % 15 == 0 {
                        hud.loss.observe(i * 1000 / 60, [450,380,385,4,1,460,10]);
                    }
                    hud.observe(i * 1000 / 60, &metrics);
                    if hud.update(mode, &overlay, 0) {
                        hud.draw(Some(&mut frame)).unwrap();
                        draws += 1;
                    }
                }
                let now = Instant::now();
                if enabled {
                    let at = now - start;
                    let unit = Transport {
                        submitted: at.saturating_sub(Duration::from_millis(3 + i % 10)),
                        host_latency_tenths_ms: 32,
                        receive_us: 100,
                        enqueue_us: 600,
                        ..Default::default()
                    };
                    hud.fresh(at, Some(unit), Some(4), [i, 2 * i, 3 * i]);
                }
                costs.push(t.elapsed().as_micros());
                gaps.push((now - previous).as_micros());
                previous = now;
            }
            gaps.sort_unstable();
            costs.sort_unstable();
            println!("HUD {enabled} draws {draws} work mean/p99/max us {}/{}/{} interval mean/p99/max us {}/{}/{} low1 {:.2} over25ms {}",costs.iter().sum::<u128>()/600,costs[593],costs[599],gaps.iter().sum::<u128>()/600,gaps[593],gaps[599],6e6/gaps[594..].iter().sum::<u128>() as f64,gaps.iter().filter(|&&g|g>25000).count());
            assert_eq!(draws, if enabled { 40 } else { 0 });
        }
    }

    #[test]
    fn quiet_desktop_and_network_warnings_are_independent() {
        use artemis_playback::telemetry::{NetworkReadings, RoundTrip};
        let mut h = Hud {
            target_fps: 60,
            ..Default::default()
        };
        let mut m = Metrics::default();
        m.snapshot.render.rendered_fps = 35.;
        h.observe(0, &m);
        assert_eq!(h.network_status().0, "Sampling");
        h.loss.observe(0, [0, 0, 100, 0, 0, 100, 0]);
        assert_eq!(h.network_status().0, "Healthy");
        m.snapshot.render.rendered_fps = 60.;
        m.network = Some(NetworkReadings {
            round_trip: Some(RoundTrip {
                ms: 50,
                variance_ms: 25,
            }),
            ..Default::default()
        });
        h.observe(1000, &m);
        assert_eq!(h.network_status().0, "Healthy");
        h.observe(2000, &m);
        h.observe(3000, &m);
        assert_eq!(h.network_status().0, "Check stream: jitter");
        m.network = None;
        h.observe(4000, &m);
        assert_eq!(h.network_status().0, "Healthy");
        h.loss.observe(4000, [0, 0, 100, 0, 0, 100, 6]);
        assert_eq!(h.network_status().0, "Check stream: loss");
        h.loss.observe(9500, [0, 0, 100, 0, 0, 100, 0]);
        assert_eq!(h.network_status().0, "Healthy");
    }

    #[test]
    fn live_overlay_reports_stall_recovery_and_an_unknown_loss_window() {
        use artemis_playback::telemetry::{FrameStamp, Transport};
        use std::time::Duration;
        let mut overlay = menu();
        overlay.activate(Action::Logs);
        overlay.back();
        let mut hud = Hud::default();
        let stamp = FrameStamp {
            number: Some(1),
            elapsed: Duration::from_secs(1),
        };
        let mut m = Metrics {
            sampled_at: stamp.elapsed,
            received: 1,
            decoded: 1,
            presented: 1,
            last_received: Some(Transport {
                submitted: stamp.elapsed,
                ..Default::default()
            }),
            last_decoded: Some(stamp),
            last_presented: Some(stamp),
            ..Default::default()
        };
        hud.observe(1000, &m);
        hud.update(Mode::Handheld, &overlay, 0);
        m.sampled_at += Duration::from_millis(1500);
        hud.observe(2500, &m);
        assert_eq!(hud.flow.loss, None);
        assert_eq!(
            hud.recover(2500, Duration::from_millis(1500), || true),
            Some(1)
        );
        assert!(hud.update(Mode::Handheld, &overlay, 0));
        assert!(hud.log.console().contains("No new input frames"));
        assert!(hud.log.console().contains("Keyframe request #1 queued"));
        m.sampled_at += Duration::from_millis(250);
        m.presented += 1;
        m.last_presented = Some(FrameStamp {
            elapsed: m.sampled_at,
            number: Some(2),
        });
        hud.observe(2750, &m);
        assert!(hud.log.console().contains("Video resumed"));
        assert_eq!(hud.flow.requests, 0);
    }

    #[test]
    fn sampled_dashboard_reuses_menu_and_only_redraws_on_change() {
        let mut overlay = menu();
        let mut hud = Hud::default();
        let mode = Mode::Handheld;
        let mut frame = Frame::new(mode);
        let pixels = frame.rgba().as_ptr();
        hud.observe(0, &Metrics::default());
        assert!(hud.update(mode, &overlay, 0));
        let result = hud.draw(Some(&mut frame)).unwrap();
        assert_eq!(result.rgba().as_ptr(), pixels);
        assert!(hud.transparent.is_none());
        hud.observe(249, &Metrics::default());
        assert!(!hud.update(mode, &overlay, 0));
        hud.observe(250, &Metrics::default());
        assert!(hud.update(mode, &overlay, 0));
        overlay.benchmark.start(60);
        assert!(hud.update(mode, &overlay, 0));
        assert!(!hud.update(mode, &overlay, 0));
        overlay.benchmark.stop();
        assert!(hud.update(mode, &overlay, 0));
        overlay.back();
        assert!(hud.update(mode, &overlay, 0));
        assert!(hud.draw(None).is_none());
    }

    #[test]
    fn logs_and_stats_can_be_toggled_independently_without_stale_pixels() {
        let mut overlay = menu();
        let mut hud = Hud::default();
        overlay.activate(Action::Logs);
        overlay.back();
        assert!(hud.update(Mode::Handheld, &overlay, 0));
        assert!(hud.debug_lines.is_empty());
        let log_only = hud.draw(None).unwrap().rgba().to_vec();
        assert!(log_only.iter().any(|v| *v != 0));
        assert!(!hud.update(Mode::Handheld, &overlay, 0));
        overlay.show(Page::Quick);
        overlay.select_tab(Page::Performance);
        overlay.activate(Action::Debug);
        overlay.back();
        assert!(hud.update(Mode::Handheld, &overlay, 0));
        assert!(hud.draw(None).unwrap().rgba() != log_only);
        overlay.show(Page::Quick);
        overlay.select_tab(Page::Performance);
        overlay.activate(Action::Logs);
        overlay.back();
        assert!(hud.update(Mode::Handheld, &overlay, 0));
        let mut fresh = Hud::default();
        fresh.update(Mode::Handheld, &overlay, 0);
        assert!(hud.draw(None).unwrap().rgba() == fresh.draw(None).unwrap().rgba());
    }

    #[test]
    fn partial_debug_refresh_matches_fresh_draw_after_value_shrinks() {
        let mut overlay = menu();
        overlay.activate(Action::Debug);
        overlay.back();
        let mut hud = Hud::default();
        let mut metrics = Metrics {
            presented: 100_000,
            ..Metrics::default()
        };
        hud.observe(0, &metrics);
        hud.update(Mode::Docked, &overlay, 3);
        hud.draw(None).unwrap();
        metrics.presented = 2;
        hud.observe(250, &metrics);
        hud.update(Mode::Docked, &overlay, 3);
        let mut fresh = Hud::default();
        fresh.observe(250, &metrics);
        fresh.update(Mode::Docked, &overlay, 3);
        assert!(hud.draw(None).unwrap().rgba() == fresh.draw(None).unwrap().rgba());
    }

    #[test]
    fn debug_uses_configured_corners_and_releases_the_layer_on_hide() {
        let mut overlay = menu();
        overlay.activate(Action::Debug);
        overlay.back();
        let mut hud = Hud::default();
        let mut first = None;
        for corner in 0..4 {
            assert!(hud.update(Mode::Handheld, &overlay, corner));
            let frame = hud.draw(None).unwrap();
            assert_eq!(
                *first.get_or_insert(frame.rgba().as_ptr()),
                frame.rgba().as_ptr()
            );
            let mut bounds = [usize::MAX, usize::MAX, 0, 0];
            for (i, pixel) in frame.rgba().as_chunks::<4>().0.iter().enumerate() {
                if pixel[3] != 0 {
                    bounds[0] = bounds[0].min(i % 1280);
                    bounds[1] = bounds[1].min(i / 1280);
                    bounds[2] = bounds[2].max(i % 1280);
                    bounds[3] = bounds[3].max(i / 1280);
                }
            }
            assert_eq!(bounds[0] < 30, corner % 2 == 0);
            assert_eq!(bounds[2] > 1250, corner % 2 == 1);
            assert_eq!(bounds[1] < 40, corner < 2);
            assert_eq!(bounds[3] > 690, corner >= 2);
            assert!(!hud.update(Mode::Handheld, &overlay, corner));
        }
        hud.reset();
        assert!(hud.update(Mode::Handheld, &overlay, 3));
        assert!(hud.update(Mode::Docked, &overlay, 3));
        assert_eq!(hud.draw(None).unwrap().mode(), Mode::Docked);
        overlay.show(Page::Quick);
        assert!(hud.update(Mode::Docked, &overlay, 3));
        assert!(hud.draw(None).is_none());
    }
}
