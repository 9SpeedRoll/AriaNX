//! Single-owner adapter between artemis-input and the stream owner's input queue.
//! The Switch build links native/pad.c at final link. No C build on desktop.
use artemis_input::{self as input, Buttons, Event, Motors, Pad, Sensor, MAX_CONTROLLERS};
use artemis_stream::{self as stream, Input};

#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
mod nx;
#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
pub use nx::{Libnx, SwitchPads};

mod sample;
pub use sample::{MotionSample, Sample};
mod controls;
mod peripherals;
mod usb;
pub mod usb_mouse;

/// Another source for the mouse part of a frame.
pub trait MouseSource: Send {
    fn merge(&mut self, frame: &mut Peripherals);
    /// Whether it is reading a device now, not just waiting for one.
    fn captured(&self) -> bool;
}
pub use peripherals::{Finger, FrameOptions, LocalEvent, MouseRun, Peripherals, TouchSnapshot};
pub use usb::{usb_to_vk, Keys};

// Limelight.h LI_CTYPE_XBOX. Unknown lets automatic host selection infer
// a PlayStation pad from the Switch's motion sensors.
const CONTROLLER_XBOX: u8 = 0x01;
const CONTROLLER_PS: u8 = 0x02;
/// Rumble and battery are common to both controller types.
pub const CONTROLLER_CAPABILITIES: u16 = 0x02 | 0x40;
const MOTION_CAPABILITIES: u16 = 0x10 | 0x20;

/// Local gesture and vibration events have no host packet.
pub fn stream_input(event: Event) -> Option<Input> {
    Some(match event {
        Event::Rumble { .. } | Event::Gesture(_) => return None,
        Event::Key {
            code,
            pressed,
            modifiers,
        } => Input::Key {
            code,
            pressed,
            modifiers,
        },
        Event::MouseButton { button, pressed } => Input::MouseButton {
            button: button as u8,
            pressed,
        },
        Event::MouseMove(x, y) => Input::MouseMove(x, y),
        Event::MousePosition {
            position: [x, y],
            size: [width, height],
        } => Input::MousePosition {
            x,
            y,
            width,
            height,
        },
        Event::Scroll(clicks) => Input::Scroll(i16::from(clicks) * 120),
        Event::HighResScroll {
            horizontal: false,
            delta,
        } => Input::Scroll(delta),
        Event::HighResScroll {
            horizontal: true,
            delta,
        } => Input::HorizontalScroll(delta),
        Event::Touch {
            id,
            phase,
            position: [x, y],
        } => Input::Touch {
            pointer: id,
            phase: match phase {
                input::TouchPhase::Down => stream::TouchPhase::Down,
                input::TouchPhase::Move => stream::TouchPhase::Move,
                input::TouchPhase::Up => stream::TouchPhase::Up,
                input::TouchPhase::Cancel => stream::TouchPhase::Cancel,
            },
            contact: stream::Contact {
                x,
                y,
                ..Default::default()
            },
        },
        Event::Arrival { slot, mask } => Input::ControllerArrival {
            number: slot,
            active_mask: mask,
            kind: CONTROLLER_XBOX,
            buttons: 0,
            capabilities: CONTROLLER_CAPABILITIES,
        },
        Event::Gamepad { slot, mask, state } => Input::Controller(stream::Controller {
            number: slot,
            active_mask: mask,
            buttons: state.flags.into(),
            triggers: state.triggers,
            left: state.left,
            right: state.right,
        }),
        Event::Battery { slot, reading } => Input::ControllerBattery {
            number: slot,
            state: reading.state as u8,
            percent: (reading.percentage <= 100).then_some(reading.percentage),
        },
        Event::Motion {
            slot,
            sensor,
            values,
        } => Input::ControllerMotion {
            number: slot,
            kind: match sensor {
                Sensor::Accel => stream::Motion::Accelerometer,
                Sensor::Gyro => stream::Motion::Gyroscope,
            },
            axes: values,
        },
    })
}

/// A compact list of connected pads in player order. Device tokens must
/// distinguish physical IDs and controller styles across hot-plug changes.
pub trait Backend {
    fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize;
    /// Fresh pad changes before this sample, oldest first. None ends the list.
    fn previous_pad(&self, _device: u32, _index: u32) -> Option<Pad> {
        None
    }
    /// Optional handheld fallback. Only called after sustained missing native
    /// samples, with a subscribed host and both motion options enabled.
    fn start_console_motion(&mut self) -> bool {
        false
    }
    fn read_console_motion(&mut self) -> Option<input::ConsoleSample> {
        None
    }
    fn stop_console_motion(&mut self) {}
    /// A mouse source reports faster than the usual input poll.
    fn mouse_captured(&self) -> bool {
        false
    }
    fn peripherals(&mut self) -> Peripherals {
        Peripherals::default()
    }
    /// Fresh snapshots before the current contacts, oldest first. None
    /// ends the history. Some with no contacts is a lift.
    fn previous_touch(&self, _index: u32) -> Option<TouchSnapshot> {
        None
    }
    fn rumble(&mut self, device: u32, motors: Motors) -> bool;
    /// Stop motion and vibration on focus loss or shutdown.
    fn suspend(&mut self) -> bool;
}

/// Own one per stream. Queue callback events to the UI thread and call
/// feedback there. The output sink returns true only for accepted packets.
pub struct Pads<B: Backend> {
    backend: B,
    playstation: bool,
    pub input: input::Input,
    pub mapping: input::Mapping,
    /// Convert the sideways stick of a solo Joy-Con into gameplay directions.
    pub single_joycon_dpad: bool,
    pub peripherals: Peripherals,
    touch_history_pending: bool,
    pad_history_pending: bool,
    /// Overlay, mouse and quit combinations are reserved for the client.
    pub local_chords: [Buttons; 3],
    state: peripherals::State,
    samples: [Sample; MAX_CONTROLLERS],
    count: usize,
    devices: [Option<u32>; MAX_CONTROLLERS],
    console_open: bool,
    paused: bool,
    release_pending: bool,
}

fn pad_history(
    backend: &impl Backend,
    device: u32,
    chords: [Buttons; 3],
) -> impl Iterator<Item = Pad> + '_ {
    (0..16)
        .map_while(move |i| backend.previous_pad(device, i))
        .take_while(move |pad| !chords.iter().any(|&chord| pad.buttons.matches(chord)))
}

fn route<B: Backend>(
    backend: &mut B,
    devices: &[Option<u32>; MAX_CONTROLLERS],
    event: Event,
    send: &mut impl FnMut(Input) -> bool,
) -> bool {
    if let Event::Rumble { slot, motors } = event {
        return match devices.get(slot as usize).copied().flatten() {
            Some(id) => backend.rumble(id, motors),
            None => motors == Motors::default(),
        };
    }
    stream_input(event).is_some_and(send)
}

impl<B: Backend> Pads<B> {
    pub fn new(backend: B) -> Self {
        let mut input = input::Input::default();
        input.controllers.motion.enabled = false;
        Self {
            backend,
            playstation: false,
            input,
            peripherals: Peripherals::default(),
            touch_history_pending: false,
            pad_history_pending: false,
            local_chords: Default::default(),
            single_joycon_dpad: false,
            state: peripherals::State::default(),
            mapping: input::Mapping {
                switch: true,
                ..Default::default()
            },
            samples: [Sample::default(); MAX_CONTROLLERS],
            count: 0,
            devices: [None; MAX_CONTROLLERS],
            console_open: false,
            paused: false,
            release_pending: false,
        }
    }

    /// Read once per UI frame. Inspect buttons and peripherals before
    /// submit_frame, or use poll_frame when no local inspection is needed.
    pub fn sample(&mut self) -> &[Sample] {
        self.peripherals = self.backend.peripherals();
        self.touch_history_pending = !self.paused;
        if self.paused {
            // The menu and decoder recovery still sample HID while gameplay
            // is suspended. Finger IDs can be reused after an observed lift.
            self.state.observe_lifts(&self.peripherals);
        }
        self.count = self.backend.sample(&mut self.samples).min(MAX_CONTROLLERS);
        self.pad_history_pending = !self.paused
            && self.devices == std::array::from_fn(|i| self.samples().get(i).map(|s| s.device));
        self.samples()
    }

    /// Call when a local UI consumes or filters contacts before submit_frame.
    pub fn discard_touch_history(&mut self) {
        self.touch_history_pending = false;
    }

    pub fn samples(&self) -> &[Sample] {
        &self.samples[..self.count]
    }

    pub fn mouse_captured(&self) -> bool {
        self.backend.mouse_captured()
    }

    /// Controller-only path with externally managed mouse and keyboard events.
    pub fn poll(&mut self, now_ms: u64, assist: bool, send: impl FnMut(Input) -> bool) -> bool {
        self.sample();
        self.submit(now_ms, assist, send)
    }

    /// Forward the sampled frame. Assist suppresses player one's sticks and
    /// triggers while the runtime sends trackpad mouse input via input.mouse.
    pub fn submit(
        &mut self,
        now_ms: u64,
        assist: bool,
        mut send: impl FnMut(Input) -> bool,
    ) -> bool {
        let keys_ok = self
            .input
            .keyboard
            .poll(now_ms, |e| stream_input(e).is_some_and(&mut send));
        self.submit_controllers(now_ms, assist, send) && keys_ok
    }

    /// Set before the first arrival of a stream. Xbox has no motion sensors.
    pub fn set_controller(&mut self, playstation: bool, forward_motion: bool) {
        self.playstation = playstation;
        self.input.controllers.motion.enabled = playstation && forward_motion;
    }

    fn submit_controllers(
        &mut self,
        now_ms: u64,
        assist: bool,
        mut send: impl FnMut(Input) -> bool,
    ) -> bool {
        let playstation = self.playstation;
        let motion = self.input.controllers.motion.enabled;
        let mut send = |mut packet| {
            if let Input::ControllerArrival {
                kind, capabilities, ..
            } = &mut packet
            {
                if playstation {
                    *kind = CONTROLLER_PS;
                    if motion {
                        *capabilities |= MOTION_CAPABILITIES;
                    }
                }
            }
            send(packet)
        };
        let missing = self
            .samples()
            .first()
            .filter(|s| s.handheld && s.motion.is_none())
            .map(|s| s.device);
        if self.console_open && (missing.is_none() || self.devices[0] != missing) {
            self.stop_console();
        }
        let samples = &self.samples[..self.count];
        let controllers = &mut self.input.controllers;
        let backend = &mut self.backend;
        let devices = &mut self.devices;
        let pads: [Pad; MAX_CONTROLLERS] = std::array::from_fn(|i| {
            self.samples[i].gameplay(self.single_joycon_dpad && !(assist && i == 0))
        });
        // Consume the interval once, only across consecutive gameplay reads
        // with the same player order. Always attempt the newest state, even
        // when the sink rejects an intermediate packet.
        let mut ok = true;
        if std::mem::take(&mut self.pad_history_pending) && !self.paused {
            for (slot, sample) in samples.iter().enumerate() {
                for pad in pad_history(backend, sample.device, self.local_chords) {
                    let earlier = Sample { pad, ..*sample };
                    let pad = earlier.gameplay(self.single_joycon_dpad && !(assist && slot == 0));
                    if !controllers.submit_previous(slot, pad, &self.mapping, assist, |event| {
                        stream_input(event).is_some_and(&mut send)
                    }) {
                        ok = false;
                        break;
                    }
                }
            }
        }
        // If compacting the list would replace a player in place, release
        // the old suffix before binding any feedback to its replacements.
        if let Some(first) = samples
            .iter()
            .enumerate()
            .position(|(i, s)| devices[i].is_some_and(|old| old != s.device))
        {
            if !controllers.update(&pads[..first], &self.mapping, assist, |e| {
                route(backend, devices, e, &mut send)
            }) {
                return false;
            }
            devices[first..].fill(None);
        }
        self.paused = false;
        controllers.handheld = samples.first().is_some_and(|s| s.handheld);
        ok &= controllers.update(&pads[..self.count], &self.mapping, assist, |e| {
            route(backend, devices, e, &mut send)
        });
        for (i, s) in samples.iter().enumerate() {
            if !controllers.announced(i) {
                continue;
            }
            devices[i] = Some(s.device);
            let mut emit = |e| route(backend, devices, e, &mut send);
            ok &= controllers.battery(i, s.battery, now_ms, &mut emit);
            if let Some(m) = s.motion {
                ok &= controllers.native_motion(
                    i as i32,
                    Sensor::Accel,
                    m.acceleration,
                    now_ms,
                    &mut emit,
                );
                ok &= controllers.native_motion(
                    i as i32,
                    Sensor::Gyro,
                    m.angular_velocity,
                    now_ms,
                    &mut emit,
                );
            }
        }
        if ok {
            devices[self.count..].fill(None);
        }
        if missing.is_some() {
            controllers.motion.observe_missing(now_ms);
        }
        self.poll_console(now_ms, send) && ok
    }

    fn poll_console(&mut self, now: u64, mut send: impl FnMut(Input) -> bool) -> bool {
        let controllers = &mut self.input.controllers;
        let mut failed = false;
        let ok = controllers.poll_console(
            now,
            || {
                if !self.console_open {
                    self.console_open = self.backend.start_console_motion();
                    if !self.console_open {
                        failed = true;
                        return None;
                    }
                }
                self.backend.read_console_motion()
            },
            |event| stream_input(event).is_some_and(&mut send),
        );
        if failed {
            controllers.motion.console_unavailable(now);
        }
        if !controllers.motion.console_active() {
            self.stop_console();
        }
        ok
    }

    fn stop_console(&mut self) {
        if std::mem::take(&mut self.console_open) {
            self.backend.stop_console_motion();
        }
    }

    /// Apply a queued stream callback. Unrelated lifecycle events return false.
    pub fn feedback(&mut self, event: stream::Event, force: f32, now_ms: u64) -> bool {
        let (slot, triggers, levels) = match event {
            stream::Event::MotionRate {
                controller,
                kind,
                hz,
            } => {
                let sensor = match kind {
                    1 => Sensor::Accel,
                    2 => Sensor::Gyro,
                    _ => return false,
                };
                if usize::from(controller) >= MAX_CONTROLLERS {
                    return false;
                }
                self.input
                    .controllers
                    .motion
                    .request(controller.into(), sensor, hz);
                if !self.input.controllers.motion.console_active() {
                    self.stop_console();
                }
                return true;
            }
            stream::Event::Rumble {
                controller,
                low,
                high,
            } => (usize::from(controller), false, [low, high]),
            stream::Event::TriggerRumble {
                controller,
                left,
                right,
            } => (usize::from(controller), true, [left, right]),
            _ => return false,
        };
        if self.paused {
            return false;
        }
        let Some(&Some(device)) = self.devices.get(slot) else {
            return false;
        };
        self.input.controllers.rumble(
            slot,
            triggers,
            levels,
            force,
            now_ms,
            |e| matches!(e, Event::Rumble{motors,..} if self.backend.rumble(device,motors)),
        )
    }

    /// Keep the host's subscriptions. Resume by polling another frame.
    pub fn pause(&mut self, mut send: impl FnMut(Input) -> bool) -> bool {
        self.stop_console();
        self.pad_history_pending = false;
        self.paused = true;
        let count = self.state.count(self.count);
        let ok = self.input.release_all(count, |e| {
            route(&mut self.backend, &self.devices, e, &mut send)
        });
        let ok = self.backend.suspend() && ok;
        self.release_pending = !ok;
        if ok {
            self.state.released(count, &self.peripherals);
        }
        ok
    }

    /// Call before stopping the owner. A false result can be retried while the
    /// transport is alive. Drop still attempts local shutdown after link loss.
    pub fn disconnect(&mut self, mut send: impl FnMut(Input) -> bool) -> bool {
        self.stop_console();
        self.paused = true;
        let ok = self
            .input
            .disconnect(|e| route(&mut self.backend, &self.devices, e, &mut send));
        if self.backend.suspend() && ok {
            self.count = 0;
            self.peripherals = Peripherals::default();
            self.state = peripherals::State::default();
            self.release_pending = false;
            self.devices.fill(None);
            true
        } else {
            false
        }
    }
}

impl<B: Backend> Drop for Pads<B> {
    fn drop(&mut self) {
        self.stop_console();
        self.backend.suspend();
    }
}
