//! Compact comparison status independent of the log and debug preferences.
use super::*;

pub(super) fn bounds(below_badge: bool) -> [usize; 4] {
    [460, if below_badge { 86 } else { 12 }, 360, 62]
}

#[derive(Default)]
pub(super) struct Banner {
    status: ComparisonStatus,
    pub(super) extreme_total: u8,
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
                | ComparisonStatus::StartsSaved { .. }
                | ComparisonStatus::Reconnected
                | ComparisonStatus::CheckFailed
                | ComparisonStatus::BothSaved { .. }
                | ComparisonStatus::ExtremeWaiting { .. }
                | ComparisonStatus::ExtremeRunning { .. }
                | ComparisonStatus::ExtremeSaving { .. }
                | ComparisonStatus::ExtremeSaved { .. }
                | ComparisonStatus::ExtremeFailed { .. }
                | ComparisonStatus::StartsRunning { .. }
                | ComparisonStatus::Running { .. }
                | ComparisonStatus::DrainRunning { .. }
                | ComparisonStatus::ProbeRunning { .. }
                | ComparisonStatus::Saving
                | ComparisonStatus::DrainSaving => None,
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
            ExtremeWaiting { run }
            | ExtremeRunning { run, .. }
            | ExtremeSaving { run }
            | ExtremeSaved { run }
            | ExtremeFailed { run }
            | ExtremeCancelled { run } => (
                format!("Extreme A/B  {run}/{}", self.extreme_total),
                if matches!(self.status, ExtremeSaved { .. }) {
                    if run == self.extreme_total {
                        if run == 2 {
                            "Both runs saved  ·  Open menu".into()
                        } else {
                            "All runs saved  ·  Open menu".into()
                        }
                    } else {
                        "Run saved  ·  Reconnecting".into()
                    }
                } else {
                    self.status.detail()
                },
                match self.status {
                    ExtremeRunning { .. } | ExtremeSaved { .. } => GREEN,
                    ExtremeFailed { .. } => PINK,
                    ExtremeCancelled { .. } => MUTED,
                    _ => BLUE,
                },
            ),
            ProbeRunning {
                phase,
                remaining,
                attempt,
            } => (
                if attempt == 0 {
                    "GPU backlog probe".into()
                } else if attempt == 1 {
                    "GPU rotation test".into()
                } else {
                    format!("GPU sweep {attempt}/{}", crate::controls::SEARCH_RUNS)
                },
                format!("{phase}     {}:{:02} left", remaining / 60, remaining % 60),
                BLUE,
            ),
            Running {
                index,
                preset,
                warmup,
                seconds,
                remaining,
            }
            | DrainRunning {
                index,
                preset,
                warmup,
                seconds,
                remaining,
                ..
            } => {
                let (name, trial) = if let Some(arm) = self.status.recovery_arm() {
                    ("Recovery + phase", arm)
                } else if matches!(self.status, DrainRunning { .. }) {
                    ("Diagnostic", preset.label())
                } else {
                    ("Benchmark", preset.label())
                };
                let phase = if warmup && seconds == 0 {
                    "Waiting for video".into()
                } else if warmup {
                    format!("Warm-up  {seconds}s")
                } else {
                    format!("Recording  {seconds}s")
                };
                (
                    format!("{name}  {index}/4   {trial}"),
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
            DrainSaving => (
                "Saving diagnostic...".into(),
                "Writing diagnostic data".into(),
                BLUE,
            ),
            DrainSaved => (self.status.detail(), "Capture complete".into(), GREEN),
            StartsRunning {
                attempt,
                delayed,
                extended,
                bank,
                check,
                remaining,
            } => {
                let rate = if bank == 1 { "12.5" } else { "40" };
                if check {
                    (
                        format!("Reconnect check {bank}/2  ·  {rate} Mbps"),
                        format!(
                            "{remaining}s left  ·  {}",
                            if bank == 1 {
                                "Then disconnect"
                            } else {
                                "Checking video"
                            }
                        ),
                        BLUE,
                    )
                } else {
                    let title = if bank == 0 {
                        format!("Start {attempt}/20")
                    } else {
                        format!("{bank}/2  ·  {rate} Mbps  ·  Start {attempt}/20")
                    };
                    (
                        title,
                        format!(
                            "{remaining}s left  ·  {delayed} delayed{}",
                            if extended { "  ·  Extended" } else { "" }
                        ),
                        if extended { PINK } else { BLUE },
                    )
                }
            }
            Reconnected => (
                "Reconnect passed".into(),
                "Both captures saved  ·  Open menu".into(),
                GREEN,
            ),
            CheckFailed => (
                "Reconnect check incomplete".into(),
                "Too few fresh video frames".into(),
                PINK,
            ),
            BothSaved { reference, stress } => (
                "40/40 starts saved".into(),
                format!("Delayed  ·  12.5 Mbps {reference}  ·  40 Mbps {stress}"),
                GREEN,
            ),
            StartsSaved { saved, delayed } => (
                format!("{saved}/{} starts saved", crate::controls::sweep::STARTS),
                format!("{delayed} delayed  ·  Open menu to hide"),
                if saved == crate::controls::sweep::STARTS {
                    GREEN
                } else {
                    PINK
                },
            ),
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
