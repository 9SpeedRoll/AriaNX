//! One attempt per diagnostic arm, including timeout or abort.
//! Only retired GPU rows and completed fresh returns contribute evidence.
#[derive(serde::Serialize)]
#[cfg_attr(
    not(any(test, all(target_os = "horizon", feature = "switch-media"))),
    allow(dead_code)
)]
pub(in crate::controls) struct Recovery {
    budget_us: Option<u32>,
    min_decode_us: u32,
    // Lower bound for the last sampled GPU start in owner microseconds.
    #[serde(skip)]
    gpu_anchor_us: i64,
    pub(in crate::controls) attempt_deadline_us: Option<u64>,
    pub(in crate::controls) attempt: Option<[i64; 6]>,
    attempt_columns: [&'static str; 6],
    first_armed_after: Option<i64>,
    #[serde(skip)]
    calibration: Option<[i64; 3]>,
    #[serde(skip)]
    last_sample: i64,
    #[serde(skip)]
    streak: i8,
    invalid: bool,
}

impl Recovery {
    pub(super) fn new(arm: usize) -> Self {
        Self {
            budget_us: (arm == 1).then_some(12_000),
            min_decode_us: 0,
            gpu_anchor_us: 0,
            attempt_deadline_us: None,
            attempt: None,
            attempt_columns: [
                "old_id",
                "decision_us",
                "decode_elapsed_us",
                "wait_us",
                "selected_id",
                "status",
            ],
            first_armed_after: None,
            calibration: None,
            last_sample: -1,
            streak: 0,
            invalid: false,
        }
    }
}

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
impl Recovery {
    pub(in crate::controls) fn observe(&mut self, shown: &[[i64; 9]], g: &[i64; 20]) {
        if g[19] != 0 {
            self.invalid = true;
        }
        if g[17] > 0 {
            self.calibration = (g[16] > 0 && (0..=7680).contains(&(g[18] - g[16])))
                .then_some([g[16], g[17], g[18]]);
        }
        if g[2] != 1 {
            self.streak = 0;
            return;
        }
        if g[14] == 0 {
            return;
        }
        let old = std::mem::take(&mut self.streak);
        let Some([lo, gpu, hi]) = self.calibration else {
            return;
        };
        let Some(p) = shown.iter().rev().take(12).find(|p| p[0] == g[1]) else {
            return;
        };
        if p[8] != 0
            || p[0] < 0
            || p[1] <= 0
            || p[1] > p[2]
            || p[2] > p[3]
            || p[3] > p[4]
            || g[8] <= 0
            || g[14] >= g[15]
            || g[13] < g[8]
            || (lo - g[8]).abs() > 38_400_000
        {
            return;
        }
        // 32 GPU ticks per CPU tick. Bound submission between selection
        // and return. Use the whole calibration bracket, never a future sample.
        let delta = |cpu: i64| ((g[14] - gpu) + 32 * (cpu - g[8])) * 10 / 6144;
        let lower = delta(lo) - 1;
        let upper = delta(hi) + 1;
        if upper < 0 || lower > (g[13] - g[8]) * 10 / 192 {
            return;
        }
        let previous = if (1..=10).contains(&(p[0] - self.last_sample)) {
            old
        } else {
            0
        };
        self.last_sample = p[0];
        self.gpu_anchor_us = p[3] + lower;
        self.streak = if p[3] - p[1] + lower >= 20_000 {
            previous.max(0).saturating_add(1)
        } else if p[4] - p[1] + upper < 19_000 {
            previous.min(0).saturating_sub(1)
        } else {
            0
        };
    }

    pub(in crate::controls) fn budget(&mut self, shown: &[[i64; 9]]) -> Option<(u32, u32)> {
        if self.attempt.is_some() || self.invalid || self.streak < 3 {
            return None;
        }
        let last = shown.last()?;
        if !(0..=10).contains(&(last[0] - self.last_sample))
            || !(5_000_000..=30_000_000).contains(&(last[4] - shown[0][4]))
        {
            return None;
        }
        // Fifteen consecutive returns with stable handoffs. A quiet renderer
        // alone hid jitter bursts and caused stale attempts on normal Wi-Fi.
        let tail = shown.get(shown.len().checked_sub(15)?..)?;
        if tail.iter().any(|p| p[0] < 0 || p[8] != 0 || p[1] <= 0)
            || tail.windows(2).any(|w| {
                w[1][0] != w[0][0] + 1
                    || !(8_000..=25_000).contains(&(w[1][4] - w[0][4]))
                    || !(11_667..=21_667).contains(&(w[1][1] - w[0][1]))
            })
        {
            return None;
        }
        // Save the same evidence marker on the two unmodified controls.
        self.first_armed_after.get_or_insert(last[0]);
        let cap = self.budget_us?;
        // Only extrapolate across contiguous pictures. Arrival jitter may eat
        // into this budget before selection. The player rechecks the remaining
        // time after acquire, leaving 850 us for wakeup and CPU submission.
        let periods = last[0] + 1 - self.last_sample;
        let deadline = self.gpu_anchor_us + periods * 1_000_000 / 60 - 850;
        if deadline <= last[4] {
            return None;
        }
        self.attempt_deadline_us = Some(deadline as u64);
        Some((cap, self.min_decode_us))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "ARTEMIS_RECOVERY_TRACE points to the Test 3 USB capture"]
    fn replay_recorded_gpu_evidence() {
        let path = std::env::var_os("ARTEMIS_RECOVERY_TRACE").unwrap();
        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(raw["version"], "2.0.0-alpha.20.test.3");
        for (arm, run) in raw["runs"].as_array().unwrap().iter().enumerate() {
            let ps: Vec<[i64; 9]> = serde_json::from_value(run["presented"].clone()).unwrap();
            let mut gpu: Vec<[i64; 20]> =
                serde_json::from_value(run["drain"]["gpu"].clone()).unwrap();
            let returned: std::collections::HashMap<_, _> = gpu
                .iter()
                .filter(|g| g[2] == 1)
                .map(|g| (g[1], g[11]))
                .collect();
            gpu.sort_by_key(|g| g[13]);
            let mut retired = gpu.iter().peekable();
            // Replay every recorded arm through the active detector. Control
            // arms record evidence but never return a recovery budget.
            let mut detector = Recovery::new(1);
            let mut previous = false;
            let mut openings = Vec::new();
            for i in 1..ps.len() {
                // Causal lower bound. Include only fences observed before the last native return.
                let Some(&cut) = returned.get(&ps[i - 1][0]) else {
                    continue;
                };
                while retired.peek().is_some_and(|g| g[13] <= cut) {
                    detector.observe(&ps[..i], retired.next().unwrap());
                }
                let armed = detector.budget(&ps[..i]).is_some();
                if armed && !previous {
                    openings.push(ps[i][0]);
                }
                previous = armed;
                // Hindsight is only used for scoring. Exclude the known omission
                // itself because that decision has no corresponding fresh return.
                if armed {
                    assert!(
                        match arm {
                            2 => ps[i][0] > 12253,
                            3 => ps[i][0] < 15017 || ps[i][0] > 15617 || ps[i - 1][0] == 15015,
                            _ => false,
                        },
                        "unexpected arm {arm} at {}",
                        ps[i][0]
                    );
                }
            }
            println!(
                "arm {arm} first eligible ID {:?}, windows {}",
                openings.first(),
                openings.len()
            );
            if arm == 2 {
                assert!(openings.iter().any(|&id| id > 12253));
            }
            if arm == 3 {
                assert!(openings.iter().any(|&id| id < 15016));
                assert!(openings.iter().any(|&id| id > 15617));
            }
        }
    }

    fn rows() -> Vec<[i64; 9]> {
        (1..=324)
            .map(|i| {
                let h = i * 16667;
                [i, h, h + 3400, h + 12_000, h + 12_300, 0, 0, 0, 0]
            })
            .collect()
    }
    fn sample(i: i64, wait: i64) -> [i64; 20] {
        let t = 1_000_000 + i * 320_000;
        let mut g = [0; 20];
        g[1] = i;
        g[2] = 1;
        g[8] = t;
        g[13] = t + 350_000;
        g[14] = t * 32 + wait * 6144 / 10;
        g[15] = g[14] + 2_000_000;
        g[16] = t - 80;
        g[17] = t * 32;
        g[18] = t + 80;
        g
    }
    #[test]
    fn three_retired_samples_required_and_every_attempt_is_terminal() {
        for arm in 0..4 {
            let mut r = Recovery::new(arm);
            let mut p = rows();
            for id in [10, 16, 22] {
                r.observe(&p[..id], &sample(id as i64, 12000));
            }
            assert_eq!(r.budget(&p[..24]), None);
            assert_eq!(r.first_armed_after, None);
            for id in [310, 316, 322] {
                assert_eq!(r.budget(&p), None);
                r.observe(&p[..id], &sample(id as i64, 12000));
            }
            let budget = [None, Some((12000, 0)), None, None][arm];
            assert_eq!(r.budget(&p), budget);
            assert_eq!(r.first_armed_after, Some(324));
            if arm == 1 {
                let remaining = r.attempt_deadline_us.unwrap() as i64 - p[323][4];
                assert!((27_000..=28_000).contains(&remaining));
            }
            p[322][8] = 1;
            assert_eq!(r.budget(&p), None);
            p[322][8] = 0;
            p[322][1] -= 5_001;
            assert_eq!(r.budget(&p), None);
            p[322][1] += 5_001;
            p[323][0] += 1;
            assert_eq!(r.budget(&p), None);
            p[323][0] -= 1;
            r.attempt = Some([325, 0, 300, 4000, 325, 3]);
            assert_eq!(r.budget(&p), None);
        }
    }
    #[test]
    fn missing_uncertain_and_early_samples_cannot_trigger_catchup() {
        let p = rows();
        for wait in [1000, 8000, 13000] {
            let mut r = Recovery::new(3);
            for id in [10, 16, 22] {
                let mut g = sample(id, wait);
                if wait == 13000 {
                    g[17] = 0;
                }
                r.observe(&p[..id as usize], &g);
            }
            assert_eq!(r.budget(&p), None);
            assert_eq!(r.streak <= -3, wait == 1000);
            let mut g = sample(23, 1000);
            g[19] = 1;
            r.observe(&p, &g);
            assert!(r.invalid);
        }
    }
}
