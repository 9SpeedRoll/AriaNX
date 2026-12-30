//! In-stream HUD. Call observe at telemetry cadence, update on every
//! presentation, and draw only if the menu layer or HUD changed.
use artemis_benchmark::SAMPLE_INTERVAL_MS;
use artemis_display::{Frame, Labels, Mode};
use artemis_overlay::{ComparisonStatus, Overlay, Page};
use artemis_playback::telemetry::{Link, Metrics};
use std::collections::VecDeque;

mod compact;
mod comparison;
mod dashboard;
mod flow;
pub use flow::Stage;
mod fresh;
mod graph;
mod loss;
mod mini;
use mini::Badge;
mod mouse;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
pub(crate) use mouse::MouseCapture;
mod simple;
mod warning;

const POINTS: usize = 30;
type Color = [u8; 4];
const WHITE: Color = [250, 249, 255, 255];
const MUTED: Color = [189, 186, 205, 255];
const GREEN: Color = [105, 231, 184, 255];
const RULE: Color = [69, 67, 86, 255];
const PINK: Color = [255, 167, 204, 255];
const BLUE: Color = [130, 200, 255, 255];

fn draw_notice(
    frame: &mut Frame,
    labels: &mut Labels,
    bounds: [usize; 4],
    title: &str,
    detail: &str,
    accent: Color,
) {
    let [x, y, w, h] = bounds;
    frame.fill_rect(bounds, [22, 19, 33, 236]);
    frame.fill_rect([x, y, 4, h], accent);
    labels.draw(frame, [x + 18, y + 6, w - 28], title, 20, WHITE, false);
    labels.draw(frame, [x + 18, y + 32, w - 28], detail, 18, accent, false);
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Hidden,
    Debug(i32),
    Performance,
}

/// A moving menu follows the video while pictures keep arriving. A little
/// over one 60 Hz refresh, so ordinary jitter does not add a second draw.
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
const MOTION_GAP: std::time::Duration = std::time::Duration::from_millis(20);

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DashboardRefresh {
    Immediate,
    /// Draw a menu change now with the previous readings beside it. Refresh
    /// those after this picture, or leave them for the next fresh one.
    MenuFirst,
    WaitForVideo,
    AfterPresent,
}

// ENet's control-peer RTT covers the full transport path. Host processing is
// a separate running average of nonzero frameHostProcessingLatency reports.
// An RTT of 0 ms is valid, even when the host supplies no frame timing.
fn transport_rtt(m: &Metrics) -> Option<u32> {
    m.network.and_then(|n| n.round_trip).map(|r| r.ms)
}

fn rtt_label(ms: Option<u32>) -> String {
    ms.map_or_else(|| "N/A".into(), |v| format!("{v} ms"))
}

fn host_avg_tenths(m: &Metrics) -> Option<u32> {
    m.host_latency_ms.map(|ms| (ms * 10.).round() as u32)
}

fn host_avg_label(tenths: Option<u32>) -> String {
    tenths.map_or_else(|| "N/A".into(), |v| format!("{}.{} ms", v / 10, v % 10))
}

/// One sampled fresh submission. The GPU wait and the submit call start
/// together. Present starts when the submit call ends and overlaps the GPU.
/// The overlay blit and screen refresh come after the draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GpuTime {
    pub wait_us: u32,
    pub draw_us: u32,
    pub submit_us: u32,
    pub present_us: u32,
}

/// How the active Tailscale connection reaches the PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "horizon"), allow(dead_code))]
pub(crate) enum Tailscale {
    Direct,
    Derp,
    PeerRelay,
    Connecting,
    Unknown,
}

#[derive(Default)]
pub struct Hud {
    recent: compact::Window,
    flow: flow::Flow,
    pub(crate) loss: loss::Loss,
    fresh: fresh::History,
    log: crate::debug_view::DebugView,
    comparison: comparison::Banner,
    warning: warning::Banner,
    mouse: mouse::Notice,
    stats_visible: bool,
    fps_badge: Option<Badge>,
    fps_position: u8,
    badge_pending: bool,
    mode: Mode,
    view: View,
    labels: Labels,
    transparent: Option<Frame>,
    debug_lines: Vec<String>,
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    gpu_clock: Option<crate::presentation_delay::Calibration>,
    /// Newest retired sample since the last telemetry tick.
    pub(crate) gpu_latest: Option<GpuTime>,
    /// Reading for the current tick. Delay recovery supplies a typical one.
    pub(crate) gpu_recent: Option<GpuTime>,
    detailed: bool,
    recent_seconds: simple::Recent,
    pub(crate) display_queue: Option<[u64; 3]>,
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) probe_lines: Vec<String>,
    pub(crate) cpu_line: Option<String>,
    pub(crate) route: Option<String>,
    pub(crate) tailscale: Option<Tailscale>,
    pub(crate) usb_route: bool,
    pub(crate) udp_active: Option<bool>,
    previous: Vec<String>,
    anchor: Option<i32>,
    sample: Metrics,
    time: Option<u64>,
    dirty: bool,
    // Paint the live panel at telemetry cadence or when its view changes.
    // Scrolling the menu beside it must not advance the readings. Never reset
    // the revision, an older GPU surface may still hold a different panel.
    panel_stale: bool,
    panel_revision: u64,
    history: VecDeque<dashboard::Reading>,
    // Temporary timing diagnostic. Only a successfully opened renderer sets this.
    #[cfg(feature = "switch-display-sweep")]
    pub(crate) triple_buffer: Option<bool>,
    target_fps: i32,
    bitrate_kbps: i32,
    stream_label: String,
    results: Option<std::sync::Arc<artemis_overlay::ResultPage>>,
    stream_key: Option<(Option<artemis_benchmark::DecodedVideo>, i32, i32)>,
    jitter_since: Option<u64>,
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
        self.recent.observe(now_ms, metrics);
        self.warning.observe(
            metrics.queued_loss_warnings,
            metrics.connection_poor == Some(true),
        );
        if let Some([received, decoded, shown]) = self.recent.fps {
            next.snapshot.decode.received_fps = received;
            next.snapshot.decode.decoded_fps = decoded;
            next.snapshot.render.rendered_fps = shown;
        }
        self.sample = next;
        self.record_reading(elapsed);
        self.recent_seconds
            .tick(self.sample.snapshot.render.rendered_fps, self.target_fps);
        // A missed interval shows no reading instead of repeating an old one.
        self.gpu_recent = self.gpu_latest.take();
        self.dirty = true;
    }

    /// `None` while the raw USB mouse is off.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    #[cfg_attr(not(target_os = "horizon"), allow(dead_code))]
    pub(crate) fn raw_mouse(&mut self, state: Option<MouseCapture>) {
        self.mouse.observe(state);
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
        self.anchor = None;
        self.fps_badge = None;
    }

    /// The performance dashboard is beside the menu. Debug text is only
    /// drawn over unobstructed video so it cannot obscure menu actions.
    pub fn update(&mut self, mode: Mode, overlay: &Overlay, corner: i32) -> bool {
        self.update_video(mode, overlay, corner, true)
    }

    /// Passive readings can trail video by one picture. Keep them dirty until
    /// a successful presentation. Do not delay navigation or stall diagnostics.
    ///
    /// If hitches recur at 4 Hz, check the frame after each passive redraw.
    /// The simulation assumes ~0.1 ms of extra work per refresh after
    /// the review fixes.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn dashboard_refresh(
        &self,
        overlay: &Overlay,
        layer: &crate::layer::Layer,
        page: Option<&artemis_display::Page>,
        // Since the last fresh picture, and since the last draw of any kind.
        [since_frame, since_draw]: [std::time::Duration; 2],
        fresh: bool,
        drain_trace: bool,
    ) -> DashboardRefresh {
        use DashboardRefresh::*;
        // A swipe moves on every poll. Drawing each position over the same
        // picture spends display images on frames the screen cannot show.
        // The next picture carries the newest one. Button steps never wait.
        if !fresh
            && since_draw < MOTION_GAP
            && self.view == View::Performance
            && overlay.page().dashboard()
            && page.is_some_and(|p| p.scroll_position().is_some())
        {
            return WaitForVideo;
        }
        if self.dirty
            && self.view == View::Performance
            && overlay.page().dashboard()
            && self.results.is_none()
            && overlay.results.is_none()
            && since_frame < std::time::Duration::from_millis(100)
        {
            if !layer.readings_only(page) {
                // The detail switch changes both panels in the same picture.
                let split = page.is_some()
                    && !drain_trace
                    && self.detailed == overlay.live().detailed_stats;
                return if split { MenuFirst } else { Immediate };
            }
            if !fresh {
                return WaitForVideo;
            }
            // Passive traces record the refresh separately after the return.
            // Drain experiments control their own submissions and repeats.
            if !drain_trace {
                return AfterPresent;
            }
        }
        Immediate
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn debug_refresh_pending(&self, overlay: &Overlay) -> bool {
        self.dirty
            && matches!(self.view, View::Debug(_))
            && self.stats_visible
            && overlay.page() == Page::Closed
            && overlay.live().debug
    }

    pub(crate) fn update_video(
        &mut self,
        mode: Mode,
        overlay: &Overlay,
        corner: i32,
        fresh: bool,
    ) -> bool {
        let now = self.time.unwrap_or(0);
        self.comparison.extreme_total = overlay.extreme_total;
        let was_visible = self.comparison.visible();
        // Never spend a display slot redrawing a retained frame for a countdown tick.
        let banner_changed = (fresh || !overlay.comparison_status.running())
            && self.comparison.update(overlay.comparison_status, now);
        let warned = self.warning.visible();
        let warning_changed = fresh
            && self
                .warning
                .update(now, overlay.comparison_status.running());
        let noted = self.mouse.visible();
        let note_changed = fresh && self.mouse.update(now, overlay.comparison_status.running());
        let live = overlay.live();
        // Reuse the dashboard window. The full debug panel already includes FPS.
        let enabled = overlay.page() == Page::Closed && live.show_fps && !live.debug;
        self.badge_pending |= self.dirty;
        let badge = if !enabled {
            None
        } else if fresh && (self.badge_pending || self.fps_badge.is_none()) {
            self.badge_pending = false;
            Some(self.badge_reading())
        } else {
            self.fps_badge
        };
        let moved = badge.is_some() && self.fps_position != live.fps_position;
        self.fps_position = live.fps_position;
        let badge_changed = moved || self.fps_badge != badge;
        // A narrower strip must not leave part of the wider one behind.
        let badge_toggled = self.fps_badge.map(Badge::width) != badge.map(Badge::width);
        self.fps_badge = badge;
        let next = match overlay.page() {
            page if page.dashboard() => View::Performance,
            Page::Closed
                if badge.is_some()
                    || live.debug
                    || live.logs
                    || self.comparison.visible()
                    || self.warning.visible()
                    || self.mouse.visible() =>
            {
                View::Debug(if (0..4).contains(&corner) { corner } else { 0 })
            }
            _ => View::Hidden,
        };
        let log_changed = (self.dirty || self.log.enabled() != live.logs)
            && self.log.update(live.logs, &self.sample);
        let results = overlay
            .active_result()
            .filter(|_| next == View::Performance);
        let page_changed = self.results.as_ref().map(std::sync::Arc::as_ptr)
            != results.map(std::sync::Arc::as_ptr);
        if page_changed {
            self.results = results.cloned();
        }
        let changed = page_changed
            || next != self.view
            || mode != self.mode
            || self.detailed != live.detailed_stats
            || self.stats_visible != live.debug;
        self.detailed = live.detailed_stats;
        self.stats_visible = live.debug;
        if moved
            || badge_toggled
            || log_changed
            || changed
            || (was_visible && !self.comparison.visible())
            || (warned && !self.warning.visible())
            || (noted && !self.mouse.visible())
        {
            // Otherwise disabling just one panel can leave stale pixels in
            // the shared transparent frame. Both panels can move together.
            self.anchor = None;
        }
        self.target_fps = live.profile.fps.max(1);
        self.bitrate_kbps = live.profile.bitrate_kbps;
        if next == View::Performance || (matches!(next, View::Debug(_)) && live.debug) {
            let key = (
                self.sample.snapshot.decoded_video,
                self.target_fps,
                live.profile.bitrate_kbps,
            );
            if self.stream_key != Some(key) {
                self.stream_key = Some(key);
                self.stream_label = match key.0 {
                    Some(video) => {
                        let codec = video.codec.replace(" (H.265)", "");
                        let rate = if key.2 % 1000 == 0 {
                            format!("{} Mbps", key.2 / 1000)
                        } else {
                            format!("{} kbps", key.2)
                        };
                        format!(
                            "{}×{} @ {} FPS · {} · {}",
                            video.width, video.height, key.1, codec, rate
                        )
                    }
                    None => "Waiting for decoded video".into(),
                };
                self.dirty = true;
            }
        }
        if matches!(next, View::Debug(_)) && (changed || self.dirty) {
            if live.debug {
                self.debug_lines = self.compact_lines();
            } else {
                self.debug_lines.clear();
            }
        }
        self.view = next;
        self.mode = mode;
        let dirty = std::mem::take(&mut self.dirty);
        self.panel_stale |= changed || dirty;
        // A standalone countdown only needs one update per displayed second.
        let refresh = match next {
            View::Hidden => false,
            View::Performance => dirty && self.results.is_none(),
            View::Debug(_) => {
                badge_changed
                    || banner_changed
                    || warning_changed
                    || note_changed
                    || log_changed
                    || (dirty && (live.debug || live.logs))
            }
        };
        changed || refresh
    }

    #[cfg(test)]
    pub(crate) fn draw_layer<'a>(
        &'a mut self,
        layer: &'a mut crate::layer::Layer,
    ) -> Option<&'a Frame> {
        self.draw_upload(layer).0
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn draw_upload<'a>(
        &'a mut self,
        layer: &'a mut crate::layer::Layer,
    ) -> (Option<&'a Frame>, Option<[u64; 2]>) {
        // Only the live dashboard has two fixed opaque panels. Other overlays
        // retain the regular full alpha compositing path, including dialogs.
        if self.view == View::Performance && self.results.is_none() {
            let Some(canvas) = layer.dashboard() else {
                return (None, None);
            };
            if std::mem::take(&mut self.panel_stale) || canvas.cleared {
                self.performance(canvas.frame);
                self.panel_revision += 1;
            }
            let revisions = canvas.menu_revision.map(|menu| [menu, self.panel_revision]);
            return (Some(canvas.frame), revisions);
        }
        (self.draw(layer.draw()), None)
    }

    /// Pass a freshly drawn mutable menu only on a dirty tick. The only
    /// standalone framebuffer is shared by the banner, stats and log panel.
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
                let accent = self.status().1;
                let frame = self.transparent.as_mut()?;
                if self.anchor != Some(corner) || self.debug_lines.len() != self.previous.len() {
                    frame.rgba_mut().fill(0);
                    self.previous.clear();
                    self.anchor = Some(corner);
                }
                compact::debug(
                    frame,
                    &mut self.labels,
                    &self.debug_lines,
                    &self.previous,
                    corner,
                    accent,
                );
                self.previous.clone_from(&self.debug_lines);
                let mut log_corner = corner ^ 3;
                if let Some(badge) = self.fps_badge {
                    badge.draw(frame, &mut self.labels, self.fps_position);
                    if [0, 2, 6, 8][log_corner as usize] == self.fps_position {
                        log_corner ^= 2;
                    }
                }
                self.log.draw(frame, log_corner);
                self.comparison.draw(
                    frame,
                    &mut self.labels,
                    self.fps_badge.is_some() && self.fps_position == 1,
                );
                if !self.comparison.visible() {
                    self.warning.draw(
                        frame,
                        &mut self.labels,
                        self.bitrate_kbps,
                        self.fps_badge.is_some() && self.fps_position == 1,
                    );
                }
                self.mouse.draw(
                    frame,
                    &mut self.labels,
                    self.fps_badge.is_some() && self.fps_position == 7,
                );
                Some(frame)
            }
            _ => menu.map(|f| &*f),
        }
    }

    #[cfg(any(test, target_os = "horizon"))]
    pub(crate) fn standalone_region(&self) -> Option<[u32; 4]> {
        // A cropped upload replaces the whole layer. It is safe only when
        // every other pixel is transparent.
        if !matches!(self.view, View::Debug(_)) || self.stats_visible || self.log.enabled() {
            return None;
        }
        // Keep one surface and one blit. Include unchanged widgets too,
        // since set_badge replaces the entire previous overlay.
        let position = self.fps_badge.map(|_| self.fps_position);
        let below = position == Some(1);
        let banner = if self.comparison.visible() {
            Some(comparison::bounds(below))
        } else {
            self.warning.visible().then(|| warning::bounds(below))
        };
        let bounds = [
            self.fps_badge.map(|b| b.bounds(self.fps_position)),
            banner,
            self.mouse
                .visible()
                .then(|| mouse::bounds(position == Some(7))),
        ]
        .into_iter()
        .flatten()
        .reduce(|[x, y, w, h], [left, top, width, height]| {
            let (l, t) = (x.min(left), y.min(top));
            [
                l,
                t,
                (x + w).max(left + width) - l,
                (y + h).max(top + height) - t,
            ]
        })?;
        let width = self.mode.dimensions().0;
        Some(bounds.map(|v| (v * width / 1280) as u32))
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

    const STAGES: [(&'static str, Color); 10] = [
        ("Host", [186, 156, 255, 255]),
        ("Ping / 2", BLUE),
        ("Packets", [78, 218, 225, 255]),
        ("Queue", [255, 181, 102, 255]),
        ("Decode", GREEN),
        ("Wait", [255, 220, 105, 255]),
        ("Render", [255, 131, 126, 255]),
        // The path ends with Present or with the two GPU stages, never both.
        ("Present", PINK),
        ("GPU wait", [126, 104, 230, 255]),
        ("Draw", [232, 230, 242, 255]),
    ];

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn reset_gpu_reading(&mut self) {
        self.gpu_clock = None;
        self.gpu_latest = None;
    }

    // A retired slot can belong to a repeat or overlay. Its calibration
    // is still useful, but only show a marked fresh video submission.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn gpu_row(&mut self, row: &[i64; 20]) {
        if row[16] != 0 {
            self.gpu_clock = crate::presentation_delay::Calibration::read(row);
        }
        if row[2] == 1 && row[1] >= 0 && row[14] > 0 {
            // A rejected mark must not erase a valid one from this refresh.
            if let Some(gpu) = self.gpu_clock.and_then(|clock| clock.time(row)) {
                self.gpu_latest = Some(gpu);
            }
        }
    }

    fn performance(&mut self, f: &mut Frame) {
        // Replace every panel pixel once. The middle is always overwritten.
        // Fixed opaque geometry matches the native dashboard scissors and
        // permits the GPU to skip shading video hidden under either panel.
        let height = 652;
        let border = [12, 12, 20, 255];
        f.fill_rect([570, 34, 674, 2], border);
        f.fill_rect([570, 36, 2, height - 4], border);
        f.fill_rect([1242, 36, 2, height - 4], border);
        f.fill_rect([570, 32 + height, 674, 2], border);
        f.fill_rect([572, 36, 670, height - 4], [30, 29, 43, 255]);
        let mut text = |x, y, width, size, color, right, label: &str| {
            self.labels
                .draw(f, [x, y, width], label, size, color, right);
        };
        if let Some(page) = &self.results {
            let single = page.kind != artemis_overlay::ResultKind::Comparison;
            text(
                596,
                50,
                620,
                27,
                WHITE,
                false,
                if single {
                    "Benchmark results"
                } else {
                    "Pacing comparison"
                },
            );
            text(596, 93, 620, 18, GREEN, false, &page.heading);
            text(596, 125, 620, 17, MUTED, false, &page.context);
            let columns = [
                (596, 140),
                (738, 70),
                (812, 86),
                (902, 106),
                (1012, 92),
                (1108, 104),
            ];
            let headers = if single {
                ["Stage (ms)", "Avg", "Median", "p95", "p99", "Max"]
            } else {
                ["Preset", "FPS", "Delay", "Time p99", "Hitches", "Lost"]
            };
            for (i, label) in headers.iter().enumerate() {
                let (x, w) = columns[i];
                text(x, 184, w, 18, MUTED, i != 0, label);
            }
            for (row, values) in page.columns.iter().enumerate() {
                for (i, value) in values.iter().enumerate() {
                    let (x, w) = columns[i];
                    text(x, 223 + row * 44, w, 19, WHITE, i != 0, value);
                }
            }
            for (i, note) in page.notes.iter().enumerate() {
                text(
                    596,
                    420 + i * 39,
                    620,
                    18,
                    if i < 2 { GREEN } else { WHITE },
                    false,
                    note,
                );
            }
            text(
                596,
                595,
                620,
                16,
                MUTED,
                false,
                if single {
                    "Timing percentiles summarize samples taken about every 250 ms."
                } else {
                    "Delay = average client pipeline in ms, excluding network."
                },
            );
            text(
                596,
                622,
                620,
                16,
                MUTED,
                false,
                if single {
                    "Pipeline includes decode, queue wait and rendering."
                } else {
                    "Time p99 covers 99% of intervals between new frames (ms)."
                },
            );
            text(
                596,
                649,
                620,
                16,
                MUTED,
                false,
                if single {
                    if page.kind == artemis_overlay::ResultKind::Detail {
                        "The comparison uses individual frames for FPS and frame time."
                    } else {
                        "Compare all 4 modes shows time between new frames."
                    }
                } else {
                    "Lost = network frame drops. Conditions can vary by mode."
                },
            );
            return;
        }
        if self.detailed {
            self.live_panel(f);
        } else {
            self.simple_panel(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_overlay::{Action, Capabilities};
    use artemis_settings::Settings;

    include!("hud/upload_profile.rs");

    fn sampled(wait_us: u32) -> GpuTime {
        GpuTime {
            wait_us,
            draw_us: 1000,
            submit_us: 100,
            present_us: 900,
        }
    }

    #[test]
    fn latency_bar_keeps_available_stages_without_host_timing() {
        use artemis_playback::telemetry::Transport;
        use std::time::Duration;
        let overlay = menu();
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut hud = Hud::default();
            let mut frame = Frame::new(mode);
            let t = Duration::from_micros;
            let mut at = t(0);
            // Reuse the dashboard across startup, a valid estimate, expiry of
            // the last host sample and recovery, including a real zero RTT.
            for (tick, (host, rtt)) in [(0, None), (32, Some(4)), (0, Some(0)), (32, Some(4))]
                .into_iter()
                .enumerate()
            {
                for _ in 0..fresh::WINDOW {
                    at += t(16_667);
                    let unit = Transport {
                        submitted: at - t(7000),
                        host_latency_tenths_ms: host,
                        receive_us: 1000,
                        enqueue_us: 1500,
                        ..Default::default()
                    };
                    hud.fresh(
                        at,
                        Some(unit),
                        rtt,
                        [0, 0, 200],
                        [at - t(6700), at - t(3100), at - t(500)],
                    );
                }
                hud.observe(tick as u64 * 250, &Metrics::default());
                assert!(hud.update(mode, &overlay, 0));
                hud.draw(Some(&mut frame));
                let w = mode.dimensions().0;
                let row = w * (461 * w / 1280);
                let bar =
                    &frame.rgba().as_chunks::<4>().0[row + 596 * w / 1280..row + 1216 * w / 1280];
                // No GPU sample here, so the bar ends with the present call.
                assert!(!bar.contains(&Hud::STAGES[8].1) && !bar.contains(&Hud::STAGES[9].1));
                for (i, (_, color)) in Hud::STAGES[..8].iter().enumerate() {
                    assert_eq!(
                        bar.contains(color),
                        i >= 2 || host != 0,
                        "tick {tick}, stage {i}"
                    );
                }
                let (parts, complete) = hud.fresh.breakdown();
                let decode = bar.iter().filter(|&&c| c == Hud::STAGES[4].1).count();
                let expected = bar.len() as f64 * 3.6 / if host == 0 { 7.5 } else { 12.7 };
                assert!((decode as f64 - expected).abs() <= 2.);
                assert_eq!(complete, host != 0);
                assert_eq!(parts[0].is_some(), host != 0);
                assert_eq!(parts[1], rtt.map(|ms| f64::from(ms) / 2.));
                assert_eq!(hud.fresh.latest_pipeline(), "7.0 ms");
                assert!(!hud.update(mode, &overlay, 0));
            }
        }
    }

    #[test]
    fn rejected_gpu_mark_preserves_only_the_current_dashboard_reading() {
        let mut hud = Hud::default();
        let overlay = menu();
        let mode = Mode::Handheld;
        let mut frame = Frame::new(mode);
        hud.observe(0, &Metrics::default());
        assert!(hud.update(mode, &overlay, 0));
        hud.draw(Some(&mut frame));
        // Calibrated fresh submissions at 0 and 100 ms into the tick.
        for i in 0..2 {
            let submit = 19_200_000 + i * 1_920_000;
            let mut row = [0; 20];
            row[1] = i;
            row[2] = 1;
            row[8] = submit;
            row[10] = submit + 1920;
            row[11] = submit + 19_200;
            row[13] = submit + 1_920_000;
            row[14] = submit * 32 + 31_900 * 6144 / 10;
            row[15] = row[14] + if i == 0 { 614_400 } else { 0 };
            row[16] = row[13];
            row[17] = row[16] * 32;
            row[18] = row[16];
            hud.gpu_row(&row);
            hud.draw(Some(&mut frame)); // a navigation repaint between telemetry ticks
            assert_eq!(hud.gpu_recent, None);
            assert_eq!(hud.gpu_latest, Some(sampled(31_900)));
        }
        for (ms, reading) in [(250, Some(sampled(31_900))), (500, None)] {
            hud.observe(ms, &Metrics::default());
            assert!(hud.update(mode, &overlay, 0));
            hud.draw(Some(&mut frame));
            assert_eq!(hud.gpu_recent, reading);
            assert_eq!(hud.gpu_latest, None);
        }
    }

    #[test]
    fn pipeline_graph_and_readout_follow_the_dashboard_tick() {
        use std::time::Duration;
        let overlay = menu();
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut hud = Hud::default();
            let mut frame = Frame::new(mode);
            hud.observe(0, &Metrics::default());
            assert!(hud.update(mode, &overlay, 0));
            hud.fresh(Duration::ZERO, None, None, [0; 3], [Duration::ZERO; 3]);
            hud.draw(Some(&mut frame));
            for i in 1..=240 {
                let at = Duration::from_micros(i * 16_667);
                hud.fresh(
                    at,
                    Some(artemis_playback::telemetry::Transport {
                        submitted: at - Duration::from_micros(3500),
                        ..Default::default()
                    }),
                    None,
                    [0; 3],
                    [at; 3],
                );
            }
            assert_eq!(hud.gpu_recent, None);
            hud.gpu_latest = Some(sampled(31_895));
            hud.observe(249, &Metrics::default());
            assert!(!hud.update(mode, &overlay, 0));
            hud.observe(250, &Metrics::default());
            assert!(hud.update(mode, &overlay, 0));
            hud.draw(Some(&mut frame));
            assert_eq!(hud.gpu_recent, Some(sampled(31_895)));
            hud.gpu_latest = Some(sampled(340));
            hud.observe(499, &Metrics::default());
            assert!(!hud.update(mode, &overlay, 0));
            hud.observe(500, &Metrics::default());
            assert!(hud.update(mode, &overlay, 0));
            hud.draw(Some(&mut frame));
            assert_eq!(hud.gpu_recent, Some(sampled(340)));
            hud.draw(Some(&mut frame));
            assert_eq!(hud.gpu_recent, Some(sampled(340)));
            hud.observe(750, &Metrics::default());
            assert!(hud.update(mode, &overlay, 0));
            hud.draw(Some(&mut frame));
            assert_eq!(hud.gpu_recent, None);
            let width = mode.dimensions().0;
            let scale = |v| v * width / 1280;
            let has_ink = |x, y, w, h| {
                (scale(y)..scale(y + h)).any(|row| {
                    frame.rgba().as_chunks::<4>().0
                        [row * width + scale(x)..row * width + scale(x + w)]
                        .iter()
                        .any(|p| p[1] > 100)
                })
            };
            assert!(has_ink(580, 363, 30, 14));
            assert!(has_ink(580, 418, 30, 14));
            assert!(has_ink(596, 307, 180, 25));
            assert!(has_ink(990, 307, 180, 25));
            assert!(!has_ink(616, 367, 300, 58));
            assert!(has_ink(976, 380, 240, 20));
            assert!(!hud.update(mode, &overlay, 0));
        }
    }

    fn menu() -> Overlay {
        let mut settings = Settings::default();
        settings.detailed_stats = true;
        settings.global.show_developer_options = true;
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
    fn debug_readings_can_wait_for_fresh_video_after_opening() {
        let mut overlay = menu();
        overlay.activate(Action::Debug);
        overlay.back();
        let mut hud = Hud::default();
        hud.observe(0, &Metrics::default());
        assert!(!hud.debug_refresh_pending(&overlay));
        assert!(hud.update(Mode::Handheld, &overlay, 0));
        hud.observe(250, &Metrics::default());
        assert!(hud.debug_refresh_pending(&overlay));
        assert!(hud.update(Mode::Handheld, &overlay, 0));
        assert!(!hud.debug_refresh_pending(&overlay));
    }

    #[test]
    #[ignore = "run alone with --release --nocapture"]
    fn compact_debug_cost() {
        use std::time::{Duration, Instant};
        let mut overlay = menu();
        overlay.activate(Action::Debug);
        overlay.back();
        for stalls in [false, true] {
            let mut hud = Hud::default();
            let mut m = Metrics::default();
            let mut work = Vec::new();
            let mut elapsed = Duration::ZERO;
            for i in 1..=3600 {
                elapsed +=
                    Duration::from_micros(if stalls && i % 120 == 0 { 50000 } else { 16667 });
                m.sampled_at = elapsed;
                m.received = i;
                m.decoded = i;
                m.presented = i;
                m.snapshot.queue.skipped = i / 33;
                m.snapshot.pipeline.queue_wait.mean = (i % 19) as f64;
                m.snapshot.pipeline.client_pipeline.mean = 3. + (i % 19) as f64;
                m.last_presented = Some(artemis_playback::telemetry::FrameStamp {
                    number: None,
                    elapsed,
                });
                let start = Instant::now();
                hud.fresh(
                    elapsed,
                    Some(Default::default()),
                    Some(8),
                    [1000, 200, 50],
                    [elapsed; 3],
                );
                if i % 15 == 0 {
                    hud.observe(elapsed.as_millis() as u64, &m);
                }
                if hud.update(Mode::Handheld, &overlay, 0) {
                    std::hint::black_box(hud.draw(None));
                }
                if i > 300 {
                    work.push(start.elapsed().as_nanos() as u64);
                }
            }
            work.sort_unstable();
            println!(
                "debug stalls={stalls} mean/p99 us {:.2}/{:.2}",
                work.iter().sum::<u64>() as f64 / work.len() as f64 / 1000.,
                work[work.len() * 99 / 100] as f64 / 1000.
            );
        }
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
                        hud.loss
                            .observe(i * 1000 / 60, [450, 380, 385, 4, 1, 460, 10]);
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
                    hud.fresh(
                        at,
                        Some(unit),
                        Some(4),
                        [i, 2 * i, 3 * i],
                        [
                            unit.submitted,
                            unit.submitted + Duration::from_millis(1),
                            at.saturating_sub(Duration::from_millis(2)),
                        ],
                    );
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
    fn silent_start_distinguishes_missing_packets_from_incomplete_video() {
        let mut h = Hud::default();
        let mut m = Metrics::default();
        h.observe(0, &m);
        h.observe(250, &m);
        assert_eq!(h.flow.stage, Stage::Live);
        h.observe(500, &m);
        h.udp_active = Some(false);
        assert_eq!(h.status().0, "Video UDP silent");
        h.udp_active = Some(true);
        assert_eq!(h.status().0, "UDP, no frame");
        m.received = 1;
        h.observe(750, &m);
        assert_eq!(h.flow.stage, Stage::Live);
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
    fn comparison_history_repaints_on_navigation_and_returns_to_live_stats() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut overlay = menu();
            let mut hud = Hud::default();
            let mut frame = Frame::new(mode);
            for stamp in [8, 7, 8] {
                overlay.results = Some(
                    artemis_overlay::ResultPage {
                        details: Vec::new(),
                        kind: artemis_overlay::ResultKind::Comparison,
                        stamp,
                        heading: stamp.to_string(),
                        context: "1280x720".into(),
                        columns: Default::default(),
                        notes: Default::default(),
                    }
                    .into(),
                );
                assert!(hud.update(mode, &overlay, 0));
                assert!(hud.draw(Some(&mut frame)).is_some());
                assert!(!hud.update(mode, &overlay, 0));
            }
            overlay.back();
            assert_eq!(overlay.page(), Page::Performance);
            assert!(hud.update(mode, &overlay, 0));
            assert!(hud.results.is_none());
        }
    }

    #[test]
    fn passive_dashboard_waits_for_fresh_video_but_not_navigation_or_stalls() {
        use std::time::Duration;
        let overlay = menu();
        let mut hud = Hud::default();
        let mut layer = crate::layer::Layer::default();
        let build = || {
            let mut page = artemis_display::Page::rows("Performance", ["FPS", "Start", "Show FPS"]);
            page.layout = artemis_display::Layout::Overlay;
            page.rows[0].disabled = true;
            page.selected = 1;
            page
        };
        for mode in [Mode::Handheld, Mode::Docked] {
            assert!(layer.update(mode, Some(build())));
            assert!(hud.update_video(mode, &overlay, 0, true));
            for tick in 1..=4 {
                hud.observe(
                    (if mode == Mode::Handheld { 0 } else { 1000 }) + tick * 250,
                    &Metrics::default(),
                );
                let mut page = build();
                page.rows[0].detail = tick.to_string();
                use DashboardRefresh::*;
                let plan = |page, ms, fresh, drain_trace| {
                    hud.dashboard_refresh(
                        &overlay,
                        &layer,
                        page,
                        [Duration::from_millis(ms); 2],
                        fresh,
                        drain_trace,
                    )
                };
                assert_eq!(plan(Some(&page), 9, false, false), WaitForVideo);
                assert_eq!(plan(Some(&page), 9, true, false), AfterPresent);
                // A cancelled submission never consumed the dirty bit.
                assert_eq!(plan(Some(&page), 12, true, false), AfterPresent);
                assert_eq!(plan(Some(&page), 9, true, true), Immediate);
                assert_eq!(plan(Some(&page), 100, false, false), Immediate);
                let mut moved = build();
                moved.selected = 2;
                for fresh in [false, true] {
                    assert_eq!(plan(Some(&moved), 9, fresh, false), MenuFirst);
                }
                assert_eq!(plan(Some(&moved), 9, true, true), Immediate);
                assert_eq!(plan(Some(&moved), 100, true, false), Immediate);
                let mut toggled = build();
                toggled.rows[2].detail = "On".into();
                assert_eq!(plan(Some(&toggled), 9, true, false), MenuFirst);
                assert_eq!(plan(None, 9, true, false), Immediate);
                assert!(layer.update(mode, Some(page)));
                assert!(hud.update_video(mode, &overlay, 0, true));
                assert!(!hud.update_video(mode, &overlay, 0, false));
            }
        }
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
        assert!(!hud.update(mode, &overlay, 0));
        overlay.benchmark.stop();
        assert!(!hud.update(mode, &overlay, 0));
        overlay.back();
        assert!(hud.update(mode, &overlay, 0));
        assert!(hud.draw(None).is_none());
    }

    #[test]
    fn standalone_notices_include_both_labels_and_every_visible_pixel() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let (width, _) = mode.dimensions();
            let check = |hud: &mut Hud, expected: [usize; 4]| {
                let crop = hud.standalone_region().unwrap().map(|p| p as usize);
                assert_eq!(crop, expected.map(|p| p * width / 1280));
                let [x, y, w, h] = crop;
                let pixels = hud.draw(None).unwrap().rgba().as_chunks::<4>().0;
                let mut labels = [false; 2];
                for (row, line) in pixels.chunks_exact(width).enumerate() {
                    if !(y..y + h).contains(&row) {
                        assert!(line.iter().all(|p| p[3] == 0));
                        continue;
                    }
                    assert!(line[..x].iter().chain(&line[x + w..]).all(|p| p[3] == 0));
                    assert!(line[x..x + w].iter().all(|p| p[3] != 0));
                    // Ignore the accent stripe. Look for text over the dark
                    // background in the title and detail rows independently.
                    let detail = usize::from(row >= y + h / 2);
                    labels[detail] |= line[x + 8..x + w].iter().any(|p| p[0] > 90);
                }
                assert_eq!(labels, [true, true]);
            };

            let mut overlay = menu();
            overlay.back();
            let mut hud = Hud::default();
            overlay.comparison_status = ComparisonStatus::Running {
                index: 2,
                preset: artemis_settings::PacingPreset::LowLatency,
                warmup: false,
                seconds: 30,
                remaining: 100,
            };
            assert!(hud.update(mode, &overlay, 0));
            check(&mut hud, [460, 12, 360, 62]);

            overlay.comparison_status = ComparisonStatus::Idle;
            hud.warning.observe(1, false);
            assert!(hud.update(mode, &overlay, 0));
            check(&mut hud, [430, 12, 420, 62]);

            hud.raw_mouse(Some(MouseCapture::Unsupported));
            assert!(hud.update(mode, &overlay, 0));
            let scale = |p| p * width / 1280;
            assert_eq!(
                hud.standalone_region().unwrap().map(|p| p as usize),
                [430, 12, 420, 696].map(scale)
            );
            hud.draw(None).unwrap();
            // The mouse notice lasts longer than the network warning.
            hud.observe(8500, &Metrics::default());
            assert!(hud.update(mode, &overlay, 0));
            check(&mut hud, [430, 646, 420, 62]);
        }
    }

    #[test]
    fn menus_debug_and_logs_keep_the_full_layer() {
        for action in [Action::Debug, Action::Logs] {
            let mut overlay = menu();
            let mut hud = Hud::default();
            overlay.comparison_status = ComparisonStatus::Failed;
            hud.update(Mode::Handheld, &overlay, 0);
            assert!(hud.standalone_region().is_none());
            overlay.activate(action);
            overlay.back();
            hud.update(Mode::Handheld, &overlay, 0);
            assert!(hud.comparison.visible());
            assert!(hud.standalone_region().is_none());
        }
    }

    #[test]
    fn comparison_and_fps_crop_contains_every_widget_and_clears_on_expiry() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut overlay = menu();
            overlay.activate(Action::ShowFps);
            let mut hud = Hud::default();
            let width = mode.dimensions().0;
            for pos in 0..9 {
                overlay.back();
                overlay.comparison_status = ComparisonStatus::Failed;
                assert!(hud.update(mode, &overlay, 0));
                let [x, y, w, h] = hud.standalone_region().unwrap().map(|v| v as usize);
                if pos == 0 {
                    assert_eq!([x, y, w, h], [12, 12, 808, 62].map(|v| v * width / 1280));
                }
                let px = hud.draw(None).unwrap().rgba().as_chunks::<4>().0;
                let mut visible = 0;
                for (i, p) in px.iter().enumerate().filter(|(_, p)| p[3] != 0) {
                    assert!(
                        (x..x + w).contains(&(i % width)) && (y..y + h).contains(&(i / width)),
                        "{pos} {i} {p:?}"
                    );
                    visible += 1;
                }
                let [_, _, bw, bh] = hud.fps_badge.unwrap().bounds(pos);
                assert_eq!(
                    visible,
                    (bw * bh + 360 * 62) * width * width / (1280 * 1280)
                );
                overlay.comparison_status = ComparisonStatus::Idle;
                assert!(hud.update(mode, &overlay, 0));
                assert_eq!(
                    hud.standalone_region().unwrap().map(|v| v as usize),
                    hud.fps_badge.unwrap().bounds(pos).map(|v| v * width / 1280)
                );
                hud.draw(None).unwrap();
                overlay.show(Page::Quick);
                overlay.select_tab(Page::Performance);
                overlay.activate(Action::FpsPosition);
            }
        }
    }

    #[test]
    fn extreme_recovery_banner_previews_with_and_without_fps() {
        use artemis_playback::telemetry::{NetworkReadings, RoundTrip};
        use ComparisonStatus::*;
        let mut sample = Metrics {
            network: Some(NetworkReadings {
                round_trip: Some(RoundTrip {
                    ms: 6,
                    variance_ms: 1,
                }),
                ..Default::default()
            }),
            host_latency_ms: Some(3.2),
            ..Default::default()
        };
        sample.snapshot.pipeline.decode.mean = 2.1;
        sample.snapshot.pipeline.queue_wait.mean = 1.8;
        sample.snapshot.pipeline.render.mean = 0.4;
        for mode in [Mode::Handheld, Mode::Docked] {
            let (width, height) = mode.dimensions();
            for fps in [false, true] {
                let mut overlay = menu();
                if fps {
                    overlay.activate(Action::ShowFps);
                    overlay.activate(Action::FpsPosition);
                }
                overlay.back();
                let mut hud = Hud::default();
                sample.presented = 0;
                sample.received = 0;
                hud.observe(0, &sample);
                sample.presented = 15;
                sample.received = 15;
                hud.observe(250, &sample);
                overlay.comparison_status = ExtremeWaiting { run: 1 };
                assert!(hud.update(mode, &overlay, 0));
                assert!(hud.draw(None).is_some());
                assert_eq!(hud.fps_badge.is_some(), fps);
                let crop = if fps {
                    [460, 12, 360, 98]
                } else {
                    [460, 12, 360, 62]
                };
                assert_eq!(
                    hud.standalone_region(),
                    Some(crop.map(|v| (v * width / 1280) as u32))
                );
                let save = |state: &str, frame: &Frame| {
                    if let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") {
                        let badge = if fps { "-fps" } else { "" };
                        let name = format!("extreme-{state}{badge}-{height}.png");
                        let file =
                            std::fs::File::create(std::path::Path::new(&dir).join(name)).unwrap();
                        frame.write_png(std::io::BufWriter::new(file)).unwrap();
                    }
                };
                overlay.comparison_status = ExtremeRunning {
                    run: 1,
                    remaining: 240,
                };
                assert_eq!(
                    overlay.comparison_status.detail(),
                    "Recording  ·  04:00 left"
                );
                assert!(!hud.update_video(mode, &overlay, 0, false));
                assert!(hud.update(mode, &overlay, 0));
                save("recording", hud.draw(None).unwrap());
                sample.presented = 30;
                sample.received = 30;
                hud.observe(500, &sample);
                assert!(!hud.update(mode, &overlay, 0));
                overlay.comparison_status = ExtremeRunning {
                    run: 1,
                    remaining: 239,
                };
                assert!(!hud.update_video(mode, &overlay, 0, false));
                assert!(hud.update(mode, &overlay, 0));
                for (name, status) in [
                    ("saving", ExtremeSaving { run: 1 }),
                    ("saved", ExtremeSaved { run: 2 }),
                ] {
                    overlay.comparison_status = status;
                    assert!(hud.update(mode, &overlay, 0));
                    save(name, hud.draw(None).unwrap());
                }
                hud.observe(10_000, &sample);
                hud.update(mode, &overlay, 0);
                assert!(hud.comparison.visible());
                overlay.comparison_status = Idle;
                assert!(hud.update(mode, &overlay, 0));
                assert_eq!(hud.draw(None).is_some(), fps);
            }
        }
    }

    #[test]
    fn comparison_banner_uses_fresh_frames_and_expires_without_enabling_logs() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut overlay = menu();
            overlay.back();
            let mut hud = Hud::default();
            let sample = Metrics::default();
            hud.observe(0, &sample);
            overlay.comparison_status = ComparisonStatus::Running {
                index: 2,
                preset: artemis_settings::PacingPreset::LowLatency,
                warmup: false,
                seconds: 30,
                remaining: 100,
            };
            hud.update_video(mode, &overlay, 0, false);
            assert!(hud.draw(None).is_none());
            assert!(hud.update_video(mode, &overlay, 0, true));
            let first = hud.draw(None).unwrap().rgba().to_vec();
            assert!(first.iter().any(|v| *v != 0));
            assert!(!hud.log.enabled());
            assert!(hud.debug_lines.is_empty());
            hud.observe(250, &sample);
            assert!(!hud.update(mode, &overlay, 0));
            overlay.comparison_status = ComparisonStatus::Saving;
            assert!(hud.update(mode, &overlay, 0));
            let saving = hud.draw(None).unwrap().rgba().to_vec();
            assert_ne!(saving, first);
            overlay.comparison_status = ComparisonStatus::Saved;
            assert!(hud.update(mode, &overlay, 0));
            assert!(hud.draw(None).unwrap().rgba() != saving);
            hud.observe(8250, &sample);
            assert!(hud.update(mode, &overlay, 0));
            assert!(hud.draw(None).is_none());
            assert!(!hud.update(mode, &overlay, 0));
        }
    }

    #[test]
    fn comparison_failure_expires_without_erasing_logs() {
        let mut overlay = menu();
        overlay.activate(Action::Logs);
        overlay.back();
        let mut hud = Hud::default();
        hud.update(Mode::Handheld, &overlay, 0);
        let original = hud.draw(None).unwrap().rgba().to_vec();
        overlay.comparison_status = ComparisonStatus::Failed;
        assert!(hud.update(Mode::Handheld, &overlay, 0));
        assert!(hud.draw(None).unwrap().rgba() != original);
        hud.observe(8500, &Metrics::default());
        assert!(hud.update(Mode::Handheld, &overlay, 0));
        assert!(hud.draw(None).unwrap().rgba() == original);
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
    fn both_overlays_follow_decoded_size_instead_of_output() {
        let mut overlay = menu();
        let mut h = Hud::default();
        let mut m = Metrics::default();
        h.observe(250, &m);
        assert!(h.update(Mode::Handheld, &overlay, 0));
        assert_eq!(h.stream_label, "Waiting for decoded video");
        m.snapshot.decoded_video = Some(artemis_benchmark::DecodedVideo {
            width: 960,
            height: 540,
            codec: "H.264",
        });
        h.observe(500, &m);
        assert!(h.update(Mode::Handheld, &overlay, 0));
        assert!(h.stream_label.starts_with("960×540 @ 60 FPS · H.264 · "));
        assert!(h.stream_label.ends_with(" Mbps"));
        overlay.activate(Action::Debug);
        overlay.back();
        m.snapshot.decoded_video.as_mut().unwrap().width = 1024;
        h.observe(750, &m);
        assert!(h.update(Mode::Docked, &overlay, 0));
        assert!(h.debug_lines.last().unwrap().starts_with("1024×540 @ "));
        h.observe(1000, &Metrics::default());
        assert!(h.update(Mode::Docked, &overlay, 0));
        assert_eq!(h.debug_lines.last().unwrap(), "Waiting for decoded video");
    }

    #[test]
    fn fps_grid_moves_crop_and_clears_previous_position() {
        let mut overlay = menu();
        overlay.activate(Action::ShowFps);
        let mut h = Hud::default();
        for mode in [Mode::Handheld, Mode::Docked] {
            for index in 0..9 {
                assert_eq!(overlay.live().fps_position, index);
                overlay.back();
                assert!(h.update(mode, &overlay, 0));
                let [x, y, w, height] = h.standalone_region().unwrap().map(|n| n as usize);
                let (width, rows) = mode.dimensions();
                let logical = h.fps_badge.unwrap().bounds(index);
                assert_eq!(x, logical[0] * width / 1280);
                assert_eq!(y, [12, 346, 680][index as usize / 3] * width / 1280);
                assert!(x + w <= width && y + height <= rows);
                let pixels = h.draw(None).unwrap().rgba();
                assert_ne!(pixels[(y * width + x) * 4 + 3], 0);
                assert_eq!(
                    pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|p| p[3] != 0)
                        .count(),
                    w * height
                );
                overlay.show(Page::Quick);
                overlay.select_tab(Page::Performance);
                overlay.activate(Action::FpsPosition);
            }
        }
    }

    #[test]
    fn transport_and_host_latency_are_independent_and_only_visible_changes_refresh() {
        use artemis_playback::telemetry::{NetworkReadings, RoundTrip};
        let mut m = Metrics::default();
        let mut hud = Hud::default();
        assert!(hud
            .compact_lines()
            .iter()
            .any(|s| s == "RTT N/A   Host proc avg N/A"));
        m.network = Some(NetworkReadings {
            round_trip: Some(RoundTrip {
                ms: 0,
                variance_ms: 7,
            }),
            ..Default::default()
        });
        hud.observe(0, &m);
        assert!(hud
            .compact_lines()
            .iter()
            .any(|s| s == "RTT 0 ms   Host proc avg N/A"));
        let mut overlay = menu();
        overlay.activate(Action::ShowFps);
        overlay.back();
        assert!(hud.update(Mode::Handheld, &overlay, 0));
        // The mini overlay shows neither on its own, so it stays put.
        m.host_latency_ms = Some(3.21);
        hud.observe(250, &m);
        assert!(!hud.update(Mode::Handheld, &overlay, 0));
        m.host_latency_ms = Some(3.24);
        m.network = None;
        hud.observe(750, &m);
        assert!(hud
            .compact_lines()
            .iter()
            .any(|s| s == "RTT N/A   Host proc avg 3.2 ms"));
    }

    #[test]
    fn live_graphs_clear_on_link_changes_and_keep_missing_samples_distinct_from_zero() {
        use artemis_playback::telemetry::DeviceReadings;
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut hud = Hud::default();
            let overlay = menu();
            let mut frame = Frame::new(mode);
            let mut m = Metrics::default();
            let width = mode.dimensions().0;
            let scale = |x| x * width / 1280;
            let contains = |frame: &Frame, x, y, w, h, color| {
                (scale(y)..scale(y + h)).any(|r| {
                    frame.rgba().as_chunks::<4>().0[r * width + scale(x)..r * width + scale(x + w)]
                        .contains(&color)
                })
            };
            for (tick, (link, usb)) in [
                (Link::Unknown, false),
                (Link::Wifi(0), false),
                (Link::Wifi(3), true),
                (Link::Ethernet, false),
                (Link::Wifi(3), false),
                (Link::Unknown, false),
            ]
            .into_iter()
            .enumerate()
            {
                m.device = Some(DeviceReadings {
                    link,
                    ..Default::default()
                });
                hud.usb_route = usb;
                if tick > 0 {
                    m.snapshot.pipeline.first_present = Some(std::time::Duration::ZERO);
                    m.received += 15;
                    m.decoded += 15;
                    m.presented += 15;
                }
                hud.observe(tick as u64 * 250, &m);
                assert!(hud.update(mode, &overlay, 0));
                hud.draw(Some(&mut frame)).unwrap();
                let wifi = !usb && matches!(link, Link::Wifi(_));
                assert_eq!(contains(&frame, 1070, 599, 146, 56, graph::WELL), wifi);
                assert_eq!(contains(&frame, 616, 599, 434, 56, BLUE), tick > 0);
                if tick >= 2 {
                    assert!(contains(&frame, 616, 599, 434, 56, GREEN));
                }
                if tick == 4 {
                    // A real zero stays on the baseline. Do not connect
                    // across the two ticks spent on USB and Ethernet.
                    assert!(contains(&frame, 1190, 647, 10, 7, Hud::STAGES[2].1));
                    assert!(!contains(&frame, 1199, 615, 8, 29, Hud::STAGES[2].1));
                }
            }
        }
    }

    #[cfg(feature = "switch-display-sweep")]
    #[test]
    fn diagnostic_buffer_caption_tracks_opened_mode_even_with_a_long_tunnel_route() {
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut hud = Hud::default();
            let mut frame = Frame::new(mode);
            let overlay = menu();
            hud.route = Some("Built-in TS | Peer relay | RTT 123 ms | UDP buffer 512 KiB".into());
            let w = mode.dimensions().0;
            let mut crop = |buffer| {
                hud.triple_buffer = buffer;
                hud.reset();
                assert!(hud.update(mode, &overlay, 0));
                hud.draw(Some(&mut frame)).unwrap();
                frame
                    .rgba()
                    .chunks_exact(w * 4)
                    .take(96 * w / 1280)
                    .skip(78 * w / 1280)
                    .flat_map(|row| {
                        row[1096 * w / 1280 * 4..1216 * w / 1280 * 4]
                            .iter()
                            .copied()
                    })
                    .collect::<Vec<_>>()
            };
            let blank = crop(None);
            let double = crop(Some(false));
            let triple = crop(Some(true));
            assert_ne!(blank, double);
            assert_ne!(blank, triple);
            assert_ne!(double, triple);
            assert_eq!(crop(Some(false)), double);
            assert_eq!(crop(None), blank);
        }
    }

    #[test]
    fn usb_route_keeps_transport_latency_and_hides_the_wireless_plot() {
        use artemis_playback::telemetry::{NetworkReadings, RoundTrip};
        let mut m = Metrics {
            network: Some(NetworkReadings {
                round_trip: Some(RoundTrip {
                    ms: 12,
                    variance_ms: 2,
                }),
                ..Default::default()
            }),
            host_latency_ms: Some(3.24),
            ..Default::default()
        };
        m.snapshot.pipeline.first_present = Some(std::time::Duration::ZERO);
        m.snapshot.pipeline.decode.mean = 2.1;
        m.snapshot.pipeline.queue_wait.mean = 1.8;
        m.snapshot.pipeline.render.mean = 0.4;
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut overlay = menu();
            let mut hud = Hud {
                usb_route: true,
                route: Some("Aria Link | Direct USB".into()),
                ..Default::default()
            };
            hud.observe(0, &m);
            let mut sample = m;
            sample.presented = 15;
            sample.received = 15;
            sample.decoded = 15;
            hud.observe(250, &sample);
            let mut frame = Frame::new(mode);
            let width = mode.dimensions().0;
            assert!(hud.update(mode, &overlay, 0));
            hud.draw(Some(&mut frame));
            let plot = (640 * width / 1280 * width + 1100 * width / 1280) * 4;
            assert_ne!(frame.rgba()[plot..plot + 4], [20, 19, 32, 255]);
            let save = |which: &str, frame: &Frame| {
                if let Some(path) = std::env::var_os("ARIANX_UI_REVIEW") {
                    std::fs::write(
                        std::path::Path::new(&path).join(format!("usb-{which}-{width}.rgba")),
                        frame.rgba(),
                    )
                    .unwrap();
                }
            };
            save("dashboard", &frame);
            overlay.activate(Action::ShowFps);
            overlay.back();
            assert!(hud.update(mode, &overlay, 0));
            save("badge", hud.draw(None).unwrap());
            overlay.show(Page::Quick);
            overlay.select_tab(Page::Performance);
            overlay.activate(Action::Debug);
            overlay.back();
            assert!(hud.update(mode, &overlay, 0));
            assert!(hud
                .debug_lines
                .iter()
                .any(|s| s == "USB   RTT 12 ms   Host proc avg 3.2 ms"));
            save("debug", hud.draw(None).unwrap());
        }
    }

    #[test]
    fn fps_badge_reuses_samples_and_only_refreshes_on_visible_changes() {
        let mut overlay = menu();
        overlay.activate(Action::ShowFps);
        overlay.back();
        let mut h = Hud::default();
        let mut m = Metrics::default();
        h.observe(0, &m);
        m.presented = 15;
        m.received = 15;
        h.observe(250, &m);
        assert!(h.update(Mode::Handheld, &overlay, 0));
        assert_eq!(h.fps_badge.unwrap().fps, 60);
        assert_eq!(h.standalone_region(), Some([12, 12, 168, 28]));
        assert!(h.debug_lines.is_empty());
        let pixels = h.draw(None).unwrap().rgba();
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[3] != 0)
                .count()
                <= 168 * 28
        );
        m.presented = 30;
        m.received = 30;
        h.observe(500, &m);
        assert!(!h.update(Mode::Handheld, &overlay, 0));
        m.presented = 42;
        m.received = 42;
        m.snapshot.pipeline.queue_wait.mean = 9.12;
        h.observe(750, &m);
        assert!(!h.update_video(Mode::Handheld, &overlay, 0, false));
        assert!(h.update(Mode::Handheld, &overlay, 0));
        assert_eq!(h.fps_badge.unwrap().fps, 56);
        overlay.show(Page::Quick);
        overlay.select_tab(Page::Performance);
        overlay.activate(Action::Debug);
        overlay.back();
        assert!(h.update(Mode::Handheld, &overlay, 0));
        assert_eq!(h.fps_badge, None);
        overlay.show(Page::Quick);
        overlay.select_tab(Page::Performance);
        overlay.activate(Action::Debug);
        overlay.activate(Action::ShowFps);
        overlay.back();
        assert!(h.update(Mode::Handheld, &overlay, 0));
        assert!(h.draw(None).is_none());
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
            assert_eq!(bounds[2] - bounds[0] + 1, 416);
            assert_eq!(bounds[3] - bounds[1] + 1, 9 * 19);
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
