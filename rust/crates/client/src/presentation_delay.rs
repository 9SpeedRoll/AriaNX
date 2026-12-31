//! Recover sustained display latency without sleeping, dropping compressed
//! video or forcing a GPU wait. Only retired timestamp pairs inform a skip.
//! The caller supplies fresh presentations and interrupts on a mode change,
//! generation change, fallback, or another controller's intervention.

const SAMPLES: usize = 12;
const MAX_AGE_US: u64 = 2_000_000;
// Vary the spacing without adding a timer, polling or random state.
const RETRY_GAPS_US: [u64; 3] = [500_000, 650_000, 800_000];
const EPISODE_LIMIT: usize = RETRY_GAPS_US.len() + 1;
const PASSIVE_US: u64 = 10_000_000;
const EXPIRE_US: u64 = 6_000_000;
use crate::hud::{gpu_wait, GpuTime};
mod watch;
use watch::Watch;
mod retry;
use retry::Retry;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Stats {
    pub detected: bool,
    pub skipped: u8,
    pub baseline_us: Option<u64>,
    pub recent_us: Option<u64>,
    pub reason: &'static str,
}

impl Stats {
    fn initial(period: u64) -> Self {
        Self {
            reason: if period == 0 {
                "unmatched_rate"
            } else {
                "observing"
            },
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy)]
struct Return {
    frame: i32,
    at: u64,
    assembly: u64,
}

#[derive(Clone, Copy, Default)]
struct Sample {
    at: u64,
    wait: u64,
    age: u64,
}

// CPU ticks run at 19.2 MHz and deko3d timestamps at 614.4 MHz. Match
// controls/drain/probe.rs, including the 200 us calibration bracket limit.
#[derive(Clone, Copy)]
pub(crate) struct Calibration {
    cpu: i64,
    offset: i128,
}

impl Calibration {
    pub(crate) fn read(r: &[i64; 20]) -> Option<Self> {
        if r[16] <= 0 || r[17] <= 0 || r[18] < r[16] || r[18] - r[16] > 3840 {
            return None;
        }
        Some(Self {
            cpu: r[16],
            offset: (i128::from(r[16]) + i128::from(r[18])) * 16 - i128::from(r[17]),
        })
    }

    pub(crate) fn wait_us(self, r: &[i64; 20]) -> Option<u32> {
        if r[8] <= 0
            || self.cpu.abs_diff(r[8]) > 38_400_000
            || r[11] < r[8]
            || r[13] < r[11]
            || r[14] <= 0
            || r[15] <= r[14]
        {
            return None;
        }
        let wait = i128::from(r[14]) + self.offset - i128::from(r[8]) * 32;
        let end = i128::from(r[15]) + self.offset;
        if !(0..=61_440_000).contains(&wait) || (end - i128::from(r[13]) * 32) * 10 > 101 * 6144 {
            return None;
        }
        Some((wait * 10 / 6144) as u32)
    }

    /// The same wait for the HUD, with the draw and the CPU calls beside it.
    /// Both ends of the draw share a clock, so they need no offset.
    pub(crate) fn time(self, r: &[i64; 20]) -> Option<GpuTime> {
        let wait_us = self.wait_us(r)?;
        let us = |ticks: i64, per_10_us| {
            let ticks = u64::try_from(ticks).ok()?;
            u32::try_from(ticks * 10 / per_10_us).ok()
        };
        Some(GpuTime {
            wait_us,
            draw_us: us(r[15] - r[14], 6144)?,
            submit_us: us(r[10] - r[8], 192)?,
            present_us: us(r[11] - r[10], 192)?,
        })
    }

    fn sample(self, r: &[i64; 20], shown: Return) -> Option<Sample> {
        let wait = u64::from(self.wait_us(r)?);
        let end = i128::from(r[15]) + self.offset;
        // Align native Present return to the matching owner's return. GPU
        // completion can be earlier, so keep this delta signed.
        let delta = (end - i128::from(r[11]) * 32) * 10 / 6144;
        let age = i128::from(shown.at - shown.assembly) + delta;
        Some(Sample {
            at: shown.at,
            wait,
            age: age.try_into().ok()?,
        })
    }
}

#[derive(Default)]
struct Rotation {
    last: Option<(i32, i64)>,
    previous: Option<i64>,
    count: u32,
    marks: [Sample; SAMPLES],
    next: usize,
    len: usize,
}

impl Rotation {
    fn image(&mut self, frame: i32, image: i64) {
        if let Some((id, last)) = self.last {
            if frame > id && last != image {
                if self.previous.is_none_or(|other| other == image) {
                    self.count = self.count.saturating_add(1);
                } else {
                    // Start a new alternating pair on any third image.
                    self.count = 2;
                    self.len = 0;
                }
                self.previous = Some(last);
            } else {
                self.count = 1;
                self.previous = None;
                self.len = 0;
            }
        } else {
            self.count = 1;
        }
        self.last = Some((frame, image));
    }

    fn push(&mut self, sample: Sample) {
        self.marks[self.next] = sample;
        self.next = (self.next + 1) % SAMPLES;
        self.len = (self.len + 1).min(SAMPLES);
    }

    fn recent(&self, frames: u32, now: u64) -> bool {
        self.count >= frames
            && self.len == SAMPLES
            && now.wrapping_sub(self.marks[self.next].at) <= MAX_AGE_US
            && now.wrapping_sub(self.marks[(self.next + SAMPLES - 1) % SAMPLES].at) <= 250_000
    }

    fn elevated(&self, threshold: u64) -> bool {
        self.marks.iter().filter(|s| s.wait >= threshold).count() >= 10
    }

    fn median_age(&self) -> u64 {
        let mut ages = self.marks.map(|s| s.age);
        ages.sort_unstable();
        ages[5].midpoint(ages[6])
    }

    fn median_wait(&self) -> u64 {
        let mut waits = self.marks.map(|s| s.wait);
        waits.sort_unstable();
        waits[5].midpoint(waits[6])
    }
}

enum Phase {
    Observing,
    Verify(u64),
    Passive(u64),
    Cooling(u64),
}

// Fixed-size renderer history. Only the benchmark writer serializes it.
#[derive(Clone, Copy, Default, serde::Serialize)]
pub(crate) struct Evidence {
    // The watches describe the most recent episode only.
    episode: u32,
    retry_at_us: Option<u64>,
    opened_at_frame: Option<i32>,
    detected_frame: Option<i32>,
    first_skip: Option<(i32, u64)>,
    first_early_candidate: Option<(i32, u64, u64, u32)>,
    last_early_candidate: Option<(i32, u64, u64, u32)>,
    first_full_streak: Option<(i32, u64, u64, u32)>,
    verification: Option<(i32, u64, u64, u32)>,
    cooldown_blocks: u32,
    redraw_blocks: u32,
    interrupted_after_frame: Option<i32>,
    cooldown: [Option<Watch>; EPISODE_LIMIT],
    #[cfg(any(test, feature = "switch-display-sweep"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reservation_trial: Option<ReserveReport>,
}

pub(crate) struct PresentationDelay {
    paused: bool,
    pub(crate) evidence: Evidence,
    period: u64,
    frames: u32,
    phase: Phase,
    retry: Retry,
    stats: Stats,
    rotation: Rotation,
    calibration: Option<Calibration>,
    // Two command slots may still own pictures when the owner records a
    // return. Never join by position alone. The native trace FIFO holds 8.
    returns: [Option<Return>; 16],
    last: Option<(i32, u64, u64)>,
    steady: u32,
    display: Waits,
}

// Display only. The detector's window clears whenever a third image rotates,
// so a healthy stream would never have a reading to show.
#[derive(Default)]
struct Waits {
    marks: [Option<GpuTime>; 5],
    count: usize,
    at: u64,
}

impl Waits {
    fn push(&mut self, at: u64, gpu: GpuTime) {
        if at.saturating_sub(self.at) > 1_000_000 {
            self.count = 0;
        }
        self.at = at;
        self.marks.rotate_left(1);
        self.marks[4] = Some(gpu);
        self.count = (self.count + 1).min(5);
    }

    // Take every part from the frame with the median wait.
    fn median(&self) -> Option<GpuTime> {
        let mut marks = self.marks;
        marks.sort_unstable_by_key(|gpu| gpu.map(|gpu| gpu.wait_us));
        marks[2].filter(|_| self.count == 5)
    }
}

impl PresentationDelay {
    pub(crate) fn new(fps: i32, refresh_x100: i32) -> Self {
        let refresh = refresh_x100.max(1) as u64;
        let matched =
            fps > 0 && refresh_x100 > 0 && (fps as u64 * 100).abs_diff(refresh) * 500 <= refresh;
        let period = if matched {
            gpu_wait::period_us(refresh_x100)
        } else {
            0
        };
        Self {
            period,
            paused: false,
            frames: fps.max(1) as u32,
            phase: Phase::Observing,
            retry: Retry::default(),
            stats: Stats::initial(period),
            evidence: Evidence::default(),
            rotation: Rotation::default(),
            calibration: None,
            returns: [None; 16],
            last: None,
            steady: 0,
            display: Waits::default(),
        }
    }

    /// The middle of the last five retired samples, or None once they go stale.
    pub(crate) fn recent_gpu(&self) -> Option<GpuTime> {
        let now = self.last.map_or(self.display.at, |(_, _, at)| at);
        self.display
            .median()
            .filter(|_| now.saturating_sub(self.display.at) <= 1_000_000)
    }

    fn recent_wait_us(&self) -> Option<u64> {
        self.recent_gpu().map(|gpu| u64::from(gpu.wait_us))
    }

    pub(crate) fn set_active(&mut self, allowed: bool) -> bool {
        if !allowed && !self.paused && self.tracking() {
            self.interrupt();
        }
        self.paused = !allowed;
        allowed && self.tracking()
    }

    /// The menu's words for the current phase. A finished watch keeps its
    /// result after the cooldown, so never report that on its own.
    pub(crate) fn status(&self) -> &'static str {
        if !self.tracking() {
            return "Unavailable";
        }
        if self.paused {
            return "Paused";
        }
        let wait = self.recent_wait_us();
        let high = wait.is_some_and(|us| us >= gpu_wait::high_us(self.period));
        match self.phase {
            Phase::Verify(_) | Phase::Passive(_) => "Checking",
            Phase::Cooling(_) if wait.is_some_and(|us| us < gpu_wait::elevated_us(self.period)) => {
                "Delay cleared"
            }
            Phase::Cooling(_) => "Waiting to retry",
            Phase::Observing if high => "Delay detected",
            Phase::Observing => "Watching",
        }
    }

    pub(crate) fn cooldown_seconds(&self, now_us: u64) -> Option<u64> {
        match self.phase {
            Phase::Cooling(until) if !self.paused && until > now_us => {
                Some((until - now_us).div_ceil(1_000_000))
            }
            _ => None,
        }
    }

    pub(crate) fn stats(&self) -> Stats {
        self.stats
    }

    pub(crate) fn outcomes(&self) -> [Option<&'static str>; EPISODE_LIMIT] {
        self.evidence
            .cooldown
            .each_ref()
            .map(|w| w.as_ref().map(|w| w.result))
    }

    fn watch_index(&self) -> usize {
        self.evidence
            .cooldown
            .iter()
            .rposition(Option::is_some)
            .unwrap()
    }

    fn active_watch(&mut self) -> Option<&mut Watch> {
        match self.phase {
            Phase::Verify(_) | Phase::Passive(_) => {
                let index = self.watch_index();
                self.evidence.cooldown[index].as_mut()
            }
            _ => None,
        }
    }

    pub(crate) fn tracking(&self) -> bool {
        self.period != 0
    }

    // Refine a matched session without rearming an unmatched stream or
    // discarding the rolling skip budget on each VI measurement.
    #[cfg(any(test, feature = "switch-display-clock"))]
    pub(crate) fn update_display_refresh(&mut self, refresh_x100: i32) {
        if self.tracking() {
            self.period = gpu_wait::period_us(refresh_x100);
        }
    }

    pub(crate) fn verifying(&self) -> bool {
        matches!(self.phase, Phase::Verify(_))
    }

    // The trace keeps its first detection even if a natural gap clears it.
    // Only a current episode owns the submission decision.
    pub(crate) fn suppress_redraw(&self) -> bool {
        match self.phase {
            Phase::Observing => {
                self.stats.detected
                    && self.last.is_some_and(|(_, _, at)| {
                        self.rotation.recent(self.frames, at)
                            && self.rotation.elevated(gpu_wait::high_us(self.period))
                    })
            }
            Phase::Verify(_) => true,
            Phase::Cooling(_) | Phase::Passive(_) => false,
        }
    }

    pub(crate) fn renderer_opened(&mut self) {
        self.clear_window();
        self.display = Waits::default();
        self.calibration = None;
        // Reopening invalidates the measurements, not the stream's skip budget.
        if !matches!(self.phase, Phase::Cooling(_)) {
            self.phase = Phase::Observing;
        }
        self.retry.clear_healthy();
        self.stats = Stats::initial(self.period);
        self.evidence = Evidence::default();
        if let Phase::Cooling(until) = self.phase {
            self.evidence.retry_at_us = Some(until);
        }
    }

    fn clear_window(&mut self) {
        self.rotation = Rotation::default();
        self.returns.fill(None);
        self.last = None;
        self.steady = 0;
    }

    fn finish(&mut self, reason: &'static str, now: u64) {
        self.stats.reason = reason;
        let until = self.retry.after(now, reason);
        self.evidence.retry_at_us = Some(until);
        self.phase = Phase::Cooling(until);
        self.clear_window();
        self.calibration = None;
    }

    // A manual skip invalidates the before/after comparison. Do not
    // treat it as a failed automatic attempt or move an existing deadline.
    pub(crate) fn manual_skip(&mut self) {
        if let Some(watch) = self.active_watch() {
            watch.result = "interrupted";
            self.evidence.interrupted_after_frame = self.last.map(|x| x.0);
        }
        if !matches!(self.phase, Phase::Cooling(_)) {
            self.phase = Phase::Observing;
            let skipped = self.stats.skipped;
            self.stats = Stats::initial(self.period);
            self.stats.skipped = skipped;
        }
        self.clear_window();
        self.display = Waits::default();
        self.calibration = None;
    }

    pub(crate) fn interrupt(&mut self) {
        if let Some(w) = self.active_watch() {
            w.result = "interrupted";
        }
        // Without a last picture these samples would never age out.
        self.display = Waits::default();
        self.retry.clear_healthy();
        if let Phase::Verify(start) | Phase::Passive(start) = self.phase {
            self.evidence.interrupted_after_frame = self.last.map(|x| x.0);
            self.finish("interrupted", self.last.map_or(start, |x| x.2));
        }
        if self.last.is_some() {
            self.clear_window();
        }
        self.calibration = None;
    }

    fn timely(&self, gap: u64) -> bool {
        (self.period / 2..=self.period * 3 / 2).contains(&gap)
    }

    pub(crate) fn submitted(
        &mut self,
        frame: i32,
        selected_us: u64,
        presented_us: u64,
        assembly_us: u64,
    ) {
        if !self.tracking() {
            return;
        }
        if frame < 0 || assembly_us == 0 || assembly_us > selected_us || selected_us > presented_us
        {
            self.interrupt();
            return;
        }
        self.evidence.opened_at_frame.get_or_insert(frame);
        // If a later skip cannot be verified, keep observing the last
        // for the original ten seconds, including late rebounds.
        if let Phase::Verify(start) = self.phase {
            if self.evidence.cooldown[1].is_some() && presented_us.wrapping_sub(start) > EXPIRE_US {
                self.phase = Phase::Passive(start);
            }
        }
        // A healthy three-image rotation can remove every opportunity to
        // skip again. Still finish the measurement on the owner's clock.
        match self.phase {
            Phase::Passive(start) if presented_us.wrapping_sub(start) >= PASSIVE_US => {
                let index = self.watch_index();
                let result = self.evidence.cooldown[index]
                    .as_mut()
                    .unwrap()
                    .finish(presented_us, self.period / 2);
                self.finish(result, presented_us);
                return;
            }
            Phase::Verify(start) if presented_us.wrapping_sub(start) > EXPIRE_US => {
                self.evidence.cooldown[0]
                    .as_mut()
                    .unwrap()
                    .finish(presented_us, self.period / 2);
                self.finish("expired", presented_us);
                return;
            }
            Phase::Cooling(until) if selected_us >= until => {
                self.clear_window();
                self.calibration = None;
                self.phase = Phase::Observing;
                self.evidence.retry_at_us = None;
                let skipped = self.stats.skipped;
                self.stats = Stats::initial(self.period);
                self.stats.skipped = skipped;
            }
            _ => {}
        }
        let follows = self.last.is_some_and(|(id, _, at)| {
            id.checked_add(1) == Some(frame) && selected_us >= at && self.timely(presented_us - at)
        });
        self.steady = if follows {
            self.steady.saturating_add(1)
        } else {
            1
        };
        self.last = Some((frame, selected_us, presented_us));
        self.returns[frame as usize % 16] = Some(Return {
            frame,
            at: presented_us,
            assembly: assembly_us,
        });
    }

    pub(crate) fn retired(&mut self, r: &[i64; 20]) -> Option<GpuTime> {
        if self.paused || !self.tracking() {
            return None;
        }
        if r[16] != 0 {
            self.calibration = Calibration::read(r);
        }
        let Ok(frame) = i32::try_from(r[1]) else {
            self.rotation = Rotation::default();
            return None;
        };
        if r[2] != 1 || r[19] != 0 || !(0..3).contains(&r[4]) || frame < 0 {
            self.rotation = Rotation::default();
            return None;
        }
        let Some(shown) = self.returns[frame as usize % 16].filter(|s| s.frame == frame) else {
            self.rotation = Rotation::default();
            return None;
        };
        self.rotation.image(frame, r[4]);
        if r[14] == 0 && r[15] == 0 {
            return None;
        }
        let Some(sample) = self.calibration.and_then(|c| c.sample(r, shown)) else {
            self.rotation.len = 0;
            return None;
        };
        let half = self.period / 2;
        if let Some(w) = self.active_watch() {
            w.observe(sample, half);
        }
        self.rotation.push(sample);
        let timing = self.calibration.and_then(|c| c.time(r));
        if let Some(gpu) = timing {
            self.display.push(sample.at, gpu);
        }
        if matches!(self.phase, Phase::Cooling(_) | Phase::Observing) {
            self.retry.observe(sample.at, sample.wait < self.period / 4);
        }
        if !self.stats.detected
            && matches!(self.phase, Phase::Observing)
            && self.rotation.recent(self.frames, shown.at)
            && self.rotation.elevated(gpu_wait::high_us(self.period))
        {
            self.evidence.detected_frame = Some(frame);
            self.stats.detected = true;
            self.stats.reason = "two_image_delay";
        }
        timing
    }

    pub(crate) fn blocked(&mut self, cooling: bool) {
        let count = if cooling {
            &mut self.evidence.cooldown_blocks
        } else {
            &mut self.evidence.redraw_blocks
        };
        *count = count.saturating_add(1);
    }

    // Keep the original full-window diagnostics separate from rapid retries.
    fn shadow(&mut self, frame: i32, selected_us: u64) {
        if self.steady < self.frames.div_ceil(2)
            || !self.rotation.recent(self.frames, selected_us)
            || !self.last.is_some_and(|(id, selected, at)| {
                id.checked_add(1) == Some(frame)
                    && self.timely(selected_us.wrapping_sub(selected))
                    && self.timely(selected_us.wrapping_sub(at))
            })
        {
            return;
        }
        let age = self.rotation.median_age();
        let row = (frame, selected_us, age, self.steady);
        if self.steady >= self.frames {
            self.evidence.first_full_streak.get_or_insert(row);
        }
        if self
            .stats
            .baseline_us
            .unwrap_or_default()
            .saturating_sub(age)
            >= self.period / 2
            && self.rotation.elevated(self.period * 2 / 3)
        {
            self.evidence.first_early_candidate.get_or_insert(row);
            self.evidence.last_early_candidate = Some(row);
        }
    }

    /// Consume at most one selected picture now. Never defer a scheduled
    /// skip across a hitch, renderer reset, stale calibration or fallback.
    pub(crate) fn should_skip(&mut self, frame: i32, selected_us: u64) -> bool {
        if self.paused || self.period == 0 || !self.stats.detected {
            return false;
        }
        match self.phase {
            Phase::Cooling(_) | Phase::Passive(_) => return false,
            Phase::Verify(first) => {
                let since = selected_us.wrapping_sub(first);
                if since > EXPIRE_US {
                    if self.evidence.cooldown[1].is_some() {
                        self.phase = Phase::Passive(first);
                        return false;
                    }
                    self.evidence.cooldown[0]
                        .as_mut()
                        .unwrap()
                        .finish(selected_us, self.period / 2);
                    self.finish("expired", selected_us);
                    return false;
                }
                self.shadow(frame, selected_us);
                if since < RETRY_GAPS_US[self.watch_index()] {
                    return false;
                }
            }
            Phase::Observing => {}
        }
        let high = gpu_wait::high_us(self.period);
        let half = self.frames.div_ceil(2);
        let rapid = if self.verifying()
            && self.steady >= half
            && self.rotation.count >= half
            && self.rotation.len >= 5
        {
            self.active_watch()
                .and_then(|w| w.severe_window(selected_us, high))
        } else {
            None
        };
        if (rapid.is_none()
            && (self.steady < self.frames || !self.rotation.recent(self.frames, selected_us)))
            || !self.last.is_some_and(|(id, selected, at)| {
                id.checked_add(1) == Some(frame)
                    && self.timely(selected_us.wrapping_sub(selected))
                    && self.timely(selected_us.wrapping_sub(at))
            })
        {
            return false;
        }
        let (wait, after) =
            rapid.unwrap_or_else(|| (self.rotation.median_wait(), self.rotation.median_age()));
        let index;
        if let Some(before) = self.stats.baseline_us {
            // A shorter GPU wait can just have moved time to a CPU fence.
            // Require improved age unless a fresh severe plateau persists.
            self.evidence.verification = Some((frame, selected_us, after, self.steady));
            self.stats.recent_us = Some(after);
            index = self.watch_index() + 1;
            let mut watch = self.evidence.cooldown[index - 1].unwrap();
            let result = watch.finish(selected_us, self.period / 2);
            let gained = before.saturating_sub(after) >= self.period / 2;
            let residual = self.period * 2 / 3;
            let latest = self.rotation.marks[(self.rotation.next + SAMPLES - 1) % SAMPLES];
            let delayed =
                rapid.is_some() || (self.rotation.elevated(residual) && latest.wait >= residual);
            let tolerance = self.period / 8;
            let plateau = rapid.is_some()
                && after <= before.saturating_add(tolerance)
                && watch.plateau(high, tolerance);
            if !(plateau || (gained && result == "improved" && delayed)) {
                if index > 1 {
                    // Keep the live watch open, but never reconsider this skip.
                    if let Phase::Verify(start) = self.phase {
                        self.phase = Phase::Passive(start);
                    }
                } else {
                    self.evidence.cooldown[0] = Some(watch);
                    let reason = if !gained {
                        "insufficient_gain"
                    } else if result != "improved" {
                        result
                    } else {
                        "no_sustained_delay"
                    };
                    self.finish(reason, selected_us);
                }
                return false;
            }
            self.evidence.cooldown[index - 1] = Some(watch);
            if !self.retry.spend_followup(selected_us) {
                self.finish("rate_limited", selected_us);
                return false;
            }
            self.stats.reason =
                ["first_drain", "second_drain", "third_drain", "fourth_drain"][index];
            // Below this wait even a half-refresh gain would leave too
            // little residual delay to justify another skip.
            self.phase =
                if index + 1 < EPISODE_LIMIT && wait >= self.period / 2 + self.period * 2 / 3 {
                    self.stats.baseline_us = Some(after);
                    Phase::Verify(selected_us)
                } else {
                    Phase::Passive(selected_us)
                };
        } else {
            if !self.rotation.elevated(gpu_wait::high_us(self.period)) {
                return false;
            }
            if !self.retry.spend(selected_us) {
                self.finish("rate_limited", selected_us);
                return false;
            }
            index = 0;
            self.evidence = Evidence {
                episode: self.evidence.episode.saturating_add(1),
                opened_at_frame: self.evidence.opened_at_frame,
                detected_frame: self.evidence.detected_frame,
                cooldown_blocks: self.evidence.cooldown_blocks,
                redraw_blocks: self.evidence.redraw_blocks,
                #[cfg(any(test, feature = "switch-display-sweep"))]
                reservation_trial: self.evidence.reservation_trial,
                ..Evidence::default()
            };
            self.stats.baseline_us = Some(after);
            self.evidence.first_skip = Some((frame, selected_us));
            self.phase = Phase::Verify(selected_us);
            self.stats.reason = "first_drain";
        }
        self.evidence.cooldown[index] = Some(Watch::new(selected_us, wait, after));
        self.stats.skipped = self.stats.skipped.saturating_add(1);
        self.clear_window();
        true
    }
}

#[cfg(any(test, feature = "switch-display-sweep"))]
mod reservation;
#[cfg(all(target_os = "horizon", feature = "switch-display-sweep"))]
pub(crate) use reservation::ReturnTrial;
#[cfg(any(test, feature = "switch-display-sweep"))]
pub(crate) use reservation::{ReserveReport, ReserveTrial};

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn row(i: i32, at: u64, image: i64, wait_us: u64) -> [i64; 20] {
        let mut r = [0; 20];
        let submit = (at * 192 / 10) as i64;
        r[1] = i64::from(i);
        r[2] = 1;
        r[4] = image;
        r[8] = submit;
        r[10] = submit + 1920;
        r[11] = submit + 19_200;
        r[13] = submit + 1_920_000;
        r[14] = submit * 32 + (wait_us * 6144 / 10) as i64;
        r[15] = r[14] + 614_400;
        r[16] = r[13];
        r[17] = r[16] * 32;
        r[18] = r[16];
        r
    }

    fn send(d: &mut PresentationDelay, i: i32, wait_us: u64, age_at_present: u64) {
        let t = 1_000_000 + d.period.max(1) * i as u64;
        d.submitted(i, t, t + 1000, t + 1000 - age_at_present);
        let mut r = row(i, t, 1 + i64::from(i % 2), wait_us);
        if i % (d.frames / 10).max(1) as i32 != 0 {
            r[14..16].fill(0);
        }
        d.retired(&r);
    }

    fn severe() -> PresentationDelay {
        let mut d = PresentationDelay::new(60, 6000);
        for i in 0..=78 {
            send(&mut d, i, 32_000, 15_000);
        }
        assert!(d.stats().detected && d.suppress_redraw());
        d
    }

    fn skip(d: &mut PresentationDelay, frame: i32) -> bool {
        d.should_skip(frame, 1_000_000 + frame as u64 * d.period)
    }

    #[test]
    fn paused_watch_cannot_spend_old_evidence_on_resume() {
        let mut d = PresentationDelay::new(60, 6000);
        for i in 0..=78 {
            assert!(d.set_active(true));
            send(&mut d, i, 32_000, 15_000);
        }
        assert_eq!(d.status(), "Delay detected");
        assert!(!d.set_active(false));
        assert_eq!(d.status(), "Paused");
        assert!(!skip(&mut d, 79));
        assert!(d.set_active(true));
        assert!(!skip(&mut d, 79));
        for i in 79..=157 {
            send(&mut d, i, 32_000, 15_000);
        }
        assert!(skip(&mut d, 158));
    }

    #[test]
    fn status_and_wait_follow_the_current_phase() {
        let mut d = PresentationDelay::new(60, 6000);
        assert_eq!((d.status(), d.recent_wait_us()), ("Watching", None));
        for i in 0..=78 {
            send(&mut d, i, 32_000, 15_000);
        }
        assert_eq!(d.status(), "Delay detected");
        // The fixture draws for 614,400 GPU ticks, exactly 1 ms.
        assert_eq!(
            d.recent_gpu(),
            Some(GpuTime {
                wait_us: 32_000,
                draw_us: 1000,
                submit_us: 100,
                present_us: 900,
            })
        );
        assert!(skip(&mut d, 79));
        for i in 80..199 {
            send(&mut d, i, 1_000, 15_000);
            assert_eq!(d.status(), "Checking");
        }
        assert!(!skip(&mut d, 199));
        send(&mut d, 200, 1_000, 15_000);
        assert_eq!(d.status(), "Delay cleared");
        // The watch succeeded, but the delay came back during the cooldown.
        for i in 201..280 {
            send(&mut d, i, 32_000, 15_000);
        }
        assert_eq!(d.status(), "Waiting to retry");
        let until = d.evidence.retry_at_us.unwrap();
        assert_eq!(d.cooldown_seconds(until - 9_999_999), Some(10));
        assert_eq!(d.cooldown_seconds(until - 1), Some(1));
        assert_eq!(d.cooldown_seconds(until), None);
        // A reading from before a quiet spell is not the wait now.
        let t = 1_000_000 + 900 * d.period;
        d.submitted(900, t, t + 1000, t);
        assert_eq!(d.recent_wait_us(), None);
        // Nor is one from before an interruption.
        let mut d = severe();
        assert!(d.recent_gpu().is_some());
        d.interrupt();
        assert_eq!(d.recent_gpu(), None);
        assert_eq!(PresentationDelay::new(0, 0).status(), "Unavailable");
    }

    #[test]
    fn manual_skips_neither_spend_automatic_attempts_nor_move_cooldown() {
        let mut d = severe();
        for _ in 0..12 {
            d.manual_skip();
        }
        assert!(!skip(&mut d, 79));
        for i in 80..160 {
            send(&mut d, i, 32_000, 15_000);
        }
        assert!(skip(&mut d, 160));
        d.manual_skip();
        assert_eq!(d.stats().skipped, 1);
        assert_eq!(d.outcomes()[0], Some("interrupted"));
        assert!(matches!(d.phase, Phase::Observing));
        assert_eq!(d.evidence.retry_at_us, None);
        for n in 1..6 {
            assert!(d.retry.spend(n * 20_000_000));
            d.manual_skip();
        }
        assert!(!d.retry.spend(120_000_000));
        d.finish("rate_limited", 120_000_000);
        let deadline = d.evidence.retry_at_us.unwrap();
        for _ in 0..10 {
            d.manual_skip();
            assert_eq!(d.evidence.retry_at_us, Some(deadline));
            assert_eq!(d.cooldown_seconds(deadline - 1), Some(1));
        }
        assert!(d.retry.spend(deadline));
    }

    #[test]
    fn rapid_retries_stop_on_relief_or_worsening_and_respect_the_stream_budget() {
        for (wait, age) in [(2_000, 15_000), (32_000, 19_000), (37_000, 15_000)] {
            let mut d = severe();
            assert!(skip(&mut d, 79));
            for i in 80..300 {
                assert!(!skip(&mut d, i));
                send(&mut d, i, wait, age);
            }
        }
        let mut d = PresentationDelay::new(60, 6000);
        let mut ids = Vec::new();
        for i in 0..6000 {
            if skip(&mut d, i) {
                ids.push(i);
            } else {
                send(&mut d, i, 32_000, 15_000);
            }
        }
        assert_eq!(&ids[..4], &[67, 98, 137, 185]);
        assert!(ids[4] - ids[3] >= 1200);
        assert_eq!(ids.len(), 6);
    }

    #[test]
    fn severe_retry_spacing() {
        // Delay the caller's next eligible decision. The detector must still
        // reject every retry without fresh severe samples.
        for limit in 2..=EPISODE_LIMIT {
            for spacing in ["fast", "fixed", "jitter"] {
                let mut totals = [0u64; 4];
                let mut hits = [0; 2];
                for seed in 0..64 {
                    for scenario in 0..4 {
                        let mut d = PresentationDelay::new(60, 6000);
                        let mut ids = Vec::new();
                        let mut next = 0;
                        let mut clear = false;
                        let mut rng = seed as u32 + 1;
                        for i in 0..=1200 {
                            if ids.len() < limit && i >= next && skip(&mut d, i) {
                                ids.push(i);
                                rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
                                next = i + match spacing {
                                    "fixed" => 45,
                                    "jitter" => 31 + (rng >> 16) as i32 % 29,
                                    _ => 1,
                                };
                                clear = match scenario {
                                    0 => ids.len() == 3,
                                    1 => ids.len() == 4,
                                    2 => (i + seed) % 31 < 6,
                                    _ => false,
                                };
                            } else {
                                send(&mut d, i, if clear { 2000 } else { 32000 }, 15000);
                            }
                        }
                        assert!(ids.windows(2).all(|p| p[1] - p[0] >= 31));
                        if scenario == 3 && spacing == "fast" {
                            assert_eq!(ids, [67, 98, 137, 185][..limit]);
                        }
                        if scenario < 2 {
                            assert_eq!(ids.len(), limit.min(scenario + 3));
                            totals[scenario] += *ids.last().unwrap() as u64;
                        } else if scenario == 2 {
                            hits[0] += usize::from(clear);
                            hits[1] += ids.len();
                        } else {
                            assert_eq!(ids.len(), limit);
                            totals[3] += ids.len() as u64;
                        }
                    }
                }
                println!("limit {limit} {spacing} last ID if 3/4 needed {}/{} phase hits/skips {hits:?} stuck skips {}", totals[0]/64, totals[1]/64, totals[3]/64);
            }
        }
    }

    #[test]
    fn recovery_replay() {
        for case in [
            "steady",
            "step",
            "floor",
            "rebound",
            "sparse",
            "stall",
            "burst",
            "recovered",
        ] {
            let mut d = PresentationDelay::new(60, 6000);
            let mut ids = Vec::new();
            let mut ages = Vec::new();
            let mut gaps = Vec::new();
            let mut last = None;
            for i in 0..=1200 {
                if case == "stall" && (180..600).contains(&i)
                    || case == "burst" && (160..520).contains(&i) && i % 5 == 0
                {
                    continue;
                }
                if skip(&mut d, i) {
                    ids.push(i);
                    continue;
                }
                let wait = match case {
                    "steady" => 2_000,
                    "recovered" if ids.len() >= 2 => 2_000,
                    "rebound" if i >= 175 => 33_000,
                    "floor" if ids.len() >= 2 => 13_000,
                    _ => 33_000u64.saturating_sub(ids.len() as u64 * 10_000),
                };
                if case == "sparse" && i > 139 && i % 30 != 0 {
                    let t = 1_000_000 + i as u64 * d.period;
                    d.submitted(i, t, t + 1000, t - 14_000);
                } else {
                    send(&mut d, i, wait, 15_000);
                }
                ages.push(wait + 15_000);
                if let Some(prev) = last {
                    gaps.push((i - prev) as u64 * d.period);
                }
                last = Some(i);
            }
            let summary = |v: &mut Vec<u64>| {
                v.sort_unstable();
                (
                    v[v.len() / 2],
                    v.iter().sum::<u64>() as f64 / v.len() as f64,
                    v[(99 * v.len()).div_ceil(100) - 1],
                )
            };
            let hitches: Vec<_> = gaps.iter().copied().filter(|&v| v > 25_000).collect();
            println!(
                "{case} {ids:?} age {:?} gaps {:?} hitches {} total {} worst {:?}",
                summary(&mut ages),
                summary(&mut gaps),
                hitches.len(),
                hitches.iter().sum::<u64>(),
                hitches.iter().max()
            );
            assert!(ids.windows(2).all(|pair| pair[1] - pair[0] >= 60));
            match case {
                "steady" => assert!(ids.is_empty()),
                "step" | "floor" => assert_eq!(ids, [67, 139, 211]),
                _ => assert_eq!(ids, [67, 139]),
            }
        }
    }

    #[test]
    fn three_second_rebound() {
        let mut d = PresentationDelay::new(60, 6000);
        let mut skips = Vec::new();
        for i in 0..=4800 {
            if skip(&mut d, i) {
                skips.push(i);
            } else {
                let wait = if skips.first().is_some_and(|first| i - first < 180) {
                    11_500
                } else {
                    28_300
                };
                send(&mut d, i, wait, 15_000);
            }
        }
        assert_eq!(skips, [67, 139, 1411, 1442, 1481, 1529]);
        println!("three-second rebound, selected frames omitted {skips:?}");
    }

    #[test]
    fn early_gain_then_relapse_is_observed_without_an_extra_skip() {
        let mut d = severe();
        assert!(skip(&mut d, 79));
        for i in 80..199 {
            assert!(!skip(&mut d, i));
            send(&mut d, i, if i < 130 { 17_000 } else { 32_000 }, 15_000);
        }
        assert!(!skip(&mut d, 199));
        assert_eq!(d.stats().reason, "rebounded");
        assert_eq!(d.outcomes(), [Some("rebounded"), None, None, None]);
        assert_eq!(d.stats().skipped, 1);
        assert_eq!(d.evidence.first_early_candidate.unwrap().2, 32_000);
        assert!(d.evidence.last_early_candidate.unwrap().0 < 199);
        assert_eq!(d.evidence.verification.unwrap().0, 151);
        d.renderer_opened();
        assert!(d.evidence.first_skip.is_none() && d.evidence.verification.is_none());
    }

    #[test]
    fn gain_is_measured_across_the_whole_pipeline() {
        for (residual, age, expected) in [
            (22_000, 7_000, "second_drain"),
            (22_000, 24_000, "insufficient_gain"),
            (32_000, 15_000, "second_drain"),
            (5_000, 7_000, "no_sustained_delay"),
        ] {
            let mut d = severe();
            assert!(skip(&mut d, 79));
            assert_eq!(d.stats().baseline_us, Some(47_000));
            for i in 80..199 {
                send(&mut d, i, residual, age);
            }
            assert_eq!(skip(&mut d, 199), expected == "second_drain");
            assert_eq!(d.stats().reason, expected);
            assert_eq!(d.verifying(), expected == "second_drain");
            assert_eq!(d.suppress_redraw(), expected == "second_drain");
            assert_eq!(d.stats().recent_us, Some(residual + age));
            for i in 200..if expected == "second_drain" { 801 } else { 790 } {
                send(&mut d, i, 32_000, 15_000);
                assert!(!skip(&mut d, i));
            }
            assert!(matches!(d.phase, Phase::Cooling(_)));
            if expected == "second_drain" {
                let result = if residual == 32_000 {
                    ["unchanged", "unchanged"]
                } else {
                    ["improved", "worse"]
                };
                assert_eq!(d.outcomes()[..2], result.map(Some));
            }
        }
    }

    #[test]
    fn cooldown_remembers_a_rebound_even_if_the_last_window_looks_good() {
        for (during, expected) in [(32_000, "rebounded"), (45_000, "worse")] {
            let mut d = severe();
            assert!(skip(&mut d, 79));
            for i in 80..199 {
                send(
                    &mut d,
                    i,
                    if (115..145).contains(&i) {
                        during
                    } else {
                        16_000
                    },
                    15_000,
                );
            }
            assert!(!skip(&mut d, 199));
            assert_eq!(d.stats().reason, expected);
            assert_eq!(d.stats().skipped, 1);
            assert_eq!(d.outcomes(), [Some(expected), None, None, None]);
            d.renderer_opened();
            assert_eq!(d.outcomes(), [None; EPISODE_LIMIT]);
        }
    }

    #[test]
    fn one_spike_does_not_poison_the_cooldown_and_passive_watch_cannot_skip() {
        let mut d = severe();
        assert!(skip(&mut d, 79));
        for i in 80..199 {
            send(&mut d, i, if i == 120 { 60_000 } else { 16_000 }, 15_000);
        }
        assert!(skip(&mut d, 199));
        for i in 200..801 {
            send(&mut d, i, if i < 400 { 300 } else { 16_000 }, 15_000);
            assert!(!skip(&mut d, i));
        }
        assert_eq!(
            d.outcomes(),
            [Some("improved"), Some("rebounded"), None, None]
        );
        assert_eq!(d.stats().skipped, 2);
        assert!(matches!(d.phase, Phase::Cooling(_)));
    }

    #[test]
    fn rebound_rearms_only_on_new_evidence_and_can_verify_again() {
        let mut d = severe();
        assert!(skip(&mut d, 79));
        for i in 80..199 {
            send(&mut d, i, if i < 130 { 16_000 } else { 32_000 }, 15_000);
        }
        assert!(!skip(&mut d, 199));
        assert_eq!(d.outcomes()[0], Some("rebounded"));
        let until = 1_000_000 + 199 * d.period + 10_000_000;
        assert_eq!(d.evidence.retry_at_us, Some(until));
        for i in 199..871 {
            assert!(!skip(&mut d, i));
            send(&mut d, i, 32_000, 15_000);
            if i < 859 {
                assert!(!d.suppress_redraw());
            }
        }
        assert!(d.suppress_redraw());
        assert!(skip(&mut d, 871));
        assert!(d.verifying());
        assert_eq!(d.evidence.episode, 2);
        assert_eq!(d.outcomes(), [Some("watching"), None, None, None]);
        for i in 872..991 {
            send(&mut d, i, 16_000, 15_000);
        }
        assert!(skip(&mut d, 991));
        assert!(!d.verifying());
        assert_eq!(d.stats.skipped, 3);
        assert_eq!(
            d.outcomes(),
            [Some("improved"), Some("watching"), None, None]
        );
        for i in 992..=1591 {
            send(&mut d, i, 32_000, 15_000);
        }
        assert_eq!(d.outcomes()[1], Some("worse"));
        assert_eq!(
            d.evidence.retry_at_us,
            Some(1_001_000 + 1591 * d.period + 30_000_000)
        );
    }

    #[test]
    fn reopening_does_not_refund_the_six_skip_budget() {
        let mut d = severe();
        for i in 0..6 {
            assert!(d.retry.spend(i * 20_000_000));
        }
        d.renderer_opened();
        for i in 6600..6680 {
            send(&mut d, i, 32_000, 15_000);
        }
        assert!(d.suppress_redraw());
        assert!(!skip(&mut d, 6680));
        assert_eq!(d.stats.reason, "rate_limited");
        assert_eq!(d.evidence.retry_at_us, Some(600_000_000));
        d.renderer_opened();
        assert!(!d.suppress_redraw());
        assert_eq!(d.evidence.retry_at_us, Some(600_000_000));
    }

    #[test]
    fn dashboard_uses_only_fresh_marks_and_expires_them() {
        let mut hud = crate::hud::Hud::default();
        let mut r = row(4, 1_000_000, 1, 31_900);
        hud.gpu_row(None, true, &r);
        assert_eq!(hud.gpu_latest.map(|g| g.wait_us), Some(31_900));
        r[2] = 2;
        r[14] += 6144;
        hud.gpu_row(None, true, &r);
        assert_eq!(hud.gpu_latest.map(|g| g.wait_us), Some(31_900));
        hud.gpu_latest = None;
        let mut later = row(5, 1_250_000, 0, 340);
        later[16..19].fill(0);
        hud.gpu_row(None, true, &later);
        assert_eq!(hud.gpu_latest.map(|g| g.wait_us), Some(340));
        hud.gpu_latest = None;
        let mut stale = row(6, 4_000_000, 1, 12_000);
        stale[16..19].fill(0);
        hud.gpu_row(None, true, &stale);
        assert_eq!(hud.gpu_latest.map(|g| g.wait_us), None);
        hud.reset_gpu_reading();
        hud.gpu_row(None, true, &later);
        assert_eq!(hud.gpu_latest.map(|g| g.wait_us), None);
    }

    #[test]
    fn a_typical_sample_keeps_every_part_of_one_frame() {
        let mut waits = Waits::default();
        let mut push = |i: u64, wait_us, draw_us| {
            let gpu = GpuTime {
                wait_us,
                draw_us,
                ..Default::default()
            };
            waits.push(i * 100_000, gpu);
            waits.median().map(|g| (g.wait_us, g.draw_us))
        };
        for (i, wait, draw) in [(1, 300, 9000), (2, 32_000, 800), (3, 500, 1100)] {
            assert_eq!(push(i, wait, draw), None);
        }
        assert_eq!(push(4, 60_000, 700), None);
        assert_eq!(push(5, 400, 1300), Some((500, 1100)));
        // Quiet for over a second. Old samples must not join the new ones.
        assert_eq!(push(16, 700, 900), None);
    }

    #[test]
    fn unsampled_and_uncomparable_rows_give_no_gpu_time() {
        let good = row(4, 1_000_000, 1, 31_900);
        let clock = Calibration::read(&good).unwrap();
        assert_eq!(clock.time(&good).unwrap().draw_us, 1000);
        // Zero stamps, a reversed pair, a stale clock, a missing fence.
        for (index, value) in [
            (14, 0),
            (15, 0),
            (15, good[14]),
            (15, good[14] - 1),
            (8, good[8] + 80_000_000),
            (8, 0),
            (13, 0),
        ] {
            let mut r = good;
            r[index] = value;
            assert_eq!(clock.time(&r), None, "{index} {value}");
        }
        // A Present start outside its own call hides the reading, but delay
        // recovery never used that mark and must keep its sample.
        for value in [good[8] - 1, good[11] + 1920] {
            let mut r = good;
            r[10] = value;
            assert_eq!(clock.time(&r), None);
            assert_eq!(clock.wait_us(&r), Some(31_900));
        }
        for (index, value) in [(16, 0), (17, 0), (18, good[16] - 1), (18, good[16] + 3841)] {
            let mut r = good;
            r[index] = value;
            assert!(Calibration::read(&r).is_none(), "{index} {value}");
        }
    }

    #[test]
    fn past_detection_does_not_block_other_recovery() {
        let mut d = severe();
        for i in 79..=100 {
            send(&mut d, i, 1_000, 8_000);
        }
        assert!(d.stats().detected && d.tracking() && !d.suppress_redraw());
        assert!(!skip(&mut d, 101));
        let mut d = severe();
        d.interrupt();
        assert!(d.stats().detected && d.tracking() && !d.suppress_redraw());
    }

    #[test]
    fn expired_interrupted_or_stale_evidence_cannot_trigger() {
        let mut d = severe();
        assert!(!skip(&mut d, 90));
        assert!(!d.should_skip(79, 1_000_000 + 78 * d.period + 1000));
        assert!(!d.should_skip(79, 1_000_000 + 85 * d.period));
        assert!(skip(&mut d, 79));
        d.interrupt();
        assert_eq!(d.stats().reason, "interrupted");
        assert_eq!(d.outcomes(), [Some("interrupted"), None, None, None]);
        assert!(matches!(d.phase, Phase::Cooling(_)) && !d.suppress_redraw());
        assert_eq!(d.stats().skipped, 1);
        d.renderer_opened();
        assert!(!d.stats().detected && !d.suppress_redraw());
        let mut d = severe();
        assert!(skip(&mut d, 79));
        assert!(!skip(&mut d, 1100));
        assert_eq!(d.stats().reason, "expired");
        let mut d = severe();
        for i in 79..100 {
            let t = 1_000_000 + d.period * i as u64;
            d.submitted(i, t, t + 1000, t - 7000);
        }
        assert!(!skip(&mut d, 100));
    }

    #[test]
    fn gaps_bad_marks_and_redraws_invalidate_the_opportunity() {
        let mut d = severe();
        send(&mut d, 80, 32_000, 15_000);
        assert!(!skip(&mut d, 81));
        for (index, value) in [
            (1, 32),
            (2, 8),
            (4, 7),
            (13, 0),
            (14, i64::MAX),
            (16, 1),
            (18, i64::MAX),
            (19, 1),
        ] {
            let mut d = severe();
            let at = 1_000_000 + 79 * d.period;
            let mut r = row(79, at, 2, 32_000);
            r[index] = value;
            d.submitted(79, at, at + 1000, at - 7500);
            d.retired(&r);
            assert!(!skip(&mut d, 80), "{index}");
        }
    }

    #[test]
    fn switch_refresh_tracks_vi_without_enabling_skips_for_30_fps() {
        let nominal = gpu_wait::SWITCH_NOMINAL_X100;
        let mut full = PresentationDelay::new(60, nominal);
        let mut half = PresentationDelay::new(30, nominal);
        for (pulse_ns, period_us) in [
            (0, 16_667),
            (16_683_333, 16_683),
            (33_333_333, 16_667),
            (16_666_667, 16_667),
        ] {
            let refresh = gpu_wait::switch_refresh_x100(pulse_ns);
            full.update_display_refresh(refresh);
            half.update_display_refresh(refresh);
            assert_eq!(full.period, period_us);
            assert!(!half.tracking());
        }
    }

    #[test]
    fn source_refresh_and_gpu_time_must_agree() {
        for (fps, hz, wait, eligible) in [
            (60, 6000, 11_000, false),
            (60, 5994, 32_000, true),
            (30, 6000, 55_000, false),
            (30, 3000, 32_000, false),
            (30, 3000, 55_000, true),
            (0, 0, 32_000, false),
        ] {
            let mut d = PresentationDelay::new(fps, hz);
            for i in 0..=78 {
                send(&mut d, i, wait, 25_000);
            }
            assert_eq!(skip(&mut d, 79), eligible, "{hz}/{fps}/{wait}");
        }
    }

    #[test]
    #[ignore = "Set ARIA_MENU_BENCH to a menu-open benchmark JSON with sustained GPU wait"]
    fn menu_first_omission() {
        let file = std::env::var("ARIA_MENU_BENCH").unwrap();
        let mut data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let shown: Vec<[i64; 9]> = serde_json::from_value(data["presented"].take()).unwrap();
        let gpu: Vec<[i64; 20]> = serde_json::from_value(data["gpu"].take()).unwrap();
        assert!(shown.iter().all(|p| p[8] == 1));
        // Vary the assumed retirement lag. Stop at the first decision
        // because an actual omission would change the rest of this trace.
        for lag in 1..=3 {
            let mut d = PresentationDelay::new(60, 6000);
            d.renderer_opened();
            let mut rows = gpu.iter().peekable();
            let first = shown
                .iter()
                .find(|p| {
                    assert!(d.set_active(true));
                    while rows.peek().is_some_and(|r| r[1] <= p[0] - lag) {
                        d.retired(rows.next().unwrap());
                    }
                    if d.suppress_redraw() && d.should_skip(p[0] as i32, p[3] as u64) {
                        return true;
                    }
                    d.submitted(p[0] as i32, p[3] as u64, p[4] as u64, p[1] as u64);
                    false
                })
                .expect("sustained wait should trigger recovery");
            println!(
                "lag {lag}, frame {}, +{} us",
                first[0],
                first[3] - shown[0][3]
            );
        }
    }

    #[test]
    #[ignore = "Requires the 42 local Alpha 28 Test 9 Switch traces"]
    fn test9_hardware_first_omission() {
        use std::{fs, path::Path};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dist/a28t9/ftp122");
        let mut count = 0;
        let mut eligible = Vec::new();
        for file in fs::read_dir(dir).unwrap() {
            let file = file.unwrap();
            let name = file.file_name().into_string().unwrap();
            if !name.starts_with("display_sweep_") || !name.ends_with(".json") {
                continue;
            }
            let mut data: serde_json::Value =
                serde_json::from_slice(&fs::read(file.path()).unwrap()).unwrap();
            assert_eq!(data["version"], "2.0.0-alpha.28.test.9");
            let run = &mut data["runs"][0];
            let shown: Vec<[i64; 9]> = serde_json::from_value(run["presented"].take()).unwrap();
            let gpu: Vec<[i64; 20]> = serde_json::from_value(run["drain"]["gpu"].take()).unwrap();
            let mut d = PresentationDelay::new(60, 6000);
            d.renderer_opened();
            let mut rows = gpu.iter().peekable();
            for p in shown {
                // Approximate the two command slots. A replay cannot tell us
                // how the next frames would behave after an actual omission.
                while rows.peek().is_some_and(|r| r[1] < p[0] - 1) {
                    d.retired(rows.next().unwrap());
                }
                if d.should_skip(p[0] as i32, p[3] as u64) {
                    let mut parts = name.split('_').skip(2);
                    eligible.push((
                        parts.next().unwrap().parse::<u64>().unwrap(),
                        parts.next().unwrap().parse::<u8>().unwrap(),
                    ));
                    break;
                }
                d.submitted(p[0] as i32, p[3] as u64, p[4] as u64, p[1] as u64);
            }
            count += 1;
        }
        assert_eq!(count, 42);
        eligible.sort_unstable();
        let mut expected = Vec::new();
        expected.extend([6, 10, 11, 12, 13, 14, 15, 17, 18, 19, 20].map(|i| (1798532529574, i)));
        expected.extend([3, 8, 10, 11, 15, 17].map(|i| (1798533367807, i)));
        assert_eq!(eligible, expected);
    }
}
