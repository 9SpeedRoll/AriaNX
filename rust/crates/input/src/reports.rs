//! Per-slot controller reports. Battery values follow the GameStream wire codes.
use crate::{Controllers, Event, Gamepad, Sensor};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum BatteryState {
    #[default]
    Unknown = 0,
    NotPresent = 1,
    Discharging = 2,
    Charging = 3,
    NotCharging = 4,
    Full = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub state: BatteryState,
    pub percentage: u8,
}

impl Default for Battery {
    fn default() -> Self {
        Self {
            state: BatteryState::Unknown,
            percentage: 0xff,
        }
    }
}

impl Battery {
    pub fn from_npad(level: u32, powered: bool, charging: bool, connected: bool) -> Self {
        use BatteryState::*;
        if !connected {
            return Self {
                state: NotPresent,
                ..Default::default()
            };
        }
        let state = match (charging, powered, level) {
            (_, false, _) => Discharging,
            (true, true, _) => Charging,
            (_, true, 4..) => Full,
            _ => NotCharging,
        };
        Self {
            state,
            percentage: (level.min(4) * 25) as u8,
        }
    }

    pub fn pair(left: Self, right: Self) -> Self {
        if left.percentage <= right.percentage {
            left
        } else {
            right
        }
    }

    pub fn due(self, previous: Self, last_ms: Option<u64>, now_ms: u64) -> bool {
        self.state != BatteryState::Unknown
            && (self != previous
                || match last_ms {
                    None => true,
                    Some(last) => now_ms.saturating_sub(last) >= 30_000,
                })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Identity {
    #[default]
    Disconnected,
    Handheld,
    Controller,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Motors {
    pub main: [u16; 2],
    pub triggers: [u16; 2],
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Diagnostics {
    pub identity: Identity,
    pub state: Gamepad,
    pub battery: Battery,
    pub acceleration: [f32; 3],
    pub gyroscope: [f32; 3],
    pub handheld_fallback: bool,
    pub sample_rate_hz: f32,
    pub dropped_samples: u64,
    pub last_rumble: [u16; 2],
    pub last_rumble_ms: u64,
}

impl Diagnostics {
    pub const VERSION: u8 = 1;
}

#[derive(Default)]
pub(crate) struct Slot {
    pub snapshot: Diagnostics,
    last_gyro: Option<u64>,
    last_battery: Option<u64>,
    motors: Motors,
    pending_motors: Option<Motors>,
    pub stop_pending: bool,
}

impl Slot {
    pub fn motion(&mut self, sensor: Sensor, values: [f32; 3], fallback: bool, now_ms: u64) {
        let d = &mut self.snapshot;
        d.handheld_fallback = fallback;
        match sensor {
            Sensor::Accel => d.acceleration = values,
            Sensor::Gyro => {
                d.gyroscope = values;
                if let Some(last) = self.last_gyro.replace(now_ms) {
                    let delta = now_ms.saturating_sub(last) as f32;
                    if delta > 0.0 {
                        let rate = 1000.0 / delta;
                        d.sample_rate_hz = if d.sample_rate_hz == 0.0 {
                            rate
                        } else {
                            d.sample_rate_hz * 0.85 + rate * 0.15
                        };
                        let expected = (delta / (1000.0 / 60.0)).round() as u64;
                        d.dropped_samples =
                            d.dropped_samples.saturating_add(expected.saturating_sub(1));
                    }
                }
            }
        }
    }

    pub fn flush_motors(&mut self, slot: usize, send: &mut impl FnMut(Event) -> bool) -> bool {
        let Some(motors) = self.pending_motors else {
            return true;
        };
        if !send(Event::Rumble {
            slot: slot as u8,
            motors,
        }) {
            // Never replay a rejected vibration later or keep retrying an
            // unsupported actuator. Only reductions to active motors matter.
            let reduced = Motors {
                main: std::array::from_fn(|i| self.motors.main[i].min(motors.main[i])),
                triggers: std::array::from_fn(|i| self.motors.triggers[i].min(motors.triggers[i])),
            };
            self.pending_motors = (reduced != self.motors).then_some(reduced);
            return false;
        }
        self.pending_motors = None;
        self.motors = motors;
        true
    }

    pub fn stop(&mut self, slot: usize, send: &mut impl FnMut(Event) -> bool) -> bool {
        self.pending_motors = None;
        let motors = Motors::default();
        if self.motors != motors
            && !send(Event::Rumble {
                slot: slot as u8,
                motors,
            })
        {
            self.stop_pending = true;
            return false;
        }
        self.stop_pending = false;
        self.motors = motors;
        true
    }
}

impl Controllers {
    pub fn diagnostics(&self, slot: usize) -> Option<Diagnostics> {
        self.slots.get(slot).map(|s| s.snapshot)
    }

    pub fn battery(
        &mut self,
        slot: usize,
        reading: Battery,
        now_ms: u64,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        if !self.announced(slot) {
            return false;
        }
        let s = &mut self.slots[slot];
        if !reading.due(s.snapshot.battery, s.last_battery, now_ms) {
            return true;
        }
        if !send(Event::Battery {
            slot: slot as u8,
            reading,
        }) {
            return false;
        }
        s.snapshot.battery = reading;
        s.last_battery = Some(now_ms);
        true
    }

    /// Route local motor output separately from host-bound events. A trigger
    /// update preserves the last main motor levels and vice versa.
    pub fn rumble(
        &mut self,
        slot: usize,
        triggers: bool,
        levels: [u16; 2],
        force: f32,
        now_ms: u64,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        if !self.announced(slot) {
            return false;
        }
        let s = &mut self.slots[slot];
        if s.stop_pending {
            return false;
        }
        // Callbacks are one-shot. Coalesce against the latest requested state,
        // so a rejected stop cannot leave the motors running indefinitely.
        let mut motors = s.pending_motors.unwrap_or(s.motors);
        let scaled = levels.map(|v| (v as f32 * force.clamp(0.0, 1.0)) as u16);
        if triggers {
            motors.triggers = scaled;
        } else {
            motors.main = scaled;
            s.snapshot.last_rumble = levels;
            s.snapshot.last_rumble_ms = now_ms;
        }
        s.pending_motors = Some(motors);
        s.flush_motors(slot, &mut send)
    }
}
