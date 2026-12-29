//! Repeated renderer starts. Measure any alternating pair, even after an
//! early third image. Network timestamps never enter the delay decision.
use super::{Baseline, Sweep};
use serde::Serialize;

pub(crate) const STARTS: u8 = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Bank {
    #[default]
    Single,
    Check,
    CheckResume,
    Reference,
    Stress(u8),
    RecoveryReference,
    #[serde(rename = "recovery_40")]
    Recovery40,
}

impl Bank {
    pub(crate) fn check(self) -> bool {
        matches!(self, Self::Check | Self::CheckResume)
    }

    // Test 17 leaves the two-image state alone until the delay controller
    // can measure it. Keep the previous behavior for every other bank.
    pub(crate) fn image_wakeup_enabled(self) -> bool {
        self != Self::RecoveryReference
    }

    pub(crate) fn recovery(self) -> bool {
        matches!(self, Self::RecoveryReference | Self::Recovery40)
    }
}

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
#[derive(Clone, Serialize)]
struct Recovery {
    startup_animation_enabled: bool,
    image_wakeup_enabled: bool,
    #[serde(flatten)]
    stats: crate::presentation_delay::Stats,
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct Watch {
    pub(crate) bank: Bank,
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery: Option<Recovery>,
    previous_hits: u8,
    pub(crate) delayed: bool,
    first_delayed_frame: Option<i64>,
    samples: u32,
    longest_pair: u32,
    #[serde(skip)]
    pub(crate) presented: bool,
    #[serde(skip)]
    last: Option<(i64, i64, i64)>,
    #[serde(skip)]
    pair: u32,
    #[serde(skip)]
    marks: [(i64, i64); 12],
    #[serde(skip)]
    count: usize,
}

impl Watch {
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_recovery(
        &mut self,
        stats: crate::presentation_delay::Stats,
        animated: bool,
    ) {
        if self.bank.recovery() {
            self.recovery = Some(Recovery {
                startup_animation_enabled: animated,
                image_wakeup_enabled: self.bank.image_wakeup_enabled(),
                stats,
            });
        }
    }

    // Keep the original detector in the trace for side-by-side replay.
    // An intervention may interrupt its sample window, so give the new
    // controller the same observation time even if only it qualified.
    fn triggered(&self) -> bool {
        #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
        if self.recovery.as_ref().is_some_and(|r| r.stats.detected) {
            return true;
        }
        self.delayed
    }

    pub(crate) fn extended(&self) -> bool {
        !self.bank.check() && self.triggered()
    }

    pub(crate) fn hits(&self) -> u8 {
        self.previous_hits + u8::from(self.triggered())
    }

    pub(super) fn image(&mut self, r: &[i64; 20]) {
        let image = r[4];
        if r[2] != 1 || !(0..3).contains(&image) || r[19] != 0 {
            self.last = None;
            self.pair = 0;
            self.count = 0;
            return;
        }
        let mut prior = -1;
        if let Some((id, last, other)) = self.last.filter(|(_, last, _)| *last != image) {
            // Sparse source frames are allowed. Require fresh submissions,
            // forward progress and bounded time for the GPU sample window.
            if r[1] > id && image == other {
                self.pair += 1;
            } else {
                self.pair = 2;
                self.count = 0;
            }
            prior = last;
        } else {
            self.pair = 1;
            self.count = 0;
        }
        self.last = Some((r[1], image, prior));
        self.longest_pair = self.longest_pair.max(self.pair);
    }
}

impl Sweep {
    pub(crate) fn starts(id: u64, previous_hits: u8) -> Self {
        let mut s = Self::monitor(id);
        s.mode = "starts";
        s.status = "inconclusive";
        s.starts = Some(Watch {
            previous_hits,
            ..Default::default()
        });
        s
    }

    pub(crate) fn sample_start(&mut self, r: &[i64; 20], lag_us: i64) {
        let Some(w) = &mut self.starts else { return };
        if r[19] != 0 || w.last.is_none() {
            return;
        }
        w.samples += 1;
        if w.delayed {
            return;
        }
        if w.samples >= 12 {
            self.status = "no_sustained_delay";
        }
        w.marks[w.count % 12] = (r[8], lag_us);
        w.count += 1;
        if w.pair < 60 || w.count < 12 || r[8].abs_diff(w.marks[w.count % 12].0) > 38_400_000 {
            return;
        }
        let mut waits = w.marks.map(|(_, lag)| lag);
        waits.sort_unstable();
        self.baseline = Baseline::classify(&waits);
        if waits[2] >= 11_000 {
            w.delayed = true;
            w.first_delayed_frame = Some(r[1]);
            self.status = "two_image_delay";
        }
    }
}
