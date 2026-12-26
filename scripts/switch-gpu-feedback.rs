//! Simulation only. Call once per retired fresh picture in submission order.
//! All times are ns in the player clock, except acquire_us and 90 kHz RTP.
//! The caller supplies the simulated host's true source rate and arrival mode.
use crate::phase::{Feedback, Message, Sample};
use crate::phase_lock::Report;
use std::collections::VecDeque;

const PERIOD: i64 = 16_666_667;
const MS: i64 = 1_000_000;
const HISTORY: usize = 120;
const WINDOW: usize = 30;

pub struct Observer {
    mode: u8,
    rate: u32,
    existing: Feedback,
    previous: Option<(i64, i64, i64, u32)>,
    projected: Option<i64>,
    since_sample: usize,
    slack: VecDeque<i64>,
    count: usize,
    ticks: u32,
    active: bool,
    sent_step: bool,
}

impl Observer {
    pub fn new(mode: u8) -> Self {
        Self {
            mode,
            rate: 144,
            existing: Feedback::new(),
            previous: None,
            projected: None,
            since_sample: 0,
            slack: VecDeque::with_capacity(HISTORY),
            count: 0,
            ticks: 0,
            active: false,
            sent_step: false,
        }
    }

    /// Source pictures/s, not the 60 fps stream. Discrete stepping requires
    /// knowing the host policy. Never guess 120 Hz from the stream's RTP.
    pub fn set_rate(&mut self, fps: u32) {
        if self.rate != fps {
            self.rate = fps;
            self.sent_step = false;
            self.slack.clear();
            self.projected = None;
        }
    }

    fn release(&mut self) -> Option<[u8; 16]> {
        std::mem::take(&mut self.active).then(|| Report::RELEASE.encode())
    }

    fn reset(&mut self) -> Option<[u8; 16]> {
        self.previous = None;
        self.projected = None;
        self.slack.clear();
        self.count = 0;
        self.ticks = 0;
        self.release()
    }

    pub fn frame(
        &mut self,
        decoded: i64,
        selected: i64,
        rtp: u32,
        acquire_us: u64,
        gpu: i64,
        fresh_id: i64,
    ) -> Option<[u8; 16]> {
        match self.mode {
            1 => {
                let msg = self.existing.observe(Sample {
                    decoded_ns: decoded,
                    selected_ns: selected,
                    acquire_us,
                    rtp,
                })?;
                return Some(match msg {
                    Message::Report {
                        samples,
                        lead_ns,
                        spread_ns,
                    } => Report {
                        frames: samples,
                        period_ns: PERIOD as u32,
                        lead_ns,
                        spread_ns,
                    }
                    .encode(),
                    Message::Release => Report::RELEASE.encode(),
                });
            }
            2 | 3 => {}
            _ => return None,
        }
        if self.rate <= 60 || !(0..=3 * PERIOD).contains(&(selected - decoded)) {
            return self.reset();
        }
        if let Some((id, d, s, stamp)) = self.previous {
            let dt = rtp.wrapping_sub(stamp);
            if id.checked_add(1) != Some(fresh_id)
                || decoded <= d
                || !(1..=2 * PERIOD).contains(&(selected - s))
                || !(1..=6000).contains(&dt)
            {
                return self.reset();
            }
            self.ticks += dt;
        }
        self.previous = Some((fresh_id, decoded, selected, rtp));

        // Never wrap slack modulo a refresh. One missing submission or a
        // slipped GPU slot invalidates the projection and the tail history.
        let predicted = self.projected.map(|t| t + PERIOD);
        let slot = if gpu != 0 {
            if gpu < selected || predicted.is_some_and(|t| t.abs_diff(gpu) > 750_000) {
                return self.reset();
            }
            self.since_sample = 0;
            gpu
        } else {
            self.since_sample += 1;
            if self.since_sample > 10 {
                return self.reset();
            }
            let Some(t) = predicted else {
                self.ticks = 0;
                return self.release();
            };
            t
        };
        self.projected = Some(slot);
        let headroom = slot - decoded;
        if !(0..=3 * PERIOD).contains(&headroom) || slot < selected {
            return self.reset();
        }
        if self.slack.len() == HISTORY {
            self.slack.pop_front();
        }
        self.slack.push_back(headroom);
        self.count += 1;
        if self.count < WINDOW {
            return None;
        }
        self.count = 0;
        let ticks = std::mem::take(&mut self.ticks);
        if ticks.abs_diff(WINDOW as u32 * 1500) > 3000 {
            return self.reset();
        }
        if self.slack.len() < HISTORY || self.sent_step {
            return self.release();
        }
        self.control()
    }

    fn control(&mut self) -> Option<[u8; 16]> {
        let mut all: Vec<i64> = self.slack.iter().copied().collect();
        let mut recent = all[HISTORY - WINDOW..].to_vec();
        all.sort_unstable();
        recent.sort_unstable();
        let p10 = all[(HISTORY - 1) / 10].min(recent[(WINDOW - 1) / 10]);
        let p01 = all[(HISTORY - 1) / 100];
        let spread = recent[(WINDOW - 1) * 9 / 10] - recent[(WINDOW - 1) / 10];
        // Requested p10, p01 and worst reserves; proportional error ceiling;
        // largest acceptable recent spread. No phase command may advance
        // capture. Releasing also clears the host controller's residual trim.
        let (target, tail, floor, limit, width) = if self.mode == 2 {
            (7 * MS, 3_500_000, 1_500_000, 2 * MS, 4_500_000)
        } else {
            (5 * MS, 2 * MS, 750_000, 4 * MS, 5_500_000)
        };
        let room = (p10 - target).min(p01 - tail).min(all[0] - floor);
        if room < 500_000 || spread > width {
            return self.release();
        }

        // Mirror PhaseSync::set_source for a known, steady arrival source.
        // Fixed Grid always uses continuous steering, even at 120 Hz.
        let picture = 1_000_000_000 / i64::from(self.rate);
        let pictures = (PERIOD + picture / 2) / picture.max(1);
        let discrete =
            (2..=3).contains(&pictures) && (pictures * picture - PERIOD).abs() <= PERIOD / 32;
        let error = if discrete {
            let step = PERIOD / pictures;
            // The host uses Euclidean remainder in step mode and needs the
            // step plus 375 us. Request only one step in the entire arm.
            // At 120 Hz this exceeds a half-period, so a continuous host
            // would interpret it with the opposite sign.
            if room < step + 500_000 {
                return self.release();
            }
            self.sent_step = true;
            step + 500_000
        } else {
            // Continuous PhaseLock wraps error into ±half a period. Feeding
            // a full 10 ms error directly would move the wrong way at 60 Hz.
            room.min(limit)
        };
        let host_target = 1_500_000_i64.max(spread / 4).min(PERIOD / 3);
        self.active = true;
        Some(
            Report {
                frames: WINDOW as u16,
                period_ns: PERIOD as u32,
                lead_ns: (host_target + error) as i32,
                spread_ns: spread as u32,
            }
            .encode(),
        )
    }
}
