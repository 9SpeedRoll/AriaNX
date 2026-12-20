//! Diagnostic only. A delayed poll must never restart a live SDK, withdraw
//! a route, or race a blocked foreign call with shutdown.
use std::{
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(super) const INTERVAL: Duration = Duration::from_secs(5);

/// A completed interval has a readiness and peer sample. During a stall we
/// cannot safely query the SDK, so never repeat an old "ready" indication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetBirdPumpReport {
    pub polls: u64,
    pub max_gap_ms: u64,
    pub sample: Option<(bool, usize)>,
}

impl NetBirdPumpReport {
    pub fn warning(&self) -> bool {
        self.sample.is_none() || self.max_gap_ms > 100
    }
}

impl fmt::Display for NetBirdPumpReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status = if self.sample.is_some() {
            "alive"
        } else {
            "stalled"
        };
        write!(
            f,
            "background pump {status}: polls={} max_gap={}ms",
            self.polls, self.max_gap_ms
        )?;
        if let Some((ready, peers)) = self.sample {
            write!(
                f,
                " ready={} peers={peers}",
                if ready { "yes" } else { "no" }
            )?;
        }
        Ok(())
    }
}

/// Owned by one login. Cloning this handle never extends the lifetime of
/// the SDK session, pump thread, native listeners or exclusive permit.
#[derive(Clone)]
pub struct NetBirdWatchdog(Arc<Mutex<Progress>>);

impl NetBirdWatchdog {
    pub(super) fn new() -> Self {
        Self(Arc::new(Mutex::new(Progress::new(Instant::now()))))
    }

    pub(super) fn completed(&self, sample: Option<(bool, usize)>) {
        let mut progress = self.0.lock().unwrap();
        progress.completed(Instant::now(), sample);
    }

    pub(crate) fn take(&self) -> Option<NetBirdPumpReport> {
        self.0.try_lock().ok()?.take(Instant::now())
    }
}

struct Progress {
    last: Instant,
    polls: u64,
    max_gap_ms: u64,
    last_stall: Option<Instant>,
    pending: Option<NetBirdPumpReport>,
}

impl Progress {
    fn new(now: Instant) -> Self {
        Self {
            last: now,
            polls: 0,
            max_gap_ms: 0,
            last_stall: None,
            pending: None,
        }
    }

    fn gap(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.last)
            .as_millis()
            .min(u64::MAX as u128) as u64
    }

    fn completed(&mut self, now: Instant, sample: Option<(bool, usize)>) {
        // Do not report the same stall again when the blocked SDK returns.
        if self.last_stall.take().is_none() {
            self.max_gap_ms = self.max_gap_ms.max(self.gap(now));
        }
        self.last = now;
        self.polls = self.polls.saturating_add(1);
        if sample.is_some() {
            // One slot bounds memory even while the foreground is suspended.
            self.pending = Some(NetBirdPumpReport {
                polls: self.polls,
                max_gap_ms: std::mem::take(&mut self.max_gap_ms),
                sample,
            });
        }
    }

    fn take(&mut self, now: Instant) -> Option<NetBirdPumpReport> {
        if now.saturating_duration_since(self.last) < INTERVAL {
            return self.pending.take();
        }
        if self
            .last_stall
            .is_some_and(|t| now.saturating_duration_since(t) < INTERVAL)
        {
            return None;
        }
        self.last_stall = Some(now);
        self.pending = None;
        Some(NetBirdPumpReport {
            polls: self.polls,
            max_gap_ms: self.gap(now).max(std::mem::take(&mut self.max_gap_ms)),
            sample: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_completed_polls_and_resets_only_the_window_maximum() {
        let start = Instant::now();
        let mut progress = Progress::new(start);
        let at = |ms| start + Duration::from_millis(ms);
        for i in 1..=50 {
            progress.completed(at(i * 100), (i == 50).then_some((false, 3)));
        }
        let first = progress.take(at(5000)).unwrap();
        assert!(!first.warning());
        assert_eq!(
            first.to_string(),
            "background pump alive: polls=50 max_gap=100ms ready=no peers=3"
        );
        assert_eq!(progress.take(at(5001)), None);

        progress.completed(at(5101), None);
        for i in 1..=49 {
            progress.completed(at(5101 + i * 100), (i == 49).then_some((true, 2)));
        }
        let second = progress.take(at(10002)).unwrap();
        assert!(second.warning());
        assert_eq!(second.max_gap_ms, 101);
        assert_eq!(second.polls, 100);
        progress.completed(at(10006), Some((true, 2)));
        assert_eq!(progress.take(at(10006)).unwrap().max_gap_ms, 5);
    }

    #[test]
    fn stall_supersedes_stale_readiness_is_rate_limited_and_recovers_once() {
        let t = Instant::now();
        let mut progress = Progress::new(t);
        assert_eq!(progress.take(t + INTERVAL - Duration::from_millis(1)), None);
        progress.completed(t + INTERVAL, Some((true, 2)));
        let stalled = progress.take(t + 2 * INTERVAL).unwrap();
        assert!(stalled.warning());
        assert_eq!(
            stalled.to_string(),
            "background pump stalled: polls=1 max_gap=5000ms"
        );
        assert_eq!(
            progress.take(t + 3 * INTERVAL - Duration::from_millis(1)),
            None
        );
        let next = progress.take(t + 3 * INTERVAL).unwrap();
        assert_eq!(next.max_gap_ms, 10000);
        assert_eq!(next.sample, None);
        progress.completed(t + 3 * INTERVAL, Some((true, 1)));
        let healthy = progress.take(t + 3 * INTERVAL).unwrap();
        assert!(!healthy.warning());
        assert_eq!(healthy.polls, 2);
        assert_eq!(healthy.sample, Some((true, 1)));
        assert_eq!(progress.take(t + 3 * INTERVAL), None);
    }
}
