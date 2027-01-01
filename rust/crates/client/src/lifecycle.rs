//! libnx dispatches applet hooks on the UI thread. Decide once per drained
//! batch, before sampling controls or submitting a frame. Stopping the session
//! still follows the ordinary release, join and GPU retirement path.

pub(crate) mod gameplay;
pub(crate) mod network;

pub(crate) struct GameplayClock {
    interval: std::time::Duration,
    next: std::time::Duration,
    mouse: bool,
}

impl GameplayClock {
    pub(crate) fn new(hz: u16) -> Self {
        use std::time::Duration;
        Self {
            interval: if hz == 0 {
                Duration::ZERO
            } else {
                Duration::from_secs_f64(1.0 / f64::from(hz))
            },
            next: Duration::ZERO,
            mouse: false,
        }
    }

    /// A captured raw mouse reports every millisecond. Reading it at the
    /// usual rate would lump reports together and hold each one back.
    pub(crate) fn follow_mouse(&mut self, captured: bool) {
        self.mouse = captured;
    }

    /// Zero is uncapped. A captured mouse bounds it at a millisecond, so
    /// that the input thread can take it over.
    fn period(&self) -> std::time::Duration {
        let millisecond = std::time::Duration::from_millis(1);
        match (self.mouse, self.interval.is_zero()) {
            (false, _) => self.interval,
            (true, true) => millisecond,
            (true, false) => self.interval.min(millisecond),
        }
    }

    pub(crate) fn due(&mut self, now: std::time::Duration) -> bool {
        if now < self.next {
            return false;
        }
        // Rebase after a stall. Never replay missed HID reads.
        self.next = now.saturating_add(self.period());
        true
    }

    pub(crate) fn input_wait(&self, now: std::time::Duration, menu: bool) -> std::time::Duration {
        // Menus bypass the gameplay clock. Keep an idle wait for uncapped
        // sessions without video to avoid spinning an entire CPU core.
        if menu {
            return std::time::Duration::from_millis(4);
        }
        self.deadline()
            .map_or(std::time::Duration::from_millis(1), |due| {
                due.saturating_sub(now)
            })
    }
    pub(crate) fn deadline(&self) -> Option<std::time::Duration> {
        (!self.period().is_zero()).then_some(self.next)
    }
}

// Smaller numbers run first on Horizon. Keep the browser / HID thread
// (0x20) and audren service (0x2b) ahead of video, even during a burst.
const DECODER_PRIORITY: i32 = 0x2c;

/// The thread that samples input, and the one that sends it, sleep until
/// there is work. Let them run ahead of video when they wake, like the raw
/// mouse reader. Started by pthread, they otherwise wait behind it.
pub(crate) fn schedule_input() {
    #[cfg(target_os = "horizon")]
    {
        extern "C" {
            fn svcSetThreadPriority(thread: u32, priority: u32) -> u32;
        }
        // SAFETY: changes only the calling thread.
        unsafe { svcSetThreadPriority(0xffff8000, 0x2b) };
    }
}

fn decoder_core(allowed: u64) -> Option<(i32, u32)> {
    let mask = u32::try_from(allowed).ok()?;
    // Match common-c VideoDec's last allowed core preference, without
    // pinning. On a single core there is no useful choice to make.
    (mask.count_ones() > 1).then(|| (31 - mask.leading_zeros() as i32, mask))
}

#[cfg(target_os = "horizon")]
pub(crate) fn schedule_decoder() {
    // libnx switch/kernel/svc.h. Only this dedicated worker is modified.
    const CURRENT_THREAD: u32 = 0xffff8000;
    const CURRENT_PROCESS: u32 = 0xffff8001;
    const INFO_CORE_MASK: u32 = 0;
    extern "C" {
        fn svcGetInfo(out: *mut u64, kind: u32, handle: u32, sub: u64) -> u32;
        fn svcSetThreadCoreMask(thread: u32, preferred: i32, mask: u32) -> u32;
        fn svcGetThreadPriority(out: *mut i32, thread: u32) -> u32;
        fn svcSetThreadPriority(thread: u32, priority: u32) -> u32;
    }
    let mut allowed = 0;
    let mut priority = 0;
    // SAFETY: both output pointers remain valid for these synchronous
    // calls. Query the process allowance since pthread starts on the
    // default core. Leave the original priority alone when the decoder
    // cannot run apart from the network producer.
    unsafe {
        if svcGetInfo(&mut allowed, INFO_CORE_MASK, CURRENT_PROCESS, 0) != 0 {
            return;
        }
        let Some((preferred, mask)) = decoder_core(allowed) else {
            return;
        };
        if svcSetThreadCoreMask(CURRENT_THREAD, preferred, mask) != 0 {
            return;
        }
        if svcGetThreadPriority(&mut priority, CURRENT_THREAD) == 0 && priority > DECODER_PRIORITY {
            svcSetThreadPriority(CURRENT_THREAD, DECODER_PRIORITY as u32);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Continue,
    /// Local teardown only. A suspended session never quits the host app.
    Disconnect,
    Exit,
}

/// Preserve an intentional Quit if an app exit interrupts local cleanup.
/// A GPU timeout alone, or a sleep, never authorizes a host command.
pub(crate) fn quit_on_exit(accepted: bool, suspended: bool, requested: bool) -> bool {
    accepted && !suspended && requested
}

/// The network and applet queues are independent. An applet poll can wait for
/// focus to return, so only inspect the connection and generation afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameStop {
    Disconnect,
    Exit,
    Stale,
}

pub(crate) fn before_present(action: Action, current: impl FnOnce() -> bool) -> Option<FrameStop> {
    match action {
        Action::Exit => Some(FrameStop::Exit),
        Action::Disconnect => Some(FrameStop::Disconnect),
        Action::Continue if !current() => Some(FrameStop::Stale),
        Action::Continue => None,
    }
}

// Keep these bits in sync with the applet event batch in rust/switch/lifecycle.h.
use crate::app_lifecycle::{suspended, BACKGROUND, EXIT, KEEP_STREAM, LIBRARY_APPLET, RESUME};

fn decide(events: u32) -> Action {
    if events & EXIT != 0 {
        Action::Exit
    } else if suspended(events) && events & KEEP_STREAM == 0 {
        Action::Disconnect
    } else {
        // A library applet alone includes our own software keyboard.
        Action::Continue
    }
}

/// The B button cancels startup only. Decoder recovery must release held
/// inputs once and leave B available for gameplay when the picture returns.
#[derive(Default)]
pub(crate) struct VideoGate {
    presented: bool,
    recovering: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InputState {
    Ready,
    Release,
    Wait,
    Cancel,
}

impl VideoGate {
    /// After the first picture, let local menus run through an IDR gap.
    /// Keep gameplay, gesture typing and startup cancellation gated.
    pub(crate) fn recovery_menu(
        &self,
        state: &InputState,
        chord: bool,
        menu_visible: bool,
        gameplay_focus: bool,
    ) -> bool {
        self.recovering
            && *state != InputState::Cancel
            && (chord || (menu_visible && !gameplay_focus))
    }

    pub(crate) fn sample(&mut self, visible: bool, cancel: bool, quit: bool) -> InputState {
        if visible {
            self.presented = true;
            self.recovering = false;
            InputState::Ready
        } else if quit || (!self.presented && cancel) {
            InputState::Cancel
        } else if self.presented && !self.recovering {
            self.recovering = true;
            InputState::Release
        } else {
            InputState::Wait
        }
    }
}

#[cfg(target_os = "horizon")]
extern "C" {
    fn artemis_lifecycle_begin();
    fn artemis_lifecycle_end();
    fn artemis_media_playback(enabled: bool) -> bool;
}

#[cfg(all(test, not(target_os = "horizon")))]
use tests::mock::{artemis_lifecycle_begin, artemis_lifecycle_end, artemis_media_playback};

/// Keep this guard on the UI thread, declared before the stream pad owner.
/// Reverse drop order restores the browser's pad IDs before resynchronization.
#[must_use]
pub(crate) struct Playback(std::marker::PhantomData<std::rc::Rc<()>>);

impl Playback {
    pub(crate) fn begin() -> Self {
        // SAFETY: the caller runs on the UI thread with libnx initialized.
        // Match StreamingView's full lifetime, including startup and input-only
        // streams. The native activity fallback remains available on failure.
        unsafe {
            artemis_lifecycle_begin();
            artemis_media_playback(true);
        }
        Self(std::marker::PhantomData)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        // SAFETY: the guard cannot move to another thread. libnx outlives it.
        unsafe {
            // Restore before any exit-specific early return in the native end
            // hook. Retry one failed restore after releasing the input hooks.
            let restored = artemis_media_playback(false);
            artemis_lifecycle_end();
            if !restored {
                artemis_media_playback(false);
            }
        }
    }
}

#[cfg(target_os = "horizon")]
pub(crate) fn poll() -> Action {
    extern "C" {
        fn artemis_lifecycle_poll() -> u32;
    }
    // SAFETY: called only by the main stream loop while libnx is initialized.
    let events = unsafe { artemis_lifecycle_poll() };
    // A nested poll before presentation can consume the resume event.
    if events & (BACKGROUND | LIBRARY_APPLET | RESUME) != 0 {
        network::interrupt();
    }
    decide(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_only_accounts_for_processing_and_stalls() {
        use std::time::Duration as D;
        for (hz, us) in [(125, 7500), (250, 3500), (500, 1500)] {
            let mut clock = GameplayClock::new(hz);
            assert!(clock.due(D::ZERO));
            assert_eq!(
                clock.input_wait(D::from_micros(500), false),
                D::from_micros(us)
            );
            assert_eq!(clock.input_wait(D::from_millis(80), false), D::ZERO);
        }
    }
    #[test]
    fn gameplay_sampling_caps_real_intervals_without_catch_up() {
        let us = std::time::Duration::from_micros;
        for (hz, gap) in [(125, 8000), (250, 4000), (500, 2000)] {
            let mut clock = GameplayClock::new(hz);
            assert!(clock.due(us(999)));
            assert_eq!(clock.deadline(), Some(us(999 + gap)));
            assert!(!clock.due(us(998 + gap)));
            assert!(clock.due(us(999 + gap)));
            assert!(clock.due(us(100_000)));
            assert!(!clock.due(us(100_001)));
        }
        let mut free = GameplayClock::new(0);
        assert_eq!(free.deadline(), None);
        assert!(free.due(us(0)) && free.due(us(0)));
    }

    #[test]
    fn decoder_prefers_last_allowed_core_without_pinning() {
        assert_eq!(decoder_core(0), None);
        assert_eq!(decoder_core(2), None);
        assert_eq!(decoder_core(0b101), Some((2, 0b101)));
        assert_eq!(decoder_core(0b111), Some((2, 0b111)));
        assert_eq!(decoder_core(u64::MAX), None);
        const { assert!(0x2b < DECODER_PRIORITY && DECODER_PRIORITY < 0x3b) };
    }

    #[test]
    fn local_overlay_stays_interactive_across_missing_video() {
        use InputState::*;
        let mut gate = VideoGate::default();
        let startup = gate.sample(false, false, false);
        assert!(!gate.recovery_menu(&startup, true, false, true));
        assert_eq!(gate.sample(true, false, false), Ready);
        let release = gate.sample(false, false, false);
        assert_eq!(release, Release);
        assert!(gate.recovery_menu(&release, true, false, true));
        let wait = gate.sample(false, false, false);
        assert!(gate.recovery_menu(&wait, false, true, false));
        assert!(!gate.recovery_menu(&wait, false, false, true));
        assert!(!gate.recovery_menu(&wait, false, true, true));
        assert!(!gate.recovery_menu(&Cancel, true, true, false));
        assert_eq!(gate.sample(true, false, false), Ready);
    }

    #[test]
    fn recovery_releases_once_and_held_b_cannot_end_playback() {
        use InputState::*;
        let mut gate = VideoGate::default();
        assert_eq!(gate.sample(false, false, false), Wait);
        assert_eq!(gate.sample(false, true, false), Cancel);
        assert_eq!(gate.sample(true, true, false), Ready);
        assert_eq!(gate.sample(false, true, false), Release);
        assert_eq!(gate.sample(false, true, false), Wait);
        assert_eq!(gate.sample(true, false, false), Ready);
        assert_eq!(gate.sample(false, false, false), Release);
        assert_eq!(gate.sample(false, false, true), Cancel);
    }

    #[cfg(not(target_os = "horizon"))]
    pub(super) mod mock {
        use std::cell::{Cell, RefCell};
        thread_local! {
            pub(super) static FAIL_RESTORE: Cell<bool> = const { Cell::new(false) };
            pub(super) static TRACE: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
        }

        pub(crate) unsafe fn artemis_media_playback(enabled: bool) -> bool {
            TRACE.with_borrow_mut(|trace| {
                trace.push(if enabled { "media on" } else { "media off" })
            });
            enabled || !FAIL_RESTORE.get()
        }

        pub(crate) unsafe fn artemis_lifecycle_begin() {
            TRACE.with_borrow_mut(|trace| trace.push("begin"));
        }
        pub(crate) unsafe fn artemis_lifecycle_end() {
            TRACE.with_borrow_mut(|trace| trace.push("resync"));
        }
    }

    #[cfg(not(target_os = "horizon"))]
    #[test]
    fn browser_resynchronizes_after_stream_pads_even_on_an_early_return() {
        struct Pads;
        impl Drop for Pads {
            fn drop(&mut self) {
                mock::TRACE.with_borrow_mut(|trace| trace.push("restore IDs"));
            }
        }
        fn play(fail: bool) -> Result<(), ()> {
            let _lifecycle = Playback::begin();
            let _pads = Pads;
            if fail {
                return Err(());
            }
            Ok(())
        }
        for fail in [true, false] {
            assert_eq!(play(fail).is_err(), fail);
            mock::TRACE.with_borrow_mut(|trace| {
                assert_eq!(
                    trace.as_slice(),
                    ["begin", "media on", "restore IDs", "media off", "resync"]
                );
                trace.clear();
            });
        }
    }

    #[cfg(not(target_os = "horizon"))]
    #[test]
    fn media_restore_is_bounded_and_precedes_reconnect() {
        mock::FAIL_RESTORE.set(true);
        drop(Playback::begin());
        mock::FAIL_RESTORE.set(false);
        drop(Playback::begin());
        mock::TRACE.with_borrow_mut(|trace| {
            assert_eq!(
                trace.as_slice(),
                [
                    "begin",
                    "media on",
                    "media off",
                    "resync",
                    "media off",
                    "begin",
                    "media on",
                    "media off",
                    "resync",
                ]
            );
            trace.clear();
        });
    }

    #[test]
    fn pending_redraw_rechecks_home_exit_and_stream_liveness_before_submission() {
        // Work starts in the foreground. While rendering an overlay or
        // downloading a frame, a separate callback can also retire the stream.
        assert_eq!(before_present(decide(0), || true), None);
        for current in [true, false] {
            assert_eq!(
                before_present(decide(BACKGROUND | RESUME), || current),
                Some(FrameStop::Disconnect)
            );
            assert_eq!(
                before_present(decide(BACKGROUND | EXIT), || current),
                Some(FrameStop::Exit)
            );
        }
        assert_eq!(before_present(decide(0), || false), Some(FrameStop::Stale));
        assert_eq!(
            before_present(decide(BACKGROUND | KEEP_STREAM), || true),
            None
        );
        assert_eq!(before_present(decide(LIBRARY_APPLET), || true), None);
    }

    #[test]
    fn software_keyboard_does_not_cancel_a_stream() {
        for events in [0, LIBRARY_APPLET] {
            assert_eq!(decide(events), Action::Continue);
        }
    }

    #[test]
    fn home_and_resume_in_one_poll_still_end_the_stream() {
        for events in [
            RESUME,
            LIBRARY_APPLET | RESUME,
            BACKGROUND,
            BACKGROUND | RESUME,
            LIBRARY_APPLET | BACKGROUND | RESUME,
        ] {
            assert_eq!(decide(events), Action::Disconnect);
            assert_eq!(decide(events | KEEP_STREAM), Action::Continue);
        }
    }

    #[test]
    fn exit_during_quit_preserves_intent_but_sleep_and_failed_retirement_never_quit() {
        assert!(quit_on_exit(true, false, true));
        assert!(!quit_on_exit(true, false, false));
        assert!(!quit_on_exit(false, false, true));
        assert!(!quit_on_exit(true, true, true));
        assert!(!quit_on_exit(true, true, false));
    }

    #[test]
    fn process_exit_wins_even_when_focus_loss_handling_is_disabled() {
        for events in 0..32 {
            assert_eq!(decide(events | EXIT), Action::Exit);
        }
    }
}
