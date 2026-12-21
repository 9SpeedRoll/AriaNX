//! Source timing is diagnostic only. Never delay a picture to match an estimate.
//! Moonlight supplies a 90 kHz RTP clock and local assembly times in microseconds.
//! Only differences within the same clock are comparable.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeliveryStats {
    /// Two consecutive consistent windows, independent of arrival jitter.
    pub steady_fps: Option<f64>,
    pub intervals: u64,
    pub ticks: u64,
    pub compared: u64,
    pub delayed: u64,
}

#[derive(Default)]
pub struct Delivery {
    stats: DeliveryStats,
    previous: Option<(u32, u32, u64)>,
    window: Window,
    prior_fps: Option<f64>,
}

#[derive(Default)]
struct Window {
    count: u32,
    ticks: u32,
    min: u32,
    max: u32,
}

impl Delivery {
    pub fn reset_window(&mut self) {
        self.previous = None;
        self.window = Window::default();
        self.prior_fps = None;
        self.stats.steady_fps = None;
    }

    pub fn stats(&self) -> DeliveryStats {
        self.stats
    }

    pub fn record(&mut self, number: u32, rtp: u32, assembled_us: u64) {
        let current = (number, rtp, assembled_us);
        let Some((prev, timestamp, ready)) = self.previous.replace(current) else {
            return;
        };
        let step = rtp.wrapping_sub(timestamp);
        // A sequence gap, duplicate timestamp, clock reset or sparse desktop
        // update cannot establish a new steady rate. Accept natural wraparound.
        if number != prev.wrapping_add(1) || !(1..9000).contains(&step) {
            self.reset_window();
            self.previous = Some(current);
            return;
        }
        self.stats.intervals += 1;
        self.stats.ticks += u64::from(step);
        if assembled_us < ready {
            // A reversed transport timestamp invalidates both adjacent
            // intervals. Do not turn the following frame into a false delay.
            self.previous = Some((number, rtp, 0));
        } else if ready != 0 {
            self.stats.compared += 1;
            // Excess time between complete frames includes transport and
            // reassembly. It cannot establish network loss or GPU delay.
            if assembled_us - ready > 5000 + u64::from(step) * 100 / 9 {
                self.stats.delayed += 1;
            }
        }

        let w = &mut self.window;
        w.min = if w.count == 0 { step } else { w.min.min(step) };
        w.max = w.max.max(step);
        w.count += 1;
        w.ticks += step;
        if w.ticks < 45_000 {
            return;
        }
        // Require at least half a second per window, a narrow spread of
        // intervals, and agreement to within half a frame per second.
        let w = std::mem::take(w);
        let fps = 90_000.0 * f64::from(w.count) / f64::from(w.ticks);
        let candidate = (w.count >= 8 && w.max - w.min <= w.min / 5).then_some(fps);
        self.stats.steady_fps = candidate
            .zip(self.prior_fps)
            .filter(|(a, b)| (a - b).abs() <= 0.5)
            .map(|(a, b)| (a + b) * 0.5);
        self.prior_fps = candidate;
    }
}
