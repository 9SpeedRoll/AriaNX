//! SDL event snapshots for the shared controller, keyboard and gesture pipeline.
use crate::sdl::{Event, Window};
use artemis_input::{Button, Motors, MAX_CONTROLLERS};
use artemis_pad::{Backend, Finger, Keys, Peripherals, Sample};
use artemis_video::presentation::Size;
use std::cell::RefCell;

pub fn menu_position(size: Size, x: f32, y: f32) -> Option<[f32; 2]> {
    if !size.valid() {
        return None;
    }
    let (w, h) = (size.width as f32, size.height as f32);
    let scale = (w / 1280.).min(h / 720.);
    let x = (x - 0.5) * w / scale + 640.;
    let y = (y - 0.5) * h / scale + 360.;
    ((0.0..1280.0).contains(&x) && (0.0..720.0).contains(&y)).then_some([x, y])
}

/// One SDL pump per turn, with a finite amount of work before video.
/// A short tap can require two submissions, even inside the same millisecond.
/// Peeking is allowed only when we commit to consuming that event.
pub(super) struct InputBurst<I: Iterator<Item = Event>> {
    pub events: std::iter::Peekable<std::iter::Take<I>>,
    snapshots: usize,
}

impl<I: Iterator<Item = Event>> InputBurst<I> {
    pub fn new(events: I) -> Self {
        Self {
            events: events.take(64).peekable(),
            snapshots: 0,
        }
    }

    pub fn more(&mut self) -> bool {
        self.snapshots += 1;
        self.snapshots < 8 && self.events.peek().is_some()
    }
}

#[derive(Default)]
pub struct Devices {
    keys: Keys,
    movement: [f32; 2],
    wheel: [f32; 2],
    buttons: u32,
    fingers: Vec<(u64, Finger)>,
    next_id: u32,
    nav: Option<Button>,
    pub menu: bool,
}

impl Devices {
    pub fn reset(&mut self, menu: bool) {
        *self = Self {
            menu,
            ..Default::default()
        };
    }

    // A true return ends the current event batch. Submit a distinct snapshot
    // for each key, button and contact edge even during a very short tap.
    pub fn apply(&mut self, event: Event, size: Size, swap: bool) -> bool {
        match event {
            #[cfg(any(windows, target_os = "linux"))]
            Event::Gamepad(_) | Event::PadEdge => return true,
            Event::InputReset => {
                self.reset(self.menu);
                return true;
            }
            Event::Finger(id, down, x, y) => {
                let pos = if self.menu {
                    menu_position(size, x, y)
                } else {
                    Some([x * 1280., y * 720.])
                };
                let slot = self.fingers.iter().position(|(key, _)| *key == id);
                if let Some([x, y]) = pos.filter(|_| down) {
                    let (x, y) = (x.clamp(0., 1279.) as u32, y.clamp(0., 719.) as u32);
                    if let Some(i) = slot {
                        self.fingers[i].1.x = x;
                        self.fingers[i].1.y = y;
                    } else if self.fingers.len() < 16 {
                        self.next_id = self.next_id.wrapping_add(1);
                        self.fingers.push((
                            id,
                            Finger {
                                id: self.next_id,
                                x,
                                y,
                            },
                        ));
                    }
                } else if let Some(i) = slot {
                    self.fingers.remove(i);
                }
                return true;
            }
            Event::Key {
                code, down: true, ..
            } if self.menu => {
                use Button::*;
                self.nav = Some(match code {
                    40 | 88 | 44 => {
                        if swap {
                            B
                        } else {
                            A
                        }
                    }
                    41 | 67 => {
                        if swap {
                            A
                        } else {
                            B
                        }
                    }
                    79 => Right,
                    80 => Left,
                    81 => Down,
                    82 => Up,
                    15 | 75 => Lb,
                    21 | 78 | 43 => Rb,
                    27 | 42 => X,
                    28 => Y,
                    46 | 87 => Start,
                    45 | 86 => Back,
                    _ => return false,
                });
                return true;
            }
            _ if self.menu => {}
            Event::Key {
                code: code @ 0..=255,
                down,
                repeat: false,
                ..
            } => {
                let word = &mut self.keys.bits[code as usize / 64];
                let bit = 1u64 << (code % 64);
                if down {
                    *word |= bit;
                } else {
                    *word &= !bit;
                }
                return true;
            }
            Event::Motion(x, y) => {
                self.movement[0] += x;
                self.movement[1] += y;
            }
            Event::Wheel(x, y) => {
                self.wheel[0] += x;
                self.wheel[1] += y;
            }
            Event::Button(i @ 1..=5, down) => {
                // SDL order: left, middle, right, back, forward.
                let mask = [1, 4, 2, 16, 8][i as usize - 1];
                if down {
                    self.buttons |= mask
                } else {
                    self.buttons &= !mask
                }
                return true;
            }
            _ => {}
        }
        false
    }

    fn peripherals(&mut self) -> Peripherals {
        fn drain(input: &mut [f32; 2]) -> [i32; 2] {
            let n = input.map(|x| x as i32);
            for i in 0..2 {
                input[i] -= n[i] as f32;
            }
            n
        }
        let mut p = Peripherals {
            key_count: 1,
            buttons: self.buttons,
            movement: drain(&mut self.movement),
            wheel: drain(&mut self.wheel),
            ..Default::default()
        };
        p.keys[0] = self.keys;
        for (_, finger) in &self.fingers {
            p.touches[p.touch_count as usize] = *finger;
            p.touch_count += 1;
        }
        p
    }
}

pub struct SdlPads<'a> {
    pub window: &'a Window,
    pub events: &'a RefCell<Devices>,
}
impl Backend for SdlPads<'_> {
    fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize {
        let n = self.window.sample(out);
        let mut state = self.events.borrow_mut();
        if let Some(b) = state.nav.take() {
            // The menu consumes these transient buttons locally. They must
            // never increase the controller count advertised on launch.
            if n == 0 {
                out[0] = Sample {
                    device: u32::MAX,
                    ..Default::default()
                };
            }
            for sample in &mut out[..n.max(1)] {
                sample.pad.buttons = [b].into();
            }
            return n.max(1);
        }
        if !state.menu {
            for sample in &mut out[..n] {
                // PlayingInput expects Switch physical labels, SDL reports
                // south/east/west/north. Preserve standard Xbox gameplay.
                sample.pad.buttons = sample.pad.buttons.swap_faces(true, true);
            }
        }
        n
    }
    fn peripherals(&mut self) -> Peripherals {
        self.events.borrow_mut().peripherals()
    }
    fn rumble(&mut self, device: u32, motors: Motors) -> bool {
        self.window.rumble(device, motors)
    }
    fn suspend(&mut self) -> bool {
        self.window.suspend()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn removing_peripherals_clears_pressed_keys_contacts_buttons_and_motion() {
        let mut state = Devices::default();
        let size = Size::new(1280, 720);
        for event in [
            Event::Key {
                code: 4,
                down: true,
                repeat: false,
                mods: 0,
            },
            Event::Button(1, true),
            Event::Motion(3., 4.),
            Event::Finger(3, true, 0.1, 0.2),
        ] {
            state.apply(event, size, false);
        }
        assert!(state.apply(Event::InputReset, size, false));
        let sample = state.peripherals();
        assert_eq!(sample.buttons, 0);
        assert_eq!(sample.movement, [0, 0]);
        assert_eq!(sample.touch_count, 0);
        assert_eq!(sample.keys[0].bits, [0; 4]);
        state.reset(true);
        state.apply(
            Event::Key {
                code: 40,
                down: true,
                repeat: false,
                mods: 0,
            },
            size,
            false,
        );
        state.apply(Event::InputReset, size, false);
        assert!(state.menu && state.nav.is_none());
    }
    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn pad_edges_split_snapshots_but_stick_motion_does_not() {
        let mut state = Devices::default();
        let size = Size::new(1280, 720);
        assert!(!state.apply(Event::PadMotion, size, false));
        assert!(state.apply(Event::Gamepad(0), size, false));
        assert!(state.apply(Event::PadEdge, size, false));
        assert!(!state.apply(Event::PadMotion, size, false));
    }

    #[test]
    fn rapid_input_stays_ordered_across_the_video_work_limit() {
        let size = Size::new(1280, 720);
        let mut state = Devices::default();
        let mut events = (0..6).flat_map(|_| {
            [
                Event::Key {
                    code: 74,
                    down: true,
                    mods: 0,
                    repeat: false,
                },
                Event::Button(1, true),
                Event::Button(1, false),
                Event::Key {
                    code: 74,
                    down: false,
                    mods: 0,
                    repeat: false,
                },
            ]
        });
        for _ in 0..3 {
            let mut burst = InputBurst::new(&mut events);
            let mut states = Vec::new();
            loop {
                for event in burst.events.by_ref() {
                    if state.apply(event, size, false) {
                        break;
                    }
                }
                let p = state.peripherals();
                states.push((p.keys[0].bits[1], p.buttons));
                if !burst.more() {
                    break;
                }
            }
            let tap = [(1024, 0), (1024, 1), (1024, 0), (0, 0)];
            assert_eq!(states, tap.repeat(2));
        }
        assert!(events.next().is_none());
        let mut motion = InputBurst::new(std::iter::repeat_with(|| Event::Motion(1., 0.)));
        assert_eq!(motion.events.by_ref().count(), 64);
        assert!(!motion.more());
    }

    #[test]
    fn held_keys_fractional_motion_and_focus_reset() {
        let mut d = Devices::default();
        let size = Size::new(1920, 1080);
        let key = Event::Key {
            code: 4,
            down: true,
            mods: 0,
            repeat: false,
        };
        assert!(d.apply(key, size, false));
        d.apply(Event::Motion(0.5, 2.5), size, false);
        let p = d.peripherals();
        assert_eq!(p.keys[0].bits[0], 16);
        assert_eq!(p.movement, [0, 2]);
        d.apply(Event::Motion(0.5, 0.5), size, false);
        assert_eq!(d.peripherals().movement, [1, 1]);
        d.reset(true);
        assert_eq!(d.peripherals().keys[0].bits[0], 0);
    }
    #[test]
    fn finger_identity_and_letterbox() {
        let mut d = Devices::default();
        let size = Size::new(1920, 720);
        assert!(menu_position(size, 0.01, 0.5).is_none());
        assert_eq!(menu_position(size, 0.5, 0.5), Some([640., 360.]));
        for id in [1, 1 + (1u64 << 32)] {
            d.apply(Event::Finger(id, true, 0.1, 0.25), size, false);
        }
        let p = d.peripherals();
        assert_ne!(p.touches[0].id, p.touches[1].id);
        d.apply(Event::Finger(1, false, 0., 0.), size, false);
        let q = d.peripherals();
        assert_eq!(q.touch_count, 1);
        assert_eq!(q.touches[0], p.touches[1]);
    }
}
