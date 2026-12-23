//! Brief advice when the network drops video because it cannot keep up.
use super::*;

const SHOWN_MS: u64 = 8_000;
const QUIET_MS: u64 = 180_000;

#[derive(Default)]
pub(super) struct Banner {
    queued: u32,
    poor: bool,
    pending: bool,
    expires: Option<u64>,
    quiet_until: u64,
}

impl Banner {
    /// Take the latest readings. `poor` is the streaming library's own report
    /// of heavy loss.
    pub(super) fn observe(&mut self, queued: u32, poor: bool) {
        self.pending |= queued > self.queued || (poor && !self.poor);
        self.queued = queued;
        self.poor = poor;
    }

    pub(super) fn visible(&self) -> bool {
        self.expires.is_some()
    }

    /// Show or hide. `busy` holds it back while a benchmark owns the screen.
    pub(super) fn update(&mut self, now: u64, busy: bool) -> bool {
        if self.expires.is_some_and(|end| busy || now >= end) {
            self.expires = None;
            return true;
        }
        if std::mem::take(&mut self.pending) && !busy && now >= self.quiet_until {
            self.expires = Some(now.saturating_add(SHOWN_MS));
            self.quiet_until = now.saturating_add(QUIET_MS);
            return true;
        }
        false
    }

    pub(super) fn draw(&self, frame: &mut Frame, labels: &mut Labels, kbps: i32, below: bool) {
        if !self.visible() {
            return;
        }
        let y = if below { 86 } else { 12 };
        frame.fill_rect([430, y, 420, 62], [22, 19, 33, 236]);
        frame.fill_rect([430, y, 4, 62], PINK);
        labels.draw(
            frame,
            [448, y + 6, 392],
            "Network can't keep up",
            20,
            WHITE,
            false,
        );
        let detail = format!("Try a bitrate below {} Mbps", f64::from(kbps) / 1000.);
        labels.draw(frame, [448, y + 32, 392], &detail, 18, PINK, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_once_then_stays_quiet() {
        let mut banner = Banner::default();
        banner.observe(0, false);
        assert!(!banner.update(0, false));
        banner.observe(1, false);
        assert!(banner.update(1000, false) && banner.visible());
        assert!(banner.update(1000 + SHOWN_MS, false) && !banner.visible());
        banner.observe(2, false);
        assert!(!banner.update(60_000, false));
        banner.observe(2, true);
        assert!(banner.update(1000 + QUIET_MS, false) && banner.visible());
    }

    #[test]
    fn a_benchmark_holds_it_back() {
        let mut banner = Banner::default();
        banner.observe(1, false);
        assert!(!banner.update(0, true) && !banner.visible());
    }
}
