//! Temporary pacing overrides. No edits to Live or the saved host profile.
use super::*;
use artemis_settings::PacingPreset;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Display queue of the latest video session, to label exported recordings.
static TRIPLE_BUFFER: AtomicBool = AtomicBool::new(false);

#[cfg_attr(
    not(all(target_os = "horizon", feature = "switch-media")),
    allow(dead_code)
)]
pub(crate) fn note_triple_buffer(on: bool) {
    TRIPLE_BUFFER.store(on, Ordering::Relaxed);
}

const WARMUP: u64 = 5_000;
const CAPTURE: u64 = 30_000;
const DRAIN_CAPTURE: u64 = 35_000;

// One row per fresh presentation, in the same order as "presented".
// Retired counters describe a previous GPU submission. Never attribute
// those durations to the current picture or add them to its CPU waits.
const GRAPHICS_COLUMNS: [&str; 14] = [
    "direct",
    "overlay_upload_pixels",
    "cpu_submit_us",
    "retired_gpu_us",
    "retired_post_us",
    "retired_upscale_us",
    "retired_sharpen_us",
    "retired_dither_us",
    "show_fps",
    "debug",
    "logs",
    "upscaling_mode",
    "rcas",
    "dithering",
];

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
    preset: PacingPreset,
    samples: bench::Benchmark,
    report: bench::Report,
    trace: Trace,
}

#[derive(Default)]
struct Trace {
    drain: Option<drain::Trial>,
    network: network::Capture,
    decoded: Vec<bench::DecodeRow>,
    presented: Vec<[i64; 9]>,
    graphics: Vec<[i32; GRAPHICS_COLUMNS.len()]>,
    phase_lock: Option<PhaseStats>,
}

#[derive(Default, serde::Serialize)]
struct PhaseStats {
    negotiated: bool,
    reports_queued: u32,
    releases_queued: u32,
    last_lead_ns: Option<i32>,
    last_spread_ns: Option<u32>,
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
    pub(crate) fn comparison_phase(
        &mut self,
        negotiated: bool,
        message: Option<crate::phase::Message>,
    ) {
        let Some(c) = self.comparison.as_mut().filter(|c| c.benchmark.running()) else {
            return;
        };
        let stats = c.trace.phase_lock.get_or_insert_with(Default::default);
        stats.negotiated = negotiated;
        match message {
            Some(crate::phase::Message::Report {
                lead_ns, spread_ns, ..
            }) => {
                stats.reports_queued += 1;
                stats.last_lead_ns = Some(lead_ns);
                stats.last_spread_ns = Some(spread_ns);
            }
            Some(crate::phase::Message::Release) => stats.releases_queued += 1,
            None => {}
        }
    }
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub(crate) fn capture_route(&mut self, route: Option<&str>) {
        if let Some(c) = &mut self.comparison {
            if c.route.is_none() {
                c.route = route.map(str::to_owned);
            }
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
        if self.worker.is_some() || self.home.is_none() {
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
    pub(crate) fn drain_gpu(&mut self, row: [i64; 20]) -> Option<crate::phase::Message> {
        let c = self.comparison.as_mut()?;
        if let Some(trial) = &mut c.trace.drain {
            if trial.gpu.len() < trial.gpu.capacity() {
                if let Some(r) = &mut trial.recovery {
                    r.observe(&c.trace.presented, &row);
                }
                trial.gpu.push(row);
                if let Some(s) = trial.steering.as_mut() {
                    return s.observe(&c.trace.presented, &row);
                }
            } else {
                trial.gpu_dropped = trial.gpu_dropped.saturating_add(1);
                return trial.steering.as_mut()?.reset();
            }
        }
        None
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
    pub(crate) fn effective_pacing(&self) -> artemis_video::pacing::Pacing {
        self.comparison.as_ref().map_or_else(
            || artemis_overlay::frame_pacing(&self.live().profile),
            |c| artemis_overlay::pacing_mode(c.preset()),
        )
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn comparison_decoded(&mut self) -> Option<&mut Vec<bench::DecodeRow>> {
        self.comparison
            .as_mut()
            .filter(|c| c.benchmark.running())
            .map(|c| &mut c.trace.decoded)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn comparison_present(
        &mut self,
        frame: [i64; 9],
        direct: bool,
        upload_pixels: Option<u32>,
        submit_us: Option<u64>,
        passes: &artemis_video::stats::PassTimes,
    ) {
        let rcas = self.effective_rcas();
        if let Some(c) = self.comparison.as_mut().filter(|c| c.benchmark.running()) {
            let live = self.model.live();
            // -1 means no upload or no timestamp. A zero is a real
            // measurement (or an explicit clear for overlay_upload_pixels).
            let us = |v: Option<u64>| v.and_then(|u| i32::try_from(u).ok()).unwrap_or(-1);
            c.trace.presented.push(frame);
            c.trace.graphics.push([
                i32::from(direct),
                upload_pixels.map_or(-1, |p| p as i32),
                us(submit_us),
                us(passes.gpu_us),
                us(passes.post_process_us),
                us(passes.upscale_us),
                us(passes.sharpen_us),
                us(passes.dither_us),
                i32::from(live.show_fps),
                i32::from(live.debug),
                i32::from(live.logs),
                live.profile.upscaling_mode,
                i32::from(rcas),
                i32::from(live.profile.dithering),
            ]);
        }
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
            c.trace.drain = c.drain.then(|| {
                if c.recovery {
                    drain::Trial::recovery(c.runs.len())
                } else {
                    drain::Trial::new(c.runs.len() % 2 == 1)
                }
            });
            let frames = if c.drain { 2304 } else { 2048 };
            c.trace.decoded.reserve(frames);
            c.trace.presented.reserve(frames);
            c.trace.graphics.reserve(frames);
            c.trace.network.sync(true, 4096);
            c.benchmark.start(fps);
            self.model.comparison_status = c.status(0);
            c.benchmark.tick(now, Some(snapshot));
            return;
        }
        c.benchmark.tick(now, Some(snapshot));
        c.trace.network.drain(elapsed >= capture);
        if elapsed < capture {
            return;
        }
        let mut c = self.comparison.take().unwrap();
        // Capture metadata at the mode boundary. Leave all sample sorting to
        // the same worker that already processes the raw frame traces.
        c.benchmark.freeze();
        let report = self.benchmark_report(Default::default(), runtime.clone());
        c.runs.push(Run {
            preset,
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
    let mut file = BufWriter::new(
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp)?,
    );
    let version = option_env!("ARTEMIS_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    write!(
        file,
        r#"{{"version":{},"route_sample":{},"warmup_ms":{WARMUP},"capture_ms":{capture},
"early_post_fence":{},
"triple_buffer":{},
"network_columns":{},
"decoded_columns":{},
"graphics_columns":{},
"presented_columns":["frame","assembled_us","decoded_us","selected_us","presented_us","acquire_us","fence_us","present_us","menu_open"],
"runs":["#,
        serde_json::to_string(version)?,
        serde_json::to_string(&route)?,
        cfg!(all(
            feature = "switch-early-post-fence",
            feature = "switch-gpu-overlap"
        )),
        TRIPLE_BUFFER.load(Ordering::Relaxed),
        serde_json::to_string(&network::COLUMNS)?,
        serde_json::to_string(&bench::DECODE_COLUMNS)?,
        serde_json::to_string(&GRAPHICS_COLUMNS)?
    )?;
    for (i, mut run) in runs.into_iter().enumerate() {
        run.report.summary = run.samples.snapshot();
        if i != 0 {
            file.write_all(b",")?;
        }
        let frames = &run.trace.presented;
        let gap = bench::Distribution::summarize(
            frames
                .windows(2)
                .map(|p| (p[1][4] - p[0][4]) as f64 / 1000.),
        );
        let pipeline = bench::Distribution::summarize(
            frames
                .iter()
                .filter(|p| p[0] >= 0)
                .map(|p| (p[4] - p[1]) as f64 / 1000.),
        );
        let hitch_us = 1_500_000 / run.report.profile.fps.clamp(1, 60) as i64;
        let stats = serde_json::json!({
            "hitches": frames.windows(2).filter(|p| p[1][4]-p[0][4]>hitch_us).count(),
            "fps":frames.len() as f64 / run.report.summary.duration_seconds.max(0.001),
            "pipeline_ms_mean":pipeline.mean,"pipeline_ms_p99":pipeline.p99,
            "gap_ms_mean":gap.mean,"gap_ms_p99":gap.p99,"gap_ms_max":gap.max,
            "gaps_over_25ms":frames.windows(2).filter(|p| p[1][4]-p[0][4]>25000).count(),
            "menu_frames":frames.iter().filter(|p| p[8]!=0).count()
        });
        write!(
            file,
            r#"{{"preset":{},"fresh":{},"report":{},"decoded":"#,
            serde_json::to_string(run.preset.label())?,
            stats,
            run.report.to_json()
        )?;
        serde_json::to_writer(&mut file, &run.trace.decoded)?;
        file.write_all(br#","presented":"#)?;
        serde_json::to_writer(&mut file, frames)?;
        file.write_all(br#","graphics":"#)?;
        serde_json::to_writer(&mut file, &run.trace.graphics)?;
        if let Some(trial) = &run.trace.drain {
            file.write_all(br#","drain":"#)?;
            serde_json::to_writer(&mut file, trial)?;
        }
        if let Some(phase) = &run.trace.phase_lock {
            file.write_all(br#","phase_lock":"#)?;
            serde_json::to_writer(&mut file, phase)?;
        }
        write!(
            file,
            r#","network_dropped_rows":{},"network_frames":"#,
            run.trace.network.dropped
        )?;
        serde_json::to_writer(&mut file, run.trace.network.rows.as_ref())?;
        file.write_all(b"}")?;
    }
    file.write_all(b"]}")?;
    file.flush()?;
    drop(file);
    std::fs::rename(tmp, path)?;
    Ok(())
}
