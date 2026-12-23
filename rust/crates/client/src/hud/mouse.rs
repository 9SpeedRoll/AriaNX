//! Brief notes on whether the raw USB mouse has been captured.
use super::*;

/// The mouse is usually claimed at once. Don't ask for a replug before then.
const GRACE_MS: u64 = 1_000;
const CAPTURED_MS: u64 = 4_000;
/// Long enough to replug, without covering the video for the whole stream.
const PROMPT_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "horizon"), allow(dead_code))]
pub(crate) enum MouseCapture {
    Waiting,
    Captured,
    /// Claimed, but its reports cannot be decoded.
    Unsupported,
}

#[derive(Default)]
pub(super) struct Notice {
    state: Option<MouseCapture>,
    since: Option<u64>,
    pending: bool,
    expires: Option<u64>,
}

impl Notice {
    pub(super) fn observe(&mut self, state: Option<MouseCapture>) {
        if state != self.state {
            self.state = state;
            self.since = None;
            self.pending = state.is_some();
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.expires.is_some()
    }

    /// Show or hide. `busy` holds it back while a benchmark owns the screen.
    pub(super) fn update(&mut self, now: u64, busy: bool) -> bool {
        let mut changed = false;
        // A new state replaces the old message.
        if self
            .expires
            .is_some_and(|end| busy || self.pending || now >= end)
        {
            self.expires = None;
            changed = true;
        }
        if !self.pending || busy {
            return changed;
        }
        let since = *self.since.get_or_insert(now);
        let shown = match self.state {
            Some(MouseCapture::Waiting) if now < since.saturating_add(GRACE_MS) => return changed,
            Some(MouseCapture::Captured) => CAPTURED_MS,
            _ => PROMPT_MS,
        };
        self.pending = false;
        self.expires = Some(now.saturating_add(shown));
        true
    }

    pub(super) fn draw(&self, frame: &mut Frame, labels: &mut Labels, raised: bool) {
        let Some(state) = self.state.filter(|_| self.visible()) else {
            return;
        };
        let (title, detail, accent) = match state {
            MouseCapture::Waiting => ("Replug the mouse", "Waiting to capture it", PINK),
            MouseCapture::Captured => ("Raw mouse captured", "Reading USB directly", GREEN),
            MouseCapture::Unsupported => (
                "Raw mouse can't read this mouse",
                "Turn it off in Settings, then replug",
                PINK,
            ),
        };
        let y = if raised { 574 } else { 646 };
        frame.fill_rect([430, y, 420, 62], [22, 19, 33, 236]);
        frame.fill_rect([430, y, 4, 62], accent);
        labels.draw(frame, [448, y + 6, 392], title, 20, WHITE, false);
        labels.draw(frame, [448, y + 32, 392], detail, 18, accent, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MouseCapture::*;

    #[test]
    fn prompts_for_a_replug_then_confirms_the_capture() {
        let mut notice = Notice::default();
        notice.observe(None);
        assert!(!notice.update(0, false) && !notice.visible());
        notice.observe(Some(Waiting));
        assert!(!notice.update(0, false) && !notice.visible());
        assert!(notice.update(GRACE_MS, false) && notice.visible());
        assert!(notice.update(GRACE_MS + PROMPT_MS, false) && !notice.visible());
        // Unchanged readings do not bring it back.
        notice.observe(Some(Waiting));
        assert!(!notice.update(60_000, false));
        notice.observe(Some(Captured));
        assert!(notice.update(61_000, false) && notice.visible());
        assert!(notice.update(61_000 + CAPTURED_MS, false) && !notice.visible());
    }

    #[test]
    fn an_immediate_capture_never_asks_for_a_replug() {
        let mut notice = Notice::default();
        notice.observe(Some(Waiting));
        assert!(!notice.update(0, false));
        notice.observe(Some(Captured));
        assert!(notice.update(500, false) && notice.visible());
    }

    #[test]
    fn a_benchmark_holds_it_back() {
        let mut notice = Notice::default();
        notice.observe(Some(Captured));
        assert!(!notice.update(0, true) && !notice.visible());
        assert!(notice.update(1, false) && notice.visible());
    }
}
