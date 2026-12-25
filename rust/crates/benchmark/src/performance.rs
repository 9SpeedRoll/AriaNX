use crate::StreamSnapshot;
use artemis_video::{presentation::ScaleMode, stats::FrameCounters};

pub fn normalize_wifi_signal(level: i32) -> f32 {
    level.clamp(0, 3) as f32 / 3.0
}

pub fn normalize_fps(fps: f32, target: i32) -> f32 {
    (fps / target.max(1) as f32).clamp(0.0, 1.25) / 1.25
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiteStatus {
    pub network: String,
    pub receive: String,
    pub decode: String,
    pub render: String,
    pub gpu: String,
    pub packet_loss: String,
    pub host_fps: String,
    pub rtp_fps: Option<String>,
    pub received_fps: String,
    pub decoded_fps: String,
    pub fps: String,
    pub post_process: String,
    pub frame_queue: String,
    pub presentation: String,
    pub healthy: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DisplaySettings {
    pub bitrate_kbps: i32,
    pub scale: ScaleMode,
    pub full_range: bool,
}

impl StreamSnapshot {
    pub fn lite_status(&self, settings: DisplaySettings, loss_percent: f64) -> LiteStatus {
        let d = self.decode;
        let r = self.render;
        let configured = (settings.bitrate_kbps as f64 / 1000.0).max(0.0);
        let measured = if d.video_mbps > 0.0 {
            d.video_mbps
        } else {
            configured
        };
        let time = |v: f64| format!("{:.2} ms", v.max(0.0));
        let fps = |v: f64| format!("{:.2} FPS", v.max(0.0));
        let mut frame_queue = format!("{} / {}", self.queue.depth, self.queue_target);
        if self.queue.jitter_ms > 0.0 {
            frame_queue.push_str(&format!(" · jitter {:.1} ms", self.queue.jitter_ms));
        }
        let range = if settings.full_range {
            "Full"
        } else {
            "Limited"
        };
        let mode = match settings.scale {
            ScaleMode::Fit => "Fit",
            ScaleMode::Fill => "Fill",
            ScaleMode::Stretch => "Stretch",
        };
        LiteStatus {
            network: format!("{measured:.1} / {configured:.1} Mbps"),
            receive: time(d.current.receive_ms),
            decode: time(d.current.decoding_ms),
            render: time(r.render.mean_ms),
            gpu: time(r.gpu.mean_ms),
            packet_loss: format!("{:.2}%", loss_percent.clamp(0.0, 100.0)),
            host_fps: if self.delivery.is_some() {
                format!("~{}", fps(d.host_fps))
            } else {
                fps(d.host_fps)
            },
            rtp_fps: self
                .delivery
                .map(|d| d.steady_fps.map_or_else(|| "—".into(), fps)),
            received_fps: fps(d.received_fps),
            decoded_fps: fps(d.decoded_fps),
            fps: fps(r.rendered_fps),
            post_process: format!(
                "{:.2} ms (FSR {:.2} / RCAS {:.2} / D {:.2})",
                r.post_process.mean_ms.max(0.0),
                r.upscale.mean_ms.max(0.0),
                r.sharpen.mean_ms.max(0.0),
                r.dither.mean_ms.max(0.0)
            ),
            frame_queue,
            presentation: format!("{mode} · {range}"),
            healthy: d.lite_healthy(loss_percent, r.rendered_fps),
        }
    }
}

/// One instance per session. Compute loss since the previous UI refresh.
#[derive(Default)]
pub struct PerformanceLite {
    previous: FrameCounters,
}

impl PerformanceLite {
    pub fn refresh(&mut self, snapshot: &StreamSnapshot, settings: DisplaySettings) -> LiteStatus {
        let counters = snapshot.decode.performance_counters();
        let loss = counters.loss_percent_since(self.previous);
        self.previous = counters;
        snapshot.lite_status(settings, loss)
    }
}
