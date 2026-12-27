//! Temporary pacing overrides. No edits to Live or the saved host profile.
use super::*;
use artemis_settings::PacingPreset;
use std::io::{BufWriter, Write};
use std::time::{SystemTime, UNIX_EPOCH};
use trace::Trace;

const WARMUP: u64 = 5_000;
const CAPTURE: u64 = 30_000;
const DRAIN_CAPTURE: u64 = 35_000;

pub(super) struct Comparison {
    drain: bool,
    recovery: bool,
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
        if self.drain {
            DRAIN_CAPTURE
        } else {
            CAPTURE
        }
    }

    fn status(&self, elapsed: u64) -> ComparisonStatus {
        let warmup = !self.benchmark.running();
        let capture = self.duration();
        let duration = if warmup { WARMUP } else { capture };
        let left = duration.saturating_sub(elapsed);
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
        if self.recovery {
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
        self.start_comparison(drain, false);
    }

    pub(super) fn toggle_recovery(&mut self) {
        self.start_comparison(true, true);
    }

    fn start_comparison(&mut self, drain: bool, recovery: bool) {
        if drain && (!self.model.caps.drain_test || self.live().profile.fps != 60) {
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
        self.comparison.as_ref().is_some_and(|c| c.drain)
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
                    && c.trace.drain.is_some()
                    && drain::Trial::rcas_off(&c.trace.presented)
            })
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
        if let Some(event) = &mut trial.event {
            event.acquire_us = Some(acquire);
            event.fence_us = Some(fence);
        }
        true
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(super) fn effective_preset(&self) -> PacingPreset {
        self.comparison
            .as_ref()
            .map_or_else(|| self.live().profile.pacing_preset(), Comparison::preset)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn effective_pacing(&self) -> artemis_video::pacing::Pacing {
        artemis_overlay::pacing_mode(self.effective_preset())
    }

    pub(super) fn advance_comparison(
        &mut self,
        now: u64,
        snapshot: &StreamSnapshot,
        runtime: &RuntimeMetadata,
    ) {
        let fps = self.live().profile.fps;
        let Some(c) = self.comparison.as_mut() else {
            return;
        };
        let elapsed = now.saturating_sub(*c.since.get_or_insert(now));
        let preset = c.preset();
        let capture = c.duration();
        let measuring = c.benchmark.running();
        self.model.comparison_status = c.status(elapsed);
        if !measuring {
            if elapsed < WARMUP
                || snapshot.pipeline.first_present.is_none()
                || snapshot.queue.pacing != Some(artemis_overlay::pacing_mode(preset))
            {
                return;
            }
            c.since = Some(now);
            // Establish a matched unperturbed control before each real intervention.
            let trial = c.drain.then(|| {
                if c.recovery {
                    drain::Trial::recovery(c.runs.len())
                } else {
                    drain::Trial::new(c.runs.len() % 2 == 1)
                }
            });
            let frames = if c.drain { 2304 } else { 4096 };
            c.trace = Trace::start(&self.capture, preset, now, frames, 4096, trial);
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
        if c.runs.len() < PacingPreset::ALL.len() {
            c.since = Some(now);
            self.model.comparison_status = c.status(0);
            self.comparison = Some(c);
            return;
        }
        let home = self.home.clone().unwrap();
        let drain = c.drain;
        match jobs::spawn(move || {
            save(&home, c.runs, c.route)?;
            Ok(String::new())
        }) {
            Ok(handle) => {
                self.worker = Some((Job::Comparison { drain }, handle));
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
    let (prefix, capture) = if runs
        .iter()
        .any(|r| r.trace.drain.as_ref().is_some_and(|d| d.recovery.is_some()))
    {
        ("recovery", DRAIN_CAPTURE)
    } else if runs.iter().any(|r| r.trace.drain.is_some()) {
        ("drain", DRAIN_CAPTURE)
    } else {
        ("pacing", CAPTURE)
    };
    let path = dir.join(format!("{prefix}_{stamp}.json"));
    let tmp = path.with_extension("tmp");
    let mut file = BufWriter::with_capacity(
        65536,
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)?,
    );
    write!(file, r#"{{"warmup_ms":{WARMUP},"capture_ms":{capture}"#)?;
    runs[0].trace.write_header(&mut file, route.as_deref())?;
    file.write_all(br#","runs":["#)?;
    for (i, mut run) in runs.into_iter().enumerate() {
        run.report.summary = run.samples.snapshot();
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
    Ok(())
}
