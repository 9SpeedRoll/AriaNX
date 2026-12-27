use crate::{Accumulator, Counters, Sample, Startup, Summary};
use artemis_video::{
    pacing::QueueStats,
    stats::{DecodeStats, PipelineStats, RenderStats},
};
use std::time::Duration;

pub const SAMPLE_INTERVAL_MS: u64 = 250;

/// Pacing export. Keep the original six fields first. NVDEC mode zero
/// means no unambiguous sample was available for this picture.
pub const DECODE_COLUMNS: [&str; 15] = [
    "frame",
    "receive_us",
    "enqueue_us",
    "submitted_us",
    "decoded_us",
    "depth_before_push",
    "worker_start_us",
    "nvdec_mode",
    "nvdec_wait_us",
    "nvdec_dfs_us",
    "nvdec_cycles",
    "nvdec_before_hz",
    "nvdec_after_hz",
    "codec_send_us",
    "codec_output_us",
];
pub type DecodeRow = [i64; DECODE_COLUMNS.len()];

/// Owned by a single capture. Lend the allocation to the playback owner for
/// one pump so even a Stop between telemetry ticks includes the last batch.
#[derive(Default)]
pub struct DecodeTrace {
    rows: Vec<DecodeRow>,
    pub dropped: u64,
}

impl DecodeTrace {
    pub fn new(limit: usize) -> Self {
        let mut trace = Self::default();
        let _ = trace.rows.try_reserve_exact(limit);
        trace
    }

    pub fn push(&mut self, row: DecodeRow) {
        if self.rows.len() < self.rows.capacity() {
            self.rows.push(row);
        } else {
            self.dropped += 1;
        }
    }

    pub fn rows(&self) -> &[DecodeRow] {
        &self.rows
    }
}

/// Last decoded picture before scaling, paired with its negotiated codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedVideo {
    pub width: u32,
    pub height: u32,
    pub codec: &'static str,
}

/// Measurements from a single active session. Optional decoder-window values
/// override live pipeline averages when the native decoder provides them.
#[derive(Clone, Copy, Debug, Default)]
pub struct StreamSnapshot {
    pub decoded_video: Option<DecodedVideo>,
    pub delivery: Option<artemis_video::delivery::DeliveryStats>,
    pub decode: DecodeStats,
    pub render: RenderStats,
    pub pipeline: PipelineStats,
    pub queue: QueueStats,
    pub queue_target: usize,
    pub decoder_queue_wait_ms: f64,
    pub decoder_pipeline_ms: f64,
}

impl StreamSnapshot {
    pub fn cadence_counters(&self) -> crate::CadenceCounters {
        let q = self.queue;
        let r = q.recoveries;
        let d = self.delivery.unwrap_or_default();
        crate::CadenceCounters {
            skip_timing: q.skip_timing,
            pacing: q.pacing,
            queue_target: self.queue_target,
            handoff_skips: q.handoff_skips,
            unknown_arrival: r.unknown_arrival,
            rtp_intervals: d.intervals,
            rtp_ticks: d.ticks,
            assembly_intervals: d.compared,
            assembly_delays: d.delayed,
            recovered_runs: r.within_2_ms + r.within_5_ms + r.later,
            quick_runs: r.quick_runs,
            received_by_first: r.received_by_first,
            decoded_by_first: r.decoded_by_first,
            scheduled_holds: q.scheduled_holds,
        }
    }

    pub fn sample(&self, timestamp_ms: u64) -> Option<Sample> {
        let p = self.pipeline;
        let present = p.first_present?;
        let d = self.decode;
        let frames = d.performance_counters();
        let q = self.queue;
        let ms = |t: Duration| (t.as_secs_f64() * 1000.0) as f32;
        let prefer = |v: f64, fallback: f64| if v > 0.0 { v as f32 } else { fallback as f32 };
        Some(Sample {
            timestamp_ms,
            cadence: self.delivery.map(|_| self.cadence_counters()),
            host_fps: d.host_fps as f32,
            received_fps: d.received_fps as f32,
            decoded_fps: d.decoded_fps as f32,
            rendered_fps: self.render.rendered_fps as f32,
            receive_ms: d.current.receive_ms as f32,
            decode_ms: d.current.decoding_ms as f32,
            decoder_delay_ms: d.current.decoder_delay_ms as f32,
            render_ms: self.render.render.mean_ms as f32,
            gpu_render_ms: self.render.gpu.mean_ms as f32,
            queue_depth: q.depth as f32,
            queue_target: self.queue_target as f32,
            queue_jitter_ms: q.jitter_ms as f32,
            estimated_source_fps: q.source_fps as f32,
            present_interval_ms: p.present_interval_ms as f32,
            queue_wait_ms: prefer(self.decoder_queue_wait_ms, p.queue_wait.mean),
            client_pipeline_ms: prefer(self.decoder_pipeline_ms, p.client_pipeline.mean),
            actual_video_mbps: prefer(d.video_mbps, p.video_mbps),
            startup: Startup {
                first_packet_ms: p.first_packet.map(ms),
                first_decode_ms: p.first_decode.map(ms),
                first_present_ms: Some(ms(present)),
            },
            counters: Counters {
                received_frames: frames.received,
                network_dropped_frames: frames.dropped,
                queue_underflows: q.empty,
                queue_skipped_frames: q.dropped(),
                queue_overflow_drops: q.overflow,
                queue_pacing_skips: q.skipped,
                queue_resyncs: q.resyncs,
            },
        })
    }
}

/// Caller-driven equivalent of BenchmarkRuntime's sampling loop.
#[derive(Default)]
pub struct Benchmark {
    accumulator: Accumulator,
    frozen: Option<std::sync::Arc<Accumulator>>,
    running: bool,
    last_tick: Option<u64>,
}

impl Benchmark {
    pub fn start(&mut self, target_fps: i32) -> bool {
        if self.running {
            return false;
        }
        self.frozen = None;
        self.running = true;
        self.last_tick = None;
        self.accumulator = Accumulator::new(target_fps);
        true
    }

    /// Call on a monotonic millisecond clock. Pass None while inactive.
    /// Never backfill stale samples after suspension.
    pub fn tick(&mut self, now_ms: u64, session: Option<&StreamSnapshot>) -> bool {
        if !self.running
            || self
                .last_tick
                .is_some_and(|t| now_ms.saturating_sub(t) < SAMPLE_INTERVAL_MS)
        {
            return false;
        }
        self.last_tick = Some(now_ms);
        let Some(sample) = session.and_then(|s| s.sample(now_ms)) else {
            return false;
        };
        self.accumulator.add(sample);
        true
    }

    pub fn running(&self) -> bool {
        self.running
    }
    /// Move the samples without sorting or copying them on the presentation thread.
    pub fn freeze(&mut self) {
        if self.running {
            self.running = false;
            self.frozen = Some(std::sync::Arc::new(std::mem::take(&mut self.accumulator)));
        }
    }
    pub fn frozen(&self) -> Option<std::sync::Arc<Accumulator>> {
        self.frozen.clone()
    }
    fn samples(&self) -> &Accumulator {
        self.frozen.as_deref().unwrap_or(&self.accumulator)
    }
    pub fn sample_count(&self) -> usize {
        self.samples().len()
    }
    pub fn can_save(&self) -> bool {
        !self.running && self.sample_count() >= 2
    }
    pub fn can_reset(&self) -> bool {
        !self.running && self.sample_count() > 0
    }
    /// Cheap enough for navigation, which must see the same row indices as drawing.
    pub fn cadence(&self) -> Option<crate::CadenceCounters> {
        self.samples().cadence()
    }

    pub fn snapshot(&self) -> Summary {
        self.samples().summarize()
    }

    pub fn stop(&mut self) -> Summary {
        self.running = false;
        self.snapshot()
    }

    pub fn reset(&mut self) {
        self.running = false;
        self.last_tick = None;
        self.frozen = None;
        self.accumulator.reset();
    }
}
