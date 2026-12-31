//! One-shot recovery sweep and sustained Extreme acquisition comparison.
//! A separate meter keeps sampling after the regular decision becomes terminal.
//! It owns no decoder pictures, native objects or synchronization primitives.
use super::PresentationDelay;

#[derive(Clone, Copy, Default, serde::Serialize)]
pub(crate) struct ReserveReport {
    mode: &'static str,
    status: &'static str,
    window_us: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    continuous: Option<Continuous>,
    invalid_frames: u32,
    short_history: u32,
    not_severe: u32,
    low_age: u32,
    input_blocked: u32,
    overlay_blocked: u32,
    not_prepared: u32,
    queue_blocked: u32,
    uncalibrated: u32,
    matching_gaps: u32,
    phase_excluded: u32,
    control_lead_us: Option<i64>,
    treatment_lead_us: Option<i64>,
    busy: u32,
    control: Option<(i32, u64, u64, u64)>,
    treatment: Option<(i32, u64, u64, u64)>,
    image: Option<u8>,
}
#[derive(Clone, Copy, Default, serde::Serialize)]
struct Continuous {
    eligible: u32,
    reserved: u32,
    images: [u32; 3],
}
pub(crate) struct ReserveTrial {
    meter: PresentationDelay,
    report: ReserveReport,
    generation: Option<u64>,
    last: Option<(i32, u8, u64)>,
    control: bool,
    finished: bool,
    count: u32,
    opening_us: u64,
    ordinals: [Option<(i32, u32)>; 16],
    projected: [Option<(u32, i64)>; 6],
    write: usize,
}
pub(crate) struct ReturnTrial {
    pub id: i32,
    pub selected: u64,
    pub shown: u64,
    pub assembly: u64,
    pub image: u8,
    pub generation: u64,
    pub valid: bool,
    pub clean: bool,
    pub failed_verification: bool,
}
impl ReserveTrial {
    pub(crate) fn new(control: bool) -> Self {
        Self {
            meter: PresentationDelay::new(60, 6000),
            report: ReserveReport {
                mode: if control {
                    "phase_control"
                } else {
                    "phase_reserve"
                },
                status: "waiting_for_failed_verification",
                window_us: 49_000_000,
                ..Default::default()
            },
            generation: None,
            last: None,
            control,
            finished: false,
            count: 0,
            opening_us: 0,
            ordinals: [None; 16],
            projected: [None; 6],
            write: 0,
        }
    }
    pub(crate) fn continuous(control: bool, seconds: u64) -> Self {
        let mut trial = Self::new(control);
        trial.report.mode = if control {
            "normal_acquire"
        } else {
            "always_reserve"
        };
        trial.report.status = "recording";
        trial.report.window_us = seconds * 1_000_000;
        trial.report.continuous = Some(Continuous::default());
        trial
    }

    // Only called for committed fresh video. Acquire the image alone and
    // leave release-fence handling and command retirement to the next draw.
    pub(crate) fn after_present<E>(
        &mut self,
        valid: bool,
        reserve: impl FnOnce() -> Result<u8, E>,
    ) -> Result<(), E> {
        if self.finished {
            return Ok(());
        }
        let Some(counts) = self.report.continuous.as_mut() else {
            return Ok(());
        };
        if !valid {
            self.report.invalid_frames += 1;
            return Ok(());
        }
        counts.eligible += 1;
        if !self.control {
            let image = reserve()?;
            counts.reserved += 1;
            counts.images[image as usize] += 1;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn manual(control: bool) -> Self {
        let mut trial = Self::new(control);
        trial.report.window_us = 165_000_000;
        trial
    }

    pub(crate) fn report(&self) -> ReserveReport {
        self.report
    }
    pub(crate) fn stop(&mut self, why: &'static str) {
        if !self.finished {
            self.report.status = why;
        }
        self.finished = true;
    }
    fn reset(&mut self) {
        self.last = None;
        self.meter.interrupt();
        self.count = 0;
        self.ordinals.fill(None);
        self.projected.fill(None);
        self.write = 0;
    }
    pub(crate) fn row(&mut self, r: &[i64; 20]) {
        if self.finished {
            return;
        }
        if r[19] != 0 {
            self.stop("trace_loss");
            return;
        }
        if r[2] != 1 || !(0..3).contains(&r[4]) {
            self.reset();
            return;
        }
        self.meter.retired(r);
        // Anchor only on completed, calibrated, lagged video reports. Never query vblank.
        let Ok(frame) = i32::try_from(r[1]) else {
            return;
        };
        let slot = frame as usize % 16;
        let Some((_, ordinal)) = self.ordinals[slot].filter(|v| v.0 == frame) else {
            return;
        };
        let Some(record) = self.meter.returns[slot].filter(|v| v.frame == frame) else {
            return;
        };
        let Some(cal) = self.meter.calibration else {
            return;
        };
        if !cal.wait_us(r).is_some_and(|w| w >= 2_000) {
            return;
        }
        let end = i128::from(record.at)
            + (i128::from(r[15]) + cal.offset - i128::from(r[11]) * 32) * 10 / 6144;
        if let Ok(end) = i64::try_from(end) {
            self.projected[self.write] = Some((ordinal, end));
            self.write = (self.write + 1) % 6;
        }
    }
    fn lead(&self, now: u64) -> Option<i64> {
        // Compare B owner return with projected A video end, in us. Source IDs can skip.
        let mut ends = [0i64; 6];
        for (point, value) in self.projected.iter().zip(&mut ends) {
            let (ordinal, end) = (*point)?;
            let periods = self.count.checked_sub(1)?.checked_sub(ordinal)?;
            if periods > 120 {
                return None;
            }
            *value = end.checked_add((i64::from(periods) * 50_000 + 1) / 3)?;
        }
        ends.sort_unstable();
        if ends[5].checked_sub(ends[0])? > 500 {
            return None;
        }
        i64::try_from(now)
            .ok()?
            .checked_sub(ends[2].midpoint(ends[3]))
    }
    // Count overlapping reasons on candidate gaps before the readiness probe.
    pub(crate) fn blocked(
        &mut self,
        shown: u64,
        input: bool,
        overlay: bool,
        preparation: bool,
        queue: bool,
    ) {
        if !self.finished
            && self
                .last
                .is_some_and(|(_, _, at)| (33_334..=50_000).contains(&shown.saturating_sub(at)))
        {
            self.report.input_blocked += u32::from(input);
            self.report.overlay_blocked += u32::from(overlay);
            self.report.not_prepared += u32::from(preparation);
            self.report.queue_blocked += u32::from(queue);
        }
    }

    // The closure checks the older command once, with timeout 0, after B.
    // It does not consume a reference. true is one authorization to reserve C.
    pub(crate) fn fresh<E>(
        &mut self,
        p: ReturnTrial,
        ready: impl FnOnce() -> Result<bool, E>,
    ) -> Result<bool, E> {
        if self.finished {
            return Ok(false);
        }
        if self.opening_us == 0 {
            self.opening_us = p.shown;
        }
        if p.shown.saturating_sub(self.opening_us) > self.report.window_us {
            self.stop("window_closed");
            return Ok(false);
        }
        if self
            .generation
            .replace(p.generation)
            .is_some_and(|g| g != p.generation)
        {
            self.stop("generation_changed");
            return Ok(false);
        }
        if !p.valid
            || !p.failed_verification
            || p.id < 0
            || p.assembly == 0
            || p.assembly > p.selected
            || p.selected > p.shown
            || p.image > 2
        {
            self.report.invalid_frames += u32::from(p.failed_verification);
            self.reset();
            return Ok(false);
        }
        if p.image == 2 {
            self.stop("third_image_already_active");
            return Ok(false);
        }
        if self.report.status == "waiting_for_failed_verification" {
            self.report.status = "observing";
        }
        let prior = self.last;
        if let Some((id, im, at)) = prior {
            if id >= p.id || im == p.image || !(1..=50_000).contains(&p.shown.saturating_sub(at)) {
                self.reset();
            }
        }
        self.count = self.count.saturating_add(1);
        self.last = Some((p.id, p.image, p.shown));
        self.ordinals[p.id as usize % 16] = Some((p.id, self.count));
        self.meter.submitted(p.id, p.selected, p.shown, p.assembly);
        let Some((id, _, at)) = prior else {
            return Ok(false);
        };
        let gap = p.shown.saturating_sub(at);
        if !p.clean || id.checked_add(1) != Some(p.id) || !(33_334..=50_000).contains(&gap) {
            return Ok(false);
        }
        if self.count < 60 || !self.meter.rotation.recent(60, p.shown) {
            self.report.short_history += 1;
            return Ok(false);
        }
        if !self.meter.rotation.elevated(25_000) {
            self.report.not_severe += 1;
            return Ok(false);
        }
        let age = self.meter.rotation.median_age();
        if age < 33_334 {
            self.report.low_age += 1;
            return Ok(false);
        }
        self.report.matching_gaps += 1;
        let lead = self.lead(p.shown);
        // Permit the first half-cycle after A, with a
        // margin for projection error. Retain the measured lead for analysis.
        if !lead.is_some_and(|v| (500..=8_333).contains(&v)) {
            self.report.uncalibrated += u32::from(lead.is_none());
            self.report.phase_excluded += 1;
            return Ok(false);
        }
        if !ready()? {
            self.report.busy += 1;
            return Ok(false);
        }
        let event = (p.id, p.shown, gap, age);
        if self.control {
            self.report.control = Some(event);
            self.report.control_lead_us = lead;
            self.stop("control_only");
            Ok(false)
        } else {
            self.report.treatment = Some(event);
            self.report.treatment_lead_us = lead;
            self.stop("reservation_requested");
            Ok(true)
        }
    }
    // Only successful, eligible observations advance the crossover. A run
    // without a backlog or without an opportunity consumes neither arm.
    pub(crate) fn next_control(&self) -> bool {
        self.report.image.is_some() || (self.control && self.report.control.is_none())
    }
    pub(crate) fn reserved(&mut self, image: u8) {
        if self.report.treatment.is_some() {
            self.report.image = Some(image);
            self.report.status = "reserved";
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation_delay::Sample;

    fn prepared(control: bool, lead: i64) -> (ReserveTrial, ReturnTrial) {
        let mut t = ReserveTrial::new(control);
        t.generation = Some(1);
        t.last = Some((60, 1, 2_000_000));
        t.count = 60;
        t.meter.rotation.count = 60;
        for i in 0..12 {
            t.meter.rotation.push(Sample {
                at: 850_000 + i * 100_000,
                wait: 32_000,
                age: 39_000,
            });
        }
        t.projected.fill(Some((60, 2_035_000 - lead)));
        let p = ReturnTrial {
            id: 61,
            shown: 2_035_000,
            assembly: 2_029_000,
            selected: 2_034_000,
            image: 0,
            generation: 1,
            valid: true,
            clean: true,
            failed_verification: true,
        };
        (t, p)
    }

    #[test]
    fn report_multiple_blockers_without_polling_or_requesting_an_image() {
        let (mut trial, mut point) = prepared(false, 5_000);
        trial.blocked(point.shown - 10_000, true, true, true, true);
        trial.blocked(point.shown, true, false, true, true);
        point.clean = false;
        assert!(!trial.fresh::<()>(point, || panic!()).unwrap());
        let report = trial.report();
        assert_eq!(
            (
                report.input_blocked,
                report.overlay_blocked,
                report.not_prepared,
                report.queue_blocked
            ),
            (1, 0, 1, 1)
        );
        assert_eq!(report.matching_gaps, 0);
    }

    #[test]
    fn manual_window_does_not_extend_the_reference_or_probe_after_cutoff() {
        for control in [true, false] {
            for manual in [true, false] {
                let mut t = if manual {
                    ReserveTrial::manual(control)
                } else {
                    ReserveTrial::new(control)
                };
                let limit = if manual { 165_000_000 } else { 49_000_000 };
                t.opening_us = 1;
                for offset in [0, 1] {
                    let mut p = prepared(control, 1_000).1;
                    p.shown = 1 + limit + offset;
                    p.failed_verification = false;
                    assert!(!t.fresh::<()>(p, || panic!()).unwrap());
                    assert_eq!(t.finished, offset == 1);
                }
                assert_eq!(t.report().status, "window_closed");
            }
        }
    }

    #[test]
    fn only_probe_a_current_severe_failed_episode() {
        for invalid in 0..17 {
            let (mut t, mut p) = prepared(false, 5_000);
            match invalid {
                0 => p.valid = false,
                1 => p.failed_verification = false,
                2 => p.clean = false,
                3 => p.generation = 2,
                4 => p.id += 1,
                5 => p.image = 2,
                6 => p.image = 1,
                7 => p.shown += 20_000,
                8 => t.row(&[0; 20]),
                9 => t.meter.rotation.marks[0].at = 1,
                10 => t.count = 30,
                11 => {
                    for m in &mut t.meter.rotation.marks {
                        m.age = 22_000;
                    }
                }
                12 => {
                    for m in &mut t.meter.rotation.marks {
                        m.wait = 4_000;
                    }
                }
                13 => {
                    let mut r = [0; 20];
                    r[19] = 1;
                    t.row(&r);
                }
                14 => t.projected[1] = None,
                15 => t.projected[1] = Some((60, 2_030_501)),
                _ => {
                    t.opening_us = 1;
                    p.shown = 49_000_002;
                }
            }
            assert!(!t
                .fresh::<()>(p, || panic!("unsafe probe {invalid}"))
                .unwrap());
            assert!(!t.next_control());
        }
    }

    #[test]
    fn alternate_only_after_an_eligible_trial() {
        for delta in [499, 500, 4_167, 5_500, 8_333, 8_334] {
            let (mut t, p) = prepared(false, delta);
            let yes = (500..=8_333).contains(&delta);
            assert_eq!(
                t.fresh::<()>(p, || {
                    assert!(yes);
                    Ok(true)
                })
                .unwrap(),
                yes
            );
            assert!(!t.next_control());
            if yes {
                t.reserved(2);
                assert_eq!(t.report().treatment_lead_us, Some(delta));
                assert_eq!(t.report().image, Some(2));
                assert!(t.next_control());
                assert!(!t
                    .fresh::<()>(prepared(false, delta).1, || panic!())
                    .unwrap());
            }
        }
        let (mut t, p) = prepared(true, 5_000);
        assert!(t.next_control());
        assert!(!t.fresh::<()>(p, || Ok(true)).unwrap());
        assert!(!t.next_control());
        assert_eq!(t.report().status, "control_only");
        let (mut t, p) = prepared(true, 5_000);
        assert!(!t.fresh::<()>(p, || Ok(false)).unwrap());
        assert!(t.next_control());
        assert_eq!(t.report().busy, 1);
        let (mut t, p) = prepared(false, 5_000);
        assert_eq!(t.fresh(p, || Err("device")), Err("device"));
    }
}
