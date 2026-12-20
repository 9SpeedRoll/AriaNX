use crate::{Action, Layout, Page};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Rect(pub usize, pub usize, pub usize, pub usize);
impl Rect {
    pub fn inset(self, n: usize) -> Self {
        Self(self.0 + n, self.1 + n, self.2 - 2 * n, self.3 - 2 * n)
    }
    pub(crate) fn track(self, art: bool) -> Rect {
        let left = self.0 + 18 + if art { 68 } else { 0 };
        Rect(left, self.1 + self.3 - 11, self.0 + self.2 - 18 - left, 4)
    }
    pub(crate) fn progress(self, x: usize) -> u16 {
        let offset = x.saturating_sub(self.0).min(self.2);
        ((offset * 1000 + self.2 / 2) / self.2) as u16
    }
    pub(crate) fn contains(self, x: usize, y: usize) -> bool {
        x >= self.0 && y >= self.1 && x < self.0 + self.2 && y < self.1 + self.3
    }
}
pub(crate) const PANEL: Rect = Rect(36, 34, 510, 652);
pub(crate) const CANCEL: Rect = Rect(330, 409, 298, 68);
pub(crate) const ACCEPT: Rect = Rect(652, 409, 298, 68);
pub(crate) const QR: Rect = Rect(860, 184, 368, 368);
pub(crate) const BACK: Rect = Rect(36, 646, 145, 74);

impl Page {
    pub(crate) fn columns(&self) -> usize {
        if self.layout == Layout::Grid {
            4
        } else {
            1
        }
    }
    pub(crate) fn visible_lines(&self) -> usize {
        if self.layout == Layout::Grid {
            2
        } else {
            7
        }
    }
    pub(crate) fn first_line(&self) -> usize {
        (self.selected().unwrap_or(0) / self.columns()).saturating_sub(self.visible_lines() - 1)
    }
    pub(crate) fn tabs_visible(&self) -> bool {
        self.layout != Layout::Overlay && !self.tabs.is_empty()
    }
    pub(crate) fn current_tab(&self) -> usize {
        self.tab.min(self.tabs.len().saturating_sub(1))
    }
    pub(crate) fn tab_boxes(&self) -> impl Iterator<Item = (usize, Rect)> {
        let first = self.current_tab().saturating_sub(7);
        let count = if self.tabs_visible() {
            self.tabs.len()
        } else {
            0
        };
        (first..count)
            .take(8)
            .enumerate()
            .map(|(n, i)| (i, Rect(40, 110 + n * 65, 260, 60)))
    }
    /// Indices of rows rendered in the current viewport.
    pub fn visible_rows(&self) -> std::ops::Range<usize> {
        let start = self.first_line() * self.columns();
        start
            ..self
                .rows
                .len()
                .min(start + self.visible_lines() * self.columns())
    }
    pub(crate) fn boxes(&self) -> impl Iterator<Item = (usize, Rect)> + '_ {
        let cols = self.columns();
        let left = if self.tabs_visible() { 340 } else { 48 };
        let right = if self.layout == Layout::List && self.qr.is_some() {
            834
        } else {
            1232
        };
        let step = (right - left + 16) / cols;
        self.visible_rows().enumerate().map(move |(n, i)| {
            let rect = match self.layout {
                Layout::Grid => Rect(left + n % cols * step, 110 + n / cols * 264, step - 16, 248),
                Layout::List => Rect(left, 110 + n * 75, right - left, 69),
                Layout::Overlay => Rect(54, 116 + n * 71, 474, 65),
            };
            (i, rect)
        })
    }

    pub(crate) fn is_slider(&self, i: usize) -> bool {
        let row = &self.rows[i];
        self.slider_touch && self.layout == Layout::List && row.percent.is_some() && !row.disabled
    }

    pub fn hit_test(&self, x: usize, y: usize) -> Option<Action> {
        if self.confirmation.is_some() {
            return if CANCEL.contains(x, y) {
                Some(Action::Back)
            } else if ACCEPT.contains(x, y) {
                Some(Action::Confirm)
            } else {
                None
            };
        }
        let back = if self.layout == Layout::Overlay {
            Rect(54, 615, 130, 60)
        } else {
            BACK
        };
        if back.contains(x, y) {
            return Some(Action::Back);
        }
        for (i, r) in self.tab_boxes() {
            if r.contains(x, y) {
                return Some(Action::Tab(i));
            }
        }
        for (i, r) in self.boxes() {
            if r.contains(x, y) && !self.rows[i].disabled {
                if self.layout == Layout::Grid && !self.rows[i].hide_star && star(r).contains(x, y)
                {
                    return Some(Action::Favorite(i));
                }
                if self.is_slider(i) {
                    let track = r.track(self.rows[i].art.is_some());
                    // Keep the label and detail text as normal activation targets.
                    if y >= track.1 - 9 && (track.0 - 6..=track.0 + track.2 + 6).contains(&x) {
                        return Some(Action::Slide(i, track.progress(x)));
                    }
                }
                return Some(Action::Activate(i));
            }
        }
        None
    }
}

pub(crate) fn star(r: Rect) -> Rect {
    Rect(r.0 + r.2 - 56, r.1 + 4, 52, 52)
}
