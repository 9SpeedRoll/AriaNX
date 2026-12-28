//! UI-thread stream input. Sample once, handle local actions, then submit if
//! gameplay owns focus. Use the same mode and transform for video presentation.
//! The sink returns true only for packets accepted by the connection owner.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use artemis_input::{
    Button, Buttons, Chord, Diagnostics, Keyboard, MenuChords, Mouse, MouseSettings, Pad,
    PointerMode, PointerSettings, TouchContext, TouchProfile, MAX_CONTROLLERS,
};
use artemis_pad::{stream_input, Backend, FrameOptions, LocalEvent, Pads, Peripherals};
use artemis_settings::{self as settings, Profile, Settings, ZoomPan};
use artemis_stream::{Event, Input, PEN_TOUCH_EVENTS};
use artemis_video::presentation::{DisplayTransform, PresentationPlan, Rotation, ScaleMode, Size};

#[cfg(test)]
mod tests;

// Settings use the pinned Borealis ControllerButton order, as in preferences.rs.
// Raw Switch and host button bits have different values.
pub const BUTTONS: [Button; 17] = {
    use Button::*;
    [
        Lt, Lb, Lsb, Up, Right, Down, Left, Back, Guide, Start, Rsb, Y, B, A, X, Rb, Rt,
    ]
};

const QUIT_CHORD: [Button; 4] = [Button::Lb, Button::Rb, Button::Start, Button::Back];

fn button(id: i32) -> Option<Button> {
    BUTTONS.get(usize::try_from(id).ok()?).copied()
}

fn binding(ids: &[i32]) -> Buttons {
    // A damaged binding must not become a shorter, easier-to-trigger chord.
    ids.iter()
        .map(|&id| button(id))
        .collect::<Option<Buttons>>()
        .unwrap_or_default()
}

fn chord(ids: &[i32], hold: i32) -> Chord {
    Chord {
        buttons: binding(ids),
        hold_seconds: hold.clamp(0, 5) as u32,
    }
}

fn layout(s: &Settings, title: &str) -> Vec<(Button, Button)> {
    let index = s.mapping_layout_index(title);
    use Button::*;
    match index {
        0 => vec![],
        1 => vec![(A, B), (B, A), (X, Y), (Y, X)],
        _ => s
            .mapping_layouts
            .get(index - 2)
            .into_iter()
            .flat_map(|l| &l.mapping)
            .filter_map(|(from, to)| Some((button(from.parse().ok()?)?, button(to.parse().ok()?)?)))
            .collect(),
    }
}

fn view(zoom: ZoomPan, rotation: Rotation) -> DisplayTransform {
    let z = zoom.normalized();
    DisplayTransform {
        rotation,
        zoom: z.zoom,
        pan: [z.pan_x, z.pan_y],
    }
}

pub(crate) fn scale_mode(p: &Profile) -> ScaleMode {
    match p.scale_mode {
        settings::ScaleMode::Fit => ScaleMode::Fit,
        settings::ScaleMode::Fill => ScaleMode::Fill,
        settings::ScaleMode::Stretch => ScaleMode::Stretch,
    }
}

/// Physical buttons before UI swaps. Feed pressed edges to Overlay::press.
/// Check quit first, and use cancel only while waiting for stream startup.
#[derive(Default, Debug, Clone, Copy)]
pub struct Capture {
    pub controllers: usize,
    pub quit: bool,
    pub cancel: bool,
    pub overlay: bool,
    pub mouse: bool,
    /// Physical device that opened this menu. None for USB Escape.
    pub opener: Option<u32>,
    pub buttons: Buttons,
    pub pressed: Buttons,
}

#[derive(Default)]
struct Player {
    device: Option<u32>,
    menu: MenuChords,
    captured: Buttons,
}

/// Session-owned settings contain no host credentials. The optional virtual
/// layout and local pinch are off until enabled by the frontend.
pub struct PlayingInput<B: Backend> {
    pads: Pads<B>,
    players: [Player; MAX_CONTROLLERS],
    escape: MenuChords,
    escape_captured: bool,
    overlay: Chord,
    mouse: Chord,
    touch: TouchContext,
    force: f32,
    blocked: bool,
    paused: bool,
    release_pending: bool,
    previous: Buttons,
    viewport: Option<(Size, Size)>,
    pub mode: ScaleMode,
    pub transform: DisplayTransform,
    pub pinch: bool,
    virtual_pad: Option<TouchProfile>,
    silent: Arc<AtomicBool>,
}

#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
impl PlayingInput<artemis_pad::Libnx> {
    pub fn open(settings: &Settings, profile: &Profile) -> Result<Self, &'static str> {
        let pads = artemis_pad::SwitchPads::open().map_err(|_| "Controller setup failed")?;
        Ok(Self::new(pads, settings, profile))
    }

    /// Read the USB mouse directly until this session ends.
    #[cfg(feature = "switch-media")]
    pub(crate) fn use_raw_mouse(&mut self, home: &std::path::Path) {
        if let Some(source) = crate::raw_mouse::RawMouse::start(home) {
            self.pads.set_mouse_source(source);
        }
    }
}

impl<B: Backend> PlayingInput<B> {
    pub fn new(pads: Pads<B>, s: &Settings, p: &Profile) -> Self {
        let mut this = Self {
            pads,
            players: Default::default(),
            escape: Default::default(),
            escape_captured: false,
            overlay: Default::default(),
            mouse: Default::default(),
            touch: Default::default(),
            force: 1.,
            blocked: false,
            paused: false,
            release_pending: false,
            previous: Buttons::default(),
            viewport: None,
            mode: ScaleMode::default(),
            transform: DisplayTransform::default(),
            pinch: false,
            virtual_pad: None,
            silent: Default::default(),
        };
        this.configure(s, p);
        this.release_pending = false;
        this
    }

    /// Release everything and queue nothing more while the host is unheard,
    /// so that a dropout does not end by replaying what was pressed in it.
    pub fn watch_link(&mut self, silent: Arc<AtomicBool>) {
        self.silent = silent;
    }

    /// Re-read global controls and the effective profile. Never mutate Settings.
    pub fn configure(&mut self, s: &Settings, p: &Profile) {
        let g = &s.global;
        self.release_pending = true;
        self.reset_holds();
        self.overlay = chord(
            g.overlay_buttons.as_deref().unwrap_or(&[7, 9]),
            g.overlay_hold_time,
        );
        self.set_chords(
            &g.guide_key_buttons,
            &g.mouse_input_buttons,
            g.mouse_input_hold_time,
        );
        self.pads.mapping.layout = layout(s, &p.mapping_layout_title);
        self.pads.mapping.switch = true;
        let pointer = s.pointer.normalized();
        let r = pointer.region;
        self.touch.overlay_swipe = !g.disable_overlay_swipe;
        self.touch.pointer = PointerSettings {
            natural_scrolling: pointer.natural_scrolling,
            tap_to_click: pointer.tap_to_click,
            two_finger_right_click: pointer.two_finger_right_click,
            sensitivity: [pointer.sensitivity_x, pointer.sensitivity_y],
            scroll_sensitivity: pointer.scroll_sensitivity,
            drag_threshold: pointer.drag_threshold,
            region: [r.left, r.top, r.right, r.bottom],
            ..Default::default()
        };
        let zoom = if p.remember_zoom_pan {
            s.zoom_pan
        } else {
            ZoomPan::default()
        };
        let rotation = match s.display_rotation {
            90 => Rotation::Deg90,
            180 => Rotation::Deg180,
            270 => Rotation::Deg270,
            _ => Rotation::Deg0,
        };
        self.set_view(zoom, rotation);
        self.update_profile(p);
    }

    /// Apply overlay changes without resetting a live zoom, rotation or layout.
    pub fn update_profile(&mut self, p: &Profile) {
        use settings::PointerMode as Mode;
        let old_mode = self.mode;
        let old_pointer = self.touch.pointer.mode;
        let old_force = self.force;
        self.mode = scale_mode(p);
        self.touch.pointer.mode = match p.pointer_mode {
            Mode::Multitouch => PointerMode::MultiTouch,
            Mode::Absolute => PointerMode::Absolute,
            Mode::AbsoluteSwapped => PointerMode::AbsoluteSwapped,
            Mode::NaturalTrackpad => PointerMode::TrackpadNatural,
            Mode::GamingTrackpad => PointerMode::TrackpadGaming,
            Mode::Disabled => PointerMode::Disabled,
        };
        self.touch.mouse = MouseSettings {
            swap_buttons: p.swap_mouse_keys,
            swap_sticks: p.swap_mouse_sticks,
            invert_scroll: p.swap_mouse_scroll,
            speed_percent: p.mouse_speed_multiplier.clamp(0, 100) as u8,
            wheel_percent: p.mouse_wheel_percent.clamp(1, 100) as u8,
        };
        self.touch.keyboard_fingers = (1..=10)
            .contains(&p.keyboard_fingers)
            .then_some(p.keyboard_fingers as usize);
        self.pads.mapping.deadzones = [p.deadzone_left, p.deadzone_right].map(|v| v.clamp(0., 1.));
        if self.pads.single_joycon_dpad != p.swap_stick_to_dpad {
            self.release_pending |= self.pads.samples().iter().any(|s| s.single_joycon);
            self.pads.single_joycon_dpad = p.swap_stick_to_dpad;
        }
        self.pads
            .set_controller(p.playstation_controller, p.forward_motion);
        self.pads.input.controllers.motion.allow_console = p.console_motion_fallback;
        self.force = p.rumble_force.clamp(0., 1.);
        self.release_pending |= old_mode != self.mode
            || old_pointer != self.touch.pointer.mode
            || old_force != self.force;
    }

    pub fn set_chords(&mut self, guide: &[i32], mouse: &[i32], hold_seconds: i32) {
        let guide = binding(guide);
        let mouse = chord(mouse, hold_seconds);
        self.pads.local_chords = [self.overlay.buttons, mouse.buttons, QUIT_CHORD.into()];
        if guide == self.pads.mapping.guide
            && mouse.buttons == self.mouse.buttons
            && mouse.hold_seconds == self.mouse.hold_seconds
        {
            return;
        }
        self.pads.mapping.guide = guide;
        self.mouse = mouse;
        self.reset_holds();
        self.release_pending = true;
    }

    fn reset_holds(&mut self) {
        for player in &mut self.players {
            player.menu = MenuChords::default();
        }
    }

    pub fn set_view(&mut self, zoom: ZoomPan, rotation: Rotation) {
        let next = view(zoom, rotation);
        self.release_pending |= self.transform != next;
        self.transform = next;
    }

    pub fn set_virtual_pad(
        &mut self,
        mut profile: Option<TouchProfile>,
    ) -> Result<(), &'static str> {
        if let Some(p) = profile.as_mut() {
            p.validate()?;
        }
        self.virtual_pad = profile;
        self.release_pending = true;
        Ok(())
    }

    pub fn set_keyboard_open(&mut self, open: bool) {
        self.touch.keyboard_open = open;
    }

    /// Keep holds per device so two players cannot accidentally form a chord.
    pub fn sample(&mut self, now_ms: u64) -> Capture {
        let samples = self.pads.sample();
        let mut result = Capture {
            controllers: samples.len().max(usize::from(self.virtual_pad.is_some())),
            ..Default::default()
        };
        self.blocked = false;
        for (slot, player) in self.players.iter_mut().enumerate() {
            let Some(sample) = samples.get(slot) else {
                *player = Player::default();
                continue;
            };
            if player.device != Some(sample.device) {
                *player = Player {
                    device: Some(sample.device),
                    ..Default::default()
                };
            }
            let b = sample.pad.buttons;
            result.quit |= b.matches(QUIT_CHORD.into());
            let opened = player
                .menu
                .update(b, self.overlay, self.mouse, false, now_ms);
            if !result.overlay && (opened.overlay || (opened.mouse && !result.mouse)) {
                result.opener = Some(sample.device);
            }
            result.overlay |= opened.overlay;
            result.mouse |= opened.mouse;
            // Capture from the first full match through the final member's
            // release, including zero-second chords that fire on sample two.
            if b.matches(self.overlay.buttons) {
                player.captured = self.overlay.buttons;
            } else if b.matches(self.mouse.buttons) {
                player.captured = self.mouse.buttons;
            }
            if !BUTTONS
                .iter()
                .any(|&key| player.captured.has(key) && b.has(key))
            {
                player.captured = Buttons::default();
            }
            self.blocked |= player.captured != Buttons::default();
        }
        result.buttons = BUTTONS
            .into_iter()
            .filter(|&key| samples.iter().any(|s| s.pad.buttons.has(key)))
            .collect();
        result.pressed = BUTTONS
            .into_iter()
            .filter(|&key| result.buttons.has(key) && !self.previous.has(key))
            .collect();
        self.previous = result.buttons;
        result.cancel = result.buttons.has(Button::B);
        let raw = &self.pads.peripherals;
        // Account for an up followed by another down between UI frames.
        // The HID usage for Escape is 41. Unplug is also a release.
        let history = &raw.keys[..(raw.key_count as usize).min(raw.keys.len())];
        if history.is_empty() || history.iter().any(|k| k.bits[0] & (1 << 41) == 0) {
            self.escape.escape(false, now_ms);
            self.escape_captured = false;
        }
        let esc = history.last().is_some_and(|k| k.bits[0] & (1 << 41) != 0);
        if self.escape.escape(esc, now_ms) {
            self.escape_captured = true;
            result.overlay = true;
            result.opener = None;
        }
        result.overlay &= !result.quit;
        result.mouse &= !result.quit && !result.overlay;
        self.blocked |= result.quit || result.overlay || result.mouse || self.escape_captured;
        result
    }

    pub fn pulse_guide(&mut self, now_ms: u64) {
        if !self.blocked {
            self.pads.pulse_guide(now_ms);
        }
    }

    /// Use decoded frame size when available. An empty size maps input-only
    /// sessions to the whole screen. Supply actual viewport pixels for screen.
    pub fn submit(
        &mut self,
        now_ms: u64,
        features: u32,
        frame: Size,
        screen: Size,
        mut send: impl FnMut(Input) -> bool,
        mut local: impl FnMut(LocalEvent),
    ) -> bool {
        if self.blocked || self.silent.load(Ordering::Relaxed) || !screen.valid() {
            return (self.paused && !self.release_pending) || self.pause(send);
        }
        if self.viewport.is_some_and(|old| old != (frame, screen))
            && self.pads.input.touch.count() > 0
        {
            self.release_pending = true;
        }
        if !self.flush_release(&mut send) {
            return false;
        }
        self.viewport = Some((frame, screen));
        self.paused = false;
        let plan = if frame.valid() {
            PresentationPlan::new(frame, screen, self.mode, self.transform, false)
        } else {
            // Input-only has no image to letterbox, crop or zoom. Use the
            // full viewport and rotate normalized positions and deltas once.
            let transform = DisplayTransform {
                rotation: self.transform.rotation,
                ..Default::default()
            };
            PresentationPlan::new(screen, screen, ScaleMode::Stretch, transform, false)
        };
        self.touch.size = [screen.width, screen.height].map(|v| v.min(i16::MAX as i32) as i16);
        self.touch.native_touch = features & PEN_TOUCH_EVENTS != 0;
        let options = FrameOptions {
            touch: self.touch,
            profile: self.virtual_pad.as_ref(),
            portrait: screen.height > screen.width,
            pinch: self.pinch,
            map: &|point| plan.local_to_stream(point),
            rotate: &|delta| plan.rotation.local_vector_to_stream(delta),
        };
        let transform = &mut self.transform;
        self.pads.submit_frame(now_ms, &options, send, |event| {
            if let LocalEvent::Pinch {
                scale,
                previous,
                center,
            } = event
            {
                zoom_at(transform, plan, scale, previous, center);
            }
            local(event);
        })
    }

    pub fn feedback(&mut self, event: Event, now_ms: u64) -> bool {
        self.pads.feedback(event, self.force, now_ms)
    }
    /// A page transition can release overlay-owned keys even while gameplay
    /// is already paused. Retry a rejected release before accepting new input.
    pub(crate) fn request_release(&mut self) {
        self.release_pending = true;
    }
    /// A complete chord may already have paused gameplay on its first
    /// sample. Do not release a second time when the hold threshold fires.
    pub(crate) fn pause_gameplay(&mut self) {
        self.release_pending |= !self.paused;
    }
    pub(crate) fn flush_release(&mut self, send: impl FnMut(Input) -> bool) -> bool {
        !self.release_pending || self.pause(send)
    }
    pub fn pause(&mut self, send: impl FnMut(Input) -> bool) -> bool {
        self.paused = true;
        self.release_pending = !self.pads.pause(send);
        !self.release_pending
    }
    pub fn disconnect(&mut self, send: impl FnMut(Input) -> bool) -> bool {
        self.pads.disconnect(send)
    }

    pub fn diagnostics(&self, slot: usize) -> Option<Diagnostics> {
        self.pads.input.controllers.diagnostics(slot)
    }
    pub(crate) fn sample_diagnostics(&mut self, slot: usize) -> Option<Diagnostics> {
        let samples = self.pads.samples();
        let mut states = [Pad::default(); MAX_CONTROLLERS];
        for (dest, sample) in states.iter_mut().zip(samples) {
            *dest = sample.gameplay(self.pads.single_joycon_dpad);
        }
        let count = samples.len();
        let handheld = samples.first().is_some_and(|s| s.handheld);
        self.pads.input.controllers.handheld = handheld;
        self.pads
            .input
            .controllers
            .sample(&states[..count], &self.pads.mapping);
        self.diagnostics(slot)
    }
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn mouse_captured(&self) -> bool {
        self.pads.mouse_captured()
    }
    pub(crate) fn peripherals(&self) -> &Peripherals {
        &self.pads.peripherals
    }
    pub(crate) fn devices(&self) -> impl Iterator<Item = u32> + '_ {
        self.pads.samples().iter().map(|s| s.device)
    }
    pub(crate) fn menu_pad(&self, owner: Option<u32>) -> Pad {
        self.pads
            .samples()
            .iter()
            .find(|s| Some(s.device) == owner)
            .map_or_else(|| self.primary(), |s| s.pad)
    }

    pub fn primary(&self) -> Pad {
        self.pads
            .samples()
            .first()
            .map(|s| s.pad)
            .unwrap_or_default()
    }
    pub fn keyboard(&mut self) -> &mut Keyboard {
        &mut self.pads.input.keyboard
    }
    pub fn mouse(&mut self) -> &mut Mouse {
        &mut self.pads.input.mouse
    }

    /// Poll even on overlay pages that do not forward gameplay frames.
    pub fn poll_keys(&mut self, now_ms: u64, mut send: impl FnMut(Input) -> bool) -> bool {
        self.keyboard()
            .poll(now_ms, |e| stream_input(e).is_some_and(&mut send))
    }
    /// Pass an empty slice when the on-screen keyboard closes.
    pub fn screen_keys(&mut self, down: &[u16], mut send: impl FnMut(Input) -> bool) -> bool {
        self.keyboard()
            .screen(down, |e| stream_input(e).is_some_and(&mut send))
    }
}

fn zoom_at(
    transform: &mut DisplayTransform,
    plan: PresentationPlan,
    scale: f32,
    previous: [f32; 2],
    center: [f32; 2],
) {
    // Pan is measured in half-widths of the unzoomed crop. Preserve the
    // content under the fingers even in a letterboxed Fit viewport.
    let d = plan.destination;
    let viewport = |[x, y]: [f32; 2]| {
        [
            (x * plan.screen.width as f32 - d.x) / d.width,
            (y * plan.screen.height as f32 - d.y) / d.height,
        ]
    };
    let old = viewport(previous);
    if old.iter().any(|v| !(0.0..=1.).contains(v)) {
        return;
    }
    let new = viewport(center);
    let zoom = (transform.zoom * scale).clamp(1., 4.);
    for i in 0..2 {
        transform.pan[i] += (2. * old[i] - 1.) / transform.zoom - (2. * new[i] - 1.) / zoom;
    }
    transform.zoom = zoom;
    *transform = transform.normalized();
}
