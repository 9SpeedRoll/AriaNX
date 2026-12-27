//! Paired drain/refill diagnostic. Use owner timestamps, never the wall clock.
//! Repeats are real redraws and must not enter the fresh return history.
mod probe;
mod recovery;
use recovery::Recovery;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod steering;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
use steering::Steering;

#[derive(serde::Serialize)]
pub(super) struct Trial {
    version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) probe: Option<probe::Probe>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) recovery: Option<Recovery>,
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) steering: Option<Steering>,
    pub(super) arm: &'static str,
    pub(super) event: Option<Event>,
    restore: Option<Marker>,
    refill: Option<Marker>,
    status: &'static str,
    #[cfg(any(test, feature = "switch-media"))]
    gpu_columns: [&'static str; 20],
    pub(super) gpu: Vec<[i64; 20]>,
    pub(super) gpu_dropped: u32,
}

#[derive(serde::Serialize)]
struct Marker {
    frame: i64,
    presented_us: i64,
    attempted: bool,
    submitted: bool,
}

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Repeat {
    Refill = 3,
    Restore = 5,
}

#[derive(Clone, Copy, serde::Serialize)]
pub(crate) struct Candidate {
    pub frame: i64,
    pub submitted_us: i64,
    pub decoded_us: i64,
    pub selected_us: i64,
    pub prepared: bool,
}

#[derive(serde::Serialize)]
pub(super) struct Event {
    #[serde(flatten)]
    sample: Candidate,
    mean_wait_us: i64,
    // Only an omitted submission consumes its preparation timings here.
    pub(super) acquire_us: Option<u64>,
    pub(super) fence_us: Option<u64>,
}

impl Trial {
    pub(super) fn probe() -> Self {
        let mut t = Self::new(false);
        t.version = 6;
        t.arm = "gpu_backlog";
        t.status = "see_probe";
        t.probe = Some(probe::Probe::new());
        t.gpu = Vec::with_capacity(4608);
        t
    }
    pub(super) fn recovery(index: usize) -> Self {
        let mut trial = Self::new(false);
        trial.version = 5;
        trial.arm = ["stock", "hold", "post", "phase"][index];
        trial.status = "observe";
        trial.recovery = Some(Recovery::new(index));
        #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
        if index == 3 {
            trial.steering = Some(Steering::new());
        }
        trial
    }

    pub(super) fn new(skip: bool) -> Self {
        Self {
            version: 3,
            probe: None,
            recovery: None,
            #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
            steering: None,
            arm: if skip { "skip" } else { "control" },
            event: None,
            restore: None,
            refill: None,
            status: "insufficient_video",
            #[cfg(any(test, feature = "switch-media"))]
            gpu_columns: artemis_render::GPU_TRACE_COLUMNS,
            gpu: Vec::with_capacity(2304),
            gpu_dropped: 0,
        }
    }

    // The optional RCAS control follows both seven-second measurement windows.
    // Use the previous return so the view and trace agree without a clock read.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn rcas_off(shown: &[[i64; 9]]) -> bool {
        shown
            .first()
            .zip(shown.last())
            .is_some_and(|(a, b)| (31_500_000..34_500_000).contains(&(b[4] - a[4])))
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn repeat(&mut self, shown: &[[i64; 9]]) -> Option<Repeat> {
        // Combined test follows one uninterrupted stream without setup redraws.
        if let Some(p) = &mut self.probe {
            return p.repeat(shown);
        }
        if self.recovery.is_some() {
            return None;
        }
        let last = shown.last()?;
        let elapsed = last[4] - shown[0][4];
        let action = if let Some(event) = &self.event {
            if self.refill.is_some()
                || !(10_000_000..=11_000_000).contains(&(last[4] - event.sample.selected_us))
            {
                return None;
            }
            Repeat::Refill
        } else if self.restore.is_none() && (2_000_000..=3_000_000).contains(&elapsed) {
            Repeat::Restore
        } else {
            return None;
        };
        // Never add a submission during starvation, burst recovery or a menu.
        // Keep this check independent of the post-skip wait. Even a null effect
        // needs the reverse intervention and its cost measured.
        let count = if action == Repeat::Restore { 120 } else { 30 };
        let rows = shown.get(shown.len().checked_sub(count)?..)?;
        if rows.iter().any(|p| p[0] < 0 || p[8] != 0)
            || rows
                .windows(2)
                .any(|p| p[1][0] != p[0][0] + 1 || !(8_000..=25_000).contains(&(p[1][4] - p[0][4])))
        {
            return None;
        }
        if action == Repeat::Restore
            && rows.iter().map(|p| p[3] - p[2]).sum::<i64>() >= 3000 * count as i64
        {
            return None;
        }
        let attempted = action == Repeat::Restore || self.arm == "skip";
        let marker = Some(Marker {
            frame: last[0],
            presented_us: last[4],
            attempted,
            submitted: false,
        });
        match action {
            Repeat::Restore => self.restore = marker,
            Repeat::Refill => self.refill = marker,
        }
        attempted.then_some(action)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn repeated(&mut self, action: Repeat) {
        if let Some(p) = &mut self.probe {
            p.completed_repeat();
            return;
        }
        let marker = match action {
            Repeat::Restore => &mut self.restore,
            Repeat::Refill => &mut self.refill,
        };
        if let Some(m) = marker.as_mut().filter(|m| m.attempted) {
            m.submitted = true;
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn choose(&mut self, shown: &[[i64; 9]], sample: Candidate) -> bool {
        if let Some(p) = &mut self.probe {
            return p.choose(shown, sample);
        }
        if self.recovery.is_some() {
            return false;
        }
        const HISTORY: usize = 120;
        if self.event.is_some() || shown.len() < HISTORY {
            return false;
        }
        // Leave a full pre-event window after any baseline restoration.
        let elapsed = sample.selected_us - shown[0][4];
        if !(8_000_000..=12_000_000).contains(&elapsed)
            || self.restore.as_ref().is_some_and(|m| {
                sample.selected_us - m.presented_us < 7_250_000 || elapsed < 10_000_000
            })
        {
            return false;
        }
        self.status = "no_stable_window";
        let rows = &shown[shown.len() - HISTORY..];
        let last = &rows[HISTORY - 1];
        if !sample.prepared
            || sample.frame < 0
            || sample.frame != last[0] + 1
            || !(8_000..=25_000).contains(&(sample.selected_us - last[3]))
            || !(2_000..=31_000).contains(&(sample.submitted_us - last[1]))
            || !(1_960_000..=2_040_000).contains(&(sample.selected_us - rows[0][3]))
            || rows.iter().any(|f| f[8] != 0 || f[0] < 0)
            || rows.windows(2).any(|p| {
                p[1][0] != p[0][0] + 1
                    || !(8_000..=25_000).contains(&(p[1][4] - p[0][4]))
                    || !(2_000..=31_000).contains(&(p[1][1] - p[0][1]))
            })
        {
            return false;
        }
        // Fence-dominated runs can have a free acquire. Look at total readiness
        // lead across two seconds and decline to disturb already fresh output.
        let mean_wait_us = rows.iter().map(|f| f[3] - f[2]).sum::<i64>() / HISTORY as i64;
        if mean_wait_us < 3000 || sample.selected_us - sample.decoded_us < 1000 {
            self.status = "low_wait";
            return false;
        }
        self.event = Some(Event {
            sample,
            mean_wait_us,
            acquire_us: None,
            fence_us: None,
        });
        self.status = "triggered";
        self.arm == "skip"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(i: i64, wait: i64) -> Candidate {
        let selected_us = i * 1_000_000 / 60;
        Candidate {
            frame: 1000 + i,
            submitted_us: selected_us - wait - 3400,
            decoded_us: selected_us - wait,
            selected_us,
            prepared: true,
        }
    }

    fn simulate(skip: bool, wait: i64, disrupted: bool) -> (Trial, Vec<i64>) {
        let mut trial = Trial::new(skip);
        let mut shown = Vec::new();
        let mut skipped = Vec::new();
        for i in 0..1800 {
            let mut p = picture(i, wait);
            if disrupted && i % 40 == 0 {
                p.selected_us += 15_000;
            }
            if trial.choose(&shown, p) {
                skipped.push(p.frame);
                continue;
            }
            shown.push([
                p.frame,
                p.submitted_us,
                p.decoded_us,
                p.selected_us,
                p.selected_us + 300,
                150,
                9000,
                220,
                0,
            ]);
        }
        (trial, skipped)
    }

    #[test]
    fn same_trigger_but_only_the_skip_arm_omits_one_picture() {
        let (skip, dropped) = simulate(true, 6000, false);
        let (control, kept) = simulate(false, 6000, false);
        let marker = control.event.unwrap();
        assert_eq!(marker.sample.frame, skip.event.unwrap().sample.frame);
        assert_eq!(dropped, [marker.sample.frame]);
        assert!(kept.is_empty());
        assert!((8_000_000..=12_000_000).contains(&marker.sample.selected_us));
    }

    #[test]
    fn no_trigger_for_free_running_output_or_repeated_stalls() {
        for (wait, disrupted) in [(50, false), (6000, true)] {
            let (trial, skipped) = simulate(true, wait, disrupted);
            assert!(skipped.is_empty());
            assert!(trial.event.is_none());
        }
    }

    #[test]
    fn no_trigger_during_menu_recovery_or_before_and_after_window() {
        let mut rows: Vec<[i64; 9]> = (0..600)
            .map(|i| {
                let p = picture(i, 6000);
                [
                    p.frame,
                    p.submitted_us,
                    p.decoded_us,
                    p.selected_us,
                    p.selected_us + 300,
                    0,
                    0,
                    0,
                    0,
                ]
            })
            .collect();
        let mut trial = Trial::new(true);
        let p = picture(600, 6000);
        assert!(!trial.choose(&rows[..400], picture(400, 6000)));
        assert!(!trial.choose(
            &rows,
            Candidate {
                frame: p.frame + 1,
                ..p
            }
        ));
        assert!(!trial.choose(
            &rows,
            Candidate {
                prepared: false,
                ..p
            }
        ));
        rows[570][8] = 1;
        assert!(!trial.choose(&rows, p));
        rows[570][8] = 0;
        rows[0][4] -= 5_000_000;
        assert!(!trial.choose(&rows, p));
        assert!(trial.event.is_none());
    }

    #[test]
    fn restore_once_then_require_a_verified_baseline_and_one_refill() {
        for high in [true, false] {
            let mut trial = Trial::new(true);
            let mut shown = Vec::new();
            let mut actions = Vec::new();
            for i in 0..2100 {
                let p = picture(i, if high && i >= 220 { 6000 } else { 50 });
                if trial.choose(&shown, p) {
                    assert!(i >= 600);
                    continue;
                }
                shown.push([
                    p.frame,
                    p.submitted_us,
                    p.decoded_us,
                    p.selected_us,
                    p.selected_us + 300,
                    50,
                    50,
                    200,
                    0,
                ]);
                if let Some(action) = trial.repeat(&shown) {
                    actions.push(action);
                    trial.repeated(action);
                }
            }
            assert!(trial.restore.unwrap().submitted);
            if high {
                assert_eq!(actions, [Repeat::Restore, Repeat::Refill]);
                assert!(trial.refill.unwrap().submitted);
            } else {
                assert_eq!(actions, [Repeat::Restore]);
                assert!(trial.event.is_none() && trial.refill.is_none());
            }
        }
    }

    #[test]
    #[ignore = "Set ARTEMIS_DRAIN_TRACES to Compare 4 capture paths"]
    fn replay_drain_triggers() {
        for path in std::env::split_paths(&std::env::var_os("ARTEMIS_DRAIN_TRACES").unwrap()) {
            let data: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            for run in data["runs"].as_array().unwrap().iter().take(2) {
                let rows: Vec<[i64; 9]> = run["presented"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| std::array::from_fn(|i| row[i].as_i64().unwrap()))
                    .collect();
                let mut skip = Trial::new(true);
                let mut control = Trial::new(false);
                let mut dropped = 0;
                let mut kept = Vec::with_capacity(rows.len());
                for (i, r) in rows.iter().enumerate() {
                    // Old captures have no prepare provenance. Assume prepared
                    // only to estimate how often the timing gate could open.
                    let p = Candidate {
                        frame: r[0],
                        submitted_us: r[1],
                        decoded_us: r[2],
                        selected_us: r[3],
                        prepared: r[8] == 0,
                    };
                    if skip.choose(&kept, p) {
                        dropped += 1;
                    } else {
                        kept.push(*r);
                        if let Some(action) = skip.repeat(&kept) {
                            skip.repeated(action);
                        }
                    }
                    assert!(!control.choose(&rows[..i], p));
                    if let Some(action) = control.repeat(&rows[..=i]) {
                        assert_eq!(action, Repeat::Restore);
                        control.repeated(action);
                    }
                }
                assert_eq!(
                    skip.refill.as_ref().map(|m| m.frame),
                    control.refill.as_ref().map(|m| m.frame)
                );
                assert_eq!(dropped, usize::from(skip.event.is_some()));
                assert_eq!(
                    skip.event.as_ref().map(|e| e.sample.frame),
                    control.event.as_ref().map(|e| e.sample.frame)
                );
                println!(
                    "{} {} {}",
                    path.display(),
                    run["preset"],
                    serde_json::to_string(&skip).unwrap()
                );
            }
        }
    }
}
