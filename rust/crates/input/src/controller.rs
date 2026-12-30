//! Controller mapping and session state from streaming/InputManagerLegacy.inc.
use crate::{reports::Slot, Event, Identity, Motion};

pub const MAX_CONTROLLERS: usize = 5;

pub fn connected_players(reported: i32) -> std::ops::RangeInclusive<usize> {
    1..=reported.clamp(0, MAX_CONTROLLERS as i32) as usize
}

/// Low 16 bits are GameStream flags. LT and RT become separate analog fields.
/// Convert platform button names at the boundary, never cast platform ordinals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Button {
    Up = 1,
    Down = 2,
    Left = 4,
    Right = 8,
    Start = 0x10,
    Back = 0x20,
    Lsb = 0x40,
    Rsb = 0x80,
    Lb = 0x100,
    Rb = 0x200,
    Guide = 0x400,
    A = 0x1000,
    B = 0x2000,
    X = 0x4000,
    Y = 0x8000,
    Lt = 0x10000,
    Rt = 0x20000,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Buttons(u32);

impl<const N: usize> From<[Button; N]> for Buttons {
    fn from(buttons: [Button; N]) -> Self {
        buttons.into_iter().collect()
    }
}

impl FromIterator<Button> for Buttons {
    fn from_iter<I: IntoIterator<Item = Button>>(buttons: I) -> Self {
        Self(buttons.into_iter().fold(0, |bits, b| bits | b as u32))
    }
}

impl Buttons {
    pub fn insert(&mut self, button: Button) {
        self.0 |= button as u32;
    }

    pub fn has(self, button: Button) -> bool {
        self.0 & button as u32 != 0
    }

    pub fn matches(self, chord: Self) -> bool {
        chord.0 != 0 && self.0 & chord.0 == chord.0
    }

    /// Apply all overrides simultaneously. Multiple sources can share a target.
    pub fn remap(self, layout: &[(Button, Button)]) -> Self {
        let mut unchanged = self.0;
        let mut mapped = 0;
        for &(src, dst) in layout {
            unchanged &= !(src as u32);
            if self.has(src) {
                mapped |= dst as u32;
            }
        }
        Self(unchanged | mapped)
    }

    pub fn swap_faces(self, ab: bool, xy: bool) -> Self {
        use Button::*;
        let mut buttons = self;
        if ab {
            buttons = buttons.remap(&[(A, B), (B, A)]);
        }
        if xy {
            buttons = buttons.remap(&[(X, Y), (Y, X)]);
        }
        buttons
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Pad {
    pub buttons: Buttons,
    pub left: [f32; 2],
    pub right: [f32; 2],
    pub triggers: [f32; 2],
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gamepad {
    pub flags: u16,
    pub triggers: [u8; 2],
    pub left: [i16; 2],
    pub right: [i16; 2],
}

#[derive(Default, Debug, Clone)]
pub struct Mapping {
    pub layout: Vec<(Button, Button)>,
    /// Switch swaps both face pairs after applying the selected layout.
    pub switch: bool,
    pub guide: Buttons,
    pub deadzones: [f32; 2],
}

fn stick([x, y]: [f32; 2], deadzone: f32) -> [i16; 2] {
    let scale = if deadzone > 0.0 {
        // Match fsqrt_ and applyRadialDeadzone, including rounding at the threshold.
        let squared = x * x + y * y;
        let estimate = f32::from_bits((squared.to_bits() >> 1) + 0x1fbb67ae);
        let magnitude = 0.5 * (estimate + squared / estimate);
        let limit = deadzone.min(0.95);
        if magnitude <= limit {
            return [0, 0];
        }
        ((magnitude - limit) / (1.0 - limit)).min(1.0) / magnitude
    } else {
        1.0
    };
    [x * scale, -y * scale].map(|axis| (axis.clamp(-1.0, 1.0) * 32767.0) as i16)
}

impl Mapping {
    pub fn gamepad(&self, raw: Pad, previous: Gamepad, mouse_assist: bool) -> Gamepad {
        use Button::*;
        let buttons = raw.buttons.remap(&self.layout);
        let combo = buttons.matches(self.guide);
        let mut flags = buttons.swap_faces(self.switch, self.switch).0 as u16;
        // Suppress chord members through the first frame after Guide goes up.
        if combo || previous.flags & Guide as u16 != 0 {
            flags = if combo || buttons.has(Guide) {
                Guide as u16
            } else {
                0
            };
        }
        if mouse_assist {
            return Gamepad {
                flags,
                ..Gamepad::default()
            };
        }
        let trigger = |axis: f32, button| {
            if axis > 0.0 {
                (255.0 * axis) as u8
            } else if buttons.has(button) {
                255
            } else {
                0
            }
        };
        Gamepad {
            flags,
            triggers: [trigger(raw.triggers[0], Lt), trigger(raw.triggers[1], Rt)],
            left: stick(raw.left, self.deadzones[0]),
            right: stick(raw.right, self.deadzones[1]),
        }
    }
}

pub fn connected_mask(count: usize) -> u16 {
    (1 << count.min(MAX_CONTROLLERS)) - 1
}

pub fn launch_mask(count: usize) -> u16 {
    connected_mask(count).max(1)
}

#[derive(Default)]
pub struct Controllers {
    pub(crate) slots: [Slot; MAX_CONTROLLERS],
    pub motion: Motion,
    pub handheld: bool,
    // Arrival registers capabilities. Any accepted pad report also makes its
    // entire mask visible, even if a pause occurred before the first arrival.
    announced: u16,
    visible: u16,
    released: Option<u16>,
    last_mask: [u16; MAX_CONTROLLERS],
    last: [Option<Gamepad>; MAX_CONTROLLERS],
}

impl Controllers {
    pub fn announced(&self, slot: usize) -> bool {
        slot < MAX_CONTROLLERS && self.announced & (1 << slot) != 0
    }

    /// Retry a failed local stop before including a reconnected slot in any
    /// outgoing mask. A blocked motor must not prevent neutral host reports.
    fn prepare_mask(
        &mut self,
        count: usize,
        pause: bool,
        send: &mut impl FnMut(Event) -> bool,
    ) -> (u16, bool) {
        let mut mask = connected_mask(count);
        let mut ok = true;
        for (slot, s) in self.slots.iter_mut().enumerate() {
            if slot < count && !pause && !s.stop_pending {
                ok &= s.flush_motors(slot, send);
                continue;
            }
            let bit = 1 << slot;
            if slot >= count && self.announced & bit != 0 {
                self.motion.unplug(slot);
                // A replacement needs a new arrival even if the old host
                // release fails. The visible mask retains that release.
                self.announced &= !bit;
            }
            let registered = self.announced & bit != 0;
            if !s.stop(slot, send) {
                ok = false;
                if !registered {
                    mask &= !bit;
                }
            } else if !registered {
                *s = Slot::default();
            }
        }
        (mask, ok)
    }

    fn remember_mask(&mut self, slot: usize, mask: u16) {
        self.visible |= mask;
        if mask & (1 << slot) == 0 {
            self.visible &= !(1 << slot);
            self.announced &= !(1 << slot);
            self.last[slot] = None;
        }
    }

    /// Refresh diagnostics even when a menu has paused host input.
    pub fn sample(&mut self, pads: &[Pad], mapping: &Mapping) {
        for (slot, s) in self.slots.iter_mut().enumerate() {
            if let Some(&pad) = pads.get(slot) {
                s.snapshot.identity = if self.handheld && slot == 0 {
                    Identity::Handheld
                } else {
                    Identity::Controller
                };
                s.snapshot.state = mapping.gamepad(pad, self.last[slot].unwrap_or_default(), false);
            } else {
                s.snapshot.identity = Identity::Disconnected;
                s.snapshot.state = Gamepad::default();
            }
        }
    }
    /// Provide connected pads in slot order. A mask change resends all survivors.
    pub fn update(
        &mut self,
        pads: &[Pad],
        mapping: &Mapping,
        assist: bool,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        let count = pads.len().min(MAX_CONTROLLERS);
        if count == 0 {
            self.motion.release();
        }
        self.released = None;
        let (mask, mut ok) = self.prepare_mask(count, false, &mut send);
        for slot in 0..MAX_CONTROLLERS {
            if self.visible & !mask & (1 << slot) == 0 {
                continue;
            }
            if send(Event::Gamepad {
                slot: slot as u8,
                mask,
                state: Gamepad::default(),
            }) {
                self.remember_mask(slot, mask);
            } else {
                ok = false;
            }
        }
        for slot in 0..count {
            if mask & !self.announced & (1 << slot) == 0 {
                continue;
            }
            if send(Event::Arrival {
                slot: slot as u8,
                mask,
            }) {
                self.announced |= 1 << slot;
                self.visible |= mask;
                self.last[slot] = None;
            } else {
                ok = false;
            }
        }
        for (slot, &raw) in pads[..count].iter().enumerate() {
            let state = mapping.gamepad(
                raw,
                self.last[slot].unwrap_or_default(),
                assist && slot == 0,
            );
            let d = &mut self.slots[slot].snapshot;
            d.identity = if self.handheld && slot == 0 {
                Identity::Handheld
            } else {
                Identity::Controller
            };
            d.state = state;
            if self.announced & mask & (1 << slot) == 0 {
                continue;
            }
            ok &= self.send_state(slot, mask, state, &mut send);
        }
        ok
    }

    /// Send an intermediate pad change for an already active slot without
    /// registering players, retrying motors or repeating other players' input.
    pub fn submit_previous(
        &mut self,
        slot: usize,
        pad: Pad,
        mapping: &Mapping,
        assist: bool,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        if !self.announced(slot) || self.released.is_some() {
            return true;
        }
        let Some(last) = self.last[slot] else {
            return true;
        };
        let state = mapping.gamepad(pad, last, assist && slot == 0);
        // Never queue a backlog of old stick positions along the same
        // direction. The latest sample below still sends full precision.
        if state.flags == last.flags
            && state.triggers == last.triggers
            && state.left.map(i16::signum) == last.left.map(i16::signum)
            && state.right.map(i16::signum) == last.right.map(i16::signum)
        {
            return true;
        }
        self.send_state(slot, self.last_mask[slot], state, &mut send)
    }

    fn send_state(
        &mut self,
        slot: usize,
        mask: u16,
        state: Gamepad,
        send: &mut impl FnMut(Event) -> bool,
    ) -> bool {
        if self.last_mask[slot] == mask && self.last[slot] == Some(state) {
            return true;
        }
        if !send(Event::Gamepad {
            slot: slot as u8,
            mask,
            state,
        }) {
            return false;
        }
        self.visible |= mask;
        self.last[slot] = Some(state);
        self.last_mask[slot] = mask;
        true
    }

    pub fn release_all(&mut self, connected: usize, mut send: impl FnMut(Event) -> bool) -> bool {
        self.motion.release();
        let (mask, mut ok) = self.prepare_mask(connected, true, &mut send);
        if self.released == Some(mask) {
            return ok;
        }
        self.released = None;
        for slot in 0..MAX_CONTROLLERS {
            if (mask | self.visible) & (1 << slot) == 0 {
                continue;
            }
            let state = Gamepad::default();
            if send(Event::Gamepad {
                slot: slot as u8,
                mask,
                state,
            }) {
                self.last[slot] = Some(state);
                self.last_mask[slot] = mask;
                self.remember_mask(slot, mask);
            } else {
                ok = false;
            }
        }
        if ok {
            self.released = Some(mask);
        }
        ok
    }
}
