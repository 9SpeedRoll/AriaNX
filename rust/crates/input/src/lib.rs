//! Platform-independent stream input. Create fresh state per session. The
//! runtime supplies monotonic milliseconds and a sink returning true for each
//! successfully queued event. Poll timed keys even while menus are open.
//! On focus loss or disconnect, call release_all and retry failed releases.
#![forbid(unsafe_code)]

mod controller;
mod keyboard;
mod mouse;
mod quick;
mod shortcuts;

pub use controller::*;
pub use keyboard::*;
pub use mouse::*;
pub use quick::*;
pub use shortcuts::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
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
}

impl Input {
    /// Keep the controller topology on pause. Create a new Input for the next host.
    pub fn release_all(&mut self, connected: usize, mut send: impl FnMut(Event) -> bool) -> bool {
        let pads = self.controllers.release_all(connected, &mut send);
        let mouse = self.mouse.release_all(&mut send);
        let keys = self.keyboard.release_all(send);
        pads && mouse && keys
    }
}
