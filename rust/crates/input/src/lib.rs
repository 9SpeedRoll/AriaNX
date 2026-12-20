//! Platform-independent stream input. Create fresh state per session. The
//! runtime supplies monotonic milliseconds and a sink returning true for each
//! successfully queued event. Poll timed keys even while menus are open.
//! On focus loss or disconnect, call release_all and retry failed releases.
#![forbid(unsafe_code)]

mod controller;
mod keyboard;
mod motion;
mod mouse;
mod quick;
mod reports;
mod shortcuts;
mod touch;
mod virtual_pad;

pub use controller::*;
pub use keyboard::*;
pub use motion::*;
pub use mouse::*;
pub use quick::*;
pub use reports::*;
pub use shortcuts::*;
pub use touch::*;
pub use virtual_pad::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// Local device output, never sent to the host.
    Rumble {
        slot: u8,
        motors: Motors,
    },
    Motion {
        slot: u8,
        sensor: Sensor,
        values: [f32; 3],
    },
    Battery {
        slot: u8,
        reading: Battery,
    },
    Touch {
        id: u32,
        phase: TouchPhase,
        position: [f32; 2],
    },
    MousePosition {
        position: [i16; 2],
        size: [i16; 2],
    },
    /// Local gesture actions for the streaming view.
    Gesture(Gesture),
    Key {
        code: u16,
        pressed: bool,
        modifiers: u8,
    },
    MouseButton {
        button: MouseButton,
        pressed: bool,
    },
    MouseMove(i16, i16),
    Scroll(i8),
    HighResScroll {
        horizontal: bool,
        delta: i16,
    },
    Arrival {
        slot: u8,
        mask: u16,
    },
    Gamepad {
        slot: u8,
        mask: u16,
        state: Gamepad,
    },
}

#[derive(Default)]
pub struct Input {
    pub controllers: Controllers,
    pub keyboard: Keyboard,
    pub mouse: Mouse,
    pub touch: Touch,
}

impl Input {
    /// Keep the controller topology on pause. Create a new Input for the next host.
    pub fn release_all(&mut self, connected: usize, mut send: impl FnMut(Event) -> bool) -> bool {
        let pads = self.controllers.release_all(connected, &mut send);
        let touch = self.touch.cancel_all(&mut send);
        let mouse = self.mouse.release_all(&mut send);
        let keys = self.keyboard.release_all(send);
        pads && mouse && keys && touch
    }

    /// Retry with the same host on failure. If the transport is already gone,
    /// discard this session after stopping local motors.
    pub fn disconnect(&mut self, send: impl FnMut(Event) -> bool) -> bool {
        self.controllers.motion = Motion::default();
        if !self.release_all(0, send) {
            return false;
        }
        *self = Self::default();
        true
    }
}
