//! Port of BenchmarkAccumulator. Capture f32 samples, aggregate in f64.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Distribution {
    pub mean: f64,
    pub median: f64,
    pub p95: f64,
    pub p99: f64,
    pub min: f64,
    pub max: f64,
}

fn interpolate(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = fraction.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lower = index.floor() as usize;
    let upper = index.ceil() as usize;
    if lower == upper {
        return sorted[lower];
    }
    let weight = index - lower as f64;
    sorted[lower] * (1.0 - weight) + sorted[upper] * weight
}

pub fn percentile(mut values: Vec<f64>, fraction: f64) -> f64 {
    values.retain(|v| v.is_finite());
    values.sort_unstable_by(f64::total_cmp);
    interpolate(&values, fraction)
}

impl Distribution {
    pub fn summarize(values: impl IntoIterator<Item = f64>) -> Self {
        let mut values: Vec<_> = values.into_iter().filter(|v| v.is_finite()).collect();
        if values.is_empty() {
            return Self::default();
        }
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        values.sort_unstable_by(f64::total_cmp);
        Self {
            mean,
            median: interpolate(&values, 0.50),
            p95: interpolate(&values, 0.95),
            p99: interpolate(&values, 0.99),
            min: values[0],
            max: values[values.len() - 1],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub received_frames: u64,
    pub network_dropped_frames: u64,
    pub queue_underflows: u64,
    pub queue_skipped_frames: u64,
    pub queue_overflow_drops: u64,
    pub queue_pacing_skips: u64,
    pub queue_resyncs: u64,
}

impl Counters {
    fn delta(self, first: Self) -> Self {
        Self {
            received_frames: self.received_frames.saturating_sub(first.received_frames),
            network_dropped_frames: self
                .network_dropped_frames
                .saturating_sub(first.network_dropped_frames),
            queue_underflows: self.queue_underflows.saturating_sub(first.queue_underflows),
            queue_skipped_frames: self
                .queue_skipped_frames
                .saturating_sub(first.queue_skipped_frames),
            queue_overflow_drops: self
                .queue_overflow_drops
                .saturating_sub(first.queue_overflow_drops),
            queue_pacing_skips: self
                .queue_pacing_skips
                .saturating_sub(first.queue_pacing_skips),
            queue_resyncs: self.queue_resyncs.saturating_sub(first.queue_resyncs),
        }
    }
}

/// Cumulative during capture, interval deltas in a completed summary.
/// A recovery belongs to the interval in which its next frame arrives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CadenceCounters {
    pub skip_timing: artemis_video::pacing::SkipTiming,
    pub pacing: Option<artemis_video::pacing::Pacing>,
    pub queue_target: usize,
    pub handoff_skips: u64,
    pub unknown_arrival: u64,
    pub rtp_intervals: u64,
    pub rtp_ticks: u64,
    pub assembly_intervals: u64,
    pub assembly_delays: u64,
    pub recovered_runs: u64,
    pub quick_runs: u64,
    pub received_by_first: u64,
    pub decoded_by_first: u64,
    pub scheduled_holds: u64,
}

impl CadenceCounters {
    pub fn mode_label(self) -> &'static str {
        match self.pacing {
            Some(artemis_video::pacing::Pacing::Adaptive) => "Smooth",
            Some(artemis_video::pacing::Pacing::Extreme) => "Extreme",
            Some(artemis_video::pacing::Pacing::Balanced) => "Balanced",
            Some(artemis_video::pacing::Pacing::LowLatency) => "Low latency",
            None => "Mixed or unknown",
        }
    }

    pub fn rtp_fps(self) -> Option<f64> {
        if self.rtp_ticks == 0 || self.rtp_intervals == 0 {
            return None;
        }
        Some(90_000.0 * self.rtp_intervals as f64 / self.rtp_ticks as f64)
    }

    pub fn delta(self, first: Self) -> Self {
        Self {
            skip_timing: self.skip_timing.since(first.skip_timing),
            pacing: self.pacing,
            queue_target: self.queue_target,
            handoff_skips: self.handoff_skips.saturating_sub(first.handoff_skips),
            unknown_arrival: self.unknown_arrival.saturating_sub(first.unknown_arrival),
            rtp_intervals: self.rtp_intervals.saturating_sub(first.rtp_intervals),
            rtp_ticks: self.rtp_ticks.saturating_sub(first.rtp_ticks),
            assembly_intervals: self
                .assembly_intervals
                .saturating_sub(first.assembly_intervals),
            assembly_delays: self.assembly_delays.saturating_sub(first.assembly_delays),
            recovered_runs: self.recovered_runs.saturating_sub(first.recovered_runs),
            quick_runs: self.quick_runs.saturating_sub(first.quick_runs),
            received_by_first: self
                .received_by_first
                .saturating_sub(first.received_by_first),
            decoded_by_first: self.decoded_by_first.saturating_sub(first.decoded_by_first),
            scheduled_holds: self.scheduled_holds.saturating_sub(first.scheduled_holds),
        }
    }
}

/// Milliseconds from stream start. Missing measurements export as -1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Startup {
    pub first_packet_ms: Option<f32>,
    pub first_decode_ms: Option<f32>,
    pub first_present_ms: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub timestamp_ms: u64,
    pub host_fps: f32,
    pub received_fps: f32,
    pub decoded_fps: f32,
    pub rendered_fps: f32,
    pub receive_ms: f32,
    pub decode_ms: f32,
    pub decoder_delay_ms: f32,
    pub render_ms: f32,
    pub gpu_render_ms: f32,
    pub queue_depth: f32,
    pub queue_jitter_ms: f32,
    pub queue_wait_ms: f32,
    pub client_pipeline_ms: f32,
    pub present_interval_ms: f32,
    pub actual_video_mbps: f32,
    pub queue_target: f32,
    pub estimated_source_fps: f32,
    /// Cumulative counts at capture time.
    pub counters: Counters,
    pub cadence: Option<CadenceCounters>,
    pub startup: Startup,
}

impl Sample {
    fn processing_ms(&self) -> f64 {
        if self.client_pipeline_ms > 0.0 {
            return self.client_pipeline_ms as f64;
        }
        self.receive_ms as f64
            + self.decode_ms as f64
            + self.decoder_delay_ms as f64
            + self.render_ms as f64
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub sample_count: usize,
    pub duration_seconds: f64,
    pub host_fps: Distribution,
    pub received_fps: Distribution,
    pub decoded_fps: Distribution,
    pub rendered_fps: Distribution,
    pub receive_ms: Distribution,
    pub decode_ms: Distribution,
    pub decoder_delay_ms: Distribution,
    pub render_ms: Distribution,
    pub gpu_render_ms: Distribution,
    pub client_processing_ms: Distribution,
    pub queue_depth: Distribution,
    pub queue_jitter_ms: Distribution,
    pub queue_wait_ms: Distribution,
    pub client_pipeline_ms: Distribution,
    pub present_interval_ms: Distribution,
    pub actual_video_mbps: Distribution,
    /// Last sample minus first sample, with independent reset protection.
    pub counters: Counters,
    pub cadence: Option<CadenceCounters>,
    pub network_drop_percent: f64,
    pub startup: Startup,
    pub stability_score: f64,
}

impl Summary {
    pub fn score(&self, target_fps: i32) -> f64 {
        if self.sample_count == 0 || target_fps <= 0 {
            return 0.0;
        }
        let ratio = self.rendered_fps.mean / target_fps as f64;
        let budget = 1000.0 / target_fps as f64;
        let tail = self.client_processing_ms.p99 / budget;
        let c = self.counters;
        // The client includes overflow in skipped and as a separate penalty.
        let faults = c.queue_underflows as f64
            + c.queue_overflow_drops as f64
            + c.queue_resyncs as f64
            + c.queue_skipped_frames as f64;
        let mut score = 100.0;
        if ratio < 0.995 {
            score -= ((0.995 - ratio) * 140.0).min(35.0);
        }
        score -= (self.network_drop_percent * 25.0).min(45.0);
        if tail > 0.55 {
            score -= ((tail - 0.55) * 30.0).min(20.0);
        }
        score -= (faults * 0.75).min(15.0);
        score.clamp(0.0, 100.0)
    }

    pub fn status_text(&self, running: bool) -> String {
        if running {
            format!("{} · {:.0}/100", self.sample_count, self.stability_score)
        } else {
            format!(
                "{:.0}/100 · {:.2}% · {:.1}/{:.1} FPS · d {:.1} · gpu {:.1} · q {}",
                self.stability_score,
                self.network_drop_percent,
                self.rendered_fps.median,
                self.rendered_fps.p99,
                self.decode_ms.p99,
                self.gpu_render_ms.p99,
                self.counters.queue_skipped_frames
            )
        }
    }
}

pub struct Accumulator {
    target_fps: i32,
    samples: Vec<Sample>,
}

impl Default for Accumulator {
    fn default() -> Self {
        Self::new(60)
    }
}

impl Accumulator {
    pub fn new(target_fps: i32) -> Self {
        Self {
            target_fps: target_fps.max(1),
            samples: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }
    pub fn add(&mut self, sample: Sample) {
        self.samples.push(sample);
    }
    pub fn len(&self) -> usize {
        self.samples.len()
    }
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub(crate) fn cadence(&self) -> Option<CadenceCounters> {
        let first = self.samples.first()?.cadence?;
        let mut c = self.samples.last()?.cadence?.delta(first);
        if self
            .samples
            .iter()
            .any(|s| s.cadence.and_then(|v| v.pacing) != c.pacing)
        {
            c.pacing = None;
        }
        Some(c)
    }

    pub fn summarize(&self) -> Summary {
        let Some(first) = self.samples.first() else {
            return Summary::default();
        };
        let last = &self.samples[self.len() - 1];
        let counters = last.counters.delta(first.counters);
        let total = counters.received_frames as f64 + counters.network_dropped_frames as f64;
        let dist = |get: fn(&Sample) -> f32| {
            Distribution::summarize(self.samples.iter().map(get).map(f64::from))
        };
        let mut summary = Summary {
            sample_count: self.len(),
            duration_seconds: last.timestamp_ms.saturating_sub(first.timestamp_ms) as f64 / 1000.0,
            host_fps: dist(|s| s.host_fps),
            received_fps: dist(|s| s.received_fps),
            decoded_fps: dist(|s| s.decoded_fps),
            rendered_fps: dist(|s| s.rendered_fps),
            receive_ms: dist(|s| s.receive_ms),
            decode_ms: dist(|s| s.decode_ms),
            decoder_delay_ms: dist(|s| s.decoder_delay_ms),
            render_ms: dist(|s| s.render_ms),
            gpu_render_ms: dist(|s| s.gpu_render_ms),
            client_processing_ms: Distribution::summarize(
                self.samples.iter().map(Sample::processing_ms),
            ),
            queue_depth: dist(|s| s.queue_depth),
            queue_jitter_ms: dist(|s| s.queue_jitter_ms),
            queue_wait_ms: dist(|s| s.queue_wait_ms),
            client_pipeline_ms: dist(|s| s.client_pipeline_ms),
            present_interval_ms: dist(|s| s.present_interval_ms),
            actual_video_mbps: dist(|s| s.actual_video_mbps),
            counters,
            cadence: self.cadence(),
            network_drop_percent: counters.network_dropped_frames as f64 * 100.0 / total.max(1.0),
            startup: last.startup,
            stability_score: 0.0,
        };
        summary.stability_score = summary.score(self.target_fps);
        summary
    }
}
