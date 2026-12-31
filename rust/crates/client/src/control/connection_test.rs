//! Optional pre-stream connection test orchestration over an active paired route.
//! Measurement methodology and bitrate guidance adapted 2026-12-29 from
//! [RamazanKara's Nightjar and Rubylight](https://github.com/RamazanKara/Rubylight/tree/09df3ada24c59e27f9145ff9bde4abdbea6f6c7d)
//! (GPL-3.0-only).
use super::{Connected, Interruptible, Result, Transport};
use crate::pair::Cancellation;
use artemis_host::{
    self as host,
    connection_test::{
        compute_mbps, is_short_sample, recommend_bitrate, speed_step, BandwidthOutcome,
        BitrateRecommendation, LatencyAccumulator, LatencySummary, SpeedStep,
        DEFAULT_BANDWIDTH_BYTES, LATENCY_PROBES, PROBE_INTERVAL_MS,
    },
    Request,
};
use std::sync::{
    atomic::{AtomicU8, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const OCTET_STREAM: &str = "application/octet-stream";
const SLEEP_SLICE: Duration = Duration::from_millis(20);
const PHASE_DOWNLOAD: u8 = (LATENCY_PROBES as u8) + 1;

/// Live progress reported by the background connection test worker.
#[derive(Default, Debug)]
pub struct ConnectionTestProgress(AtomicU8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionTestStage {
    Starting,
    Latency { current: u32, total: u32 },
    Download,
}

impl ConnectionTestProgress {
    pub fn new() -> Self {
        Self(AtomicU8::new(0))
    }

    pub fn stage(&self) -> ConnectionTestStage {
        match self.0.load(Ordering::Relaxed) {
            0 => ConnectionTestStage::Starting,
            n if u32::from(n) <= LATENCY_PROBES => ConnectionTestStage::Latency {
                current: u32::from(n),
                total: LATENCY_PROBES,
            },
            _ => ConnectionTestStage::Download,
        }
    }

    fn set_latency(&self, probe_index: u32) {
        self.0
            .store(probe_index.min(LATENCY_PROBES) as u8, Ordering::Relaxed);
    }

    fn set_download(&self) {
        self.0.store(PHASE_DOWNLOAD, Ordering::Relaxed);
    }
}

/// Completed connection test result for the active host route and profile bitrate.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionTestResult {
    pub latency: LatencySummary,
    pub bandwidth: BandwidthOutcome,
    pub configured_kbps: u32,
    pub recommendation: Option<BitrateRecommendation>,
}

fn sleep_cancellable(duration: Duration, cancel: &Cancellation) -> Result<()> {
    if duration.is_zero() {
        return cancel.check();
    }
    let until = Instant::now() + duration;
    loop {
        cancel.check()?;
        let Some(remaining) = until.checked_duration_since(Instant::now()) else {
            return Ok(());
        };
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(SLEEP_SLICE));
    }
}

fn map_bandwidth_error(err: &(dyn std::error::Error + 'static)) -> Option<BandwidthOutcome> {
    use artemis_transport::Error as TransportError;
    match err.downcast_ref::<TransportError>() {
        Some(TransportError::Cancelled) => None,
        Some(TransportError::Status(404)) => Some(BandwidthOutcome::Unsupported),
        Some(TransportError::Status(409)) => Some(BandwidthOutcome::StreamActive),
        Some(TransportError::Status(429)) => Some(BandwidthOutcome::RateLimited),
        Some(
            TransportError::Status(401 | 403)
            | TransportError::CertificateRejected
            | TransportError::Credentials,
        ) => Some(BandwidthOutcome::Unauthorized),
        Some(TransportError::TlsUnavailable) => Some(BandwidthOutcome::TlsUnavailable),
        _ => Some(BandwidthOutcome::Failed),
    }
}

impl<T: Transport> Connected<T> {
    /// Measure HTTP host response time, jitter, failure rate, and (when the
    /// paired host advertises Rubylight's `/bandwidth-probe`) HTTPS download
    /// throughput over the established route. Never mutates saved settings,
    /// host pairing metadata, or permissions.
    pub fn run_connection_test(
        &self,
        configured_kbps: u32,
        cancel: &Cancellation,
        progress: Option<&Arc<ConnectionTestProgress>>,
    ) -> Result<ConnectionTestResult> {
        self.run_connection_test_with_interval(
            configured_kbps,
            Duration::from_millis(PROBE_INTERVAL_MS),
            cancel,
            progress,
        )
    }

    pub(crate) fn run_connection_test_with_interval(
        &self,
        configured_kbps: u32,
        interval: Duration,
        cancel: &Cancellation,
        progress: Option<&Arc<ConnectionTestProgress>>,
    ) -> Result<ConnectionTestResult> {
        cancel.check()?;
        let backend = Interruptible(&self.transport, cancel);
        let mut acc = LatencyAccumulator::default();
        for probe in 1..=LATENCY_PROBES {
            cancel.check()?;
            if let Some(p) = progress {
                p.set_latency(probe);
            }
            let started = Instant::now();
            let reply = self
                .endpoint
                .text(&backend, None, Request::latency_probe(self.route()))
                .and_then(|xml| {
                    // Validate the response shape without trusting plaintext
                    // pairing, permission, or capability fields.
                    host::parse_server_info(&xml)?;
                    Ok(())
                });
            if cancel.cancelled() {
                return Err("Connection test cancelled".into());
            }
            match reply {
                Ok(()) => {
                    let us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
                    acc.record_success(us);
                }
                Err(_) => acc.record_failure(),
            }
            if probe < LATENCY_PROBES {
                sleep_cancellable(interval, cancel)?;
            }
        }
        cancel.check()?;
        let latency = acc.finish();

        let bandwidth = match speed_step(
            self.info.supports_bandwidth_probe(),
            self.info.paired,
            latency.avg_ms,
        ) {
            SpeedStep::Skip => BandwidthOutcome::Unsupported,
            SpeedStep::NeedsPairing => BandwidthOutcome::NeedsPairing,
            SpeedStep::NoAnswer => BandwidthOutcome::NoAnswer,
            SpeedStep::Measure => {
                if let Some(p) = progress {
                    p.set_download();
                }
                let req =
                    Request::bandwidth_probe(&self.info, DEFAULT_BANDWIDTH_BYTES, self.route())?;
                match self.endpoint.measure_download(
                    &backend,
                    Some(self.info.https_port),
                    req,
                    Some(OCTET_STREAM),
                    cancel,
                ) {
                    Ok(measurement) => {
                        if cancel.cancelled() {
                            return Err("Connection test cancelled".into());
                        }
                        let elapsed_us =
                            measurement.elapsed.as_micros().min(u64::MAX as u128) as u64;
                        match compute_mbps(measurement.bytes, elapsed_us) {
                            Some(mbps) => BandwidthOutcome::Measured {
                                mbps,
                                bytes: measurement.bytes,
                                elapsed_ms: elapsed_us / 1_000,
                                short_sample: is_short_sample(measurement.bytes, elapsed_us),
                            },
                            None => BandwidthOutcome::Failed,
                        }
                    }
                    Err(err) => {
                        if cancel.cancelled() {
                            return Err("Connection test cancelled".into());
                        }
                        match map_bandwidth_error(err.as_ref()) {
                            Some(outcome) => outcome,
                            None => return Err("Connection test cancelled".into()),
                        }
                    }
                }
            }
        };
        cancel.check()?;
        let recommendation = match bandwidth {
            BandwidthOutcome::Measured {
                mbps,
                short_sample: false,
                ..
            } => recommend_bitrate(configured_kbps, mbps),
            _ => None,
        };
        Ok(ConnectionTestResult {
            latency,
            bandwidth,
            configured_kbps,
            recommendation,
        })
    }
}
