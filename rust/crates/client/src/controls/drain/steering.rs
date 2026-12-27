//! Test 5 only. One short request for later capture, with no selection changes.
//! The caller decides whether to publish these messages or record a shadow run.
use crate::phase::Message;

const PERIOD_NS: i64 = 16_666_667;
const WINDOW: usize = 30;
const HISTORY: usize = 120;
const ERROR_NS: u32 = 1_750_000;
const LIMIT_NS: u32 = 3 * ERROR_NS;

#[derive(serde::Serialize)]
struct Decision {
    submission_id: i64,
    frame: i64,
    last_shown_frame: i64,
    last_shown_us: i64,
    // Latest sampled GPU frame and its conservative first-pass clock.
    anchor_frame: i64,
    anchor_lower_us: i64,
    decoded_us: i64,
    // Projected G minus D over 120 contiguous pictures, in microseconds.
    minimum_us: i64,
    p01_us: i64,
    p10_us: i64,
    median_us: i64,
    recent_spread_us: i64,
    spread_ns: u32,
    lead_ns: i32,
    release: bool,
    reason: &'static str,
}

#[derive(serde::Serialize)]
pub(in crate::controls) struct Steering {
    first_eligible_id: Option<i64>,
    requested_error_ns: u32,
    stop_reason: Option<&'static str>,
    decisions: Vec<Decision>,
    #[serde(skip)]
    calibration: Option<[i64; 3]>,
    #[serde(skip)]
    anchor: Option<[i64; 3]>,
    #[serde(skip)]
    last: [i64; 4],
    #[serde(skip)]
    good: usize,
    #[serde(skip)]
    rows: usize,
}

impl Steering {
    pub(in crate::controls) fn new() -> Self {
        Self {
            first_eligible_id: None,
            requested_error_ns: 0,
            stop_reason: None,
            // At most 2304 retired rows, one record per 30 plus final release.
            decisions: Vec::with_capacity(80),
            calibration: None,
            anchor: None,
            last: [0; 4],
            good: 0,
            rows: 0,
        }
    }

    fn decision(&self, reason: &'static str) -> Decision {
        let [submission_id, frame, last_shown_frame, last_shown_us] = self.last;
        let [anchor_frame, anchor_lower_us, _] = self.anchor.unwrap_or([-1; 3]);
        Decision {
            submission_id,
            frame,
            last_shown_frame,
            last_shown_us,
            anchor_frame,
            anchor_lower_us,
            decoded_us: -1,
            minimum_us: -1,
            p01_us: -1,
            p10_us: -1,
            median_us: -1,
            recent_spread_us: -1,
            spread_ns: 0,
            lead_ns: 0,
            release: false,
            reason,
        }
    }

    fn stop(&mut self, mut record: Decision) -> Option<Message> {
        let release = self.requested_error_ns != 0 && self.stop_reason.is_none();
        if self.stop_reason.is_none() {
            self.stop_reason = Some(record.reason);
            record.release = release;
            record.lead_ns = 0;
            record.spread_ns = 0;
            self.decisions.push(record);
        }
        release.then_some(Message::Release)
    }

    pub(in crate::controls) fn reset(&mut self) -> Option<Message> {
        self.stop(self.decision("reset"))
    }

    // A calibration belongs to the just-popped row. The earliest CPU time
    // in its bracket and selection before native submit both bias G earlier.
    fn sample(&mut self, g: &[i64; 20], selected_us: i64) -> Result<(), &'static str> {
        if g[14] != 0 {
            let [lo, gpu, hi] = self.calibration.ok_or("uncalibrated")?;
            if g[8] <= 0 || g[13] < g[8] || g[14] >= g[15] || lo.abs_diff(g[8]) > 38_400_000 {
                return Err("invalid_sample");
            }
            // 614.4 GPU and 19.2 CPU ticks per us. Allow one us for rounding.
            let delta = |cpu: i64| (g[14] - gpu + 32 * (cpu - g[8])) * 10 / 6144;
            let lower = delta(lo) - 1;
            if delta(hi) + 1 < 0 || lower > (g[13] - g[8]) * 10 / 192 {
                return Err("clock");
            }
            if let Some([id, _, previous]) = self.anchor {
                // At 60 Hz a skipped refresh moves the measured pass by
                // 10,240,000 GPU ticks. Tolerate at most 0.75 ms of error.
                if (g[14] - previous).abs_diff((g[1] - id) * 10_240_000) > 460_800 {
                    return Err("gpu_phase");
                }
            }
            self.anchor = Some([g[1], selected_us + lower, g[14]]);
        }
        if self
            .anchor
            .is_none_or(|a| !(0..=10).contains(&(g[1] - a[0])))
        {
            return Err("missing_sample");
        }
        Ok(())
    }

    pub(in crate::controls) fn observe(
        &mut self,
        shown: &[[i64; 9]],
        g: &[i64; 20],
    ) -> Option<Message> {
        if self.stop_reason.is_some() {
            return None;
        }
        let previous = self.last;
        self.rows += 1;
        self.last = [
            g[0],
            g[1],
            shown.last().map_or(-1, |p| p[0]),
            shown.last().map_or(0, |p| p[4]),
        ];
        if g[19] != 0 || self.rows > 2304 {
            return self.stop(self.decision("trace_loss"));
        }
        if shown
            .first()
            .is_some_and(|p| self.last[3] - p[4] >= 30_000_000)
        {
            return self.stop(self.decision("end_window"));
        }
        if g[17] != 0 {
            self.calibration = (g[16] > 0 && (0..=7680).contains(&(g[18] - g[16])))
                .then_some([g[16], g[17], g[18]]);
        }
        let Some(i) = shown.iter().rev().take(12).position(|p| p[0] == g[1]) else {
            return self.reject("unmatched");
        };
        let past = &shown[..shown.len() - i];
        let p = past.last()?;
        if g[2] != 1
            || p[0] < 0
            || p[8] != 0
            || p[1] <= 0
            || p[1] > p[2]
            || p[2] > p[3]
            || p[3] > p[4]
        {
            return self.reject("invalid_frame");
        }
        if self.rows > 1 && (g[0] != previous[0] + 1 || g[1] != previous[1] + 1) {
            return self.reject("discontinuity");
        }
        // Also examine returns already known while the sampled work retired.
        let tail = &shown[past.len().saturating_sub(2)..];
        if tail.windows(2).any(|w| {
            w[1][0] != w[0][0] + 1
                || w[1][8] != 0
                || !(8_000..=25_000).contains(&(w[1][4] - w[0][4]))
                || !(8_000..=25_000).contains(&(w[1][1] - w[0][1]))
                || !(1..=25_000).contains(&(w[1][2] - w[0][2]))
        }) {
            return self.reject("cadence");
        }
        if let Err(reason) = self.sample(g, p[3]) {
            return self.reject(reason);
        }
        if self.requested_error_ns != 0
            && self
                .anchor
                .is_some_and(|[id, slot, _]| slot + (g[1] - id) * PERIOD_NS / 1000 - p[2] < 5_000)
        {
            return self.stop(self.decision("reserve"));
        }
        self.good += 1;
        if !self.rows.is_multiple_of(WINDOW) {
            return None;
        }
        if self.requested_error_ns >= LIMIT_NS {
            return self.stop(self.decision("cap"));
        }
        if self.good < HISTORY || past.len() < HISTORY || p[4] - shown[0][4] < 5_000_000 {
            self.decisions.push(self.decision("warmup"));
            return None;
        }
        self.window(&past[past.len() - HISTORY..])
    }

    fn reject(&mut self, reason: &'static str) -> Option<Message> {
        let record = self.decision(reason);
        self.anchor = None;
        self.good = 0;
        if self.requested_error_ns != 0 {
            return self.stop(record);
        }
        if self.rows.is_multiple_of(WINDOW) {
            self.decisions.push(record);
        }
        None
    }

    fn window(&mut self, frames: &[[i64; 9]]) -> Option<Message> {
        let [frame, slot, _] = self.anchor?;
        let mut record = self.decision("request");
        let mut slack = [0; HISTORY];
        let mut late = [0; HISTORY / WINDOW];
        for (i, p) in frames.iter().enumerate() {
            // Unwrapped by contiguous submission ID. Never infer a whole
            // refresh from a value reduced modulo the display period.
            slack[i] = slot + (p[0] - frame) * PERIOD_NS / 1000 - p[2];
            late[i / WINDOW] += usize::from(slack[i] >= 15_000);
        }
        record.decoded_us = frames[HISTORY - 1][2];
        let mut recent = [0; WINDOW];
        recent.copy_from_slice(&slack[HISTORY - WINDOW..]);
        recent.sort_unstable();
        slack.sort_unstable();
        let spread = recent[26] - recent[2];
        record.minimum_us = slack[0];
        record.p01_us = slack[1];
        record.p10_us = slack[11].min(recent[2]);
        record.median_us = slack[HISTORY / 2];
        record.recent_spread_us = spread;
        let span = frames[HISTORY - 1][4] - frames[0][4];
        if !(1_950_000..=2_015_000).contains(&span) {
            record.reason = "rate";
        } else if late.iter().any(|&n| n <= WINDOW / 2) {
            record.reason = "early";
        } else if record.median_us >= 26_000 {
            // At this much slack stock Low can already select the successor.
            // Moving capture later can turn that natural recovery into a miss.
            record.reason = "natural_recovery";
        } else if record.p10_us < 12_000 || record.p01_us < 8_000 || slack[0] < 5_000 {
            record.reason = "tail";
        } else if spread > 4_500 {
            record.reason = "spread";
        }
        if record.reason != "request" {
            if self.requested_error_ns != 0 {
                return self.stop(record);
            }
            self.decisions.push(record);
            return None;
        }

        // Rubylight/Nightjar v1 subtracts max(1.5 ms, spread/4) before
        // applying a half gain. Stay inside the positive half-period and
        // below a discrete source-picture step. Release once after the
        // last command. An idle zero-error report can wrap with drift.
        let spread_ns = spread as u32 * 1000;
        let lead_ns = (1_500_000_u32.max(spread_ns / 4) + ERROR_NS) as i32;
        self.requested_error_ns += ERROR_NS;
        self.first_eligible_id.get_or_insert(record.frame);
        record.lead_ns = lead_ns;
        record.spread_ns = spread_ns;
        self.decisions.push(record);
        Some(Message::Report {
            samples: WINDOW as u16,
            lead_ns,
            spread_ns,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(i: i64, slack_us: i64) -> ([i64; 9], [i64; 20]) {
        let ticks = |us: i64| us * 192 / 10;
        let slot = 500_000 + i * 50_000 / 3;
        let d = slot - slack_us;
        let s = d + 2_000;
        let p = [1000 + i, d - 3400, d, s, s + 300, 0, 0, 0, 0];
        let mut g = [0; 20];
        g[..3].copy_from_slice(&[i + 1, p[0], 1]);
        g[8] = ticks(s + 60);
        g[13] = ticks(slot + 3500);
        if i % 6 == 0 {
            g[14] = ticks(slot) * 32;
            g[15] = ticks(slot + 3200) * 32;
        }
        if i % 60 == 0 {
            g[16] = ticks(slot + 3700);
            g[17] = (g[16] + 100) * 32;
            g[18] = g[16] + 200;
        }
        (p, g)
    }

    #[test]
    fn unwrapped_late_phase_requests_once_then_releases() {
        let mut o = Steering::new();
        let mut shown = Vec::new();
        let mut reports = 0;
        let mut release = 0;
        for i in 0..1000 {
            let (p, g) = row(i, 18_000);
            shown.push(p);
            match o.observe(&shown, &g) {
                Some(Message::Report {
                    samples,
                    lead_ns,
                    spread_ns,
                }) => {
                    assert!(i >= 300);
                    assert_eq!(samples, 30);
                    assert!(spread_ns < 10_000);
                    assert_eq!(lead_ns, 3_250_000);
                    reports += 1;
                }
                Some(Message::Release) => release += 1,
                None => {}
            }
        }
        assert_eq!((reports, release), (3, 1));
        assert_eq!(o.requested_error_ns, LIMIT_NS);
        assert_eq!(o.first_eligible_id, Some(1329));
        assert_eq!(o.stop_reason, Some("cap"));
        let request = o.decisions.iter().find(|r| r.reason == "request").unwrap();
        assert!((17_900..18_000).contains(&request.p10_us));
        assert_eq!(request.anchor_frame, 1324);
        assert!(o.reset().is_none());
    }

    #[test]
    fn early_or_unsafe_windows_stay_silent() {
        for reason in [
            "early",
            "tail",
            "spread",
            "uncalibrated",
            "natural_recovery",
        ] {
            let mut o = Steering::new();
            let mut shown = Vec::new();
            for i in 0..540 {
                let slack = match reason {
                    "early" => 8000,
                    "natural_recovery" => 28_000,
                    "tail" if i % 30 == 0 => 7700,
                    "tail" => 15_500,
                    "spread" if i % 2 == 0 => 21_000,
                    _ => 16_000,
                };
                let (p, mut g) = row(i, slack);
                if reason == "uncalibrated" {
                    g[17] = 0;
                }
                shown.push(p);
                assert_eq!(o.observe(&shown, &g), None, "{reason}");
            }
            assert!(o.first_eligible_id.is_none());
            if reason != "uncalibrated" {
                assert_eq!(o.decisions.last().unwrap().reason, reason);
            }
        }
    }

    #[test]
    fn active_faults_release_immediately_and_cannot_rearm() {
        for reason in [
            "discontinuity",
            "gpu_phase",
            "cadence",
            "trace_loss",
            "reset",
        ] {
            let mut o = Steering::new();
            let mut shown = Vec::new();
            for i in 0..330 {
                let (p, g) = row(i, 18_000);
                shown.push(p);
                let _ = o.observe(&shown, &g);
            }
            let (mut p, mut g) = row(330, 18_000);
            match reason {
                "discontinuity" => {
                    p[0] += 1;
                    g[1] += 1;
                }
                "gpu_phase" => {
                    g[14] += 10_240_000;
                    g[15] += 10_240_000;
                    g[13] += 320_000;
                }
                "cadence" => p[4] += 10_000,
                "trace_loss" => g[19] = 1,
                _ => {}
            }
            shown.push(p);
            let event = if reason == "reset" {
                o.reset()
            } else {
                o.observe(&shown, &g)
            };
            assert_eq!(event, Some(Message::Release));
            assert_eq!(o.stop_reason, Some(reason));
            assert!(o.observe(&shown, &g).is_none());
            assert!(o.reset().is_none());
        }
    }
}
