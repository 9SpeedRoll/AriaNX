//! Foreground Switch stream controls. Native resources are scoped to gameplay.
//! System buttons are opt-in. Ordinary pad chords remain available on failure.

use std::{marker::PhantomData, rc::Rc};

const CAPTURE: i32 = 1;
const HOME: i32 = 2;
const ACTIVITY_MS: u64 = 20_000;
const FRESH_MS: u64 = 300;
const SHORT_MS: u64 = 450;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shortcut {
    Overlay,
    Guide,
}

#[derive(Default)]
struct Home {
    started: Option<u64>,
    previous: Option<(u64, u64, bool)>,
    pressed: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Wait,
    Redirect,
    Short,
    Release,
}

impl Home {
    fn observe(&mut self, now: u64, flags: u32, number: u64) -> Event {
        let start = *self.started.get_or_insert(now);
        let armed = flags & 8 != 0;
        if flags & 1 == 0 || (armed && flags & 2 == 0) {
            return Event::Release;
        }
        if flags & 2 != 0 && self.previous.is_some_and(|(prev, _, _)| number < prev) {
            return Event::Release;
        }
        let last = self.previous.map_or(start, |(_, time, _)| time);
        if now < last || now - last >= FRESH_MS {
            return Event::Release;
        }
        if flags & 2 == 0 || self.previous.is_some_and(|(prev, _, _)| prev == number) {
            return Event::Wait;
        }
        let down = flags & 4 != 0;
        let previous = self.previous.replace((number, now, down));
        if !armed {
            self.pressed = None;
            // Require two changing, neutral samples before intercepting short
            // HOME. A held button when leaving the overlay must be released.
            if !down && previous.is_some_and(|(prev, _, held)| !held && number > prev) {
                return Event::Redirect;
            }
        } else if down {
            self.pressed.get_or_insert(now);
        } else if self
            .pressed
            .take()
            .is_some_and(|t| now >= t && now - t < SHORT_MS)
        {
            return Event::Short;
        }
        Event::Wait
    }
}

/// Keep on the applet thread. Drop restores both OS shortcuts even if
/// connection setup, device creation, or presentation returned early.
pub(crate) struct StreamSystem {
    device: Device,
    overlay: i32,
    guide: i32,
    last_activity: Option<u64>,
    capture_failed: bool,
    home_failed: bool,
    home: Home,
    _ui: PhantomData<Rc<()>>,
}

impl StreamSystem {
    pub(crate) fn new(overlay: i32) -> Self {
        Self {
            device: Device::default(),
            overlay,
            guide: 0,
            last_activity: None,
            capture_failed: false,
            home_failed: false,
            home: Home::default(),
            _ui: PhantomData,
        }
    }

    fn binding(&self, button: i32) -> Option<Shortcut> {
        match (self.overlay == button, self.guide == button) {
            (true, false) => Some(Shortcut::Overlay),
            (false, true) => Some(Shortcut::Guide),
            _ => None,
        }
    }

    pub(crate) fn pause(&mut self) {
        self.device.release();
        self.home = Home::default();
        self.capture_failed = false;
        self.home_failed = false;
    }

    /// Call from the connected foreground loop. Pass false when an overlay
    /// owns input, including before invoking a modal library applet.
    pub(crate) fn tick(&mut self, now: u64, guide: i32, gameplay: bool) -> Option<Shortcut> {
        if self
            .last_activity
            .is_none_or(|last| now < last || now - last >= ACTIVITY_MS)
        {
            self.device.activity();
            self.last_activity = Some(now);
        }
        if !gameplay || self.guide != guide {
            self.pause();
            self.guide = guide;
            if !gameplay {
                return None;
            }
        }
        let mut event = None;
        if let Some(action) = self.binding(CAPTURE).filter(|_| !self.capture_failed) {
            match self.device.capture() {
                2 => event = Some(action),
                1 => (),
                _ => self.capture_failed = true,
            }
        }
        if let Some(action) = self.binding(HOME).filter(|_| !self.home_failed) {
            let (flags, number) = self.device.home();
            match self.home.observe(now, flags, number) {
                Event::Short => {
                    if event.is_none() || action == Shortcut::Overlay {
                        event = Some(action);
                    }
                }
                Event::Wait => (),
                Event::Redirect if self.device.redirect() => (),
                Event::Release | Event::Redirect => {
                    self.device.release_home();
                    self.home_failed = true;
                }
            }
        }
        if event == Some(Shortcut::Overlay) {
            self.pause();
        }
        event
    }
}
impl Drop for StreamSystem {
    fn drop(&mut self) {
        self.pause();
    }
}

#[cfg(target_os = "horizon")]
#[derive(Default)]
struct Device;
#[cfg(target_os = "horizon")]
extern "C" {
    fn artemis_playback_activity();
    fn artemis_release_home();
    fn artemis_release_shortcuts();
    fn artemis_capture_short() -> u32;
    fn artemis_home_sample(number: *mut u64) -> u32;
    fn artemis_redirect_home() -> bool;
}
#[cfg(target_os = "horizon")]
impl Device {
    // SAFETY: StreamSystem runs exclusively on the applet thread during a
    // playback guard. The only pointer is a synchronous output parameter.
    fn activity(&mut self) {
        unsafe { artemis_playback_activity() }
    }
    fn release(&mut self) {
        unsafe { artemis_release_shortcuts() }
    }
    fn release_home(&mut self) {
        unsafe { artemis_release_home() }
    }
    fn capture(&mut self) -> u32 {
        unsafe { artemis_capture_short() }
    }
    fn home(&mut self) -> (u32, u64) {
        let mut number = 0;
        let flags = unsafe { artemis_home_sample(&mut number) };
        (flags, number)
    }
    fn redirect(&mut self) -> bool {
        unsafe { artemis_redirect_home() }
    }
}

#[cfg(all(test, not(target_os = "horizon")))]
use tests::Device;

#[cfg(all(test, not(target_os = "horizon")))]
mod tests {
    use super::*;
    #[derive(Default)]
    pub(super) struct Device {
        activity: usize,
        capture: u32,
        captures: usize,
        home: (u32, u64),
        samples: usize,
        blocked: bool,
        deny: bool,
        restored: Rc<std::cell::Cell<usize>>,
    }
    impl Device {
        pub(super) fn activity(&mut self) {
            self.activity += 1;
        }
        pub(super) fn capture(&mut self) -> u32 {
            self.captures += 1;
            self.capture
        }
        pub(super) fn home(&mut self) -> (u32, u64) {
            self.samples += 1;
            (self.home.0 | if self.blocked { 8 } else { 0 }, self.home.1)
        }
        pub(super) fn redirect(&mut self) -> bool {
            self.blocked = !self.deny;
            self.blocked
        }
        pub(super) fn release(&mut self) {
            self.release_home();
            self.restored.set(self.restored.get() + 1);
        }
        pub(super) fn release_home(&mut self) {
            self.blocked = false;
        }
    }

    #[test]
    fn no_system_interception_by_default_and_idle_reports_are_bounded() {
        let mut s = StreamSystem::new(0);
        for now in [0, 1, 100, ACTIVITY_MS - 1, ACTIVITY_MS, ACTIVITY_MS + 1] {
            assert_eq!(s.tick(now, 0, true), None);
        }
        assert_eq!(s.device.activity, 2);
        assert_eq!(s.device.samples, 0);
        assert_eq!(s.device.captures, 0);
        assert_eq!(s.tick(2 * ACTIVITY_MS, 0, false), None);
        assert_eq!(s.device.activity, 3);
    }

    #[test]
    fn capture_is_opt_in_and_never_delivered_to_a_modal() {
        let mut s = StreamSystem::new(CAPTURE);
        s.device.capture = 2;
        assert_eq!(s.tick(0, CAPTURE, true), None); // conflict
        assert_eq!(s.tick(1, 0, false), None);
        assert_eq!(s.device.captures, 0);
        assert_eq!(s.tick(2, 0, true), Some(Shortcut::Overlay));
        s.overlay = 0;
        assert_eq!(s.tick(3, CAPTURE, true), Some(Shortcut::Guide));
        let restored = s.device.restored.clone();
        let before = restored.get();
        drop(s);
        assert_eq!(restored.get(), before + 1);
    }

    fn sample(s: &mut StreamSystem, now: u64, down: bool) -> Option<Shortcut> {
        s.device.home = (if down { 7 } else { 3 }, now);
        s.tick(now, HOME, true)
    }

    #[test]
    fn home_requires_two_live_neutral_samples_and_only_short_release_triggers() {
        let mut s = StreamSystem::new(0);
        sample(&mut s, 0, true);
        assert_eq!(sample(&mut s, 1, false), None);
        assert!(!s.device.blocked);
        sample(&mut s, 2, false);
        assert!(s.device.blocked);
        assert_eq!(sample(&mut s, 3, true), None);
        assert_eq!(sample(&mut s, 83, false), Some(Shortcut::Guide));
        assert_eq!(sample(&mut s, 90, false), None);
        for t in [100, 300, 500] {
            assert_eq!(sample(&mut s, t, true), None);
        }
        assert_eq!(sample(&mut s, 600, false), None);
        s.tick(601, HOME, false);
        assert!(!s.device.blocked);
    }

    #[test]
    fn lost_samples_or_a_reset_counter_immediately_restore_short_home() {
        for invalid in [(1, 0), (3, 2)] {
            let mut s = StreamSystem::new(0);
            sample(&mut s, 10, false);
            sample(&mut s, 20, false);
            assert!(s.device.blocked);
            s.device.home = invalid;
            assert_eq!(s.tick(21, HOME, true), None);
            assert!(!s.device.blocked);
        }
    }

    #[test]
    fn stale_or_unavailable_hid_restores_home_and_stops_retrying() {
        let mut s = StreamSystem::new(0);
        sample(&mut s, 0, false);
        sample(&mut s, 5, false);
        assert!(s.device.blocked);
        assert_eq!(s.tick(5 + FRESH_MS, HOME, true), None);
        assert!(!s.device.blocked);
        let previous = s.device.samples;
        sample(&mut s, 400, false);
        assert_eq!(s.device.samples, previous);
        s.pause();
        s.device.deny = true;
        sample(&mut s, 405, false);
        sample(&mut s, 410, false);
        assert!(!s.device.blocked);
        assert!(s.home_failed);
        s.pause();
        s.device.home = (0, 0);
        assert_eq!(s.tick(415, HOME, true), None);
        assert!(s.home_failed);
    }
}
