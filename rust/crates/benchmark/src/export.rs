//! Wire formats from BenchmarkExport.cpp. Keep the 92-column CSV stable:
//! JSON includes six additional queue, pipeline and bitrate distributions.
use crate::{Distribution, Summary};
use chrono::{DateTime, SecondsFormat, Utc};
use std::{fmt::Write, time::SystemTime};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub bitrate_kbps: i32,
    pub decoder_threads: i32,
    pub codec: String,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 60,
            bitrate_kbps: 15000,
            decoder_threads: 2,
            codec: "HEVC".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OperationMode {
    #[default]
    Unknown,
    Handheld,
    Docked,
}

impl OperationMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Handheld => "handheld",
            Self::Docked => "docked",
        }
    }
}

/// Read-only snapshot supplied by platform code. Zero Hz means unavailable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeMetadata {
    pub platform: String,
    pub operation_mode: OperationMode,
    pub battery_percent: Option<u8>,
    pub battery_charging_enabled: Option<bool>,
    /// Live display state. The existing export retains the charging policy field.
    pub battery_power: crate::BatteryPower,
    pub cpu_clock_hz: u32,
    pub gpu_clock_hz: u32,
    pub memory_clock_hz: u32,
    pub wifi: Option<crate::WifiSignal>,
}

impl Default for RuntimeMetadata {
    fn default() -> Self {
        Self {
            platform: "non-switch".into(),
            operation_mode: OperationMode::Unknown,
            battery_percent: None,
            battery_charging_enabled: None,
            battery_power: crate::BatteryPower::Unknown,
            cpu_clock_hz: 0,
            gpu_clock_hz: 0,
            memory_clock_hz: 0,
            wifi: None,
        }
    }
}

impl RuntimeMetadata {
    pub fn switch(mode: OperationMode) -> Self {
        Self {
            platform: "Nintendo Switch".into(),
            operation_mode: mode,
            ..Self::default()
        }
    }

    pub fn clock_label(hz: u32) -> String {
        if hz == 0 {
            "-".into()
        } else {
            format!("{:.0} MHz", hz as f64 / 1e6)
        }
    }
}

/// Construct once per export so that both files share a clock and metadata.
#[derive(Clone, Debug)]
pub struct Report {
    pub decoded_video: Option<crate::DecodedVideo>,
    pub profile: Profile,
    pub runtime: RuntimeMetadata,
    pub summary: Summary,
    pub captured_at: SystemTime,
    pub host: String,
    pub app: String,
}

impl Report {
    pub fn new(profile: Profile, runtime: RuntimeMetadata, summary: Summary) -> Self {
        Self {
            decoded_video: None,
            profile,
            runtime,
            summary,
            captured_at: SystemTime::now(),
            host: String::new(),
            app: String::new(),
        }
    }

    pub fn timestamp(&self) -> String {
        DateTime::<Utc>::from(self.captured_at).to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

/// A short UTC label for a file named after its epoch second.
pub fn utc_time(seconds: u64) -> String {
    let at = i64::try_from(seconds)
        .ok()
        .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0));
    at.filter(|at| at.timestamp() < 253_402_300_800)
        .map_or_else(
            || "Unknown date".into(),
            |at| {
                let text = at.to_rfc3339_opts(SecondsFormat::Secs, true);
                format!("{} UTC", text[..19].replace('T', " "))
            },
        )
}

fn json_string(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\x00'..='\x1f' => write!(out, "\\u{:04x}", c as u32).unwrap(),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn csv_string(value: &str) -> String {
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn number(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.4}")
    } else {
        "null".into()
    }
}

const CSV_DISTRIBUTIONS: usize = 10;
const FIELDS: [&str; 6] = ["mean", "median", "p95", "p99", "min", "max"];

fn distributions(s: &Summary) -> [(&'static str, Distribution); 16] {
    [
        ("host_fps", s.host_fps),
        ("received_fps", s.received_fps),
        ("decoded_fps", s.decoded_fps),
        ("rendered_fps", s.rendered_fps),
        ("receive_ms", s.receive_ms),
        ("decode_ms", s.decode_ms),
        ("decoder_delay_ms", s.decoder_delay_ms),
        ("render_ms", s.render_ms),
        ("gpu_render_ms", s.gpu_render_ms),
        ("client_processing_ms", s.client_processing_ms),
        ("queue_depth", s.queue_depth),
        ("queue_jitter_ms", s.queue_jitter_ms),
        ("queue_wait_ms", s.queue_wait_ms),
        ("client_pipeline_ms", s.client_pipeline_ms),
        ("present_interval_ms", s.present_interval_ms),
        ("actual_video_mbps", s.actual_video_mbps),
    ]
}

fn values(d: Distribution) -> [f64; 6] {
    [d.mean, d.median, d.p95, d.p99, d.min, d.max]
}

pub fn csv_header() -> String {
    let mut out = concat!(
        "width,height,fps,bitrate_kbps,decoder_threads,codec,duration_seconds,",
        "rendered_fps_mean,rendered_fps_p99,network_drop_percent,receive_ms_p99,",
        "decode_ms_p99,client_processing_ms_p99,stability_score,platform,",
        "operation_mode,battery_percent,battery_charging_enabled,cpu_clock_hz,",
        "gpu_clock_hz,memory_clock_hz,captured_at,host,app,sample_count,",
        "received_frames,network_dropped_frames,queue_underflows,queue_skipped_frames,",
        "queue_overflow_drops,queue_pacing_skips,queue_resyncs"
    )
    .to_owned();
    for (name, _) in distributions(&Summary::default())
        .into_iter()
        .take(CSV_DISTRIBUTIONS)
    {
        for field in FIELDS {
            write!(out, ",stats_{name}_{field}").unwrap();
        }
    }
    out.push('\n');
    out
}

impl Report {
    /// Preserve the legacy column positions and the original C++ row API.
    pub fn to_csv(&self) -> String {
        let mut header = csv_header();
        let mut row = self.to_csv_row();
        if let Some(wifi) = self.runtime.wifi {
            header.pop();
            row.pop();
            header.push_str(",wifi_signal_bars,wifi_rssi_dbm\n");
            let dbm = wifi.rssi_dbm.map(|v| v.to_string()).unwrap_or_default();
            writeln!(row, ",{},{dbm}", wifi.bars).unwrap();
        }
        header + &row
    }

    pub fn to_csv_row(&self) -> String {
        let p = &self.profile;
        let r = &self.runtime;
        let s = &self.summary;
        let c = s.counters;
        let mut out = format!(
            "{},{},{},{},{},{}",
            p.width,
            p.height,
            p.fps,
            p.bitrate_kbps,
            p.decoder_threads,
            csv_string(&p.codec)
        );
        for value in [
            s.duration_seconds,
            s.rendered_fps.mean,
            s.rendered_fps.p99,
            s.network_drop_percent,
            s.receive_ms.p99,
            s.decode_ms.p99,
            s.client_processing_ms.p99,
            s.stability_score,
        ] {
            write!(out, ",{}", number(value)).unwrap();
        }
        write!(
            out,
            ",{},{},{},{},{},{},{},{},{},{},{}",
            csv_string(&r.platform),
            r.operation_mode.label(),
            r.battery_percent.map(i32::from).unwrap_or(-1),
            r.battery_charging_enabled
                .map(|b| b.to_string())
                .unwrap_or_default(),
            r.cpu_clock_hz,
            r.gpu_clock_hz,
            r.memory_clock_hz,
            self.timestamp(),
            csv_string(&self.host),
            csv_string(&self.app),
            s.sample_count
        )
        .unwrap();
        write!(
            out,
            ",{},{},{},{},{},{},{}",
            c.received_frames,
            c.network_dropped_frames,
            c.queue_underflows,
            c.queue_skipped_frames,
            c.queue_overflow_drops,
            c.queue_pacing_skips,
            c.queue_resyncs
        )
        .unwrap();
        for (_, d) in distributions(s).into_iter().take(CSV_DISTRIBUTIONS) {
            for value in values(d) {
                write!(out, ",{}", number(value)).unwrap();
            }
        }
        out.push('\n');
        out
    }

    pub fn to_json(&self) -> String {
        let p = &self.profile;
        let r = &self.runtime;
        let wifi = r.wifi.map_or_else(String::new, |signal| {
            let dbm = signal
                .rssi_dbm
                .map_or_else(|| "null".into(), |v| v.to_string());
            format!(
                ", \"wifi_signal_bars\": {}, \"wifi_rssi_dbm\": {dbm}",
                signal.bars
            )
        });
        let s = &self.summary;
        let c = s.counters;
        let decoded = self.decoded_video.map_or_else(String::new, |v| {
            format!(
                "  \"decoded_video\": {{\"width\": {}, \"height\": {}, \"codec\": {}}},\n",
                v.width,
                v.height,
                json_string(v.codec)
            )
        });
        let mut out = format!(concat!(
            "{{\n{}",
            "  \"profile\": {{\"width\": {}, \"height\": {}, \"fps\": {}, \"bitrate_kbps\": {}, \"decoder_threads\": {}, \"codec\": {}}},\n",
            "  \"runtime\": {{\"platform\": {}, \"operation_mode\": \"{}\", \"battery_percent\": {}, \"battery_charging_enabled\": {}, ",
            "\"cpu_clock_hz\": {}, \"gpu_clock_hz\": {}, \"memory_clock_hz\": {}{}}},\n",
            "  \"summary\": {{\"duration_seconds\": {}, \"rendered_fps_mean\": {}, \"rendered_fps_p99\": {}, \"network_drop_percent\": {}, ",
            "\"receive_ms_p99\": {}, \"decode_ms_p99\": {}, \"client_processing_ms_p99\": {}, \"stability_score\": {}}},\n",
            "  \"stats\": {{\n",
            "    \"captured_at\": \"{}\",\n    \"host\": {},\n    \"app\": {},\n",
            "    \"sample_count\": {},\n    \"duration_seconds\": {},\n"
        ),
            decoded, p.width, p.height, p.fps, p.bitrate_kbps, p.decoder_threads, json_string(&p.codec),
            json_string(&r.platform), r.operation_mode.label(),
            r.battery_percent.map(i32::from).unwrap_or(-1),
            r.battery_charging_enabled.map(|v| v.to_string()).unwrap_or_else(|| "null".into()),
            r.cpu_clock_hz, r.gpu_clock_hz, r.memory_clock_hz, wifi,
            number(s.duration_seconds), number(s.rendered_fps.mean), number(s.rendered_fps.p99),
            number(s.network_drop_percent), number(s.receive_ms.p99), number(s.decode_ms.p99),
            number(s.client_processing_ms.p99), number(s.stability_score),
            self.timestamp(), json_string(&self.host), json_string(&self.app),
            s.sample_count, number(s.duration_seconds),
        );
        for (name, d) in distributions(s) {
            write!(out, "    \"{name}\": {{").unwrap();
            for (i, (key, v)) in FIELDS.into_iter().zip(values(d)).enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write!(out, "\"{key}\": {}", number(v)).unwrap();
            }
            out.push_str("},\n");
        }
        if let Some(t) = s.cadence {
            let rate = t.rtp_fps().map_or_else(|| "null".to_owned(), number);
            writeln!(out, "    \"cadence\": {{").unwrap();
            writeln!(out, "      \"rtp_fps\": {rate},").unwrap();
            writeln!(out, "      \"pacing\": \"{}\",", t.mode_label()).unwrap();
            for (key, value) in [
                ("final_queue_target", t.queue_target as u64),
                ("decoder_handoff_skips", t.handoff_skips),
                ("skips_first_packet_gap_over_5ms", t.skip_timing.first),
                ("skips_assembly_gap_only_over_5ms", t.skip_timing.assembly),
                ("skips_no_assembly_delay_over_5ms", t.skip_timing.on_time),
                ("skips_unknown_arrival", t.skip_timing.unknown),
                (
                    "scheduler_skips",
                    c.queue_pacing_skips.saturating_sub(t.handoff_skips),
                ),
                ("empty_runs_unknown_arrival", t.unknown_arrival),
                ("rtp_intervals", t.rtp_intervals),
                ("assembly_intervals", t.assembly_intervals),
                ("assembly_delays_over_5ms", t.assembly_delays),
                ("scheduled_holds", t.scheduled_holds),
                ("empty_runs_recovered", t.recovered_runs),
                ("empty_runs_recovered_within_5ms", t.quick_runs),
                ("received_by_first_empty", t.received_by_first),
            ] {
                writeln!(out, "      \"{key}\": {value},").unwrap();
            }
            writeln!(
                out,
                "      \"decoded_by_first_empty\": {}",
                t.decoded_by_first
            )
            .unwrap();
            writeln!(out, "    }},").unwrap();
        }
        let startup = |v: Option<f32>| number(v.unwrap_or(-1.0) as f64);
        write!(out, concat!(
            "    \"received_frames\": {},\n    \"network_dropped_frames\": {},\n    \"network_drop_percent\": {},\n",
            "    \"queue_underflows\": {},\n    \"queue_skipped_frames\": {},\n    \"queue_overflow_drops\": {},\n",
            "    \"queue_pacing_skips\": {},\n    \"queue_resyncs\": {},\n",
            "    \"time_to_first_packet_ms\": {},\n    \"time_to_first_decode_ms\": {},\n    \"time_to_first_present_ms\": {},\n",
            "    \"stability_score\": {}\n  }}\n}}\n"
        ),
            c.received_frames, c.network_dropped_frames, number(s.network_drop_percent),
            c.queue_underflows, c.queue_skipped_frames, c.queue_overflow_drops,
            c.queue_pacing_skips, c.queue_resyncs,
            startup(s.startup.first_packet_ms), startup(s.startup.first_decode_ms),
            startup(s.startup.first_present_ms), number(s.stability_score),
        ).unwrap();
        out
    }
}
