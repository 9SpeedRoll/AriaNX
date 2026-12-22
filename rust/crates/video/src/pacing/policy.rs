//! One preset mapping for the decoder handoff, presentation clock and decoded queue.
//! Budgets are the pre-refactor values. Changing their rate gates is a tuning change.
use super::Pacing;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) enum Selection {
    Credit,
    Fresh {
        successors: usize,
        age_ms: u64,
        pair_only: bool,
    },
}

#[derive(Clone, Copy)]
pub struct PacingPolicy {
    pub(super) selection: Selection,
    wait: bool,
    prepare_ms: u64,
    phase_ms: u64,
}

impl Pacing {
    pub const fn policy(self) -> PacingPolicy {
        use Selection::*;
        match self {
            Self::Extreme => PacingPolicy {
                selection: Fresh {
                    successors: 0,
                    age_ms: 0,
                    pair_only: false,
                },
                wait: false,
                prepare_ms: 0,
                phase_ms: 5,
            },
            Self::LowLatency => PacingPolicy {
                selection: Fresh {
                    successors: 1,
                    age_ms: 24,
                    pair_only: true,
                },
                wait: true,
                prepare_ms: 2,
                phase_ms: 5,
            },
            Self::Balanced => PacingPolicy {
                selection: Fresh {
                    successors: 2,
                    age_ms: 44,
                    pair_only: false,
                },
                wait: true,
                prepare_ms: 5,
                phase_ms: 20,
            },
            Self::Adaptive => PacingPolicy {
                selection: Credit,
                wait: true,
                prepare_ms: 0,
                phase_ms: 5,
            },
        }
    }
}

impl PacingPolicy {
    pub const fn uses_credit(self) -> bool {
        matches!(self.selection, Selection::Credit)
    }
    pub const fn software_wait(self) -> bool {
        self.wait
    }
    pub const fn handoff_limit(self, slots: usize) -> usize {
        if self.uses_credit() {
            slots
        } else {
            2
        }
    }
    pub(super) const fn reserve_limit(self) -> usize {
        if self.uses_credit() {
            2
        } else {
            1
        }
    }
    pub const fn preparation_lead(self) -> Duration {
        Duration::from_millis(self.prepare_ms)
    }
    pub const fn phase_threshold(self, bounded: bool) -> Duration {
        Duration::from_millis(if bounded { self.phase_ms } else { 5 })
    }
    pub fn bounded(self, fps: u32, period: Duration, target: usize) -> bool {
        self.wait
            && !self.uses_credit()
            && fps == 60
            && period == Duration::from_nanos(16_666_667)
            && target == 1
    }
    // Only the source rate gates retention. Phase correction also checks display rate.
    pub(super) fn retention(self, fps: u32, target: usize, depth: usize) -> (usize, u64) {
        match self.selection {
            Selection::Fresh {
                successors,
                age_ms,
                pair_only,
            } if fps == 60 && target == 1 && depth >= 2 && (!pair_only || depth == 2) => {
                (successors, age_ms)
            }
            _ => (0, 0),
        }
    }
}
