//! Compact comparison status independent of the log and debug preferences.
use super::*;

pub(super) fn bounds(below_badge: bool) -> [usize; 4] {
    [460, if below_badge { 86 } else { 12 }, 360, 62]
}

#[derive(Default)]
pub(super) struct Banner {
    status: ComparisonStatus,
    expires: Option<u64>,
    visible: bool,
}

impl Banner {
    pub(super) fn visible(&self) -> bool {
        self.visible
    }

    pub(super) fn update(&mut self, status: ComparisonStatus, now: u64) -> bool {
        if self.status != status {
            self.status = status;
            self.visible = status != ComparisonStatus::Idle;
            self.expires = match status {
                ComparisonStatus::Idle
                | ComparisonStatus::Running { .. }
                | ComparisonStatus::Saving => None,
                _ => Some(now.saturating_add(8000)),
            };
            return true;
        }
        if self.expires.is_some_and(|end| now >= end) {
            self.visible = false;
            self.expires = None;
            return true;
        }
        false
    }

    pub(super) fn draw(&self, frame: &mut Frame, labels: &mut Labels, below_badge: bool) {
        if !self.visible {
            return;
        }
        use ComparisonStatus::*;
        let (title, detail, color) = match self.status {
            Idle => return,
            Running {
                index,
                preset,
                warmup,
                seconds,
                remaining,
            } => {
                let phase = if warmup && seconds == 0 {
                    "Waiting for video".into()
                } else if warmup {
                    format!("Warm-up  {seconds}s")
                } else {
                    format!("Recording  {seconds}s")
                };
                (
                    format!("Benchmark  {index}/4   {}", preset.label()),
                    format!("{phase}     {}:{:02} left", remaining / 60, remaining % 60),
                    if warmup { BLUE } else { GREEN },
                )
            }
            Saving => (
                "Saving benchmark...".into(),
                "Writing all four results".into(),
                BLUE,
            ),
            Saved => ("Benchmark done".into(), "All 4 modes saved".into(), GREEN),
            Failed => (
                "Benchmark save failed".into(),
                "Check SD card space".into(),
                PINK,
            ),
            Cancelled => (
                "Benchmark cancelled".into(),
                "No results saved".into(),
                MUTED,
            ),
            Busy => (
                "Benchmark unavailable".into(),
                "Try again after the current task".into(),
                PINK,
            ),
        };
        draw_notice(frame, labels, bounds(below_badge), &title, &detail, color);
    }
}
