//! Controlled timestamps, no sleeps. Compare the same gameplay pipeline with
//! latest-only and chronological HID. The frame reader is a model of a game
//! inspecting the last host state, with no transport delay or event queue.
use super::*;
use crate::lifecycle::GameplayClock;
use std::time::Duration;

const RELEASE: u64 = 1000;
const HID_MS: u64 = 5;

#[derive(Clone, Copy)]
struct Trial {
    hz: u16,
    poll_phase: u64,
    hid_phase: u64,
    width: u64,
    stall: u64,
}

impl Trial {
    fn published(self, ms: u64) -> u64 {
        (ms - self.hid_phase).div_ceil(HID_MS) * HID_MS + self.hid_phase
    }

    // While Y is up, flick both sticks. Poll boundaries alone may show
    // identical held states even though the HID ring recorded the change.
    fn pad(self, ms: u64) -> Pad {
        if (RELEASE..RELEASE + self.width).contains(&ms) {
            Pad {
                left: [1., 0.],
                right: [0., -1.],
                ..Default::default()
            }
        } else {
            Pad {
                buttons: [Button::Y].into(),
                ..Default::default()
            }
        }
    }

    fn replay(self, history: bool) -> Vec<u64> {
        let device = Fake::default();
        let settings = Settings::default();
        let mut input = device.session(&settings, &settings.stream);
        let mut clock = GameplayClock::new(self.hz);
        device.players(&[[Button::Y].into()]);
        input.sample(0);
        let held = states(&mut input, 0).pop().unwrap();
        let mut last = self.hid_phase;
        let mut changes = Vec::new();
        // Fast-forward the constant hold. Rebase the real gameplay clock
        // after the induced reader stall, independently of video.
        for ms in RELEASE - 40 + self.poll_phase..=RELEASE + 80 {
            if (RELEASE..RELEASE + self.stall).contains(&ms)
                || !clock.due(Duration::from_millis(ms))
            {
                continue;
            }
            let now = ms - (ms - self.hid_phase) % HID_MS;
            {
                let mut d = device.0.borrow_mut();
                d.history.clear();
                if history && now - last < 17 * HID_MS {
                    for t in (last + HID_MS..now).step_by(HID_MS as usize) {
                        if self.pad(t).buttons != self.pad(t - HID_MS).buttons {
                            d.history.push(self.pad(t));
                        }
                    }
                }
                d.pads[0].pad = self.pad(now);
            }
            last = now;
            input.sample(ms);
            for c in states(&mut input, ms) {
                if changes.is_empty() {
                    assert_eq!((c.buttons, c.left[0], c.right[1]), (0, 32767, 32767));
                } else {
                    assert_eq!(c, held);
                }
                changes.push(ms);
            }
        }
        assert!(matches!(changes.len(), 0 | 2));
        changes
    }
}

fn game_reads(up: u64, down: u64) -> usize {
    // 100 evenly spaced phases of a 60 Hz game, in thirds of a microsecond.
    // Back-to-back reports at one timestamp leave no visible release window.
    (0..100)
        .filter(|phase| {
            let offset = phase * 500;
            let next = (up * 3000 - offset).div_ceil(50_000) * 50_000 + offset;
            next < down * 3000
        })
        .count()
}

#[test]
fn hold_to_tap_timing_sweep() {
    for hz in [125u16, 250, 500] {
        for stall in [0, 16] {
            for width in [1, 5, 10, 20] {
                let (mut trials, mut published, mut before, mut after, mut visible) =
                    (0, 0, 0, 0, 0);
                let mut delays = Vec::new();
                for poll_phase in 0..1000 / u64::from(hz) {
                    for hid_phase in 0..HID_MS {
                        let t = Trial {
                            hz,
                            poll_phase,
                            hid_phase,
                            width,
                            stall,
                        };
                        trials += 1;
                        let up = t.published(RELEASE);
                        let down = t.published(RELEASE + width);
                        published += usize::from(up < down);
                        let old = t.replay(false);
                        let new = t.replay(true);
                        if !old.is_empty() {
                            before += 1;
                            assert_eq!(old, new, "an already visible edge moved");
                        }
                        if let [a, b] = new[..] {
                            after += 1;
                            visible += game_reads(a, b);
                            delays.extend([a - up, b - down]);
                        }
                    }
                }
                assert_eq!(after, published);
                if stall == 16 && width == 10 {
                    assert_eq!(before, 0);
                    assert_eq!(after, trials);
                    assert_eq!(visible, 0);
                }
                delays.sort_unstable();
                let n = delays.len();
                let median = delays[n.div_ceil(2) - 1];
                let mean = delays.iter().sum::<u64>() as f64 / n as f64;
                let p99 = delays[(n * 99).div_ceil(100) - 1];
                println!("hz={hz} stall={stall}ms release={width}ms trials={trials} HID={published} latest={before} history={after} game60={visible}/{} pickup median/mean/p99={median}/{mean:.2}/{p99}ms", trials * 100);
            }
        }
    }
}
