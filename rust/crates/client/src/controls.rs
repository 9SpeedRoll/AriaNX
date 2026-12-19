//! In-stream adapter for the applet thread. Enable this module with the
//! pad, display, overlay, video and benchmark dependencies. Only the Connection
//! implementation needs native-stream. A test queue needs no native libraries.
//!
//! Construct StreamMenu::new(&settings, &effective_profile, &host) before play.
//! Call configure once with the app name and working directory. After startup,
//! sample pads once, then call frame(&mut pads, &connection, now_ms, plan.as_ref()).
//! This replaces pads.submit. Route connection events to pads.feedback using the
//! live rumble force. Keep pumping video and call observe with fresh statistics
//! even while the menu is hidden. Draw page() over video on the same window.
//!
//! Apply live() audio volume (keep input-only muted), scale(), transform(),
//! full range and pacing in the media loop. Consume changes() for persistence
//! or additional renderer options. The effective profile is session-local.
//! Break playback on Disconnect or Exit. On every exit, disconnect pads, stop
//! the connection, then call shutdown with an applet pump before dropping pads.
//! Only confirmed quit runs host.cancel() there. Keep input-only audio muted.
//! Link pad/native/pad.c and switch/preferences.c on Switch. A platform text
//! applet can suspend playback, so reset video stall timers on return.
use crate::{
    control::{Connected, Result, Transport},
    desktop::Desktop,
};
use artemis_benchmark::{self as bench, PerformanceLite, RuntimeMetadata, StreamSnapshot};
use artemis_display as display;
use artemis_input::{self as input, Button, Buttons, Chord, Gesture, MenuChords, Pad};
use artemis_overlay::{Action, Capabilities, Effect, Live, Overlay, Page};
use artemis_pad::{Backend, FrameOptions, LocalEvent, Pads};
use artemis_settings::{Profile, Settings};
use artemis_stream::Input;
use artemis_video::presentation::{DisplayTransform, PresentationPlan, ScaleMode};
use std::{
    path::{Path, PathBuf},
    thread::JoinHandle,
};

mod jobs;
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Disconnect { quit: bool },
    Exit,
}

pub struct StreamMenu<T: Transport + Clone + Send + 'static = Desktop> {
    host: Connected<T>,
    model: Overlay,
    menu: Chord,
    chords: [MenuChords; input::MAX_CONTROLLERS],
    owner: Option<u32>,
    pointer: input::PointerSettings,
    swipe: bool,
    layout: Vec<(Button, Button)>,
    changes: Vec<Action>,
    release_pending: bool,
    wait_neutral: bool,
    outcome: Outcome,
    view: view::View,
    worker: Option<(Job, JoinHandle<Result<String>>)>,
    home: Option<PathBuf>,
    app: String,
    screen: (i32, i32),
    runtime: RuntimeMetadata,
    lite: PerformanceLite,
    last_refresh: Option<u64>,
    rumble: Vec<(u32, u64)>,
    applet_returned: bool,
    // Drop can stop a local rumble pulse, so it must run on the HID thread.
    _applet: std::marker::PhantomData<std::rc::Rc<()>>,
}

// Borealis settings ordinals, independent of libnx and GameStream bit values.
const KEYS: [Button; 17] = {
    use Button::*;
    [
        Lt, Lb, Lsb, Up, Right, Down, Left, Back, Guide, Start, Rsb, Y, B, A, X, Rb, Rt,
    ]
};
fn buttons(ids: &[i32]) -> Buttons {
    // A malformed saved binding must never turn into a shorter chord.
    if ids.iter().any(|&i| i < 0 || i as usize >= KEYS.len()) {
        return Buttons::default();
    }
    ids.iter().map(|&i| KEYS[i as usize]).collect()
}
fn chord(ids: &[i32], seconds: i32) -> Chord {
    Chord {
        buttons: buttons(ids),
        hold_seconds: seconds.clamp(0, 5) as u32,
    }
}

impl<T: Transport + Clone + Send + 'static> StreamMenu<T> {
    pub fn new(settings: &Settings, profile: &Profile, host: &Connected<T>) -> Self {
        let g = &settings.global;
        let mut model = Overlay::new(
            settings,
            profile.clone(),
            host.info(),
            Capabilities {
                can_quit: host.info().paired,
                ..Default::default()
            },
        );
        model.back(); // Begin with game focus, never with a menu on screen.
        let p = settings.pointer.normalized();
        let r = p.region;
        let layout = if profile.mapping_layout_title == settings.builtin_layout_titles[1] {
            use Button::*;
            vec![(A, B), (B, A), (X, Y), (Y, X)]
        } else {
            settings
                .mapping_layouts
                .iter()
                .find(|m| m.title == profile.mapping_layout_title)
                .into_iter()
                .flat_map(|m| &m.mapping)
                .filter_map(|(from, to)| {
                    Some((
                        *KEYS.get(from.parse::<usize>().ok()?)?,
                        *KEYS.get(to.parse::<usize>().ok()?)?,
                    ))
                })
                .collect()
        };
        Self {
            host: host.clone(),
            model,
            menu: chord(
                g.overlay_buttons.as_deref().unwrap_or(&[7, 9]),
                g.overlay_hold_time,
            ),
            chords: std::array::from_fn(|_| MenuChords::default()),
            owner: None,
            pointer: input::PointerSettings {
                natural_scrolling: p.natural_scrolling,
                tap_to_click: p.tap_to_click,
                two_finger_right_click: p.two_finger_right_click,
                sensitivity: [p.sensitivity_x, p.sensitivity_y],
                scroll_sensitivity: p.scroll_sensitivity,
                drag_threshold: p.drag_threshold,
                region: [r.left, r.top, r.right, r.bottom],
                ..Default::default()
            },
            swipe: !g.disable_overlay_swipe,
            layout,
            changes: vec![],
            release_pending: false,
            wait_neutral: false,
            outcome: Outcome::Continue,
            view: Default::default(),
            worker: None,
            home: None,
            app: String::new(),
            screen: (1280, 720),
            runtime: Default::default(),
            lite: Default::default(),
            last_refresh: None,
            rumble: vec![],
            applet_returned: false,
            _applet: Default::default(),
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
    pub fn changes(&mut self) -> impl Iterator<Item = Action> + '_ {
        self.changes.drain(..)
    }
    pub fn scale(&self) -> ScaleMode {
        match self.live().profile.scale_mode {
            artemis_settings::ScaleMode::Fit => ScaleMode::Fit,
            artemis_settings::ScaleMode::Fill => ScaleMode::Fill,
            artemis_settings::ScaleMode::Stretch => ScaleMode::Stretch,
        }
    }
    pub fn transform(&self) -> DisplayTransform {
        let l = self.live();
        DisplayTransform {
            rotation: l.rotation,
            zoom: l.zoom.zoom,
            pan: [l.zoom.pan_x, l.zoom.pan_y],
        }
        .normalized()
    }
    pub fn visible(&self) -> bool {
        self.model.page() != Page::Closed
    }
    /// True once after the modal software keyboard closes.
    pub fn take_applet_returned(&mut self) -> bool {
        std::mem::take(&mut self.applet_returned)
    }
    pub fn page(&self) -> Option<display::Page> {
        self.view.page(&self.model)
    }
    pub fn set_upscaling_supported(&mut self, enabled: bool) {
        self.model.caps.upscaling = enabled;
    }
    pub fn set_quit_allowed(&mut self, allowed: bool) {
        self.model.caps.can_quit = allowed;
    }
    /// Optional external menu trigger, for example a platform system-button edge.
    pub fn open(&mut self) {
        self.show(Page::Quick);
    }
    fn show(&mut self, page: Page) {
        if self.visible() || self.outcome != Outcome::Continue {
            return;
        }
        self.model.show(page);
        self.owner = None;
        self.release_pending = true;
        self.wait_neutral = true;
        self.view = Default::default();
    }

    /// Use genuine decoder counters. The benchmark ignores pre-presentation samples.
    pub fn observe(&mut self, now: u64, snapshot: &StreamSnapshot, runtime: &RuntimeMetadata) {
        self.model.benchmark.tick(now, Some(snapshot));
        if self
            .last_refresh
            .is_some_and(|t| now.saturating_sub(t) < bench::SAMPLE_INTERVAL_MS)
        {
            return;
        }
        self.last_refresh = Some(now);
        self.runtime = runtime.clone();
        let p = &self.live().profile;
        let display = bench::DisplaySettings {
            bitrate_kbps: p.bitrate_kbps,
            scale: self.scale(),
            full_range: p.force_full_range_video,
        };
        self.model.metrics = Some(self.lite.refresh(snapshot, display));
        let mut rows = vec![(
            "Operation mode".into(),
            runtime.operation_mode.label().into(),
        )];
        for (name, hz) in [
            ("CPU", runtime.cpu_clock_hz),
            ("GPU", runtime.gpu_clock_hz),
            ("Memory", runtime.memory_clock_hz),
        ] {
            if hz != 0 {
                rows.push((name.into(), RuntimeMetadata::clock_label(hz)));
            }
        }
        if let Some(battery) = runtime.battery_percent {
            rows.push(("Battery".into(), format!("{battery}%")));
        }
        self.model.platform = rows;
    }

    fn configure_pads<B: Backend>(&self, pads: &mut Pads<B>) {
        let live = self.live();
        let p = &live.profile;
        pads.mapping.deadzones = [p.deadzone_left, p.deadzone_right];
        pads.mapping.guide = buttons(&live.guide_buttons);
        if pads.mapping.layout != self.layout {
            pads.mapping.layout.clone_from(&self.layout);
        }
        pads.input.controllers.motion.enabled = p.forward_motion;
        pads.input.controllers.motion.allow_console = p.console_motion_fallback;
    }

    fn game<B: Backend>(
        &mut self,
        pads: &mut Pads<B>,
        q: &impl Queue,
        now: u64,
        plan: Option<&PresentationPlan>,
    ) {
        let l = self.live();
        let p = &l.profile;
        let mode = match p.pointer_mode {
            artemis_settings::PointerMode::Multitouch => input::PointerMode::MultiTouch,
            artemis_settings::PointerMode::Absolute => input::PointerMode::Absolute,
            artemis_settings::PointerMode::AbsoluteSwapped => input::PointerMode::AbsoluteSwapped,
            artemis_settings::PointerMode::NaturalTrackpad => input::PointerMode::TrackpadNatural,
            artemis_settings::PointerMode::GamingTrackpad => input::PointerMode::TrackpadGaming,
            artemis_settings::PointerMode::Disabled => input::PointerMode::Disabled,
        };
        let options = FrameOptions {
            map: &|xy| plan.map_or(Some(xy), |plan| plan.local_to_stream(xy)),
            rotate: &|xy| plan.map_or(xy, |plan| plan.rotation.local_vector_to_stream(xy)),
            touch: input::TouchContext {
                mouse: l.mouse_settings(),
                pointer: input::PointerSettings {
                    mode,
                    ..self.pointer
                },
                overlay_swipe: self.swipe,
                native_touch: q.features() & artemis_stream::PEN_TOUCH_EVENTS != 0,
                keyboard_fingers: usize::try_from(p.keyboard_fingers)
                    .ok()
                    .filter(|n| (3..=5).contains(n)),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut open = None;
        pads.submit_frame(
            now,
            &options,
            |packet| q.input(packet),
            |event| match event {
                LocalEvent::Gesture(Gesture::OpenOverlay) => open = Some(Page::Quick),
                LocalEvent::Gesture(Gesture::ShowKeyboard) => open = Some(Page::Keyboard),
                _ => {}
            },
        );
        if let Some(page) = open {
            self.show(page);
        }
    }

    /// Accept an already sampled frame. Never also submit that frame to Pads.
    pub fn frame<B: Backend>(
        &mut self,
        pads: &mut Pads<B>,
        q: &impl Queue,
        now: u64,
        plan: Option<&PresentationPlan>,
    ) -> Outcome {
        if self.outcome != Outcome::Continue {
            return self.outcome;
        }
        self.stop_rumble(now);
        self.configure_pads(pads);
        self.model.connected = pads.samples().len() as i32;
        let effects = self.poll_worker();
        self.apply(effects, pads, q, now);
        let mouse = chord(&self.live().mouse_buttons, self.live().mouse_hold);
        let mut trigger = None;
        let mut pending_chord = false;
        for (slot, chords) in self.chords.iter_mut().enumerate() {
            let down = pads
                .samples()
                .get(slot)
                .map(|s| s.pad.buttons)
                .unwrap_or_default();
            let open = chords.update(down, self.menu, mouse, false, now);
            pending_chord |= (self.menu.hold_seconds == 0 && down.matches(self.menu.buttons))
                || (mouse.hold_seconds == 0 && down.matches(mouse.buttons));
            if open.overlay {
                trigger = Some((Page::Quick, slot));
            } else if open.mouse && trigger.is_none() {
                trigger = Some((Page::Mouse, slot));
            }
        }
        let usb = &pads.peripherals;
        let escape = usb.keys[..(usb.key_count as usize).min(usb.keys.len())]
            .last()
            .is_some_and(|k| k.bits[0] & (1 << 41) != 0);
        let escape_open = self.chords[0].escape(escape, now);
        if !self.visible() && !self.wait_neutral {
            if let Some((page, slot)) = trigger {
                self.show(page);
                self.owner = Some(pads.samples()[slot].device);
            } else if escape_open {
                self.open();
            } else if pending_chord {
                // MenuChords fires on the second sample. Suppress the first
                // complete zero-hold combination instead of leaking it to play.
                pads.input
                    .keyboard
                    .poll(now, artemis_overlay::stream_sink(|p| q.input(p)));
                return self.outcome;
            }
        }
        let raw = pads
            .samples()
            .iter()
            .find(|s| Some(s.device) == self.owner)
            .or_else(|| pads.samples().first())
            .map(|s| s.pad)
            .unwrap_or_default();
        if self.release_pending {
            self.release_pending = !pads.pause(|packet| q.input(packet));
            if self.release_pending {
                return self.outcome;
            }
        }
        if self.wait_neutral {
            if raw.buttons != Buttons::default() || pads.peripherals.touch_count != 0 {
                return self.outcome;
            }
            self.wait_neutral = false;
            self.view.reset_input();
        }
        if !self.visible() {
            self.game(pads, q, now, plan);
        } else {
            pads.input
                .keyboard
                .poll(now, artemis_overlay::stream_sink(|p| q.input(p)));
            if self.model.page() == Page::Diagnostics {
                let mut states = [Pad::default(); input::MAX_CONTROLLERS];
                for (dest, s) in states.iter_mut().zip(pads.samples()) {
                    *dest = s.pad;
                }
                let count = pads.samples().len();
                pads.input
                    .controllers
                    .sample(&states[..count], &pads.mapping);
                self.model.diagnostics = pads.input.controllers.diagnostics(self.model.slot());
            }
            let before = self.model.page();
            let effects = self
                .view
                .update(&mut self.model, raw, &pads.peripherals, now);
            self.apply(effects, pads, q, now);
            if before != self.model.page() {
                self.view.reset_touch();
            }
            if self.model.page() == Page::Mouse && !self.wait_neutral {
                self.model
                    .mouse_frame(&mut pads.input.mouse, raw, now, |p| q.input(p));
            }
        }
        if self.release_pending {
            self.release_pending = !pads.pause(|packet| q.input(packet));
        }
        self.outcome
    }

    fn apply<B: Backend>(
        &mut self,
        effects: Vec<Effect>,
        pads: &mut Pads<B>,
        q: &impl Queue,
        now: u64,
    ) {
        for effect in effects {
            match effect {
                Effect::ReleaseInput => {
                    self.release_pending = true;
                    self.wait_neutral = true;
                }
                Effect::Dismiss => self.view = Default::default(),
                Effect::Disconnect { quit } => self.outcome = Outcome::Disconnect { quit },
                Effect::Changed(action) => {
                    if !self.changes.contains(&action) {
                        self.changes.push(action);
                    }
                }
                Effect::Key(_) | Effect::Shortcut(_) => {
                    let ok = effect.send_keys(&mut pads.input.keyboard, now, |p| q.input(p))
                        == Some(Ok(()));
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
                    for (i, s) in pads.samples().iter().enumerate() {
                        if slot.is_none_or(|slot| slot == i) && view::rumble(s.device, strength) {
                            self.rumble
                                .push((s.device, now.saturating_add(duration_ms.into())));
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
                Effect::SaveBenchmark => self.export(),
            }
        }
        if self.view.take_text_request() {
            self.edit(None, q);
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
