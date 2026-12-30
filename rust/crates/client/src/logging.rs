//! Keep one instance beside Console. Refresh from the saved Library on
//! Outcome::Saved, even when the menu produced no platform effects.
//! Route UploadLogs and ClearLogs to action() with logical button presses.
//! The media loop can borrow this instance for the lifetime of play().

use crate::hosts::Library;
use artemis_diagnostics::Diagnostics;
pub use artemis_diagnostics::{Provider, Severity};
use std::{
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
pub(crate) mod heartbeat;
mod review;
pub use review::{LogFile, Review};
#[cfg(test)]
mod tests;

/// SD card writes can disturb a stream on Switch. Write routine records in
/// batches. A crash can lose up to this much of the log.
const BATCH: Duration = Duration::from_secs(10);

enum Job {
    /// Records are waiting. Write them within BATCH.
    Drain,
    /// Write everything now.
    Flush,
    Review(String, Sender<io::Result<Review>>),
    Clear(Sender<io::Result<()>>),
    #[cfg(all(feature = "switch-tls", any(test, target_os = "horizon")))]
    Publish(Review, Sender<io::Result<artemis_diagnostics::Issue>>),
    Stop,
}

/// Keep aggregate timings only. Never retain controller values or input events.
#[cfg(feature = "switch-media")]
#[derive(Default)]
pub(crate) struct StreamWaits {
    #[cfg(any(test, target_os = "horizon"))]
    previous_hid: Option<std::time::Duration>,
    window_start: std::time::Duration,
    polls: u64,
    network_us: Option<u64>,
    direct: u64,
    fallback: u64,
    conversion_us: Option<u64>,
    draw_us: Option<u64>,
    pub(crate) hid_gap_us: Option<u64>,
    display_us: Option<[u64; 3]>,
}

#[cfg(all(feature = "switch-media", any(test, target_os = "horizon")))]
impl StreamWaits {
    /// Only actual, consecutive gameplay reads count. A menu or applet breaks
    /// continuity; a skipped poll or the log interval boundary does not.
    pub(crate) fn hid(&mut self, sample: Option<std::time::Duration>) {
        if let (Some(previous), Some(now)) = (self.previous_hid, sample) {
            let gap = now.saturating_sub(previous).as_micros() as u64;
            self.hid_gap_us = Some(self.hid_gap_us.unwrap_or(0).max(gap));
        }
        self.polls += u64::from(sample.is_some());
        self.previous_hid = sample;
    }

    pub(crate) fn gameplay(&mut self, report: &crate::lifecycle::gameplay::Report) {
        if report.count > 0 {
            self.hid(Some(report.first));
            self.polls += report.count - 1;
            self.previous_hid = Some(report.last);
            if report.count > 1 {
                self.hid_gap_us = Some(
                    self.hid_gap_us
                        .unwrap_or(0)
                        .max(report.max_gap.as_micros() as u64),
                );
            }
        }
    }

    pub(crate) fn conversion(&mut self, duration: std::time::Duration) {
        let us = duration.as_micros() as u64;
        self.conversion_us = Some(self.conversion_us.unwrap_or(0).max(us));
    }

    pub(crate) fn draw(&mut self, direct: bool, duration: std::time::Duration) {
        self.direct += u64::from(direct);
        self.fallback += u64::from(!direct);
        let us = duration.as_micros() as u64;
        self.draw_us = Some(self.draw_us.unwrap_or(0).max(us));
    }

    pub(crate) fn network(&mut self, duration: std::time::Duration) {
        let us = duration.as_micros() as u64;
        self.network_us = Some(self.network_us.unwrap_or(0).max(us));
    }

    pub(crate) fn take(&mut self, elapsed: std::time::Duration) -> Self {
        let next = Self {
            window_start: elapsed,
            previous_hid: self.previous_hid,
            ..Self::default()
        };
        std::mem::replace(self, next)
    }

    pub(crate) fn observe(&mut self, fence_us: u64, acquire_us: u64, present_us: u64) {
        let peaks = self.display_us.get_or_insert([0; 3]);
        for (peak, wait) in peaks.iter_mut().zip([fence_us, acquire_us, present_us]) {
            *peak = (*peak).max(wait);
        }
    }
}

// Frame number and client-monotonic time. An unmatched decode can
// still be timed even when the host frame number is unavailable.
#[cfg(feature = "switch-media")]
struct FrameAt(Option<artemis_playback::telemetry::FrameStamp>);

#[cfg(feature = "switch-media")]
impl std::fmt::Display for FrameAt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Some(stage) = self.0 else {
            return f.write_str("n/a");
        };
        if let Some(number) = stage.number {
            write!(f, "{number}")?;
        } else {
            f.write_str("?")?;
        }
        write!(f, "~{}us", stage.elapsed.as_micros())
    }
}

#[cfg(feature = "switch-media")]
struct Micros(Option<u64>);

#[cfg(feature = "switch-media")]
impl std::fmt::Display for Micros {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(us) => write!(f, "{us}us"),
            None => f.write_str("n/a"),
        }
    }
}

pub struct Logging {
    home: PathBuf,
    logs: Arc<Diagnostics>,
    enabled: bool,
    failed: Arc<AtomicBool>,
    jobs: Sender<Job>,
    worker: Option<JoinHandle<()>>,
}

/// Queue a record without file I/O. Problems are written at once, because the
/// app may not survive them.
fn post(
    logs: &Diagnostics,
    jobs: &Sender<Job>,
    provider: Provider,
    severity: Severity,
    message: &str,
) -> Result<(), mpsc::SendError<Job>> {
    if logs.submit(provider, severity, message) {
        jobs.send(Job::Drain)?;
    }
    if !matches!(severity, Severity::Info) || logs.crowded() {
        jobs.send(Job::Flush)?;
    }
    Ok(())
}

fn worker(logs: Arc<Diagnostics>, jobs: Receiver<Job>, failed: Arc<AtomicBool>) {
    #[cfg(all(feature = "switch-tls", any(test, target_os = "horizon")))]
    let mut publisher = artemis_diagnostics::Publisher::default();
    let mut due: Option<Instant> = None;
    loop {
        let job = match due {
            None => jobs.recv().unwrap_or(Job::Stop),
            Some(at) => match jobs.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => Job::Flush,
                Err(RecvTimeoutError::Disconnected) => Job::Stop,
            },
        };
        if matches!(job, Job::Drain) {
            due.get_or_insert_with(|| Instant::now() + BATCH);
            continue;
        }
        // Reviews, clears and shutdown must observe all preceding records.
        due = None;
        if logs.drain().is_err() {
            failed.store(true, Ordering::Release);
        }
        match job {
            Job::Drain | Job::Flush => {}
            Job::Review(version, reply) => {
                let _ = reply.send(logs.preview(&version).map(Review::new));
            }
            Job::Clear(reply) => {
                let _ = reply.send(logs.clear_confirmed());
            }
            #[cfg(all(feature = "switch-tls", any(test, target_os = "horizon")))]
            Job::Publish(review, reply) => {
                let _ = reply.send(
                    publisher
                        .publish_confirmed(review.0)
                        .map_err(io::Error::other),
                );
            }
            Job::Stop => break,
        }
    }
}

impl Logging {
    /// A worker creation failure should disable diagnostics only.
    pub fn open(library: &Library) -> io::Result<Self> {
        let logs = Arc::new(Diagnostics::new(library.home())?);
        let g = &library.settings.global;
        let enabled = g.show_developer_options && g.record_diag_logs;
        logs.set_recording(enabled);
        let failed = Arc::new(AtomicBool::new(false));
        // A burst can enqueue just one Drain. UI actions share its FIFO so
        // previews and clears observe all preceding records.
        let (jobs, rx) = mpsc::channel();
        let sink = Arc::clone(&logs);
        let error = Arc::clone(&failed);
        let worker = thread::Builder::new()
            .name("diagnostics".into())
            .spawn(move || worker(sink, rx, error))?;
        Ok(Self {
            home: library.home().to_owned(),
            logs,
            enabled,
            failed,
            jobs,
            worker: Some(worker),
        })
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Apply only committed preferences. Never log into a different library.
    pub fn sync(&mut self, library: &Library) {
        let g = &library.settings.global;
        self.enabled =
            self.home == library.home() && g.show_developer_options && g.record_diag_logs;
        self.logs.set_recording(self.enabled);
    }

    /// Direct toggle for front ends without the preferences draft/save flow.
    pub fn set_recording(&mut self, library: &mut Library, enabled: bool) -> io::Result<()> {
        if self.home != library.home() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut next = library.settings.clone();
        next.global.record_diag_logs = enabled;
        next.save(library.home())?;
        library.settings = next;
        self.sync(library);
        Ok(())
    }

    /// Use fixed messages or counters, never user input, raw errors or URLs.
    pub fn record(&self, provider: Provider, severity: Severity, message: &str) {
        if self.enabled && post(&self.logs, &self.jobs, provider, severity, message).is_err() {
            self.failed.store(true, Ordering::Release);
        }
    }

    /// Write pending records on the worker. Call when a stream ends.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn flush(&self) {
        if self.jobs.send(Job::Flush).is_err() {
            self.failed.store(true, Ordering::Release);
        }
    }

    pub fn stream(&self, severity: Severity, message: &str) {
        self.record(Provider::Stream, severity, message);
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-remote")))]
    pub(crate) fn netbird_pump(&self, library: &Library) {
        // Also drain while disabled so old reports don't accumulate for a
        // later recording. Ignore selections in progress and stale routes.
        if let Ok(manager) = library.mesh.routes().manager() {
            if let Some(report) = manager.take_netbird_pump_report() {
                self.netbird_report(report);
            }
        }
    }

    #[cfg(any(test, all(target_os = "horizon", feature = "switch-remote")))]
    fn netbird_report(&self, report: artemis_remote::adapters::NetBirdPumpReport) {
        if self.enabled {
            let severity = if report.warning() {
                Severity::Warning
            } else {
                Severity::Info
            };
            self.record(Provider::NetBird, severity, &report.to_string());
        }
    }

    /// Poll outside the stream loop. Do not feed write failures into the logger.
    pub fn take_write_error(&self) -> bool {
        self.failed.swap(false, Ordering::AcqRel)
    }

    /// Pass Player::take_log(Duration::from_secs(1)) samples. Separate FPS
    /// values and label host latency explicitly so address redaction does not
    /// mistake a numeric measurement for identifying network information.
    #[cfg(feature = "switch-media")]
    pub fn telemetry(&self, sample: &artemis_playback::telemetry::Log) {
        self.telemetry_with_waits(sample, None, StreamWaits::default());
    }

    #[cfg(feature = "switch-media")]
    pub(crate) fn telemetry_with_waits(
        &self,
        sample: &artemis_playback::telemetry::Log,
        input_us: Option<u64>,
        waits: StreamWaits,
    ) {
        if !self.enabled {
            return;
        }
        let m = &sample.metrics;
        let s = &m.snapshot;
        let c = &sample.cadence;
        let received = m
            .last_received
            .map(|unit| artemis_playback::telemetry::FrameStamp {
                number: Some(unit.number),
                elapsed: unit.submitted,
            });
        let age = m
            .last_presented
            .map(|p| sample.elapsed.saturating_sub(p.elapsed).as_micros() as u64);
        let gap = (!m.max_present_gap.is_zero()).then_some(m.max_present_gap.as_micros() as u64);
        // Use the full monotonic reporting window. Stalls lengthen the
        // denominator even if the main thread couldn't run the logger.
        let window = sample.elapsed.saturating_sub(waits.window_start);
        let hz = if window.is_zero() {
            0.0
        } else {
            waits.polls as f64 / window.as_secs_f64()
        };
        let latency = m
            .host_latency_ms
            .map_or_else(|| "n/a".to_owned(), |ms| format!("{ms:.2}ms"));
        self.stream(Severity::Info, &format!(
            "tick t={:.3}s rx={:.1} dfps={:.1} ren={:.1} mbps={:.2} bytes={} lost={} rejected={} discarded={} errors={} q={}/{} skip={} ovf={} empty={} hold={} wait={:.2}ms pipeline={:.2}ms hostLatency={} logSkipped={} cadence in={} decoded={} shown={} fresh={} maxGap={:.2}ms maxAge={:.2}ms hidGapMax={} inputQueueMax={} fenceMax={} acquireMax={} presentMax={} window={}us polls={} hidHz={:.1} networkMax={} freshGapMax={} freshAge={} rxFrame={} decFrame={} selFrame={} shownFrame={} gen={} needIDR={} direct={} fallback={} convertMax={} drawMax={}",
            sample.elapsed.as_secs_f64(), s.decode.received_fps, s.decode.decoded_fps,
            s.render.rendered_fps, s.pipeline.video_mbps, m.bytes, s.decode.network_dropped_frames,
            m.received.saturating_sub(m.accepted), m.discarded_packets, m.decode_errors,
            s.queue.depth, s.queue_target, s.queue.skipped, s.queue.overflow, s.queue.empty,
            s.queue.scheduled_holds, s.pipeline.queue_wait.mean, s.pipeline.client_pipeline.mean,
            latency, self.logs.take_skipped(), m.received, m.decoded, m.presented, c.fresh,
            c.draws.max_ms, c.age_max_ms, Micros(waits.hid_gap_us), Micros(input_us),
            Micros(waits.display_us.map(|v| v[0])), Micros(waits.display_us.map(|v| v[1])),
            Micros(waits.display_us.map(|v| v[2])), window.as_micros(), waits.polls, hz, Micros(waits.network_us),
            Micros(gap), Micros(age), FrameAt(received), FrameAt(m.last_decoded), FrameAt(m.last_selected), FrameAt(m.last_presented),
            m.generation, m.need_idr, waits.direct, waits.fallback, Micros(waits.conversion_us), Micros(waits.draw_us)
        ));
    }

    /// Start a local review. Poll the receiver once per frame while the
    /// settings screen is open. Dropping it never authorizes an upload.
    pub(crate) fn review_job(&self, version: &str) -> io::Result<Receiver<io::Result<Review>>> {
        let (tx, rx) = mpsc::channel();
        self.jobs
            .send(Job::Review(version.to_owned(), tx))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(rx)
    }

    /// Queue only after explicit confirmation. Closing the dialog or dropping
    /// the receiver does not cancel deletion once it has been requested.
    pub(crate) fn clear_confirmed_job(&self) -> io::Result<Receiver<io::Result<()>>> {
        let (tx, rx) = mpsc::channel();
        self.jobs
            .send(Job::Clear(tx))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(rx)
    }

    /// Requires the completed two-step public issue prompt for this snapshot.
    /// Once queued, leaving the app cannot reliably retract a public issue.
    #[cfg(all(feature = "switch-tls", any(test, target_os = "horizon")))]
    pub(crate) fn publish_confirmed_job(
        &self,
        review: Review,
    ) -> io::Result<Receiver<io::Result<artemis_diagnostics::Issue>>> {
        let (tx, rx) = mpsc::channel();
        self.jobs
            .send(Job::Publish(review, tx))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(rx)
    }

    /// Blocking local snapshot for non-interactive front ends. No upload.
    pub fn review(&mut self, version: &str) -> io::Result<Review> {
        self.review_job(version)?
            .recv()
            .map_err(|_| io::ErrorKind::BrokenPipe)?
    }

    /// Finish all accepted records and UI jobs before platform services go
    /// away. Retain the handle for Drop to join even if the applet pump exits
    /// by unwinding. Replies never wait for a screen to consume them.
    pub fn shutdown(mut self, mut pump: impl FnMut()) {
        let _ = self.jobs.send(Job::Stop);
        if let Some(worker) = &self.worker {
            while !worker.is_finished() {
                pump();
                thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Logging {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = self.jobs.send(Job::Stop);
            let _ = worker.join();
        }
    }
}
