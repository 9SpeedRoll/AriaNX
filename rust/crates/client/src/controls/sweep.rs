//! Opt-in display experiments. No new clocks, waits or draws in normal play.
#![cfg_attr(
    not(all(target_os = "horizon", feature = "switch-media")),
    allow(dead_code)
)]
use super::drain::Candidate;
use serde::Serialize;
mod history;
mod starts;
pub(crate) use starts::{Bank, STARTS};
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod launch;
pub(crate) use history::History;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
pub(crate) use launch::Launch;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Arm {
    Observe,
    Reserve,
    Reserve3,
    Reserve10,
    Reserve60,
    Control,
    Redraw,
    Double,
    Triple,
    DoubleReserve,
    RedrawReserve,
    Drain,
    DrainRedraw,
    DrainReserve,
    PacedStart,
    StartupRedraw,
    StartupReserve,
    DelayedStart,
}
use Arm::*;

const ARMS: [Arm; 17] = [
    Reserve,
    Reserve3,
    Reserve10,
    Reserve60,
    Control,
    Redraw,
    Double,
    Triple,
    DoubleReserve,
    RedrawReserve,
    Drain,
    DrainRedraw,
    DrainReserve,
    PacedStart,
    StartupRedraw,
    StartupReserve,
    DelayedStart,
];

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Baseline {
    Unknown,
    Rotating,
    Low,
    Moderate,
    Severe,
}

impl Baseline {
    fn classify(sorted: &[i64; 12]) -> Self {
        // Ten matching marks. Leave transition bands and stalls unassigned.
        for window in sorted.windows(10) {
            match (window[0], window[9]) {
                (_, ..=9_000) => return Self::Low,
                (11_000.., ..=26_000) => return Self::Moderate,
                (28_000.., ..=35_000) => return Self::Severe,
                _ => (),
            }
        }
        Self::Unknown
    }

    fn index(self) -> Option<usize> {
        match self {
            Self::Low => Some(0),
            Self::Moderate => Some(1),
            Self::Severe => Some(2),
            _ => None,
        }
    }
}

fn shuffle(arms: &mut [Arm], mut seed: u64) {
    for i in (1..arms.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        arms.swap(i, ((seed >> 32) % (i as u64 + 1)) as usize);
    }
}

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
    median_end_us: Option<i64>,
    preparation_us: Option<[u64; 2]>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Sweep {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) starts: Option<starts::Watch>,
    pub(crate) mode: &'static str,
    pub(crate) baseline: Baseline,
    series: u64,
    continue_extended: bool,
    rescue: bool,
    #[serde(skip)]
    history: History,
    #[serde(skip)]
    end_us: Option<i64>,
    pub(crate) arm: Arm,
    pub(crate) status: &'static str,
    events: Vec<Event>,
    #[serde(skip)]
    last: Option<(i64, i64)>,
    #[serde(skip)]
    cyclic: usize,
    #[serde(skip)]
    recent: [i64; 2],
    #[serde(skip)]
    alternating: usize,
    #[serde(skip)]
    startup_frames: u8,
    #[serde(skip)]
    startup_wait: Option<u64>,
}

impl Sweep {
    pub(crate) fn monitor(id: u64) -> Self {
        let mut s = Self::start(id, History::default(), false);
        s.mode = "baseline";
        s
    }
    pub(crate) fn start(id: u64, history: History, extended: bool) -> Self {
        let mut s = Self::adaptive(history.counts);
        s.series = if extended {
            history.series.unwrap_or(id)
        } else {
            id
        };
        s.continue_extended = extended;
        s.history = history;
        s
    }

    pub(crate) fn adaptive(counts: [u64; 3]) -> Self {
        let mut s = Self::pass(0, 1).unwrap();
        s.mode = "adaptive";
        s.arm = Observe;
        s.history.counts = counts;
        s
    }

    fn assign(&self, i: usize) -> Arm {
        let mut arms = [Reserve, Control, Drain, DrainRedraw, DrainReserve];
        let n = if i == 0 {
            arms[2] = Redraw;
            3
        } else {
            5
        };
        let count = self.history.counts[i];
        let block = count / n;
        // Reserve opens the pilot. Shuffle within a block using the same
        // seed across launches, so a rare severe start never consumes a
        // moderate trial and every arm gets one opportunity per block.
        let seed = self.history.seed.wrapping_add(block).wrapping_add(i as u64);
        if self.history.seed != 0 || block != 0 {
            shuffle(&mut arms[usize::from(block == 0)..n as usize], seed);
        }
        arms[(count % n) as usize]
    }

    pub(crate) fn set_end_us(&mut self, samples: Option<[i64; 12]>) {
        self.end_us = samples.map(|mut a| {
            a.sort_unstable();
            (a[5] + a[6]) / 2
        });
    }

    pub(crate) fn measuring(&self) -> bool {
        matches!(self.status, "waiting" | "recheck")
    }

    pub(crate) fn interrupt(&mut self) {
        if self.measuring() || matches!(self.status, "scheduled" | "burst") {
            self.status = "interrupted";
        }
    }

    pub(crate) fn pass(id: u64, attempt: u8) -> Option<Self> {
        let mut arms = ARMS;
        shuffle(&mut arms, id);
        let arm = if attempt == 1 {
            Reserve
        } else {
            *arms.get(attempt.checked_sub(2)? as usize)?
        };
        Some(Self {
            starts: None,
            mode: "extended",
            baseline: Baseline::Unknown,
            series: id,
            continue_extended: true,
            rescue: false,
            history: History::default(),
            end_us: None,
            arm,
            status: "waiting",
            events: Vec::with_capacity(if arm == Reserve60 { 60 } else { 10 }),
            last: None,
            cyclic: 0,
            recent: [-1; 2],
            alternating: 0,
            startup_frames: 0,
            startup_wait: None,
        })
    }

    pub(crate) fn duration_ms(&self) -> u64 {
        if let Some(watch) = &self.starts {
            return if watch.delayed && !watch.bank.check() {
                60_000
            } else {
                15_000
            };
        }
        if matches!(self.mode, "adaptive" | "baseline") {
            return if self.continue_extended {
                65_000
            } else {
                54_000
            };
        }
        match self.arm {
            Drain | DrainRedraw | DrainReserve => 54_000,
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
            median_end_us: self.end_us,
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

    pub(crate) fn first_offset(&self) -> Option<u32> {
        (self.arm == DelayedStart).then_some(8_333)
    }

    pub(crate) fn delayed(&mut self, frame: i64, at: i64, wait: u64, synced: bool) {
        if self.arm != DelayedStart || !self.events.is_empty() {
            return;
        }
        self.record("delayed_start", frame, at, None);
        self.events[0].wait_us = Some(wait);
        self.events[0].completed = synced;
        self.status = if synced {
            "completed"
        } else {
            "vsync_unavailable"
        };
    }

    pub(crate) fn startup_presented(&mut self, frame: i64, at: i64) {
        if self.startup_frames >= 8 {
            return;
        }
        self.startup_frames += 1;
        if self.arm == StartupReserve {
            self.burst(frame, at);
        }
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

    // Called only after a successful fresh Present. The previous reservation
    // was consumed by that draw. Never accumulate images or retry a missed ID.
    pub(crate) fn burst(&mut self, frame: i64, at: i64) {
        if self.arm == StartupReserve && self.startup_frames == 1 && self.events.is_empty() {
            self.record("reserve", frame, at, None);
            self.status = "scheduled";
        } else if self.status == "burst" {
            let last = self.events.last().unwrap();
            if last.frame + 1 != frame || !(0..=50_000).contains(&(at - last.selected_us)) {
                self.status = "burst_interrupted";
                return;
            }
            self.record("reserve", frame, at, None);
            self.status = "scheduled";
        }
    }

    pub(crate) fn observe(&mut self, row: &[i64; 20]) {
        if let Some(watch) = &mut self.starts {
            watch.image(row);
            return;
        }
        // Only fresh, consecutive, two-image rotation qualifies. Once the
        // third image appears, avoid perturbing an already rotating stream.
        if row[4] == 2 && self.measuring() {
            self.status = "third_image";
        }
        if self.status == "third_image" && self.events.is_empty() {
            self.cyclic = if row[2] != 1 || !(0..3).contains(&row[4]) {
                0
            } else if row[4] == self.recent[1] {
                1
            } else if row[4] == self.recent[0] {
                2.min(self.cyclic + 1)
            } else {
                self.cyclic + 1
            };
            self.recent = [self.recent[1], row[4]];
            if self.cyclic >= 60 {
                self.baseline = Baseline::Rotating;
            }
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

    fn can_rescue(&self) -> bool {
        self.continue_extended
            && self.mode == "adaptive"
            && self.baseline == Baseline::Severe
            && matches!(self.arm, Reserve | Control)
    }

    fn primary_done(&mut self) {
        self.status = if self.can_rescue() {
            "recheck"
        } else {
            "completed"
        };
    }

    // Existing calibrated, retired marks from the GPU backlog probe. Each
    // omission starts an independent sample window. Never omit consecutive IDs.
    pub(crate) fn choose(
        &mut self,
        shown: &[[i64; 9]],
        c: Candidate,
        lag: Option<[i64; 12]>,
    ) -> bool {
        if matches!(
            self.arm,
            PacedStart | StartupRedraw | StartupReserve | DelayedStart
        ) || !self.measuring()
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
        // Even after three rechecks leave 20 s of final observation on
        // the extended natural pass (9 + 3 × 12 + 20 = 65 seconds).
        let grace = if self.can_rescue() && !self.events.is_empty() {
            2_000_000
        } else {
            6_000_000
        };
        if c.selected_us > due + grace {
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
        if self.events.is_empty() {
            self.baseline = lag.as_ref().map_or(Baseline::Unknown, Baseline::classify);
            if self.mode == "baseline" {
                if self.baseline != Baseline::Unknown {
                    self.status = "observed";
                }
                return false;
            }
            if self.mode == "adaptive" {
                let Some(i) = self.baseline.index() else {
                    return false;
                };
                if self.end_us.is_none() || !steady(shown) {
                    return false;
                }
                self.arm = self.assign(i);
            }
        }
        // A virtual display reconnect is expensive. Preserve a clean first
        // window, then salvage a persistent severe case on this renderer.
        // Never credit the subsequent recovery to the primary intervention.
        let rescue = self.can_rescue() && !self.events.is_empty();
        let plan = if rescue { DrainRedraw } else { self.arm };
        let action = match plan {
            Drain | DrainRedraw | DrainReserve => {
                let Some(a) = lag else {
                    return false;
                };
                let Some(end) = self.end_us else { return false };
                if !steady(shown) {
                    return false;
                }
                let slow = a[2] >= 11_000;
                let fast = a[9] <= 9_000;
                let drains = &self.events[usize::from(rescue)..];
                if drains.is_empty() {
                    if rescue && Baseline::classify(&a) != Baseline::Severe {
                        self.status = "completed";
                        return false;
                    }
                    if !slow {
                        return false;
                    }
                    self.rescue = rescue;
                    "drain"
                } else {
                    // A shorter GPU queue may simply move latency to the CPU
                    // fence. Verify the whole assembly-to-GPU-end improvement.
                    let before = drains[0].median_end_us.unwrap();
                    if end + 8000 > before {
                        self.status = "insufficient_gain";
                        return false;
                    }
                    if slow && drains.len() == 1 && self.baseline == Baseline::Severe {
                        "second_drain"
                    } else if fast && plan == DrainRedraw {
                        "redraw"
                    } else if fast && plan == DrainReserve {
                        "reserve"
                    } else if fast || slow {
                        self.status = if fast { "low_wait" } else { "residual_delay" };
                        return false;
                    } else {
                        return false;
                    }
                }
            }
            Reserve | Reserve3 | Reserve10 | Reserve60 => "reserve",
            Control => "control",
            Redraw => "redraw",
            Double => "double",
            Triple => "triple",
            DoubleReserve => "double_reserve",
            RedrawReserve => "redraw_reserve",
            _ => return false,
        };
        self.record(action, c.frame, c.selected_us, median);
        self.status = "scheduled";
        if action == "control" {
            self.events.last_mut().unwrap().completed = true;
            self.primary_done();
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
            Some("redraw" | "startup_redraw" | "redraw_reserve") => 1,
            Some("double" | "double_reserve") => 2,
            Some("triple") => 3,
            _ => 0,
        }
    }

    pub(crate) fn reserve_due(&self, frame: i64, retained: bool) -> bool {
        self.pending(frame).is_some_and(|e| {
            e.image.is_none()
                && if retained {
                    matches!(e.action, "double_reserve" | "redraw_reserve") && e.draws == 1
                } else {
                    e.action == "reserve"
                }
        })
    }

    pub(crate) fn reserved(&mut self, image: u8) {
        let e = self.events.last_mut().unwrap();
        e.image = Some(image);
        if matches!(e.action, "reserve" | "redraw_reserve") {
            e.completed = true;
            let target = match self.arm {
                Reserve3 => 3,
                Reserve10 => 10,
                Reserve60 => 60,
                StartupReserve => 8,
                _ => 1,
            };
            if self.events.len() < target {
                self.status = "burst";
            } else {
                self.primary_done();
            }
        }
    }

    pub(crate) fn redrawn(&mut self, frame: i64) {
        let count = self.redraw_count(frame);
        if count > 0 {
            let e = self.events.last_mut().unwrap();
            e.draws += 1;
            if e.draws == count
                && (!matches!(e.action, "double_reserve" | "redraw_reserve") || e.image.is_some())
            {
                e.completed = true;
                self.status = "completed";
            }
        }
    }
}

fn steady(shown: &[[i64; 9]]) -> bool {
    shown.len() >= 60
        && shown[shown.len() - 60..].windows(2).all(|w| {
            w[0][8] == 0 && w[1][0] == w[0][0] + 1 && (8000..=25000).contains(&(w[1][4] - w[0][4]))
        })
}
