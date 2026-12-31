//! Connection test policy adapted 2026-12-29 from [RamazanKara's Rubylight and Nightjar](https://github.com/RamazanKara/Rubylight/tree/09df3ada24c59e27f9145ff9bde4abdbea6f6c7d)
//! (GPL-3.0-only). Nightjar sources are `client/protocol/policy/src/connection_test.rs`,
//! `client/protocol/policy/src/http/remote_check_types.rs` and `client/protocol/policy/src/bitrate.rs`.
//! Rubylight defines the download limits in `rust/core/media-policy/src/bandwidth_probe.rs`.

use alloc::{format, string::String};

pub const LATENCY_PROBES: u32 = 10;
pub const PROBE_INTERVAL_MS: u64 = 100;
pub const PROBE_TIMEOUT_MS: u32 = 2_000;
pub const DEFAULT_BANDWIDTH_BYTES: u32 = crate::BANDWIDTH_PROBE_MAX_BYTES;
pub const PROBE_START_SHARE: f64 = 0.8;
pub const PROBE_FLOOR_KBPS: u32 = 2_000;
pub const MIN_MEASURED_BYTES: usize = 64 * 1024;
pub const MIN_MEASURED_DURATION_MS: u64 = 10;
pub const UNAVAILABLE: &str = "–";

#[derive(Default, Debug, Clone)]
pub struct LatencyAccumulator {
    succeeded: u32,
    failed: u32,
    sum_ms: f64,
    previous_us: Option<u64>,
    jitter_sum_ms: f64,
    pairs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatencySummary {
    pub sent: u32,
    pub succeeded: u32,
    pub failed: u32,
    pub avg_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub loss_percent: Option<f64>,
}

impl LatencyAccumulator {
    pub fn record_success(&mut self, duration_us: u64) {
        self.succeeded += 1;
        self.sum_ms += duration_us as f64 / 1_000.0;
        if let Some(previous) = self.previous_us.replace(duration_us) {
            self.jitter_sum_ms += duration_us.abs_diff(previous) as f64 / 1_000.0;
            self.pairs += 1;
        }
    }

    /// A loss breaks the sequence of adjacent round trips used for jitter.
    pub fn record_failure(&mut self) {
        self.failed += 1;
        self.previous_us = None;
    }

    pub fn finish(self) -> LatencySummary {
        fn average(total: f64, count: u32) -> Option<f64> {
            if count == 0 {
                return None;
            }
            Some(total / count as f64)
        }

        let sent = self.succeeded + self.failed;
        LatencySummary {
            sent,
            succeeded: self.succeeded,
            failed: self.failed,
            avg_ms: average(self.sum_ms, self.succeeded),
            jitter_ms: average(self.jitter_sum_ms, self.pairs),
            loss_percent: average(self.failed as f64 * 100.0, sent),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedStep {
    Skip,
    NeedsPairing,
    NoAnswer,
    Measure,
}

pub fn speed_step(measures_speed: bool, paired: bool, avg_latency_ms: Option<f64>) -> SpeedStep {
    if !measures_speed {
        SpeedStep::Skip
    } else if !paired {
        SpeedStep::NeedsPairing
    } else if avg_latency_ms.is_none() {
        SpeedStep::NoAnswer
    } else {
        SpeedStep::Measure
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BandwidthOutcome {
    Measured {
        mbps: f64,
        bytes: usize,
        elapsed_ms: u64,
        short_sample: bool,
    },
    Unsupported,
    NeedsPairing,
    NoAnswer,
    StreamActive,
    RateLimited,
    Unauthorized,
    TlsUnavailable,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BitrateRecommendation {
    pub configured_kbps: u32,
    pub suggested_kbps: u32,
    pub below_floor: bool,
}

impl BitrateRecommendation {
    pub fn is_lower(self) -> bool {
        self.suggested_kbps < self.configured_kbps
    }
}

pub fn compute_mbps(bytes: usize, elapsed_us: u64) -> Option<f64> {
    if bytes == 0 || elapsed_us == 0 {
        return None;
    }
    Some(bytes as f64 * 8.0 / elapsed_us as f64)
}

pub fn is_short_sample(bytes: usize, elapsed_us: u64) -> bool {
    bytes < MIN_MEASURED_BYTES || elapsed_us < MIN_MEASURED_DURATION_MS * 1_000
}

pub fn recommend_bitrate(
    configured_kbps: u32,
    measured_mbps: f64,
) -> Option<BitrateRecommendation> {
    if !measured_mbps.is_finite() || measured_mbps <= 0.0 || configured_kbps == 0 {
        return None;
    }
    let measured_kbps = measured_mbps * 1000.0;
    let below_floor = measured_kbps < PROBE_FLOOR_KBPS as f64;
    let raw_share = measured_kbps * PROBE_START_SHARE;
    let share = (raw_share.min(u32::MAX as f64)) as u32;
    let suggested_kbps = configured_kbps.min(share.max(PROBE_FLOOR_KBPS));
    Some(BitrateRecommendation {
        configured_kbps,
        suggested_kbps,
        below_floor,
    })
}

// The caller supplies localized units. Round nonnegative samples half up.
fn tenths(value: f64) -> String {
    let scaled = (value * 10.0 + 0.5) as u64;
    format!("{}.{}", scaled / 10, scaled % 10)
}

pub fn format_ms(value: Option<f64>) -> Option<String> {
    let value = value.filter(|v| v.is_finite() && *v >= 0.0)?;
    Some(if value < 10.0 {
        tenths(value)
    } else {
        format!("{}", (value + 0.5) as u64)
    })
}

pub fn format_percent(value: Option<f64>) -> Option<String> {
    value.filter(|v| v.is_finite() && *v >= 0.0).map(tenths)
}

pub fn format_mbps(value: f64) -> String {
    if value.is_finite() && value >= 0.0 {
        tenths(value)
    } else {
        UNAVAILABLE.into()
    }
}

pub fn format_kbps_as_mbps(kbps: u32) -> String {
    tenths(kbps as f64 / 1_000.0)
}
