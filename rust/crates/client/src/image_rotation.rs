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

/// One bounded attempt per new triple-buffered renderer. Inspect presented
/// images, never just an acquired image that might not be submitted.
#[derive(Clone, Copy, Default, Debug, serde::Serialize)]
pub(crate) struct Startup {
    last: [Option<u8>; 2],
    pub(crate) requests: u8,
    pub(crate) rotating: bool,
    pub(crate) stopped: bool,
    /// Presented image, requested image, nanoseconds since Present returned.
    pub(crate) attempts: [Option<(u8, u8, u64)>; 8],
}

impl Startup {
    pub(crate) fn after_present<E>(
        &mut self,
        image: Option<u8>,
        reserve: impl FnOnce() -> Result<Option<(u8, u64)>, E>,
    ) -> Result<(), E> {
        if self.stopped {
            return Ok(());
        }
        let Some(slot @ 0..=2) = image else {
            self.stopped = true;
            return Ok(());
        };
        let [a, b] = self.last;
        self.rotating = matches!((a,b), (Some(x),Some(y)) if x != y && x != slot && y != slot);
        self.last = [b, Some(slot)];
        if self.rotating || self.requests as usize >= self.attempts.len() {
            self.stopped = true;
        } else {
            self.stopped = true;
            if let Some((next, ns)) = reserve()? {
                self.attempts[self.requests as usize] = Some((slot, next, ns));
                self.requests += 1;
                self.stopped = false;
            }
        }
        Ok(())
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
    fn startup_hands_back_on_three_presented_images_and_never_rearms() {
        let mut s = Startup::default();
        for image in [0, 1, 0, 2, 0, 1] {
            s.after_present(Some(image), || Ok::<_, ()>(Some((2, 9_000))))
                .unwrap();
        }
        assert!(s.rotating && s.stopped);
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
