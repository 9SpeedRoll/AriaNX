use crate::{Button, Event, Pad};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseButton {
    Left = 1,
    Middle = 2,
    Right = 3,
    /// Back.
    X1 = 4,
    /// Forward.
    X2 = 5,
}

const BUTTONS: [MouseButton; 3] = [MouseButton::Left, MouseButton::Middle, MouseButton::Right];

#[derive(Clone, Copy, Debug)]
pub struct MouseSettings {
    pub swap_buttons: bool,
    pub swap_sticks: bool,
    pub invert_scroll: bool,
    pub speed_percent: u8,
    pub wheel_percent: u8,
}

impl Default for MouseSettings {
    fn default() -> Self {
        Self {
            swap_buttons: false,
            swap_sticks: false,
            invert_scroll: false,
            speed_percent: Self::DEFAULT_SPEED_PERCENT,
            wheel_percent: 100,
        }
    }
}

impl MouseSettings {
    // The legacy slider's nearest setting to 1x is actually 0.993x.
    pub const DEFAULT_SPEED_PERCENT: u8 = 47;

    pub fn speed(self) -> f32 {
        0.1 + self.speed_percent.min(100) as f32 / 100.0 * 1.9
    }
}

#[derive(Default, Clone, Copy)]
enum WheelAxis {
    #[default]
    Idle,
    Pending(f32),
    Horizontal,
    Vertical,
}

#[derive(Default)]
pub struct Mouse {
    held: [bool; 3],
    side: [bool; 2],
    raw_left: bool,
    mouse_and_pad: [bool; 3],
    touch: Option<MouseButton>,
    tap_until: Option<u64>,
    last_tick: Option<u64>,
    fraction: [f32; 2],
    pending_counts: [i32; 2],
    wheel: [f32; 2],
    last_wheel: Option<u64>,
    axis: WheelAxis,
}

impl Mouse {
    /// Buttons are host-side, in left, middle, right order.
    pub fn buttons(&mut self, down: [bool; 3], send: impl FnMut(Event) -> bool) -> bool {
        self.raw_left = down[0];
        self.apply_buttons(down, send)
    }

    fn apply_buttons(&mut self, mut down: [bool; 3], mut send: impl FnMut(Event) -> bool) -> bool {
        // A physical left press needs its own edge, even during a short tap.
        let mut ok = !down[0] || self.release_tap(&mut send);
        self.mouse_and_pad = down;
        down[0] |= self.tap_until.is_some();
        if let Some(button) = self.touch {
            down[button as usize - 1] = true;
        }
        for (i, button) in BUTTONS.into_iter().enumerate() {
            if self.held[i] == down[i] {
                continue;
            }
            if send(Event::MouseButton {
                button,
                pressed: down[i],
            }) {
                self.held[i] = down[i];
            } else {
                ok = false;
            }
        }
        ok
    }

    /// Physical back and forward buttons. Nothing remaps or emulates them.
    pub fn side_buttons(&mut self, down: [bool; 2], mut send: impl FnMut(Event) -> bool) -> bool {
        let mut ok = true;
        for (i, button) in [MouseButton::X1, MouseButton::X2].into_iter().enumerate() {
            if self.side[i] == down[i] {
                continue;
            }
            if send(Event::MouseButton {
                button,
                pressed: down[i],
            }) {
                self.side[i] = down[i];
            } else {
                ok = false;
            }
        }
        ok
    }

    pub(crate) fn touch_button(
        &mut self,
        button: Option<MouseButton>,
        send: impl FnMut(Event) -> bool,
    ) -> bool {
        self.touch = button;
        self.apply_buttons(self.mouse_and_pad, send)
    }

    pub(crate) fn raw_left_pressed(&self) -> bool {
        self.raw_left
    }

    /// Give a polling host time to observe a Natural touchpad click. Only
    /// start the timer after the transport actually accepts the press.
    pub(crate) fn tap(&mut self, now: u64, mut send: impl FnMut(Event) -> bool) -> bool {
        if self.held[0] {
            return true;
        }
        if !send(Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        }) {
            return false;
        }
        self.held[0] = true;
        self.tap_until = Some(now.saturating_add(24));
        true
    }

    pub(crate) fn poll_tap(&mut self, now: u64, send: impl FnMut(Event) -> bool) -> bool {
        self.tap_until.is_none_or(|end| now < end) || self.release_tap(send)
    }

    /// Finish only the synthetic tap, never a held drag or physical button.
    pub fn release_tap(&mut self, mut send: impl FnMut(Event) -> bool) -> bool {
        if self.tap_until.is_none() {
            return true;
        }
        if !send(Event::MouseButton {
            button: MouseButton::Left,
            pressed: false,
        }) {
            self.tap_until = Some(0);
            return false;
        }
        self.tap_until = None;
        self.held[0] = false;
        true
    }

    /// Direct tap clicks are independent of trigger swapping.
    pub fn click(&mut self, button: MouseButton, mut send: impl FnMut(Event) -> bool) -> bool {
        let i = button as usize - 1;
        if self.held[i]
            || !send(Event::MouseButton {
                button,
                pressed: true,
            })
        {
            return false;
        }
        self.held[i] = !send(Event::MouseButton {
            button,
            pressed: false,
        });
        !self.held[i]
    }

    /// Raw unified pad, while the mouse overlay has focus and its keyboard is closed.
    /// Follows the ROG Ally desktop mode: the right stick points, R clicks and
    /// ZR right-clicks. The left stick scrolls, L slows and ZL speeds up.
    pub fn overlay(
        &mut self,
        pad: Pad,
        settings: MouseSettings,
        now_ms: u64,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        let speed = match (pad.buttons.has(Button::Lb), pad.buttons.has(Button::Lt)) {
            (true, false) => 5.0,
            (false, true) => 25.0,
            _ => 15.0,
        };
        let (movement, scroll) = if settings.swap_sticks {
            (pad.left, pad.right[1])
        } else {
            (pad.right, pad.left[1])
        };
        let [x, y] = movement
            .map(|axis| axis * speed)
            .map(|v| if v.abs() < 2.0 { 0.0 } else { v });
        let scale = settings.speed();
        let moved = (x == 0.0 && y == 0.0)
            || send(Event::MouseMove((x * scale) as i16, (y * scale) as i16));
        let scroll = if scroll.abs() < 0.2 { 0.0 } else { scroll };
        // `sample` reads ZR as left and ZL as right, as the touchpad assist does.
        let mut clicks = Pad::default();
        if pad.buttons.has(Button::Rb) {
            clicks.buttons.insert(Button::Rt);
        }
        if pad.buttons.has(Button::Rt) {
            clicks.buttons.insert(Button::Lt);
        }
        self.sample([false; 3], clicks, scroll, settings, now_ms, send) && moved
    }

    /// Supply a mapped pad only for one active trackpad touch with keyboard closed.
    /// A physical mouse remains usable in every pointer mode.
    pub fn stream(
        &mut self,
        physical: [bool; 3],
        assist: Option<(Pad, [f32; 2])>,
        settings: MouseSettings,
        now_ms: u64,
        send: impl FnMut(Event) -> bool,
    ) -> bool {
        let (pad, dead) = assist.unwrap_or_default();
        let axis = |value: f32, limit: f32| {
            if value.abs() < limit.max(0.2) {
                0.0
            } else {
                value
            }
        };
        let mut scroll = axis(pad.left[1], dead[0]);
        if !settings.swap_sticks {
            scroll += axis(pad.right[1], dead[1]);
        }
        self.sample(physical, pad, scroll, settings, now_ms, send)
    }

    fn sample(
        &mut self,
        mut down: [bool; 3],
        pad: Pad,
        mut scroll: f32,
        settings: MouseSettings,
        now_ms: u64,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        // Only a raw mouse drag feeds duplicate movement into the pan gesture.
        self.raw_left = down[0];
        down[0] |= pad.buttons.has(Button::Rt);
        down[2] |= pad.buttons.has(Button::Lt);
        if settings.swap_buttons {
            down.swap(0, 2);
        }
        let mut ok = self.apply_buttons(down, &mut send);
        if settings.invert_scroll {
            scroll = -scroll;
        }
        let last = self.last_tick.get_or_insert(now_ms);
        if scroll != 0.0 && now_ms.saturating_sub(*last) as f32 > 550.0 - scroll.abs() * 500.0 {
            *last = now_ms;
            ok &= send(Event::Scroll(if scroll > 0.0 { 1 } else { -1 }));
        }
        ok
    }

    /// Supply scaled, stream-oriented deltas. Preserve subpixel movement.
    pub fn movement(&mut self, dx: f32, dy: f32, send: impl FnMut(Event) -> bool) -> bool {
        let x = self.fraction[0] + dx;
        let y = self.fraction[1] + dy;
        self.fraction = [x.fract(), y.fract()];
        self.move_counts(x as i32, y as i32, send)
    }

    /// Raw USB counts bypass fractional scaling but share retries and tap ordering.
    pub fn move_counts(&mut self, dx: i32, dy: i32, mut send: impl FnMut(Event) -> bool) -> bool {
        self.pending_counts[0] = self.pending_counts[0].saturating_add(dx);
        self.pending_counts[1] = self.pending_counts[1].saturating_add(dy);
        if self.pending_counts == [0, 0] {
            return true;
        }
        let [x, y] = self
            .pending_counts
            .map(|v| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16);
        if !self.release_tap(&mut send) || !send(Event::MouseMove(x, y)) {
            return false;
        }
        self.pending_counts[0] -= i32::from(x);
        self.pending_counts[1] -= i32::from(y);
        true
    }

    /// Ignore isolated horizontal jitter and lock vertical gestures until idle.
    pub fn wheel(
        &mut self,
        x: f32,
        y: f32,
        now_ms: u64,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        if self
            .last_wheel
            .is_some_and(|t| now_ms.saturating_sub(t) > 600)
        {
            self.axis = WheelAxis::Idle;
        }
        self.last_wheel = Some(now_ms);
        if y != 0.0 && y.abs() >= x.abs() {
            self.axis = WheelAxis::Vertical;
            self.wheel[1] += y * 120.0;
        } else if x != 0.0 {
            match self.axis {
                WheelAxis::Idle => self.axis = WheelAxis::Pending(x),
                WheelAxis::Pending(first) => {
                    self.axis = WheelAxis::Horizontal;
                    self.wheel[0] += (first + x) * 120.0;
                }
                WheelAxis::Horizontal => self.wheel[0] += x * 120.0,
                WheelAxis::Vertical => {}
            }
        }
        let mut ok = true;
        for (i, remainder) in self.wheel.iter_mut().enumerate() {
            let delta = *remainder as i16;
            if delta != 0 {
                if send(Event::HighResScroll {
                    horizontal: i == 0,
                    delta,
                }) {
                    *remainder -= delta as f32;
                } else {
                    ok = false;
                }
            }
        }
        ok
    }

    pub fn release_all(&mut self, mut send: impl FnMut(Event) -> bool) -> bool {
        self.touch = None;
        self.tap_until = None;
        let mut ok = self.buttons([false; 3], &mut send);
        ok &= self.side_buttons([false; 2], send);
        *self = Self {
            held: self.held,
            side: self.side,
            ..Self::default()
        };
        ok
    }
}
