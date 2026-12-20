//! libnx dispatches applet hooks on the UI thread. Decide once per drained
//! batch, before sampling controls or submitting a frame. Stopping the session
//! still follows the ordinary release, join and GPU retirement path.

pub(crate) mod network;

pub(crate) struct GameplayClock {
    interval: std::time::Duration,
    next: std::time::Duration,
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
        }
    }

    pub(crate) fn due(&mut self, now: std::time::Duration) -> bool {
        if now < self.next {
            return false;
        }
        // Rebase after a stall. Never replay missed HID reads.
        self.next = now.saturating_add(self.interval);
        true
    }

    pub(crate) fn deadline(&self) -> Option<std::time::Duration> {
        (!self.interval.is_zero()).then_some(self.next)
    }
}

// Smaller numbers run first on Horizon. Keep the browser / HID thread
// (0x20) and audren service (0x2b) ahead of video, even during a burst.
const DECODER_PRIORITY: i32 = 0x2c;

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
    /// A confirmed HOME/sleep transition. Only a connected session for a
    /// confirmed application may also request a host quit.
    Disconnect,
    Exit,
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

// Keep these bits in sync with the applet event batch in rust/switch/main.c.
const EXIT: u32 = 1;
const BACKGROUND: u32 = 2;
const LIBRARY_APPLET: u32 = 4;
const RESUME: u32 = 8;
const KEEP_STREAM: u32 = 16;

#[cfg(any(feature = "switch-media", feature = "native-loopback-decode"))]
type DecodeStep = std::ops::ControlFlow<(), Option<artemis_playback::telemetry::ScheduledFrame>>;

/// The C++ decoder requests a restart on the first failed decode. Don't
/// spin through reconnects when even the replacement can't show a frame.
#[derive(Default)]
pub(crate) struct Recovery {
    restarting: bool,
    retried_locally: bool,
}

impl Recovery {
    pub(crate) fn resuming(&self) -> bool {
        self.restarting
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
        *self = Self::default();
    }

    // A failed hardware download is not a negative codec result. Keep
    // the transport alive for the player's software fallback first.
    pub(crate) fn surface_error(&mut self) -> Result<bool, &'static str> {
        if self.retried_locally {
            return self.decoder_error();
        }
        self.retried_locally = true;
        Ok(false)
    }

    fn decoder_error(&mut self) -> Result<bool, &'static str> {
        if !self.restarting {
            self.restarting = true;
            self.retried_locally = false;
            return Ok(true);
        }
        // Player::fail invalidates the failed generation and requests a
        // software decoder on the next key frame. Give it one attempt.
        if self.retried_locally {
            Err("Video decoder could not recover")
        } else {
            self.retried_locally = true;
            Ok(false)
        }
    }

    #[cfg(any(feature = "switch-media", feature = "native-loopback-decode"))]
    pub(crate) fn decode<E>(
        &mut self,
        result: Result<Option<artemis_playback::telemetry::ScheduledFrame>, E>,
    ) -> Result<DecodeStep, &'static str> {
        use std::ops::ControlFlow::{Break, Continue};
        match result {
            Ok(next) => Ok(Continue(next)),
            Err(_) if self.decoder_error()? => Ok(Break(())),
            Err(_) => Ok(Continue(None)),
        }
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
    fn first_decode_error_requests_restart_and_a_fresh_frame_rearms_it() {
        let mut recovery = Recovery::default();
        assert!(!recovery.resuming());
        assert_eq!(
            recovery.input_gate().sample(false, true, false),
            InputState::Cancel
        );
        assert_eq!(recovery.decoder_error(), Ok(true));
        assert!(recovery.resuming());
        let mut gate = recovery.input_gate();
        assert_eq!(gate.sample(false, true, false), InputState::Wait);
        assert_eq!(gate.sample(false, true, true), InputState::Cancel);
        assert_eq!(gate.sample(true, true, false), InputState::Ready);
        recovery.presented();
        assert!(!recovery.resuming());
        assert_eq!(recovery.decoder_error(), Ok(true));
        assert_eq!(recovery.decoder_error(), Ok(false));
        assert!(recovery.decoder_error().is_err());
    }

    #[test]
    #[cfg(feature = "native-loopback-decode")]
    fn failed_ffmpeg_packet_breaks_immediately_then_bounds_an_unusable_replacement() {
        use artemis_playback::{channel, Options, Player, Renderer};
        use artemis_stream::{
            DecodeResult, DecodeUnit, Fragment, VideoFormat, VideoRenderer, H264,
        };
        use std::ops::ControlFlow::{Break, Continue};

        fn setup() -> (Renderer, Player) {
            let (tx, rx) = channel(2).unwrap();
            assert_eq!(
                tx.setup(VideoFormat {
                    format: H264,
                    width: 32,
                    height: 24,
                    fps: 5
                }),
                0
            );
            tx.start();
            (
                tx,
                Player::new(
                    rx,
                    Options {
                        threads: 1,
                        ..Default::default()
                    },
                ),
            )
        }
        let submit = |tx: &Renderer, number, idr| {
            tx.submit(DecodeUnit {
                number,
                idr,
                host_latency_tenths_ms: 0,
                receive_us: 0,
                enqueue_us: 0,
                presentation_us: 0,
                rtp_timestamp: 0,
                hdr: false,
                color_space: 0,
                fragments: &[Fragment {
                    kind: 0,
                    bytes: b"invalid",
                }],
            })
        };

        let mut recovery = Recovery::default();
        let (tx, mut player) = setup();
        assert!(matches!(
            recovery.decode(player.pump_scheduled()),
            Ok(Continue(None))
        ));
        assert!(matches!(submit(&tx, 1, true), DecodeResult::Ok));
        assert!(matches!(
            recovery.decode(player.pump_scheduled()),
            Ok(Break(()))
        ));
        assert!(!player.is_live());
        tx.stop();
        tx.cleanup();
        drop(player);

        let (tx, mut replacement) = setup();
        assert!(matches!(submit(&tx, 1, true), DecodeResult::Ok));
        assert!(matches!(
            recovery.decode(replacement.pump_scheduled()),
            Ok(Continue(None))
        ));
        assert!(matches!(submit(&tx, 2, false), DecodeResult::NeedIdr));
        assert!(matches!(submit(&tx, 3, true), DecodeResult::Ok));
        assert!(recovery.decode(replacement.pump_scheduled()).is_err());
        assert!(!replacement.is_live());
    }

    #[test]
    fn failed_download_retries_locally_before_a_transport_restart() {
        let mut recovery = Recovery::default();
        assert_eq!(recovery.surface_error(), Ok(false));
        assert!(!recovery.resuming());
        assert_eq!(recovery.surface_error(), Ok(true));
        assert!(recovery.resuming());
        assert_eq!(recovery.surface_error(), Ok(false));
        assert!(recovery.surface_error().is_err());
        recovery.presented();
        assert_eq!(recovery.surface_error(), Ok(false));
        assert_eq!(recovery.decoder_error(), Ok(true));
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
        assert_eq!(
            before_present(decide(LIBRARY_APPLET | RESUME), || true),
            None
        );
    }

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
