//! Feed only contacts owned by the stream view. For mode changes call
//! Input::release_all first, just as for focus loss.
use crate::{Event, Input, Mouse, MouseButton, MouseSettings, PointerMode};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    ShowKeyboard,
    HideKeyboard,
    OpenOverlay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Down,
    Move,
    Up,
    Cancel,
}

impl PointerMode {
    pub fn from_legacy(touchscreen: bool) -> Self {
        if touchscreen {
            Self::MultiTouch
        } else {
            Self::TrackpadNatural
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::MultiTouch => "multitouch",
            Self::Absolute => "absolute",
            Self::AbsoluteSwapped => "absolute-swapped",
            Self::TrackpadNatural => "natural-trackpad",
            Self::TrackpadGaming => "gaming-trackpad",
            Self::Disabled => "disabled",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        use PointerMode::*;
        [
            MultiTouch,
            Absolute,
            AbsoluteSwapped,
            TrackpadNatural,
            TrackpadGaming,
            Disabled,
        ]
        .into_iter()
        .find(|mode| mode.name() == name)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Contact {
    pub id: u32,
    pub phase: TouchPhase,
    /// Screen pixels, before any display transform.
    pub position: [f32; 2],
    /// Normalized coordinates after cropping and rotation, None for bars.
    pub mapped: Option<[f32; 2]>,
}

#[derive(Debug, Clone, Copy)]
pub struct PointerSettings {
    pub mode: PointerMode,
    pub natural_scrolling: bool,
    pub tap_to_click: bool,
    pub two_finger_right_click: bool,
    pub sensitivity: [f32; 2],
    pub scroll_sensitivity: f32,
    pub drag_threshold: f32,
    /// Normalized left, top, right and bottom edges.
    pub region: [f32; 4],
}

impl Default for PointerSettings {
    fn default() -> Self {
        Self {
            mode: PointerMode::default(),
            natural_scrolling: true,
            tap_to_click: true,
            two_finger_right_click: true,
            sensitivity: [1.0; 2],
            scroll_sensitivity: 1.0,
            drag_threshold: 8.0,
            region: [0.0, 0.0, 1.0, 1.0],
        }
    }
}

impl PointerSettings {
    pub fn normalized(mut self) -> Self {
        let bounded = |value: f32, min: f32, max: f32| {
            if value.is_nan() {
                min
            } else {
                value.clamp(min, max)
            }
        };
        self.sensitivity = self.sensitivity.map(|v| bounded(v, 0.1, 5.0));
        self.scroll_sensitivity = bounded(self.scroll_sensitivity, 0.1, 5.0);
        self.drag_threshold = bounded(self.drag_threshold, 0.0, 64.0);
        for i in 0..2 {
            let start = bounded(self.region[i], 0.0, 0.95);
            self.region[i] = start;
            self.region[i + 2] = bounded(self.region[i + 2], start + 0.05, 1.0);
        }
        self
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TouchContext {
    pub pointer: PointerSettings,
    pub mouse: MouseSettings,
    pub size: [i16; 2],
    pub keyboard_fingers: Option<usize>,
    pub keyboard_open: bool,
    pub overlay_swipe: bool,
    pub controller_connected: bool,
    /// Set false for hosts without touch support. Only the first finger
    /// then emulates a left mouse button in MultiTouch mode.
    pub native_touch: bool,
}

impl Default for TouchContext {
    fn default() -> Self {
        Self {
            pointer: PointerSettings::default(),
            mouse: MouseSettings::default(),
            size: [1280, 720],
            keyboard_fingers: Some(3),
            keyboard_open: false,
            overlay_swipe: true,
            controller_connected: false,
            native_touch: true,
        }
    }
}

/// Initial tolerance per axis in 1280x720 touch-panel pixels. Once crossed,
/// every move is forwarded, including a return to the original position.
pub const TOUCH_SLOP_PX: u32 = 12;

struct Finger {
    tap_origin: Option<[f32; 2]>,
    start: [f32; 2],
    current: [f32; 2],
}

#[derive(Default)]
pub struct Touch {
    fingers: BTreeMap<u32, Finger>,
    sent: BTreeSet<u32>,
    owner: Option<u32>,
    started_ms: u64,
    last_gaming_click: Option<u64>,
    drag_armed: bool,
    panning: bool,
    overlay: bool,
    tap: bool,
    peak: usize,
    scroll_start: f32,
    scroll_ticks: i32,
    scroll_remainder: f32,
}

impl Touch {
    pub fn count(&self) -> usize {
        self.fingers.len()
    }

    pub(crate) fn cancel_all(&mut self, send: &mut impl FnMut(Event) -> bool) -> bool {
        let mut sent = std::mem::take(&mut self.sent);
        sent.retain(|&id| {
            !send(Event::Touch {
                id,
                phase: TouchPhase::Cancel,
                position: [0.0; 2],
            })
        });
        *self = Self {
            sent,
            ..Self::default()
        };
        self.sent.is_empty()
    }

    // Match TwoFingerScrollGestureRecognizer's ordered lerp from the origin.
    fn scroll_y(&self) -> f32 {
        self.fingers
            .values()
            .fold(0.0, |y, f| (y + f.current[1]) * 0.5)
    }

    fn direct(
        &mut self,
        mouse: &mut Mouse,
        c: Contact,
        ctx: TouchContext,
        send: &mut impl FnMut(Event) -> bool,
    ) -> bool {
        let id = c.id;
        let mut mapped = c
            .mapped
            .filter(|p| p.iter().all(|v| (0.0..=1.0).contains(v)));
        let multi = ctx.pointer.mode == PointerMode::MultiTouch;
        // Keep down immediate and anchor a brushed tap's up to the same
        // mapped point. Never filter cancellation or a move into a black bar.
        if multi && mapped.is_some() && matches!(c.phase, TouchPhase::Move | TouchPhase::Up) {
            if let Some(f) = self.fingers.get_mut(&id) {
                if let Some(origin) = f.tap_origin {
                    // Convert screen displacement back to panel coordinates,
                    // independent of output resolution, zoom and rotation.
                    let delta = |axis: usize, extent: f32| {
                        ((c.position[axis] - f.start[axis]).abs() * extent
                            / f32::from(ctx.size[axis].max(1)))
                        .round() as u32
                    };
                    if delta(0, 1280.) > TOUCH_SLOP_PX || delta(1, 720.) > TOUCH_SLOP_PX {
                        f.tap_origin = None;
                    } else if c.phase == TouchPhase::Move {
                        return true;
                    } else {
                        mapped = Some(origin);
                    }
                }
            }
        }
        if multi && ctx.native_touch {
            let active = self.sent.contains(&id);
            if !active && c.phase != TouchPhase::Down {
                return true;
            }
            let phase = if mapped.is_some() {
                c.phase
            } else {
                TouchPhase::Cancel
            };
            if phase == TouchPhase::Cancel && !active {
                return true;
            }
            let position = if phase == TouchPhase::Cancel {
                [0.0; 2]
            } else {
                mapped.unwrap_or_default()
            };
            if !send(Event::Touch {
                id,
                phase,
                position,
            }) {
                return false;
            }
            if phase == TouchPhase::Down {
                self.sent.insert(id);
            }
            if matches!(phase, TouchPhase::Up | TouchPhase::Cancel) {
                self.sent.remove(&id);
            }
            return true;
        }
        let mut ok = true;
        let [w, h] = ctx.size;
        let [l, t, r, b] = ctx.pointer.region;
        let inside = multi
            || ((l..=r).contains(&(c.position[0] / w as f32))
                && (t..=b).contains(&(c.position[1] / h as f32)));
        if let Some([x, y]) = mapped.filter(|_| {
            inside
                && c.phase != TouchPhase::Cancel
                && (self.owner == Some(id) || (self.owner.is_none() && self.count() == 1))
        }) {
            ok = send(Event::MousePosition {
                position: [(x * w as f32) as i16, (y * h as f32) as i16],
                size: ctx.size,
            });
            if ok && c.phase == TouchPhase::Down && (multi || ctx.pointer.tap_to_click) {
                let button = if ctx.pointer.mode == PointerMode::AbsoluteSwapped {
                    MouseButton::Right
                } else {
                    MouseButton::Left
                };
                self.owner = Some(id);
                ok &= mouse.touch_button(Some(button), &mut *send);
            }
        }
        if self.owner == Some(id) && matches!(c.phase, TouchPhase::Up | TouchPhase::Cancel) {
            self.owner = None;
            ok &= mouse.touch_button(None, send);
        }
        ok
    }
}

impl Input {
    /// Poll after applying the current contact set, even when the HID sample
    /// is unchanged. Historical samples must not start a hold before a release
    /// or second finger already present in the current frame.
    pub fn poll_touch_hold(
        &mut self,
        ctx: TouchContext,
        now_ms: u64,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        const HOLD_MS: u64 = 350;
        if !self.mouse.poll_tap(now_ms, &mut send) {
            return false;
        }
        let t = &mut self.touch;
        if ctx.pointer.mode != PointerMode::TrackpadNatural
            || ctx.keyboard_open
            || !ctx.pointer.tap_to_click
            || !t.tap
            || t.peak != 1
            || now_ms.saturating_sub(t.started_ms) < HOLD_MS
        {
            return true;
        }
        let Some(&id) = t.fingers.keys().next() else {
            return true;
        };
        t.tap = false;
        t.panning = true;
        t.owner = Some(id);
        self.mouse.touch_button(Some(MouseButton::Left), send)
    }

    /// Feed each contact once, with monotonic time. Use the identity transform
    /// for unrotated video, or pass the display's local_vector_to_stream.
    pub fn contact(
        &mut self,
        c: Contact,
        mut ctx: TouchContext,
        now: u64,
        rotate: impl FnOnce([f32; 2]) -> [f32; 2],
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        use TouchPhase::*;
        let t = &mut self.touch;
        ctx.pointer = ctx.pointer.normalized();
        let p = ctx.pointer;
        let trackpad = matches!(
            p.mode,
            PointerMode::TrackpadGaming | PointerMode::TrackpadNatural
        );
        let direct = matches!(
            p.mode,
            PointerMode::MultiTouch | PointerMode::Absolute | PointerMode::AbsoluteSwapped
        );
        let id = c.id;
        let mut ok = true;
        if c.phase == Down {
            // A new touch must not turn the previous tap into a drag.
            if !self.mouse.release_tap(&mut send) {
                return false;
            }
            if t.fingers.contains_key(&id) {
                return true;
            }
            // An earlier Up may have failed. Cancel it before recycling the ID.
            if t.sent.contains(&id) {
                if !send(Event::Touch {
                    id,
                    phase: Cancel,
                    position: [0.0; 2],
                }) {
                    return false;
                }
                t.sent.remove(&id);
            }
            if t.count() == 0 {
                t.tap = true;
                t.peak = 0;
                t.overlay = false;
                t.panning = false;
                t.started_ms = now;
                // In Natural mode a second press after a tap is interpreted
                // as a double-click by window managers. Only a hold grabs.
                t.drag_armed = p.mode == PointerMode::TrackpadGaming
                    && t.last_gaming_click
                        .take()
                        .is_some_and(|last| now.checked_sub(last).is_some_and(|d| d < 200));
            }
            t.fingers.insert(
                id,
                Finger {
                    tap_origin: c.mapped,
                    start: c.position,
                    current: c.position,
                },
            );
            t.peak = t.peak.max(t.count());
            if t.count() == 2 {
                if p.mode == PointerMode::TrackpadNatural && t.owner.take().is_some() {
                    ok &= self.mouse.touch_button(None, &mut send);
                }
                t.scroll_start = t.scroll_y();
                t.scroll_ticks = 0;
                t.scroll_remainder = 0.0;
                t.drag_armed = false;
            }
            if ctx
                .keyboard_fingers
                .is_some_and(|n| n > 0 && t.count() >= n)
            {
                ok &= send(Event::Gesture(Gesture::ShowKeyboard));
            }
        } else if !t.fingers.contains_key(&id) && !t.sent.contains(&id) {
            return true;
        }

        if direct && (!ctx.keyboard_open || t.sent.contains(&id) || t.owner == Some(id)) {
            let delivered = t.direct(&mut self.mouse, c, ctx, &mut send);
            ok &= delivered;
            if !delivered && c.phase == Down {
                t.fingers.remove(&id);
                if t.owner == Some(id) {
                    t.owner = None;
                    self.mouse.touch_button(None, &mut send);
                }
                return false;
            }
        }

        match c.phase {
            Down => {}
            Move => {
                let Some(f) = t.fingers.get_mut(&id) else {
                    return ok;
                };
                let [x, y] = c.position;
                let distance = (x - f.start[0]).abs().max((y - f.start[1]).abs());
                if distance > 15.0 {
                    t.tap = false;
                }
                let start_x = f.start[0];
                // Include the motion that accumulated inside the deadzone on
                // the first slide. A final 1 px step alone can round to zero.
                let from = if p.mode == PointerMode::TrackpadNatural && !t.panning {
                    f.start
                } else {
                    f.current
                };
                let delta = [x - from[0], y - from[1]];
                f.current = c.position;
                if t.count() == 1 && t.peak == 1 {
                    // Preserve the default six-pixel touch slop and explicit
                    // thresholds, but forward the crossing sample immediately.
                    let threshold = if p.mode == PointerMode::TrackpadNatural
                        && p.drag_threshold == PointerSettings::default().drag_threshold
                    {
                        6.0
                    } else {
                        p.drag_threshold
                    };
                    if !t.panning && distance > threshold {
                        t.panning = true;
                        // Borealis interrupts pending click recognizers at
                        // pan start, even within the 15 px tap tolerance.
                        t.tap = false;
                        if ctx.keyboard_open {
                            ok &= send(Event::Gesture(Gesture::HideKeyboard));
                        }
                        if trackpad && t.drag_armed && !ctx.keyboard_open {
                            t.owner = Some(id);
                            ok &= self.mouse.touch_button(Some(MouseButton::Left), &mut send);
                        }
                    }
                    if ctx.overlay_swipe
                        && !ctx.controller_connected
                        && !t.overlay
                        && start_x < 100.0
                        && x > 200.0
                    {
                        t.overlay = true;
                        ok &= send(Event::Gesture(Gesture::OpenOverlay));
                    }
                    if trackpad && t.panning && !ctx.keyboard_open && !self.mouse.raw_left_pressed()
                    {
                        let speed = ctx.mouse.speed();
                        let [dx, dy] = rotate([
                            delta[0] * speed * p.sensitivity[0],
                            delta[1] * speed * p.sensitivity[1],
                        ]);
                        ok &= self.mouse.movement(dx, dy, &mut send);
                    }
                } else if trackpad && !ctx.keyboard_open && t.count() == 2 {
                    let ticks = ((t.scroll_y() - t.scroll_start) / 25.0) as i32;
                    if ticks != t.scroll_ticks {
                        let sign = if ctx.mouse.invert_scroll ^ p.natural_scrolling {
                            -1.0
                        } else {
                            1.0
                        };
                        t.scroll_remainder += ticks.saturating_sub(t.scroll_ticks) as f32
                            * sign
                            * p.scroll_sensitivity;
                        t.scroll_ticks = ticks;
                    }
                    let detents = t.scroll_remainder as i8;
                    if detents != 0 {
                        if send(Event::Scroll(detents)) {
                            t.scroll_remainder -= f32::from(detents);
                        } else {
                            ok = false;
                        }
                    }
                }
            }
            Up | Cancel => {
                if trackpad && t.owner == Some(id) {
                    t.owner = None;
                    ok &= self.mouse.touch_button(None, &mut send);
                }
                if trackpad && !ctx.keyboard_open && t.tap && c.phase == Up {
                    match t.peak {
                        1 if p.tap_to_click && p.mode == PointerMode::TrackpadNatural => {
                            // Keep this Up retryable until the press is accepted.
                            if !self.mouse.tap(now, &mut send) {
                                return false;
                            }
                        }
                        1 if p.tap_to_click => {
                            let clicked = self.mouse.click(MouseButton::Left, &mut send);
                            if clicked {
                                t.last_gaming_click = Some(now);
                            }
                            ok &= clicked;
                        }
                        2 if p.two_finger_right_click => {
                            ok &= self.mouse.click(MouseButton::Right, &mut send)
                        }
                        _ => {}
                    }
                }
                t.tap = false;
                t.fingers.remove(&id);
            }
        }
        ok
    }
}
