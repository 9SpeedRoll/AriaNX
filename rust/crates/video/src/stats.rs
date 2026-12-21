//! Windowed decoder and renderer statistics and per-stream pipeline telemetry.
//! Feed packet and decode events even when the decoder buffers its output.

use crate::pacing::{FrameTiming, PresentCost};
use std::time::Duration;

const WINDOW: Duration = Duration::from_millis(250);

fn mbps(bytes: u64, elapsed: Duration) -> f64 {
    bytes as f64 * 8.0 / (elapsed.as_secs_f64() * 1e6)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DecodeAverages {
    pub receive_ms: f64,
    pub decoding_ms: f64,
    pub decoder_delay_ms: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DecodeStats {
    pub host_fps: f64,
    pub received_fps: f64,
    pub decoded_fps: f64,
    pub video_mbps: f64,
    pub network_dropped_frames: u64,
    /// Cumulative through the same window as network_dropped_frames.
    pub total_received_frames: u64,
    /// Frames in the most recently completed decoder window.
    pub current_received_frames: u64,
    pub current: DecodeAverages,
    /// As in FFmpegVideoDecoder, cached session averages cover prior windows.
    pub session: DecodeAverages,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameCounters {
    pub received: u64,
    pub dropped: u64,
}

impl FrameCounters {
    /// A zero baseline, an idle interval or both counters resetting implies no loss.
    pub fn loss_percent_since(self, previous: Self) -> f64 {
        if previous.received == 0 && previous.dropped == 0 {
            return 0.0;
        }
        let received = self.received.saturating_sub(previous.received);
        let lost = self.dropped.saturating_sub(previous.dropped);
        100.0 * lost as f64 / (received as f64 + lost as f64).max(1.0)
    }
}

impl DecodeStats {
    fn counters(&self) -> FrameCounters {
        FrameCounters {
            received: self.total_received_frames,
            dropped: self.network_dropped_frames,
        }
    }

    /// Match FFmpegVideoDecoder's published cache for PerformanceTab and
    /// BenchmarkRuntime. It accumulates received frames *after* publishing
    /// each window, but includes that window's drops in the published count.
    pub fn performance_counters(&self) -> FrameCounters {
        FrameCounters {
            received: self
                .total_received_frames
                .saturating_sub(self.current_received_frames),
            ..self.counters()
        }
    }

    /// Playback diagnostics use aligned windows for both counts.
    pub fn loss_percent_since(&self, previous: &Self) -> f64 {
        self.counters().loss_percent_since(previous.counters())
    }

    pub fn lite_healthy(&self, loss_percent: f64, rendered_fps: f64) -> bool {
        loss_percent <= 0.10
            && self.current.receive_ms <= 8.0
            && self.current.decoding_ms <= 12.0
            && rendered_fps >= 55.0
    }
}

#[derive(Default)]
struct DecodeTotals {
    received: u64,
    decoded: u64,
    receive_ms: u64,
    decode_us: u64,
    delay_ms: u64,
}

impl DecodeTotals {
    fn averages(&self) -> DecodeAverages {
        DecodeAverages {
            receive_ms: self.receive_ms as f64 / self.received.max(1) as f64,
            decoding_ms: self.decode_us as f64 / 1000.0 / self.decoded.max(1) as f64,
            decoder_delay_ms: self.delay_ms as f64 / self.decoded.max(1) as f64,
        }
    }
}

#[derive(Default)]
pub struct DecoderStats {
    start: Option<Duration>,
    last_frame: Option<u32>,
    bytes: u64,
    lost: u64,
    session_lost: u64,
    current: DecodeTotals,
    session: DecodeTotals,
    fps: u32,
}

impl DecoderStats {
    pub fn new(fps: u32) -> Self {
        Self {
            fps,
            ..Self::default()
        }
    }

    /// Observed sequence gaps including the open decoder window. Silence
    /// alone cannot establish how many frames the sender produced.
    pub fn missing_frames(&self) -> u64 {
        self.session_lost + self.lost
    }

    pub fn received(&mut self, now: Duration, number: u32, bytes: u64, reassembly_ms: u32) {
        self.start.get_or_insert(now);
        self.bytes += bytes;
        if let Some(prev) = self.last_frame {
            let delta = number.wrapping_sub(prev);
            // A repeated or stale packet must not create a huge unsigned loss.
            if delta > 0 && delta <= i32::MAX as u32 {
                self.lost += u64::from(delta - 1);
                self.last_frame = Some(number);
            }
        } else {
            self.last_frame = Some(number);
        }
        self.current.received += 1;
        self.current.receive_ms += u64::from(reassembly_ms);
    }

    /// Report the outputs of one submission. Only a successful decode with
    /// output closes a window. Decode time is accumulated in microseconds.
    pub fn decoded(&mut self, now: Duration, outputs: u32, decode_us: u64) -> Option<DecodeStats> {
        let elapsed = now.saturating_sub(self.start?);
        if outputs == 0 {
            return None;
        }
        let c = &mut self.current;
        c.decoded += u64::from(outputs);
        c.decode_us += decode_us;
        let pending =
            (self.session.received + c.received).saturating_sub(self.session.decoded + c.decoded);
        c.delay_ms += pending * u64::from(1000u32.checked_div(self.fps).unwrap_or(0));
        if elapsed < WINDOW {
            return None;
        }
        self.session_lost += self.lost;
        let result = DecodeStats {
            host_fps: (c.received + self.lost) as f64 / elapsed.as_secs_f64(),
            received_fps: c.received as f64 / elapsed.as_secs_f64(),
            decoded_fps: c.decoded as f64 / elapsed.as_secs_f64(),
            video_mbps: mbps(self.bytes, elapsed),
            network_dropped_frames: self.session_lost,
            total_received_frames: self.session.received + c.received,
            current_received_frames: c.received,
            current: c.averages(),
            session: self.session.averages(),
        };
        self.session.received += c.received;
        self.session.decoded += c.decoded;
        self.session.receive_ms += c.receive_ms;
        self.session.decode_us += c.decode_us;
        self.session.delay_ms += c.delay_ms;
        *c = DecodeTotals::default();
        self.bytes = 0;
        self.lost = 0;
        self.start = Some(now);
        Some(result)
    }
}

/// None excludes a pass from its average. Some(0) is a measured sample.
#[derive(Clone, Copy, Debug, Default)]
pub struct PassTimes {
    pub post_process_us: Option<u64>,
    pub dither_us: Option<u64>,
    pub upscale_us: Option<u64>,
    pub sharpen_us: Option<u64>,
    pub gpu_us: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PassStats {
    pub frames: u64,
    pub mean_ms: f64,
}

impl PassStats {
    fn sample(&mut self, us: Option<u64>) {
        if let Some(value) = us {
            self.frames += 1;
            self.mean_ms += (value as f64 / 1000.0 - self.mean_ms) / self.frames as f64;
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RenderStats {
    pub rendered_fps: f64,
    pub render: PassStats,
    pub post_process: PassStats,
    pub dither: PassStats,
    pub upscale: PassStats,
    pub sharpen: PassStats,
    pub gpu: PassStats,
}

#[derive(Default)]
pub struct RendererStats {
    start: Option<Duration>,
    starts_at_previous_draw: bool,
    window: RenderStats,
}

impl RendererStats {
    /// The direct path starts each 200 ms window on the first draw. Filtered
    /// windows run continuously from the previous 250 ms boundary.
    pub fn rendered(
        &mut self,
        before: Duration,
        after: Duration,
        direct: bool,
        passes: PassTimes,
    ) -> Option<RenderStats> {
        // Direct draws use the millisecond clock for both window endpoints.
        let millis = |t: Duration| Duration::from_millis(t.as_millis() as u64);
        let (before, after) = if direct {
            (millis(before), millis(after))
        } else {
            (before, after)
        };
        if self.window.render.frames == 0 {
            self.starts_at_previous_draw = !direct && self.start.is_some();
            if direct {
                self.start = Some(before);
            }
        }
        let elapsed = after.saturating_sub(*self.start.get_or_insert(before));
        let w = &mut self.window;
        let render_ms = after.saturating_sub(before).as_millis();
        w.render.sample(Some((render_ms * 1000) as u64));
        w.post_process.sample(passes.post_process_us);
        w.dither.sample(passes.dither_us);
        w.upscale.sample(passes.upscale_us);
        w.sharpen.sample(passes.sharpen_us);
        w.gpu.sample(passes.gpu_us);
        let interval = if direct {
            Duration::from_millis(200)
        } else {
            WINDOW
        };
        if elapsed < interval {
            return None;
        }
        // A fresh window needs its first draw as a baseline. Continuous
        // filtered windows already have one at the previous window's end.
        let intervals = w.render.frames - u64::from(!self.starts_at_previous_draw);
        w.rendered_fps = intervals as f64 / elapsed.as_secs_f64();
        self.start = (!direct).then_some(after);
        Some(std::mem::take(w))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Gaps {
    pub short: u64,
    pub long: u64,
    pub max_ms: f64,
}

impl Gaps {
    fn record(&mut self, prev: &mut Option<Duration>, now: Duration) -> Option<f64> {
        let ms = now.checked_sub(prev.replace(now)?)?.as_secs_f64() * 1000.0;
        self.short += u64::from(ms <= 5.0);
        self.long += u64::from(ms >= 25.0);
        self.max_ms = self.max_ms.max(ms);
        Some(ms)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Cadence {
    pub received: Gaps,
    pub assembled: Gaps,
    pub decoded: Gaps,
    pub draws: Gaps,
    pub frames: u64,
    pub outputs: u64,
    pub fresh: u64,
    pub repeats: u64,
    pub assembly_max_ms: f64,
    pub age_max_ms: f64,
}

/// Milliseconds. The client approximates p95 with an asymmetric moving
/// average that rises faster than it falls.
#[derive(Clone, Copy, Debug, Default)]
pub struct Latency {
    pub mean: f64,
    pub p95: f64,
}

fn smooth(value: &mut f64, sample: f64, alpha: f64) {
    *value = if *value <= 0.0 {
        sample
    } else {
        *value * (1.0 - alpha) + sample * alpha
    };
}

impl Latency {
    fn record(&mut self, sample: f64) {
        if sample.is_finite() && sample >= 0.0 {
            smooth(&mut self.mean, sample, 0.2);
            let alpha = if sample >= self.p95 { 0.35 } else { 0.05 };
            smooth(&mut self.p95, sample, alpha);
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PipelineStats {
    pub queue_wait: Latency,
    pub client_pipeline: Latency,
    pub decode: Latency,
    pub render: Latency,
    pub gpu_submit: Latency,
    pub present_interval_ms: f64,
    pub video_mbps: f64,
    pub first_packet: Option<Duration>,
    pub first_decode: Option<Duration>,
    pub first_present: Option<Duration>,
    pub present_cost: Option<PresentCost>,
}

#[derive(Default)]
pub struct Pipeline {
    start: Duration,
    stats: PipelineStats,
    cadence: Cadence,
    previous_packet: Option<Duration>,
    previous_assembly: Option<Duration>,
    previous_decode: Option<Duration>,
    previous_draw: Option<Duration>,
    selected: Option<Duration>,
    bytes_start: Option<Duration>,
    bytes: u64,
}

impl Pipeline {
    pub fn new(start: Duration) -> Self {
        Self {
            start,
            ..Self::default()
        }
    }
    pub fn snapshot(&self) -> PipelineStats {
        self.stats
    }

    /// Reset counters, retaining the preceding timestamps across log ticks.
    pub fn take_cadence(&mut self) -> Cadence {
        std::mem::take(&mut self.cadence)
    }

    /// Once per complete frame. Optional (first packet, assembled) times
    /// may use a separate transport clock.
    pub fn received(&mut self, now: Duration, bytes: u64, transport: Option<(Duration, Duration)>) {
        self.stats
            .first_packet
            .get_or_insert(now.saturating_sub(self.start));
        let c = &mut self.cadence;
        c.frames += 1;
        if let Some((first, ready)) = transport.filter(|(a, b)| b >= a) {
            c.received.record(&mut self.previous_packet, first);
            c.assembled.record(&mut self.previous_assembly, ready);
            c.assembly_max_ms = c
                .assembly_max_ms
                .max((ready - first).as_secs_f64() * 1000.0);
        }
        self.bytes += bytes;
        let elapsed = now.saturating_sub(*self.bytes_start.get_or_insert(now));
        if elapsed >= WINDOW {
            self.stats.video_mbps = mbps(self.bytes, elapsed);
            self.bytes_start = Some(now);
            self.bytes = 0;
        }
    }

    pub fn decoded(&mut self, frame: FrameTiming) {
        let now = frame.decode_done;
        self.stats
            .first_decode
            .get_or_insert(now.saturating_sub(self.start));
        self.cadence.outputs += 1;
        self.cadence.decoded.record(&mut self.previous_decode, now);
        if let Some(delta) = now.checked_sub(frame.network_complete) {
            self.stats.decode.record(delta.as_secs_f64() * 1000.0);
        }
    }

    pub fn selected(&mut self, now: Duration, frame: FrameTiming) {
        if let Some(delta) = now.checked_sub(frame.decode_done) {
            self.stats.queue_wait.record(delta.as_secs_f64() * 1000.0);
        }
        self.selected = Some(frame.network_complete);
    }

    pub fn presented(&mut self, now: Duration, render_ms: f64, gpu_submit_ms: f64) {
        let s = &mut self.stats;
        s.first_present
            .get_or_insert(now.saturating_sub(self.start));
        if let Some(network) = self.selected.take() {
            self.cadence.fresh += 1;
            if let Some(delta) = now.checked_sub(network) {
                let ms = delta.as_secs_f64() * 1000.0;
                self.cadence.age_max_ms = self.cadence.age_max_ms.max(ms);
                s.client_pipeline.record(ms);
            }
        } else {
            self.cadence.repeats += 1;
        }
        s.render.record(render_ms);
        s.gpu_submit.record(gpu_submit_ms);
        if [render_ms, gpu_submit_ms]
            .iter()
            .any(|v| v.is_finite() && *v >= 0.0)
        {
            s.present_cost = Some(PresentCost {
                render_p95_ms: s.render.p95,
                gpu_submit_p95_ms: s.gpu_submit.p95,
            });
        }
        if let Some(ms) = self.cadence.draws.record(&mut self.previous_draw, now) {
            if ms > 0.0 && ms < 250.0 {
                smooth(&mut s.present_interval_ms, ms, 0.2);
            }
        }
    }
}
