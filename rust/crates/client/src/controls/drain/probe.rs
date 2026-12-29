//! Single-stream GPU backlog experiment. All timing decisions use previously
//! retired GPU work. The queue reply and frame age remain independent evidence.
#![cfg_attr(
    not(any(test, all(target_os = "horizon", feature = "switch-media"))),
    allow(dead_code)
)]
use serde::Serialize;

#[derive(Serialize)]
struct Event {
    action: &'static str,
    frame: i64,
    selected_us: i64,
    median_submit_to_gpu_us: i64,
    image_mask: u8,
    completed: bool,
    delay_us: Option<u64>,
    preparation_us: Option<[u64; 2]>,
}

#[derive(Serialize)]
struct Stimulus {
    action: &'static str,
    frame: i64,
    selected_us: i64,
    redraw_frame: Option<i64>,
    preparation_us: Option<[u64; 2]>,
}

#[derive(Serialize)]
pub(crate) struct Probe {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stimuli: Vec<Stimulus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) search: Option<crate::controls::Search>,
    pub(crate) phase: &'static str,
    events: Vec<Event>,
    #[serde(skip)]
    state: State,
}

#[derive(Default)]
struct State {
    // CPU tick * 32 minus GPU tick. GPU counter rate is 614.4 MHz.
    offset: Option<(i64, i64)>,
    lag: [i64; 12],
    // Same slots as lag. Frame ID and calibrated GPU end relative to
    // native Present return, in microseconds. Frame zero means invalid.
    end: [(i64, i64); 12],
    samples: usize,
    latest: i64,
    images: u8,
    after: i64,
    due: i64,
    alternating: usize,
    last_image: Option<i64>,
    last_frame: i64,
    pending_redraw: Option<i64>,
    redraw_retired: bool,
    initial_lag: i64,
    drained_lag: i64,
    stage: Stage,
}

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
impl State {
    fn end_window(&self, shown: &[[i64; 9]], selected_us: i64) -> Option<[i64; 12]> {
        if self.samples < self.end.len() {
            return None;
        }
        let mut ages = [0; 12];
        let mut previous = self.after;
        for offset in 0..self.end.len() {
            let i = (self.samples + offset) % self.end.len();
            let (frame, delta) = self.end[i];
            if frame <= previous {
                return None;
            }
            previous = frame;
            // Skipped IDs and missing rows make an index derived from frame
            // distance unreliable. Only the exact fresh return can anchor it.
            let row = &shown[shown.binary_search_by_key(&frame, |r| r[0]).ok()?];
            if row[8] != 0
                || row[1] <= 0
                || row[1] > row[2]
                || row[2] > row[3]
                || row[3] > row[4]
                || !(0..=2_000_000).contains(&(selected_us - row[4]))
            {
                return None;
            }
            ages[i] = row[4] - row[1] + delta;
            if ages[i] < 0 {
                return None;
            }
        }
        Some(ages)
    }
}

#[derive(Default, Clone, Copy)]
enum Stage {
    #[default]
    Baseline,
    Filled,
    Pulsed,
    Drained,
    Second,
    Refilled,
    Done,
}

impl Probe {
    pub(crate) fn new() -> Self {
        Self {
            stimuli: Vec::with_capacity(6),
            search: None,
            phase: "Baseline",
            events: Vec::with_capacity(8),
            state: State::default(),
        }
    }
    pub(crate) fn drained(&self) -> bool {
        self.events
            .iter()
            .any(|e| e.action == "drain" && e.completed)
    }
    pub(crate) fn rotation_clock(&mut self, ms: u64) {
        if self.search.as_ref().is_some_and(|s| s.sweep.is_some()) {
            if !matches!(self.state.stage, Stage::Done) {
                self.phase = "Display sweep";
            }
            return;
        }
        if self.search.as_ref().is_some_and(|s| s.rotation)
            && !matches!(self.state.stage, Stage::Done)
        {
            let wifi = self.search.as_ref().and_then(|s| s.wifi_redraw);
            self.phase = match ms {
                0..8000 => "Baseline",
                // Wi-Fi can interrupt the 60-frame streak. Both arms get the
                // same longer window and keep at least nine seconds after it.
                8000..16000 if wifi == Some(false) => "Stock marker",
                8000..16000 if wifi == Some(true) => "Redraw only",
                _ if wifi.is_some() => "Observe rotation",
                8000..12000 => "Redraw only",
                22000..26000 => "Gap only",
                36000..40000 => "Gap + redraw",
                _ => "Observe rotation",
            };
        }
    }
    pub(crate) fn fast_start(&self) -> bool {
        self.events
            .first()
            .is_some_and(|e| e.action == "fast_start" && e.completed)
            && self.phase == "Fast start"
    }
    pub(crate) fn can_continue(&self) -> bool {
        if self.search.as_ref().is_some_and(|s| s.sweep.is_some()) {
            return matches!(self.phase, "Display sweep" | "Stream changed");
        }
        if self
            .search
            .as_ref()
            .is_some_and(|s| s.wifi_redraw.is_some())
        {
            // A resync spoils this pass only. The next one gets a new renderer.
            return matches!(
                self.phase,
                "Observe rotation" | "Third image seen" | "Stream changed"
            );
        }
        matches!(
            self.phase,
            "Baseline"
                | "Fast start"
                | "After drain"
                | "Second drain"
                | "GPU wait cleared"
                | "Delay persists"
                | "No stable window"
        ) && self.events.iter().all(|e| e.completed)
    }
}

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
impl Probe {
    pub(crate) fn stop(&mut self, reason: &'static str) {
        if let Some(sweep) = self.search.as_mut().and_then(|s| s.sweep.as_mut()) {
            sweep.interrupt();
        }
        if !matches!(self.state.stage, Stage::Done) || self.fast_start() || self.search.is_some() {
            self.phase = reason;
            self.state.stage = Stage::Done;
        }
    }

    pub(crate) fn observe(&mut self, r: &[i64; 20]) {
        let s = &mut self.state;
        if matches!(s.stage, Stage::Done) {
            return;
        }
        if let Some(sweep) = self.search.as_mut().and_then(|s| s.sweep.as_mut()) {
            sweep.observe(r);
        } else if self.search.as_ref().is_some_and(|s| s.rotation) {
            if r[2] == 8
                && self
                    .stimuli
                    .first()
                    .is_some_and(|e| e.action == "Redraw only" && e.redraw_frame == Some(r[1]))
            {
                s.redraw_retired = true;
            }
            // A retained draw or missing picture breaks the qualifying streak.
            let eligible = r[2] == 1 && (0..=1).contains(&r[4]);
            if r[4] == 2 {
                self.stop("Third image seen");
                return;
            }
            s.alternating = if !eligible {
                0
            } else if s.last_image != Some(r[4]) && r[1] == s.last_frame + 1 {
                s.alternating + 1
            } else {
                1
            };
            s.last_image = Some(r[4]);
            s.last_frame = r[1];
            return;
        }
        // Calibration is sparse and typically on a different row from the draw.
        if r[16] > 0 && r[17] > 0 && (0..=3840).contains(&(r[18] - r[16])) {
            s.offset = Some((r[16], (r[16] + r[18]) * 16 - r[17]));
        }
        if r[2] != 1 || r[1] <= s.after || !(0..3).contains(&r[4]) {
            return;
        }
        s.images |= 1 << r[4];
        if r[14] <= 0 || r[15] <= r[14] || r[8] <= 0 {
            return;
        }
        let Some((at, offset)) = s.offset else { return };
        if r[8].abs_diff(at) > 38_400_000 {
            return;
        }
        let ticks = r[14] + offset - r[8] * 32;
        if !(0..=61_440_000).contains(&ticks) {
            return;
        }
        let i = s.samples % s.lag.len();
        s.lag[i] = ticks * 10 / 6144;
        if let Some(sweep) = self.search.as_mut().and_then(|s| s.sweep.as_mut()) {
            sweep.sample_start(r, s.lag[i]);
        }
        if self.search.as_ref().is_some_and(|s| s.sweep.is_some()) {
            // Align the native Present return with the owner's return, as in
            // switch-display-sweep.mjs. GPU end may precede either return.
            // Allow half the maximum calibration bracket plus 1 us rounding.
            let end = r[15] + offset;
            s.end[i] = if r[11] >= r[8]
                && r[13] >= r[11]
                && (end - r[13] * 32) * 10 <= 101 * 6144
                && r[19] == 0
            {
                (r[1], (end - r[11] * 32) * 10 / 6144)
            } else {
                (0, 0)
            };
        }
        s.samples += 1;
        s.latest = r[1];
    }

    pub(crate) fn take_redraw(&mut self, frame: i64) -> bool {
        !matches!(self.state.stage, Stage::Done) && self.state.pending_redraw.take() == Some(frame)
    }

    fn rotation_step(&mut self, shown: &[[i64; 9]], c: super::Candidate) -> bool {
        let Some(last) = shown.last() else {
            return false;
        };
        if let Some(e) = self
            .stimuli
            .last_mut()
            .filter(|e| e.action == "Gap + redraw" && e.redraw_frame.is_none())
        {
            // Never carry an interrupted pair over to another picture.
            if e.preparation_us.is_some()
                && c.frame == e.frame + 1
                && last[0] == e.frame - 1
                && (8000..=25000).contains(&(c.selected_us - e.selected_us))
            {
                e.redraw_frame = Some(last[0]);
                self.state.pending_redraw = Some(c.frame);
            }
            return false;
        }
        if !matches!(
            self.phase,
            "Stock marker" | "Gap only" | "Redraw only" | "Gap + redraw"
        ) || (matches!(self.phase, "Gap only" | "Gap + redraw") && !self.state.redraw_retired)
            || self.stimuli.iter().any(|e| e.action == self.phase)
            || self.state.alternating < 60
            || !(1..=6).contains(&(c.frame - self.state.last_frame))
            || c.frame != last[0] + 1
            || !(8000..=25000).contains(&(c.selected_us - last[3]))
            || !(8000..=25000).contains(&(c.selected_us - last[4]))
            || last[8] != 0
        {
            return false;
        }
        let redraw = self.phase == "Redraw only";
        self.stimuli.push(Stimulus {
            action: self.phase,
            frame: c.frame,
            selected_us: c.selected_us,
            redraw_frame: redraw.then_some(last[0]),
            preparation_us: None,
        });
        if redraw {
            self.state.pending_redraw = Some(c.frame);
        }
        matches!(self.phase, "Gap only" | "Gap + redraw")
    }

    pub(crate) fn choose(&mut self, shown: &[[i64; 9]], c: super::Candidate) -> bool {
        use Stage::*;
        if matches!(self.state.stage, Done) {
            return false;
        }
        if let Some(sweep) = self.search.as_mut().and_then(|s| s.sweep.as_mut()) {
            if !sweep.measuring() {
                return false;
            }
            let s = &mut self.state;
            let lag =
                (s.samples >= 12 && (1..=24).contains(&(c.frame - s.latest))).then_some(s.lag);
            sweep.set_end_us(lag.and_then(|_| s.end_window(shown, c.selected_us)));
            if sweep.choose(shown, c, lag) {
                s.after = c.frame;
                s.samples = 0;
                return true;
            }
            return false;
        }
        if self.search.as_ref().is_some_and(|s| s.rotation) {
            return self.rotation_step(shown, c);
        }
        if self.events.last().is_some_and(|e| !e.completed) {
            self.stop("Action interrupted");
            return false;
        }
        let Some(first) = shown.first() else {
            return false;
        };
        let sweep = self.search.as_ref().is_some_and(|s| s.attempt > 1);
        let s = &mut self.state;
        let due = if s.due == 0 {
            if sweep {
                first[4] + 3_000_000
            } else {
                first[4] + 8_000_000
            }
        } else {
            s.due
        };
        if c.selected_us < due {
            return false;
        }
        if c.selected_us > due + 2_000_000 || c.selected_us - first[4] > 60_000_000 {
            self.stop("No stable window");
            return false;
        }
        if shown.len() < 60
            || s.samples < 12
            || !(1..=24).contains(&(c.frame - s.latest))
            || s.images.count_ones() < 2
        {
            return false;
        }
        let recent = &shown[shown.len() - 60..];
        let last = recent.last().unwrap();
        if c.frame != last[0] + 1
            || !(8_000..=25_000).contains(&(c.selected_us - last[3]))
            || recent.iter().any(|r| r[8] != 0 || r[0] < 0)
            || recent
                .windows(2)
                .any(|p| p[1][0] != p[0][0] + 1 || !(8_000..=25_000).contains(&(p[1][4] - p[0][4])))
        {
            return false;
        }
        let mut lag = s.lag;
        lag.sort_unstable();
        let median = (lag[5] + lag[6]) / 2;
        // Ten out of twelve marks must agree. A single bad draw cannot arm.
        let slow = lag[2] >= 11_000;
        let fast = lag[9] <= 4_000;
        let (action, stage, phase) = match s.stage {
            Baseline | Filled | Pulsed if slow => {
                s.initial_lag = median;
                ("drain", Drained, "After drain")
            }
            Baseline if fast && self.search.is_some() => ("fast_start", Done, "Fast start"),
            Baseline if fast => ("fill", Filled, "After fill"),
            Filled if fast => ("delay", Pulsed, "After delay"),
            Pulsed if fast => ("no_backlog", Done, "No backlog"),
            Drained if slow && median + 8_000 <= s.initial_lag => {
                ("second_drain", Second, "Second drain")
            }
            Drained | Second
                if fast && median + 8_000 <= s.initial_lag && self.search.is_some() =>
            {
                ("cleared", Done, "GPU wait cleared")
            }
            Drained | Second if fast && median + 8_000 <= s.initial_lag => {
                s.drained_lag = median;
                ("refill", Refilled, "After refill")
            }
            Refilled if slow && median >= s.drained_lag + 8_000 => {
                ("final_drain", Done, "After final drain")
            }
            Refilled if fast => ("no_reversal", Done, "No reversal"),
            Drained | Second if slow => ("residual_delay", Done, "Delay persists"),
            _ => return false,
        };
        let skip = action.ends_with("drain");
        self.events.push(Event {
            action,
            frame: c.frame,
            selected_us: c.selected_us,
            median_submit_to_gpu_us: median,
            image_mask: s.images,
            completed: matches!(stage, Done) && !skip,
            delay_us: None,
            preparation_us: None,
        });
        s.stage = stage;
        s.due = c.selected_us
            + if sweep {
                3_000_000
            } else if matches!(stage, Filled | Pulsed) {
                8_000_000
            } else {
                10_000_000
            };
        s.after = c.frame;
        s.samples = 0;
        s.images = 0;
        self.phase = phase;
        skip
    }

    pub(crate) fn omitted(&mut self, acquire: u64, fence: u64) {
        if let Some(sweep) = self.search.as_mut().and_then(|s| s.sweep.as_mut()) {
            sweep.omitted(acquire, fence);
            return;
        }
        if let Some(e) = self.stimuli.last_mut() {
            e.preparation_us = Some([acquire, fence]);
            return;
        }
        if let Some(e) = self.events.last_mut() {
            e.preparation_us = Some([acquire, fence]);
            e.completed = true;
        }
    }

    pub(crate) fn delay(&mut self, wait: impl FnOnce(u64) -> u64) {
        if let Some(e) = self
            .events
            .last_mut()
            .filter(|e| e.action == "delay" && !e.completed)
        {
            e.delay_us = Some(wait(12000));
            e.completed = true;
        }
    }

    pub(crate) fn repeat(&self, shown: &[[i64; 9]]) -> Option<super::Repeat> {
        let e = self.events.last()?;
        if e.completed || e.frame != shown.last()?[0] || matches!(self.state.stage, Stage::Done) {
            return None;
        }
        match e.action {
            "fill" => Some(super::Repeat::Restore),
            "refill" => Some(super::Repeat::Refill),
            _ => None,
        }
    }

    pub(crate) fn completed_repeat(&mut self) {
        if let Some(e) = self.events.last_mut() {
            e.completed = true;
        }
    }
}

#[cfg(test)]
mod sweep_replay;

#[cfg(test)]
mod tests {
    use super::super::Candidate;
    use super::*;
    #[test]
    fn probe_rotation_does_not_compound_stalls_or_replay_missed_steps() {
        let mut p = Probe::new();
        let mut s = crate::controls::Search::first();
        s.rotation = true;
        p.search = Some(s);
        let shown = [[10, 0, 0, 100_000, 101_000, 0, 0, 0, 0]];
        let sample = |frame, selected_us| Candidate {
            frame,
            selected_us,
            submitted_us: 0,
            decoded_us: 0,
            prepared: true,
        };
        p.rotation_clock(8000);
        assert!(!p.choose(&shown, sample(11, 116667)));
        p.state.alternating = 60;
        p.state.last_frame = 8;
        for c in [
            sample(11, 102_000),
            sample(11, 140_000),
            sample(12, 116_667),
        ] {
            assert!(!p.choose(&shown, c));
        }
        assert!(p.stimuli.is_empty());
        p.rotation_clock(18000);
        assert!(!p.choose(&shown, sample(11, 116_667)));
        p.rotation_clock(22000);
        assert!(!p.choose(&shown, sample(11, 155_000)));
        p.delay(|_| unreachable!());
        p.stop("Stream changed");
        p.rotation_clock(36000);
        assert!(!p.choose(&shown, sample(11, 116_667)));
        assert!(p.stimuli.is_empty());
    }
    #[test]
    fn probe_wifi_arms_share_one_trigger_and_differ_only_by_the_redraw() {
        for redraw in [false, true] {
            let mut p = Probe::new();
            let mut s = crate::controls::Search::first();
            s.rotation = true;
            s.wifi_redraw = Some(redraw);
            p.search = Some(s);
            let shown = [[10, 0, 0, 100_000, 101_000, 0, 0, 0, 0]];
            let c = || Candidate {
                frame: 11,
                selected_us: 116_667,
                submitted_us: 0,
                decoded_us: 0,
                prepared: true,
            };
            p.state.alternating = 60;
            p.state.last_frame = 8;
            p.rotation_clock(7999);
            assert!(!p.choose(&shown, c()) && p.stimuli.is_empty());
            p.rotation_clock(15_999);
            assert!(!p.choose(&shown, c()));
            assert_eq!(p.stimuli.len(), 1);
            assert_eq!(p.stimuli[0].redraw_frame, redraw.then_some(10));
            assert_eq!(p.take_redraw(11), redraw);
            assert!(!p.choose(&shown, c()) && p.stimuli.len() == 1);
            for ms in [16_000, 22_000, 24_999] {
                p.rotation_clock(ms);
                assert_eq!(p.phase, "Observe rotation");
                assert!(!p.choose(&shown, c()));
            }
            assert!(p.can_continue());
            p.stop("Menu opened");
            assert!(!p.can_continue());
            p.stop("Stream changed");
            assert!(p.can_continue());
        }
    }
    #[test]
    fn probe_rotation_requires_the_requested_redraw_to_retire_before_omission() {
        for (kind, frame, slot, expect_gap) in [
            (1, 62, 0, false),
            (8, 61, 0, false),
            (8, 62, 2, false),
            (8, 62, 0, true),
        ] {
            let mut p = Probe::new();
            let mut search = crate::controls::Search::first();
            search.rotation = true;
            p.search = Some(search);
            let sample = |frame| Candidate {
                frame,
                selected_us: 116667,
                submitted_us: 0,
                decoded_us: 0,
                prepared: true,
            };
            p.state.alternating = 60;
            p.state.last_frame = 60;
            p.rotation_clock(8000);
            assert!(!p.choose(&[[62, 0, 0, 100000, 100500, 0, 0, 0, 0]], sample(63)));
            assert!(p.take_redraw(63));
            let mut mark = [0; 20];
            mark[1] = frame;
            mark[2] = kind;
            mark[4] = slot;
            p.observe(&mark);
            for i in 63..=124 {
                mark[1] = i;
                mark[2] = 1;
                mark[4] = i % 2;
                p.observe(&mark);
            }
            p.rotation_clock(22000);
            assert_eq!(
                p.choose(&[[126, 0, 0, 100000, 100500, 0, 0, 0, 0]], sample(127)),
                expect_gap
            );
        }
    }
    #[test]
    fn probe_rotation_stops_on_third_image_and_never_replays_a_broken_pair() {
        for third in [false, true] {
            let mut p = Probe::new();
            let mut s = crate::controls::Search::first();
            s.rotation = true;
            p.search = Some(s);
            p.rotation_clock(36000);
            p.state.redraw_retired = true;
            let shown = [[62, 0, 0, 100000, 100500, 0, 0, 0, 0]];
            let sample = |frame, selected_us| Candidate {
                frame,
                selected_us,
                submitted_us: 0,
                decoded_us: 0,
                prepared: true,
            };
            for i in 1..=60 {
                let mut r = [0; 20];
                r[1] = i;
                r[2] = 1;
                r[4] = if third && i == 60 { 2 } else { i % 2 };
                p.observe(&r);
                if i == 59 {
                    assert!(!p.choose(&shown, sample(63, 116667)));
                }
            }
            assert_eq!(p.choose(&shown, sample(63, 116667)), !third);
            if !third {
                p.omitted(2, 0);
            }
            assert!(!p.choose(&shown, sample(64, 200000)));
            assert!(!p.take_redraw(64));
            assert!(!p.choose(&shown, sample(65, 216667)));
            assert!(!p.take_redraw(65));
            if third {
                assert_eq!(p.phase, "Third image seen");
                assert!(p.stimuli.is_empty());
            }
        }
    }
    fn replay(shown: &[[i64; 9]], gpu: &[[i64; 20]]) -> Vec<&'static str> {
        run(shown, gpu, false)
    }
    fn run(shown: &[[i64; 9]], gpu: &[[i64; 20]], search: bool) -> Vec<&'static str> {
        let mut p = Probe::new();
        if search {
            p.search = Some(crate::controls::Search::first());
        }
        let mut j = 0;
        for (i, f) in shown.iter().enumerate() {
            while gpu.get(j).is_some_and(|r| r[1] + 3 <= f[0]) {
                p.observe(&gpu[j]);
                j += 1;
            }
            let c = Candidate {
                frame: f[0],
                submitted_us: f[1],
                decoded_us: f[2],
                selected_us: f[3],
                prepared: true,
            };
            if p.choose(&shown[..i], c) {
                p.omitted(0, 0);
                continue;
            }
            p.delay(|us| us);
            p.delay(|_| unreachable!());
            if p.repeat(&shown[..=i]).is_some() {
                p.completed_repeat();
            }
        }
        assert!(p.events.iter().all(|e| e.completed));
        p.events.iter().map(|e| e.action).collect()
    }

    #[test]
    fn probe_reversal_and_false_positives() {
        let mut shown = Vec::new();
        let mut gpu = Vec::new();
        for i in 1..3901 {
            let t = i * 1_000_000 / 60;
            shown.push([i, t - 8000, t - 5000, t, t + 300, 0, 0, 0, 0]);
            let cpu = 1_000_000 + i * 320_000;
            let mut r = [0; 20];
            r[1] = i;
            r[2] = 1;
            r[4] = i % 3;
            r[8] = cpu;
            if i % 60 == 0 {
                r[16] = cpu;
                r[17] = cpu * 32 + 12345;
                r[18] = cpu + 2;
            }
            gpu.push(r);
        }
        let timed = |lag: fn(i64) -> i64| {
            gpu.iter()
                .map(|&row| {
                    let mut r = row;
                    if r[1] % 6 == 1 {
                        r[14] = r[8] * 32 + 12345 + lag(r[1]) * 6144 / 10;
                        r[15] = r[14] + 614400;
                    }
                    r
                })
                .collect::<Vec<_>>()
        };
        assert!(replay(&shown, &gpu).is_empty());
        let slow = timed(|_| 32000);
        assert_eq!(run(&shown, &timed(|_| 340), true), ["fast_start"]);
        assert_eq!(
            run(
                &shown,
                &timed(|i| if i <= 482 {
                    32000
                } else if i <= 1083 {
                    16000
                } else {
                    340
                }),
                true
            ),
            ["drain", "second_drain", "cleared"]
        );
        assert_eq!(
            run(&shown, &timed(|i| if i <= 482 { 16000 } else { 340 }), true),
            ["drain", "cleared"]
        );
        assert!(run(&shown, &timed(|_| 7500), true).is_empty());
        assert_eq!(replay(&shown, &slow), ["drain", "residual_delay"]);
        assert_eq!(
            replay(&shown, &timed(|i| if i == 451 { 32000 } else { 340 })),
            ["fill", "delay", "no_backlog"]
        );
        assert_eq!(
            replay(
                &shown,
                &timed(|i| match i {
                    0..=482 => 32000,
                    483..=1083 => 16000,
                    1084..=1684 => 340,
                    _ => 32000,
                })
            ),
            ["drain", "second_drain", "refill", "final_drain"]
        );
        let mut stale = slow.clone();
        for r in &mut stale[80..] {
            r[17] = 0;
        }
        assert!(replay(&shown, &stale).is_empty());
        for r in shown.iter_mut().step_by(40) {
            r[4] += 30000;
        }
        assert!(replay(&shown, &slow).is_empty());
        assert!(replay(&shown.iter().step_by(2).copied().collect::<Vec<_>>(), &slow).is_empty());
    }

    #[test]
    #[ignore = "Requires local Alpha 23 USB recordings"]
    fn probe_usb_replay() {
        for (id, expected) in [
            (1798360485, vec!["drain", "residual_delay"]),
            (1798360579, vec!["fill", "delay", "no_backlog"]),
        ] {
            let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("../../../dist/benchmark-{id}/benchmark_{id}.json"));
            let mut d: serde_json::Value =
                serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
            let mut shown: Vec<[i64; 9]> = serde_json::from_value(d["presented"].take()).unwrap();
            shown.retain(|f| f[8] == 0);
            let gpu: Vec<[i64; 20]> = serde_json::from_value(d["gpu"].take()).unwrap();
            let actions = replay(&shown, &gpu);
            println!("{id} {actions:?}");
            assert_eq!(actions, expected);
            let search = run(&shown, &gpu, true);
            println!("search {id} {search:?}");
            if id == 1798360485 {
                assert_eq!(search, ["drain", "residual_delay"])
            } else {
                assert_eq!(search, ["fast_start"])
            }
        }
    }
}
