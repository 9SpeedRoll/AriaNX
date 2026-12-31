//! The applet thread owns lifecycle transitions. Worker callbacks only
//! request cancellation. Their owning scopes still join and retire resources.
use std::cell::{Cell, RefCell};

// Native event bits in switch/lifecycle.h.
pub(crate) const EXIT: u32 = 1;
pub(crate) const BACKGROUND: u32 = 2;
pub(crate) const LIBRARY_APPLET: u32 = 4;
pub(crate) const RESUME: u32 = 8;
pub(crate) const KEEP_STREAM: u32 = 16;

#[derive(Clone, Copy, Default)]
struct State {
    generation: u64,
    wake: bool,
    destroyed: bool,
}

thread_local! {
    static APP: Cell<State> = Cell::new(State::default());
    // All browser jobs started on a link share its one-way invalidation.
    static LINK: Cell<Option<crate::pair::Link>> = const { Cell::new(None) };
    static STOP: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

// SuspendHomeSleepNotify suspends only for HOME or sleep. A library
// applet alone changes focus. Resume in the same batch is still a wake.
pub(crate) fn suspended(events: u32) -> bool {
    events & (BACKGROUND | RESUME) != 0
}

/// Called by the message pump after dispatch, before waiting for foreground.
/// Return the classification to nested native polls as well.
#[no_mangle]
pub extern "C" fn artemis_lifecycle_notify(events: u32) -> bool {
    let suspend = suspended(events);
    let mut state = APP.get();
    if suspend && !state.destroyed {
        state.generation = state.generation.wrapping_add(1);
        // A diagnostic keep-stream session has no browser handoff. Never
        // let its old wake turn a later explicit Quit into a disconnect.
        state.wake |= events & KEEP_STREAM == 0;
    }
    state.destroyed |= events & EXIT != 0;
    APP.set(state);
    if state.destroyed || (suspend && events & KEEP_STREAM == 0) {
        if let Some(link) = LINK.take() {
            link.invalidate();
        }
        let request = STOP.take();
        if let Some(request) = request {
            request();
        }
    }
    suspend
}

pub(crate) fn watch_link(link: &crate::pair::Link) {
    LINK.set(Some(link.clone()));
}

pub(crate) fn generation() -> u64 {
    APP.get().generation
}

pub(crate) fn wake_pending() -> bool {
    APP.get().wake
}

/// Only the root browser consumes wake. Subpages can observe it without
/// losing the need to revalidate the previous host.
pub(crate) fn take_wake() -> bool {
    let mut state = APP.get();
    if state.destroyed || !state.wake {
        return false;
    }
    state.wake = false;
    APP.set(state);
    true
}

#[cfg(any(test, feature = "switch-media"))]
#[must_use]
pub(crate) struct Registration(std::marker::PhantomData<std::rc::Rc<()>>);

#[cfg(any(test, feature = "switch-media"))]
pub(crate) fn on_stop(request: impl FnOnce() + 'static) -> Registration {
    STOP.with(|slot| {
        let mut slot = slot.borrow_mut();
        assert!(slot.is_none());
        *slot = Some(Box::new(request));
    });
    Registration(std::marker::PhantomData)
}

#[cfg(any(test, feature = "switch-media"))]
impl Drop for Registration {
    fn drop(&mut self) {
        STOP.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn nested_polls_stop_once_and_only_root_consumes_wake() {
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        let _guard = on_stop(move || count.set(count.get() + 1));
        assert!(!artemis_lifecycle_notify(LIBRARY_APPLET));
        assert!(!wake_pending());
        let before = generation();
        for (i, event) in [
            BACKGROUND,
            BACKGROUND | LIBRARY_APPLET,
            RESUME,
            BACKGROUND | RESUME,
        ]
        .into_iter()
        .enumerate()
        {
            assert!(artemis_lifecycle_notify(event));
            assert!(wake_pending());
            assert_eq!(generation(), before + i as u64 + 1);
            assert_eq!(calls.get(), 1);
        }
        assert!(take_wake());
        assert!(!take_wake());
        artemis_lifecycle_notify(RESUME);
        assert_eq!(generation(), before + 5);
        assert!(take_wake());
    }

    #[test]
    fn kept_session_does_not_leave_a_wake_or_override_a_later_quit() {
        let _guard = on_stop(|| panic!("kept session was stopped"));
        assert!(artemis_lifecycle_notify(
            KEEP_STREAM | RESUME | LIBRARY_APPLET
        ));
        assert!(!take_wake());
        assert!(!wake_pending());
    }

    #[test]
    fn destroy_wins_at_every_stage_and_old_callbacks_cannot_touch_next_session() {
        for stage in 0..=3 {
            APP.set(State::default());
            drop(on_stop(|| panic!("retired worker")));
            let calls = Rc::new(Cell::new(0));
            let count = calls.clone();
            let _guard = on_stop(move || count.set(count.get() + 1));
            let mut events = vec![LIBRARY_APPLET, BACKGROUND, RESUME];
            events.insert(stage, EXIT);
            for event in events {
                artemis_lifecycle_notify(event);
            }
            assert_eq!(calls.get(), 1);
            assert!(!take_wake());
        }
        APP.set(State::default());
    }
}
