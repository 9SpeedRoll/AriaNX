//! Session-local in-game overlay. Render rows on changes, pass button edges
//! (before UI swaps) to press, or use activate/slide with the displayed action.
//! Process returned effects in order. The caller owns transport, persistence,
//! the stream input state, and the clock. Discard the overlay with its session.
#![forbid(unsafe_code)]
mod controls;
mod input;
pub mod keyboard;
mod rows;

use artemis_benchmark::{Benchmark, LiteStatus};
use artemis_host::ServerInfo;
use artemis_input::{self as pad, Button, Shortcut};
use artemis_settings::{HostDeviceOs, Profile, Settings, ZoomPan};
use artemis_video::presentation::Rotation;
pub use input::*;
pub use rows::{pan_step_labels, Row};

/// Resolve the same saved or live profile on Switch and desktop.
pub fn frame_pacing(profile: &Profile) -> artemis_video::pacing::Pacing {
    pacing_mode(profile.pacing_preset())
}

pub fn pacing_mode(preset: artemis_settings::PacingPreset) -> artemis_video::pacing::Pacing {
    use artemis_settings::PacingPreset;
    use artemis_video::pacing::Pacing;
    match preset {
        PacingPreset::Extreme => Pacing::Extreme,
        PacingPreset::Smooth => Pacing::Adaptive,
        PacingPreset::LowLatency => Pacing::LowLatency,
        PacingPreset::Balanced => Pacing::Balanced,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Quick,
    Shortcuts,
    Commands,
    Options,
    PointerOptions,
    MouseOptions,
    KeyboardOptions,
    PictureOptions,
    Controllers,
    Diagnostics,
    Clipboard,
    Display,
    ZoomOptions,
    HorizontalPan,
    VerticalPan,
    Performance,
    Benchmark,
    ConfirmQuit,
    Mouse,
    Keyboard,
    Closed,
}

impl Page {
    pub fn pan(self) -> bool {
        matches!(self, Self::HorizontalPan | Self::VerticalPan)
    }

    /// Both pages keep the live readings and saved results beside the menu.
    pub fn dashboard(self) -> bool {
        matches!(self, Self::Performance | Self::Benchmark)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open(Page),
    Back,
    Info,
    Shortcut(Shortcut),
    /// The generation prevents a cached row dispatching a different command after refresh.
    Command {
        index: u8,
        generation: u64,
    },
    Volume,
    MouseSpeed,
    MouseWheelSpeed,
    Pointer,
    TrackpadGaming,
    SwapDirectButtons,
    LowLatency,
    FullRange,
    Amplification,
    GuideButtons,
    GuideSystem,
    MouseButtons,
    MouseHold,
    KeyboardType,
    KeyboardLocale,
    KeyboardFingers,
    SwapMouseButtons,
    SwapMouseSticks,
    InvertScroll,
    Upscaling,
    Dithering,
    DitherStrength,
    Rcas,
    RcasStrength,
    Connected,
    Slot,
    RumbleTest,
    RumbleAll,
    Rumble,
    SwapStick,
    SwapAb,
    SwapXy,
    Rotate,
    Scale,
    Remember,
    Zoom,
    PanX,
    PanY,
    /// A row of buttons that move one axis by hundredths.
    PanSteps {
        vertical: bool,
    },
    ResetPan {
        vertical: bool,
    },
    ResetZoom,
    Fetch,
    Edit,
    Upload,
    Paste,
    ComparePacing,
    DrainTest,
    RecoveryTest,
    BacklogProbe,
    BacklogSearch,
    Results,
    ViewBenchmark,
    BenchmarkHistory,
    ModeDetails(usize),
    OlderRun,
    NewerRun,
    StartBenchmark,
    StopBenchmark,
    SaveBenchmark,
    ResetBenchmark,
    Logs,
    ShowFps,
    FpsPosition,
    StatsDetail,
    DisplayClock,
    #[cfg(feature = "switch-renderer-restart")]
    RestartRenderer,
    #[cfg(feature = "switch-renderer-restart")]
    RedrawRetained,
    #[cfg(feature = "switch-renderer-restart")]
    SkipNextFrame,
    InPlace,
    Debug,
    Confirm {
        quit: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Drop held input before switching modes or applying a changed transform.
    ReleaseInput,
    /// Apply the changed field from Live. Persist only to the intended settings scope.
    Changed(Action),
    Shortcut(Shortcut),
    Key(u16),
    ServerCommand(u8),
    CaptureButtons(Action),
    ConnectedPlayers(usize),
    /// Zero-based slot, or all connected controllers. Stop after duration_ms.
    Rumble {
        slot: Option<usize>,
        strength: u16,
        duration_ms: u32,
    },
    /// Read current text through Overlay::clipboard. Complete via finish_clipboard.
    Clipboard {
        action: Action,
        request: u64,
    },
    /// Export benchmark.snapshot() with the active profile and platform metadata.
    SaveBenchmark,
    ComparePacing,
    DrainTest,
    RecoveryTest,
    BacklogProbe,
    BacklogSearch,
    LoadResults(i8),
    LoadBenchmark {
        current: bool,
    },
    Dismiss,
    Disconnect {
        quit: bool,
    },
}

/// Runtime policy supplied by the frontend. Quit requires explicit permission.
#[derive(Clone, Copy, Default)]
pub struct Capabilities {
    pub can_quit: bool,
    pub switch_system_buttons: bool,
    pub upscaling: bool,
    pub benchmark_export: bool,
    /// The Switch video owner can intentionally omit a selected submission.
    pub drain_test: bool,
}

/// Only copy the global controls needed here. Never retain host credentials.
pub struct Live {
    pub profile: Profile,
    pub zoom: ZoomPan,
    pub rotation: Rotation,
    pub guide_buttons: Vec<i32>,
    pub mouse_buttons: Vec<i32>,
    pub guide_system: i32,
    pub mouse_hold: i32,
    pub logs: bool,
    pub fps_position: u8,
    pub show_fps: bool,
    /// Every stage and percentile instead of the plain summary.
    pub detailed_stats: bool,
    /// VSync-aligned pacing. None if this stream cannot offer it.
    pub display_clock: Option<bool>,
    pub debug: bool,
    pub hints: bool,
}

// The profile stores only the active mode. Keep both advanced choices while
// cycling modes in this stream, including after an automatic decoder restart.
#[derive(Clone, Copy, PartialEq)]
struct PointerMemory {
    gaming: bool,
    swapped: bool,
}

/// The only overlay state transferred when the decoder restarts the same
/// stream. Never carry over a dialog, row focus, input owner or host grants.
#[derive(PartialEq)]
pub struct StreamPreferences {
    pub profile: Profile,
    last_tab: Page,
    pointer: PointerMemory,
}

impl StreamPreferences {
    pub fn new(profile: Profile) -> Self {
        use artemis_settings::PointerMode::*;
        Self {
            pointer: PointerMemory {
                gaming: profile.pointer_mode == GamingTrackpad,
                swapped: profile.pointer_mode == AbsoluteSwapped,
            },
            profile,
            last_tab: Page::Quick,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ComparisonStatus {
    #[default]
    Idle,
    Running {
        index: usize,
        preset: artemis_settings::PacingPreset,
        warmup: bool,
        seconds: u64,
        remaining: u64,
    },
    DrainRunning {
        recovery: bool,
        index: usize,
        preset: artemis_settings::PacingPreset,
        warmup: bool,
        seconds: u64,
        remaining: u64,
    },
    ProbeRunning {
        attempt: u8,
        phase: &'static str,
        remaining: u64,
    },
    Saving,
    Saved,
    DrainSaving,
    DrainSaved,
    StartsRunning {
        attempt: u8,
        delayed: u8,
        extended: bool,
        bank: u8,
        check: bool,
        remaining: u64,
    },
    Reconnected,
    CheckFailed,
    BothSaved {
        reference: u8,
        stress: u8,
    },
    StartsSaved {
        saved: u8,
        delayed: u8,
    },
    // Only expose the run number. The randomized assignment stays in the trace.
    ExtremeWaiting {
        run: u8,
    },
    ExtremeRunning {
        run: u8,
        remaining: u64,
    },
    ExtremeSaving {
        run: u8,
    },
    ExtremeSaved {
        run: u8,
    },
    ExtremeFailed {
        run: u8,
    },
    ExtremeCancelled {
        run: u8,
    },
    Failed,
    Cancelled,
    Busy,
}

impl ComparisonStatus {
    pub fn running(self) -> bool {
        matches!(
            self,
            Self::Running { .. }
                | Self::DrainRunning { .. }
                | Self::ProbeRunning { .. }
                | Self::StartsRunning { .. }
                | Self::ExtremeWaiting { .. }
                | Self::ExtremeRunning { .. }
        )
    }

    /// All four recovery trials use Low Latency. Show the trial name instead.
    pub fn recovery_arm(self) -> Option<&'static str> {
        let Self::DrainRunning {
            recovery: true,
            index,
            ..
        } = self
        else {
            return None;
        };
        ["Stock", "Hold", "Post", "Phase"]
            .get(index.checked_sub(1)?)
            .copied()
    }

    pub fn detail(self) -> String {
        match self {
            Self::Idle => "2m 20s",
            Self::ProbeRunning {
                phase, remaining, ..
            } => return format!("{phase} {remaining}s"),
            Self::Running {
                index,
                preset,
                seconds,
                ..
            }
            | Self::DrainRunning {
                index,
                preset,
                seconds,
                ..
            } => {
                let label = self.recovery_arm().unwrap_or(preset.label());
                return format!("{index}/4 {label} {seconds}s");
            }
            Self::Saving | Self::DrainSaving => "Saving...",
            Self::Saved => "4 saved",
            Self::DrainSaved => "Diagnostic saved",
            Self::StartsRunning {
                attempt, remaining, ..
            } => return format!("Start {attempt} · {remaining}s"),
            Self::Reconnected => "Reconnect passed",
            Self::CheckFailed => "Insufficient video",
            Self::BothSaved { .. } => "40 starts saved",
            Self::StartsSaved { saved, delayed } => {
                return format!("{saved} saved, {delayed} delayed")
            }
            Self::ExtremeWaiting { .. } => "Waiting for video",
            Self::ExtremeRunning { remaining, .. } => {
                return format!(
                    "Recording  ·  {:02}:{:02} left",
                    remaining / 60,
                    remaining % 60
                )
            }
            Self::ExtremeSaving { .. } => "Saving benchmark...",
            Self::ExtremeSaved { run: 1 } => "Run 1 saved",
            Self::ExtremeSaved { .. } => "Run saved  ·  Open menu",
            Self::ExtremeFailed { run: 1 } => "Run 1 failed  ·  Test stopped",
            Self::ExtremeFailed { .. } => "Run failed  ·  Test stopped",
            Self::ExtremeCancelled { run: 1 } => "Run 1 cancelled",
            Self::ExtremeCancelled { .. } => "Run cancelled",
            Self::Failed => "Save failed",
            Self::Cancelled => "Cancelled",
            Self::Busy => "Busy",
        }
        .into()
    }
}

/// File state of the stopped benchmark. It outlives the page and menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SaveStatus {
    #[default]
    Idle,
    Saving,
    Saved,
    Failed,
}
impl SaveStatus {
    pub fn detail(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::Saving => "Saving...",
            Self::Saved => "Saved",
            Self::Failed => "Save failed",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResultKind {
    Detail,
    Comparison,
    Benchmark,
    Current,
}

/// Values the sheet draws beside the charts. None was never recorded.
#[derive(Clone, Default)]
pub struct ResultFacts {
    /// The name given in the library.
    pub name: Option<String>,
    pub target_fps: f64,
    /// Sampled received, decoded and shown pictures per second.
    pub rates: [Option<f64>; 3],
    /// Every received picture over the length of the run.
    pub received_fps: Option<f64>,
    /// The sampled average, for files without picture timing.
    pub pipeline_ms: Option<f64>,
    /// Averages measured before a picture is ready to decode.
    pub host_ms: Option<f64>,
    pub assembly_ms: Option<f64>,
    pub route: Option<String>,
    /// Every shown picture over the whole run, and its length in seconds.
    pub shown_fps: Option<f64>,
    pub elapsed: Option<f64>,
    /// Frame interval smoothing. None if the file does not say.
    pub spacing: Option<&'static str>,
    /// Pictures shown after the frame recording was full.
    pub uncharted: u64,
    /// Pictures shown with the stream menu open.
    pub menu_frames: u64,
    /// Why the charts are absent, if there is a better reason than age.
    pub missing: Option<&'static str>,
}

/// One results page, formatted on the file worker.
#[derive(Clone)]
pub struct ResultPage {
    pub facts: ResultFacts,
    /// None if the file has no usable picture timing.
    pub analysis: Option<artemis_benchmark::Analysis>,
    pub details: Vec<std::sync::Arc<ResultPage>>,
    pub kind: ResultKind,
    pub stamp: u64,
    pub heading: String,
    pub context: String,
    pub columns: [[String; 6]; 4],
    pub notes: [String; 4],
}

pub struct Overlay {
    /// Only normal video sessions offer renderer tests.
    #[cfg(feature = "switch-renderer-restart")]
    pub renderer_tests: bool,
    #[cfg(feature = "switch-renderer-restart")]
    pub renderer_request: Option<(Action, std::time::Instant)>,
    pub clock_available: bool,
    pub clock_phase_us: Option<u64>,
    pub clock_status: (bool, u64, u64, u64),
    /// Experimental session toggle and cumulative GPU submissions on this renderer.
    pub in_place: Option<bool>,
    pub in_place_writes: u64,
    detail: Option<usize>,
    pub results: Option<std::sync::Arc<ResultPage>>,
    /// Logical pixels above the visible part of the active result.
    pub result_scroll: usize,
    live: Live,
    pointer: PointerMemory,
    os: pad::HostDeviceOs,
    performance: bool,
    developer: bool,
    overlay_system: i32,
    host: ServerInfo,
    generation: u64,
    pub caps: Capabilities,
    pub connected: i32,
    slot: usize,
    /// The highlighted button in a row of pan steps.
    pan_step: usize,
    pub diagnostics: Option<pad::Diagnostics>,
    /// Feed Benchmark::tick even while the menu is closed.
    pub comparison_status: ComparisonStatus,
    pub extreme_total: u8,
    // Diagnostics share progress and save status. Label the selected one only.
    diagnostic: usize,
    pub benchmark: Benchmark,
    pub benchmark_save: SaveStatus,
    pub metrics: Option<LiteStatus>,
    /// With a separate live dashboard, show only supplemental readings below the actions.
    pub dashboard_details: Option<Vec<(&'static str, String)>>,
    /// What automatic delay recovery is doing now. None hides the row.
    pub recovery: Option<&'static str>,
    /// Pictures omitted by queue and GPU recovery this stream, never pacing skips.
    /// None means automatic recovery is disabled.
    pub recovery_omitted: Option<u64>,
    pub video_codec: Option<&'static str>,
    /// Optional platform rows such as Wi-Fi, operation mode, clocks and battery.
    pub platform: Vec<(String, String)>,
    page: Page,
    last_tab: Page,
    focus: Option<Action>,
    feedback: Option<(Action, &'static str)>,
    history: Vec<(Page, Option<Action>)>,
    clipboard: String,
    request: u64,
    pending: Option<Action>,
}

impl Overlay {
    /// Supply the effective (possibly per-host) profile separately from globals.
    pub fn new(
        settings: &Settings,
        profile: Profile,
        host: &ServerInfo,
        caps: Capabilities,
    ) -> Self {
        Self::from_preferences(settings, StreamPreferences::new(profile), host, caps)
    }

    pub fn from_preferences(
        settings: &Settings,
        preferences: StreamPreferences,
        host: &ServerInfo,
        caps: Capabilities,
    ) -> Self {
        let g = &settings.global;
        Self {
            pointer: preferences.pointer,
            live: Live {
                profile: preferences.profile,
                zoom: settings.zoom_pan.normalized(),
                rotation: Rotation::default(),
                guide_buttons: g.guide_key_buttons.clone(),
                mouse_buttons: g.mouse_input_buttons.clone(),
                guide_system: g.guide_system_button,
                mouse_hold: g.mouse_input_hold_time.clamp(0, 5),
                logs: g.show_developer_options && g.write_log,
                show_fps: settings.show_fps,
                detailed_stats: settings.detailed_stats,
                display_clock: None,
                fps_position: settings.resolved_fps_position(),
                debug: false,
                hints: true,
            },
            os: match g.host_device_os {
                HostDeviceOs::Windows => pad::HostDeviceOs::Windows,
                HostDeviceOs::MacOs => pad::HostDeviceOs::MacOS,
                HostDeviceOs::Linux => pad::HostDeviceOs::Linux,
            },
            performance: g.show_performance_tab,
            clock_available: false,
            clock_phase_us: None,
            clock_status: Default::default(),
            in_place: None,
            #[cfg(feature = "switch-renderer-restart")]
            renderer_tests: false,
            #[cfg(feature = "switch-renderer-restart")]
            renderer_request: None,
            in_place_writes: 0,
            developer: g.show_developer_options,
            overlay_system: g.overlay_system_button,
            host: host.clone(),
            generation: 0,
            caps,
            connected: 0,
            slot: 0,
            pan_step: 2,
            diagnostics: None,
            comparison_status: ComparisonStatus::Idle,
            extreme_total: 2,
            diagnostic: 0,
            detail: None,
            results: None,
            result_scroll: 0,
            benchmark: Benchmark::default(),
            benchmark_save: SaveStatus::Idle,
            metrics: None,
            dashboard_details: None,
            recovery: None,
            recovery_omitted: None,
            video_codec: None,
            platform: Vec::new(),
            page: Page::Quick,
            last_tab: preferences.last_tab,
            focus: None,
            feedback: None,
            history: Vec::new(),
            clipboard: String::new(),
            request: 0,
            pending: None,
        }
    }

    pub fn restart_preferences(&self) -> StreamPreferences {
        StreamPreferences {
            profile: self.live.profile.clone(),
            last_tab: self.last_tab,
            pointer: self.pointer,
        }
    }

    pub fn live(&self) -> &Live {
        &self.live
    }
    /// Show the VSync row with the saved choice, before the first frame.
    pub fn offer_display_clock(&mut self, enabled: bool) {
        self.live.display_clock = Some(enabled);
        self.clock_available = true;
    }
    /// Import the current presentation without navigating or marking settings dirty.
    pub fn sync_view(&mut self, rotation: Rotation, zoom: ZoomPan) {
        self.live.rotation = rotation;
        self.live.zoom = zoom.normalized();
    }

    pub fn select_keyboard_locale(&mut self, index: usize) -> Vec<Effect> {
        if self.page != Page::Keyboard || index >= artemis_locale::KEYBOARD_LOCALES.len() {
            return vec![];
        }
        self.live.profile.keyboard_locale = index as i32;
        vec![Effect::Changed(Action::KeyboardLocale)]
    }

    /// The stream menu chord or a held USB Escape can interrupt either input panel.
    pub fn interrupt_input(&mut self) -> Vec<Effect> {
        if !matches!(self.page, Page::Mouse | Page::Keyboard) {
            return vec![];
        }
        self.detail = None;
        self.results = None;
        self.history.clear();
        self.focus = None;
        self.page = self.resume_tab();
        vec![Effect::ReleaseInput]
    }
    pub fn page(&self) -> Page {
        self.page
    }

    /// Refresh the same session's advertised commands and grants.
    pub fn update_server(&mut self, server: &ServerInfo) {
        if self.host.commands() != server.commands() || self.host.paired != server.paired {
            self.feedback = None;
            self.generation = self.generation.wrapping_add(1);
            if self.page == Page::Commands {
                self.back();
            }
        }
        if self.host.permission != server.permission
            || !server.paired
            || !server.capabilities().clipboard_sync
        {
            self.pending = None;
            self.clipboard.clear();
            if self.page == Page::Clipboard {
                self.back();
            }
        }
        self.host = server.clone();
    }

    fn can_quit(&self) -> bool {
        self.caps.can_quit && self.host.paired
    }

    /// A matched server command normally shows its unmodified advertised name.
    /// Only the action carrying local feedback has a translatable status instead.
    pub fn feedback_action(&self) -> Option<Action> {
        self.feedback.map(|(action, _)| action)
    }

    /// Report synchronous transport or export results after processing an
    /// effect. Dropdown actions display their result on the parent row.
    pub fn report(&mut self, effect: Effect, success: bool) {
        let Some(action) = self.focus else { return };
        let sent = if success { "Sent" } else { "Send failed" };
        let status = match (effect, action) {
            (Effect::Shortcut(s), Action::Shortcut(current)) if s == current => sent,
            (Effect::Shortcut(_), Action::Open(Page::Shortcuts)) => sent,
            (Effect::ServerCommand(i), Action::Command { index, generation })
                if i == index && generation == self.generation =>
            {
                sent
            }
            (Effect::ServerCommand(_), Action::Open(Page::Commands)) => sent,
            (Effect::SaveBenchmark, Action::SaveBenchmark) => {
                if success {
                    "Saved"
                } else {
                    "Save failed"
                }
            }
            _ => return,
        };
        self.feedback = Some((action, status));
    }

    /// Input-only sessions have no decoder, presentation metrics or benchmark.
    pub fn disable_performance(&mut self) {
        self.performance = false;
        self.caps.benchmark_export = false;
    }

    pub fn tabs(&self) -> Vec<Page> {
        let mut tabs = vec![Page::Quick, Page::Options, Page::Display];
        if self.performance {
            tabs.push(Page::Performance);
        }
        tabs
    }

    pub fn select_tab(&mut self, page: Page) {
        if self.history.is_empty()
            && self.tabs().contains(&self.page)
            && self.tabs().contains(&page)
        {
            self.detail = None;
            self.results = None;
            self.page = page;
            self.last_tab = page;
            self.focus = None;
            self.feedback = None;
        }
    }

    fn resume_tab(&self) -> Page {
        if self.tabs().contains(&self.last_tab) {
            self.last_tab
        } else {
            Page::Quick
        }
    }

    /// Reopen the last main tab for this stream. Direct input shortcuts
    /// never replace it, and transient prompts and their focus are discarded.
    pub fn show(&mut self, page: Page) -> Vec<Effect> {
        if self.page != Page::Closed || !matches!(page, Page::Quick | Page::Keyboard | Page::Mouse)
        {
            return vec![];
        }
        #[cfg(feature = "switch-renderer-restart")]
        {
            self.renderer_request = None;
        }
        self.page = if page == Page::Quick {
            self.resume_tab()
        } else {
            page
        };
        self.live.hints = true;
        vec![Effect::ReleaseInput]
    }

    fn close(&mut self, effect: Effect) -> Vec<Effect> {
        self.detail = None;
        self.results = None;
        self.history.clear();
        self.focus = None;
        self.feedback = None;
        self.pending = None;
        self.clipboard.clear();
        self.page = Page::Closed;
        vec![Effect::ReleaseInput, effect]
    }

    fn enter(&mut self, page: Page) -> Vec<Effect> {
        self.history.push((self.page, self.focus));
        self.page = page;
        self.focus = None;
        if matches!(page, Page::Mouse | Page::Keyboard) {
            if self.history.last().is_some_and(|(p, _)| *p != Page::Mouse) {
                self.history.clear();
                self.live.hints = true;
            }
            return vec![Effect::ReleaseInput];
        }
        vec![]
    }

    pub fn active_result(&self) -> Option<&std::sync::Arc<ResultPage>> {
        let root = self.results.as_ref()?;
        Some(
            self.detail
                .and_then(|i| root.details.get(i))
                .unwrap_or(root),
        )
    }

    pub fn back(&mut self) -> Vec<Effect> {
        if let Some(index) = self.detail.take() {
            self.focus = Some(Action::ModeDetails(index));
            return vec![];
        }
        if let Some(page) = self.results.take() {
            self.focus = Some(match page.kind {
                ResultKind::Comparison | ResultKind::Detail => Action::Results,
                ResultKind::Current => Action::ViewBenchmark,
                ResultKind::Benchmark => Action::BenchmarkHistory,
            });
            return vec![];
        }
        if self.page == Page::Closed {
            return vec![];
        }
        if let Some((page, focus)) = self.history.pop() {
            self.pending = None;
            self.page = page;
            self.focus = focus;
            if page == Page::Mouse {
                return vec![Effect::ReleaseInput];
            }
            return vec![];
        }
        self.close(Effect::Dismiss)
    }

    pub fn focused(&self) -> Option<Action> {
        self.focused_in(&self.rows())
    }

    /// Reuse the current rows when building a page. Only visible, enabled
    /// actions can receive focus, even if a previous action is still stored.
    pub fn focused_in(&self, rows: &[Row]) -> Option<Action> {
        self.focus
            .filter(|a| rows.iter().any(|r| r.enabled && r.action == *a))
            .or_else(|| rows.iter().find(|r| r.enabled).map(|r| r.action))
    }

    /// Pass directional repeats but only fresh edges for confirm/cancel.
    pub fn press(&mut self, raw: Button) -> Vec<Effect> {
        use Button::*;
        let p = &self.live.profile;
        let button = match raw {
            A if p.swap_ui_ab => B,
            B if p.swap_ui_ab => A,
            X if p.swap_ui_xy => Y,
            Y if p.swap_ui_xy => X,
            _ => raw,
        };
        if matches!(self.page, Page::Keyboard | Page::Mouse) {
            return self.input_button(button);
        }
        match button {
            B => return self.back(),
            Lb | Rb if self.history.is_empty() => {
                let tabs = self.tabs();
                if let Some(i) = tabs.iter().position(|t| *t == self.page) {
                    self.select_tab(tabs[adjacent(i, tabs.len(), button == Rb)]);
                }
            }
            Up | Down => {
                let actions: Vec<_> = self
                    .rows()
                    .into_iter()
                    .filter(|r| r.enabled)
                    .map(|r| r.action)
                    .collect();
                if !actions.is_empty() {
                    let i = actions
                        .iter()
                        .position(|a| Some(*a) == self.focus)
                        .unwrap_or(0);
                    self.focus = Some(actions[adjacent(i, actions.len(), button == Down)]);
                }
            }
            A | Left | Right => {
                if let Some(a) = self.focused() {
                    if button == A {
                        return self.activate(a);
                    }
                    return self.adjust(a, button == Right);
                }
            }
            _ => {}
        }
        vec![]
    }

    fn enabled(&self, a: Action) -> bool {
        self.menu_rows()
            .iter()
            .any(|row| row.enabled && row.action == a)
    }

    /// Ignores hidden, stale and disabled actions, including unauthorized quit requests.
    pub fn activate(&mut self, a: Action) -> Vec<Effect> {
        use Action::*;
        if !self.enabled(a) {
            return vec![];
        }
        self.focus = Some(a);
        self.feedback = None;
        let effect = match a {
            Open(page) => return self.enter(page),
            // Left, Right and the track adjust the slider without opening it.
            PanX if self.page == Page::ZoomOptions => return self.enter(Page::HorizontalPan),
            PanY if self.page == Page::ZoomOptions => return self.enter(Page::VerticalPan),
            Back => return self.back(),
            Confirm { quit } => return self.close(Effect::Disconnect { quit }),
            Shortcut(s) => {
                if self.page == Page::Shortcuts {
                    self.back();
                }
                Effect::Shortcut(s)
            }
            Command { index, .. } => {
                if self.host.command_index(index as usize).is_none() {
                    return vec![];
                }
                if self.page == Page::Commands {
                    self.back();
                }
                Effect::ServerCommand(index)
            }
            Fetch | Edit | Upload | Paste => {
                self.request = self.request.wrapping_add(1);
                self.pending = Some(a);
                Effect::Clipboard {
                    action: a,
                    request: self.request,
                }
            }
            GuideButtons | MouseButtons => Effect::CaptureButtons(a),
            Connected => Effect::ConnectedPlayers(self.count()),
            RumbleTest | RumbleAll => Effect::Rumble {
                slot: (a == RumbleTest).then(|| self.slot()),
                strength: 32767,
                duration_ms: 250,
            },
            ModeDetails(index) => {
                self.detail = Some(index);
                return vec![];
            }
            Results if self.results.is_some() => return self.back(),
            Results => Effect::LoadResults(0),
            ViewBenchmark => Effect::LoadBenchmark { current: true },
            BenchmarkHistory => Effect::LoadBenchmark { current: false },
            OlderRun => Effect::LoadResults(-1),
            NewerRun => Effect::LoadResults(1),
            ComparePacing if self.comparison_status.running() => Effect::ComparePacing,
            ComparePacing => return self.close(Effect::ComparePacing),
            #[cfg(feature = "switch-renderer-restart")]
            RestartRenderer | RedrawRetained | SkipNextFrame => {
                // Keep one pending intervention at most. A stalled stream must
                // never replay a backlog of skips when pictures resume.
                if a == RestartRenderer {
                    self.renderer_request = Some((a, std::time::Instant::now()));
                    return self.close(Effect::Dismiss);
                }
                self.renderer_request
                    .get_or_insert_with(|| (a, std::time::Instant::now()));
                return vec![];
            }
            DrainTest | RecoveryTest | BacklogProbe | BacklogSearch => {
                let (index, effect) = match a {
                    BacklogSearch => (3, Effect::BacklogSearch),
                    BacklogProbe => (2, Effect::BacklogProbe),
                    RecoveryTest => (1, Effect::RecoveryTest),
                    _ => (0, Effect::DrainTest),
                };
                self.diagnostic = index;
                return self.close(effect);
            }
            StartBenchmark => {
                self.benchmark.start(self.live.profile.fps);
                self.focus = Some(StopBenchmark);
                return vec![];
            }
            StopBenchmark => {
                self.benchmark.freeze();
                self.focus = Some(StartBenchmark);
                return vec![];
            }
            ResetBenchmark => {
                self.benchmark.reset();
                return vec![];
            }
            SaveBenchmark => Effect::SaveBenchmark,
            _ => return self.change(a, true),
        };
        vec![effect]
    }

    pub fn clipboard(&self) -> &str {
        &self.clipboard
    }

    /// For successful fetch/edit supply text, for successful upload supply an
    /// empty string. Err cancels the request. Only a matching successful
    /// upload callback for Paste may trigger a host key chord.
    pub fn finish_clipboard(&mut self, request: u64, result: Result<String, ()>) -> Vec<Effect> {
        if request != self.request || self.page != Page::Clipboard {
            return vec![];
        }
        let Some(action) = self.pending.take() else {
            return vec![];
        };
        let Ok(text) = result else {
            return vec![];
        };
        match action {
            Action::Fetch | Action::Edit if text.len() <= 64 * 1024 => self.clipboard = text,
            Action::Paste if self.host.can_write_clipboard() => {
                if let Some(s) = pad::shortcut_menu(self.os)
                    .into_iter()
                    .find(|s| s.id == "paste")
                {
                    return vec![Effect::Shortcut(s)];
                }
            }
            _ => {}
        }
        vec![]
    }

    /// Platform button ordinals are kept opaque, as in GlobalSettings.
    pub fn set_buttons(&mut self, action: Action, buttons: Vec<i32>) -> Vec<Effect> {
        if !self.enabled(action) {
            return vec![];
        }
        match action {
            Action::GuideButtons => self.live.guide_buttons = buttons,
            Action::MouseButtons => self.live.mouse_buttons = buttons,
            _ => return vec![],
        }
        vec![Effect::Changed(action)]
    }

    fn count(&self) -> usize {
        pad::connected_players(self.connected).count()
    }
    pub fn slot(&self) -> usize {
        self.slot.min(self.count().saturating_sub(1))
    }
}

fn adjacent(i: usize, n: usize, forward: bool) -> usize {
    (i + if forward { 1 } else { n - 1 }) % n
}
