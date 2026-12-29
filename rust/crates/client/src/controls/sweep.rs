//! Opt-in, one intervention per renderer. No new clocks, waits or draws in normal play.
#![cfg_attr(
    not(all(target_os = "horizon", feature = "switch-media")),
    allow(dead_code)
)]
use super::drain::Candidate;
use serde::Serialize;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Arm {
    Reserve,
    Control,
    Redraw,
    Double,
    Triple,
    DoubleReserve,
    Drain,
    DrainRedraw,
    PacedStart,
    StartupRedraw,
}
use Arm::*;

const ARMS: [Arm; 10] = [
    Reserve,
    Control,
    Redraw,
    Double,
    Triple,
    DoubleReserve,
    Drain,
    DrainRedraw,
    PacedStart,
    StartupRedraw,
];

#[derive(Clone, Serialize)]
struct Event {
    action: &'static str,
    frame: i64,
    selected_us: i64,
    completed: bool,
    image: Option<u8>,
    draws: u8,
    wait_us: Option<u64>,
    median_submit_to_gpu_us: Option<i64>,
    preparation_us: Option<[u64; 2]>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Sweep {
    pub(crate) arm: Arm,
    pub(crate) status: &'static str,
    events: Vec<Event>,
    #[serde(skip)]
    last: Option<(i64, i64)>,
    #[serde(skip)]
    alternating: usize,
    #[serde(skip)]
    startup_frames: u8,
    #[serde(skip)]
    startup_wait: Option<u64>,
}

impl Sweep {
    pub(crate) fn pass(id: u64, attempt: u8) -> Option<Self> {
        // Reconstruct the same shuffle after each successful save. The natural
        // start is separate, so Reserve gets a matched reset pass as well.
        let mut arms = ARMS;
        let mut seed = id;
        for i in (1..arms.len()).rev() {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            arms.swap(i, ((seed >> 32) % (i as u64 + 1)) as usize);
        }
        let arm = if attempt == 1 {
            Reserve
        } else {
            *arms.get(attempt.checked_sub(2)? as usize)?
        };
        Some(Self {
            arm,
            status: "waiting",
            events: Vec::with_capacity(8),
            last: None,
            alternating: 0,
            startup_frames: 0,
            startup_wait: None,
        })
    }

    pub(crate) fn duration_ms(&self) -> u64 {
        match self.arm {
            Drain | DrainRedraw => 46_000,
            _ => 20_000,
        }
    }

    fn record(&mut self, action: &'static str, frame: i64, selected_us: i64, median: Option<i64>) {
        self.events.push(Event {
            action,
            frame,
            selected_us,
            completed: false,
            image: None,
            draws: 0,
            wait_us: None,
            median_submit_to_gpu_us: median,
            preparation_us: None,
        });
    }

    // Only throttle before selection. Nothing holds a selected stale frame
    // through an artificial wait. HID and decode must run independently.
    pub(crate) fn pace_start(&mut self, wait: impl FnOnce() -> u64) {
        if self.arm == PacedStart
            && (1..8).contains(&self.startup_frames)
            && self.startup_wait.is_none()
            && self.status == "waiting"
        {
            self.startup_wait = Some(wait());
        }
    }

    pub(crate) fn startup_draw(&mut self, frame: i64, at: i64) {
        if self.arm == StartupRedraw
            && self.startup_frames == 1
            && self.events.is_empty()
            && self.status == "waiting"
        {
            self.record("startup_redraw", frame, at, None);
        }
    }

    pub(crate) fn startup_presented(&mut self, frame: i64, at: i64) {
        if self.startup_frames >= 8 {
            return;
        }
        self.startup_frames += 1;
        if let Some(wait) = self.startup_wait.take() {
            self.record("paced_start", frame, at, None);
            let e = self.events.last_mut().unwrap();
            e.wait_us = Some(wait);
            e.completed = true;
            if self.startup_frames == 8 && self.events.len() == 7 {
                self.status = "completed";
            }
        }
    }

    pub(crate) fn observe(&mut self, row: &[i64; 20]) {
        // Only fresh, consecutive, two-image rotation qualifies. Once the
        // third image appears, avoid perturbing an already rotating stream.
        if row[4] == 2 && matches!(self.status, "waiting" | "recheck") {
            self.status = "third_image";
        }
        if row[2] != 1 || !(0..=1).contains(&row[4]) {
            self.last = None;
            self.alternating = 0;
            return;
        }
        self.alternating = if self
            .last
            .is_some_and(|(f, i)| row[1] == f + 1 && row[4] != i)
        {
            self.alternating + 1
        } else {
            1
        };
        self.last = Some((row[1], row[4]));
    }

    // Existing calibrated, retired marks from the GPU backlog probe. Each
    // omission starts an independent sample window. Never omit consecutive IDs.
    pub(crate) fn choose(
        &mut self,
        shown: &[[i64; 9]],
        c: Candidate,
        lag: Option<[i64; 12]>,
    ) -> bool {
        if matches!(self.arm, PacedStart | StartupRedraw)
            || !matches!(self.status, "waiting" | "recheck")
        {
            return false;
        }
        let Some(first) = shown.first() else {
            return false;
        };
        let due = self
            .events
            .last()
            .map_or(first[4] + 3_000_000, |e| e.selected_us + 10_000_000);
        if c.selected_us < due {
            return false;
        }
        if c.selected_us > due + 6_000_000 {
            self.status = "no_stable_window";
            return false;
        }
        let last = shown.last().unwrap();
        if !c.prepared
            || self.alternating < 60
            || !self
                .last
                .is_some_and(|(f, _)| (1..=6).contains(&(c.frame - f)))
            || last[8] != 0
            || last[0] + 1 != c.frame
            || !(8000..=25000).contains(&(c.selected_us - last[3]))
            || !(8000..=25000).contains(&(c.selected_us - last[4]))
        {
            return false;
        }
        let mut lag = lag;
        if let Some(a) = &mut lag {
            a.sort_unstable();
        }
        let median = lag.map(|a| (a[5] + a[6]) / 2);
        let action = match self.arm {
            Drain | DrainRedraw => {
                let Some(a) = lag else {
                    return false;
                };
                let enough = shown.len() >= 60
                    && shown[shown.len() - 60..].windows(2).all(|w| {
                        w[0][8] == 0
                            && w[1][0] == w[0][0] + 1
                            && (8000..=25000).contains(&(w[1][4] - w[0][4]))
                    });
                if !enough {
                    return false;
                }
                let slow = a[2] >= 11_000;
                let fast = a[9] <= 9_000;
                if self.events.is_empty() {
                    if !slow {
                        return false;
                    }
                    "drain"
                } else {
                    let before = self.events[0].median_submit_to_gpu_us.unwrap();
                    if median.unwrap() + 8000 > before {
                        self.status = "insufficient_gain";
                        return false;
                    }
                    if slow && self.events.len() == 1 {
                        "second_drain"
                    } else if fast && self.arm == DrainRedraw {
                        "redraw"
                    } else if fast || slow {
                        self.status = if fast { "cleared" } else { "residual_delay" };
                        return false;
                    } else {
                        return false;
                    }
                }
            }
            Reserve => "reserve",
            Control => "control",
            Redraw => "redraw",
            Double => "double",
            Triple => "triple",
            DoubleReserve => "double_reserve",
            _ => return false,
        };
        self.record(action, c.frame, c.selected_us, median);
        self.status = "scheduled";
        if action == "control" {
            self.events.last_mut().unwrap().completed = true;
            self.status = "completed";
        }
        action.ends_with("drain")
    }

    pub(crate) fn omitted(&mut self, acquire: u64, fence: u64) {
        if let Some(e) = self
            .events
            .last_mut()
            .filter(|e| !e.completed && e.action.ends_with("drain"))
        {
            e.completed = true;
            e.preparation_us = Some([acquire, fence]);
            self.status = "recheck";
            self.last = None;
            self.alternating = 0;
        }
    }

    fn pending(&self, frame: i64) -> Option<&Event> {
        self.events
            .last()
            .filter(|e| !e.completed && e.frame == frame)
    }
    pub(crate) fn redraw_count(&self, frame: i64) -> u8 {
        match self.pending(frame).map(|e| e.action) {
            Some("redraw" | "startup_redraw") => 1,
            Some("double" | "double_reserve") => 2,
            Some("triple") => 3,
            _ => 0,
        }
    }

    pub(crate) fn reserve_due(&self, frame: i64, retained: bool) -> bool {
        self.pending(frame).is_some_and(|e| {
            e.image.is_none()
                && if retained {
                    e.action == "double_reserve" && e.draws == 1
                } else {
                    e.action == "reserve"
                }
        })
    }

    pub(crate) fn reserved(&mut self, image: u8) {
        let e = self.events.last_mut().unwrap();
        e.image = Some(image);
        if e.action == "reserve" {
            e.completed = true;
            self.status = "completed";
        }
    }

    pub(crate) fn redrawn(&mut self, frame: i64) {
        let count = self.redraw_count(frame);
        if count > 0 {
            let e = self.events.last_mut().unwrap();
            e.draws += 1;
            if e.draws == count && (e.action != "double_reserve" || e.image.is_some()) {
                e.completed = true;
                self.status = "completed";
            }
        }
    }
}
