//! Pure policy for controller and opt-in handheld fallback motion. The runtime
//! owns device registration. Close it when console_active() becomes false.
use crate::{Controllers, Event, MAX_CONTROLLERS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sensor {
    Accel,
    Gyro,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionHandle {
    Handheld,
    FullKey,
    JoyLeft,
    JoyRight,
}

/// None selects automatically. An explicit preference never silently changes source.
pub fn select_motion_handle(
    preference: Option<MotionHandle>,
    available: &[MotionHandle],
) -> Option<MotionHandle> {
    use MotionHandle::*;
    match preference {
        Some(h) => available.contains(&h).then_some(h),
        None => [Handheld, FullKey, JoyLeft, JoyRight]
            .into_iter()
            .find(|h| available.contains(h)),
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ConsoleSample {
    pub timestamp: u64,
    pub number: u64,
    /// Acceleration (g), angular velocity (turns/s), unit quaternion.
    pub raw: [f32; 10],
}

impl ConsoleSample {
    pub fn decode(self) -> Option<[[f32; 3]; 2]> {
        let r = self.raw;
        if self.timestamp == 0
            || !r.iter().all(|v| v.is_finite())
            || r[..3].iter().any(|v| v.abs() > 32.0)
            || r[3..6].iter().any(|v| v.abs() > 20.0)
            || !(0.8..=1.2).contains(&r[6..].iter().map(|v| v * v).sum::<f32>())
        {
            return None;
        }
        Some([
            [-r[0], -r[2], r[1]].map(|v| v * 9.80665),
            [r[3], r[5], -r[4]].map(|v| v * 360.0),
        ])
    }
}

#[derive(Debug, Default)]
struct Fallback {
    missing: Option<(u64, u64)>,
    fresh: Option<u64>,
    watermark: Option<(u64, u64)>,
    retry: u64,
    reports: [RateGate; 2],
}

#[derive(Debug, Default, Clone, Copy)]
struct Subscription {
    hz: u16,
    native: RateGate,
}

#[derive(Debug, Default, Clone, Copy)]
struct RateGate {
    last: Option<u64>,
}

impl RateGate {
    fn forward(
        &mut self,
        hz: u16,
        now: u64,
        event: Event,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        if hz == 0 {
            self.last = None;
            return true;
        }
        if self
            .last
            .is_some_and(|t| now.saturating_sub(t) < 1000u64.div_ceil(u64::from(hz)))
        {
            return true;
        }
        if !send(event) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

#[derive(Debug)]
pub struct Motion {
    pub enabled: bool,
    /// Set only when the user opts in and the runtime supports the sensor.
    pub allow_console: bool,
    // Fallback and native sensors share the host's subscriptions but have
    // independent report clocks. A source change can send immediately.
    subscriptions: [[Subscription; 2]; MAX_CONTROLLERS],
    fallback: Fallback,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_console: false,
            subscriptions: Default::default(),
            fallback: Fallback::default(),
        }
    }
}

impl Motion {
    /// Motion is local until the host requests a nonzero rate for this sensor.
    pub fn request(&mut self, slot: usize, sensor: Sensor, hz: u16) {
        let Some(subscriptions) = self.subscriptions.get_mut(slot) else {
            return;
        };
        let subscription = &mut subscriptions[sensor as usize];
        subscription.hz = hz;
        if hz == 0 {
            subscription.native.last = None;
        }
        if slot == 0 && !self.console_requested() {
            self.fallback = Fallback::default();
        }
    }

    fn console_requested(&self) -> bool {
        self.subscriptions[0].iter().any(|s| s.hz != 0)
    }

    pub(crate) fn unplug(&mut self, slot: usize) {
        self.subscriptions[slot] = Default::default();
        if slot == 0 {
            self.fallback = Fallback::default();
        }
    }

    /// Borealis' -2 sentinel is an observation, never a controller index.
    pub fn observe_missing(&mut self, now: u64) {
        let since = match self.fallback.missing {
            Some((since, last)) if (last..=last.saturating_add(250)).contains(&now) => since,
            Some((_, last)) if now < last => {
                self.fallback = Fallback::default();
                now
            }
            // A delayed poll restarts the continuous observation window.
            // Keep any live registration, sample watermark and retry deadline.
            _ => now,
        };
        self.fallback.missing = Some((since, now));
    }

    pub fn console_active(&self) -> bool {
        self.fallback.fresh.is_some()
    }

    /// Registration failed or the ring stopped advancing. Keep the missing
    /// observation and subscriptions, but defer the next registration.
    pub fn console_unavailable(&mut self, now: u64) {
        self.fallback.fresh = None;
        self.fallback.watermark = None;
        self.fallback.retry = now.saturating_add(1000);
    }

    /// Same-host suspension retains the host's rate requests.
    pub fn release(&mut self) {
        self.fallback = Fallback::default();
        for subscription in self.subscriptions.iter_mut().flatten() {
            subscription.native.last = None;
        }
    }

    fn poll(
        &mut self,
        now: u64,
        handheld: bool,
        read: impl FnOnce() -> Option<ConsoleSample>,
    ) -> Option<[[f32; 3]; 2]> {
        let (since, last) = self.fallback.missing?;
        if !self.enabled
            || !self.allow_console
            || !handheld
            || !self.console_requested()
            || now < last
            || now - last > 250
        {
            self.fallback = Fallback::default();
            return None;
        }
        let f = &mut self.fallback;
        if now - since < 500 || now < f.retry {
            return None;
        }
        let fresh = *f.fresh.get_or_insert(now);
        if let Some(sample) = read() {
            if let Some(values) = sample.decode() {
                let next = (sample.timestamp, sample.number);
                match f.watermark {
                    None => f.watermark = Some(next),
                    Some((timestamp, number)) if next.0 > timestamp && next.1 > number => {
                        f.watermark = Some(next);
                        f.fresh = Some(now);
                        return Some(values);
                    }
                    _ => {}
                }
            }
        }
        if now.saturating_sub(fresh) >= 1000 {
            self.console_unavailable(now);
        }
        None
    }
}

impl Controllers {
    /// The native backend supplies m/s² and radians/s. -1 means primary handheld.
    pub fn native_motion(
        &mut self,
        index: i32,
        sensor: Sensor,
        mut values: [f32; 3],
        now: u64,
        send: impl FnMut(Event) -> bool,
    ) -> bool {
        if index == -2 {
            self.motion.observe_missing(now);
            return true;
        }
        let slot = if index == -1 { 0 } else { index as usize };
        if slot >= MAX_CONTROLLERS || !values.iter().all(|v| v.is_finite()) {
            return false;
        }
        // InputManager observes native activity from any controller.
        if self.motion.fallback.missing.is_some() {
            self.motion.fallback = Fallback::default();
        }
        if sensor == Sensor::Gyro {
            values = values.map(f32::to_degrees);
        }
        self.slots[slot].motion(sensor, values, false, now);
        // The diagnostics view can sample local controllers before arrival.
        if !self.motion.enabled || !self.announced(slot) {
            return true;
        }
        let subscription = &mut self.motion.subscriptions[slot][sensor as usize];
        subscription.native.forward(
            subscription.hz,
            now,
            Event::Motion {
                slot: slot as u8,
                sensor,
                values,
            },
            send,
        )
    }

    /// Poll every frame even when no sample is available. Read only after 500 ms
    /// of continuous missing reports. Discard the first ring entry as a baseline.
    pub fn poll_console(
        &mut self,
        now: u64,
        read: impl FnOnce() -> Option<ConsoleSample>,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        let active = self.handheld && self.announced(0);
        let Some(vectors) = self.motion.poll(now, active, read) else {
            return true;
        };
        let mut ok = true;
        for (i, sensor) in [Sensor::Accel, Sensor::Gyro].into_iter().enumerate() {
            let values = vectors[i];
            self.slots[0].motion(sensor, values, true, now);
            ok &= self.motion.fallback.reports[i].forward(
                self.motion.subscriptions[0][i].hz,
                now,
                Event::Motion {
                    slot: 0,
                    sensor,
                    values,
                },
                &mut send,
            );
        }
        ok
    }
}
