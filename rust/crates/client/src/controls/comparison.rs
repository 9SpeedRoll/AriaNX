//! Temporary pacing overrides. No edits to Live or the saved host profile.
use super::*;
use artemis_settings::PacingPreset;
use std::io::{BufWriter, Write};
use std::time::{SystemTime, UNIX_EPOCH};
use trace::Trace;

const WARMUP: u64 = 5_000;
const CAPTURE: u64 = 30_000;
const DRAIN_CAPTURE: u64 = 35_000;
const PROBE_CAPTURE: u64 = 65_000;
// A natural startup, an ungated reset, then a permutation of 12 bins at 60 Hz.
pub(crate) const SEARCH_RUNS: u8 = 14;

#[derive(Clone, serde::Serialize)]
pub(crate) struct Search {
    pub(crate) id: u64,
    pub(crate) attempt: u8,
    pub(crate) rotation: bool,
    pub(crate) silent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) wifi_redraw: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sweep: Option<sweep::Sweep>,
    pub(crate) offset_us: Option<u32>,
    pub(crate) vsync_tick: u64,
    pub(crate) startup_gpu: Vec<[i64; 20]>,
    // Last fresh return before retirement and first five after reopening.
    // These intentional gaps must stay outside the steady measurement.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    transition: Vec<(i32, u64)>,
}

impl Search {
    fn warmup(&self) -> u64 {
        // A stock redraw can enter the high-wait state within a second.
        // Collect paired packet and GPU data at the first live sample.
        if self.sweep.as_ref().is_some_and(|s| s.starts.is_some()) {
            0
        } else {
            WARMUP
        }
    }
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn record_failure(
        &self,
        home: &Path,
        stage: &str,
        error: &(dyn std::error::Error + 'static),
    ) -> std::io::Result<()> {
        // Host status messages can contain arbitrary text. Preserve codes
        // and local errors only, never a host payload, query or session URL.
        let reason = if let Some(host) = error.downcast_ref::<artemis_host::Error>() {
            match host {
                artemis_host::Error::Host { code, .. } => format!("GameStream status {code}"),
                _ => "Invalid host response".into(),
            }
        } else if let Some(e) = error.downcast_ref::<artemis_stream::Error>() {
            e.to_string()
        } else if let Some(e) = error.downcast_ref::<artemis_transport::Error>() {
            e.to_string()
        } else if let Some(e) = error.downcast_ref::<std::io::Error>() {
            format!("I/O {:?} {:?}", e.kind(), e.raw_os_error())
        } else {
            let text = error.to_string();
            if text.len() <= 120
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || " .(),-".contains(c))
            {
                text
            } else {
                "Other error (see Switch dialog)".into()
            }
        };
        let file = home
            .join("benchmarks")
            .join(format!("search_error_{}_{}.json", self.id, self.attempt));
        std::fs::write(
            file,
            serde_json::json!({"search":self,"stage":stage,"reason":reason}).to_string(),
        )
    }

    pub(super) fn first() -> Self {
        Self {
            id: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            attempt: 1,
            sweep: None,
            wifi_redraw: None,
            rotation: false,
            silent: false,
            offset_us: None,
            vsync_tick: 0,
            startup_gpu: Vec::new(),
            transition: Vec::new(),
        }
    }
    fn next(&self) -> Option<Self> {
        if let Some(current) = &self.sweep {
            let (attempt, sweep) = current.next(self.attempt)?;
            return Some(Self {
                id: self.id,
                attempt,
                rotation: true,
                silent: self.silent,
                offset_us: sweep.first_offset(),
                sweep: Some(sweep),
                transition: Vec::with_capacity(6),
                ..Self::first()
            });
        }
        if self.wifi_redraw.is_some() {
            if self.attempt >= 5 {
                return None;
            }
            let attempt = self.attempt + 1;
            // Pass 1 is a separate natural launch. Match four new renderers
            // in ABBA or BAAB order, chosen once by launch timestamp parity.
            let redraw = matches!(attempt, 2 | 5) ^ (self.id % 2 == 1);
            return Some(Self {
                id: self.id,
                attempt,
                rotation: true,
                silent: true,
                wifi_redraw: Some(redraw),
                sweep: None,
                offset_us: None,
                vsync_tick: 0,
                startup_gpu: Vec::new(),
                transition: Vec::with_capacity(6),
            });
        }
        (!self.rotation && self.attempt < SEARCH_RUNS).then(|| Self {
            sweep: None,
            wifi_redraw: None,
            rotation: false,
            silent: false,
            offset_us: (self.attempt >= 2).then(|| {
                let bin = (u32::from(self.attempt) - 2) * 5 % 12;
                (bin * 1_000_000 + 360) / 720
            }),
            vsync_tick: 0,
            startup_gpu: Vec::new(),
            attempt: self.attempt + 1,
            id: self.id,
            transition: Vec::with_capacity(6),
        })
    }
}

pub(super) struct Comparison {
    drain: bool,
    recovery: bool,
    probe: bool,
    search: Option<Search>,
    runs: Vec<Run>,
    route: Option<String>,
    since: Option<u64>,
    benchmark: bench::Benchmark,
    trace: Trace,
}

struct Run {
    samples: bench::Benchmark,
    report: bench::Report,
    trace: Trace,
}

impl Comparison {
    fn duration(&self) -> u64 {
        if let Some(s) = &self.search {
            if let Some(sweep) = &s.sweep {
                if sweep.starts.is_some() {
                    if let Some(live) = self
                        .trace
                        .drain
                        .as_ref()
                        .and_then(|d| d.probe.as_ref())
                        .and_then(|p| p.search.as_ref())
                        .and_then(|s| s.sweep.as_ref())
                    {
                        return live.duration_ms();
                    }
                }
                return sweep.duration_ms();
            }
            if s.wifi_redraw.is_some() {
                return 25_000;
            }
            if s.rotation {
                return PROBE_CAPTURE;
            }
            return if self
                .trace
                .drain
                .as_ref()
                .and_then(|d| d.probe.as_ref())
                .is_some_and(|p| p.drained())
            {
                if s.attempt == 1 {
                    42_000
                } else {
                    16_000
                }
            } else if s.attempt == 1 {
                11_000
            } else {
                6_000
            };
        }
        if self.probe {
            PROBE_CAPTURE
        } else if self.drain {
            DRAIN_CAPTURE
        } else {
            CAPTURE
        }
    }

    fn status(&self, elapsed: u64) -> ComparisonStatus {
        let warmup = !self.benchmark.running();
        let capture = self.duration();
        let duration = if warmup {
            self.search.as_ref().map_or(WARMUP, Search::warmup)
        } else {
            capture
        };
        let left = duration.saturating_sub(elapsed);
        if let Some((attempt, watch)) = self
            .trace
            .drain
            .as_ref()
            .and_then(|d| d.probe.as_ref()?.search.as_ref())
            .or(self.search.as_ref())
            .and_then(|s| Some((s.attempt, s.sweep.as_ref()?.starts.as_ref()?)))
        {
            use sweep::Bank::*;
            return ComparisonStatus::StartsRunning {
                attempt,
                delayed: watch.hits(),
                extended: watch.extended(),
                bank: match watch.bank {
                    Check | Reference => 1,
                    CheckResume | Stress(_) => 2,
                    Single | RecoveryReference | Recovery40 => 0,
                },
                check: watch.bank.check(),
                remaining: left.div_ceil(1000),
            };
        }
        if self.probe {
            return ComparisonStatus::ProbeRunning {
                attempt: self.search.as_ref().map_or(0, |s| s.attempt),
                phase: self
                    .trace
                    .drain
                    .as_ref()
                    .and_then(|d| d.probe.as_ref())
                    .map_or("Warmup", |p| p.phase),
                remaining: left.div_ceil(1000) + if warmup { capture / 1000 } else { 0 },
            };
        }
        let later = PacingPreset::ALL.len() - self.runs.len() - 1;
        let total = left + if warmup { capture } else { 0 } + later as u64 * (WARMUP + capture);
        if self.drain {
            return ComparisonStatus::DrainRunning {
                recovery: self.recovery,
                index: self.runs.len() + 1,
                preset: self.preset(),
                warmup,
                seconds: left.div_ceil(1000),
                remaining: total.div_ceil(1000),
            };
        }
        ComparisonStatus::Running {
            index: self.runs.len() + 1,
            preset: self.preset(),
            warmup,
            seconds: left.div_ceil(1000),
            remaining: total.div_ceil(1000),
        }
    }
    fn preset(&self) -> PacingPreset {
        if self.recovery || self.probe {
            return PacingPreset::LowLatency;
        }
        if self.drain {
            match self.runs.len() {
                0 | 1 => PacingPreset::Extreme,
                _ => PacingPreset::LowLatency,
            }
        } else {
            PacingPreset::ALL[self.runs.len()]
        }
    }
}

impl<T: Transport + Clone + Send + 'static> StreamMenu<T> {
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn active_trace(&mut self) -> Option<&mut Trace> {
        if let Some(c) = &mut self.comparison {
            return c.benchmark.running().then_some(&mut c.trace);
        }
        self.capture.active.as_mut()
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_route(&mut self, route: Option<&str>) {
        let target = if let Some(c) = &mut self.comparison {
            &mut c.route
        } else if let Some(t) = &mut self.capture.active {
            &mut t.route
        } else {
            return;
        };
        if target.is_none() {
            *target = route.map(str::to_owned);
        }
    }

    pub(super) fn toggle_comparison(&mut self, drain: bool) {
        self.start_comparison(drain, false, false);
    }

    pub(super) fn toggle_recovery(&mut self) {
        self.start_comparison(true, true, false);
    }

    pub(super) fn toggle_probe(&mut self) {
        self.start_comparison(true, false, true);
    }

    pub(crate) fn start_search(&mut self, search: Search) {
        self.start_comparison(true, false, true);
        if let Some(c) = &mut self.comparison {
            self.silent_rotation = search.silent;
            c.search = Some(search);
            self.model.comparison_status = c.status(0);
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn rotation_active(&self) -> bool {
        self.comparison
            .as_ref()
            .and_then(|c| c.search.as_ref())
            .is_some_and(|s| s.rotation)
    }

    pub(crate) fn start_rotation(&mut self) {
        let mut search = Search::first();
        search.rotation = true;
        self.start_search(search);
    }

    // Only arm on a new renderer before any UI has been uploaded. Always
    // allow manual cancellation. Save feedback comes after the file worker.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn start_silent_rotation(&mut self, wifi: bool) {
        let mut search = Search::first();
        search.rotation = true;
        search.silent = true;
        search.wifi_redraw = wifi.then_some(true);
        self.start_search(search);
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn start_display_sweep(&mut self, history: sweep::History, extended: bool) {
        let mut search = Search::first();
        search.rotation = true;
        search.silent = true;
        search.sweep = Some(sweep::Sweep::start(search.id, history, extended));
        self.start_search(search);
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn start_display_monitor(&mut self, choice: sweep::Launch) {
        let mut search = Search::first();
        search.rotation = true;
        search.silent = !choice.repeat();
        search.sweep = Some(if choice.repeat() {
            let mut trial = sweep::Sweep::starts(search.id, 0);
            trial.starts.as_mut().unwrap().bank = choice.plan();
            trial
        } else {
            sweep::Sweep::monitor(search.id)
        });
        self.start_search(search);
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn testing_recovery(&self) -> bool {
        cfg!(any(test, feature = "switch-display-sweep"))
            && self
                .comparison
                .as_ref()
                .and_then(|c| c.search.as_ref()?.sweep.as_ref()?.starts.as_ref())
                .is_some_and(|w| w.bank.recovery())
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_recovery_stats(
        &mut self,
        stats: crate::presentation_delay::Stats,
        animated: bool,
    ) {
        if let Some(watch) = self.display_sweep().and_then(|s| s.starts.as_mut()) {
            watch.capture_recovery(stats, animated);
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn image_wakeup_allowed(&self) -> bool {
        if !self.drain_active() {
            return true;
        }
        if !cfg!(any(test, feature = "switch-display-sweep")) {
            return false;
        }
        self.comparison
            .as_ref()
            .and_then(|c| c.search.as_ref())
            .and_then(|s| s.sweep.as_ref())
            .is_some_and(|s| {
                s.mode == "baseline"
                    || s.starts
                        .as_ref()
                        .is_some_and(|w| w.bank.image_wakeup_enabled())
            })
    }

    // During warmup we own startup interventions here. The probe receives a
    // snapshot when recording starts and owns all subsequent measurements.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn display_sweep(&mut self) -> Option<&mut sweep::Sweep> {
        if !cfg!(any(test, feature = "switch-display-sweep")) {
            return None;
        }
        let c = self.comparison.as_mut()?;
        if c.benchmark.running() {
            c.trace
                .drain
                .as_mut()?
                .probe
                .as_mut()?
                .search
                .as_mut()?
                .sweep
                .as_mut()
        } else {
            c.search.as_mut()?.sweep.as_mut()
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn wifi_comparison(&self) -> bool {
        self.comparison
            .as_ref()
            .and_then(|c| c.search.as_ref())
            .and_then(|s| s.wifi_redraw)
            .is_some()
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn suppress_overlay(&self) -> bool {
        self.silent_rotation
            && !self.visible()
            && (self.rotation_active()
                || self.pending_search.is_some()
                || self.model.comparison_status == ComparisonStatus::DrainSaving)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn take_rotation_redraw(&mut self, frame: i64) -> bool {
        self.active_trace()
            .and_then(|t| t.drain.as_mut())
            .and_then(|d| d.probe.as_mut())
            .is_some_and(|p| p.take_redraw(frame))
    }

    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn search_offset(&self) -> Option<u32> {
        self.comparison.as_ref()?.search.as_ref()?.offset_us
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_startup(&mut self, tick: u64, rows: &[[i64; 20]]) {
        if let Some(probe) = self
            .active_trace()
            .and_then(|t| t.drain.as_mut())
            .and_then(|d| d.probe.as_mut())
        {
            // Include the initial GPU-only prefix in the decision without
            // duplicating any of these GPU submissions in the recording.
            if probe
                .search
                .as_ref()
                .and_then(|s| s.sweep.as_ref())
                .is_some_and(|s| s.starts.is_some())
            {
                for row in rows {
                    probe.observe(row);
                }
            }
            let Some(s) = probe.search.as_mut() else {
                return;
            };
            s.vsync_tick = tick;
            s.startup_gpu.extend_from_slice(rows);
        }
    }

    // Only a successful file write can authorize the next attempt. Reopening
    // the menu, a failed save or cancelling the run consumes the request.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn saved_search(&mut self) -> Option<Search> {
        self.pending_search.as_ref()?;
        if self.visible() || self.outcome != Outcome::Continue {
            self.pending_search = None;
            return None;
        }
        if self.worker.is_some() {
            let _ = self.poll_worker();
        }
        if self.worker.is_some() {
            return None;
        }
        self.pending_search
            .take()
            .filter(|_| self.model.comparison_status == ComparisonStatus::DrainSaved)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn search_boundary(&mut self, frame: i32, at_us: u64) -> bool {
        if let Some(s) = self.comparison.as_mut().and_then(|c| c.search.as_mut()) {
            if let Some(w) = s.sweep.as_mut().and_then(|s| s.starts.as_mut()) {
                w.presented = true;
            }
            if s.attempt > 1 && s.transition.len() < 6 {
                s.transition.push((frame, at_us));
            }
            return false;
        }
        let Some(mut next) = self.saved_search() else {
            return false;
        };
        next.transition.push((frame, at_us));
        self.start_search(next);
        self.comparison.as_ref().is_some_and(|c| c.search.is_some())
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn search_failure(&self, error: &(dyn std::error::Error + 'static)) {
        if let (Some(home), Some(s)) = (
            &self.home,
            self.comparison.as_ref().and_then(|c| c.search.as_ref()),
        ) {
            let _ = s.record_failure(home, "display reset or presentation", error);
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn abort_reset(&mut self) -> bool {
        if !self
            .comparison
            .as_ref()
            .and_then(|c| c.search.as_ref())
            .is_some_and(|s| s.attempt > 1)
        {
            return false;
        }
        self.search_failure(&std::io::Error::other("Display reopen failed"));
        self.comparison = None;
        self.pending_search = None;
        self.model.comparison_status = ComparisonStatus::Failed;
        true
    }

    fn start_comparison(&mut self, drain: bool, recovery: bool, probe: bool) {
        self.silent_rotation = false;
        self.pending_search = None;
        // Private launch captures can run without exposing the in-stream test menu.
        let launch_capture = cfg!(feature = "switch-display-sweep")
            || option_env!("ARTEMIS_ROTATION_TRIAL") == Some("1");
        let manual =
            cfg!(any(test, feature = "switch-private-tests")) && self.model.caps.drain_test;
        let supported = manual || launch_capture;
        if drain && (!supported || self.live().profile.fps != 60) {
            return;
        }
        if self.comparison.take().is_some() {
            self.model.comparison_status = ComparisonStatus::Cancelled;
            return;
        }
        self.view = Default::default();
        if self.worker.is_some() || self.home.is_none() || self.model.benchmark.running() {
            self.model.comparison_status = ComparisonStatus::Busy;
            return;
        }
        let comparison = Comparison {
            drain,
            recovery,
            probe,
            search: None,
            runs: Vec::with_capacity(4),
            route: None,
            since: None,
            benchmark: Default::default(),
            trace: Default::default(),
        };
        self.model.comparison_status = comparison.status(0);
        self.comparison = Some(comparison);
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn drain_active(&self) -> bool {
        self.pending_search.is_some() || self.comparison.as_ref().is_some_and(|c| c.drain)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn drain_recording(&self) -> bool {
        self.comparison
            .as_ref()
            .is_some_and(|c| c.trace.drain.is_some())
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn passive_recording(&self) -> bool {
        self.capture.active.is_some()
            || self
                .comparison
                .as_ref()
                .is_some_and(|c| !c.drain && c.benchmark.running())
    }

    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn steering_active(&self) -> bool {
        self.comparison
            .as_ref()
            .and_then(|c| c.trace.drain.as_ref())
            .is_some_and(|t| t.steering.is_some() && t.gpu_dropped == 0)
    }

    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn reset_steering(&mut self) {
        if let Some(s) = self
            .comparison
            .as_mut()
            .and_then(|c| c.trace.drain.as_mut())
            .and_then(|t| t.steering.as_mut())
        {
            let _ = s.reset();
        }
    }

    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn recovery_deadline(&self) -> Option<u64> {
        self.comparison
            .as_ref()?
            .trace
            .drain
            .as_ref()?
            .recovery
            .as_ref()?
            .attempt_deadline_us
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn recovery_budget(&mut self) -> Option<(u32, u32)> {
        let trace = &mut self.comparison.as_mut()?.trace;
        let trial = trace.drain.as_mut()?;
        if trial.gpu_dropped != 0 {
            return None;
        }
        trial.recovery.as_mut()?.budget(&trace.presented)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn recovery_result(&mut self, result: [i64; 6]) {
        if let Some(r) = self
            .comparison
            .as_mut()
            .and_then(|c| c.trace.drain.as_mut())
            .and_then(|trial| trial.recovery.as_mut())
        {
            r.attempt = Some(result);
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn drain_repeat(&mut self) -> Option<drain::Repeat> {
        let trace = &mut self.comparison.as_mut()?.trace;
        trace.drain.as_mut()?.repeat(&trace.presented)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn drain_repeated(&mut self, action: drain::Repeat) {
        if let Some(trial) = self
            .comparison
            .as_mut()
            .and_then(|c| c.trace.drain.as_mut())
        {
            trial.repeated(action);
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn effective_rcas(&self) -> bool {
        self.live().profile.rcas
            && !self.comparison.as_ref().is_some_and(|c| {
                c.drain
                    && !c.recovery
                    && !c.probe
                    && c.trace.drain.is_some()
                    && drain::Trial::rcas_off(&c.trace.presented)
            })
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn probe_active(&self) -> bool {
        self.comparison.as_ref().is_some_and(|c| c.probe)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn stop_probe(&mut self, reason: &'static str) {
        if let Some(p) = self
            .comparison
            .as_mut()
            .and_then(|c| c.trace.drain.as_mut())
            .and_then(|d| d.probe.as_mut())
        {
            p.stop(reason);
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn probe_delay(&mut self, wait: impl FnOnce(u64) -> u64) {
        if let Some(p) = self
            .comparison
            .as_mut()
            .and_then(|c| c.trace.drain.as_mut())
            .and_then(|d| d.probe.as_mut())
        {
            p.delay(wait);
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn drain_selection(
        &mut self,
        sample: drain::Candidate,
        take_timings: impl FnOnce() -> (u64, u64),
    ) -> bool {
        let Some(c) = &mut self.comparison else {
            return false;
        };
        let Some(trial) = &mut c.trace.drain else {
            return false;
        };
        if !trial.choose(&c.trace.presented, sample) {
            return false;
        }
        // A prepared image stays reserved. Consume only the skipped work's
        // counters so they cannot leak into the next successful submission.
        let (acquire, fence) = take_timings();
        if let Some(p) = &mut trial.probe {
            p.omitted(acquire, fence);
        }
        if let Some(event) = &mut trial.event {
            event.acquire_us = Some(acquire);
            event.fence_us = Some(fence);
        }
        true
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn effective_preset(&self) -> PacingPreset {
        if self.pending_search.is_some() {
            return PacingPreset::LowLatency;
        }
        self.comparison
            .as_ref()
            .map_or_else(|| self.live().profile.pacing_preset(), Comparison::preset)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn effective_pacing(&self) -> artemis_video::pacing::Pacing {
        artemis_overlay::pacing_mode(self.effective_preset())
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    // The playback owner skips this hold whenever the display clock has a deadline.
    pub(crate) fn enable_spacing_fallback(&mut self) {
        self.spacing_fallback = true;
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn motion_spacing(&self) -> bool {
        self.spacing_fallback
            && self.comparison.is_none()
            && self.pending_search.is_none()
            && self.live().profile.fps == 60
            && self.effective_preset() == PacingPreset::LowLatency
    }

    pub(super) fn advance_comparison(
        &mut self,
        now: u64,
        snapshot: &StreamSnapshot,
        runtime: &RuntimeMetadata,
    ) {
        let fps = self.live().profile.fps;
        let visible = self.visible();
        let Some(c) = self.comparison.as_mut() else {
            return;
        };
        if c.search.is_some() && visible {
            self.comparison = None;
            self.model.comparison_status = ComparisonStatus::Cancelled;
            return;
        }
        // For repeat starts the previous renderer has already set the
        // session's first_present. Wait for this renderer's first fresh draw.
        if c.since.is_none()
            && c.search
                .as_ref()
                .and_then(|s| s.sweep.as_ref())
                .and_then(|s| s.starts.as_ref())
                .is_some_and(|w| !w.presented)
        {
            return;
        }
        let elapsed = now.saturating_sub(*c.since.get_or_insert(now));
        let preset = c.preset();
        let capture = c.duration();
        let measuring = c.benchmark.running();
        if let Some(p) = c.trace.drain.as_mut().and_then(|d| d.probe.as_mut()) {
            p.rotation_clock(elapsed);
        }
        self.model.comparison_status = c.status(elapsed);
        if !measuring {
            if c.search.is_some() && elapsed > 30_000 {
                self.comparison = None;
                self.model.comparison_status = ComparisonStatus::Failed;
                return;
            }
            if elapsed < c.search.as_ref().map_or(WARMUP, Search::warmup)
                || snapshot.pipeline.first_present.is_none()
                || snapshot.queue.pacing != Some(artemis_overlay::pacing_mode(preset))
            {
                return;
            }
            c.since = Some(now);
            // Establish a matched unperturbed control before each real intervention.
            let trial = c.drain.then(|| {
                if c.probe {
                    let mut trial = drain::Trial::probe();
                    trial.probe.as_mut().unwrap().search.clone_from(&c.search);
                    trial
                } else if c.recovery {
                    drain::Trial::recovery(c.runs.len())
                } else {
                    drain::Trial::new(c.runs.len() % 2 == 1)
                }
            });
            let frames = if c.probe {
                4608
            } else if c.drain {
                2304
            } else {
                4096
            };
            c.trace = Trace::start(&self.capture, preset, now, frames, frames.max(4096), trial);
            c.benchmark.start(fps);
            self.model.comparison_status = c.status(0);
            c.benchmark.tick(now, Some(snapshot));
            return;
        }
        c.benchmark.tick(now, Some(snapshot));
        if elapsed < capture {
            c.trace.network.drain(false);
            return;
        }
        let mut c = self.comparison.take().unwrap();
        // Capture metadata at the mode boundary. Leave all sample sorting to
        // the same worker that already processes the raw frame traces.
        c.trace.stop(now);
        c.benchmark.freeze();
        let report = self.benchmark_report(Default::default(), runtime.clone());
        c.runs.push(Run {
            samples: std::mem::take(&mut c.benchmark),
            report,
            trace: std::mem::take(&mut c.trace),
        });
        if !c.probe && c.runs.len() < PacingPreset::ALL.len() {
            c.since = Some(now);
            self.model.comparison_status = c.status(0);
            self.comparison = Some(c);
            return;
        }
        let home = self.home.clone().unwrap();
        let drain = c.drain;
        // The probe owns the classified baseline and assignment. The warmup
        // copy in c.search predates both.
        let retry = c.runs[0]
            .trace
            .drain
            .as_ref()
            .and_then(|d| d.probe.as_ref())
            .filter(|p| p.can_continue())
            .and_then(|p| p.search.as_ref())
            .and_then(Search::next);
        let starts = c.runs[0]
            .trace
            .drain
            .as_ref()
            .and_then(|d| d.probe.as_ref())
            .and_then(|p| p.search.as_ref())
            .filter(|_| retry.is_none())
            .and_then(|s| {
                let watch = s.sweep.as_ref()?.starts.as_ref()?;
                let saved = s.attempt;
                let delayed = watch.hits();
                let frames = &c.runs[0].trace.presented;
                // A save alone cannot certify a reconnect. Require actual video
                // throughout most of each 15 s check, even with the menu closed.
                let video =
                    frames.len() >= 60 && frames.last()?[4] - frames.first()?[4] >= 12_000_000;
                Some(match watch.bank {
                    sweep::Bank::Check | sweep::Bank::CheckResume if !video => {
                        ComparisonStatus::CheckFailed
                    }
                    sweep::Bank::CheckResume => ComparisonStatus::Reconnected,
                    sweep::Bank::Stress(reference) if saved == sweep::STARTS => {
                        ComparisonStatus::BothSaved {
                            reference,
                            stress: delayed,
                        }
                    }
                    _ => ComparisonStatus::StartsSaved { saved, delayed },
                })
            });
        match jobs::spawn(move || {
            save(&home, c.runs, c.route)?;
            Ok(String::new())
        }) {
            Ok(handle) => {
                self.pending_search = retry;
                self.worker = Some((Job::Comparison { drain, starts }, handle));
                self.model.comparison_status = if drain {
                    ComparisonStatus::DrainSaving
                } else {
                    ComparisonStatus::Saving
                };
            }
            Err(_) => self.model.comparison_status = ComparisonStatus::Failed,
        }
    }
}

fn save(home: &Path, runs: Vec<Run>, route: Option<String>) -> Result<()> {
    let dir = home.join("benchmarks");
    std::fs::create_dir_all(&dir)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    // Keep intentional gaps out of the normal four-preset comparison history.
    let search = runs[0]
        .trace
        .drain
        .as_ref()
        .and_then(|d| d.probe.as_ref())
        .and_then(|p| p.search.as_ref());
    let progress = search.and_then(|s| {
        s.sweep
            .as_ref()
            .filter(|trial| trial.mode != "baseline" && trial.starts.is_none())
            .map(|trial| trial.progress(s.attempt))
    });
    let (prefix, capture) = if search.is_some() {
        ("search", runs[0].trace.elapsed_ms)
    } else if runs[0]
        .trace
        .drain
        .as_ref()
        .is_some_and(|d| d.probe.is_some())
    {
        ("backlog", PROBE_CAPTURE)
    } else if runs
        .iter()
        .any(|r| r.trace.drain.as_ref().is_some_and(|d| d.recovery.is_some()))
    {
        ("recovery", DRAIN_CAPTURE)
    } else if runs.iter().any(|r| r.trace.drain.is_some()) {
        ("drain", DRAIN_CAPTURE)
    } else {
        ("pacing", CAPTURE)
    };
    let path = if let Some(s) = search.filter(|s| s.sweep.is_some()) {
        dir.join(format!("display_sweep_{}_{}_{stamp}.json", s.id, s.attempt))
    } else if let Some(s) = search.filter(|s| s.wifi_redraw.is_some()) {
        dir.join(format!("wifi_rotation_{}_{}_{stamp}.json", s.id, s.attempt))
    } else if search.is_some_and(|s| s.rotation) {
        dir.join(format!("rotation_{stamp}.json"))
    } else if let Some(s) = search {
        dir.join(format!(
            "backlog_search_{}_{}_{}.json",
            s.id, s.attempt, stamp
        ))
    } else {
        dir.join(format!("{prefix}_{stamp}.json"))
    };
    let tmp = path.with_extension("tmp");
    let mut file = BufWriter::with_capacity(
        65536,
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)?,
    );
    let warmup = search.map_or(WARMUP, Search::warmup);
    write!(file, r#"{{"warmup_ms":{warmup},"capture_ms":{capture}"#)?;
    runs[0].trace.write_header(&mut file, route.as_deref())?;
    file.write_all(br#","runs":["#)?;
    for (i, mut run) in runs.into_iter().enumerate() {
        run.report.summary = run.trace.complete(run.samples.snapshot());
        if i != 0 {
            file.write_all(b",")?;
        }
        write!(file, r#"{{"report":{}"#, run.report.to_json())?;
        run.trace.write_run(&mut file, &run.report)?;
        file.write_all(b"}")?;
    }
    file.write_all(b"]}")?;
    file.flush()?;
    drop(file);
    std::fs::rename(tmp, path)?;
    if let Some(progress) = progress {
        progress.save(&dir)?;
    }
    Ok(())
}
