//! One omission per confirmed transition, using only completed queue replies.
//! The caller filters to matching 60 Hz playback and interrupts on menu,
//! local repaint, pause, disabled setting or missing telemetry. No clock reads here.
//! An image_rotation.rs redraw does not interrupt. Hardware showed at most one
//! positive reply after it, and a backlog that persists still needs recovery.

#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub generation: u64,
    pub frame: i32,
    pub rtp: u32,
    pub selected_us: u64,
    pub decoded_us: u64,
}

impl Candidate {
    fn follows(self, prior: Self) -> bool {
        self.generation == prior.generation
            && prior.frame.checked_add(1) == Some(self.frame)
            && (1_200..=1_800).contains(&self.rtp.wrapping_sub(prior.rtp))
            && self.decoded_us > prior.decoded_us
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Present {
    pub candidate: Candidate,
    pub presented_us: u64,
    pub acquire_us: u64,
    pub behind: bool,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub observations: u64,
    pub behind: u64,
    /// Confirmed episodes, including those vetoed at final selection.
    pub episodes: u64,
    pub skipped: u64,
}

const SAMPLES: u64 = 120;
const COOLDOWN_US: u64 = 30_000_000;

#[derive(Default)]
struct Window {
    start_rtp: u32,
    start_us: u64,
    count: u64,
    wait_us: u64,
    blocked: u64,
    fast: u64,
}

impl Window {
    fn push(&mut self, p: Present) -> bool {
        if self.count == 0 {
            self.start_rtp = p.candidate.rtp;
            self.start_us = p.presented_us;
        }
        let wait = p.candidate.selected_us - p.candidate.decoded_us;
        self.count += 1;
        self.wait_us += wait.min(25_000);
        self.blocked += u64::from(wait >= 8_000 && p.acquire_us >= 6_000);
        self.fast += u64::from(p.acquire_us <= 2_000);
        self.count == SAMPLES
    }

    // Check the whole window as well as each interval. A steady but slightly
    // wrong rate can pass every individual jitter bound.
    fn matched(&self, p: Present) -> bool {
        let ticks = p.candidate.rtp.wrapping_sub(self.start_rtp);
        let elapsed = p.presented_us.saturating_sub(self.start_us);
        u64::from(ticks).abs_diff((SAMPLES - 1) * 1_500) <= 900
            && elapsed.abs_diff((SAMPLES - 1) * 1_000_000 / 60) <= 10_000
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Learning,
    Clean(u64),
    AwaitRebound(u64),
    Confirming {
        baseline_us: u64,
        stalled: bool,
        settle: u8,
    },
    Ready {
        blocked: bool,
    },
}

#[derive(Default)]
pub struct DisplayRecovery {
    previous: Option<Present>,
    phase: Phase,
    window: Window,
    last_skip_us: Option<u64>,
    last_queue_skip_us: Option<u64>,
    stats: Stats,
}

impl DisplayRecovery {
    pub fn matched_rate(fps: i32, refresh_x100: i32) -> bool {
        fps == 60 && (5990..=6010).contains(&refresh_x100)
    }

    pub fn armed(&self) -> bool {
        matches!(self.phase, Phase::Ready { .. })
    }

    // A GPU-driven omission also starts the queue controller's cooldown.
    // Its statistics belong to the GPU detector, so count it only there.
    pub fn external_skip(&mut self, selected_us: u64) {
        self.interrupt();
        self.last_skip_us = Some(selected_us);
    }

    // An external GPU skip blocks queue recovery, but must not impose
    // the queue's longer cooldown on the GPU watchdog itself.
    pub fn blocks_watchdog(&self, selected_us: u64) -> bool {
        self.last_queue_skip_us
            .is_some_and(|last| selected_us.saturating_sub(last) < COOLDOWN_US)
    }

    pub fn cooling_down(&self, selected_us: u64) -> bool {
        self.last_skip_us
            .is_some_and(|last| selected_us.saturating_sub(last) < COOLDOWN_US)
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    // A change of pacing, menu or telemetry within this session cannot
    // bypass the cooldown or turn an unknown queue into a clean baseline.
    pub fn interrupt(&mut self) {
        self.previous = None;
        self.phase = Phase::Learning;
        self.window = Window::default();
    }

    /// Once per successful, fresh submission, with its own libnx queue reply.
    pub fn observe(&mut self, p: Present) {
        self.stats.observations = self.stats.observations.saturating_add(1);
        self.stats.behind = self.stats.behind.saturating_add(u64::from(p.behind));
        let c = p.candidate;
        if c.frame < 0 || c.selected_us < c.decoded_us || p.presented_us < c.selected_us {
            self.interrupt();
            return;
        }
        let Some(prev) = self.previous.replace(p) else {
            if !p.behind {
                self.window.push(p);
            }
            return;
        };
        if !c.follows(prev.candidate) || c.selected_us < prev.presented_us {
            self.interrupt();
            return;
        }
        let gap = p.presented_us - prev.presented_us;
        let stable = (11_000..=22_000).contains(&gap);
        let on_time_decode =
            (10_000..=23_000).contains(&(c.decoded_us - prev.candidate.decoded_us));
        let stalled = (25_000..=45_000).contains(&gap) && on_time_decode;
        if !p.behind {
            // The previous picture may have drained during the missed refresh.
            // Then only the quick follow-up reports two pending images.
            if let Phase::Clean(baseline) = self.phase {
                if stalled {
                    self.phase = Phase::AwaitRebound(baseline);
                    return;
                }
            }
            if prev.behind || !stable || matches!(self.phase, Phase::AwaitRebound(_)) {
                self.interrupt();
                self.previous = Some(p);
            }
            if self.window.push(p) {
                self.phase = if self.window.matched(p) {
                    Phase::Clean(self.window.wait_us / SAMPLES)
                } else {
                    Phase::Learning
                };
                self.window = Window::default();
            }
            return;
        }

        if let Phase::AwaitRebound(baseline_us) = self.phase {
            if gap >= 11_000 || !on_time_decode {
                self.interrupt();
                return;
            }
            self.phase = Phase::Confirming {
                baseline_us,
                stalled: true,
                settle: 0,
            };
            self.window = Window::default();
            return;
        }
        if let Phase::Clean(baseline_us) = self.phase {
            // A local missed refresh can build a queue even when three images
            // make acquire cheap. Reject pauses that already arrived late.
            if !stable && !stalled {
                self.interrupt();
                return;
            }
            self.phase = Phase::Confirming {
                baseline_us,
                stalled,
                settle: if stalled { 2 } else { 0 },
            };
            self.window = Window::default();
            if stalled {
                return;
            }
        }
        let Phase::Confirming {
            baseline_us,
            stalled,
            ref mut settle,
        } = self.phase
        else {
            // No clean baseline, or a previously confirmed opportunity expired.
            self.interrupt();
            return;
        };
        if !stable {
            if *settle > 0 && gap < 11_000 {
                *settle -= 1;
                return;
            }
            self.interrupt();
            return;
        }
        *settle = 0;
        if !self.window.push(p) {
            return;
        }
        let blocked = self.window.blocked >= SAMPLES * 4 / 5
            && self.window.wait_us / SAMPLES >= baseline_us + 6_000;
        let fast_after_stall = stalled && self.window.fast >= SAMPLES * 4 / 5;
        if self.window.matched(p) && (blocked || fast_after_stall) {
            self.stats.episodes = self.stats.episodes.saturating_add(1);
            self.phase = Phase::Ready { blocked };
        } else {
            self.interrupt();
        }
    }

    /// Call immediately before presenting a selected fresh picture. On true,
    /// omit this one submission and do not feed a synthetic observation back.
    pub fn should_skip(&mut self, c: Candidate) -> bool {
        let (Phase::Ready { blocked }, Some(prev)) = (&self.phase, self.previous) else {
            return false;
        };
        let wait = c.selected_us.checked_sub(c.decoded_us);
        let skip = c.follows(prev.candidate)
            && (11_000..=22_000).contains(&c.selected_us.saturating_sub(prev.presented_us))
            && (10_000..=23_000).contains(&(c.decoded_us - prev.candidate.decoded_us))
            && wait.is_some_and(|us| us <= 25_000 && (!blocked || us >= 8_000))
            && !self.cooling_down(c.selected_us);
        // Decisions expire immediately, even on veto. Never chase a stale hint.
        self.interrupt();
        if skip {
            self.last_skip_us = Some(c.selected_us);
            self.last_queue_skip_us = Some(c.selected_us);
            self.stats.skipped = self.stats.skipped.saturating_add(1);
        }
        skip
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_omission_preserves_cooldown_without_double_counting() {
        let mut queue = DisplayRecovery::default();
        queue.external_skip(1_000);
        assert!(!queue.blocks_watchdog(1_001));
        queue.interrupt();
        assert!(queue.cooling_down(1_000 + COOLDOWN_US - 1));
        assert!(!queue.cooling_down(1_000 + COOLDOWN_US));
        assert_eq!(queue.stats().skipped, 0);
    }

    fn frame(i: i32, behind: bool) -> Present {
        let selected_us = 100_000 + i as u64 * 1_000_000 / 60;
        Present {
            candidate: Candidate {
                generation: 1,
                frame: i,
                // Cross the timestamp wrap during the test.
                rtp: (i as u32 * 1_500).wrapping_sub(200_000),
                selected_us,
                decoded_us: selected_us - 2_000,
            },
            presented_us: selected_us + 300,
            acquire_us: 150,
            behind,
        }
    }

    fn blocked(i: i32) -> Present {
        let mut p = frame(i, true);
        p.candidate.decoded_us -= 8_000;
        p.acquire_us = 7_000;
        p
    }

    fn clean(r: &mut DisplayRecovery, start: i32) {
        for i in start..start + 120 {
            r.observe(frame(i, false));
        }
    }

    fn ready(r: &mut DisplayRecovery, start: i32) {
        clean(r, start);
        for i in start + 120..start + 240 {
            let p = blocked(i);
            assert!(!r.should_skip(p.candidate));
            r.observe(p);
        }
    }

    #[test]
    fn matched_switch_rates_and_interrupted_decision() {
        for (fps, hz, expected) in [
            (60, 6000, true),
            (60, 5994, true),
            (30, 6000, false),
            (60, 5000, false),
            (120, 6000, false),
            (60, 12000, false),
        ] {
            assert_eq!(DisplayRecovery::matched_rate(fps, hz), expected);
        }
        let mut r = DisplayRecovery::default();
        ready(&mut r, 0);
        assert!(r.armed());
        r.interrupt();
        assert!(!r.armed());
        for i in 240..500 {
            assert!(!r.should_skip(blocked(i).candidate));
            r.observe(blocked(i));
        }
        assert_eq!(r.stats().skipped, 0);
    }

    #[test]
    fn bounded_to_one_picture_until_clean_and_cooled_down() {
        let mut r = DisplayRecovery::default();
        ready(&mut r, 0);
        assert!(r.should_skip(blocked(240).candidate));
        assert!(r.blocks_watchdog(blocked(240).candidate.selected_us));
        assert!(!r.should_skip(blocked(240).candidate));
        assert_eq!(
            r.stats(),
            Stats {
                observations: 240,
                behind: 120,
                episodes: 1,
                skipped: 1
            }
        );
        r.interrupt();
        ready(&mut r, 241);
        assert!(!r.should_skip(blocked(481).candidate));
        for i in 481..2600 {
            assert!(!r.should_skip(blocked(i).candidate));
            r.observe(blocked(i));
        }
        // Less than two seconds clear must not rearm.
        for i in 2600..2719 {
            r.observe(frame(i, false));
        }
        for i in 2719..2900 {
            r.observe(blocked(i));
        }
        assert!(!r.should_skip(blocked(2900).candidate));
        ready(&mut r, 2900);
        assert!(r.should_skip(blocked(3140).candidate));
        assert_eq!(r.stats().skipped, 2);
    }

    #[test]
    fn cheap_acquire_requires_local_stall_and_persistent_queue_replies() {
        for (first, late_decode, persistent, expected) in [
            (true, false, true, true),
            (false, false, true, true),
            (true, true, true, false),
            (false, true, true, false),
            (true, false, false, false),
            (false, false, false, false),
        ] {
            let mut r = DisplayRecovery::default();
            clean(&mut r, 0);
            let mut p = frame(120, first);
            p.candidate.selected_us += 12_000;
            p.presented_us += 12_000;
            if late_decode {
                p.candidate.decoded_us += 12_000;
            }
            r.observe(p);
            r.observe(frame(121, true));
            for i in 122..242 {
                r.observe(frame(i, persistent));
            }
            assert_eq!(r.should_skip(frame(242, true).candidate), expected);
        }
    }

    #[test]
    fn image_redraw_never_costs_a_picture_but_a_lasting_backlog_still_recovers() {
        // Test 9 on Switch: one positive reply after each redraw, then none.
        let mut r = DisplayRecovery::default();
        clean(&mut r, 0);
        for i in 120..600 {
            assert!(!r.should_skip(frame(i, false).candidate));
            r.observe(frame(i, i == 120));
        }
        assert_eq!(r.stats().episodes, 0);
        let mut r = DisplayRecovery::default();
        ready(&mut r, 0);
        assert!(r.should_skip(blocked(240).candidate));
    }

    #[test]
    fn startup_regular_pacing_and_hint_without_timing_are_insufficient() {
        for case in 0..4 {
            let mut r = DisplayRecovery::default();
            for i in 0..600 {
                let mut p = match case {
                    0 => blocked(i),
                    1 => blocked(i),
                    2 => frame(i, i >= 120),
                    _ if i >= 120 => blocked(i),
                    _ => frame(i, false),
                };
                if case == 1 {
                    p.behind = i >= 120;
                }
                if case == 3 {
                    p.behind = false;
                }
                assert!(!r.should_skip(p.candidate));
                r.observe(p);
            }
            assert_eq!(r.stats().episodes, 0);
        }
    }

    #[test]
    fn broken_continuity_or_mismatched_rate_discards_the_episode() {
        for case in 0..9 {
            let mut r = DisplayRecovery::default();
            clean(&mut r, 0);
            for i in 120..240 {
                let mut p = blocked(i);
                let n = (i - 120) as u32;
                match case {
                    0 => p.candidate.rtp = p.candidate.rtp.wrapping_add(n * 20),
                    1 => {
                        let delay = u64::from(n) * 200;
                        p.candidate.decoded_us += delay;
                        p.candidate.selected_us += delay;
                        p.presented_us += delay;
                    }
                    2 => p.candidate.rtp = p.candidate.rtp.wrapping_add(n * 1_500),
                    3 if i == 220 => r.interrupt(), // menu or repeat
                    4 if i == 220 => p.candidate.frame += 1,
                    5 if i == 220 => p.candidate.generation += 1,
                    6 if i == 220 => p.behind = false,
                    7 if i == 220 => p.candidate.rtp = 0,
                    8 if i == 220 => p.presented_us += 10_000,
                    _ => {}
                }
                r.observe(p);
            }
            assert!(!r.should_skip(blocked(240).candidate));
            assert_eq!(r.stats().episodes, 0);
        }
    }

    #[test]
    fn veto_on_last_candidate_expires_without_a_retry() {
        for case in 0..6 {
            let mut r = DisplayRecovery::default();
            ready(&mut r, 0);
            let mut c = blocked(240).candidate;
            match case {
                0 => c.frame += 1,
                1 => c.generation += 1,
                2 => c.rtp = c.rtp.wrapping_add(1_500),
                3 => c.selected_us += 9_000,
                4 => c.decoded_us += 4_000,
                _ => r.interrupt(),
            }
            assert!(!r.should_skip(c));
            assert!(!r.should_skip(blocked(240).candidate));
            assert_eq!(r.stats().skipped, 0);
        }
    }
}
