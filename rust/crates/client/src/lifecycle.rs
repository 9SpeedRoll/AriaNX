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
