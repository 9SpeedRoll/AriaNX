//! One capture per measured window. The owner appends to preallocated
//! storage. Stop transfers ownership, leaving all sorting and I/O to a worker.
use super::*;
use artemis_overlay::SaveStatus;
use artemis_settings::PacingPreset;
use serde::Serialize;
use std::{
    io::{self, BufWriter, Write},
    sync::Arc,
};

const MANUAL_ROWS: usize = 16_384;
const PRESENTED_COLUMNS: [&str; 9] = [
    "frame",
    "assembled_us",
    "decoded_us",
    "selected_us",
    "presented_us",
    "acquire_us",
    "fence_us",
    "present_us",
    "menu_open",
];
// One row per fresh presentation, in the same order as "presented".
// Retired counters describe previous work, never the current picture.
const GRAPHICS_COLUMNS: [&str; 16] = [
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
    "consumer_running_behind",
    "vi_age_at_selection_us",
];

#[derive(Default)]
pub(super) struct Session {
    #[cfg(any(
        test,
        all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-display-sweep"
        )
    ))]
    extreme_plan: Option<sweep::ExtremeRun>,
    #[cfg(any(
        test,
        all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-display-sweep"
        )
    ))]
    extreme_started_ms: u64,
    pub active: Option<Trace>,
    pub frozen: Option<(Arc<Trace>, bench::Report)>,
    display: Option<Display>,
    queue: Option<QueueSettings>,
}

#[derive(Clone, Copy, Serialize)]
struct QueueSettings {
    display_clock_at_start: bool,
    display_clock_changed: bool,
    clock_observer_started: bool,
    clock_ticks_late_losses: [u64; 3],
    clock_locked_polls: u64,
    clock_fallback_polls: u64,
    in_place_at_start: bool,
    in_place_changed: bool,
    motion_spacing_at_start: bool,
    motion_spacing_changed: bool,
    auto_display_queue_recovery: bool,
    early_image_acquisition: bool,
    early_image_acquisition_effective: bool,
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    startup_images: Option<crate::image_rotation::Startup>,
    frames_queue_size: i32,
    jitter_buffer: bool,
    spike_buffer: bool,
    gradual_release: bool,
    preallocate_frames: bool,
}

#[derive(Clone, Copy, Serialize, PartialEq)]
struct Display {
    renderer_id: u32,
    operation_mode: &'static str,
    source_size: [i32; 2],
    output_size: [i32; 2],
    triple_buffer: bool,
    buffer_count: u8,
    swap_interval: u8,
    swap_interval_source: &'static str,
}

#[derive(Serialize)]
struct Mode {
    first_presented: usize,
    first_decoded: usize,
    first_gpu: usize,
    preset: &'static str,
    display: Option<Display>,
}

#[derive(Default)]
pub(super) struct Trace {
    #[cfg(any(
        test,
        all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-display-sweep"
        )
    ))]
    extreme: Option<(u8, Box<crate::presentation_delay::ReserveTrial>)>,
    #[cfg(any(test, feature = "switch-display-sweep"))]
    low_run: Option<u8>,
    extreme_segment: u8,
    #[cfg(any(
        test,
        all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-display-sweep"
        )
    ))]
    extreme_total: u8,
    #[cfg(any(
        test,
        all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-display-sweep"
        )
    ))]
    extreme_seconds: u64,
    pub drain: Option<drain::Trial>,
    pub network: network::Capture,
    pub decoded: bench::DecodeTrace,
    pub presented: Vec<[i64; 9]>,
    graphics: Vec<[i32; GRAPHICS_COLUMNS.len()]>,
    // Sparse, successful dashboard updates after a committed fresh return.
    dashboard_refreshes: Vec<[u32; 3]>,
    dashboard_dropped: u64,
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    delay_evidence: Option<(
        crate::presentation_delay::Stats,
        crate::presentation_delay::Evidence,
    )>,
    /// One per telemetry tick, to tell the causes of a late picture apart.
    pub link: Vec<bench::LinkSample>,
    wifi: Vec<(i64, u8, Option<i8>)>,
    link_dropped: u64,
    auto_omissions: Vec<[i64; 2]>,
    omissions_dropped: u64,
    manual_interventions: Vec<(&'static str, i32, u64)>,
    interventions_dropped: u64,
    gpu: Vec<[i64; 20]>,
    gpu_dropped: u64,
    gpu_fifo_dropped: u64,
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    last_fifo_count: u64,
    pub presented_dropped: u64,
    pub summary_dropped_samples: u64,
    phase_lock: Option<PhaseStats>,
    pub route: Option<String>,
    start_ms: u64,
    pub(super) elapsed_ms: u64,
    queue: Option<QueueSettings>,
    modes: Vec<Mode>,
    last_mode: Option<(PacingPreset, Option<Display>)>,
    modes_dropped: u64,
    mixed: bool,
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    gpu_started: bool,
}

#[derive(Default, Serialize)]
struct PhaseStats {
    negotiated: bool,
    reports_queued: u32,
    releases_queued: u32,
    last_lead_ns: Option<i32>,
    last_spread_ns: Option<u32>,
}

fn reserved<T>(limit: usize) -> Vec<T> {
    let mut rows = Vec::new();
    let _ = rows.try_reserve_exact(limit);
    rows
}

impl Trace {
    pub fn start(
        session: &Session,
        preset: PacingPreset,
        now: u64,
        frames: usize,
        input_rows: usize,
        drain: Option<drain::Trial>,
    ) -> Self {
        // Other clients have no native producers. Do not reserve Switch
        // trace buffers for summary-only reporting.
        let (frames, input_rows) = if cfg!(any(
            test,
            all(target_os = "horizon", feature = "switch-media")
        )) {
            (frames, input_rows)
        } else {
            (0, 0)
        };
        let mut trace = Self {
            start_ms: now,
            queue: session.queue,
            decoded: bench::DecodeTrace::new(input_rows),
            presented: reserved(frames),
            graphics: reserved(frames),
            // Four updates/s fit down to 16 fps. Drop excess without growing.
            dashboard_refreshes: reserved(if drain.is_none() {
                frames.div_ceil(4)
            } else {
                0
            }),
            // Four samples/s fit down to 32 fps.
            link: reserved(frames.div_ceil(8)),
            wifi: reserved(frames.div_ceil(8)),
            manual_interventions: reserved(if frames > 0 { 128 } else { 0 }),
            auto_omissions: reserved(if frames > 0 { 32 } else { 0 }),
            gpu: if drain.is_some() {
                Vec::new()
            } else {
                reserved(input_rows)
            },
            drain,
            modes: reserved(256),
            ..Self::default()
        };
        trace.mode(preset, session.display);
        trace.network = network::Capture::start(input_rows);
        trace
    }

    fn mode(&mut self, preset: PacingPreset, display: Option<Display>) {
        let current = (preset, display);
        if self.last_mode == Some(current) {
            return;
        }
        self.mixed |= self.last_mode.is_some_and(|(p, _)| p != preset);
        self.last_mode = Some(current);
        if self.modes.len() == self.modes.capacity() {
            self.modes_dropped += 1;
            return;
        }
        self.modes.push(Mode {
            first_presented: self.presented.len(),
            first_decoded: self.decoded.rows().len(),
            first_gpu: self.drain.as_ref().map_or(self.gpu.len(), |d| d.gpu.len()),
            preset: preset.label(),
            display,
        });
    }

    pub fn stop(&mut self, now: u64) {
        self.elapsed_ms = now.saturating_sub(self.start_ms);
        self.network.drain(true);
    }

    fn shown(&self) -> u64 {
        self.presented.len() as u64 + self.presented_dropped
    }

    /// Every shown picture over the whole recording, freezes included.
    pub fn shown_fps(&self) -> f64 {
        self.shown() as f64 * 1000. / self.elapsed_ms.max(1) as f64
    }

    pub fn spacing(&self) -> Option<crate::benchmarks::results::Spacing> {
        self.queue.map(|q| crate::benchmarks::results::Spacing {
            start: Some(q.motion_spacing_at_start),
            changed: Some(q.motion_spacing_changed),
        })
    }

    /// Milliseconds between consecutive fresh frames, freezes included.
    fn gaps(&self) -> bench::Distribution {
        bench::Distribution::summarize(
            self.presented
                .windows(2)
                .map(|p| (p[1][4] - p[0][4]) as f64 / 1000.),
        )
    }

    pub fn summarize(&self, samples: &bench::Accumulator) -> bench::Summary {
        self.complete(samples.summarize())
    }

    /// Replace sampled values that the recorded frames measure exactly.
    pub fn complete(&self, mut summary: bench::Summary) -> bench::Summary {
        // The 250 ms samples hold a smoothed interval and leave out gaps of
        // 250 ms or more, which hid freezes. Use every recorded frame instead.
        // Playback already stores these timestamps, so this adds no sampling.
        // A manual run records `MANUAL_ROWS` frames, about 4.5 minutes at
        // 60 fps. Later ones count only in `presented_dropped_rows`.
        // Clients without a frame trace keep the sampled values.
        if self.presented.len() > 1 {
            summary.present_interval_ms = self.gaps();
        }
        // A short-lived change may fall between two 250 ms samples.
        if self.mixed {
            if let Some(cadence) = &mut summary.cadence {
                cadence.pacing = None;
            }
        }
        summary
    }

    pub fn save(&self, report: &bench::Report, home: &Path) -> io::Result<()> {
        let paths = report.save_in_with_json(home, |path| {
            let mut file = BufWriter::with_capacity(65536, std::fs::File::create(path)?);
            let json = report.to_json();
            let prefix = json
                .trim_end()
                .strip_suffix('}')
                .ok_or(io::ErrorKind::InvalidData)?;
            file.write_all(prefix.as_bytes())?;
            self.write_header(&mut file, self.route.as_deref())?;
            self.write_run(&mut file, report)?;
            file.write_all(b"}")?;
            file.flush()
        })?;
        // The export worker confirms both final files before any automatic
        // reconnect. Endurance uses the same barrier for each segment.
        if self.extreme_segment != 0 {
            for path in [paths.json, paths.csv] {
                std::fs::File::options()
                    .write(true)
                    .open(path)?
                    .sync_all()?;
            }
        }
        Ok(())
    }

    // Shared metadata at the document root. The Switch interval for two
    // images is the platform default, not read back from the compositor.
    pub fn write_header(&self, file: &mut impl Write, route: Option<&str>) -> io::Result<()> {
        let display = self.last_mode.and_then(|(_, d)| d);
        let header = serde_json::json!({
            "version": option_env!("ARTEMIS_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
            "trace_version": 1,
            "route_sample": route,
            "triple_buffer": display.map(|d| d.triple_buffer),
            "buffer_count": display.map(|d| d.buffer_count),
            "swap_interval": display.map(|d| d.swap_interval),
            "swap_interval_source": display.map(|d| d.swap_interval_source),
            "queue_settings": self.queue,
            "gpu_overlap": cfg!(feature = "switch-gpu-overlap"),
            "early_post_fence": cfg!(all(feature = "switch-early-post-fence", feature = "switch-gpu-overlap")),
            "queued_prep": cfg!(feature = "switch-queued-prep"),
            "adaptive_reserve": cfg!(feature = "switch-adaptive-reserve"),
            "network_columns": network::COLUMNS,
            "decoded_columns": bench::DECODE_COLUMNS,
            "presented_columns": PRESENTED_COLUMNS,
            "graphics_columns": GRAPHICS_COLUMNS,
            "link_columns": bench::LINK_COLUMNS,
            "wifi_columns": ["sampled_us", "signal_bars", "rssi_dbm"],
            "manual_intervention_columns": ["action", "frame", "at_us"],
            "auto_omission_columns": ["frame", "selected_us"],
            "timing": {
                "wifi": "cached device reading at link tick, bars 0-3, null RSSI when unavailable",
                "presented_us": "playback clock after Present returns, scanout unobserved",
                "assembled_us": "presented uses decoded.submitted_us on the playback clock for matched IDs",
                "transport_clock": "network_frames and decoded.receive_us/enqueue_us",
                "cpu_tick_hz": 19_200_000,
                "gpu_tick_hz": 614_400_000,
                "gpu": "retired submissions only, zero timestamps unavailable, kind 1 fresh, 2 retained, 3 refill, 4 overlay, 5 restore",
                "retired_passes": "previous GPU work, use gpu frame and kind for attribution"
            }
        });
        write_fields(file, header)?;
        #[cfg(any(test, feature = "switch-media"))]
        {
            file.write_all(br#","gpu_columns":"#)?;
            serde_json::to_writer(file, &artemis_render::GPU_TRACE_COLUMNS)?;
        }
        Ok(())
    }

    pub fn write_run(&self, file: &mut impl Write, report: &bench::Report) -> io::Result<()> {
        let preset = self
            .last_mode
            .filter(|_| !self.mixed)
            .map_or("Mixed or unknown", |(p, _)| p.label());
        let frames = &self.presented;
        let gap = self.gaps();
        let pipeline = bench::Distribution::summarize(
            frames
                .iter()
                .filter(|p| p[0] >= 0)
                .map(|p| (p[4] - p[1]) as f64 / 1000.),
        );
        let hitch_us = 1_500_000 / report.profile.fps.clamp(1, 60) as i64;
        let gpu = self.drain.as_ref().map_or(&self.gpu, |d| &d.gpu);
        let total = self.shown();
        let stats = serde_json::json!({
            "count": total,
            "fps": self.shown_fps(),
            "hitches": frames.windows(2).filter(|p| p[1][4] - p[0][4] > hitch_us).count(),
            "pipeline_ms_mean": pipeline.mean,
            "pipeline_ms_median": pipeline.median,
            "pipeline_ms_p99": pipeline.p99,
            "gap_ms_mean": gap.mean,
            "gap_ms_median": gap.median,
            "gap_ms_p95": gap.p95,
            "gap_ms_p99": gap.p99,
            "gap_ms_max": gap.max,
            "gaps_over_25ms": frames.windows(2).filter(|p| p[1][4] - p[0][4] > 25_000).count(),
            "menu_frames": frames.iter().filter(|p| p[8] != 0).count(),
            "gpu_retired": gpu.iter().filter(|g| g[2] == 1).count(),
            "gpu_timed": gpu.iter().filter(|g| g[2] == 1 && g[14] > 0 && g[15] > g[14]).count()
        });
        write_fields(
            file,
            serde_json::json!({
                "preset": preset,
                "fresh": stats,
                // Tells these files from older ones with sampled intervals.
                "present_interval_source": if frames.len() > 1 { "fresh frames" } else { "samples" },
                "elapsed_ms": self.elapsed_ms,
                "mode_dropped_rows": self.modes_dropped,
                "decoded_dropped_rows": self.decoded.dropped,
                "presented_dropped_rows": self.presented_dropped,
                "manual_interventions": self.manual_interventions,
                "manual_interventions_dropped_rows": self.interventions_dropped,
                "auto_omissions": self.auto_omissions,
                "auto_omissions_dropped_rows": self.omissions_dropped,
                "gpu_dropped_rows": self.drain.as_ref().map_or(self.gpu_dropped, |d| u64::from(d.gpu_dropped)),
                "gpu_fifo_dropped_rows": self.gpu_fifo_dropped,
                "network_available": self.network.available,
                "network_dropped_rows": self.network.dropped,
                "link_dropped_rows": self.link_dropped,
                "summary_dropped_samples": self.summary_dropped_samples
            }),
        )?;
        #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
        if let Some((stats, history)) = &self.delay_evidence {
            #[cfg(any(test, feature = "switch-display-sweep"))]
            if let Some(run) = self.low_run {
                write_fields(
                    file,
                    serde_json::json!({ "low_run": run, "low_total": self.extreme_total, "low_seconds": self.extreme_seconds, "low_segment": self.extreme_segment }),
                )?;
            }
            // Extreme trials belong to this recording. Never leave their
            // assignment in the renderer history for a later benchmark.
            #[cfg(any(test, feature = "switch-display-sweep"))]
            let history = if let Some((run, trial)) = &self.extreme {
                write_fields(
                    file,
                    serde_json::json!({ "extreme_run": run, "extreme_total": self.extreme_total, "extreme_seconds": self.extreme_seconds, "extreme_segment": self.extreme_segment }),
                )?;
                let mut snapshot = *history;
                snapshot.reservation_trial = Some(trial.report());
                snapshot
            } else {
                *history
            };
            write_fields(
                file,
                serde_json::json!({
                    "gpu_recovery": {
                        "stats": stats,
                        "renderer_history": history,
                        "candidate_columns": ["frame", "selected_us", "median_age_us", "steady_frames"],
                        "first_skip_columns": ["frame", "selected_us"]
                    }
                }),
            )?;
        }
        file.write_all(br#","presentation_modes":"#)?;
        serde_json::to_writer(&mut *file, &self.modes)?;
        file.write_all(br#","decoded":"#)?;
        serde_json::to_writer(&mut *file, self.decoded.rows())?;
        file.write_all(br#","presented":"#)?;
        serde_json::to_writer(&mut *file, frames)?;
        file.write_all(br#","graphics":"#)?;
        serde_json::to_writer(&mut *file, &self.graphics)?;
        if !self.dashboard_refreshes.is_empty() || self.dashboard_dropped != 0 {
            write_fields(
                file,
                serde_json::json!({
                    "dashboard_after_present_columns": ["presented_index", "prepare_us", "upload_us"],
                    "dashboard_after_present_dropped_rows": self.dashboard_dropped
                }),
            )?;
            file.write_all(br#","dashboard_after_present":"#)?;
            serde_json::to_writer(&mut *file, &self.dashboard_refreshes)?;
        }
        if let Some(trial) = &self.drain {
            file.write_all(br#","drain":"#)?;
            serde_json::to_writer(&mut *file, trial)?;
        } else {
            file.write_all(br#","gpu":"#)?;
            serde_json::to_writer(&mut *file, &self.gpu)?;
        }
        if let Some(phase) = &self.phase_lock {
            file.write_all(br#","phase_lock":"#)?;
            serde_json::to_writer(&mut *file, phase)?;
        }
        file.write_all(br#","network_frames":"#)?;
        serde_json::to_writer(&mut *file, &self.network.rows)?;
        file.write_all(br#","wifi_samples":"#)?;
        serde_json::to_writer(&mut *file, &self.wifi)?;
        file.write_all(br#","link_samples":"#)?;
        let rows: Vec<_> = self.link.iter().map(|s| s.row()).collect();
        serde_json::to_writer(file, &rows)?;
        Ok(())
    }
}

// Append small metadata objects to the existing C++-compatible JSON object.
// Keep all large arrays out of Value and stream them directly to the file.
fn write_fields(file: &mut impl Write, fields: serde_json::Value) -> io::Result<()> {
    for (key, value) in fields.as_object().unwrap() {
        write!(file, r#","{key}":{value}"#)?;
    }
    Ok(())
}

impl<T: Transport + Clone + Send + 'static> StreamMenu<T> {
    pub(super) fn sync_benchmark(&mut self, now: u64) {
        if self.model.benchmark.running() {
            if self.capture.active.is_none() {
                self.capture.frozen = None;
                self.model.benchmark_save = SaveStatus::Idle;
                let trace = Trace::start(
                    &self.capture,
                    self.live().profile.pacing_preset(),
                    now,
                    MANUAL_ROWS,
                    MANUAL_ROWS,
                    None,
                );
                self.capture.active = Some(trace);
                #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
                {
                    let spacing = self.motion_spacing();
                    let in_place = self.model.in_place == Some(true);
                    if let Some(q) = self.capture.active.as_mut().and_then(|t| t.queue.as_mut()) {
                        q.motion_spacing_at_start = spacing;
                        q.in_place_at_start = in_place;
                        q.display_clock_at_start = self.model.live().display_clock == Some(true);
                    }
                }
            }
        } else if let Some(mut trace) = self.capture.active.take() {
            trace.stop(now);
            let mut report = self.benchmark_report(Default::default(), self.runtime.clone());
            self.saves.distinct(&mut report);
            // Extreme runs export themselves and report through their own status.
            let automatic = trace.extreme_segment == 0;
            self.capture.frozen = Some((Arc::new(trace), report));
            if automatic {
                self.autosave();
            }
        } else if !self.model.benchmark.can_reset() {
            if let Some((trace, _)) = self.capture.frozen.take() {
                self.saves.discard(&trace);
                self.model.benchmark_save = SaveStatus::Idle;
            }
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_queue(
        &mut self,
        frames: i32,
        tuning: artemis_video::pacing::FrameTuning,
        auto_display_queue_recovery: bool,
        early_image_acquisition: bool,
    ) {
        self.capture.queue = Some(QueueSettings {
            display_clock_at_start: false,
            display_clock_changed: false,
            clock_observer_started: false,
            clock_ticks_late_losses: [0; 3],
            clock_locked_polls: 0,
            clock_fallback_polls: 0,
            in_place_at_start: false,
            in_place_changed: false,
            motion_spacing_at_start: false,
            motion_spacing_changed: false,
            auto_display_queue_recovery,
            early_image_acquisition,
            early_image_acquisition_effective: false,
            startup_images: None,
            frames_queue_size: frames,
            jitter_buffer: tuning.jitter_buffer,
            spike_buffer: tuning.spike_buffer,
            gradual_release: tuning.gradual_release,
            preallocate_frames: tuning.preallocate_frames,
        });
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_startup_images(&mut self, startup: crate::image_rotation::Startup) {
        if let Some(q) = &mut self.capture.queue {
            q.startup_images = Some(startup);
            q.early_image_acquisition_effective = startup.effective;
        }
        if let Some(q) = self.active_trace().and_then(|t| t.queue.as_mut()) {
            q.startup_images = Some(startup);
            q.early_image_acquisition_effective = startup.effective;
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn renderer_opened(
        &mut self,
        triple: bool,
        docked: bool,
        source: Size,
        output: Size,
    ) {
        let display = Display {
            renderer_id: self.capture.display.map_or(1, |d| d.renderer_id + 1),
            operation_mode: if docked { "docked" } else { "handheld" },
            source_size: [source.width, source.height],
            output_size: [output.width, output.height],
            triple_buffer: triple,
            buffer_count: if triple { 3 } else { 2 },
            swap_interval: u8::from(!triple),
            swap_interval_source: if triple { "explicit" } else { "default" },
        };
        self.capture.display = Some(display);
        let preset = self.effective_preset();
        if let Some(trace) = self.active_trace() {
            if let Some(p) = trace.drain.as_mut().and_then(|d| d.probe.as_mut()) {
                p.stop("Renderer changed");
            }
            trace.last_fifo_count = 0;
            trace.mode(preset, Some(display));
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    #[cfg(any(test, feature = "switch-display-sweep"))]
    pub(crate) fn arm_extreme_plan(&mut self, plan: sweep::ExtremeRun) {
        self.capture.extreme_plan = Some(plan);
        self.model.extreme_total = plan.total;
        self.model.comparison_status = ComparisonStatus::ExtremeWaiting { run: plan.number };
    }

    #[cfg(test)]
    pub(crate) fn arm_extreme(&mut self, run: u8, control: bool) {
        self.arm_extreme_plan(sweep::ExtremeRun {
            low_latency: false,
            number: run,
            control,
            total: 2,
            seconds: 240,
        });
    }

    #[cfg(any(
        test,
        all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-display-sweep"
        )
    ))]
    fn start_extreme_segment(&mut self, now: u64, plan: sweep::ExtremeRun, segment: u8) {
        self.sync_benchmark(now);
        let trace = self.capture.active.as_mut().unwrap();
        trace.extreme_segment = segment;
        trace.extreme_total = plan.total;
        trace.extreme_seconds = plan.seconds;
        if plan.low_latency {
            // Exercise normal startup and recovery, without a continuous reservation.
            trace.low_run = Some(plan.number);
            return;
        }
        trace.extreme = Some((
            plan.number,
            Box::new(crate::presentation_delay::ReserveTrial::continuous(
                plan.control,
                plan.seconds,
            )),
        ));
    }

    #[cfg(any(
        test,
        all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-display-sweep"
        )
    ))]
    pub(super) fn cancel_extreme(&mut self) {
        use ComparisonStatus::*;
        match self.model.comparison_status {
            ExtremeWaiting { run } | ExtremeRunning { run, .. } => {
                self.capture.extreme_plan = None;
                self.capture.active = None;
                self.model.benchmark.reset();
                self.model.comparison_status = ExtremeCancelled { run };
            }
            _ => (),
        }
    }

    // Use the same bounded capture and export as Performance, without opening
    // the menu. Drive the clock from the existing 250 ms metrics tick. Counting
    // frames would stretch the run during a stall or on sparse host updates.
    #[cfg(any(
        test,
        all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-display-sweep"
        )
    ))]
    pub(super) fn advance_extreme(&mut self, now: u64, snapshot: &StreamSnapshot) {
        use ComparisonStatus::*;
        if matches!(self.worker, Some((Job::Segment(_), _))) {
            let _ = self.poll_worker();
        }
        match self.model.comparison_status {
            ExtremeWaiting { run } => {
                // Starting before renderer_opened would record a spurious
                // display change and permanently disarm the reservation trial.
                if self.capture.display.is_none() || snapshot.pipeline.first_present.is_none() {
                    return;
                }
                let Some(plan) = self.capture.extreme_plan else {
                    self.model.comparison_status = ExtremeFailed { run };
                    return;
                };
                if self.home.is_none()
                    || self.worker.is_some()
                    || self.comparison.is_some()
                    || !self.model.benchmark.start(self.live().profile.fps)
                {
                    self.model.comparison_status = ExtremeFailed { run };
                    return;
                }
                self.capture.extreme_started_ms = now;
                self.start_extreme_segment(now, plan, 1);
                self.model.comparison_status = ExtremeRunning {
                    run,
                    remaining: plan.seconds,
                };
            }
            ExtremeRunning { run, .. } => {
                let (Some(trace), Some(plan)) =
                    (self.capture.active.as_ref(), self.capture.extreme_plan)
                else {
                    self.model.comparison_status = ExtremeFailed { run };
                    return;
                };
                let elapsed = now.saturating_sub(self.capture.extreme_started_ms);
                let remaining = plan.seconds.saturating_sub(elapsed / 1000);
                let segment = trace.extreme_segment;
                let split = (plan.low_latency || plan.seconds == 1800)
                    && u64::from(segment) * 180 < plan.seconds
                    && elapsed >= u64::from(segment) * 180_000;
                self.model.comparison_status = ExtremeRunning { run, remaining };
                if remaining > 0 && !split {
                    return;
                }
                // Preserve a single connection and GPU trace across bounded exports.
                // Never wait for a slow SD card or allow a failed part to resume.
                let recorded = !trace.presented.is_empty() && trace.delay_evidence.is_some();
                let fifo = trace.last_fifo_count;
                let route = trace.route.clone();
                let evidence = trace.delay_evidence;
                self.model.benchmark.freeze();
                self.sync_benchmark(now);
                if !recorded
                    || !self.model.benchmark.can_save()
                    || (split && remaining == 0)
                    || !self.start_export(run, split)
                {
                    self.model.comparison_status = ExtremeFailed { run };
                } else if split {
                    if !self.model.benchmark.start(self.live().profile.fps) {
                        self.model.comparison_status = ExtremeFailed { run };
                        return;
                    }
                    self.start_extreme_segment(now, plan, segment + 1);
                    let next = self.capture.active.as_mut().unwrap();
                    next.gpu_started = true;
                    next.last_fifo_count = fifo;
                    next.route = route;
                    next.delay_evidence = evidence;
                } else {
                    self.model.comparison_status = ExtremeSaving { run };
                }
            }
            ExtremeSaving { .. } => {
                // The input lane may be handling every gameplay sample.
                if let Some((Job::Export(_), _)) = &self.worker {
                    let _ = self.poll_worker();
                }
            }
            _ => (),
        }
    }

    #[cfg(any(
        test,
        all(
            target_os = "horizon",
            feature = "switch-media",
            feature = "switch-display-sweep"
        )
    ))]
    pub(crate) fn extreme_trial(&mut self) -> Option<&mut crate::presentation_delay::ReserveTrial> {
        let t = self.active_trace()?;
        let (_, trial) = t.extreme.as_mut()?;
        if t.mixed
            || t.modes.len() != 1
            || !matches!(
                t.last_mode,
                Some((
                    PacingPreset::Extreme,
                    Some(Display {
                        operation_mode: "handheld",
                        source_size: [1280, 720],
                        output_size: [1280, 720],
                        triple_buffer: true,
                        swap_interval: 0,
                        ..
                    })
                ))
            )
        {
            trial.stop("capture_changed");
        } else if !t.network.available
            || t.network.dropped != 0
            || t.modes_dropped != 0
            || t.gpu_fifo_dropped != 0
            || t.gpu_dropped != 0
            || t.presented_dropped != 0
            || t.decoded.dropped != 0
            || t.omissions_dropped != 0
        {
            trial.stop("trace_loss");
        }
        Some(trial)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    #[cfg(any(test, feature = "switch-display-sweep"))]
    pub(crate) fn recovery_trace_clean(&mut self) -> bool {
        self.testing_recovery()
            && self.active_trace().is_some_and(|t| {
                !t.mixed
                    && t.drain.as_ref().is_some_and(|d| d.gpu_dropped == 0)
                    && t.modes_dropped == 0
                    && t.gpu_fifo_dropped == 0
                    && t.gpu_dropped == 0
                    && t.presented_dropped == 0
                    && t.decoded.dropped == 0
                    && t.omissions_dropped == 0
            })
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_delay_evidence(
        &mut self,
        delay: &crate::presentation_delay::PresentationDelay,
    ) {
        if let Some(trace) = self.active_trace() {
            trace.delay_evidence = Some((delay.stats(), delay.evidence));
        }
    }

    /// None outside a recording, otherwise true once at the start. Capture
    /// mode boundaries before the first decode or draw under the new preset.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn trace_pump(&mut self) -> Option<bool> {
        let preset = self.effective_preset();
        let display = self.capture.display;
        let spacing = self.motion_spacing();
        let in_place = self.model.in_place == Some(true);
        let enabled = self.model.live().display_clock == Some(true);
        let (locked, ticks, late, losses) = self.model.clock_status;
        let started = self.model.clock_available;
        // The menu suspends alignment and retains the last lock reading.
        let scheduling = enabled && started && !self.visible() && !in_place && !self.drain_active();
        let trace = self.active_trace()?;
        if let Some(q) = &mut trace.queue {
            q.clock_observer_started = started;
            q.clock_ticks_late_losses = [ticks, late, losses];
            q.display_clock_changed |= enabled != q.display_clock_at_start;
            q.clock_locked_polls += u64::from(scheduling && locked);
            q.clock_fallback_polls += u64::from(scheduling && !locked);
            q.motion_spacing_changed |= spacing != q.motion_spacing_at_start;
            q.in_place_changed |= in_place != q.in_place_at_start;
        }
        trace.mode(preset, display);
        Some(!std::mem::replace(&mut trace.gpu_started, true))
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_decoded(&mut self) -> Option<&mut bench::DecodeTrace> {
        self.active_trace().map(|trace| &mut trace.decoded)
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_phase(
        &mut self,
        negotiated: bool,
        message: Option<crate::phase::Message>,
    ) {
        let Some(trace) = self.active_trace() else {
            return;
        };
        let stats = trace.phase_lock.get_or_insert_with(Default::default);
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

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_gpu(&mut self, row: [i64; 20]) -> Option<crate::phase::Message> {
        let trace = self.active_trace()?;
        // The native FIFO exports the same cumulative count on each row.
        let dropped = row[19].max(0) as u64;
        trace.gpu_fifo_dropped += dropped.saturating_sub(trace.last_fifo_count);
        trace.last_fifo_count = dropped;
        if let Some(trial) = &mut trace.drain {
            if let Some(p) = &mut trial.probe {
                if dropped != 0 || trial.gpu.len() >= trial.gpu.capacity() {
                    p.stop("Trace incomplete");
                } else {
                    p.observe(&row);
                }
            }
            if trial.gpu.len() < trial.gpu.capacity() {
                if let Some(r) = &mut trial.recovery {
                    r.observe(&trace.presented, &row);
                }
                trial.gpu.push(row);
                if let Some(s) = trial.steering.as_mut() {
                    return s.observe(&trace.presented, &row);
                }
            } else {
                trial.gpu_dropped = trial.gpu_dropped.saturating_add(1);
                return trial.steering.as_mut()?.reset();
            }
        } else if trace.gpu.len() < trace.gpu.capacity() {
            trace.gpu.push(row);
        } else {
            trace.gpu_dropped += 1;
        }
        None
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_intervention(&mut self, action: &'static str, frame: i32, at_us: u64) {
        if let Some(trace) = self.active_trace() {
            if trace.manual_interventions.len() < trace.manual_interventions.capacity() {
                trace.manual_interventions.push((action, frame, at_us));
            } else {
                trace.interventions_dropped += 1;
            }
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_auto_omission(&mut self, frame: i32, selected_us: u64) {
        if let Some(trace) = self.active_trace() {
            if trace.auto_omissions.len() < trace.auto_omissions.capacity() {
                trace
                    .auto_omissions
                    .push([i64::from(frame), selected_us as i64]);
            } else {
                trace.omissions_dropped += 1;
            }
        }
    }

    /// Uses the counters and ping the HUD already read on this tick.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_link(
        &mut self,
        sample: bench::LinkSample,
        wifi: Option<bench::WifiSignal>,
    ) {
        if let Some(trace) = self.active_trace() {
            if trace.link.len() < trace.link.capacity() {
                if let Some(wifi) = wifi.filter(|_| trace.wifi.len() < trace.wifi.capacity()) {
                    trace.wifi.push((sample.at_us, wifi.bars, wifi.rssi_dbm));
                }
                trace.link.push(sample);
            } else {
                trace.link_dropped += 1;
            }
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_dashboard_refresh(
        &mut self,
        returned_us: i64,
        prepare: std::time::Duration,
        upload: std::time::Duration,
    ) {
        let Some(trace) = self.active_trace() else {
            return;
        };
        // Never attach work beyond the bounded prefix to its final row.
        if trace.presented_dropped != 0
            || trace.presented.last().is_none_or(|p| p[4] != returned_us)
            || trace.dashboard_refreshes.len() >= trace.dashboard_refreshes.capacity()
        {
            trace.dashboard_dropped += 1;
            return;
        }
        trace.dashboard_refreshes.push([
            (trace.presented.len() - 1) as u32,
            u32::try_from(prepare.as_micros()).unwrap_or(u32::MAX),
            u32::try_from(upload.as_micros()).unwrap_or(u32::MAX),
        ]);
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn capture_present(
        &mut self,
        frame: [i64; 9],
        consumer_running_behind: Option<bool>,
        direct: bool,
        upload_pixels: Option<u32>,
        submit_us: Option<u64>,
        passes: &artemis_video::stats::PassTimes,
    ) {
        let live = self.model.live();
        // -1 means unavailable or no upload. Zero is a real measurement or clear.
        let us = |v: Option<u64>| v.and_then(|u| i32::try_from(u).ok()).unwrap_or(-1);
        let graphics = [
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
            i32::from(self.effective_rcas()),
            i32::from(live.profile.dithering),
            consumer_running_behind.map_or(-1, i32::from),
            us(self.model.clock_phase_us),
        ];
        let Some(trace) = self.active_trace() else {
            return;
        };
        if let Some(p) = trace.drain.as_mut().and_then(|d| d.probe.as_mut()) {
            if !direct {
                p.stop("Renderer fallback");
            }
        }
        if trace.presented.len() >= trace.presented.capacity().min(trace.graphics.capacity()) {
            trace.presented_dropped += 1;
            return;
        }
        trace.presented.push(frame);
        trace.graphics.push(graphics);
    }
}
