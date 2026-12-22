//! Counterfactual only. Use existing draw opportunities, never add wakeups.
use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Recovery {
    Current,
    Observe,
    LowerBy(Duration),
    Skip,
    Gradual {
        step: u64,
        measured: bool,
        supplement: bool,
    },
}

#[derive(Default)]
pub(super) struct Nudge {
    last: Option<Duration>,
    stable: u32,
    average: u64,
    samples: u64,
    elapsed: Option<u32>,
    budget: u64,
    target: u64,
}

impl Nudge {
    // None preserves normal phase correction. Some(0) holds the cadence.
    pub(super) fn advance(
        &mut self,
        now: Duration,
        age: Option<Duration>,
        step: u64,
        measured: bool,
    ) -> Option<Duration> {
        if let Some(last) = self.last.replace(now) {
            let gap = now - last;
            if gap >= us(50_000) {
                let eligible = self.stable >= 60 && self.samples >= 30 && gap < us(500_000);
                self.target = if measured {
                    (self.average + 2000).clamp(12000, 20000)
                } else {
                    20000
                };
                self.budget = if eligible { 8000 } else { 0 };
                self.elapsed = Some(0);
                self.stable = 0;
                self.samples = 0;
                return Some(Duration::ZERO);
            }
        }
        self.stable += 1;
        let age = age.map(|d| d.as_micros() as u64);
        if let Some(n) = self.elapsed.as_mut() {
            *n += 1;
            if *n <= 30 {
                let change = age
                    .unwrap_or(0)
                    .saturating_sub(self.target)
                    .min(step)
                    .min(self.budget);
                self.budget -= change;
                return Some(us(change));
            }
            if *n >= 60 {
                self.elapsed = None;
            }
        }
        if let Some(a) = age {
            let n = self.samples.min(29);
            self.average = (self.average * n + a) / (n + 1);
            self.samples = n + 1;
        }
        self.elapsed.map(|_| Duration::ZERO)
    }
}

#[test]
fn recurrent_stalls_cancel_instead_of_accumulating_debt() {
    let mut n = Nudge::default();
    let mut now = Duration::ZERO;
    let mut tick = |gap, age| {
        now += us(gap);
        n.advance(now, Some(us(age)), 500, true)
    };
    for _ in 0..65 {
        assert_eq!(tick(16667, 14000), None)
    }
    assert_eq!(tick(80000, 26000), Some(us(0)));
    for _ in 0..4 {
        assert_eq!(tick(16667, 26000), Some(us(500)))
    }
    for _ in 0..8 {
        assert_eq!(tick(80000, 26000), Some(us(0)));
        for _ in 0..23 {
            assert_eq!(tick(16667, 26000), Some(us(0)))
        }
    }
    for _ in 0..40 {
        tick(16667, 14000);
    }
    tick(80000, 26000);
    let total: Duration = (0..30).map(|_| tick(16667, 26000).unwrap()).sum();
    assert_eq!(total, us(8000));
}
pub(super) fn compare(scene: &str, input: &[Picture], costs: &[(Duration, Duration)]) {
    let supplement = std::env::var_os("ARTEMIS_REPLAY_SUPPLEMENT").is_some();
    for (model, wait, mode, phases) in [
        ("free", Wait::Independent, Mode::BalancedOverlap, 1),
        ("fixed", Wait::FixedRelease, Mode::BalancedOverlap, 1),
        ("busy", Wait::Contended, Mode::BalancedOverlap, 1),
        ("clock", Wait::Independent, Mode::DisplayBalancedOverlap, 4),
    ] {
        for phase in 0..phases {
            for (step, measured) in [
                (0, false),
                (250, false),
                (500, false),
                (1000, false),
                (250, true),
                (500, true),
                (1000, true),
            ] {
                let policy = if step == 0 {
                    Recovery::Current
                } else {
                    Recovery::Gradual {
                        step,
                        measured,
                        supplement,
                    }
                };
                let r = trial(input, 0, mode, us(phase * 4167), costs, wait, policy);
                println!(
                    "nudge {scene} {model} {phase} {step} {} {:.4} {:.4} {:.4} {:.4} {} {} {}",
                    measured as u8,
                    r.delay.mean,
                    r.delay.p99,
                    r.gaps.mean,
                    r.gaps.p99,
                    r.long,
                    r.short,
                    r.q.skipped
                );
            }
        }
    }
}
#[test]
fn gradual_phase_replay() {
    for scene in [
        Scene::Clean60,
        Scene::Jitter60,
        Scene::Stalls,
        Scene::Spotty,
        Scene::Sparse,
    ] {
        for seed in SEEDS {
            let input = pictures(seed, scene);
            let costs = input
                .iter()
                .map(|p| (p.acquire, us(284)))
                .collect::<Vec<_>>();
            compare(&std::format!("{scene:?}/{seed}"), &input, &costs);
        }
    }
}
