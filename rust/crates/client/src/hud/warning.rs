//! Brief advice when the network drops video because it cannot keep up.
use super::*;

pub(super) fn bounds(below_badge: bool) -> [usize; 4] {
    [430, if below_badge { 48 } else { 12 }, 420, 62]
}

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
        let detail = format!("Try a bitrate below {} Mbps", f64::from(kbps) / 1000.);
        draw_notice(
            frame,
            labels,
            bounds(below),
            "Network can't keep up",
            &detail,
            PINK,
        );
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
