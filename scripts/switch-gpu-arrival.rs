//! Ideal source and admission loop for the pinned Rubylight arrival pacer.
//! Paths assume this file lives in scripts/. At the simulation crate root use
//! `extern crate self as butterpollo_config;` and `pub use arrival::config;`.
//! See Rubylight 767ecaf275fc0f086dcdc0880fb9216601de2a4e, host/stream/src/
//! stream/video/run.rs and run/admission.rs. No host code is copied or patched.

use std::time::{Duration, Instant};
#[path = "../dist/phase-wire/rubylight/rust/core/media-policy/src/stream_policy/pacer.rs"]
mod pacer;
#[path = "../dist/phase-wire/rubylight/rust/core/media-policy/src/stream_policy/source_phase.rs"]
mod source_phase;
use pacer::{Pace, Pacer};

// The pinned file also defines config parsing for selecting a backend. The
// simulation constructs Pacer directly and must never call those entry points.
pub mod config {
    pub enum Config {}
    impl Config {
        pub fn get(&self, _: &str, _: &str) -> &str {
            unreachable!()
        }
        pub fn boolean(&self, _: &str, _: bool) -> bool {
            unreachable!()
        }
    }
    pub fn fallback(_: &str, _: &str, _: &str) {
        unreachable!()
    }
}

const NOMINAL: Duration = Duration::from_nanos(16_666_667);

/// All times in the host clock. Convert elapsed time and source age to the
/// client clock together when simulating a frequency mismatch.
pub struct Arrival {
    pacer: Pacer,
    origin: Instant,
    claim: Instant,
    picture: Instant,
    ordinal: u64,
    fps: u32,
    cycle: Duration,
    locked: bool,
    was_locked: bool,
}

impl Arrival {
    /// First picture is presented, available and claimed at t = 0. The source
    /// has a known, steady cadence. No WGC phase learning, pointer updates,
    /// encoder/sender pressure, capture-worker latency or VRR.
    pub fn new(fps: u32) -> Self {
        assert!(matches!(fps, 60 | 120 | 144 | 180));
        let origin = Instant::now();
        let cycle = Duration::from_secs_f64(1.0 / fps as f64);
        let mut pacer = Pacer::new(origin, NOMINAL).with_fixed_refresh(true);
        pacer.observe_source_rate(Some(cycle));
        pacer.observe_sustained_rate(Some(cycle));
        pacer.observe_picture(Some(origin), Some(cycle));
        pacer.observe_source(origin);
        // First frame bypasses admission on a keyframe. Populate the perfect
        // source history on this first observation as well.
        let _ = pacer.decide_capture(origin, origin, Some(cycle), true);
        pacer.claimed_capture(origin, origin, origin, true);
        Self {
            pacer,
            origin,
            claim: origin,
            picture: origin,
            ordinal: 0,
            fps,
            cycle,
            locked: fps > 60,
            was_locked: false,
        }
    }

    /// Call with PhaseSync::interval(...).is_some() before next, even if
    /// the returned interval equals the nominal period. A lock changes
    /// refill and the fixed-refresh source clock independently of interval.
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    /// Time from the most recently claimed source picture to its claim.
    pub fn source_age_ns(&self) -> i64 {
        (self.claim - self.picture).as_nanos() as i64
    }

    fn at(&self, ordinal: u64) -> Instant {
        // Round the absolute time once so 120:60 remains exactly 2:1.
        let fps = u64::from(self.fps);
        self.origin + Duration::from_nanos((ordinal * 1_000_000_000 + fps / 2) / fps)
    }

    /// Apply PhaseSync's interval AFTER the last claim. Return elapsed ns
    /// between the two actual claims. The source can replace a waiting image.
    pub fn next(&mut self, period_ns: i64) -> i64 {
        assert!(period_ns > 0);
        if self.locked {
            self.pacer.set_phase_locked(self.claim, true);
            // For ideal 2x / 3x arrival sources the host has the requisite
            // 30 cadence votes by the time the first report arrives.
            self.pacer.set_phase_step(match self.fps {
                120 | 180 => Some(NOMINAL / (self.fps / 60)),
                _ => None,
            });
            self.pacer
                .set_period(self.claim, Duration::from_nanos(period_ns as u64));
        } else if self.was_locked {
            self.pacer.set_phase_locked(self.claim, false);
            self.pacer.set_phase_step(None);
            self.pacer.set_period(self.claim, NOMINAL);
        }
        self.was_locked = self.locked;
        let mut now = self.at(self.ordinal + 1);
        // Wait only for the next publication or admission deadline. No real
        // sleeping and no advancing the simulated clock by a nominal tick.
        loop {
            let incoming = self.at(self.ordinal + 1);
            if incoming <= now {
                self.ordinal += 1;
                self.picture = incoming;
                self.pacer.observe_source(incoming);
                self.pacer.observe_picture(Some(incoming), Some(self.cycle));
            }
            match self
                .pacer
                .decide_capture(now, self.picture, Some(self.cycle), true)
            {
                Pace::WaitUntil(due) => {
                    assert!(due > now, "non-advancing arrival timer");
                    now = due.min(self.at(self.ordinal + 1));
                }
                Pace::Claim => {
                    self.pacer
                        .claimed_capture(now, self.picture, self.picture, true);
                    let elapsed = now - self.claim;
                    self.claim = now;
                    return elapsed.as_nanos() as i64;
                }
            }
        }
    }
}
