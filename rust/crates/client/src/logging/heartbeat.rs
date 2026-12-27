//! Sample independently of UI ticks. Never drain the HUD counters or own a decoder.
use super::*;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Step {
    Input,
    Network,
    Controls,
    Metrics,
    Decode,
    Prepare,
    Overlay,
    Present,
    Wait,
}

impl Step {
    fn label(value: u64) -> &'static str {
        [
            "input", "network", "controls", "metrics", "decode", "prepare", "overlay", "present",
            "wait",
        ][(value & 255) as usize]
    }
}

#[derive(Default)]
pub(crate) struct Heartbeat {
    current: Option<Arc<AtomicU64>>,
    stop: Option<Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl Heartbeat {
    pub fn mark(&self, stage: Step) {
        if let Some(current) = &self.current {
            // Only the presentation owner writes this serial.
            let serial = (current.load(Ordering::Relaxed) & !255).wrapping_add(256);
            current.store(serial | stage as u64, Ordering::Relaxed);
        }
    }

    pub fn start(
        log: &Logging,
        period: Duration,
        mut sample: impl FnMut() -> String + Send + 'static,
    ) -> io::Result<Self> {
        let (stop, rx) = mpsc::channel();
        let current = Arc::new(AtomicU64::new(0));
        let progress = current.clone();
        let logs = log.logs.clone();
        let jobs = log.jobs.clone();
        let failed = log.failed.clone();
        let task = thread::Builder::new()
            .name("stream-watch".into())
            .spawn(move || {
                let epoch = Instant::now();
                let mut previous = 0;
                let mut unchanged = 0;
                while let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(period) {
                    let now = epoch.elapsed().as_millis();
                    let stage = progress.load(Ordering::Relaxed);
                    if stage != previous {
                        previous = stage;
                        unchanged = now;
                    }
                    let line = format!(
                        "Stream watch ms={now} step={} serial={} unchangedMs={} {}",
                        Step::label(stage),
                        stage >> 8,
                        now - unchanged,
                        sample()
                    );
                    // A stuck display loop may end in a crash. Do not hold
                    // its last records in memory.
                    let severity = if now - unchanged >= 1000 {
                        Severity::Warning
                    } else {
                        Severity::Info
                    };
                    if post(&logs, &jobs, Provider::Stream, severity, &line).is_err() {
                        failed.store(true, Ordering::Release);
                        break;
                    }
                }
            })?;
        Ok(Self {
            current: Some(current),
            stop: Some(stop),
            task: Some(task),
        })
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}
