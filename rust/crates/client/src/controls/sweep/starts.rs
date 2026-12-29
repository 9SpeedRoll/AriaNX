//! Passive renderer starts. Measure any alternating pair, even after an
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
}

impl Bank {
    pub(crate) fn check(self) -> bool {
        matches!(self, Self::Check | Self::CheckResume)
    }
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct Watch {
    pub(crate) bank: Bank,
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
    pub(crate) fn hits(&self) -> u8 {
        self.previous_hits + u8::from(self.delayed)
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
