//! Temporary pacing overrides. No edits to Live or the saved host profile.
use super::*;
use artemis_settings::PacingPreset;
use std::io::{BufWriter, Write};
use std::time::{SystemTime, UNIX_EPOCH};

const WARMUP: u64 = 5_000;
const CAPTURE: u64 = 30_000;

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

#[derive(Default)]
struct Trace {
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
    fn status(&self, elapsed: u64) -> ComparisonStatus {
        let warmup = !self.benchmark.running();
        let duration = if warmup { WARMUP } else { CAPTURE };
        let left = duration.saturating_sub(elapsed);
        let later = PacingPreset::ALL.len() - self.runs.len() - 1;
        let total = left + if warmup { CAPTURE } else { 0 } + later as u64 * (WARMUP + CAPTURE);
        ComparisonStatus::Running {
            index: self.runs.len() + 1,
            preset: self.preset(),
            warmup,
            seconds: left.div_ceil(1000),
            remaining: total.div_ceil(1000),
        }
    }
    fn preset(&self) -> PacingPreset {
        PacingPreset::ALL[self.runs.len()]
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

    pub(super) fn toggle_comparison(&mut self) {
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
                i32::from(live.profile.rcas),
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
            c.trace.decoded.reserve(2048);
            c.trace.presented.reserve(2048);
            c.trace.graphics.reserve(2048);
            c.trace.network.sync(true, 4096);
            c.benchmark.start(fps);
            self.model.comparison_status = c.status(0);
            c.benchmark.tick(now, Some(snapshot));
            return;
        }
        c.benchmark.tick(now, Some(snapshot));
        c.trace.network.drain(elapsed >= CAPTURE);
        if elapsed < CAPTURE {
            return;
        }
        let mut c = self.comparison.take().unwrap();
        // Capture metadata at the mode boundary. Leave all sample sorting to
        // the same worker that already processes the raw frame traces.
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
        match jobs::spawn(move || {
            save(&home, c.runs, c.route)?;
            Ok(String::new())
        }) {
            Ok(handle) => {
                self.worker = Some((Job::Comparison, handle));
                self.model.comparison_status = ComparisonStatus::Saving;
            }
            Err(_) => self.model.comparison_status = ComparisonStatus::Failed,
        }
    }
}

fn save(home: &Path, runs: Vec<Run>, route: Option<String>) -> Result<()> {
    let dir = home.join("benchmarks");
    std::fs::create_dir_all(&dir)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let path = dir.join(format!("pacing_{stamp}.json"));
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
        r#"{{"version":{},"route_sample":{},"warmup_ms":{WARMUP},"capture_ms":{CAPTURE},
"early_post_fence":{},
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
            serde_json::to_string(PacingPreset::ALL[i].label())?,
            stats,
            run.report.to_json()
        )?;
        serde_json::to_writer(&mut file, &run.trace.decoded)?;
        file.write_all(br#","presented":"#)?;
        serde_json::to_writer(&mut file, frames)?;
        file.write_all(br#","graphics":"#)?;
        serde_json::to_writer(&mut file, &run.trace.graphics)?;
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
