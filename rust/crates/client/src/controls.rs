//! In-stream adapter for the applet thread. Enable this module with the
//! pad, display, overlay, video and benchmark dependencies. Only the Connection
//! implementation needs native-stream. A test queue needs no native libraries.
//!
//! Construct StreamMenu::new(&settings, &effective_profile, &host) alongside
//! PlayingInput. Call configure once with app name, working directory and
//! launch size. Each connected frame, call input.sample(now_ms) once then
//! menu.frame(&mut input, capture, &connection, now_ms, frame, screen).
//! This drains feedback, handles local actions and submits gameplay. Use
//! Size::default() for frame until decoded dimensions are known. Keep
//! pumping video and call observe with fresh statistics even while hidden.
//! Use input.mode and input.transform for presentation. After a change from
//! layer.update(mode, menu.page()), upload the frame returned by
//! menu.keyboard_frame(mode).or_else(|| layer.draw()). Clear on None.
//!
//! Apply live() volume, full range and pacing in media. Consume changes()
//! for persistence. Call set_quit_allowed(false) and mute for input-only.
//! Break playback on Disconnect or Exit. On every exit, disconnect input,
//! stop the connection, then call shutdown with an applet pump before
//! dropping input. Forward Disconnect { quit: true } as End::Quit for the
//! parent's fresh UUID check. This module never cancels a host application.
//! Link pad/native/pad.c and switch/preferences.c on Switch. A platform text
//! applet can suspend playback, so reset video stall timers on return.
use crate::{
    control::{Connected, Result, Transport},
    desktop::Desktop,
    playing_input::{scale_mode, Capture, PlayingInput, BUTTONS as KEYS},
};
use artemis_benchmark::{self as bench, PerformanceLite, RuntimeMetadata, StreamSnapshot};
use artemis_display as display;
use artemis_input::{Button, Buttons, Gesture, Pad};
use artemis_overlay::{
    Action, Capabilities, ComparisonStatus, Effect, Live, Overlay, Page, StreamPreferences,
};
use artemis_pad::{Backend, LocalEvent};
use artemis_settings::{Profile, Settings, ZoomPan};
use artemis_stream::{Event, Input};
use artemis_video::presentation::{Rotation, ScaleMode, Size};
use std::{
    path::{Path, PathBuf},
    thread::JoinHandle,
};

mod autosave;
mod comparison;
pub(crate) use comparison::Search;
#[cfg(any(test, feature = "stream-hud"))]
pub(crate) use comparison::SEARCH_RUNS;
pub(crate) mod drain;
mod history;
mod jobs;
mod keyboard;
mod network;
#[cfg(any(test, feature = "stream-hud"))]
mod results;
pub(crate) mod sweep;
mod trace;
mod view;
use jobs::Job;
#[cfg(test)]
mod tests;

/// Synchronous enqueue only. False means the packet was not accepted.
pub trait Queue {
    fn input(&self, packet: Input) -> bool;
    fn server(&self, index: u8) -> bool;
    fn text(&self, text: String) -> bool;
    fn features(&self) -> u32;
    fn events(&self) -> impl Iterator<Item = Event> + '_ {
        std::iter::empty()
    }
}
#[cfg(feature = "native-stream")]
impl Queue for crate::connection::Connection {
    fn input(&self, packet: Input) -> bool {
        self.send(crate::connection::Command::Input(packet))
    }
    fn server(&self, index: u8) -> bool {
        self.send(crate::connection::Command::Server(index))
    }
    fn text(&self, text: String) -> bool {
        self.send(crate::connection::Command::Text(text))
    }
    fn features(&self) -> u32 {
        self.features().unwrap_or_default()
    }
    fn events(&self) -> impl Iterator<Item = Event> + '_ {
        crate::connection::Connection::events(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Disconnect { quit: bool },
    Exit,
}

struct Submitted {
    open: Option<Page>,
}

pub struct StreamMenu<T: Transport + Clone + Send + 'static = Desktop> {
    host: Connected<T>,
    catalog: Option<crate::localized::SharedCatalog>,
    model: Overlay,
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    spacing_fallback: bool,
    decoded_video: Option<bench::DecodedVideo>,
    owner: Option<u32>,
    changes: Vec<Action>,
    opening: bool,
    gameplay_submitted: Option<Submitted>,
    initial_rotation: Option<Rotation>,
    cursor: Option<[i32; 2]>,
    wait_neutral: bool,
    outcome: Outcome,
    view: view::View,
    capture: trace::Session,
    saves: autosave::Saves,
    comparison: Option<comparison::Comparison>,
    pending_search: Option<Search>,
    silent_rotation: bool,
    worker: Option<(Job, JoinHandle<Result<String>>)>,
    home: Option<PathBuf>,
    app: String,
    screen: (i32, i32),
    runtime: RuntimeMetadata,
    lite: PerformanceLite,
    last_refresh: Option<u64>,
    rumble: Vec<(u32, u64)>,
    applet_returned: bool,
    // Session-wide input diagnostics. Never record coordinates or key data.
    touch_seen: bool,
    theme: artemis_settings::Theme,
    native_touch: bool,
    motion_queued: bool,
    button_queued: bool,
    // Drop can stop a local rumble pulse, so it must run on the HID thread.
    _applet: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl<T: Transport + Clone + Send + 'static> StreamMenu<T> {
    pub fn new(settings: &Settings, profile: &Profile, host: &Connected<T>) -> Self {
        Self::from_preferences(settings, StreamPreferences::new(profile.clone()), host)
    }

    pub(crate) fn from_preferences(
        settings: &Settings,
        preferences: StreamPreferences,
        host: &Connected<T>,
    ) -> Self {
        let mut model = Overlay::from_preferences(
            settings,
            preferences,
            host.info(),
            Capabilities {
                can_quit: host.info().paired,
                local_zoom: true,
                switch_system_buttons: cfg!(target_os = "horizon"),
                drain_test: cfg!(all(
                    target_os = "horizon",
                    feature = "switch-media",
                    feature = "switch-private-tests"
                )),
                ..Default::default()
            },
        );
        model.back(); // Begin with game focus, never with a menu on screen.
        Self {
            host: host.clone(),
            catalog: crate::localized::catalog(
                &settings.global.app_locale,
                &crate::preferences::locale(),
            ),
            model,
            owner: None,
            changes: vec![],
            opening: false,
            gameplay_submitted: None,
            initial_rotation: None,
            cursor: None,
            wait_neutral: false,
            outcome: Outcome::Continue,
            view: Default::default(),
            decoded_video: None,
            #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
            spacing_fallback: false,
            capture: Default::default(),
            saves: Default::default(),
            comparison: None,
            pending_search: None,
            silent_rotation: false,
            worker: None,
            home: None,
            app: String::new(),
            screen: (1280, 720),
            runtime: Default::default(),
            lite: Default::default(),
            last_refresh: None,
            rumble: vec![],
            applet_returned: false,
            touch_seen: false,
            theme: settings.global.theme,
            native_touch: false,
            motion_queued: false,
            button_queued: false,
            _applet: Default::default(),
        }
    }

    /// Bind once after startup, before the first interactive frame.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn install_negotiated_info(&mut self, info: &artemis_host::ServerInfo) {
        self.host.install_negotiated_info(info);
        self.model.update_server(info);
        if self.visible() {
            self.view.reset_input();
            self.wait_neutral = true;
        }
    }

    /// Use the launch dimensions for resolution-dependent benchmark metadata.
    pub fn configure(&mut self, app: &str, home: &Path, screen: (i32, i32)) {
        self.app = app.into();
        self.home = Some(home.into());
        self.screen = screen;
        self.model.caps.benchmark_export = true;
    }

    pub fn live(&self) -> &Live {
        self.model.live()
    }
    pub fn overlay(&self) -> &Overlay {
        &self.model
    }
    pub fn changes(&mut self) -> impl Iterator<Item = Action> + '_ {
        self.changes.drain(..)
    }
    /// Apply a platform shortcut without changing the active page or selection.
    pub fn adjust_volume(&mut self, delta: i32) {
        if self.model.adjust_volume(delta) && !self.changes.contains(&Action::Volume) {
            self.changes.push(Action::Volume);
        }
    }
    pub fn scale(&self) -> ScaleMode {
        scale_mode(&self.live().profile)
    }
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn offer_preset_clock(&mut self) {
        self.offer_display_clock(self.live().profile.pacing_preset().vsync_default());
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn offer_display_clock(&mut self, enabled: bool) {
        self.model.offer_display_clock(enabled);
    }

    #[cfg(any(test, target_os = "horizon"))]
    pub(crate) fn offer_frame_recovery(&mut self) {
        self.model.frame_recovery = true;
    }

    #[cfg(all(any(test, target_os = "horizon"), feature = "switch-renderer-restart"))]
    pub(crate) fn take_renderer_request(
        &mut self,
        input_lent: bool,
    ) -> Option<artemis_overlay::Action> {
        let (action, requested) = self.model.renderer_request?;
        let restart = action != artemis_overlay::Action::SkipNextFrame;
        let fresh = requested.elapsed() <= std::time::Duration::from_millis(500);
        // Only a restart closes the menu and waits for gameplay to reclaim HID.
        // Frame actions run with the menu in control and expire on dismissal.
        if restart && !input_lent && fresh {
            return None;
        }
        self.model.renderer_request = None;
        let active = if restart {
            !self.visible()
        } else {
            matches!(self.model.page(), Page::Performance | Page::Options)
        };
        (fresh
            && active
            && self.model.frame_recovery
            && self.comparison.is_none()
            && self.pending_search.is_none())
        .then_some(action)
    }

    // Opening the overlay changes what we draw, not the video clock.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-display-clock")))]
    pub(crate) fn align_video(&self, available: bool, drain: bool) -> bool {
        available && self.live().display_clock == Some(true) && !drain
    }

    #[cfg(all(target_os = "horizon", feature = "switch-display-clock"))]
    pub(crate) fn clock_sample(&mut self, available: bool, phase: Option<u64>) {
        self.model.clock_available = available;
        self.model.clock_phase_us = phase;
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn clock_status(&mut self, status: (bool, u64, u64, u64)) {
        self.model.clock_status = status;
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn offer_in_place(&mut self) {
        self.model.in_place = Some(true);
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn in_place_writes(&mut self, writes: u64) {
        self.model.in_place_writes = writes;
    }

    pub fn visible(&self) -> bool {
        self.model.page() != Page::Closed
    }
    /// The gesture keyboard shares gameplay focus. The menu keyboard and
    /// other modal pages give short HOME and Capture presses back to the OS.
    pub fn gameplay_focus(&self) -> bool {
        !self.visible() || self.view.gameplay_keyboard()
    }
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn pointer_summary(&self) -> String {
        format!(
            "Gameplay pointer mode={:?} touch_seen={} mouse_motion_queued={} mouse_button_queued={}",
            self.live().profile.pointer_mode, self.touch_seen, self.motion_queued, self.button_queued
        )
    }

    /// True once after the modal software keyboard closes.
    pub fn take_applet_returned(&mut self) -> bool {
        std::mem::take(&mut self.applet_returned)
    }
    pub fn page(&self) -> Option<display::Page> {
        let (mut page, pointer) = self.view.page(&self.model)?;
        page.theme = self.theme;
        if let Some(c) = &self.catalog {
            crate::localized::overlay(c, &self.model, &mut page);
        }
        if let Some(index) = pointer {
            if let Some(warning) = self.model.pointer_warning(self.native_touch) {
                let detail = &mut page.rows[index].detail;
                detail.push_str(" · ");
                detail.push_str(
                    self.catalog
                        .as_ref()
                        .map_or(warning, |c| c.frontend(warning)),
                );
            }
        }
        Some(page)
    }

    /// Draw the keyboard for platforms with a native stream layer.
    pub fn keyboard_frame(&mut self, mode: display::Mode) -> Option<&display::Frame> {
        self.view
            .keyboard_frame(mode, &self.model.live().profile, self.catalog.as_deref())
    }
    /// Call before the first frame. Restore rotation without changing the
    /// current zoom or producing a settings edit. Input adopts it on frame().
    pub fn set_initial_rotation(&mut self, rotation: Rotation) {
        self.initial_rotation = Some(rotation);
        self.model.sync_view(rotation, self.live().zoom);
    }
    pub fn set_video_codec(&mut self, codec: Option<&'static str>) {
        self.model.video_codec = codec;
    }
    pub fn set_upscaling_supported(&mut self, enabled: bool) {
        self.model.caps.upscaling = enabled;
    }
    pub fn set_quit_allowed(&mut self, allowed: bool) {
        self.model.caps.can_quit = allowed;
    }
    pub fn set_input_only(&mut self) {
        self.model.caps.local_zoom = false;
        self.model.caps.drain_test = false;
        self.set_quit_allowed(false);
        self.set_upscaling_supported(false);
        self.model.disable_performance();
    }

    /// Forget any contacts and menu button history when video is lost.
    pub fn suspend_input<B: Backend>(&mut self, input: &mut PlayingInput<B>) {
        self.stop_rumble(u64::MAX);
        self.view.suspend_input(&self.model);
        self.wait_neutral = self.visible();
        input.request_release();
    }
    /// Optional external menu trigger, for example a platform system-button edge.
    pub fn open(&mut self) {
        if matches!(self.model.page(), Page::Keyboard | Page::Mouse) {
            // Interrupt on frame() so held keys and mouse buttons can drain.
            self.opening = true;
        } else {
            self.show(Page::Quick);
        }
    }
    fn show(&mut self, page: Page) {
        if self.visible() || self.outcome != Outcome::Continue {
            return;
        }
        #[cfg(any(
            test,
            all(
                target_os = "horizon",
                feature = "switch-media",
                feature = "switch-display-sweep"
            )
        ))]
        self.cancel_extreme();
        if matches!(
            self.model.comparison_status,
            ComparisonStatus::StartsSaved { .. }
                | ComparisonStatus::ExtremeSaved { .. }
                | ComparisonStatus::ExtremeFailed { .. }
                | ComparisonStatus::Reconnected
                | ComparisonStatus::BothSaved { .. }
                | ComparisonStatus::CheckFailed
        ) {
            self.model.comparison_status = ComparisonStatus::Idle;
        }
        self.model.show(page);
        self.owner = None;
        self.opening = true;
        self.wait_neutral = true;
        self.view = Default::default();
    }

    /// Use genuine decoder counters. The benchmark ignores pre-presentation samples.
    pub fn observe(&mut self, now: u64, snapshot: &StreamSnapshot, runtime: &RuntimeMetadata) {
        self.observe_with_link(now, snapshot, runtime, bench::Link::Unknown);
    }

    fn observe_sample(
        &mut self,
        now: u64,
        snapshot: &StreamSnapshot,
        runtime: &RuntimeMetadata,
    ) -> bool {
        self.decoded_video = snapshot.decoded_video;
        if self.pending_search.is_some() && self.visible() {
            self.pending_search = None;
        }
        if let Some(trace) = &mut self.capture.active {
            trace.network.drain(false);
            // Four samples per second for up to an hour. Long recordings
            // retain their prefix and report the omitted samples explicitly.
            if self.model.benchmark.sample_count() < 14_400 {
                self.model.benchmark.tick(now, Some(snapshot));
            } else if snapshot.pipeline.first_present.is_some() {
                trace.summary_dropped_samples += 1;
            }
        }
        if self.comparison.is_some() {
            self.advance_comparison(now, snapshot, runtime);
        }
        if self
            .last_refresh
            .is_some_and(|t| now.saturating_sub(t) < bench::SAMPLE_INTERVAL_MS)
        {
            return false;
        }
        self.last_refresh = Some(now);
        // Gameplay may lend out the input lane, so frame() alone is not enough.
        self.advance_saves();
        self.runtime = runtime.clone();
        true
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn set_recovery(
        &mut self,
        status: Option<&'static str>,
        omitted: Option<u64>,
        cooldown: Option<u64>,
    ) {
        self.model.recovery_cooldown = cooldown;
        self.model.recovery = status;
        self.model.recovery_omitted = omitted;
    }

    /// The Switch dashboard already draws the device, stream and latency readings.
    /// Keep its menu focused on actions and details that have no dashboard equivalent.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn observe_dashboard(
        &mut self,
        now: u64,
        snapshot: &StreamSnapshot,
        runtime: &RuntimeMetadata,
    ) {
        #[cfg(any(test, feature = "switch-display-sweep"))]
        self.advance_extreme(now, snapshot);
        if !self.observe_sample(now, snapshot, runtime) {
            return;
        }
        self.model.metrics = None;
        self.model.platform.clear();
        let scale = match self.scale() {
            ScaleMode::Fit => "Fit",
            ScaleMode::Fill => "Fill",
            ScaleMode::Stretch => "Stretch",
        };
        let range = if self.live().profile.force_full_range_video {
            "Full"
        } else {
            "Limited"
        };
        let details = self.model.dashboard_details.get_or_insert_with(Vec::new);
        details.clear();
        let fps = snapshot.decode.host_fps.max(0.0);
        details.push(("Host FPS", format!("~{fps:.2} FPS")));
        if let Some(source) = snapshot.delivery {
            details.push((
                "Source FPS (RTP)",
                source
                    .steady_fps
                    .map_or_else(|| "—".into(), |v| format!("{v:.2} FPS")),
            ));
        }
        details.push((
            "Queue jitter",
            format!("{:.1} ms", snapshot.queue.jitter_ms),
        ));
        let r = snapshot.render;
        details.push((
            "Post-processing",
            format!(
                "{:.2} ms (FSR {:.2} / RCAS {:.2} / D {:.2})",
                r.post_process.mean_ms.max(0.0),
                r.upscale.mean_ms.max(0.0),
                r.sharpen.mean_ms.max(0.0),
                r.dither.mean_ms.max(0.0)
            ),
        ));
        details.push(("Scale / range", format!("{scale} · {range}")));
    }

    /// Sample the active link together with the rest of the device snapshot.
    /// An unknown link and Wi-Fi with zero signal are distinct readings.
    pub fn observe_with_link(
        &mut self,
        now: u64,
        snapshot: &StreamSnapshot,
        runtime: &RuntimeMetadata,
        link: bench::Link,
    ) {
        if !self.observe_sample(now, snapshot, runtime) {
            return;
        }
        self.model.dashboard_details = None;
        let p = &self.live().profile;
        let display = bench::DisplaySettings {
            bitrate_kbps: p.bitrate_kbps,
            scale: self.scale(),
            full_range: p.force_full_range_video,
        };
        self.model.metrics = Some(self.lite.refresh(snapshot, display));
        let device = bench::DeviceReadings {
            battery_percent: runtime.battery_percent.filter(|level| *level <= 100),
            battery_power: runtime.battery_power,
            ..Default::default()
        };
        let mode = match runtime.operation_mode {
            bench::OperationMode::Unknown => "-",
            mode => mode.label(),
        };
        let connection = match link {
            bench::Link::Wifi(_) => "Wi-Fi signal",
            _ => "Network",
        };
        let signal = match (link, runtime.wifi.and_then(|w| w.rssi_dbm)) {
            (bench::Link::Wifi(_), Some(dbm)) => format!("{dbm} dBm"),
            _ => link.label(),
        };
        self.model.platform = vec![
            (connection.into(), signal),
            ("Operation mode".into(), mode.into()),
            (
                "CPU".into(),
                RuntimeMetadata::clock_label(runtime.cpu_clock_hz),
            ),
            (
                "GPU".into(),
                RuntimeMetadata::clock_label(runtime.gpu_clock_hz),
            ),
            (
                "Memory".into(),
                RuntimeMetadata::clock_label(runtime.memory_clock_hz),
            ),
            ("Battery".into(), device.battery_label()),
        ];
    }

    fn sync_view<B: Backend>(&mut self, input: &PlayingInput<B>) {
        let t = input.transform;
        self.model.sync_view(
            t.rotation,
            ZoomPan {
                zoom: t.zoom,
                pan_x: t.pan[0],
                pan_y: t.pan[1],
            },
        );
    }

    fn begin_overlay<B: Backend>(&mut self, input: &mut PlayingInput<B>, now: u64) {
        self.opening = false;
        self.sync_view(input);
        // Only a finger gesture can open a keyboard directly from gameplay.
        // Menu transitions below create a focusable keyboard instead.
        let gesture = self.model.page() == Page::Keyboard;
        self.view.sync_keyboard(&self.model, gesture, now);
        input.set_keyboard_open(gesture);
        self.wait_neutral = !gesture;
        input.pause_gameplay();
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn can_lend_input(&self) -> bool {
        !self.visible() && !self.wait_neutral && !self.opening && self.outcome == Outcome::Continue
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn accept_gameplay(&mut self, report: &crate::lifecycle::gameplay::Report) {
        self.gameplay_submitted = report.submitted.then_some(Submitted {
            open: match report.gesture {
                Some(Gesture::OpenOverlay) => Some(Page::Quick),
                Some(Gesture::ShowKeyboard) => Some(Page::Keyboard),
                _ => None,
            },
        });
        self.touch_seen |= report.touch;
        self.motion_queued |= report.motion;
        self.button_queued |= report.button;
    }

    /// Consume one capture from PlayingInput::sample. Do not submit again.
    pub fn frame<B: Backend>(
        &mut self,
        input: &mut PlayingInput<B>,
        capture: Capture,
        q: &impl Queue,
        now: u64,
        frame: Size,
        screen: Size,
    ) -> Outcome {
        if self.outcome != Outcome::Continue {
            return self.outcome;
        }
        let submitted = self.gameplay_submitted.take();
        if let Some(rotation) = self.initial_rotation.take() {
            let t = input.transform;
            input.set_view(
                ZoomPan {
                    zoom: t.zoom,
                    pan_x: t.pan[0],
                    pan_y: t.pan[1],
                },
                rotation,
            );
        }
        self.view.expire_keyboard_hints(now);
        self.stop_rumble(now);
        for event in q.events() {
            input.feedback(event, now);
        }
        let features = q.features();
        self.native_touch = features & artemis_stream::PEN_TOUCH_EVENTS != 0;
        self.model.connected = capture.controllers as i32;
        if capture.quit {
            self.outcome = Outcome::Disconnect {
                quit: self.model.caps.can_quit && self.live().profile.terminate_app_on_disconnect,
            };
            input.pause(|packet| q.input(packet));
            return self.outcome;
        }
        if (capture.overlay || self.opening)
            && matches!(self.model.page(), Page::Keyboard | Page::Mouse)
        {
            let effects = self.model.interrupt_input();
            self.apply(effects, input, q, now);
            self.owner = capture.opener;
            self.view = Default::default();
            input.set_keyboard_open(false);
        } else if capture.mouse && self.view.gameplay_keyboard() {
            let effects = self.model.back();
            self.apply(effects, input, q, now);
            self.show(Page::Mouse);
            self.owner = capture.opener;
        } else if !self.visible() && !self.wait_neutral && (capture.overlay || capture.mouse) {
            self.show(if capture.overlay {
                Page::Quick
            } else {
                Page::Mouse
            });
            self.owner = capture.opener;
        }
        if self.opening {
            self.begin_overlay(input, now);
        }
        if !input.flush_release(|packet| self.view.forward_gameplay(q, packet)) {
            return self.outcome;
        }
        if self.view.take_text_request() {
            self.edit(None, q);
            return self.outcome;
        }
        let raw = input.menu_pad(self.owner);
        if self.wait_neutral {
            if raw.buttons != Buttons::default() || input.peripherals().touch_count != 0 {
                input.poll_keys(now, |p| q.input(p));
                return self.outcome;
            }
            self.wait_neutral = false;
            self.view.reset_input();
        }
        self.advance_saves();
        let effects = self.poll_worker();
        self.apply(effects, input, q, now);
        let was_visible = self.visible();
        let gameplay_keyboard = self.view.gameplay_keyboard();
        let mut open = None;
        if let Some(done) = submitted {
            open = done.open;
        } else if !was_visible || gameplay_keyboard {
            self.touch_seen |= input.peripherals().touch_count != 0;
            input.submit(
                now,
                features,
                frame,
                screen,
                |packet| {
                    let motion = matches!(packet, Input::MouseMove(..));
                    let button = matches!(packet, Input::MouseButton { .. });
                    let queued = self.view.forward_gameplay(q, packet);
                    self.motion_queued |= queued && motion;
                    self.button_queued |= queued && button;
                    queued
                },
                |event| match event {
                    LocalEvent::Gesture(Gesture::OpenOverlay) => open = Some(Page::Quick),
                    LocalEvent::Gesture(Gesture::ShowKeyboard) if open.is_none() => {
                        open = Some(Page::Keyboard)
                    }
                    // PlayingInput applies pinch directly to its presentation transform.
                    _ => {}
                },
            );
        }
        // Both input paths open after processing the triggering sample.
        if let Some(page) = open.filter(|_| !was_visible) {
            self.show(page);
            self.begin_overlay(input, now);
        }
        if was_visible {
            if !gameplay_keyboard {
                input.poll_keys(now, |packet| q.input(packet));
            }
            if self.model.page() == Page::Diagnostics {
                self.model.diagnostics = input.sample_diagnostics(self.model.slot());
            }
            let before = self.model.page();
            let effects = self.view.update(
                &mut self.model,
                raw,
                capture.pressed,
                input.peripherals(),
                now,
            );
            if let Some(action) = self.view.keyboard.as_mut().and_then(|k| k.pointer.take()) {
                use keyboard::Pointer::*;
                let plan = artemis_video::presentation::PresentationPlan::new(
                    if frame.valid() { frame } else { screen },
                    screen,
                    self.scale(),
                    input.transform,
                    false,
                );
                let position = |[x, y]: [u32; 2]| {
                    screen.valid()
                        && plan
                            .local_to_stream([x as f32 / 1280., y as f32 / 720.])
                            .is_some_and(|[u, v]| {
                                q.input(Input::MousePosition {
                                    x: (u * 32766.).round() as i16,
                                    y: (v * 32766.).round() as i16,
                                    width: 32767,
                                    height: 32767,
                                })
                            })
                };
                let mut button = |down: bool| {
                    input
                        .mouse()
                        .touch_button(down.then_some(artemis_input::MouseButton::Left), |e| {
                            artemis_pad::stream_input(e).is_some_and(|p| q.input(p))
                        })
                };
                match action {
                    Click(xy) if position(xy) => {
                        button(true);
                        button(false);
                    }
                    Start(origin, xy) if position(origin) && button(true) => {
                        position(xy);
                    }
                    Move(xy) => {
                        position(xy);
                    }
                    Up => {
                        button(false);
                    }
                    _ => {}
                }
            }
            if self.model.page() == Page::Keyboard {
                if let Some(keys) = self.view.held_keys() {
                    if !input.screen_keys(&keys, |packet| q.input(packet)) {
                        self.view.notice("Key input pending");
                    }
                }
            }
            self.apply(effects, input, q, now);
            if before != self.model.page() {
                input.set_keyboard_open(self.model.page() == Page::Keyboard);
                self.view.sync_keyboard(&self.model, false, now);
                self.view.reset_touch();
                // No controller action dismissed a touch-only keyboard.
                // Pads::pause already suppresses the dismissing contact.
                if gameplay_keyboard && !self.visible() {
                    self.wait_neutral = false;
                }
            } else if gameplay_keyboard != self.view.gameplay_keyboard() {
                // The language picker is modal even on the touch keyboard.
                input.request_release();
                self.wait_neutral = true;
            }
            if self.model.page() == Page::Mouse && !self.wait_neutral && screen.valid() {
                let plan = artemis_video::presentation::PresentationPlan::new(
                    if frame.valid() { frame } else { screen },
                    screen,
                    self.scale(),
                    input.transform,
                    false,
                );
                let cursor = &mut self.cursor;
                let mut position = |dx: i16, dy: i16| {
                    let d = plan.destination;
                    let [x, y] = cursor.unwrap_or([screen.width / 2, screen.height / 2]);
                    let bound = |v: i32, start: f32, len: f32| {
                        let lo = start.ceil() as i32;
                        v.clamp(lo, lo.max((start + len).ceil() as i32 - 1))
                    };
                    let next = [
                        bound(x + i32::from(dx), d.x, d.width),
                        bound(y + i32::from(dy), d.y, d.height),
                    ];
                    if *cursor == Some(next) {
                        return true;
                    }
                    let Some([u, v]) = plan.local_to_stream([
                        next[0] as f32 / screen.width as f32,
                        next[1] as f32 / screen.height as f32,
                    ]) else {
                        return false;
                    };
                    let sent = q.input(Input::MousePosition {
                        x: (u * 32766.).round() as i16,
                        y: (v * 32766.).round() as i16,
                        width: 32767,
                        height: 32767,
                    });
                    if sent {
                        *cursor = Some(next);
                    }
                    sent
                };
                // Send the initial host position before the first click.
                position(0, 0);
                self.model
                    .mouse_frame(input.mouse(), raw, now, |packet| match packet {
                        Input::MouseMove(x, y) => position(x, y),
                        _ => q.input(packet),
                    });
            }
        }
        if self.model.page() != Page::Mouse {
            self.cursor = None;
        }
        // A pinch updates the presentation even if the menu is never opened
        // again. Capture it before a disconnect drains the overlay settings.
        if input.pinch && !self.visible() {
            self.sync_view(input);
        }
        input.flush_release(|packet| q.input(packet));
        self.outcome
    }

    fn apply<B: Backend>(
        &mut self,
        effects: Vec<Effect>,
        input: &mut PlayingInput<B>,
        q: &impl Queue,
        now: u64,
    ) {
        // Start/stop actions change the model even when no effects are emitted.
        self.sync_benchmark(now);
        // A setting changed on an open page releases host input, but the menu keeps
        // tracking its own buttons. Waiting for rest here would forget a held
        // stick, and every frame would then count as a new push.
        let stays = effects.iter().any(|e| matches!(e, Effect::Changed(_)));
        for effect in effects {
            match effect {
                Effect::ReleaseInput => {
                    input.request_release();
                    self.wait_neutral |= !stays;
                }
                Effect::Dismiss => self.view = Default::default(),
                Effect::Disconnect { quit } => self.outcome = Outcome::Disconnect { quit },
                Effect::Changed(action) => {
                    let live = self.live();
                    match action {
                        Action::GuideButtons | Action::MouseButtons | Action::MouseHold => input
                            .set_chords(&live.guide_buttons, &live.mouse_buttons, live.mouse_hold),
                        Action::Zoom
                        | Action::PanX
                        | Action::PanY
                        | Action::ResetZoom
                        | Action::Rotate => input.set_view(live.zoom, live.rotation),
                        _ => input.update_profile(&live.profile),
                    }
                    if !self.changes.contains(&action) {
                        self.changes.push(action);
                    }
                }
                Effect::Key(_) | Effect::Shortcut(_) => {
                    let ok =
                        effect.send_keys(input.keyboard(), now, |p| q.input(p)) == Some(Ok(()));
                    self.model.report(effect, ok);
                    if !ok {
                        self.view.notice("Key input failed");
                    }
                }
                Effect::ServerCommand(i) => {
                    let ok = self.host.info().command_index(i as usize) == Some(i) && q.server(i);
                    self.model.report(effect, ok);
                }
                Effect::CaptureButtons(a) => self.view.capture(a),
                Effect::ConnectedPlayers(n) => self.view.players(n),
                Effect::Rumble {
                    slot,
                    strength,
                    duration_ms,
                } => {
                    self.stop_rumble(u64::MAX);
                    for (i, device) in input.devices().enumerate() {
                        if slot.is_none_or(|slot| slot == i) && view::rumble(device, strength) {
                            self.rumble
                                .push((device, now.saturating_add(duration_ms.into())));
                        }
                    }
                    if self.rumble.is_empty() {
                        self.view.notice("Rumble unavailable");
                    }
                }
                Effect::Clipboard {
                    action: Action::Edit,
                    request,
                } => {
                    self.edit(Some(request), q);
                }
                Effect::Clipboard { action, request } => self.clipboard(action, request),
                Effect::SaveBenchmark => self.save_benchmark(),
                Effect::ComparePacing => self.toggle_comparison(false),
                Effect::DrainTest
                | Effect::RecoveryTest
                | Effect::BacklogProbe
                | Effect::BacklogSearch
                    if !cfg!(any(test, feature = "switch-private-tests")) => {}
                Effect::DrainTest => self.toggle_comparison(true),
                Effect::RecoveryTest => self.toggle_recovery(),
                Effect::BacklogProbe => self.toggle_probe(),
                Effect::BacklogSearch => self.start_rotation(),
                Effect::LoadResults(direction) => {
                    let kind = self
                        .model
                        .results
                        .as_ref()
                        .map_or(artemis_overlay::ResultKind::Comparison, |p| p.kind);
                    self.load_history(direction, kind);
                }
                Effect::LoadBenchmark { current } => self.load_history(
                    0,
                    if current {
                        artemis_overlay::ResultKind::Current
                    } else {
                        artemis_overlay::ResultKind::Benchmark
                    },
                ),
            }
        }
    }

    fn stop_rumble(&mut self, now: u64) {
        self.rumble
            .retain(|&(device, until)| now < until || !view::rumble(device, 0));
    }

    fn edit(&mut self, request: Option<u64>, q: &impl Queue) {
        let initial = request.map(|_| self.model.clipboard());
        let result = view::edit(initial);
        self.applet_returned = true;
        self.wait_neutral = true;
        match result {
            view::Edit::Exit => self.outcome = Outcome::Exit,
            view::Edit::Failed => self
                .view
                .notice("Keyboard unavailable or text exceeds 120 UTF-16 units"),
            _ => {}
        }
        if let Some(request) = request {
            let text = if let view::Edit::Text(text) = result {
                Ok(text)
            } else {
                Err(())
            };
            self.model.finish_clipboard(request, text);
        } else if let view::Edit::Text(text) = result {
            if !text.is_empty() && !q.text(text) {
                self.view.notice("Text input failed");
            }
        }
    }
}
