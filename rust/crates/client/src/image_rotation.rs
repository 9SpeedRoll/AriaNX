//! Notice when only two of the three swapchain images are in use and ask for
//! one retained redraw, which brings in the third. Integer comparisons on
//! successful fresh submissions only. No clock reads, GPU queries or IPC.
//! Only for streams that match the refresh rate. Slower ones have spare
//! refreshes to catch up.

/// One second of strict two-image alternation at 60 fps.
const STREAK: u8 = 60;
const COOLDOWN_US: u64 = 10_000_000;
/// Give up on this renderer if redraws never bring in the third image.
const ATTEMPTS: u8 = 3;

/// Bound the startup probe by time as well as successful reservations. The
/// arm only starts observing at the first present, so a long wait before the
/// first picture does not expire it.
const STARTUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// One bounded attempt sequence per new triple-buffered renderer. Inspect
/// presented images, never just an acquired image that might not be
/// submitted. Alignment does not suppress this arm; the arm hands back to the
/// normal aligned schedule when it finishes, fails or is cancelled.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub(crate) struct Startup {
    last: [Option<u8>; 2],
    /// The setting requested startup reservations for this stream.
    pub(crate) requested: bool,
    /// The startup arm actually observed a picture and could reserve.
    pub(crate) effective: bool,
    /// Reserve calls, including a call that found no image available.
    pub(crate) attempted: u8,
    /// Successful reservations recorded in `attempts`.
    pub(crate) requests: u8,
    pub(crate) rotating: bool,
    pub(crate) stopped: bool,
    /// Control returned to the normal game/renderer policy.
    pub(crate) alignment_handoff: bool,
    /// Why the arm is active, suppressed or finished.
    pub(crate) reason: &'static str,
    /// Presented image, requested image, nanoseconds since Present returned.
    pub(crate) attempts: [Option<(u8, u8, u64)>; 8],
    #[serde(skip)]
    started: Option<std::time::Instant>,
}

impl Default for Startup {
    fn default() -> Self {
        Self::new(true)
    }
}

impl Startup {
    pub(crate) fn new(requested: bool) -> Self {
        Self {
            last: [None, None],
            requested,
            effective: false,
            attempted: 0,
            requests: 0,
            rotating: false,
            stopped: !requested,
            alignment_handoff: false,
            reason: if requested { "active" } else { "disabled" },
            attempts: [None; 8],
            started: None,
        }
    }

    /// A new renderer starts a fresh, bounded startup arm.
    pub(crate) fn renderer_opened(&mut self) {
        *self = Self::new(self.requested);
    }

    /// The setting still controls explicit opt-out. Alignment is now allowed
    /// during the bounded startup arm, so it is deliberately not a gate here.
    pub(crate) fn eligible(&self, _aligning: bool, in_place: bool, _version: Option<&str>) -> bool {
        self.active() && !in_place
    }

    pub(crate) fn active(&self) -> bool {
        self.requested && !self.stopped
    }

    /// Hand control back if startup itself stalls before its attempts finish.
    pub(crate) fn expire(&mut self, now: std::time::Instant) {
        if self.active()
            && self
                .started
                .is_some_and(|started| now.saturating_duration_since(started) > STARTUP_TIMEOUT)
        {
            self.stop("timeout");
        }
    }

    /// Cancel without touching renderer ownership or fence state.
    pub(crate) fn cancel(&mut self, reason: &'static str) {
        if self.active() {
            self.stop(reason);
        }
    }

    fn stop(&mut self, reason: &'static str) {
        self.stopped = true;
        self.reason = reason;
        if self.requested {
            self.alignment_handoff = true;
        }
    }

    #[cfg(test)]
    pub(crate) fn after_present<E>(
        &mut self,
        image: Option<u8>,
        reserve: impl FnOnce() -> Result<Option<(u8, u64)>, E>,
    ) -> Result<(), E> {
        self.after_present_at(image, std::time::Instant::now(), reserve)
    }

    pub(crate) fn after_present_at<E>(
        &mut self,
        image: Option<u8>,
        now: std::time::Instant,
        reserve: impl FnOnce() -> Result<Option<(u8, u64)>, E>,
    ) -> Result<(), E> {
        if !self.active() {
            return Ok(());
        }
        let started = *self.started.get_or_insert(now);
        if now.saturating_duration_since(started) > STARTUP_TIMEOUT {
            self.stop("timeout");
            return Ok(());
        }
        let Some(slot @ 0..=2) = image else {
            self.stop("invalid_image");
            return Ok(());
        };
        let [a, b] = self.last;
        self.rotating = matches!((a,b), (Some(x),Some(y)) if x != y && x != slot && y != slot);
        self.last = [b, Some(slot)];
        if self.rotating {
            self.stop("three_images");
            return Ok(());
        }
        if self.requests as usize >= self.attempts.len() {
            self.stop("attempt_limit");
            return Ok(());
        }
        let previous = self.stopped;
        self.stopped = true;
        self.attempted = self.attempted.saturating_add(1);
        match reserve() {
            Err(error) => {
                self.stop("reservation_failed");
                Err(error)
            }
            Ok(None) => {
                self.stop("reservation_unavailable");
                Ok(())
            }
            Ok(Some((next, ns))) => {
                self.effective = true;
                self.attempts[self.requests as usize] = Some((slot, next, ns));
                self.requests += 1;
                self.stopped = previous;
                if self.requests as usize >= self.attempts.len() {
                    self.stop("attempt_limit");
                }
                Ok(())
            }
        }
    }
}

#[derive(Default)]
pub struct ImageRotation {
    /// Frame, image and selection time of the last fresh submission.
    last: Option<(i32, u8, u64)>,
    before: Option<u8>,
    streak: u8,
    failed: u8,
    last_redraw_us: Option<u64>,
    redraws: u32,
}

impl ImageRotation {
    /// Forget the pattern after a pause, menu or missing reply. Keep the
    /// cooldown, so a flickering condition cannot cause a burst of redraws.
    pub fn interrupt(&mut self) {
        self.last = None;
        self.before = None;
        self.streak = 0;
    }

    /// A new swapchain starts with its own images and attempts.
    pub fn renderer_opened(&mut self) {
        self.interrupt();
        self.failed = 0;
        self.last_redraw_us = None;
    }

    pub fn redraws(&self) -> u32 {
        self.redraws
    }

    /// Once per successful fresh submission.
    pub fn observe(&mut self, frame: i32, image: u8, selected_us: u64) {
        let follows = self
            .last
            .is_some_and(|(f, _, _)| f.checked_add(1) == Some(frame));
        if !follows {
            self.interrupt();
        }
        let previous = self.last.map(|(_, image, _)| image);
        if previous.is_some_and(|p| p != image) && self.before.is_none_or(|b| b == image) {
            self.streak = self.streak.saturating_add(1);
        } else {
            // Three different images in a row is the state we want.
            if previous.is_some_and(|p| p != image) {
                self.failed = 0;
            }
            self.streak = 0;
        }
        self.before = previous;
        self.last = Some((frame, image, selected_us));
    }

    /// Ask before submitting a selected fresh picture. Only a steady cadence
    /// qualifies, so a hitch or a catch-up burst never gets an extra draw.
    pub fn due(&self, frame: i32, selected_us: u64) -> bool {
        self.streak >= STREAK
            && self.failed < ATTEMPTS
            && self.last.is_some_and(|(f, _, at)| {
                f.checked_add(1) == Some(frame)
                    && (8_000..=25_000).contains(&selected_us.saturating_sub(at))
            })
            && self
                .last_redraw_us
                .is_none_or(|at| selected_us.saturating_sub(at) >= COOLDOWN_US)
    }

    /// The retained picture was submitted. The next fresh image is judged
    /// from scratch, because the redraw itself consumed one.
    pub fn redrawn(&mut self, selected_us: u64) {
        self.interrupt();
        self.failed = self.failed.saturating_add(1);
        self.last_redraw_us = Some(selected_us);
        self.redraws = self.redraws.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligned_startup_allows_probe_and_stops_after_three_presentations() {
        let mut startup = Startup::new(true);
        for version in [
            None,
            Some("2.0.0-beta.3"),
            Some("2.0.0-alpha.38"),
            Some("2.0.0"),
        ] {
            assert!(startup.eligible(true, false, version));
            assert!(startup.eligible(false, false, version));
        }
        assert!(!startup.eligible(true, true, None));
        assert!(!startup.eligible(false, true, None));
        for slot in 0..3 {
            assert!(startup.eligible(true, false, None));
            startup
                .after_present(Some(slot), || Ok::<_, ()>(Some((slot + 1, 4_000))))
                .unwrap();
        }
        assert!(startup.rotating && startup.stopped);
        assert!(startup.requested && startup.effective);
        assert!(startup.alignment_handoff);
        assert_eq!(startup.reason, "three_images");
        assert_eq!(startup.attempted, 2);
        assert_eq!(startup.requests, 2);
        assert!(!startup.eligible(true, false, None));
        assert!(!startup.eligible(false, false, None));
    }

    #[test]
    fn explicit_off_disables_startup_reservation_and_is_recorded() {
        let mut startup = Startup::new(false);
        assert!(!startup.requested && !startup.effective);
        assert!(startup.stopped && !startup.alignment_handoff);
        assert_eq!(startup.reason, "disabled");
        assert!(!startup.eligible(false, false, None));
        assert!(!startup.eligible(true, false, None));
        let called = std::cell::Cell::new(false);
        startup
            .after_present(Some(0), || {
                called.set(true);
                Ok::<_, ()>(Some((1, 1_000)))
            })
            .unwrap();
        assert!(!called.get());
        assert_eq!((startup.attempted, startup.requests), (0, 0));
    }

    #[test]
    fn alignment_does_not_change_the_enabled_startup_arm() {
        for aligning in [false, true] {
            let mut startup = Startup::new(true);
            assert!(startup.eligible(aligning, false, None));
            startup
                .after_present(Some(0), || Ok::<_, ()>(Some((1, 5_000))))
                .unwrap();
            assert!(startup.effective && startup.active());
            assert_eq!((startup.attempted, startup.requests), (1, 1));
        }
    }

    #[test]
    fn interrupted_startup_hands_back_without_rearming() {
        let mut startup = Startup::new(true);
        startup
            .after_present(Some(0), || Ok::<_, ()>(Some((1, 5_000))))
            .unwrap();
        startup.cancel("menu");
        assert!(startup.stopped && startup.alignment_handoff);
        assert!(startup.requested && startup.effective);
        assert_eq!(startup.reason, "menu");
        let called = std::cell::Cell::new(false);
        startup
            .after_present(Some(1), || {
                called.set(true);
                Ok::<_, ()>(Some((2, 5_000)))
            })
            .unwrap();
        assert!(!called.get());
        assert_eq!(startup.requests, 1);
    }

    #[test]
    fn timeout_hands_back_and_stops_before_reserving() {
        let mut startup = Startup::new(true);
        let start = std::time::Instant::now();
        startup
            .after_present_at(Some(0), start, || Ok::<_, ()>(Some((1, 5_000))))
            .unwrap();
        let late = start + STARTUP_TIMEOUT + std::time::Duration::from_millis(1);
        let called = std::cell::Cell::new(false);
        startup
            .after_present_at(Some(1), late, || {
                called.set(true);
                Ok::<_, ()>(Some((2, 5_000)))
            })
            .unwrap();
        assert!(!called.get());
        assert!(startup.stopped && startup.alignment_handoff);
        assert_eq!(startup.reason, "timeout");
        assert_eq!((startup.attempted, startup.requests), (1, 1));
        let mut waiting = Startup::new(true);
        waiting
            .after_present_at(Some(0), start, || Ok::<_, ()>(Some((1, 5_000))))
            .unwrap();
        waiting.expire(late);
        assert!(waiting.stopped && waiting.reason == "timeout");
    }

    #[test]
    fn startup_hands_back_on_three_presented_images_and_never_rearms() {
        let mut s = Startup::default();
        for image in [0, 1, 0, 2, 0, 1] {
            s.after_present(Some(image), || Ok::<_, ()>(Some((2, 9_000))))
                .unwrap();
        }
        assert!(s.rotating && s.stopped && s.alignment_handoff);
        assert_eq!(s.reason, "three_images");
        assert_eq!(s.requests, 3);
        assert_eq!(s.attempts[1], Some((1, 2, 9_000)));
        let mut reopened = Startup::default();
        for image in [0, 1, 2] {
            reopened
                .after_present(Some(image), || Ok::<_, ()>(Some((2, 10_000))))
                .unwrap();
        }
        assert_eq!(reopened.requests, 2);
        assert!(reopened.rotating);
    }

    #[test]
    fn renderer_recreation_resets_attempts_and_rotation_but_keeps_policy() {
        let mut s = Startup::new(true);
        for image in (0..90).map(|i| i % 2) {
            s.after_present(Some(image), || Ok::<_, ()>(Some((1, 12_000))))
                .unwrap();
        }
        assert_eq!(s.requests, 8);
        assert!(s.stopped && s.alignment_handoff);
        assert_eq!(s.reason, "attempt_limit");
        s.renderer_opened();
        assert!(s.requested && s.active() && !s.effective && !s.rotating);
        assert_eq!((s.attempted, s.requests), (0, 0));
        assert_eq!(s.reason, "active");
        assert!(s.attempts.iter().all(Option::is_none));
        for image in [0, 1, 2] {
            s.after_present(Some(image), || Ok::<_, ()>(Some((2, 10_000))))
                .unwrap();
        }
        assert!(s.rotating && s.stopped && s.effective);
        assert_eq!(s.requests, 2);
        let mut off = Startup::new(false);
        off.renderer_opened();
        assert!(!off.requested && off.stopped && off.reason == "disabled");
    }

    #[test]
    fn failed_reservation_and_invalid_images_hand_back_cleanly() {
        let mut unavailable = Startup::new(true);
        unavailable
            .after_present(Some(0), || Ok::<_, ()>(None))
            .unwrap();
        assert!(unavailable.stopped && unavailable.alignment_handoff);
        assert!(!unavailable.effective);
        assert_eq!(unavailable.reason, "reservation_unavailable");
        assert_eq!((unavailable.attempted, unavailable.requests), (1, 0));
        let mut failed = Startup::new(true);
        assert_eq!(
            failed.after_present(Some(0), || Err::<Option<(u8, u64)>, _>("device")),
            Err("device")
        );
        assert!(failed.stopped && failed.alignment_handoff);
        assert!(!failed.effective);
        assert_eq!(failed.reason, "reservation_failed");
        assert_eq!((failed.attempted, failed.requests), (1, 0));
        for image in [None, Some(3)] {
            let mut invalid = Startup::new(true);
            invalid
                .after_present(image, || -> Result<Option<(u8, u64)>, ()> { panic!() })
                .unwrap();
            assert!(invalid.stopped && invalid.alignment_handoff);
            assert!(!invalid.effective);
            assert_eq!(invalid.reason, "invalid_image");
            assert_eq!((invalid.attempted, invalid.requests), (0, 0));
        }
    }

    #[test]
    fn timeout_does_not_expire_before_the_first_present() {
        let mut startup = Startup::new(true);
        let start = std::time::Instant::now();
        let late = start + STARTUP_TIMEOUT + std::time::Duration::from_millis(1);
        startup.expire(late);
        assert!(startup.active() && !startup.effective);
        startup
            .after_present_at(Some(0), late, || Ok::<_, ()>(Some((1, 5_000))))
            .unwrap();
        assert!(startup.effective);
        assert_eq!(startup.requests, 1);
    }

    #[test]
    fn telemetry_records_disabled_failure_and_alignment_handoff() {
        let off = serde_json::to_value(Startup::new(false)).unwrap();
        assert_eq!(off["requested"], false);
        assert_eq!(off["effective"], false);
        assert_eq!(off["reason"], "disabled");
        assert_eq!(off["attempted"], 0);
        assert_eq!(off["requests"], 0);
        assert_eq!(off["alignment_handoff"], false);

        let mut failed = Startup::new(true);
        failed.after_present(Some(0), || Ok::<_, ()>(None)).unwrap();
        let failed = serde_json::to_value(failed).unwrap();
        assert_eq!(failed["requested"], true);
        assert_eq!(failed["effective"], false);
        assert_eq!(failed["attempted"], 1);
        assert_eq!(failed["requests"], 0);
        assert_eq!(failed["reason"], "reservation_unavailable");
        assert_eq!(failed["alignment_handoff"], true);

        let mut rotating = Startup::new(true);
        for slot in 0..3 {
            rotating
                .after_present(Some(slot), || Ok::<_, ()>(Some((slot + 1, 4_000))))
                .unwrap();
        }
        let rotating = serde_json::to_value(rotating).unwrap();
        assert_eq!(rotating["effective"], true);
        assert_eq!(rotating["reason"], "three_images");
        assert_eq!(rotating["alignment_handoff"], true);
    }

    #[test]
    fn bounded_requests_and_benign_ineligibility_are_distinct_from_device_errors() {
        let mut s = Startup::default();
        for image in (0..90).map(|i| i % 2) {
            s.after_present(Some(image), || Ok::<_, ()>(Some((1, 12_000))))
                .unwrap();
        }
        assert_eq!(s.requests, 8);
        assert!(s.stopped && !s.rotating);
        for slot in [None, Some(3), Some(0)] {
            let mut s = Startup::default();
            s.after_present(slot, || Ok::<_, ()>(None)).unwrap();
            assert!(s.stopped);
            s.after_present(Some(1), || -> Result<_, ()> { panic!() })
                .unwrap();
        }
        assert_eq!(
            Startup::default().after_present(Some(0), || Err("device")),
            Err("device")
        );
    }

    /// Feed `count` frames and return the frames that asked for a redraw.
    fn run(
        r: &mut ImageRotation,
        start: i32,
        count: i32,
        mut image: impl FnMut(i32, usize) -> u8,
    ) -> Vec<i32> {
        let mut asked = vec![];
        for frame in start..start + count {
            let at = frame as u64 * 16_667;
            if r.due(frame, at) {
                r.redrawn(at);
                asked.push(frame);
            }
            r.observe(frame, image(frame, asked.len()), at);
        }
        asked
    }

    #[test]
    fn one_redraw_restores_three_images_and_a_relapse_gets_another() {
        let mut r = ImageRotation::default();
        // Two images until the redraw, then three.
        let two_then_three = |f: i32, redraws: usize| (f % if redraws == 0 { 2 } else { 3 }) as u8;
        assert_eq!(run(&mut r, 0, 3600, two_then_three), [61]);
        // A later relapse is caught within about one second.
        assert_eq!(run(&mut r, 3600, 3600, two_then_three).len(), 1);
        assert_eq!(r.redraws(), 2);
    }

    #[test]
    fn healthy_rotation_never_redraws() {
        let mut r = ImageRotation::default();
        assert!(run(&mut r, 0, 36_000, |f, _| (f % 3) as u8).is_empty());
        // Neither does a display that keeps returning the same image.
        assert!(run(&mut r, 36_000, 600, |_, _| 1).is_empty());
    }

    #[test]
    fn ineffective_redraws_back_off_and_stop_until_a_new_renderer() {
        let mut r = ImageRotation::default();
        let asked = run(&mut r, 0, 7200, |f, _| (f % 2) as u8);
        assert_eq!(asked.len(), usize::from(ATTEMPTS));
        assert!(asked.windows(2).all(|p| p[1] - p[0] >= 599));
        r.renderer_opened();
        assert_eq!(run(&mut r, 7200, 120, |f, _| (f % 2) as u8).len(), 1);
    }

    #[test]
    fn loss_hitches_bursts_and_pauses_do_not_redraw() {
        let fill = || {
            let mut r = ImageRotation::default();
            for f in 0..=60 {
                r.observe(f, (f % 2) as u8, f as u64 * 16_667);
            }
            r
        };
        let at = 61 * 16_667;
        assert!(fill().due(61, at));
        assert!(!fill().due(62, at)); // missing picture
        assert!(!fill().due(61, at + 20_000)); // late picture
        assert!(!fill().due(61, at - 12_000)); // catch-up burst
        let mut r = fill();
        r.interrupt();
        assert!(!r.due(61, at));
        let mut r = ImageRotation::default();
        // Loss every half second never builds a full streak.
        assert!((0..3600).filter(|f| f % 30 != 0).all(|f| {
            let t = f as u64 * 16_667;
            let due = r.due(f, t);
            r.observe(f, (f % 2) as u8, t);
            !due
        }));
    }
}
