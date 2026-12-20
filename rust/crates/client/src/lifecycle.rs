//! libnx dispatches applet hooks on the UI thread. Decide once per drained
//! batch, before sampling controls or submitting a frame. Stopping the session
//! still follows the ordinary release, join and GPU retirement path.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Continue,
    /// A confirmed HOME/sleep transition. Only a connected session for a
    /// confirmed application may also request a host quit.
    Disconnect,
    Exit,
}

// Keep these bits in sync with the applet event batch in rust/switch/main.c.
const EXIT: u32 = 1;
const BACKGROUND: u32 = 2;
const KEEP_STREAM: u32 = 16;

/// First request fresh decoder state and a key frame locally. If no usable
/// frame arrives across three decoder failures, rebuild the transport once.
/// A successful frame resets the error streak, never the restart budget.
#[derive(Default)]
pub(crate) struct Recovery {
    failed_frames: u8,
    restarted: bool,
}

impl Recovery {
    pub(crate) fn resuming(&self) -> bool {
        self.restarted
    }

    pub(crate) fn input_gate(&self) -> VideoGate {
        // A held B belongs to the game, even before the replacement worker
        // has finished RTSP. Teardown already released the old input state.
        VideoGate {
            presented: self.resuming(),
            recovering: self.resuming(),
        }
    }

    pub(crate) fn presented(&mut self) {
        self.failed_frames = 0;
    }

    pub(crate) fn decoder_error(&mut self) -> Result<bool, &'static str> {
        self.failed_frames += 1;
        if self.failed_frames < 3 {
            return Ok(false);
        }
        if self.restarted {
            return Err("Video decoder could not recover");
        }
        self.restarted = true;
        self.failed_frames = 0;
        Ok(true)
    }
}

fn decide(events: u32) -> Action {
    if events & EXIT != 0 {
        Action::Exit
    } else if events & (BACKGROUND | KEEP_STREAM) == BACKGROUND {
        Action::Disconnect
    } else {
        // OutOfFocus includes our own software keyboard. A resume notification
        // alone cannot tell us why the application temporarily lost focus.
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
}

#[cfg(all(test, not(target_os = "horizon")))]
use tests::mock::{artemis_lifecycle_begin, artemis_lifecycle_end};

/// Keep this guard on the UI thread, declared before the stream pad owner.
/// Reverse drop order restores the browser's pad IDs before resynchronization.
#[must_use]
pub(crate) struct Playback(std::marker::PhantomData<std::rc::Rc<()>>);

impl Playback {
    pub(crate) fn begin() -> Self {
        // SAFETY: the caller runs on the UI thread with libnx initialized.
        unsafe { artemis_lifecycle_begin() };
        Self(std::marker::PhantomData)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        // SAFETY: the guard cannot move to another thread. libnx outlives it.
        unsafe { artemis_lifecycle_end() }
    }
}

#[cfg(target_os = "horizon")]
pub(crate) fn poll() -> Action {
    extern "C" {
        fn artemis_lifecycle_poll() -> u32;
    }
    // SAFETY: called only by the main stream loop while libnx is initialized.
    decide(unsafe { artemis_lifecycle_poll() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_restarts_once_after_consecutive_local_recoveries() {
        let mut recovery = Recovery::default();
        assert!(!recovery.resuming());
        assert_eq!(
            recovery.input_gate().sample(false, true, false),
            InputState::Cancel
        );
        for _ in 0..2 {
            assert_eq!(recovery.decoder_error(), Ok(false));
        }
        recovery.presented();
        assert_eq!(recovery.decoder_error(), Ok(false));
        assert_eq!(recovery.decoder_error(), Ok(false));
        assert_eq!(recovery.decoder_error(), Ok(true));
        assert!(recovery.resuming());
        let mut gate = recovery.input_gate();
        assert_eq!(gate.sample(false, true, false), InputState::Wait);
        assert_eq!(gate.sample(false, true, true), InputState::Cancel);
        assert_eq!(gate.sample(true, true, false), InputState::Ready);
        recovery.presented();
        assert_eq!(recovery.decoder_error(), Ok(false));
        assert_eq!(recovery.decoder_error(), Ok(false));
        assert!(recovery.decoder_error().is_err());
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
        use std::cell::RefCell;
        thread_local! {
            pub(super) static TRACE: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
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
                assert_eq!(trace.as_slice(), ["begin", "restore IDs", "resync"]);
                trace.clear();
            });
        }
    }

    const LIBRARY_APPLET: u32 = 4;
    const RESUME: u32 = 8;

    #[test]
    fn software_keyboard_does_not_cancel_a_stream() {
        for events in [0, LIBRARY_APPLET, RESUME, LIBRARY_APPLET | RESUME] {
            assert_eq!(decide(events), Action::Continue);
        }
    }

    #[test]
    fn home_and_resume_in_one_poll_still_end_the_stream() {
        for events in [
            BACKGROUND,
            BACKGROUND | RESUME,
            LIBRARY_APPLET | BACKGROUND | RESUME,
        ] {
            assert_eq!(decide(events), Action::Disconnect);
            assert_eq!(decide(events | KEEP_STREAM), Action::Continue);
        }
    }

    #[test]
    fn process_exit_wins_even_when_focus_loss_handling_is_disabled() {
        for events in 0..32 {
            assert_eq!(decide(events | EXIT), Action::Exit);
        }
    }
}
