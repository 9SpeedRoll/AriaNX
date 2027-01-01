//! The applet thread owns lifecycle transitions. Worker callbacks only
//! request cancellation. Their owning scopes still join and retire resources.
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    Mutex,
};

// Native event bits in switch/lifecycle.h.
pub(crate) const EXIT: u32 = 1;
pub(crate) const BACKGROUND: u32 = 2;
pub(crate) const LIBRARY_APPLET: u32 = 4;
pub(crate) const RESUME: u32 = 8;
pub(crate) const KEEP_STREAM: u32 = 16;

// libnx has only twelve process-wide TLS keys. There is one applet thread
// per process, so store its state once. Only that thread changes the flags.
// Ordinary event polls never need the cancellation lock.
#[derive(Default)]
struct Lifecycle {
    generation: AtomicU64,
    wake: AtomicBool,
    destroyed: AtomicBool,
    pending: Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    link: Option<crate::pair::Link>,
    stop: Option<Box<dyn FnOnce() + Send>>,
}

fn with_app<T>(f: impl FnOnce(&Lifecycle) -> T) -> T {
    #[cfg(not(test))]
    {
        static APP: std::sync::LazyLock<Lifecycle> = std::sync::LazyLock::new(Lifecycle::default);
        f(&APP)
    }
    #[cfg(test)]
    {
        // Each host test simulates an independent applet.
        thread_local! { static APP: Lifecycle = Lifecycle::default(); }
        APP.with(f)
    }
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
    with_app(|app| {
        if suspend && !app.destroyed.load(Relaxed) {
            app.generation.fetch_add(1, Relaxed);
            if events & KEEP_STREAM == 0 {
                app.wake.store(true, Relaxed);
            }
        }
        if events & EXIT != 0 {
            app.destroyed.store(true, Relaxed);
        }
        if app.destroyed.load(Relaxed) || (suspend && events & KEEP_STREAM == 0) {
            // Cancellation can re-enter the event pump. Release the lock first.
            let pending = std::mem::take(&mut *app.pending.lock().unwrap());
            if let Some(link) = pending.link {
                link.invalidate();
            }
            if let Some(request) = pending.stop {
                request();
            }
        }
    });
    suspend
}

pub(crate) fn watch_link(link: &crate::pair::Link) {
    with_app(|app| app.pending.lock().unwrap().link = Some(link.clone()));
}

pub(crate) fn generation() -> u64 {
    with_app(|app| app.generation.load(Relaxed))
}

pub(crate) fn wake_pending() -> bool {
    with_app(|app| app.wake.load(Relaxed))
}

/// Only the root browser consumes wake. Subpages can observe it without
/// losing the need to revalidate the previous host.
pub(crate) fn take_wake() -> bool {
    with_app(|app| !app.destroyed.load(Relaxed) && app.wake.swap(false, Relaxed))
}

#[cfg(any(test, feature = "switch-media"))]
#[must_use]
pub(crate) struct Registration(std::marker::PhantomData<std::rc::Rc<()>>);

#[cfg(any(test, feature = "switch-media"))]
pub(crate) fn on_stop(request: impl FnOnce() + Send + 'static) -> Registration {
    let request = Box::new(request);
    with_app(|app| {
        let mut pending = app.pending.lock().unwrap();
        assert!(pending.stop.is_none());
        pending.stop = Some(request);
    });
    Registration(std::marker::PhantomData)
}

#[cfg(any(test, feature = "switch-media"))]
impl Drop for Registration {
    fn drop(&mut self) {
        drop(with_app(|app| app.pending.lock().unwrap().stop.take()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::AtomicUsize, Arc};

    #[test]
    fn stop_can_reenter_the_message_pump() {
        let _guard = on_stop(|| {
            with_app(|app| assert!(app.pending.try_lock().is_ok()));
            assert!(artemis_lifecycle_notify(RESUME));
        });
        assert!(artemis_lifecycle_notify(BACKGROUND));
        assert_eq!(generation(), 2);
        assert!(take_wake());
    }

    #[test]
    fn nested_polls_stop_once_and_only_root_consumes_wake() {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let _guard = on_stop(move || {
            count.fetch_add(1, Relaxed);
        });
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
            assert_eq!(calls.load(Relaxed), 1);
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

    fn reset_applet() {
        with_app(|app| {
            app.generation.store(0, Relaxed);
            app.wake.store(false, Relaxed);
            app.destroyed.store(false, Relaxed);
            *app.pending.lock().unwrap() = Pending::default();
        });
    }

    #[test]
    fn destroy_wins_at_every_stage_and_old_callbacks_cannot_touch_next_session() {
        for stage in 0..=3 {
            reset_applet();
            drop(on_stop(|| panic!("retired worker")));
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let _guard = on_stop(move || {
                count.fetch_add(1, Relaxed);
            });
            let mut events = vec![LIBRARY_APPLET, BACKGROUND, RESUME];
            events.insert(stage, EXIT);
            for event in events {
                artemis_lifecycle_notify(event);
            }
            assert_eq!(calls.load(Relaxed), 1);
            assert!(!take_wake());
        }
        reset_applet();
    }
}
