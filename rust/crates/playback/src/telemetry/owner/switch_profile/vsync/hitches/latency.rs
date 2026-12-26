//! Counterfactual selections on the real Low Latency owner clock.
//! The control must reproduce FrameQueue's exact (picture, flip) sequence.
use super::*;

#[derive(Clone, Copy)]
pub(super) enum Trial {
    Current,
    Newest,
    Triple,
    Tighter,
    Early,
    Temporary,
}

use Trial::*;

impl Trial {
    fn pick(self, q: &[Pic], now: Duration, until: &mut Duration) -> usize {
        let last = q.len() - 1;
        if last == 0 || last > 2 || matches!(self, Newest) {
            return last;
        }
        let triple = last == 2;
        let spread = q[last].received - q[0].received;
        let limit = match self {
            Current if !triple => 24_000,
            Triple if !triple || spread >= 8334 => 24_000,
            Tighter if now - us(q[last].received) <= us(12_000) => 23_000,
            Early if !triple => 23_500,
            Temporary if !triple || spread >= 8334 => {
                if triple {
                    *until = now + Duration::from_nanos(16_666_667) * 8;
                }
                if now <= *until {
                    13_000
                } else {
                    24_000
                }
            }
            _ => return last,
        };
        let prev = q[last - 1];
        last - usize::from(prev.received > 0 && now - us(prev.received) <= us(limit))
    }

    pub(super) fn play(self, input: &[Pic], screen: &Screen) -> Shown {
        let (_tx, rx) = crate::switch_channel(3).unwrap();
        let mut owner = Owner::new(&rx);
        owner.pacing = Pacing::LowLatency;
        let (mut first, mut end) = (0, 0);
        let (mut now, mut until, mut free) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        let mut shown = Shown::new();
        while first < input.len() {
            let wake = if first < end {
                owner.picture_due()
            } else {
                us(input[end].decoded).min(owner.next)
            };
            now = wake.max(free).max(now + us(u64::from(wake <= now)));
            while end < input.len() && us(input[end].decoded) <= now {
                end += 1;
                if end - first > artemis_video::pacing::burst_capacity(3) {
                    first = end - 2;
                }
            }
            let regular = !owner.empty_slot;
            if !owner.draw_due(now, Platform::Switch, first < end) || first == end {
                continue;
            }
            let id = first + self.pick(&input[first..end], now, &mut until);
            first = id + 1;
            let mut age = now - us(input[id].decoded);
            if matches!(self, Early) {
                // Lower the phase recovery threshold to zero.
                age += owner.pacing.policy().phase_threshold(true);
            }
            owner.finish_selection(now, regular.then_some(age), true);
            let k = screen.after(now.as_micros() as u64 + RENDER + LATCH);
            let k = shown.last().map_or(k, |&(_, last)| k.max(last + 1));
            shown.push((id, k));
            free = us(screen.at(k));
        }
        shown
    }
}
